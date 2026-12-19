use crate::client_profile::ClientProfile;
use crate::libsignal::protocol::KeyPair;
use crate::store::Device;
use crate::store::device::{CachedServerCertChain, DevicePropsOverride};
use wacore_binary::Jid;
use waproto::whatsapp as wa;

// Debug is hand-written below: `KeyPair` deliberately omits `Debug` (its
// private key must never format into logs), so the enum cannot derive it.
#[derive(Clone)]
pub enum DeviceCommand {
    SetId(Option<Jid>),
    SetMobileSessionBinding(crate::store::MobileSessionBinding),
    CompleteMobileRegistration {
        binding: crate::store::MobileSessionBinding,
        pn: Jid,
        lid: Option<Jid>,
    },
    SetLid(Option<Jid>),
    SetPushName(String),
    SetAccount(Option<wa::ADVSignedDeviceIdentity>),
    SetAppVersion((u32, u32, u32)),
    SetDeviceProps(DevicePropsOverride),
    SetClientProfile(ClientProfile),
    SetPropsHash(Option<String>),
    /// Update both prekey watermarks in one command, so a generation-time
    /// NEXT advance and a FIRST init/advance can never be observed split.
    /// The watermarks have no single-field setter on purpose: split updates
    /// are how the pre-watermark model lost track of generated keys.
    SetPreKeyWatermarks {
        next_pre_key_id: u32,
        first_unupload_pre_key_id: u32,
    },
    SetAdvSecretKey([u8; 32]),
    SetNctSalt(Option<Vec<u8>>),
    SetNctSaltFromHistorySync(Vec<u8>),
    SetStatusPrivacy(wa::sync_action_value::StatusPrivacyAction),
    /// Cache the server cert chain extracted from a successful XX (or
    /// XX-fallback) handshake. Enables Noise IK on the next connect.
    SetServerCertChain(CachedServerCertChain),
    /// Drop the cached server cert chain (e.g. after IK fails with a
    /// crypto-fatal error, signalling that the cached `leaf.key` is stale).
    /// Forces XX on the next connect.
    ClearServerCertChain,
    /// Bump the persisted `lc` (login counter) ahead of a login payload.
    IncrementLoginCounter,
    /// Set the account's 1:1-LID-migrated state. Runtime paths only ever set
    /// `true`, like WA Web's `WAIsAccountLidFieldMigrated` pref; `false` is
    /// reserved for pair-success, where a fresh pairing must not inherit the
    /// previous account's migration state.
    SetLidMigrated(bool),
    /// Record or withdraw the server's `<ib><client_expiration>` deadline for
    /// the running build. Decided by [`crate::store::device::ServerClientExpiration::decide`];
    /// this command only stores what that returned.
    SetServerClientExpiration(Option<crate::store::device::ServerClientExpiration>),
    /// Install a freshly rotated signed pre-key (WA Web `RotateKeyJob`). Sets
    /// the current key trio and stamps the rotation clock in one command so the
    /// key and its cadence baseline can never be observed split.
    SetSignedPreKey {
        key_pair: KeyPair,
        id: u32,
        signature: [u8; 64],
        rotation_ms: i64,
    },
    /// Seed the rotation cadence baseline without touching the key. Used once
    /// for devices upgraded in with `last_signed_pre_key_rotation_ms == 0`, so
    /// the first rotation is scheduled a full interval out rather than firing
    /// immediately on the next connect.
    SetSignedPreKeyRotationBaseline(i64),
    /// Set whether `readreceipts` privacy is `none`. `true` routes DM
    /// read/played receipts through the `*-self` types.
    SetReadReceiptsDisabled(bool),
    /// Record the account's disable-link-previews preference with the sync
    /// timestamp that established it. A write older than the stored one is
    /// ignored, so a re-sync replay cannot regress a newer choice.
    SetLinkPreviewsDisabled {
        disabled: bool,
        at_ms: i64,
    },
    /// Record the primary link-preview feature bits with their sync
    /// timestamp. Same older-write guard as the preference above.
    SetPrimaryLinkPreviewFlags {
        link_preview: bool,
        hq_thumbnail: bool,
        at_ms: i64,
    },
    /// Mark the one-time startup backfill for link-preview settings done,
    /// so accounts whose setting never existed do not resync every start.
    MarkLinkPreviewSettingsBootstrapped,
}

