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
