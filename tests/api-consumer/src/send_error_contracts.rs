//! How a downstream caller classifies a group or status send refused by the
//! primary sender-key distribution gate. The refusing error is built with
//! the `wacore` `test-util` constructor, which this crate enables only in
//! its `contracts` test profile, so the classification is exercised with no
//! live send and no always-on fixture in an ordinary consumer profile.
use whatsapp_rust::SendError;
use wacore::error::BoxedErrorSource;
use wacore::send::{
    GroupStanzaError, RequiredDistributionCause, RequiredSenderKeyDistributionError,
};

/// Convert the typed wacore refusal the way the client send path does.
pub fn refusal_send_error(
    cause: RequiredDistributionCause,
    stale_device_users: Vec<String>,
) -> SendError {
    let failure = RequiredSenderKeyDistributionError::new_for_test(cause, stale_device_users);
    GroupStanzaError::RequiredDistribution(BoxedErrorSource::new(failure)).into()
}

/// The stale users named by a refusal, when the error carries one.
pub fn stale_users_of(error: &SendError) -> Option<Vec<String>> {
    let SendError::RequiredSenderKeyDistribution(failure) = error else {
        return None;
    };
    Some(failure.stale_device_users().to_vec())
}

/// Every send failure this crate can return, matched without a wildcard.
///
/// The match has no catch-all arm on purpose. Removing `#[non_exhaustive]`
/// from `SendError` closed the set, so a new variant the consumer has not
/// classified is a compile error here, not a silent fall-through at runtime.
pub fn classify_send_error(error: &SendError) -> &'static str {
    use whatsapp_rust::error::InvalidSendRequest;
    match error {
        SendError::MessageRef(_) => "message_ref",
        SendError::InvalidSecret(_) => "invalid_secret",
        SendError::Client(_) => "client",
        SendError::NotLoggedIn => "not_logged_in",
        SendError::Iq(_) => "iq",
        SendError::InvalidRequest(reason) => match reason {
            InvalidSendRequest::MissingKeyField(_) => "invalid_request_missing_key_field",
            InvalidSendRequest::InvalidKeyFieldValue { .. } => "invalid_request_bad_key_field",
            InvalidSendRequest::EmptyField(_) => "invalid_request_empty_field",
            InvalidSendRequest::WrongChatKind { .. } => "invalid_request_wrong_chat",
            InvalidSendRequest::InvalidRecipient { .. } => "invalid_request_recipient",
            InvalidSendRequest::MissingMaterial(_) => "invalid_request_missing_material",
            InvalidSendRequest::InvalidArgument(_) => "invalid_request_argument",
            InvalidSendRequest::StaleGroupHistory(_) => "invalid_request_stale_history",
        },
        SendError::StatusRecipients(_) => "status_recipients",
        SendError::SenderKeyCache(_) => "sender_key_cache",
        SendError::Store(_) => "store",
        SendError::NoRecipientDevice(_) => "no_recipient_device",
        SendError::PrimaryDeviceRejected(_) => "primary_device_rejected",
        SendError::AudienceCapacity(_) => "audience_capacity",
        SendError::RequiredSenderKeyDistribution(_) => "required_distribution",
        SendError::RecipientNoLid(_) => "recipient_no_lid",
        SendError::Reaction(_) => "reaction",
        SendError::Addon(_) => "addon",
        SendError::SignalMaintenance(_) => "signal_maintenance",
        SendError::Preparation(_) => "preparation",
        SendError::DirectStanza(_) => "direct_stanza",
        SendError::GroupStanza(_) => "group_stanza",
        SendError::PeerStanza(_) => "peer_stanza",
        SendError::SessionSetup(_) => "session_setup",
        SendError::Signal(_) => "signal",
        SendError::DeviceIdentity(_) => "device_identity",
        SendError::PairwiseRetry(_) => "pairwise_retry",
        SendError::Decode(_) => "decode",
        SendError::BotMessage(_) => "bot_message",
        SendError::DeviceSync(_) => "device_sync",
        SendError::SenderKeyReset(_) => "sender_key_reset",
        SendError::RetryPreparation(_) => "retry_preparation",
        SendError::GroupQuery(_) => "group_query",
        SendError::SessionEnsure(_) => "session_ensure",
    }
}

