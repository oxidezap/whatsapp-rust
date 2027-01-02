use hkdf::Hkdf;
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;
use std::sync::{Arc, LazyLock};

use crate::{AppStateError, MacValidation};

macro_rules! expanded_key_role {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(transparent)]
        pub struct $name([u8; 32]);

        impl $name {
            pub fn from_bytes(bytes: [u8; 32]) -> Self {
                Self(bytes)
            }

            pub fn as_bytes(&self) -> &[u8; 32] {
                &self.0
            }

            pub fn into_bytes(self) -> [u8; 32] {
                self.0
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(concat!(stringify!($name), "(<redacted>)"))
            }
        }

        impl AsRef<[u8]> for $name {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }
    };
}

expanded_key_role!(
    AppStateIndexKey,
    "Expanded app-state sub-key for index MACs."
);
expanded_key_role!(
    AppStateValueEncryptionKey,
    "Expanded app-state sub-key for value encryption."
);
expanded_key_role!(
    AppStateValueMacKey,
    "Expanded app-state sub-key for value MACs."
);
expanded_key_role!(
    AppStateSnapshotMacKey,
    "Expanded app-state sub-key for snapshot MACs."
);
expanded_key_role!(
    AppStatePatchMacKey,
    "Expanded app-state sub-key for patch MACs."
);

/// ExpandedAppStateKeys corresponds 1:1 with whatsmeow's ExpandedAppStateKeys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedAppStateKeys {
    pub index: AppStateIndexKey,
    pub value_encryption: AppStateValueEncryptionKey,
    pub value_mac: AppStateValueMacKey,
    pub snapshot_mac: AppStateSnapshotMacKey,
    pub patch_mac: AppStatePatchMacKey,
}

/// Every key held under one key id, the current one first.
///
/// An id is only a device and an epoch, and a primary can share two different
/// keys under the same one. Records sealed with either stay live side by side
/// in a collection, and nothing on a record says which it is, so a reader has
/// to try them.
#[derive(Debug, Clone)]
pub struct AppStateKeyVersions {
    current: Arc<ExpandedAppStateKeys>,
    /// `None` for an id that was only ever given one key, which is nearly all
    /// of them: cloning this once per record then costs one refcount.
    replaced: Option<Arc<[Arc<ExpandedAppStateKeys>]>>,
}

impl AppStateKeyVersions {
    /// `replaced` in the order to try them.
    pub fn new(
        current: Arc<ExpandedAppStateKeys>,
        replaced: impl IntoIterator<Item = Arc<ExpandedAppStateKeys>>,
    ) -> Self {
        let replaced: Arc<[_]> = replaced.into_iter().collect();
        Self {
            current,
            replaced: (!replaced.is_empty()).then_some(replaced),
        }
    }

    pub fn current(&self) -> &Arc<ExpandedAppStateKeys> {
        &self.current
    }

    /// [`Self::find`] for reading a record. Only a MAC tells which key sealed it:
    /// a wrong one can decrypt to bytes that still parse. So with more than one
    /// key held the MAC picks it also while `mac_validation` is off, and a record
    /// none of them authenticates is then read with the current key.
    pub(crate) fn decode<T>(
        &self,
        mac_validation: MacValidation,
        mut decode: impl FnMut(&Arc<ExpandedAppStateKeys>, MacValidation) -> Result<T, AppStateError>,
    ) -> Result<T, AppStateError> {
        if mac_validation.is_enabled() || self.replaced.is_some() {
            let found = self.find(|keys| decode(keys, MacValidation::Enabled));
            if mac_validation.is_enabled() || found.is_ok() {
                return found;
            }
        }
        decode(&self.current, mac_validation)
    }

    /// Run `attempt` with the current key and, if that fails the way a wrong
    /// key does, with each replaced one. When none fits, the error is the
    /// current key's.
    pub(crate) fn find<T>(
        &self,
        mut attempt: impl FnMut(&Arc<ExpandedAppStateKeys>) -> Result<T, AppStateError>,
    ) -> Result<T, AppStateError> {
        let error = match attempt(&self.current) {
            Err(
                error @ (AppStateError::MismatchingContentMAC
                | AppStateError::SnapshotMACMismatch
                | AppStateError::PatchMACMismatch),
            ) => error,
            done => return done,
        };
        self.replaced
            .iter()
            .flat_map(|replaced| replaced.iter())
            .find_map(|keys| attempt(keys).ok())
            .ok_or(error)
    }
}

impl From<Arc<ExpandedAppStateKeys>> for AppStateKeyVersions {
    fn from(current: Arc<ExpandedAppStateKeys>) -> Self {
        Self {
            current,
            replaced: None,
        }
    }
}

/// App-state key expansion runs HKDF with no salt, so its extract step is always
/// HMAC keyed by a constant zero block. Caching that keyed state lets each
/// expansion clone past the ipad/opad key schedule instead of recomputing it.
/// Same trick as `MESSAGE_KEY_EXTRACT_HMAC` on the Signal message-key path.
static EXTRACT_HMAC: LazyLock<Hmac<Sha256>> =
    LazyLock::new(|| Hmac::<Sha256>::new_from_slice(&[0u8; 32]).expect("32-byte HMAC key"));

/// Expand the 32 byte master app state sync key material into 160 bytes of sub-keys.
/// Go reference: expandAppStateKeys in vendor/whatsmeow/appstate/keys.go
pub fn expand_app_state_keys(key_data: &[u8]) -> ExpandedAppStateKeys {
    // HKDF-SHA256 with info "WhatsApp Mutation Keys" length 160
    const INFO: &[u8] = b"WhatsApp Mutation Keys";
    let mut extract = EXTRACT_HMAC.clone();
    extract.update(key_data);
    let prk = extract.finalize().into_bytes();
    let hk = Hkdf::<Sha256>::from_prk(&prk).expect("PRK is hash-sized");
    let mut okm = [0u8; 160];
    hk.expand(INFO, &mut okm).expect("hkdf expand");
    let take32 = |start: usize| {
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&okm[start..start + 32]);
        arr
    };
    ExpandedAppStateKeys {
        index: AppStateIndexKey::from_bytes(take32(0)),
        value_encryption: AppStateValueEncryptionKey::from_bytes(take32(32)),
        value_mac: AppStateValueMacKey::from_bytes(take32(64)),
        snapshot_mac: AppStateSnapshotMacKey::from_bytes(take32(96)),
        patch_mac: AppStatePatchMacKey::from_bytes(take32(128)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cached zero-salt extract state must produce exactly what a plain
    /// `Hkdf::new(None, ..)` does, or every app-state MAC silently changes.
    #[test]
    fn cached_extract_matches_plain_hkdf() {
        for key in [[0u8; 32], [7u8; 32], [0xffu8; 32]] {
            let mut expected = [0u8; 160];
            Hkdf::<Sha256>::new(None, &key)
                .expand(b"WhatsApp Mutation Keys", &mut expected)
                .expect("hkdf expand");
            let got = expand_app_state_keys(&key);
            assert_eq!(got.index.as_bytes(), &expected[0..32]);
            assert_eq!(got.value_encryption.as_bytes(), &expected[32..64]);
            assert_eq!(got.value_mac.as_bytes(), &expected[64..96]);
            assert_eq!(got.snapshot_mac.as_bytes(), &expected[96..128]);
            assert_eq!(got.patch_mac.as_bytes(), &expected[128..160]);
        }
    }

    #[test]
    fn expansion_deterministic() {
        let key = [7u8; 32];
        let a = expand_app_state_keys(&key);
        let b = expand_app_state_keys(&key);
        assert_eq!(a, b);
    }
}