impl std::fmt::Debug for DeviceCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CompleteMobileRegistration { .. } => {
                f.write_str("CompleteMobileRegistration([REDACTED])")
            }
            Self::SetMobileSessionBinding(_) => f.write_str("SetMobileSessionBinding([REDACTED])"),
            Self::SetId(v) => f.debug_tuple("SetId").field(v).finish(),
            Self::SetLid(v) => f.debug_tuple("SetLid").field(v).finish(),
            Self::SetPushName(v) => f.debug_tuple("SetPushName").field(v).finish(),
            Self::SetAccount(v) => f.debug_tuple("SetAccount").field(v).finish(),
            Self::SetAppVersion(v) => f.debug_tuple("SetAppVersion").field(v).finish(),
            Self::SetDeviceProps(v) => f.debug_tuple("SetDeviceProps").field(v).finish(),
            Self::SetClientProfile(v) => f.debug_tuple("SetClientProfile").field(v).finish(),
            Self::SetPropsHash(v) => f.debug_tuple("SetPropsHash").field(v).finish(),
            Self::SetPreKeyWatermarks {
                next_pre_key_id,
                first_unupload_pre_key_id,
            } => f
                .debug_struct("SetPreKeyWatermarks")
                .field("next_pre_key_id", next_pre_key_id)
                .field("first_unupload_pre_key_id", first_unupload_pre_key_id)
                .finish(),
            Self::SetAdvSecretKey(_) => f.write_str("SetAdvSecretKey(..)"),
            Self::SetNctSalt(v) => f.debug_tuple("SetNctSalt").field(v).finish(),
            Self::SetNctSaltFromHistorySync(v) => {
                f.debug_tuple("SetNctSaltFromHistorySync").field(v).finish()
            }
            Self::SetStatusPrivacy(_) => f.write_str("SetStatusPrivacy(..)"),
            Self::SetServerCertChain(v) => f.debug_tuple("SetServerCertChain").field(v).finish(),
            Self::ClearServerCertChain => f.write_str("ClearServerCertChain"),
            Self::IncrementLoginCounter => f.write_str("IncrementLoginCounter"),
            Self::SetLidMigrated(v) => f.debug_tuple("SetLidMigrated").field(v).finish(),
            Self::SetServerClientExpiration(v) => {
                f.debug_tuple("SetServerClientExpiration").field(v).finish()
            }
            // Redact key material; only the id and cadence stamp are logged.
            Self::SetSignedPreKey {
                id, rotation_ms, ..
            } => f
                .debug_struct("SetSignedPreKey")
                .field("id", id)
                .field("rotation_ms", rotation_ms)
                .finish_non_exhaustive(),
            Self::SetSignedPreKeyRotationBaseline(v) => f
                .debug_tuple("SetSignedPreKeyRotationBaseline")
                .field(v)
                .finish(),
            Self::SetReadReceiptsDisabled(v) => {
                f.debug_tuple("SetReadReceiptsDisabled").field(v).finish()
            }
            Self::SetLinkPreviewsDisabled { disabled, at_ms } => f
                .debug_struct("SetLinkPreviewsDisabled")
                .field("disabled", disabled)
                .field("at_ms", at_ms)
                .finish(),
            Self::SetPrimaryLinkPreviewFlags {
                link_preview,
                hq_thumbnail,
                at_ms,
            } => f
                .debug_struct("SetPrimaryLinkPreviewFlags")
                .field("link_preview", link_preview)
                .field("hq_thumbnail", hq_thumbnail)
                .field("at_ms", at_ms)
                .finish(),
            Self::MarkLinkPreviewSettingsBootstrapped => f
                .debug_tuple("MarkLinkPreviewSettingsBootstrapped")
                .finish(),
        }
    }
}

pub fn apply_command_to_device(device: &mut Device, command: DeviceCommand) {
    apply_command_with_clock(device, command, crate::time::now_millis);
}

pub fn apply_command_to_device_at(device: &mut Device, command: DeviceCommand, now_millis: i64) {
    apply_command_with_clock(device, command, || now_millis);
}