/// Every client-download failure, matched without a wildcard.
pub fn classify_client_download_error(
    error: &whatsapp_rust::download::ClientDownloadError,
) -> &'static str {
    use whatsapp_rust::download::ClientDownloadError;
    match error {
        ClientDownloadError::ResourcePolicy(_) => "resource_policy",
        ClientDownloadError::ReferenceRejected(_) => "reference_rejected",
        ClientDownloadError::HostsUnreachable(_) => "hosts_unreachable",
        ClientDownloadError::WriterIo(_) => "writer_io",
        ClientDownloadError::NoHosts => "no_hosts",
        ClientDownloadError::NoHostsAfterRefresh(_) => "no_hosts_after_refresh",
        ClientDownloadError::Preparation(_) => "preparation",
        ClientDownloadError::MediaSession { .. } => "media_session",
        ClientDownloadError::WriterCleanup { .. } => "writer_cleanup",
    }
}

/// Every sessionless-download failure, matched without a wildcard. There is
/// deliberately no preparation-shaped hole left for a new failure to hide in.
pub fn classify_media_download_error(
    error: &whatsapp_rust::download::MediaDownloadError,
) -> &'static str {
    use whatsapp_rust::download::MediaDownloadError;
    match error {
        MediaDownloadError::ResourcePolicy(_) => "resource_policy",
        MediaDownloadError::ReferenceRejected(_) => "reference_rejected",
        MediaDownloadError::HostsUnreachable(_) => "hosts_unreachable",
        MediaDownloadError::WriterIo(_) => "writer_io",
        MediaDownloadError::NoHosts => "no_hosts",
        MediaDownloadError::Preparation(_) => "preparation",
        MediaDownloadError::NoHostsAfterRefresh(_) => "no_hosts_after_refresh",
        MediaDownloadError::WriterCleanup { .. } => "writer_cleanup",
    }
}

/// Every upload failure, matched without a wildcard.
pub fn classify_upload_error(error: &whatsapp_rust::ClientUploadError) -> &'static str {
    use whatsapp_rust::ClientUploadError;
    match error {
        ClientUploadError::Profile(_) => "profile",
        ClientUploadError::Encryption(_) => "encryption",
        ClientUploadError::Session(_) => "session",
        ClientUploadError::Http(_) => "http",
        ClientUploadError::SourceIo(_) => "source_io",
        ClientUploadError::Response(_) => "response",
        ClientUploadError::Status(_) => "status",
        ClientUploadError::NoHosts => "no_hosts",
        ClientUploadError::AllHostsFailed => "all_hosts_failed",
    }
}

