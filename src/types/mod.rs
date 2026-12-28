// Re-export from wacore for compatibility
pub use wacore::types::*;

// Local type definitions
pub mod connect_admission;
pub mod decrypt_failure_admission;
pub mod durability_hook;
pub mod enc_handler;
pub mod group_notification_durability;
#[cfg(feature = "generated-group-notifications")]
pub mod group_notification_facts;
pub mod history_sync_admission;
pub mod history_sync_durability;
pub mod retry_admission;

pub(crate) mod byte_role_exports {
    pub use wacore::types::byte_roles::{
        AdvSecretKey, AppStateKeyData, AppStateKeyFingerprint, AppStateKeyId, AudioWaveform,
        BootstrapMessageHash, CallKey, CaptchaAudio, CaptchaImage, CompanionInstallationId,
        CredentialId, DeviceIdentityBytes, EdgeRoutingInfo, EnvironmentHash, ExperienceId,
        GroupEpochKey, GroupMetadataBlobDigest, GroupRetirementToken, HbhKey, HbhMasterKey,
        HbhMasterSalt, HistoryPayloadHash, IdentityKeyBytes, JpegThumbnail, KyberPreKeySignature,
        KyberPublicKey, LidHash, MediaKeyFingerprint, MobileIdentityHash, MobileNoiseRoot,
        MobilePrimaryState, MobileRegistrationCheckpoint, MobileRegistrationContext,
        MobileRegistrationKey, MobileStaticKey, NctSalt, NewsletterRcat, NoiseCertKey,
        NoiseClientFinish, OnDemandHistoryDigest, OneTimePreKeyPublicKey, OwnDevicesPlaintext,
        PairDevicePemKey, PhoneHash, PollOptionHash, PreKeyBundleHash, ProfilePictureBytes,
        RecipientPlaintext, RegistrationAttemptContext, RegistrationProfileFingerprint, RelayKey,
        RelayToken, ShortcakeIv, SignalBaseKey, SignedKeyIndexBytes, SignedPreKeyPublicKey,
        SignedPreKeySignature, SrtpAuthKey, SrtpCipherKey, SrtpSalt, StreamingSidecar,
        VoipAuthToken, VoipIntegrityKey, WrappedEphemeralKey,
    };
}