fn apply_command_with_clock(
    device: &mut Device,
    command: DeviceCommand,
    now: impl FnOnce() -> i64,
) {
    match command {
        DeviceCommand::CompleteMobileRegistration { binding, pn, lid } => {
            device.mobile_session = Some(std::sync::Arc::new(binding));
            device.pn = Some(pn);
            device.lid = lid;
        }
        DeviceCommand::SetMobileSessionBinding(binding) => {
            device.mobile_session = Some(std::sync::Arc::new(binding));
        }
        DeviceCommand::SetId(id) => {
            device.pn = id;
        }
        DeviceCommand::SetLid(lid) => {
            device.lid = lid;
        }
        DeviceCommand::SetPushName(name) => {
            device.push_name = name;
        }
        DeviceCommand::SetAccount(account) => {
            device.account = account.map(std::sync::Arc::new);
        }
        DeviceCommand::SetAppVersion((p, s, t)) => {
            device.app_version_primary = p;
            device.app_version_secondary = s;
            device.app_version_tertiary = t;
            device.app_version_last_fetched_ms = now();
        }
        DeviceCommand::SetDeviceProps(override_) => {
            device.set_device_props(override_);
        }
        DeviceCommand::SetClientProfile(profile) => {
            device.set_client_profile(profile);
        }
        DeviceCommand::SetServerClientExpiration(expiration) => {
            device.server_client_expiration = expiration;
        }
        DeviceCommand::SetPropsHash(hash) => {
            device.props_hash = hash;
        }
        DeviceCommand::SetPreKeyWatermarks {
            next_pre_key_id,
            first_unupload_pre_key_id,
        } => {
            device.next_pre_key_id = next_pre_key_id;
            device.first_unupload_pre_key_id = first_unupload_pre_key_id;
        }
        DeviceCommand::SetAdvSecretKey(key) => {
            device.adv_secret_key = key;
        }
        DeviceCommand::SetNctSalt(salt) => {
            device.nct_salt = salt;
            device.nct_salt_sync_seen = true;
        }
        DeviceCommand::SetNctSaltFromHistorySync(salt) => {
            if !salt.is_empty() && !device.nct_salt_sync_seen && device.nct_salt.is_none() {
                device.nct_salt = Some(salt);
            }
        }
        DeviceCommand::SetStatusPrivacy(action) => {
            device.status_privacy = Some(std::sync::Arc::new(action));
        }
        DeviceCommand::SetServerCertChain(chain) => {
            device.server_cert_chain = Some(chain);
        }
        DeviceCommand::ClearServerCertChain => {
            device.server_cert_chain = None;
        }
        DeviceCommand::IncrementLoginCounter => {
            device.login_counter = device.login_counter.saturating_add(1);
        }
        DeviceCommand::SetLidMigrated(migrated) => {
            device.lid_migrated = migrated;
        }
        DeviceCommand::SetSignedPreKey {
            key_pair,
            id,
            signature,
            rotation_ms,
        } => {
            device.signed_pre_key = key_pair;
            device.signed_pre_key_id = id;
            device.signed_pre_key_signature = signature;
            device.last_signed_pre_key_rotation_ms = rotation_ms;
        }
        DeviceCommand::SetSignedPreKeyRotationBaseline(rotation_ms) => {
            device.last_signed_pre_key_rotation_ms = rotation_ms;
        }
        DeviceCommand::SetReadReceiptsDisabled(v) => {
            device.read_receipts_disabled = v;
        }
        DeviceCommand::SetLinkPreviewsDisabled { disabled, at_ms } => {
            device.record_link_previews_disabled(disabled, at_ms);
        }
        DeviceCommand::SetPrimaryLinkPreviewFlags {
            link_preview,
            hq_thumbnail,
            at_ms,
        } => {
            device.record_primary_link_preview_flags(link_preview, hq_thumbnail, at_ms);
        }
        DeviceCommand::MarkLinkPreviewSettingsBootstrapped => {
            device.primary_link_preview_flags |= 0b1000;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DeviceCommand, apply_command_to_device};
    use crate::store::Device;
    use crate::store::device::{CachedNoiseCert, CachedServerCertChain};

    fn dummy_chain() -> CachedServerCertChain {
        CachedServerCertChain {
            intermediate: CachedNoiseCert {
                key: [0x11; 32],
                not_before: 1_700_000_000,
                not_after: 1_900_000_000,
            },
            leaf: CachedNoiseCert {
                key: [0x22; 32],
                not_before: 1_700_000_100,
                not_after: 1_899_999_900,
            },
            signature_verified: false,
        }
    }

    #[test]
    fn set_server_cert_chain_populates_field() {
        let mut device = Device::new();
        assert!(device.server_cert_chain.is_none());

        let chain = dummy_chain();
        apply_command_to_device(
            &mut device,
            DeviceCommand::SetServerCertChain(chain.clone()),
        );
        assert_eq!(device.server_cert_chain, Some(chain));
    }

    #[test]
    fn clear_server_cert_chain_drops_field() {
        // Seed via the command path rather than mutating Device directly,
        // so that the test exercises the same single mutation surface used
        // in production (PersistenceManager::process_command -> apply_*).
        let mut device = Device::new();
        apply_command_to_device(
            &mut device,
            DeviceCommand::SetServerCertChain(dummy_chain()),
        );
        assert!(device.server_cert_chain.is_some(), "seed precondition");

        apply_command_to_device(&mut device, DeviceCommand::ClearServerCertChain);
        assert!(device.server_cert_chain.is_none());
    }

    #[test]
    fn set_then_clear_roundtrips() {
        let mut device = Device::new();
        let chain = dummy_chain();
        apply_command_to_device(
            &mut device,
            DeviceCommand::SetServerCertChain(chain.clone()),
        );
        assert_eq!(device.server_cert_chain.as_ref(), Some(&chain));
        apply_command_to_device(&mut device, DeviceCommand::ClearServerCertChain);
        assert!(device.server_cert_chain.is_none());
    }

    #[test]
    fn test_history_sync_salt_backfills_when_no_syncd_mutation_was_seen() {
        let mut device = Device::new();
        let salt = vec![1, 2, 3, 4];

        apply_command_to_device(
            &mut device,
            DeviceCommand::SetNctSaltFromHistorySync(salt.clone()),
        );

        assert_eq!(device.nct_salt, Some(salt));
        assert!(!device.nct_salt_sync_seen);
    }

    #[test]
    fn test_history_sync_salt_does_not_resurrect_after_remove() {
        let mut device = Device::new();

        apply_command_to_device(&mut device, DeviceCommand::SetNctSalt(None));
        apply_command_to_device(
            &mut device,
            DeviceCommand::SetNctSaltFromHistorySync(vec![9, 9, 9]),
        );

        assert_eq!(device.nct_salt, None);
        assert!(device.nct_salt_sync_seen);
    }

    #[test]
    fn test_history_sync_salt_does_not_overwrite_syncd_value() {
        let mut device = Device::new();
        let syncd_salt = vec![7, 8, 9];

        apply_command_to_device(
            &mut device,
            DeviceCommand::SetNctSalt(Some(syncd_salt.clone())),
        );
        apply_command_to_device(
            &mut device,
            DeviceCommand::SetNctSaltFromHistorySync(vec![1, 2, 3]),
        );

        assert_eq!(device.nct_salt, Some(syncd_salt));
        assert!(device.nct_salt_sync_seen);
    }

    #[test]
    fn increment_login_counter_bumps_and_saturates() {
        let mut device = Device::new();
        assert_eq!(device.login_counter, 0);

        apply_command_to_device(&mut device, DeviceCommand::IncrementLoginCounter);
        apply_command_to_device(&mut device, DeviceCommand::IncrementLoginCounter);
        assert_eq!(device.login_counter, 2);

        device.login_counter = i32::MAX;
        apply_command_to_device(&mut device, DeviceCommand::IncrementLoginCounter);
        assert_eq!(device.login_counter, i32::MAX);
    }

    #[test]
    fn set_lid_migrated_roundtrips() {
        let mut device = Device::new();
        assert!(!device.lid_migrated);

        apply_command_to_device(&mut device, DeviceCommand::SetLidMigrated(true));
        assert!(device.lid_migrated);

        // Reset happens only at pair time, so a fresh pairing does not
        // inherit the previous account's migration state.
        apply_command_to_device(&mut device, DeviceCommand::SetLidMigrated(false));
        assert!(!device.lid_migrated);
    }

    #[test]
    fn set_signed_pre_key_rotates_trio_and_stamps_clock() {
        use crate::libsignal::protocol::KeyPair;

        let mut device = Device::new();
        let old_kp_bytes = device.signed_pre_key.public_key.public_key_bytes().to_vec();
        let old_id = device.signed_pre_key_id;

        let new_kp = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        let new_pub = new_kp.public_key.public_key_bytes().to_vec();
        let sig = [7u8; 64];

        apply_command_to_device(
            &mut device,
            DeviceCommand::SetSignedPreKey {
                key_pair: new_kp,
                id: old_id + 1,
                signature: sig,
                rotation_ms: 1_234,
            },
        );

        assert_ne!(
            device.signed_pre_key.public_key.public_key_bytes().to_vec(),
            old_kp_bytes
        );
        assert_eq!(
            device.signed_pre_key.public_key.public_key_bytes(),
            &new_pub[..]
        );
        assert_eq!(device.signed_pre_key_id, old_id + 1);
        assert_eq!(device.signed_pre_key_signature, sig);
        assert_eq!(device.last_signed_pre_key_rotation_ms, 1_234);
    }

    #[test]
    fn set_rotation_baseline_leaves_key_untouched() {
        let mut device = Device::new();
        let key_before = device.signed_pre_key.public_key.public_key_bytes().to_vec();
        let id_before = device.signed_pre_key_id;
        let sig_before = device.signed_pre_key_signature;

        apply_command_to_device(
            &mut device,
            DeviceCommand::SetSignedPreKeyRotationBaseline(9_999),
        );

        assert_eq!(device.last_signed_pre_key_rotation_ms, 9_999);
        assert_eq!(
            device.signed_pre_key.public_key.public_key_bytes().to_vec(),
            key_before
        );
        assert_eq!(device.signed_pre_key_id, id_before);
        assert_eq!(device.signed_pre_key_signature, sig_before);
    }

    #[test]
    fn set_read_receipts_disabled_flips_field() {
        let mut device = Device::new();
        assert!(!device.read_receipts_disabled);

        apply_command_to_device(&mut device, DeviceCommand::SetReadReceiptsDisabled(true));
        assert!(device.read_receipts_disabled);

        apply_command_to_device(&mut device, DeviceCommand::SetReadReceiptsDisabled(false));
        assert!(!device.read_receipts_disabled);
    }

    #[test]
    fn set_link_previews_disabled_ignores_older_writes() {
        let mut device = Device::new();
        assert_eq!(device.link_previews_disabled, None);
        assert_eq!(device.primary_link_preview_support(), None);

        apply_command_to_device(
            &mut device,
            DeviceCommand::SetLinkPreviewsDisabled {
                disabled: true,
                at_ms: 1_700_000_000_000,
            },
        );
        assert_eq!(device.link_previews_disabled, Some(true));

        // A replayed older write must not regress the newer choice.
        apply_command_to_device(
            &mut device,
            DeviceCommand::SetLinkPreviewsDisabled {
                disabled: false,
                at_ms: 1_699_827_200_000,
            },
        );
        assert_eq!(device.link_previews_disabled, Some(true));

        apply_command_to_device(
            &mut device,
            DeviceCommand::SetLinkPreviewsDisabled {
                disabled: false,
                at_ms: 1_700_172_800_000,
            },
        );
        assert_eq!(device.link_previews_disabled, Some(false));

        apply_command_to_device(
            &mut device,
            DeviceCommand::SetPrimaryLinkPreviewFlags {
                link_preview: true,
                hq_thumbnail: true,
                at_ms: 1_700_864_000_000,
            },
        );
        assert_eq!(device.primary_link_preview_support(), Some((true, true)));
        apply_command_to_device(
            &mut device,
            DeviceCommand::SetPrimaryLinkPreviewFlags {
                link_preview: true,
                hq_thumbnail: false,
                at_ms: 1_700_172_800_000,
            },
        );
        assert_eq!(device.primary_link_preview_support(), Some((true, true)));
    }

    #[test]
    fn status_privacy_survives_device_serde_and_legacy_records() {
        use wa::sync_action_value::status_privacy_action::{CustomList, StatusDistributionMode};
        use waproto::whatsapp as wa;

        let mut device = Device::new();
        let action = {
            let mut proto = wa::sync_action_value::StatusPrivacyAction::default();
            proto.mode = Some(StatusDistributionMode::CUSTOM_LIST.into());
            proto.modes = vec![StatusDistributionMode::CLOSE_FRIENDS.into()];
            proto.user_jid = vec!["120363000000000042@lid".into()];
            proto.custom_lists = vec![{
                let mut proto = CustomList::default();
                proto.list_id = Some("friends".into());
                proto.user_jid = vec!["120363000000000043@lid".into()];
                proto
            }];
            proto
        };
        apply_command_to_device(&mut device, DeviceCommand::SetStatusPrivacy(action.clone()));
        let mut json = serde_json::to_value(&device).expect("serialize device");
        let restored: Device = serde_json::from_value(json.clone()).expect("restore device");
        assert_eq!(restored.status_privacy.as_deref(), Some(&action));

        json["status_privacy"] = serde_json::json!([]);
        let missing_mode: Device =
            serde_json::from_value(json.clone()).expect("ignore audience without mode");
        assert!(missing_mode.status_privacy.is_none());

        json["status_privacy"] = serde_json::json!([10, 255]);
        let malformed: Device =
            serde_json::from_value(json.clone()).expect("ignore malformed audience");
        assert!(malformed.status_privacy.is_none());

        json.as_object_mut().unwrap().remove("status_privacy");
        let legacy: Device = serde_json::from_value(json).expect("restore legacy device");
        assert!(legacy.status_privacy.is_none());
    }

    #[test]
    fn test_history_sync_empty_salt_is_ignored() {
        let mut device = Device::new();

        apply_command_to_device(
            &mut device,
            DeviceCommand::SetNctSaltFromHistorySync(vec![]),
        );

        assert_eq!(device.nct_salt, None);
        assert!(!device.nct_salt_sync_seen);
    }
}