/// Every connect failure, matched without a wildcard.
pub fn classify_connect_error(error: &whatsapp_rust::ConnectError) -> &'static str {
    use whatsapp_rust::ConnectError;
    match error {
        #[cfg(feature = "mobile-core")]
        ConnectError::Persistence(_) => "persistence",
        #[cfg(feature = "mobile-core")]
        ConnectError::PrimaryMobile(_) => "primary_mobile",
        ConnectError::InvalidSessionRole => "invalid_session_role",
        ConnectError::AlreadyConnected => "already_connected",
        ConnectError::NotActivated => "not_activated",
        ConnectError::Shutdown => "shutdown",
        ConnectError::Paused => "paused",
        ConnectError::Timeout { .. } => "timeout",
        ConnectError::Version(_) => "version",
        ConnectError::Transport(_) => "transport",
        ConnectError::Handshake(_) => "handshake",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use whatsapp_rust::ErrorChainExt;
    use wacore::client::context::SendContextError;
    use wacore::request::ServerErrorCode;
    use wacore::send::{DeviceEncryptionError, DmStanzaError, NoRecipientDeviceError};

    #[test]
    fn a_distribution_refusal_is_its_own_variant_with_its_stale_list() {
        let error = refusal_send_error(
            RequiredDistributionCause::PrimaryIncomplete {
                encrypted: 0,
                required: 1,
            },
            vec!["5511000000099".to_string()],
        );
        assert!(matches!(error, SendError::RequiredSenderKeyDistribution(_)));
        assert_eq!(
            stale_users_of(&error),
            Some(vec!["5511000000099".to_string()])
        );
    }

    #[test]
    fn a_batch_406_stays_classified_through_the_send_error() {
        let error = refusal_send_error(
            RequiredDistributionCause::Device(BoxedErrorSource::new(
                DeviceEncryptionError::Resolver(SendContextError::Server(ServerErrorCode {
                    code: 406,
                    text: "not-acceptable".to_string(),
                    error_type: None,
                    backoff: None,
                })),
            )),
            vec!["5511000000099".to_string()],
        );
        assert!(matches!(error, SendError::RequiredSenderKeyDistribution(_)));
        assert_eq!(
            error.server_rejection().map(|rejection| rejection.code),
            Some(406)
        );
        assert_eq!(error.http_status(), None);
    }

    #[test]
    fn counts_and_a_concrete_primary_source_classify_together() {
        use wacore::libsignal::protocol::SignalProtocolError;

        let failure = RequiredSenderKeyDistributionError::new_for_test_with_primary_source(
            RequiredDistributionCause::PrimaryIncomplete {
                encrypted: 0,
                required: 1,
            },
            vec!["5511000000099".to_string()],
            DeviceEncryptionError::Encrypt {
                address: "5511000000099:0".to_string(),
                source: SignalProtocolError::InvalidArgument("fixture".to_string()),
            },
        );
        let error: SendError =
            wacore::send::GroupStanzaError::RequiredDistribution(BoxedErrorSource::new(failure))
                .into();
        assert!(matches!(error, SendError::RequiredSenderKeyDistribution(_)));
        assert_eq!(
            stale_users_of(&error),
            Some(vec!["5511000000099".to_string()])
        );
        assert!(
            error
                .sources()
                .any(|source| source.is::<DeviceEncryptionError>()),
            "the concrete primary failure is in the chain"
        );
        assert!(
            error
                .sources()
                .any(|source| source.is::<SignalProtocolError>()),
            "the Signal failure under it is in the chain"
        );
    }

    #[test]
    fn invalid_request_reason_is_typed_for_callers() {
        let error = SendError::InvalidRequest(whatsapp_rust::InvalidSendRequest::EmptyField(
            whatsapp_rust::EmptyField::MessageId,
        ));
        assert_eq!(classify_send_error(&error), "invalid_request_empty_field");
        assert!(error.to_string().contains("message ID must not be empty"));

        let error = SendError::from(wacore::send::GroupStanzaError::GroupEncrypt(
            wacore::error::BoxedErrorSource::new(
                wacore::libsignal::protocol::SignalProtocolError::InvalidArgument(
                    "fixture".to_string(),
                ),
            ),
        ));
        assert_eq!(classify_send_error(&error), "group_stanza");
        assert!(
            error
                .sources()
                .any(|source| source.is::<wacore::libsignal::protocol::SignalProtocolError>())
        );
    }

    #[test]
    fn dm_and_transport_errors_keep_their_classification() {
        let dm: SendError = DmStanzaError::NoRecipient(NoRecipientDeviceError::Unresolved).into();
        assert!(matches!(dm, SendError::NoRecipientDevice(_)));
        assert_eq!(stale_users_of(&dm), None);

        let transport =
            SendError::from(whatsapp_rust::ClientError::NotConnected);
        assert!(matches!(
            transport,
            SendError::Client(whatsapp_rust::ClientError::NotConnected)
        ));
        assert!(transport.is_transport_unavailable());
    }
}
