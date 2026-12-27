use super::*;
use wacore::companion_reg::CompanionQrPlatform;
use wacore::store::{MobileDeviceKeys, MobileSessionBinding};
use wacore::types::byte_roles::IdentityKeyBytes;
use waproto::protobuf::Message as _;
use waproto::whatsapp as wa;

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum MobileCompanionProvisionError {
    #[error("{0}")]
    Profile(#[from] MobileSessionError),
    #[error("{0}")]
    Store(#[from] crate::store::error::StoreError),
}

impl std::fmt::Debug for MobileCompanionProvisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// A native companion keeps the account's primary phone and learns its assigned
/// device number through the shared pairing flow. No phone registration runs.
pub struct MobileCompanionSession {
    pub(super) connection: MobileConnectionConfiguration,
    identity: RegistrationIdentity,
    device_props: Vec<u8>,
    qr_platform: CompanionQrPlatform,
    pairing_display: Option<String>,
}

#[bon::bon]
impl MobileCompanionSession {
    #[builder(start_fn = builder, finish_fn = build)]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        environment: MobileEnvironment,
        profile: MobileLoginProfile,
        options: MobileLoginOptions,
        identity: RegistrationIdentity,
        device_props: wa::DeviceProps,
        qr_platform: CompanionQrPlatform,
        prologue: MobileNoisePrologue,
        ephemeral_keys: Arc<dyn MobileEphemeralKeyProvider>,
    ) -> Result<Self, MobileSessionError> {
        if options.device().is_some() {
            return Err(MobileSessionError::InvalidProfile(
                "companion device is assigned by pairing",
            ));
        }
        options.validate()?;
        profile.validate_companion_props(&device_props)?;
        let connection = MobileConnectionConfiguration::new(
            environment,
            profile,
            options,
            prologue,
            ephemeral_keys,
        )?;
        connection.stored_platform()?;
        Ok(Self {
            connection,
            identity,
            device_props: waproto::codec::device_props_to_vec(&device_props),
            qr_platform,
            pairing_display: None,
        })
    }

    pub fn binding(&self) -> Result<MobileSessionBinding, MobileSessionError> {
        MobileSessionBinding::companion(
            self.connection.environment.binding().hash(),
            self.identity.hash(),
            self.connection.stored_platform()?,
            self.connection.profile.companion_installation_binding(),
        )
        .map_err(|_| MobileSessionError::InvalidProfile("companion binding"))
    }

    /// Initialize a fresh dedicated namespace with supplied keys. An interrupted
    /// write may already be durable; restore that namespace rather than resending
    /// initialization or generating replacement credentials.
    pub async fn provision(
        &self,
        backend: Arc<dyn crate::store::Backend>,
        keys: MobileDeviceKeys,
    ) -> Result<(), MobileCompanionProvisionError> {
        let device = keys.into_device(self.binding()?)?;
        self.encode_payload(&device)?;
        backend.initialize_mobile_device(&device).await?;
        Ok(())
    }

    pub fn with_login_options_provider(
        mut self,
        provider: Arc<dyn MobileLoginOptionsProvider>,
    ) -> Self {
        self.connection.options_provider = Some(provider);
        self
    }

    pub fn with_media_http_profile(
        mut self,
        profile: Arc<wacore::download::MobileMediaHttpProfile>,
    ) -> Self {
        self.connection.media_http_profile = Some(profile);
        self
    }

    pub fn with_certificate_expiry_policy(
        mut self,
        policy: wacore::mobile::MobileCertificateExpiryPolicy,
    ) -> Self {
        self.connection.trust = self.connection.trust.with_expiry_policy(policy);
        self
    }

    pub fn environment(&self) -> &MobileEnvironment {
        &self.connection.environment
    }
    pub fn profile(&self) -> &MobileLoginProfile {
        &self.connection.profile
    }
    pub fn device_props(&self) -> Result<wa::DeviceProps, MobileSessionError> {
        Ok(waproto::codec::device_props_decode(&self.device_props)?)
    }
    pub fn qr_platform(&self) -> CompanionQrPlatform {
        self.qr_platform
    }

    pub fn with_pairing_display(mut self, display: String) -> Result<Self, MobileSessionError> {
        if display.trim().is_empty() || display.len() > 256 || display.chars().any(char::is_control)
        {
            return Err(MobileSessionError::InvalidProfile("native pairing display"));
        }
        self.pairing_display = Some(display);
        Ok(self)
    }

    pub(crate) fn pairing_metadata(
        &self,
        options: &wacore::pair_code::PairCodeOptions,
    ) -> Result<(CompanionQrPlatform, &str), MobileSessionError> {
        if options
            .platform_id
            .is_some_and(|platform| platform.wire_byte() != self.qr_platform.wire_byte())
            || options
                .display_os
                .as_deref()
                .is_some_and(|os| !os.trim().is_empty())
        {
            return Err(MobileSessionError::InvalidProfile(
                "native pairing profile override",
            ));
        }
        let display = self
            .pairing_display
            .as_deref()
            .ok_or(MobileSessionError::InvalidProfile(
                "native pairing display required",
            ))?;
        Ok((self.qr_platform, display))
    }
    pub fn prologue(&self) -> MobileNoisePrologue {
        self.connection.prologue
    }
    pub fn trust(&self) -> MobileNoiseTrust {
        self.connection.trust
    }
    pub fn media_http_profile(&self) -> Option<&wacore::download::MobileMediaHttpProfile> {
        self.connection.media_http_profile.as_deref()
    }
    pub fn fresh_ephemeral_key(&self) -> Result<KeyPair, MobileSessionError> {
        self.connection.ephemeral_keys.generate()
    }

    pub fn encode_payload(&self, device: &Device) -> Result<Vec<u8>, MobileSessionError> {
        self.validate_device(device)?;
        self.encode_options(device, &self.connection.options)
    }

    pub fn encode_attempt_payload(
        &self,
        device: &Device,
        zero_based_attempt: u32,
    ) -> Result<Vec<u8>, MobileSessionError> {
        self.validate_device(device)?;
        self.encode_options(
            device,
            &self
                .connection
                .attempt_options(device, zero_based_attempt)?,
        )
    }

    fn encode_options(
        &self,
        device: &Device,
        options: &MobileLoginOptions,
    ) -> Result<Vec<u8>, MobileSessionError> {
        Ok(waproto::codec::client_payload_to_vec(
            &self.connection.profile.build_companion_payload(
                device,
                &self.device_props()?,
                options,
            )?,
        ))
    }

    pub fn validate_device(&self, device: &Device) -> Result<(), MobileSessionError> {
        self.connection
            .validate_binding(device, self.identity, StoredMobileRole::Companion)?;
        match (&device.pn, &device.account) {
            (None, None) => Ok(()),
            (Some(jid), Some(identity)) => Self::validate_account_identity(device, jid, identity),
            _ => Err(MobileSessionError::InvalidProfile(
                "partial companion credentials",
            )),
        }
    }

    pub(crate) fn validate_pairing_identity(
        &self,
        device: &Device,
        jid: &wacore_binary::Jid,
        lid: Option<&wacore_binary::Jid>,
        identity: &wa::ADVSignedDeviceIdentity,
    ) -> Result<(), MobileSessionError> {
        self.validate_device(device)?;
        device
            .validate_mobile_session_update(&self.binding()?, Some(jid), lid)
            .map_err(|_| MobileSessionError::InvalidProfile("paired companion identity"))?;
        Self::validate_account_identity(device, jid, identity)
    }

    fn validate_account_identity(
        device: &Device,
        jid: &wacore_binary::Jid,
        identity: &wa::ADVSignedDeviceIdentity,
    ) -> Result<(), MobileSessionError> {
        if identity
            .try_encoded_len()
            .map_err(|_| MobileSessionError::SizeLimit)?
            > 16 * 1024
        {
            return Err(MobileSessionError::SizeLimit);
        }
        let bytes = waproto::codec::adv_signed_device_identity_to_vec(identity);
        if wacore::adv::validate_adv_with_identity_key(
            &bytes,
            &IdentityKeyBytes::from_bytes(*device.identity_key.public_key.public_key_bytes()),
            None,
            jid,
        ) != wacore::adv::AdvValidation::Valid
        {
            return Err(MobileSessionError::InvalidProfile(
                "companion account identity",
            ));
        }
        Ok(())
    }
}

impl wacore::stats::HeapSize for MobileCompanionSession {
    fn heap_bytes(&self) -> usize {
        self.connection.heap_bytes()
            + self.device_props.capacity()
            + self.pairing_display.as_ref().map_or(0, String::capacity)
    }
}

#[cfg(test)]
impl MobileCompanionSession {
    pub(crate) fn synthetic_fixture() -> (Self, MobileDeviceKeys) {
        let device = Device::new();
        (
            tests::configuration(&device, "native-companion-runtime"),
            tests::supplied_keys(device),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::traits::DeviceStore as _;
    use wacore::store::{DeviceCommand, InMemoryBackend};

    #[test]
    fn native_companion_rejects_static_invalid_options_before_provisioning() {
        let (session, _) = MobileCompanionSession::synthetic_fixture();
        let result = MobileCompanionSession::builder()
            .environment(session.environment().clone())
            .profile(session.profile().clone())
            .options(MobileLoginOptions::builder().push_name(" ".into()).build())
            .identity(session.identity)
            .device_props(session.device_props().unwrap())
            .qr_platform(session.qr_platform())
            .prologue(session.prologue())
            .ephemeral_keys(session.connection.ephemeral_keys.clone())
            .build();
        assert!(matches!(
            result,
            Err(MobileSessionError::InvalidProfile("push_name"))
        ));
    }

    pub(super) fn configuration(device: &Device, environment: &str) -> MobileCompanionSession {
        let source = super::super::tests::config(device, environment);
        let mut version = wa::device_props::AppVersion::default();
        version.primary = Some(2);
        version.secondary = Some(26);
        version.tertiary = Some(1);
        let mut props = wa::DeviceProps::default();
        props.os = Some("Synthetic mobile".into());
        props.version = waproto::protobuf::MessageField::some(version);
        props.platform_type = Some(wa::device_props::PlatformType::ANDROID_PHONE);
        MobileCompanionSession::builder()
            .environment(source.environment().clone())
            .profile(source.profile().clone())
            .options(
                MobileLoginOptions::builder()
                    .passive(false)
                    .pull(false)
                    .build(),
            )
            .identity(source.identity)
            .device_props(props)
            .qr_platform(CompanionQrPlatform::ANDROID_PHONE)
            .prologue(source.prologue())
            .ephemeral_keys(source.connection.ephemeral_keys.clone())
            .build()
            .unwrap()
    }

    pub(super) fn supplied_keys(device: Device) -> MobileDeviceKeys {
        MobileDeviceKeys {
            registration_id: device.registration_id,
            noise_key: device.noise_key,
            identity_key: device.identity_key,
            signed_pre_key: device.signed_pre_key,
            signed_pre_key_id: device.signed_pre_key_id,
            signed_pre_key_signature: device.signed_pre_key_signature,
            adv_secret_key: device.adv_secret_key,
        }
    }

    #[tokio::test]
    async fn oversized_first_payload_cannot_leave_provisioned_keys() {
        let (source, keys) = MobileCompanionSession::synthetic_fixture();
        let mut props = source.device_props().unwrap();
        props.device_name = Some("x".repeat(64 * 1024));
        let excess = props.try_encoded_len().unwrap() as usize - 64 * 1024;
        props
            .device_name
            .as_mut()
            .unwrap()
            .truncate(64 * 1024 - excess);
        assert_eq!(props.try_encoded_len().unwrap(), 64 * 1024);
        let session = MobileCompanionSession::builder()
            .environment(source.environment().clone())
            .profile(source.profile().clone())
            .options(MobileLoginOptions::default())
            .identity(source.identity)
            .device_props(props)
            .qr_platform(source.qr_platform())
            .prologue(source.prologue())
            .ephemeral_keys(source.connection.ephemeral_keys.clone())
            .build()
            .unwrap();
        let backend = Arc::new(InMemoryBackend::new());
        assert!(matches!(
            session.provision(backend.clone(), keys).await,
            Err(MobileCompanionProvisionError::Profile(
                MobileSessionError::SizeLimit
            ))
        ));
        assert!(backend.load().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn native_companion_provision_is_durable_and_never_replaces_existing_keys() {
        let device = Device::new();
        let session = configuration(&device, "native-companion");
        let keys = supplied_keys(device);
        let expected = keys.noise_key.public_key;
        let backend = Arc::new(InMemoryBackend::new());
        session
            .provision(backend.clone(), keys.clone())
            .await
            .unwrap();
        let restored = backend.load().await.unwrap().unwrap();
        assert_eq!(restored.noise_key.public_key, expected);
        assert_eq!(
            restored.mobile_session.as_ref().unwrap().role,
            StoredMobileRole::Companion
        );
        assert!(restored.pn.is_none());
        assert!(restored.account.is_none());
        let payload =
            waproto::codec::client_payload_decode(&session.encode_payload(&restored).unwrap())
                .unwrap();
        assert!(payload.device_pairing_data.is_set());
        assert_eq!(payload.username, None);
        assert!(session.provision(backend.clone(), keys).await.is_err());
        assert_eq!(
            backend.load().await.unwrap().unwrap().noise_key.public_key,
            expected
        );
        assert!(
            configuration(&restored, "other-native-environment")
                .validate_device(&restored)
                .is_err()
        );
    }

    #[tokio::test]
    async fn native_companion_reconnect_requires_the_paired_identity_proof() {
        use rand::SeedableRng;
        use wacore::mobile::primary::{
            AdvDefaultEncoding, IdentityParameters, build_signed_companion_identity,
        };
        use wacore::pair::{DeviceState, PairUtils};
        let device = Device::new();
        let session = configuration(&device, "paired-native-companion");
        let backend = Arc::new(InMemoryBackend::new());
        session
            .provision(backend.clone(), supplied_keys(device))
            .await
            .unwrap();
        let persistence = crate::store::persistence_manager::PersistenceManager::new(backend)
            .await
            .unwrap();
        let snapshot = persistence.get_device_snapshot();
        let mut rng = rand::rngs::StdRng::seed_from_u64(2171);
        let primary = KeyPair::generate(&mut rng);
        let signed = build_signed_companion_identity(
            &primary,
            &IdentityKeyBytes::from_bytes(*snapshot.identity_key.public_key.public_key_bytes()),
            &snapshot.adv_secret_key,
            &IdentityParameters {
                raw_id: 5,
                timestamp_seconds: 100,
                key_index: 1,
                valid_indexes: &[0, 1],
                default_encoding: AdvDefaultEncoding::Omit,
            },
            &mut rng,
        )
        .unwrap();
        let (proof, _) = PairUtils::do_pair_crypto(
            &DeviceState {
                identity_key: snapshot.identity_key.clone(),
                noise_key: snapshot.noise_key.clone(),
                adv_secret_key: snapshot.adv_secret_key,
            },
            signed.device_identity.as_slice(),
        )
        .unwrap();
        let account = waproto::codec::adv_signed_device_identity_decode(&proof).unwrap();
        for command in [
            DeviceCommand::SetAccount(Some(account.clone())),
            DeviceCommand::SetId(Some("99910000000:7@s.whatsapp.net".parse().unwrap())),
            DeviceCommand::SetLid(Some("99900000000:7@lid".parse().unwrap())),
        ] {
            persistence.process_command(command).await;
        }
        persistence.flush().await.unwrap();
        let payload = waproto::codec::client_payload_decode(
            &session
                .encode_payload(&persistence.get_device_snapshot())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(payload.username, Some(99_910_000_000));
        assert_eq!(payload.device, Some(7));
        assert!(payload.device_pairing_data.is_unset());
        let mut altered = account;
        altered.device_signature.as_mut().unwrap()[0] ^= 1;
        persistence
            .process_command(DeviceCommand::SetAccount(Some(altered)))
            .await;
        assert!(
            session
                .validate_device(&persistence.get_device_snapshot())
                .is_err()
        );
    }
}
