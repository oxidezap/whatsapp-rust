use crate::client::Client;
use crate::features::{
    GroupHistorySendContext, MessageRetransmission, RetryRequestError, same_exact_jid,
    same_participant_jid,
};
use crate::message::RetryReason;
use crate::send::{AudienceCapacityUnavailable, SendError};
use crate::types::events::Receipt;
use log::{debug, info, warn};
use wacore::types::message::MessageCategory;
use wacore_binary::diagnostics::ObservedId;

use std::sync::Arc;
use wacore::iq::prekeys::{OneTimePreKeyNode, SignedPreKeyNode};
use wacore::libsignal::protocol::{PreKeyBundle, PublicKey};
use wacore::protocol::ProtocolNode;
use wacore::protocol::retry::{MAX_RETRY_COUNT, MIN_RETRY_FOR_BASE_KEY_CHECK};
use wacore::types::jid::{JidExt, same_account_user};
use wacore_binary::JidExt as _;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, Node, NodeContent, OwnedNodeRef};
use wacore_binary::{NodeContentRef, NodeRef};
use waproto::whatsapp as wa;

/// Helper to extract bytes content from a Node (used in tests).
#[cfg(test)]
fn get_bytes_content(node: &Node) -> Option<&[u8]> {
    match &node.content {
        Some(NodeContent::Bytes(b)) => Some(b.as_slice()),
        _ => None,
    }
}

/// Helper to extract bytes content from a NodeRef.
fn get_bytes_content_ref<'a>(node: &'a NodeRef<'_>) -> Option<&'a [u8]> {
    match node.content.as_ref() {
        Some(NodeContentRef::Bytes(b)) => Some(b.as_ref()),
        _ => None,
    }
}

#[cfg(test)]
use wacore::protocol::retry::RECREATE_SESSION_TIMEOUT;
use wacore::protocol::retry::{
    BaseKeyAction, base_key_action, registration_mismatch, session_recreation,
};

pub(crate) use wacore::session_engine::retry::RetransmissionRoute;

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum RetryPrepareError {
    #[error("history retransmission requires its group route")]
    HistoryRequiresGroupRoute,
    #[error("nested group history payloads cannot be retransmitted")]
    HistoryNestedPayloadNotAllowed,
    #[error("group history retransmission provenance is unavailable")]
    HistoryProvenanceUnavailable,
    #[error("group history retransmission account does not match original sender")]
    HistoryOwnerMismatch,
    #[error("group history retransmission payload does not match recorded kind")]
    HistoryPayloadKindMismatch,
    #[error("group history retransmission is no longer authorized: {0:?}")]
    HistoryUnauthorized(crate::GroupHistorySkipReason),
    #[error("group history bundle no longer fits current count and time-window limits")]
    HistoryBundleOutsideLimits,
    #[error("history retransmission lacks audience metadata")]
    HistoryLacksAudienceMetadata,
    #[error("history retransmission requester is outside the authorized audience")]
    HistoryRequesterUnauthorized,
    #[error("history notice retransmission requires current group members")]
    HistoryNoticeRequiresGroupMembers,
    #[error("history retransmission policy changed: {0:?}")]
    HistoryPolicyChanged(crate::GroupHistorySkipReason),
    #[error("history retransmission recipient left the group")]
    HistoryRecipientLeftGroup,
    #[error("history bundle expired before retransmission")]
    HistoryBundleExpired,
    #[error("connection changed while preparing history retransmission")]
    HistoryConnectionChanged,
    #[error("timed out waiting for group routing during history retransmission")]
    HistoryRoutingTimeout,
    #[error("cannot retransmit status without a device LID")]
    StatusMissingDeviceLid,
    #[error("cannot retransmit a status to the sending device itself")]
    StatusTargetIsSelf,
    #[error("group retry addressing metadata unavailable")]
    GroupRoutingUnavailable,
    #[error("timed out waiting to enqueue a group retry")]
    GroupRetryQueueTimeout,
    #[error("group retransmission requester is not a verified recipient")]
    GroupRecipientUnauthorized,
}

impl std::fmt::Debug for RetryPrepareError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[derive(thiserror::Error)]
pub(crate) enum RetryKeyBundleError {
    #[error("<keys> child missing from retry receipt")]
    MissingKeysChild,
    #[error("regular retry key bundle missing one-time prekey")]
    MissingOneTimePreKey,
    #[error("Invalid registration ID in retry receipt")]
    InvalidRegistrationId,
    #[error("{0}")]
    CachedAdvIdentity(#[from] crate::prekeys::CachedAdvIdentityError),
    #[error("{0}")]
    Signal(#[from] wacore::libsignal::protocol::SignalProtocolError),
    #[error(
        "Registration ID changed for peer device {address} (was {previous}, now {current}). \
         This may indicate the device was reinstalled."
    )]
    PeerRegistrationIdChanged {
        address: String,
        previous: u32,
        current: u32,
    },
    #[error("Missing identity key in retry receipt")]
    MissingIdentityKey,
    #[error("identity key in retry receipt is not 32 bytes")]
    IdentityKeyNot32Bytes,
    #[error("{0}")]
    AdvBootstrap(#[from] crate::prekeys::AdvBootstrapError),
    #[error("device-identity ADV validation failed for companion {0}")]
    CompanionAdvValidationFailed(String),
    #[error("retry companion account identity unavailable")]
    CompanionAccountIdentityUnavailable,
    #[error("retry companion key bundle omits device identity")]
    CompanionOmitsDeviceIdentity,
    #[error("{0}")]
    Parse(#[from] wacore::iq::prekeys::PreKeyParseError),
    #[error("Missing signed prekey in retry receipt")]
    MissingSignedPreKey,
    #[error("signed prekey signature does not verify against the identity key")]
    InvalidSignedPreKeySignature,
}

impl std::fmt::Debug for RetryKeyBundleError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[derive(thiserror::Error)]
pub(crate) enum RetryReceiptError {
    #[error("<retry> child missing from receipt")]
    MissingRetryChild,
    #[error("<retry> missing 'id' attribute")]
    MissingRetryId,
    #[error("{0}")]
    Store(#[from] wacore::store::error::StoreError),
    #[error("{0}")]
    Send(#[from] SendError),
}

impl std::fmt::Debug for RetryReceiptError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[inline(never)]
pub(crate) fn is_own_account_jid(jid: &Jid, own_pn: Option<&Jid>, own_lid: Option<&Jid>) -> bool {
    own_pn.is_some_and(|pn| same_account_user(jid, pn))
        || own_lid.is_some_and(|lid| same_account_user(jid, lid))
}

pub(crate) use wacore::types::jid::same_user_device;

#[cfg(test)]
mod account_tests;
mod sender_key;

#[cfg(test)]
#[test]
fn group_audience_envelope_roundtrips_and_keeps_legacy_records_absent() {
    use crate::features::scheduled::{ScheduledKind, ScheduledRetry};
    let device_a: Jid = "10001:2@s.whatsapp.net".parse().unwrap();
    let device_b: Jid = "100000000000001:3@lid".parse().unwrap();
    let message = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("synthetic".into());
        proto
    };
    let plain = waproto::codec::message_to_vec(&message);

    // The envelope wraps the already serialized payload bytes
    // unchanged: stripping it returns the exact baseline store bytes.
    let wrapped = wrap_group_audience(
        &plain,
        &[device_a.clone(), device_b.clone(), device_a.clone()],
    )
    .unwrap();
    assert_eq!(wrapped[..2], [0, 6]);
    assert_eq!(u32::from_be_bytes(wrapped[2..6].try_into().unwrap()), 2);
    assert_eq!(strip_group_audience(&wrapped), Some(plain.as_slice()));
    let record = crate::client::RetryRecord::decode(&wrapped).unwrap();
    assert_eq!(record.message, message);
    assert!(record.scheduled.is_none());

    let scheduled = ScheduledRetry {
        kind: ScheduledKind::Text,
        scheduled_at: 1_700_000_000,
    };
    let scheduled_bytes = scheduled.encode(&message);
    let wrapped = wrap_group_audience(&scheduled_bytes, std::slice::from_ref(&device_a)).unwrap();
    assert_eq!(
        strip_group_audience(&wrapped),
        Some(scheduled_bytes.as_slice())
    );
    let record = crate::client::RetryRecord::decode(&wrapped).unwrap();
    assert!(
        record
            .scheduled
            .is_some_and(|retry| retry.scheduled_at == scheduled.scheduled_at)
    );
    assert_eq!(record.message, message);

    // Legacy plain payloads carry no envelope.
    assert!(strip_group_audience(&plain).is_none());
    let record = crate::client::RetryRecord::decode(&plain).unwrap();
    assert!(record.scheduled.is_none());
    assert!(record.history.is_none());

    // Truncated evidence is absent evidence, not a partial list.
    let mut truncated = wrap_group_audience(&plain, &[Jid::pn_device("10001", 2)]).unwrap();
    truncated.truncate(4);
    assert!(strip_group_audience(&truncated).is_none());
    assert!(group_audience_hit(&truncated, &[&device_a]).is_none());

    // Point scan over the raw envelope hits only exact listed devices.
    let bound = wrap_group_audience(&plain, &[device_a.clone(), device_b.clone()]).unwrap();
    assert_eq!(
        group_audience_hit(&bound, &[&device_b]).map(|(hit, _)| hit),
        Some(true)
    );
    assert_eq!(
        group_audience_hit(&bound, &[&Jid::pn_device("10001", 9)]).map(|(hit, _)| hit),
        Some(false)
    );
}

/// A same-id resend of the same payload addresses devices the
/// first stanza missed; its accepted ack must admit them too,
/// not report success over the first send's list. A different
/// payload under the same id never rewrites the bound record.
#[cfg(test)]
#[tokio::test]
async fn audience_rebind_unions_devices_for_the_same_payload_only() {
    use wacore::proto_helpers::MessageBuilderExt;

    let client = crate::test_utils::create_test_client().await;
    let group: Jid = "120363000000000001@g.us".parse().unwrap();
    let first = Jid::pn_device("10001", 2);
    let added = Jid::pn_device("10002", 3);
    let other = Jid::pn_device("10003", 4);
    let payload = waproto::codec::message_to_vec(&wa::Message::text("synthetic"));

    assert!(
        client
            .store_group_audience_record(
                &group,
                "REBIND001",
                &payload,
                std::slice::from_ref(&first)
            )
            .await
    );
    assert!(
        client
            .store_group_audience_record(
                &group,
                "REBIND001",
                &payload,
                std::slice::from_ref(&added)
            )
            .await
    );
    let bytes = client
        .recent_message_bytes(&group, "REBIND001")
        .await
        .unwrap();
    assert_eq!(
        group_audience_hit(&bytes, &[&first, &added]).map(|(hit, inner)| (hit, inner.to_vec())),
        Some((true, payload.clone()))
    );
    assert_eq!(
        group_audience_devices(&bytes),
        Some(vec![first.clone(), added])
    );

    let different = waproto::codec::message_to_vec(&wa::Message::text("different"));
    assert!(
        client
            .store_group_audience_record(
                &group,
                "REBIND001",
                &different,
                std::slice::from_ref(&other)
            )
            .await
    );
    let bytes = client
        .recent_message_bytes(&group, "REBIND001")
        .await
        .unwrap();
    assert_eq!(strip_group_audience(&bytes), Some(payload.as_slice()));
    assert_eq!(
        group_audience_hit(&bytes, &[&other]).map(|(hit, _)| hit),
        Some(false)
    );
}

/// A LID requester whose verified PN alias is the roster form must
/// pass the single participation decision, while the exact-device
/// hit and content match remain mandatory. Without the verified
/// mapping the same request stays denied.
#[cfg(test)]
#[tokio::test]
async fn envelope_authorizes_accepts_verified_alias_participant() {
    let own_pn: Jid = "5511000000001@s.whatsapp.net".parse().unwrap();
    let own_lid: Jid = "100000000000001@lid".parse().unwrap();
    let admitted: Jid = "200000000000010:2@lid".parse().unwrap();
    let roster_pn: Jid = "5511000000010@s.whatsapp.net".parse().unwrap();
    let participants = wacore::client::context::GroupRoutingInfo::new(
        vec![roster_pn.clone()],
        wacore::types::message::AddressingMode::Pn,
    );
    let message = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("alias resend".into());
        proto
    };
    let plain = waproto::codec::message_to_vec(&message);
    let bytes = wrap_group_audience(&plain, std::slice::from_ref(&admitted)).unwrap();

    let mapped_client = crate::test_utils::create_iq_test_client().await.0;
    mapped_client
        .add_lid_pn_mapping(
            "200000000000010",
            "5511000000010",
            crate::lid_pn_cache::LearningSource::Usync,
        )
        .await
        .expect("seeding the verified alias must succeed");
    assert!(
        envelope_authorizes(
            &mapped_client,
            &bytes,
            &admitted,
            &admitted,
            Some(&own_pn),
            Some(&own_lid),
            Some(&participants),
            None,
            None,
            &message,
            None,
        )
        .await
        .is_ok(),
        "verified PN alias in the roster must satisfy participation for the exact listed LID device"
    );

    let unmapped_client = crate::test_utils::create_iq_test_client().await.0;
    assert!(
        envelope_authorizes(
            &unmapped_client,
            &bytes,
            &admitted,
            &admitted,
            Some(&own_pn),
            Some(&own_lid),
            Some(&participants),
            None,
            None,
            &message,
            None,
        )
        .await
        .is_err(),
        "without a verified alias the roster form must not admit the LID requester"
    );
    assert!(
        envelope_authorizes(
            &unmapped_client,
            &bytes,
            &roster_pn.with_device(admitted.device),
            &admitted,
            Some(&own_pn),
            Some(&own_lid),
            Some(&participants),
            None,
            None,
            &message,
            None,
        )
        .await
        .is_err(),
        "a PN roster hit cannot borrow a different device's LID envelope without a verified mapping"
    );
}

/// Retention at the recache seam on the fixture store clock: a
/// plain record retransmitted in a later second renews its row
/// past the original deadline, while an envelope record is never
/// rewritten and still expires on the original timestamp.
#[cfg(test)]
#[tokio::test]
async fn plain_retransmission_renews_retention_without_rewriting_envelope() {
    use std::time::Duration;

    for envelope in [false, true] {
        let backend = crate::test_utils::create_test_backend().await;
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::clone(&backend)).await;
        let own_pn: Jid = "12025550100@s.whatsapp.net".parse().unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetAccount(Some({
                let mut proto = wa::ADVSignedDeviceIdentity::default();
                proto.details = Some(vec![0; 32]);
                proto.account_signature_key = Some(vec![0; 32]);
                proto.account_signature = Some(vec![0; 64]);
                proto.device_signature = Some(vec![0; 64]);
                proto
            })))
            .await;
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                own_pn.clone(),
            )))
            .await;
        let requester = own_pn.with_device(7);
        crate::test_utils::seed_peer_session(&client, &requester).await;
        let chat: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
        let msg_id = if envelope {
            "RETENTION-ENVELOPE-1"
        } else {
            "RETENTION-PLAIN-1"
        };
        let message = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };
        let plain = waproto::codec::message_to_vec(&message);
        let stored = if envelope {
            wrap_group_audience(&plain, std::slice::from_ref(&requester)).unwrap()
        } else {
            plain.clone()
        };
        client
            .add_recent_message(&chat, msg_id, &message, Some(Arc::new(stored.clone())))
            .await;
        // The DB write behind the L1 insert is spawned; wait for the row.
        let mut landed = false;
        for _ in 0..1000 {
            if backend
                .get_sent_message(&chat.to_string(), msg_id)
                .await
                .unwrap()
                .as_deref()
                == Some(stored.as_slice())
            {
                landed = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(landed, "fixture row must land before the clock advances");

        let t_after = wacore::time::now_secs();
        // Fall into a strictly later store second, so a renewal
        // write is distinguishable from the original timestamp.
        let mut crossed = false;
        for _ in 0..1000 {
            if wacore::time::now_secs() > t_after {
                crossed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert!(crossed, "the store clock must cross a second boundary");
        client
            .retransmit_message(
                MessageRetransmission::new(
                    chat.clone(),
                    requester.clone(),
                    message,
                    crate::MessageId::new(msg_id).unwrap(),
                    1,
                )
                .with_recipient(chat.clone()),
            )
            .await
            .unwrap();

        if envelope {
            assert_eq!(
                backend
                    .get_sent_message(&chat.to_string(), msg_id)
                    .await
                    .unwrap()
                    .as_deref(),
                Some(stored.as_slice()),
                "the envelope bytes must survive the retransmission untouched"
            );
            assert_eq!(
                backend
                    .delete_expired_sent_messages(t_after + 1)
                    .await
                    .unwrap(),
                1,
                "an envelope record is never renewed by a plain recache"
            );
        } else {
            // Poll until the renewal write lands: a cutoff at the
            // original second boundary then deletes nothing, forever.
            let mut renewed = false;
            for _ in 0..1000 {
                if backend
                    .delete_expired_sent_messages(t_after + 1)
                    .await
                    .unwrap()
                    == 0
                    && backend
                        .get_sent_message(&chat.to_string(), msg_id)
                        .await
                        .unwrap()
                        .is_some()
                {
                    renewed = true;
                    break;
                }
                tokio::task::yield_now().await;
            }
            assert!(renewed, "the renewal write must land");
            assert_eq!(
                backend
                    .get_sent_message(&chat.to_string(), msg_id)
                    .await
                    .unwrap()
                    .as_deref(),
                Some(plain.as_slice()),
                "the plain record remains available past its original deadline"
            );
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn audience_binding_persists_in_record_bytes_and_fails_closed_when_absent() {
    let client = crate::test_utils::create_test_client().await;
    let group: Jid = "120363021033254949@g.us".parse().unwrap();
    let device: Jid = "10001:2@s.whatsapp.net".parse().unwrap();
    let message = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("binding".into());
        proto
    };

    // Early receipt before the completing write: no record, no resend.
    assert!(
        client
            .recent_message_bytes(&group, "BINDING001")
            .await
            .is_none()
    );

    let plain = waproto::codec::message_to_vec(&message);
    assert!(
        client
            .store_group_audience_record(
                &group,
                "BINDING001",
                &plain,
                std::slice::from_ref(&device)
            )
            .await
    );

    // The stored unit strips back to the exact baseline payload bytes.
    let bytes = client
        .recent_message_bytes(&group, "BINDING001")
        .await
        .unwrap();
    assert_eq!(strip_group_audience(&bytes), Some(plain.as_slice()));
    let record = crate::client::RetryRecord::decode(&bytes).unwrap();
    assert_eq!(record.message, message);

    // A substitute write under the same key is a new unit with no
    // envelope; the previous evidence does not transfer to it.
    let substitute = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("substitute".into());
        proto
    };
    // The bound envelope still names the original content, so an
    // edited message under the same id does not match it.
    let bound_bytes = client
        .recent_message_bytes(&group, "BINDING001")
        .await
        .unwrap();
    assert_eq!(
        group_audience_hit(&bound_bytes, &[&device]).map(|(hit, _)| hit),
        Some(true)
    );
    assert_ne!(
        strip_group_audience(&bound_bytes),
        Some(waproto::codec::message_to_vec(&substitute).as_slice())
    );

    client
        .add_recent_message(&group, "BINDING001", &substitute, None)
        .await;
    let bytes = client
        .recent_message_bytes(&group, "BINDING001")
        .await
        .unwrap();
    assert!(group_audience_hit(&bytes, &[&device]).is_none());
    let (record, _) = client
        .lookup_retry_record(&group, "BINDING001", false)
        .await
        .unwrap();
    assert_eq!(record.message, substitute);
}

#[cfg(test)]
#[tokio::test]
async fn scheduled_record_gains_audience_without_losing_classification() {
    use crate::features::scheduled::{ScheduledKind, ScheduledRetry};
    let client = crate::test_utils::create_test_client().await;
    let group: Jid = "120363021033254949@g.us".parse().unwrap();
    let device: Jid = "10001:2@s.whatsapp.net".parse().unwrap();
    let message = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("scheduled binding".into());
        proto
    };
    let scheduled = ScheduledRetry {
        kind: ScheduledKind::Text,
        scheduled_at: 1_700_000_000,
    };
    client
        .store_scheduled_retry(&group, "SCHED001", &message, scheduled)
        .await
        .unwrap();

    // The ack-side write wraps the exact bytes captured from the
    // stored scheduled record before publication, whole: no
    // re-encode of the payload into the record.
    let plain = waproto::codec::message_to_vec(&message);
    let captured = client
        .recent_message_bytes(&group, "SCHED001")
        .await
        .unwrap();
    assert!(
        client
            .store_group_audience_record(
                &group,
                "SCHED001",
                &captured,
                std::slice::from_ref(&device)
            )
            .await
    );

    let bytes = client
        .recent_message_bytes(&group, "SCHED001")
        .await
        .unwrap();
    let record = crate::client::RetryRecord::decode(&bytes).unwrap();
    assert!(
        record
            .scheduled
            .is_some_and(|retry| retry.scheduled_at == scheduled.scheduled_at)
    );
    assert_eq!(record.message, message);
    let stripped = strip_group_audience(&bytes).unwrap();
    let (retry, payload) = ScheduledRetry::split(stripped);
    assert!(retry.is_some());
    assert_eq!(payload, plain.as_slice());
    assert_eq!(
        group_audience_hit(&bytes, &[&device]).map(|(hit, _)| hit),
        Some(true)
    );

    // Same inner content under a different scheduled time is a
    // different unit: the gate's tuple comparison must not match
    // the bound envelope against the replacement record.
    let rescheduled = ScheduledRetry {
        kind: ScheduledKind::Text,
        scheduled_at: 1_700_000_100,
    };
    client
        .store_scheduled_retry(&group, "SCHED001", &message, rescheduled)
        .await
        .unwrap();
    let replaced = client
        .recent_message_bytes(&group, "SCHED001")
        .await
        .unwrap();
    let (envelope_retry, _) = ScheduledRetry::split(strip_group_audience(&bytes).unwrap());
    let (record_retry, _) = ScheduledRetry::split(&replaced);
    assert_ne!(
        envelope_retry.map(|retry| (retry.kind as u8, retry.scheduled_at)),
        record_retry.map(|retry| (retry.kind as u8, retry.scheduled_at))
    );
}

#[cfg(test)]
#[tokio::test]
async fn audience_binding_stays_absent_when_the_store_write_fails() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
    backend.fail_before_method = Some(("store_sent_message", Arc::new(AtomicBool::new(true))));
    let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(backend);
    let (client, _) = crate::test_utils::create_iq_test_client_with_backend(backend).await;
    let group: Jid = "120363021033254949@g.us".parse().unwrap();
    let message = {
        let mut proto = wa::Message::default();
        proto.conversation = Some("unwritten".into());
        proto
    };

    client
        .add_recent_message(&group, "WRITEFAIL001", &message, None)
        .await;
    let plain = waproto::codec::message_to_vec(&message);
    assert!(
        !client
            .store_group_audience_record(
                &group,
                "WRITEFAIL001",
                &plain,
                &[Jid::pn_device("10001", 2)],
            )
            .await
    );
    assert!(
        client
            .lookup_retry_record(&group, "WRITEFAIL001", false)
            .await
            .is_none()
    );
}

#[cfg(test)]
#[tokio::test]
async fn audience_permit_saturation_bounds_count_bytes_and_duplicate_keys() {
    let client = crate::test_utils::create_test_client().await;
    let group: Jid = "120363021033254949@g.us".parse().unwrap();

    let mut permits = Vec::new();
    for i in 0..AUDIENCE_PERMIT_MAX_COUNT {
        permits.push(
            client
                .reserve_audience_permit(&group, &format!("SAT{i}"), 1)
                .unwrap(),
        );
    }
    assert!(matches!(
        client.reserve_audience_permit(&group, "SATX", 1),
        Err(AudienceCapacityUnavailable)
    ));
    drop(permits.pop());
    assert!(client.reserve_audience_permit(&group, "SATX", 1).is_ok());
    drop(permits);

    let duplicate = client.reserve_audience_permit(&group, "DUP001", 1).unwrap();
    assert!(matches!(
        client.reserve_audience_permit(&group, "DUP001", 1),
        Err(AudienceCapacityUnavailable)
    ));
    drop(duplicate);
    assert!(client.reserve_audience_permit(&group, "DUP001", 1).is_ok());

    let client = crate::test_utils::create_test_client().await;
    let mut held = Vec::new();
    let big_charge = audience_charge(1024 * 1024, std::iter::empty(), false);
    for i in 0..(AUDIENCE_PERMIT_MAX_BYTES / big_charge) {
        held.push(
            client
                .reserve_audience_permit(&group, &format!("BIG{i}"), big_charge)
                .unwrap(),
        );
    }
    assert!(matches!(
        client.reserve_audience_permit(&group, "BIGX", big_charge),
        Err(AudienceCapacityUnavailable)
    ));
    drop(held.pop());
    assert!(
        client
            .reserve_audience_permit(&group, "BIGX", big_charge)
            .is_ok()
    );
}

fn history_requester_is_sending_device(
    requesters: &[Jid],
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
) -> bool {
    requesters.iter().any(|requester| {
        own_pn
            .into_iter()
            .chain(own_lid)
            .any(|own| same_participant_jid(requester, own) && requester.device == own.device)
    })
}

// Exact device evidence persisted with the retry record at send time.
// Absence is never authorization: only a listed device that is still a
// group participant passes, beside the already verified own-account
// classification. Current participation or sender-key warmth alone
// never substitutes for the per-message list.
/// Already verified positive classification: another device of this
/// paired account, never the sending device itself.
fn own_device_verified(requesters: &[Jid], own_pn: Option<&Jid>, own_lid: Option<&Jid>) -> bool {
    !requesters.is_empty()
        && !requesters.iter().any(|jid| jid.is_hosted())
        && requesters
            .iter()
            .any(|jid| history_requester_is_owner(jid, own_pn, own_lid))
        && !history_requester_is_sending_device(requesters, own_pn, own_lid)
}

enum RetryAudience {
    Own,
    Member {
        index: usize,
        alias: Option<RetryAlias>,
    },
}

impl RetryAudience {
    fn member(&self) -> Option<usize> {
        match self {
            Self::Own => None,
            Self::Member { index, .. } => Some(*index),
        }
    }
}

pub(crate) struct RetryAlias {
    pub(crate) pn: wacore_binary::CompactString,
    pub(crate) lid: wacore_binary::CompactString,
}

impl RetryAlias {
    pub(crate) fn agrees_with(&self, roster: &wacore::client::context::GroupRoutingInfo) -> bool {
        roster
            .phone_jid_for_lid_user(&self.lid)
            .is_none_or(|pn| pn.is_pn() && pn.user == self.pn)
            && roster
                .lid_user_for_phone_user(&self.pn)
                .is_none_or(|lid| lid == self.lid)
    }

    pub(crate) fn confirmed_by(&self, roster: &wacore::client::context::GroupRoutingInfo) -> bool {
        self.agrees_with(roster)
            && (roster.addressing_mode == wacore::types::message::AddressingMode::Pn
                || roster.phone_jid_for_lid_user(&self.lid).is_some())
    }

    async fn validate<'a>(
        &self,
        client: &'a Client,
    ) -> Option<crate::lid_pn_cache::LidPnMutationGuard<'a>> {
        let guard = client.lid_pn_cache.lock_mutation().await;
        client
            .mapping_pair_is_current_guarded(&self.pn, &self.lid, true, &guard)
            .await
            .ok()?
            .then_some(guard)
    }
}

/// Shared authorization for one stored envelope unit. The exact
/// device hit is scanned from the unit bytes; the participant
/// check additionally accepts the verified alias of the requester
/// pair, resolved the same way the history path resolves it.
/// Content encoding is deferred until hit, participation, and a
/// non-own requester all hold.
#[allow(clippy::too_many_arguments)]
async fn envelope_authorizes(
    client: &Client,
    bytes: &[u8],
    wire_requester: &Jid,
    encryption_jid: &Jid,
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
    roster: Option<&wacore::client::context::GroupRoutingInfo>,
    check_stored: Option<&Jid>,
    scheduled_tuple: Option<(u8, i64)>,
    message: &wa::Message,
    pre_encoded: Option<&[u8]>,
) -> Result<RetryAudience, RetryPrepareError> {
    let requesters = [wire_requester.clone(), encryption_jid.clone()];
    if own_device_verified(&requesters, own_pn, own_lid) {
        return Ok(RetryAudience::Own);
    }
    let Some((hit, payload)) = group_audience_hit(bytes, &[wire_requester, encryption_jid]) else {
        return Err(RetryPrepareError::GroupRecipientUnauthorized);
    };
    if !hit {
        return Err(RetryPrepareError::GroupRecipientUnauthorized);
    }
    // The listed device and the roster can name different namespaces.
    // A missing or stale mapping must never join those two hits.
    let Some(forms) = verified_history_retry_addresses(client, &requesters).await else {
        return Err(RetryPrepareError::GroupRecipientUnauthorized);
    };
    let roster = roster.ok_or(RetryPrepareError::GroupRecipientUnauthorized)?;
    let participants = &roster.participants;
    let direct = participants
        .iter()
        .position(|p| same_participant_jid(p, wire_requester));
    let index = direct
        .or_else(|| {
            participants
                .iter()
                .position(|p| same_participant_jid(p, &forms[1]))
        })
        .ok_or(RetryPrepareError::GroupRecipientUnauthorized)?;
    let member = &participants[index];
    let (envelope_scheduled, payload) = crate::features::scheduled::ScheduledRetry::split(payload);
    let content_matches = match pre_encoded {
        Some(encoded) => payload == encoded,
        None => payload == waproto::codec::message_to_vec(message).as_slice(),
    };
    if !group_retry_authorized(
        &forms,
        own_pn,
        own_lid,
        Some(std::slice::from_ref(member)),
        true,
        content_matches
            && envelope_scheduled.map(|retry| (retry.kind as u8, retry.scheduled_at))
                == scheduled_tuple,
    ) {
        return Err(RetryPrepareError::GroupRecipientUnauthorized);
    }
    let alias = if direct.is_some() && same_exact_jid(wire_requester, encryption_jid) {
        None
    } else {
        let [wire, other] = forms;
        let (pn, lid) = if wire.is_pn() {
            (wire, other)
        } else {
            (other, wire)
        };
        let pair = RetryAlias {
            pn: pn.user,
            lid: lid.user,
        };
        if !pair.agrees_with(roster) {
            return Err(RetryPrepareError::GroupRecipientUnauthorized);
        }
        Some(pair)
    };
    if let Some(chat) = check_stored
        && !client
            .groups()
            .retry_recipient_agrees(chat, roster, member, alias.as_ref())
            .await
    {
        return Err(RetryPrepareError::GroupRecipientUnauthorized);
    }
    Ok(RetryAudience::Member { index, alias })
}

fn group_retry_authorized(
    requesters: &[Jid],
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
    current_participants: Option<&[Jid]>,
    audience_hit: bool,
    evidence_matches_content: bool,
) -> bool {
    if requesters.is_empty() || requesters.iter().any(|jid| jid.is_hosted()) {
        return false;
    }
    if history_requester_is_sending_device(requesters, own_pn, own_lid) {
        return false;
    }
    if own_device_verified(requesters, own_pn, own_lid) {
        return true;
    }
    let Some(participants) = current_participants else {
        return false;
    };
    audience_hit
        && evidence_matches_content
        && participants.iter().any(|participant| {
            requesters
                .iter()
                .any(|requester| same_participant_jid(participant, requester))
        })
}

// Audience envelope around the already serialized payload:
// [0, 6][u32 count] then per device [u8 len][jid bytes], followed by
// the payload bytes unchanged. Header is six bytes. Exact Jid
// values, deduplicated.
pub(crate) fn wrap_group_audience(payload: &[u8], devices: &[Jid]) -> Option<Vec<u8>> {
    let mut seen = std::collections::HashSet::new();
    let mut unique: Vec<&Jid> = Vec::new();
    for device in devices {
        if seen.insert(device.clone()) {
            unique.push(device);
        }
    }
    let count = u32::try_from(unique.len()).ok()?;
    let mut bytes = Vec::with_capacity(payload.len() + 6 + unique.len() * 24);
    bytes.extend_from_slice(&[0, 6]);
    bytes.extend_from_slice(&count.to_be_bytes());
    for device in unique {
        let text = device.to_string();
        let len = u8::try_from(text.len()).ok()?;
        bytes.push(len);
        bytes.extend_from_slice(text.as_bytes());
    }
    bytes.extend_from_slice(payload);
    Some(bytes)
}

fn group_audience_entries(bytes: &[u8]) -> Option<(usize, &[u8])> {
    let [0, 6, rest @ ..] = bytes else {
        return None;
    };
    let (count, entries) = rest.split_first_chunk::<4>()?;
    let count = usize::try_from(u32::from_be_bytes(*count)).ok()?;
    if count > entries.len() {
        return None;
    }
    Some((count, entries))
}

/// Strip the envelope header, validating entry bounds without
/// materializing the device list. Returns the payload slice.
pub(crate) fn strip_group_audience(bytes: &[u8]) -> Option<&[u8]> {
    let (count, mut rest) = group_audience_entries(bytes)?;
    for _ in 0..count {
        let (&len, after_len) = rest.split_first()?;
        let (_, remaining) = after_len.split_at_checked(usize::from(len))?;
        rest = remaining;
    }
    Some(rest)
}

/// Materialize the envelope's device list. Only the cold
/// same-id rebind pays for it; admission checks scan raw bytes.
pub(crate) fn group_audience_devices(bytes: &[u8]) -> Option<Vec<Jid>> {
    let (count, mut rest) = group_audience_entries(bytes)?;
    let mut devices = Vec::with_capacity(count);
    for _ in 0..count {
        let (&len, after_len) = rest.split_first()?;
        let (text, remaining) = after_len.split_at_checked(usize::from(len))?;
        devices.push(std::str::from_utf8(text).ok()?.parse().ok()?);
        rest = remaining;
    }
    Some(devices)
}

/// Point verification over the raw envelope: validates entry bounds
/// and compares entry bytes without materializing the list. Returns
/// whether any needle is listed, plus the payload slice.
fn group_audience_hit<'a, const N: usize>(
    bytes: &'a [u8],
    needles: &[&Jid; N],
) -> Option<(bool, &'a [u8])> {
    let entries = group_audience_entries(bytes)?;
    let needles = needles.map(ToString::to_string);
    scan_group_audience(entries, |text| {
        needles.iter().any(|needle| needle.as_bytes() == text)
    })
}

// A candidate can justify one explicit refresh. The send gate still needs
// the exact listed device and the current bidirectional mapping.
fn has_lid_candidate(bytes: &[u8], requester: &Jid) -> bool {
    let Some(entries) = group_audience_entries(bytes) else {
        return false;
    };
    scan_group_audience(entries, |entry| {
        std::str::from_utf8(entry)
            .ok()
            .and_then(wacore_binary::jid::parse_jid_ref)
            .is_some_and(|jid| {
                jid.server == wacore_binary::Server::Lid
                    && jid.device == requester.device
                    && jid.agent == requester.agent
                    && jid.integrator == requester.integrator
            })
    })
    .is_some_and(|(hit, _)| hit)
}

fn scan_group_audience(
    (count, mut rest): (usize, &[u8]),
    matches: impl Fn(&[u8]) -> bool,
) -> Option<(bool, &[u8])> {
    let mut hit = false;
    for _ in 0..count {
        let (&len, after_len) = rest.split_first()?;
        let (text, remaining) = after_len.split_at_checked(usize::from(len))?;
        if !hit && matches(text) {
            hit = true;
        }
        rest = remaining;
    }
    Some((hit, rest))
}

fn history_requester_is_owner(jid: &Jid, own_pn: Option<&Jid>, own_lid: Option<&Jid>) -> bool {
    own_pn
        .into_iter()
        .chain(own_lid)
        .any(|own| same_participant_jid(own, jid))
}

fn history_retry_recipient_allowed(
    metadata: &wa::message::MessageHistoryMetadata,
    requesters: &[Jid],
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
) -> bool {
    if requesters.iter().any(|jid| jid.is_hosted()) {
        return false;
    }
    // Full metadata verifies the sender's membership; routing may omit it.
    if requesters
        .iter()
        .any(|jid| history_requester_is_owner(jid, own_pn, own_lid))
    {
        return !history_requester_is_sending_device(requesters, own_pn, own_lid);
    }
    metadata.history_receivers.iter().any(|receiver| {
        receiver.parse::<Jid>().is_ok_and(|receiver| {
            requesters
                .iter()
                .any(|jid| same_participant_jid(jid, &receiver))
        })
    })
}

async fn verified_history_retry_addresses(
    client: &Client,
    [wire, encryption]: &[Jid; 2],
) -> Option<[Jid; 2]> {
    if !same_exact_jid(&client.resolve_encryption_jid(wire).await, encryption) {
        return None;
    }
    if !same_exact_jid(wire, encryption) {
        return client
            .known_history_recipient_alias(wire)
            .await
            .as_ref()
            .is_some_and(|alias| same_exact_jid(alias, encryption))
            .then(|| [wire.clone(), encryption.clone()]);
    }
    let alias = if wire.server.is_lid_family() {
        client.known_history_recipient_alias(wire).await
    } else {
        None
    };
    Some([wire.clone(), alias.unwrap_or_else(|| encryption.clone())])
}

enum NoticeMembership {
    Unverified,
    Member,
    Absent([Jid; 2]),
}

async fn history_notice_membership(
    client: &Client,
    members: &[crate::features::GroupParticipant],
    addresses: &[Jid; 2],
) -> NoticeMembership {
    let Some(recipients) = verified_history_retry_addresses(client, addresses).await else {
        return NoticeMembership::Unverified;
    };
    if members.iter().any(|member| {
        recipients
            .iter()
            .any(|jid| crate::features::group_participant_matches_jid(member, jid))
    }) {
        NoticeMembership::Member
    } else {
        NoticeMembership::Absent(recipients)
    }
}

fn notice_confirms_departure(
    chat: &Jid,
    message: &wa::Message,
    metadata: &crate::features::GroupMetadata,
    routing: &crate::features::GroupMetadata,
    addresses: &[Jid; 2],
) -> bool {
    use wacore::types::message::AddressingMode;
    // The history policy and routing answers must agree. A partial roster,
    // migration or unrelated notice cannot establish a departure.
    addresses[0].is_pn()
        && [metadata, routing].iter().all(|roster| {
            same_exact_jid(&roster.id, chat)
                && roster.addressing_mode == AddressingMode::Pn
                && !roster.has_missing_participant_identification
                && roster
                    .participant_count
                    .is_some_and(|n| n as usize == roster.participants.len())
        })
        && metadata.matches_pn_members(routing.participants.iter().map(|p| &p.jid))
        && message
            .message_history_notice
            .as_option()
            .and_then(|notice| notice.message_history_metadata.as_option())
            .is_some_and(|audience| {
                history_retry_recipient_allowed(audience, addresses, None, None)
            })
        && !routing.participants.iter().any(|p| {
            addresses
                .iter()
                .any(|a| crate::features::group_participant_matches_jid(p, a))
        })
}

fn validate_history_bundle_audience(
    policy: &GroupHistorySendContext,
    recipients: &[Jid],
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
    now: u64,
) -> Result<Option<u64>, RetryPrepareError> {
    if recipients
        .iter()
        .any(|jid| history_requester_is_owner(jid, own_pn, own_lid))
    {
        return Ok(None);
    }
    policy
        .metadata
        .participants
        .iter()
        .find_map(|member| {
            if !recipients
                .iter()
                .any(|jid| crate::features::group_participant_matches_jid(member, jid))
            {
                return None;
            }
            match policy.post_join_window {
                Some((threshold, newest)) => crate::features::post_join_history_join_deadline(
                    member, own_pn, own_lid, now, threshold, newest,
                )
                .map(Some),
                None => Some(None),
            }
        })
        .ok_or(RetryPrepareError::HistoryRecipientLeftGroup)
}

async fn validate_history_bundle_retry(
    client: &Client,
    policy: &GroupHistorySendContext,
    message: &wa::Message,
    addresses: &[Jid; 2],
) -> Result<Option<u64>, RetryPrepareError> {
    let recipients = verified_history_retry_addresses(client, addresses)
        .await
        .ok_or(RetryPrepareError::HistoryRequesterUnauthorized)?;
    let own = client.persistence_manager.get_device_snapshot();
    let own_pn = own.pn.as_ref();
    let own_lid = own.lid.as_ref();
    let deadline = validate_history_bundle_audience(
        policy,
        &recipients,
        own_pn,
        own_lid,
        client.runtime.wall_time_secs_u64(),
    )?;
    let metadata = message
        .message_history_bundle
        .as_option()
        .and_then(|bundle| bundle.message_history_metadata.as_option())
        .ok_or(RetryPrepareError::HistoryLacksAudienceMetadata)?;
    if !history_retry_recipient_allowed(metadata, &recipients, own_pn, own_lid) {
        return Err(RetryPrepareError::HistoryRequesterUnauthorized);
    }
    Ok(deadline)
}

#[cfg(test)]
#[test]
fn post_join_retry_accepts_companions_and_verified_aliases() {
    use crate::features::{GroupHistoryLimits, GroupMetadata, GroupParticipant};
    use wacore::iq::groups::GroupParticipantDetails;
    let own: Jid = "15550000001:1@s.whatsapp.net".parse().unwrap();
    let companion: Jid = "15550000001:2@s.whatsapp.net".parse().unwrap();
    let pn = Jid::pn("15550000002");
    let lid = Jid::lid("100000000000002");
    let mut member = GroupParticipant::new(pn.clone());
    let mut details = GroupParticipantDetails::default();
    details.join_time = Some(950);
    member.details = Some(Box::new(details));
    let mut metadata = GroupMetadata::new("123@g.us".parse().unwrap());
    metadata.participants.push(member);
    let mut policy = GroupHistorySendContext {
        metadata,
        limits: GroupHistoryLimits {
            max_messages: 10,
            time_window_seconds: 1000,
        },
        post_join_window: Some((100, std::num::NonZeroU64::new(950).unwrap())),
    };
    assert!(
        validate_history_bundle_audience(
            &policy,
            &[companion.clone(), companion],
            Some(&own),
            None,
            1000
        )
        .is_ok()
    );
    assert!(
        validate_history_bundle_audience(
            &policy,
            &[pn.clone(), lid.clone()],
            Some(&own),
            None,
            1000
        )
        .is_ok()
    );
    policy.metadata.participants[0]
        .details
        .as_mut()
        .unwrap()
        .group_history_sent = Some(true);
    assert!(
        validate_history_bundle_audience(
            &policy,
            &[pn.clone(), lid.clone()],
            Some(&own),
            None,
            1000
        )
        .is_ok()
    );
    policy.post_join_window = Some((100, std::num::NonZeroU64::new(951).unwrap()));
    assert!(
        validate_history_bundle_audience(
            &policy,
            &[pn.clone(), lid.clone()],
            Some(&own),
            None,
            1000
        )
        .is_err()
    );
    policy.post_join_window = Some((100, std::num::NonZeroU64::new(950).unwrap()));
    assert!(validate_history_bundle_audience(&policy, &[lid], Some(&own), None, 1000).is_err());
}

/// Group- and message-ID-scoped key for locally sent history payloads.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct HistoryPayloadKey {
    pub(crate) group: Jid,
    pub(crate) message_id: String,
}

/// Minimal classification of a sent history payload by its stanza message
/// ID, so retry handling can tell pairwise bundles from sender-key traffic
/// without the cached message bytes. A history bundle is pairwise
/// encrypted and must never trigger sender-key repair; a history notice
/// travels the normal group sender-key path and keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryPayloadKind {
    Bundle,
    Notice,
}

/// Authenticated local provenance captured when a history bundle or notice
/// is published, binding any later automatic retry to the exact share mode
/// and local account that authorized the original send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoryPayloadProvenance {
    pub(crate) kind: HistoryPayloadKind,
    pub(crate) mode: crate::features::GroupHistoryShareKind,
    pub(crate) owner_pn: Option<Jid>,
    pub(crate) owner_lid: Option<Jid>,
    pub(crate) payload_digest: Option<[u8; 32]>,
}

fn encode_history_payload(message: &wa::Message, bytes: &mut Vec<u8>) -> Option<()> {
    let mut cache = waproto::protobuf::SizeCache::new();
    let size = waproto::codec::message_compute_size(message, &mut cache);
    waproto::protobuf::checked_encode_size(size.try_into().ok()?).ok()?;
    bytes.reserve_exact(size);
    waproto::codec::message_write_to(message, &mut cache, bytes);
    Some(())
}

fn history_payload_digest(message: &wa::Message) -> Option<[u8; 32]> {
    use sha2::Digest as _;
    let mut bytes = Vec::new();
    encode_history_payload(message, &mut bytes)?;
    Some(sha2::Sha256::digest(bytes).into())
}

impl HistoryPayloadProvenance {
    pub(crate) fn encode(&self, message: &wa::Message) -> Option<Vec<u8>> {
        use sha2::Digest as _;
        let mut bytes = Vec::new();
        let kind = match self.kind {
            HistoryPayloadKind::Bundle => 1,
            HistoryPayloadKind::Notice => 2,
        };
        let timestamp = match self.mode {
            crate::features::GroupHistoryShareKind::DirectAdd => 0,
            crate::features::GroupHistoryShareKind::PostJoin { newest_timestamp } => {
                newest_timestamp.get()
            }
        };
        // A zero wire tag cannot start a Message. The second zero reserves the
        // history envelope outside the existing nonzero scheduled kind range.
        bytes.extend_from_slice(&[0, 0, kind]);
        bytes.extend_from_slice(&timestamp.to_be_bytes());
        for jid in [&self.owner_pn, &self.owner_lid] {
            let jid = jid.as_ref().map(ToString::to_string).unwrap_or_default();
            bytes.push(u8::try_from(jid.len()).ok()?);
            bytes.extend_from_slice(jid.as_bytes());
        }
        let digest_at = bytes.len();
        bytes.extend_from_slice(&[0; 32]);
        let payload_at = bytes.len();
        encode_history_payload(message, &mut bytes)?;
        let digest = sha2::Sha256::digest(&bytes[payload_at..]);
        bytes[digest_at..payload_at].copy_from_slice(&digest);
        Some(bytes)
    }

    pub(crate) fn split(bytes: &[u8]) -> Option<(Self, &[u8])> {
        fn split_jid(bytes: &[u8]) -> Option<(Option<Jid>, &[u8])> {
            let (&length, bytes) = bytes.split_first()?;
            let (jid, rest) = bytes.split_at_checked(usize::from(length))?;
            let jid = if jid.is_empty() {
                None
            } else {
                Some(std::str::from_utf8(jid).ok()?.parse().ok()?)
            };
            Some((jid, rest))
        }
        let [0, 0, kind, rest @ ..] = bytes else {
            return None;
        };
        let kind = match kind {
            1 => HistoryPayloadKind::Bundle,
            2 => HistoryPayloadKind::Notice,
            _ => return None,
        };
        let (timestamp, rest) = rest.split_first_chunk::<8>()?;
        let mode = match std::num::NonZeroU64::new(u64::from_be_bytes(*timestamp)) {
            Some(newest_timestamp) => {
                crate::features::GroupHistoryShareKind::PostJoin { newest_timestamp }
            }
            None => crate::features::GroupHistoryShareKind::DirectAdd,
        };
        let (owner_pn, rest) = split_jid(rest)?;
        let (owner_lid, rest) = split_jid(rest)?;
        let (digest, payload) = rest.split_first_chunk::<32>()?;
        Some((
            Self {
                kind,
                mode,
                owner_pn,
                owner_lid,
                payload_digest: Some(*digest),
            },
            payload,
        ))
    }
}

type HistoryPayloadRegistryHandle = Arc<std::sync::Mutex<HistoryPayloadRegistry>>;
pub(crate) type HistoryPayloadRegistryCell = std::sync::OnceLock<HistoryPayloadRegistryHandle>;

/// Keeps pairwise bundle IDs recognizable after their retry rows expire.
/// Publication also uses it to synchronize a receipt with an in-flight DB write.
#[derive(Default)]
pub(crate) struct HistoryPayloadRegistry {
    entries: std::collections::HashMap<HistoryPayloadKey, HistoryPayloadProvenance>,
    order: std::collections::VecDeque<HistoryPayloadKey>,
    committing: std::collections::HashMap<HistoryPayloadKey, HistoryRetryCommit>,
    /// Ordinary group audience writes in flight after an agreeing
    /// ack. Separate namespace from history commits: receipt lookups
    /// wait on the matching gate only, then read the stored record.
    audience_committing: std::collections::HashMap<HistoryPayloadKey, Arc<async_lock::Mutex<()>>>,
    audience_bytes: usize,
}

/// Maximum simultaneous audience-write permits. Mirrors the sent
/// messages retention hard cap (4096) in the in-memory store: more
/// permits than retained records could never be honored anyway.
pub(crate) const AUDIENCE_PERMIT_MAX_COUNT: usize = 4096;
/// Aggregate charged bytes across live permits (payloads plus
/// envelope metadata). Bounds retained writer memory while local
/// writes drain, independent of backend type.
pub(crate) const AUDIENCE_PERMIT_MAX_BYTES: usize = 64 * 1024 * 1024;

/// One reserved audience write. Capacity is released only when
/// the last clone drops, which in normal operation is after the
/// owning writer's backend future completes. Cancellation
/// contract: dropping the writer future releases the permit even
/// if a backend detached blocking work that later lands its write
/// (the SQLite store's internal write permit still serializes
/// that work); no backend is assumed to abort detached work on
/// future drop, and the gate's content check keeps any late
/// landing fail-closed for other contents.
#[derive(Clone)]
pub(crate) struct AudiencePermit {
    inner: Arc<AudiencePermitInner>,
}

struct AudiencePermitInner {
    registry: HistoryPayloadRegistryHandle,
    key: HistoryPayloadKey,
    gate: Arc<async_lock::Mutex<()>>,
    bytes: std::sync::atomic::AtomicUsize,
    guard: std::sync::Mutex<Option<async_lock::MutexGuardArc<()>>>,
}

impl AudiencePermit {
    /// Take the exclusive writer claim. Only the first caller
    /// receives the guard; every later caller receives `None` and
    /// must not write.
    pub(crate) fn take_guard(&self) -> Option<async_lock::MutexGuardArc<()>> {
        self.inner
            .guard
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    /// Top up the reservation when the send's final addressed set
    /// charges more than the admission-time snapshot did. Never
    /// shrinks: an over-reservation is released only at drop.
    pub(crate) fn grow_to(&self, total: usize) -> Result<(), AudienceCapacityUnavailable> {
        let mut live = self
            .inner
            .registry
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let current = self.inner.bytes.load(std::sync::atomic::Ordering::SeqCst);
        if total <= current {
            return Ok(());
        }
        let delta = total - current;
        let still_ours = live
            .audience_committing
            .get(&self.inner.key)
            .is_some_and(|gate| Arc::ptr_eq(gate, &self.inner.gate));
        if !still_ours || live.audience_bytes.saturating_add(delta) > AUDIENCE_PERMIT_MAX_BYTES {
            return Err(AudienceCapacityUnavailable);
        }
        live.audience_bytes += delta;
        self.inner
            .bytes
            .store(total, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

impl Drop for AudiencePermitInner {
    fn drop(&mut self) {
        // Guard drops with the inner value after this runs, so the
        // entry is removed first and waiting readers then proceed
        // to the stored record.
        let mut live = self.registry.lock().unwrap_or_else(|p| p.into_inner());
        let key = &self.key;
        if live
            .audience_committing
            .get(key)
            .is_some_and(|gate| Arc::ptr_eq(gate, &self.gate))
        {
            live.audience_committing.remove(key);
        }
        live.audience_bytes = live
            .audience_bytes
            .saturating_sub(self.bytes.load(std::sync::atomic::Ordering::SeqCst));
    }
}

struct HistoryRetryCommit {
    gate: Arc<async_lock::Mutex<()>>,
    cached: Option<Arc<Vec<u8>>>,
}

impl HistoryPayloadRegistry {
    pub(crate) const CAPACITY: usize = 1024;

    pub(crate) fn insert(&mut self, key: HistoryPayloadKey, provenance: HistoryPayloadProvenance) {
        if self.entries.insert(key.clone(), provenance).is_none() {
            self.order.push_back(key);
            while self.order.len() > Self::CAPACITY {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                }
            }
        }
    }

    pub(crate) fn provenance_of(&self, group: &Jid, id: &str) -> Option<&HistoryPayloadProvenance> {
        let key = HistoryPayloadKey {
            group: group.clone(),
            message_id: id.to_owned(),
        };
        self.entries.get(&key)
    }

    #[cfg(test)]
    pub(crate) fn kind_of(&self, group: &Jid, id: &str) -> Option<HistoryPayloadKind> {
        self.provenance_of(group, id)
            .map(|provenance| provenance.kind)
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetrySessionPolicy {
    AllowPq,
    Classic,
}

type HistoryRetryWriteResult = Arc<std::sync::OnceLock<Result<(), String>>>;

struct HistoryRetryWrite {
    key: HistoryPayloadKey,
    provenance: HistoryPayloadProvenance,
    bytes: Arc<Vec<u8>>,
    gate: async_lock::MutexGuardArc<()>,
    result: Option<HistoryRetryWriteResult>,
}

pub(crate) struct HistoryRetryPublication {
    key: HistoryPayloadKey,
    bytes: Arc<Vec<u8>>,
    gate: Arc<async_lock::Mutex<()>>,
    result: Option<HistoryRetryWriteResult>,
}

impl std::fmt::Debug for HistoryRetryPublication {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryRetryPublication")
            .finish_non_exhaustive()
    }
}

impl HistoryRetryPublication {
    pub(crate) async fn confirm(&mut self, client: &Client) -> Result<(), String> {
        if let Some(result) = self.result.as_ref() {
            drop(self.gate.lock().await);
            let stored = result.get().cloned();
            self.result = None;
            return stored
                .unwrap_or_else(|| Err("history retry record write was interrupted".into()));
        }
        client
            .persistence_manager
            .backend()
            .store_sent_message(
                &self.key.group.to_string(),
                &self.key.message_id,
                &self.bytes,
            )
            .await
            .map_err(|error| error.to_string())
    }
}

pub(crate) struct HistoryRetryObserver {
    registry: Arc<std::sync::Mutex<HistoryPayloadRegistry>>,
    persistence: Arc<crate::store::persistence_manager::PersistenceManager>,
    runtime: Arc<dyn wacore::runtime::Runtime>,
    cache: Option<crate::cache::Cache<wacore::types::message::ChatMessageId, Arc<Vec<u8>>>>,
    pending: std::sync::Mutex<Option<HistoryRetryWrite>>,
}

impl wacore::socket::noise_socket::SendObserver for HistoryRetryObserver {
    fn should_discard(&self) -> bool {
        let Ok(write) = self.pending.lock() else {
            return true;
        };
        let Some(write) = write.as_ref() else {
            return true;
        };
        !crate::features::account_matches_owner(
            &self.persistence.get_device_snapshot(),
            write.provenance.owner_pn.as_ref(),
            write.provenance.owner_lid.as_ref(),
        )
    }

    fn sending(&self) {
        let Some(HistoryRetryWrite {
            key,
            provenance,
            bytes,
            gate,
            result,
        }) = self.pending.lock().ok().and_then(|mut write| write.take())
        else {
            return;
        };
        let registry = Arc::clone(&self.registry);
        let backend = self.persistence.backend_lease();
        if let Ok(mut live) = registry.lock() {
            live.insert(key.clone(), provenance);
            live.committing.insert(
                key.clone(),
                HistoryRetryCommit {
                    gate: Arc::clone(async_lock::MutexGuardArc::source(&gate)),
                    cached: self.cache.as_ref().map(|_| Arc::clone(&bytes)),
                },
            );
        }
        let cache = self.cache.clone();
        self.runtime.spawn_detached(Box::pin(async move {
            if let Some(cache) = cache {
                cache
                    .insert(
                        wacore::types::message::ChatMessageId {
                            chat: key.group.clone(),
                            id: key.message_id.clone().into(),
                        },
                        Arc::clone(&bytes),
                    )
                    .await;
            }
            let persisted = backend
                .store_sent_message(&key.group.to_string(), &key.message_id, &bytes)
                .await;
            if let Err(error) = &persisted {
                log::warn!("Failed to persist published group history for retry: {error}");
            }
            if let Some(result) = result {
                let _ = result.set(persisted.map_err(|error| error.to_string()));
            }
            if let Ok(mut live) = registry.lock()
                && live.committing.get(&key).is_some_and(|pending| {
                    Arc::ptr_eq(&pending.gate, async_lock::MutexGuardArc::source(&gate))
                })
            {
                live.committing.remove(&key);
            }
            drop(gate);
        }));
    }

    fn sent(&self) {}
}

pub(crate) struct PreparedRetransmission {
    pub(crate) scheduled: Option<crate::features::scheduled::ScheduledRetry>,
    pub(crate) route: RetransmissionRoute,
    pub(crate) session_policy: RetrySessionPolicy,
    pub(crate) chat: Jid,
    pub(crate) wire_requester: Jid,
    pub(crate) encryption_jid: Jid,
    pub(crate) message: Arc<wa::Message>,
    pub(crate) message_id: String,
    pub(crate) retry_count: u8,
    pub(crate) recipient: Option<Jid>,
    pub(crate) group_info: Option<RetryRoster>,
    /// Canonical unpadded protobuf bytes shared with the recent-message cache.
    /// Public retransmissions provide them; the automatic path may fall back
    /// to its already-decoded message when the cache bytes are unavailable.
    pub(crate) pre_encoded: Option<Arc<Vec<u8>>>,
    /// Stored envelope bytes carried from the receipt lookup, so
    /// the gate scans the exact unit the receipt decoded without a
    /// second store read (required on take-only backends).
    pub(crate) audience_envelope: Option<Arc<Vec<u8>>>,
}

pub(crate) enum RetryRoster {
    Public,
    Refreshed {
        info: crate::features::RetrySnapshot,
        generation: u64,
    },
    OwnRefresh {
        generation: u64,
        mode: wacore::types::message::AddressingMode,
    },
    Receipt {
        // Both authorization passes share this immutable roster. A remapped
        // alias must not substitute another member after the storage check.
        member: Option<usize>,
        info: Option<crate::features::RetrySnapshot>,
        generation: u64,
    },
}

struct HistoryRetryAuthorization {
    routing: Arc<wacore::client::context::GroupRoutingInfo>,
    deadline: Option<u64>,
}

fn validate_retransmission(
    chat: &Jid,
    requester: &Jid,
    message_id: &str,
    retry_count: u8,
    recipient: Option<&Jid>,
) -> Result<RetransmissionRoute, SendError> {
    if !(1..MAX_RETRY_COUNT).contains(&retry_count) {
        return Err(SendError::InvalidRequest(
            crate::error::InvalidSendRequest::InvalidArgument(
                crate::error::InvalidArgument::RetryCountOutOfRange,
            ),
        ));
    }
    validate_retransmission_route(chat, requester, message_id, recipient)
}

/// Route validation without a count check: the receipt path admits its
/// count through `parse_retry_count` first, where `0` is WA Web's
/// missing-attribute value and must not be rejected here.
fn validate_retransmission_route(
    chat: &Jid,
    requester: &Jid,
    message_id: &str,
    recipient: Option<&Jid>,
) -> Result<RetransmissionRoute, SendError> {
    if chat.is_empty() || requester.is_empty() {
        return Err(SendError::InvalidRequest(
            crate::error::InvalidSendRequest::EmptyField(
                crate::error::EmptyField::RetransmissionJids,
            ),
        ));
    }
    if message_id.is_empty() {
        return Err(SendError::InvalidRequest(
            crate::error::InvalidSendRequest::EmptyField(
                crate::error::EmptyField::RetransmissionMessageId,
            ),
        ));
    }

    let requester_is_user = matches!(
        requester.server,
        wacore_binary::Server::Pn
            | wacore_binary::Server::Lid
            | wacore_binary::Server::Hosted
            | wacore_binary::Server::HostedLid
            | wacore_binary::Server::Bot
    );
    if !requester_is_user {
        return Err(SendError::InvalidRequest(
            crate::error::InvalidSendRequest::InvalidRecipient {
                jid: Some(requester.clone()),
                requirement: crate::error::RecipientRequirement::UserDeviceJid,
            },
        ));
    }

    let route = if chat.is_group() {
        RetransmissionRoute::Group
    } else if chat.is_status_broadcast() {
        if !matches!(
            requester.server,
            wacore_binary::Server::Pn | wacore_binary::Server::Lid
        ) {
            return Err(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::InvalidRecipient {
                    jid: Some(requester.clone()),
                    requirement: crate::error::RecipientRequirement::PnOrLidDevice,
                },
            ));
        }
        RetransmissionRoute::Status
    } else if chat.is_broadcast_list() {
        if !matches!(
            requester.server,
            wacore_binary::Server::Pn | wacore_binary::Server::Lid
        ) {
            return Err(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::InvalidRecipient {
                    jid: Some(requester.clone()),
                    requirement: crate::error::RecipientRequirement::PnOrLidDevice,
                },
            ));
        }
        RetransmissionRoute::BroadcastList
    } else if matches!(
        chat.server,
        wacore_binary::Server::Pn
            | wacore_binary::Server::Lid
            | wacore_binary::Server::Hosted
            | wacore_binary::Server::HostedLid
            | wacore_binary::Server::Bot
    ) {
        RetransmissionRoute::Direct
    } else {
        return Err(SendError::InvalidRequest(
            crate::error::InvalidSendRequest::WrongChatKind {
                operation: "retransmission",
                jid: Some(chat.clone()),
                required: crate::error::ChatRequirement::SupportedChatClass,
            },
        ));
    };

    if recipient.is_some() && !matches!(route, RetransmissionRoute::Direct) {
        return Err(SendError::InvalidRequest(
            crate::error::InvalidSendRequest::InvalidArgument(
                crate::error::InvalidArgument::RecipientOnlyForDirectRetransmission,
            ),
        ));
    }
    if recipient.is_some_and(|recipient| {
        recipient.is_empty()
            || !matches!(
                recipient.server,
                wacore_binary::Server::Pn
                    | wacore_binary::Server::Lid
                    | wacore_binary::Server::Hosted
                    | wacore_binary::Server::HostedLid
                    | wacore_binary::Server::Bot
            )
    }) {
        return Err(SendError::InvalidRequest(
            crate::error::InvalidSendRequest::InvalidRecipient {
                jid: recipient.cloned(),
                requirement: crate::error::RecipientRequirement::UserJid,
            },
        ));
    }

    Ok(route)
}

pub(crate) enum RetryReceiptSendOutcome {
    Sent { included_keys: bool },
    Suppressed,
}

/// Whether `send_retry_receipt` drops the receipt regardless of state. WA Web's
/// sendRetryReceipt aborts only when `!to.isBot() && participant.isBot()`, with
/// participant null for DMs: a bot DM (chat == sender == bot) still retries,
/// only a bot reply in a non-bot group is dropped. Admission checks it first
/// so a receipt that never reaches the wire spends no policy budget.
pub(crate) fn retry_receipt_always_suppressed(info: &crate::types::message::MessageInfo) -> bool {
    info.source.is_bot_authored_non_bot_chat()
}

/// Separated chat and requester JIDs for retry receipt handling.
/// Mirrors WAWebHandleRetryRequest `getActualChatInfo` + `getTargetChat`.
struct RetryChatInfo {
    /// Bare chat JID (no device suffix) for message lookup.
    chat: Jid,
    /// Device-specific JID of the requesting device, for session management.
    requester: Jid,
    /// Raw `from` JID from the receipt, for stanza `to` attribute.
    /// WA Web preserves the original `from` (variable `m`) for the retry stanza.
    original_from: Jid,
    /// Receipt's `recipient` attribute, if present. WA Web's
    /// `handleRetryRequest` propagates this verbatim into the retry resend
    /// (only self-DM and bot receipts carry it).
    recipient: Option<Jid>,
    /// True if the requester is a bot JID (skip namespace normalization).
    is_bot: bool,
    /// WA Web's `bot_retry` parser path: only primary `@bot` JIDs, not legacy PN bots.
    is_fbid_bot_retry: bool,
}

fn is_fbid_bot_retry_jid(jid: &Jid) -> bool {
    jid.server == wacore_binary::Server::Bot && jid.device() == 0
}

/// Resolve the chat and requester JIDs from a retry receipt, separating
/// message-lookup concerns from session-management concerns.
/// Mirrors WAWebHandleRetryRequest `getActualChatInfo` + `getTargetChat`.
fn resolve_retry_chat_info(
    receipt: &Receipt,
    node: &NodeRef<'_>,
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
) -> Option<RetryChatInfo> {
    let from = &receipt.source.chat;

    if from.is_group() || from.is_status_broadcast() || from.is_broadcast_list() {
        // Group-like chats: chat is already the group/broadcast JID.
        // Requester is the participant attr (the actual retrying device).
        let participant = node.attrs().optional_jid("participant");
        let is_fbid_bot_retry =
            from.is_group() && participant.as_ref().is_some_and(is_fbid_bot_retry_jid);
        let requester = participant.unwrap_or_else(|| receipt.source.sender.clone());
        let is_bot = requester.is_bot();
        Some(RetryChatInfo {
            chat: from.clone(),
            requester,
            original_from: from.clone(),
            recipient: node.attrs().optional_jid("recipient"),
            is_bot,
            is_fbid_bot_retry,
        })
    } else {
        // DM: resolve chat target via getTargetChat logic.
        let recipient = node.attrs().optional_jid("recipient");
        let is_bot = from.is_bot();

        // WA Web getTargetChat (RetryRequest.js:339-371):
        // 1. Bot + recipient → chat = recipient
        // 2. Peer device + recipient → chat = recipient
        // 3. Peer device without recipient → WA Web aborts (returns null).
        // 4. Normal user → chat = asUserWidOrThrow(from) = from.to_user_jid()
        let is_peer = is_own_account_jid(from, own_pn, own_lid);

        let chat = if is_bot && let Some(r) = recipient.as_ref() {
            r.to_user_jid()
        } else if is_peer {
            match recipient.as_ref() {
                Some(r) => r.to_user_jid(),
                None => {
                    log::warn!("Ignoring peer device retry without recipient attr");
                    return None;
                }
            }
        } else {
            from.to_user_jid()
        };

        // Always keep the receipt sender as requester: for peer/bot retries with a
        // `recipient` attr, `chat` points at the conversation partner, not `from`.
        let requester = from.clone();

        Some(RetryChatInfo {
            chat,
            requester,
            original_from: from.clone(),
            recipient,
            is_bot,
            is_fbid_bot_retry: is_fbid_bot_retry_jid(from),
        })
    }
}

fn validate_retry_prekey_presence(
    keys_node: &NodeRef<'_>,
    is_fbid_bot_retry: bool,
) -> Result<(), RetryKeyBundleError> {
    if !is_fbid_bot_retry && keys_node.get_optional_child("key").is_none() {
        return Err(RetryKeyBundleError::MissingOneTimePreKey);
    }
    Ok(())
}

/// Every bundle rejection that needs no store or network access, checked
/// before the resend token is spent so a malformed bundle cannot starve a
/// later valid receipt. Installation re-derives the same parts after
/// admission; the parse is bounded by the stanza size.
fn validate_retry_key_bundle_shape(
    node: &NodeRef<'_>,
    keys_node: &NodeRef<'_>,
    requester: &Jid,
    is_fbid_bot_retry: bool,
) -> Result<(), RetryKeyBundleError> {
    validate_retry_prekey_presence(keys_node, is_fbid_bot_retry)?;
    if wacore::protocol::retry::extract_registration_id_from_node_ref(node).unwrap_or(0) == 0 {
        return Err(RetryKeyBundleError::InvalidRegistrationId);
    }
    let identity_bytes = keys_node
        .get_optional_child("identity")
        .and_then(get_bytes_content_ref)
        .ok_or(RetryKeyBundleError::MissingIdentityKey)?;
    let identity_key = PublicKey::from_djb_public_key_bytes(identity_bytes)
        .map_err(wacore::libsignal::protocol::SignalProtocolError::from)?;
    if requester.device != 0
        && keys_node
            .get_optional_child("device-identity")
            .and_then(get_bytes_content_ref)
            .is_none()
    {
        return Err(RetryKeyBundleError::CompanionOmitsDeviceIdentity);
    }
    if let Some(key_ref) = keys_node.get_optional_child("key") {
        let prekey_node = OneTimePreKeyNode::try_from_node_ref(key_ref)?;
        PublicKey::from_djb_public_key_bytes(prekey_node.public_bytes.as_bytes())
            .map_err(wacore::libsignal::protocol::SignalProtocolError::from)?;
    }
    let skey_ref = keys_node
        .get_optional_child("skey")
        .ok_or(RetryKeyBundleError::MissingSignedPreKey)?;
    let signed_prekey = SignedPreKeyNode::try_from_node_ref(skey_ref)?;
    let skey_public = PublicKey::from_djb_public_key_bytes(signed_prekey.public_bytes.as_bytes())
        .map_err(wacore::libsignal::protocol::SignalProtocolError::from)?;
    if !identity_key.verify_signature(&skey_public.serialize(), signed_prekey.signature.as_bytes())
    {
        return Err(RetryKeyBundleError::InvalidSignedPreKeySignature);
    }
    Ok(())
}

fn is_own_account(device: &wacore::store::Device, jid: &Jid) -> bool {
    is_own_account_jid(jid, device.pn.as_ref(), device.lid.as_ref())
}

// Counts share the same key so concurrent receipts serialize session repair.
fn build_retry_processing_key(chat: &Jid, message_id: &str, participant_jid: &Jid) -> String {
    let mut key = String::with_capacity(message_id.len() + 64);
    chat.push_to(&mut key);
    key.push(':');
    key.push_str(message_id);
    key.push(':');
    participant_jid.push_to(&mut key);
    key
}

/// A retry receipt that arrived while the same (chat, message, requester)
/// was already being processed, retained for the owner's next iteration.
pub(crate) struct QueuedRetry {
    retry_count: u8,
    has_keys: bool,
    receipt: Receipt,
    node: Arc<OwnedNodeRef>,
    /// Producer account binding captured when the receipt was
    /// accepted. The drain reparses under whatever account is live
    /// then; without this, a coalesced successor's contact would be
    /// queued under a replacement account.
    account: Option<Jid>,
    account_revision: u64,
}

struct PendingRetry {
    /// Identifies the processing task that owns this entry. A disconnect
    /// clears the table; the stale owner's finish must not remove or drain
    /// an entry a later connection created under the same key.
    owner: u64,
    queued: Option<Box<QueuedRetry>>,
}

/// Hard ceiling on simultaneously detached retry-receipt tasks, acquired
/// non-blocking before spawn. The value matches the live stanza
/// concurrency ceiling that generates receipts
/// (`crate::client::node_io::MESSAGE_LIVE_PERMITS`) without joining that
/// permit pool: retry owners are detached continuations, so their permits
/// never participate in drain/live quiescence. Each admitted task retains
/// one receipt node plus its processing state for the task's lifetime, and
/// the semaphore lives for the client's lifetime without reset on
/// reconnect, like the history-sync permits. Saturation drops the receipt
/// behind a local atomic counter: one warn on the first rejection of an
/// episode and one summary warn on recovery, with no per-receipt log line
/// and no IDs retained.
pub(crate) const RETRY_TASK_CAPACITY: usize = 64;

/// In-flight retry receipts, keyed by [`build_retry_processing_key`].
///
/// WA Web serializes retry requests per chat (`WAWebMessageQueue`) and
/// dedupes nothing, so a receipt that arrives mid-repair is processed
/// after it, not dropped. Dropping it here lost exactly the receipts that
/// matter most: a higher count carrying a fresh `<keys>` bundle. This
/// coalesces instead — at most one queued receipt per key, keeping the
/// highest count (a key bundle wins a tie) — so retention is bounded by
/// the in-flight keys, one node each, and only for the burst's duration.
#[derive(Default)]
pub(crate) struct PendingRetries {
    // Boxed lazily and dropped when empty: an idle client retains no table,
    // only the owner counter (the connected-retention gate measures this).
    #[allow(clippy::box_collection)]
    entries: Option<Box<std::collections::HashMap<String, PendingRetry>>>,
    /// Detached continuations (lane-timeout deferrals) by processing
    /// key, with their owner token. One per key: a second deferral
    /// for the same receipt coalesces into the running one instead
    /// of accumulating retained requests behind a stalled lane.
    // Boxed lazily and dropped when empty, like `entries`: an idle
    // client retains no deferred table (the connected-retention
    // gate measures this).
    #[allow(clippy::box_collection)]
    deferred: Option<Box<std::collections::HashMap<String, u64>>>,
    next_owner: u64,
}

pub(crate) enum RetryClaim {
    /// This task processes the receipt, then drains any queued successor.
    Owner(u64),
    /// A successor is already queued (or this receipt became it); the
    /// owner will process the highest-count receipt after its current one.
    Coalesced,
}

impl PendingRetries {
    pub(crate) fn len(&self) -> usize {
        // Deferred continuations retain their request behind the
        // lane after the receipt handler returns, so they count
        // as pending work in the memory report too.
        self.entries.as_ref().map_or(0, |entries| entries.len())
            + self.deferred.as_ref().map_or(0, |deferred| deferred.len())
    }

    pub(crate) fn clear(&mut self) {
        self.entries = None;
        self.deferred = None;
    }

    /// Register a detached continuation for `key`; `None` when one
    /// is already running for it (the caller drops its duplicate).
    fn claim_deferred(&mut self, key: &str) -> Option<u64> {
        let deferred = self.deferred.get_or_insert_default();
        if deferred.contains_key(key) {
            return None;
        }
        self.next_owner += 1;
        deferred.insert(key.to_owned(), self.next_owner);
        Some(self.next_owner)
    }

    fn release_deferred(&mut self, key: &str, owner: u64) {
        if let Some(deferred) = &mut self.deferred
            && deferred.get(key) == Some(&owner)
        {
            deferred.remove(key);
            if deferred.is_empty() {
                self.deferred = None;
            }
        }
    }

    fn entries_mut(&mut self) -> &mut std::collections::HashMap<String, PendingRetry> {
        self.entries.get_or_insert_default()
    }

    fn release_if_empty(&mut self) {
        if self.entries.as_ref().is_some_and(|e| e.is_empty()) {
            self.entries = None;
        } else if let Some(entries) = &mut self.entries {
            crate::client::release_after_burst_map(entries);
        }
    }

    fn claim(
        &mut self,
        key: &str,
        retry_count: u8,
        has_keys: bool,
        queue: impl FnOnce() -> QueuedRetry,
    ) -> RetryClaim {
        match self.entries_mut().get_mut(key) {
            None => {
                self.next_owner += 1;
                let owner = self.next_owner;
                self.entries_mut().insert(
                    key.to_owned(),
                    PendingRetry {
                        owner,
                        queued: None,
                    },
                );
                RetryClaim::Owner(owner)
            }
            Some(pending) => {
                let wins = pending.queued.as_ref().is_none_or(|queued| {
                    retry_count > queued.retry_count
                        || (retry_count == queued.retry_count && has_keys && !queued.has_keys)
                });
                if wins {
                    pending.queued = Some(Box::new(queue()));
                }
                RetryClaim::Coalesced
            }
        }
    }

    /// End one processing iteration. Returns the queued successor to run
    /// next under the same ownership, or `None` when the entry is released
    /// (including when a disconnect already cleared it).
    fn finish(&mut self, key: &str, owner: u64) -> Option<Box<QueuedRetry>> {
        let pending = self.entries.as_mut()?.get_mut(key)?;
        if pending.owner != owner {
            return None;
        }
        match pending.queued.take() {
            Some(queued) => Some(queued),
            None => {
                self.entries_mut().remove(key);
                self.release_if_empty();
                None
            }
        }
    }

    /// Release an entry whose owner was cancelled mid-iteration, dropping
    /// any queued successor with it.
    fn abandon(&mut self, key: &str, owner: u64) {
        if self
            .entries
            .as_ref()
            .and_then(|entries| entries.get(key))
            .is_some_and(|pending| pending.owner == owner)
        {
            self.entries_mut().remove(key);
            self.release_if_empty();
        }
    }
}

/// The admitted head of a retry receipt: everything coalescing and
/// processing need, parsed once before the claim.
struct RetryReceiptHead {
    message_id: String,
    retry_count: u8,
    has_keys: bool,
    info: RetryChatInfo,
    route: RetransmissionRoute,
    processing_key: String,
    device_snapshot: Arc<crate::store::Device>,
    /// Account binding captured when the receipt was accepted, so
    /// device-sync admission after the lookup wait cannot assign
    /// this receipt's contact to a replacement account.
    account: Option<Jid>,
    account_revision: u64,
}

struct PendingRetryGuard {
    pending: Arc<std::sync::Mutex<PendingRetries>>,
    key: String,
    owner: u64,
    armed: bool,
}

impl Drop for PendingRetryGuard {
    fn drop(&mut self) {
        if self.armed {
            self.pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .abandon(&self.key, self.owner);
        }
    }
}

/// Upper-bound charge for one permit: the payload is counted
/// twice because the retained snapshot Arc and the outgoing
/// envelope copy are live simultaneously during the write, plus
/// the scheduled wrapper when present and per-device envelope
/// entries. Computed over borrowed iterators with saturating
/// arithmetic and no allocation or cloning of the device list.
/// Backend-internal copies past the store call are serialized by
/// the backend's own write permit and are not charged here.
pub(crate) fn audience_charge<'a>(
    payload_len: usize,
    devices: impl Iterator<Item = &'a Jid>,
    scheduled: bool,
) -> usize {
    let mut charge = payload_len
        .saturating_mul(2)
        .saturating_add(6)
        .saturating_add(if scheduled { 10 } else { 0 });
    for device in devices {
        charge = charge.saturating_add(device.user.len().saturating_add(41));
    }
    charge
}

/// Charge for one resolved addressed snapshot, over its wire
/// devices plus frozen Signal addresses. Single compilation unit
/// for every top-up site; never inlined so callers share it.
#[inline(never)]
pub(crate) fn audience_charge_for(
    payload_len: usize,
    addressed: &wacore::send::ResolvedGroupDevices,
    scheduled: bool,
) -> usize {
    audience_charge(
        payload_len,
        addressed.devices().iter().chain(
            addressed
                .frozen_signal_addresses()
                .iter()
                .map(|(_, signal)| signal),
        ),
        scheduled,
    )
}

impl Client {
    fn history_payload_registry(&self) -> &HistoryPayloadRegistryHandle {
        self.history_payload_ids
            .get_or_init(HistoryPayloadRegistryHandle::default)
    }

    pub(crate) async fn prepare_history_retry_observer(
        &self,
        group: &Jid,
        message_id: &str,
        message: &wa::Message,
        mode: crate::features::GroupHistoryShareKind,
    ) -> Result<
        (
            Box<crate::send_observer::InternalSendObserver>,
            Arc<async_lock::Mutex<()>>,
            Option<HistoryRetryPublication>,
        ),
        SendError,
    > {
        let own = self.persistence_manager.get_device_snapshot();
        let provenance = HistoryPayloadProvenance {
            kind: if message.message_history_bundle.is_unset() {
                HistoryPayloadKind::Notice
            } else {
                HistoryPayloadKind::Bundle
            },
            mode,
            owner_pn: own.pn.clone(),
            owner_lid: own.lid.clone(),
            payload_digest: None,
        };
        let bytes = provenance.encode(message).ok_or_else(|| {
            SendError::InvalidRequest(crate::error::InvalidSendRequest::InvalidArgument(
                crate::error::InvalidArgument::GroupHistoryRetryRecordTooLarge,
            ))
        })?;
        let gate = Arc::new(async_lock::Mutex::new(()));
        let key = HistoryPayloadKey {
            group: group.clone(),
            message_id: message_id.to_owned(),
        };
        let bytes = Arc::new(bytes);
        let (result, publication) = if self.cache_config.recent_messages_enabled {
            (None, None)
        } else {
            let result = Arc::new(std::sync::OnceLock::new());
            (
                Some(Arc::clone(&result)),
                Some(HistoryRetryPublication {
                    key: key.clone(),
                    bytes: Arc::clone(&bytes),
                    gate: Arc::clone(&gate),
                    result: Some(result),
                }),
            )
        };
        let write = HistoryRetryWrite {
            key,
            provenance,
            bytes,
            gate: gate.lock_arc().await,
            result,
        };
        Ok((
            Box::new(crate::send_observer::InternalSendObserver::HistoryRetry(
                Box::new(HistoryRetryObserver {
                    registry: Arc::clone(self.history_payload_registry()),
                    persistence: Arc::clone(&self.persistence_manager),
                    runtime: Arc::clone(&self.runtime),
                    cache: self
                        .cache_config
                        .recent_messages_enabled
                        .then(|| self.recent_messages.clone()),
                    pending: std::sync::Mutex::new(Some(write)),
                }),
            )),
            gate,
            publication,
        ))
    }

    /// A handoff is immediately readable with L1 enabled, including the time
    /// before the detached writer can insert its bytes into the cache.
    pub(crate) async fn pending_history_retry_bytes(
        &self,
        group: &Jid,
        message_id: &str,
        consume: bool,
    ) -> Option<Arc<Vec<u8>>> {
        if !group.is_group() {
            return None;
        }
        let key = HistoryPayloadKey {
            group: group.clone(),
            message_id: message_id.to_owned(),
        };
        let gate = {
            let registry = self.history_payload_ids.get()?.lock().ok()?;
            let pending = registry.committing.get(&key)?;
            if !consume && let Some(bytes) = &pending.cached {
                return Some(Arc::clone(bytes));
            }
            Arc::clone(&pending.gate)
        };
        drop(gate.lock().await);
        None
    }

    /// Reserve capacity for one ordinary group send's audience
    /// write, before any send effect. The gate is locked (on a
    /// fresh mutex) before entering the registry, so pending state
    /// is sticky from reservation until the permit is dropped by
    /// its owner after the backend write finishes. Capacity is
    /// released only by that drop — never by a reader timeout.
    pub(crate) fn reserve_audience_permit(
        &self,
        group: &Jid,
        message_id: &str,
        charge: usize,
    ) -> Result<AudiencePermit, AudienceCapacityUnavailable> {
        let mut live = self
            .history_payload_registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if live.audience_committing.len() >= AUDIENCE_PERMIT_MAX_COUNT
            || live.audience_bytes.saturating_add(charge) > AUDIENCE_PERMIT_MAX_BYTES
        {
            return Err(AudienceCapacityUnavailable);
        }
        let gate = Arc::new(async_lock::Mutex::new(()));
        let guard = gate.try_lock_arc().expect("fresh mutex is uncontended");
        let key = HistoryPayloadKey {
            group: group.clone(),
            message_id: message_id.to_owned(),
        };
        if live.audience_committing.contains_key(&key) {
            return Err(AudienceCapacityUnavailable);
        }
        live.audience_committing
            .insert(key.clone(), Arc::clone(&gate));
        live.audience_bytes += charge;
        Ok(AudiencePermit {
            inner: Arc::new(AudiencePermitInner {
                registry: Arc::clone(self.history_payload_registry()),
                key,
                gate,
                bytes: std::sync::atomic::AtomicUsize::new(charge),
                guard: std::sync::Mutex::new(Some(guard)),
            }),
        })
    }

    /// Spawn the owning audience writer for one accepted ack. The
    /// exclusive claim is taken synchronously here; without it no
    /// writer runs. The permit is held until the store future
    /// completes, so capacity is released only at the real end of
    /// the backend write in normal operation.
    pub(crate) fn spawn_audience_bind(
        &self,
        snapshot: &crate::send::group_repair::GroupSendSnapshot,
        group: &Jid,
        id: &str,
    ) {
        let (Some(payload), Some(permit)) = (&snapshot.retry_payload, &snapshot.audience_permit)
        else {
            return;
        };
        let Some(held) = permit.take_guard() else {
            return;
        };
        let Some(client) = self.self_weak.get().and_then(std::sync::Weak::upgrade) else {
            return;
        };
        let payload = Arc::clone(payload);
        let permit = permit.clone();
        let devices = Arc::clone(&snapshot.devices);
        let group = group.clone();
        let id = id.to_owned();
        self.runtime.spawn_detached(Box::pin(async move {
            let _held = held;
            let _permit = permit;
            let mut addressed: Vec<Jid> = devices.devices().to_vec();
            addressed.extend(
                devices
                    .frozen_signal_addresses()
                    .iter()
                    .map(|(_, signal)| signal.clone()),
            );
            if !client
                .store_group_audience_record(&group, &id, &payload, &addressed)
                .await
            {
                log::warn!("Failed to bind audience evidence");
            }
        }));
    }

    /// Observe the matching in-flight audience write, if any, with
    /// the existing owned-marking budget. Readers never conclude or
    /// remove the entry; only the writer/owner does. Returns false
    /// only on budget expiry, which callers must treat as a denial
    /// for this resend rather than falling through to a stale read.
    pub(crate) async fn wait_for_audience_commit(&self, group: &Jid, message_id: &str) -> bool {
        self.wait_for_audience_commit_with(group, message_id, crate::send::OWNED_MARKING_WAIT)
            .await
    }

    pub(crate) async fn wait_for_audience_commit_with(
        &self,
        group: &Jid,
        message_id: &str,
        budget: std::time::Duration,
    ) -> bool {
        let gate = {
            let Some(registry) = self.history_payload_ids.get() else {
                return true;
            };
            let live = registry.lock().unwrap_or_else(|p| p.into_inner());
            live.audience_committing
                .get(&HistoryPayloadKey {
                    group: group.clone(),
                    message_id: message_id.to_owned(),
                })
                .cloned()
        };
        let Some(gate) = gate else {
            return true;
        };
        wacore::runtime::timeout(&*self.runtime, budget, gate.lock())
            .await
            .is_ok()
    }

    /// Whether an audience write for this key is currently in
    /// flight. Checked before reading the stored record so a
    /// concurrent recache cannot slip between the writer's store
    /// and its registry cleanup.
    pub(crate) fn has_audience_commit(&self, group: &Jid, message_id: &str) -> bool {
        let Some(registry) = self.history_payload_ids.get() else {
            return false;
        };
        let live = registry.lock().unwrap_or_else(|p| p.into_inner());
        live.audience_committing.contains_key(&HistoryPayloadKey {
            group: group.clone(),
            message_id: message_id.to_owned(),
        })
    }

    pub(crate) fn history_payload_kind(
        &self,
        group: &Jid,
        message_id: &str,
    ) -> Option<HistoryPayloadKind> {
        let provenance = self
            .history_payload_ids
            .get()?
            .lock()
            .ok()
            .and_then(|registry| registry.provenance_of(group, message_id).cloned())?;
        let own = self.persistence_manager.get_device_snapshot();
        crate::features::account_matches_owner(
            &own,
            provenance.owner_pn.as_ref(),
            provenance.owner_lid.as_ref(),
        )
        .then_some(provenance.kind)
    }

    #[cfg(test)]
    pub(crate) fn note_history_payload(
        &self,
        group: Jid,
        message_id: String,
        kind: HistoryPayloadKind,
        mode: crate::features::GroupHistoryShareKind,
        message: &wa::Message,
    ) {
        let own = self.persistence_manager.get_device_snapshot();
        if own.pn.is_none() && own.lid.is_none() {
            return;
        }
        let provenance = HistoryPayloadProvenance {
            kind,
            mode,
            owner_pn: own.pn.clone(),
            owner_lid: own.lid.clone(),
            payload_digest: history_payload_digest(message),
        };
        if let Ok(mut registry) = self.history_payload_registry().lock() {
            registry.insert(HistoryPayloadKey { group, message_id }, provenance);
        }
    }

    async fn resolve_history_retry_provenance(
        &self,
        group: &Jid,
        message_id: &str,
        message: &wa::Message,
    ) -> Result<HistoryPayloadProvenance, RetryPrepareError> {
        let has_bundle = !message.message_history_bundle.is_unset();
        let has_notice = !message.message_history_notice.is_unset();
        let expected_kind = match (has_bundle, has_notice) {
            (true, false) => HistoryPayloadKind::Bundle,
            (false, true) => HistoryPayloadKind::Notice,
            _ => return Err(RetryPrepareError::HistoryNestedPayloadNotAllowed),
        };
        let recorded = self.history_payload_ids.get().and_then(|registry| {
            registry
                .lock()
                .ok()?
                .provenance_of(group, message_id)
                .cloned()
        });
        let provenance =
            if let Some(provenance) = recorded.filter(|entry| entry.payload_digest.is_some()) {
                provenance
            } else {
                let record = self
                    .recent_message_bytes(group, message_id)
                    .await
                    .ok_or(RetryPrepareError::HistoryProvenanceUnavailable)?;
                HistoryPayloadProvenance::split(&record)
                    .map(|(entry, _)| entry)
                    .ok_or(RetryPrepareError::HistoryProvenanceUnavailable)?
            };
        let own = self.persistence_manager.get_device_snapshot();
        if !crate::features::account_matches_owner(
            &own,
            provenance.owner_pn.as_ref(),
            provenance.owner_lid.as_ref(),
        ) {
            return Err(RetryPrepareError::HistoryOwnerMismatch);
        }
        if provenance.kind != expected_kind {
            return Err(RetryPrepareError::HistoryPayloadKindMismatch);
        }
        if provenance.payload_digest.is_none()
            || provenance.payload_digest != history_payload_digest(message)
        {
            return Err(RetryPrepareError::HistoryPayloadKindMismatch);
        }
        Ok(provenance)
    }

    async fn resolve_retransmission_encryption_jid(
        &self,
        route: RetransmissionRoute,
        requester: &Jid,
    ) -> Result<Jid, wacore::store::error::StoreError> {
        if matches!(route, RetransmissionRoute::Status) && requester.is_pn() {
            return match self.get_lid_pn_entry(requester).await? {
                Some(mapping) => Ok(Jid {
                    user: wacore_binary::CompactString::new(&mapping.lid),
                    server: wacore_binary::Server::Lid,
                    device: requester.device,
                    agent: requester.agent,
                    integrator: requester.integrator,
                }),
                // WAWebResendStatusMsg explicitly falls back to the PN device
                // when no LID mapping is available.
                None => Ok(requester.clone()),
            };
        }
        Ok(self.resolve_encryption_jid(requester).await)
    }

    async fn refresh_retry_roster(
        &self,
        chat: &Jid,
        required_pn: Option<&Jid>,
    ) -> Result<crate::features::RetrySnapshot, RetryPrepareError> {
        let groups = self.groups();
        match wacore::runtime::timeout(
            &*self.runtime,
            crate::send::OWNED_MARKING_WAIT,
            groups.refresh_retry_routing(chat, required_pn),
        )
        .await
        {
            Ok(Ok(info)) => Ok(info),
            _ => Err(RetryPrepareError::GroupRecipientUnauthorized),
        }
    }

    /// Retransmit a message to one requesting device.
    ///
    /// The client derives the stanza from native protocol data and retains
    /// ownership of routing, encryption, sender-key tracking, persistence, and
    /// transport. The original message ID and retry count are preserved.
    /// A scheduled retransmission uses the cached classification and requires
    /// the original sealed envelope under the same chat and message ID.
    /// A history routing timeout returns an error without scheduling a resend.
    pub async fn retransmit_message(
        &self,
        request: MessageRetransmission,
    ) -> Result<(), SendError> {
        let route = validate_retransmission(
            &request.chat,
            &request.requester,
            request.message_id.as_str(),
            request.retry_count,
            request.recipient.as_ref(),
        )?;

        if matches!(route, RetransmissionRoute::Direct) {
            let snapshot = self.persistence_manager.get_device_snapshot();
            let requester_is_local = is_own_account_jid(
                &request.requester,
                snapshot.pn.as_ref(),
                snapshot.lid.as_ref(),
            );
            if request.recipient.is_some() {
                if !requester_is_local && !request.requester.is_bot() {
                    return Err(SendError::InvalidRequest(
                        crate::error::InvalidSendRequest::InvalidRecipient {
                            jid: Some(request.requester.clone()),
                            requirement: crate::error::RecipientRequirement::LocalDeviceOrBot,
                        },
                    ));
                }
            } else if requester_is_local {
                return Err(SendError::InvalidRequest(
                    crate::error::InvalidSendRequest::MissingMaterial(
                        crate::error::MissingMaterial::RetransmissionRecipient,
                    ),
                ));
            }

            let routing_chat = request.recipient.as_ref().unwrap_or(&request.requester);
            if !self
                .jids_share_user_identity(&request.chat, routing_chat)
                .await
                .map_err(|error| SendError::Store(wacore::error::BoxedErrorSource::new(error)))?
            {
                return Err(SendError::InvalidRequest(
                    crate::error::InvalidSendRequest::WrongChatKind {
                        operation: "direct retransmission",
                        jid: Some(request.chat.clone()),
                        required: crate::error::ChatRequirement::RoutingIdentityMatch,
                    },
                ));
            }
        }

        let history = wacore::send::contains_group_history_payload(&request.message);
        let ordinary_group = matches!(route, RetransmissionRoute::Group) && !history;
        let refresh =
            ordinary_group && request.group_metadata_freshness == crate::cache::Freshness::Refresh;
        if refresh
            && !self
                .wait_for_audience_commit(&request.chat, request.message_id.as_str())
                .await
        {
            return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
        }
        let encoded = waproto::codec::message_to_vec(&request.message);
        let (scheduled, has_envelope, record_read_safely, evidence) = {
            // Check pending before the read: a writer finishing
            // between the two could otherwise be overwritten by the
            // recache below after its envelope landed.
            let pending_at_entry = matches!(route, RetransmissionRoute::Group)
                && self.has_audience_commit(&request.chat, request.message_id.as_str());
            let cached = self
                .recent_message_bytes(&request.chat, request.message_id.as_str())
                .await;
            let has_envelope = pending_at_entry
                || cached
                    .as_deref()
                    .is_some_and(|bytes| strip_group_audience(bytes).is_some());
            // A group recache may only write when the existing
            // record was positively read. When it was absent or
            // unreadable (take-only backend, evicted L1), skipping
            // the write preserves whatever evidence the backend
            // holds instead of overwriting it sight unseen; the
            // authorization gate below still fails closed.
            let record_read_safely = cached.is_some();
            let stored = cached.as_deref().map(|bytes| {
                let payload = strip_group_audience(bytes).unwrap_or(bytes);
                crate::features::scheduled::ScheduledRetry::split(payload)
            });
            let scheduled = match stored {
                Some((Some(retry), payload)) if payload == encoded.as_slice() => Some(retry),
                Some((Some(_), _)) => {
                    return Err(SendError::InvalidRequest(
                        crate::error::InvalidSendRequest::MissingMaterial(
                            crate::error::MissingMaterial::OriginalSealedEnvelope,
                        ),
                    ));
                }
                _ if crate::ScheduledMessage::from_message(&request.message).is_some() => {
                    return Err(SendError::InvalidRequest(
                        crate::error::InvalidSendRequest::MissingMaterial(
                            crate::error::MissingMaterial::OriginalRetryRecord,
                        ),
                    ));
                }
                _ => None,
            };
            (
                scheduled,
                has_envelope,
                record_read_safely,
                cached.filter(|_| refresh),
            )
        };
        if history {
            if !matches!(route, RetransmissionRoute::Group) || !request.chat.is_group() {
                return Err(RetryPrepareError::HistoryRequiresGroupRoute.into());
            }
            self.resolve_history_retry_provenance(
                &request.chat,
                request.message_id.as_str(),
                &request.message,
            )
            .await?;
        }

        let mut encryption_jid = self
            .resolve_retransmission_encryption_jid(route, &request.requester)
            .await?;
        let group_info = if refresh {
            let generation = self
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire);
            let own = self.persistence_manager.get_device_snapshot();
            let wire = &request.requester;
            let requesters = [wire.clone(), encryption_jid.clone()];
            if requesters.iter().any(|jid| jid.is_hosted())
                || history_requester_is_sending_device(
                    &requesters,
                    own.pn.as_ref(),
                    own.lid.as_ref(),
                )
            {
                return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
            }
            let own_request = own_device_verified(&requesters, own.pn.as_ref(), own.lid.as_ref());
            if own_request {
                drop(evidence);
                let mode = wacore::runtime::timeout(
                    &*self.runtime,
                    crate::send::OWNED_MARKING_WAIT,
                    self.groups().refresh_retry_addressing(&request.chat),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or(RetryPrepareError::GroupRoutingUnavailable)?;
                encryption_jid = self.resolve_encryption_jid(wire).await;
                Some(RetryRoster::OwnRefresh { generation, mode })
            } else {
                let bytes = evidence
                    .as_deref()
                    .ok_or(RetryPrepareError::GroupRecipientUnauthorized)?;
                let (hit, payload) = group_audience_hit(bytes, &[wire, &encryption_jid])
                    .ok_or(RetryPrepareError::GroupRecipientUnauthorized)?;
                // The schedule was classified from this same record above.
                if crate::features::scheduled::ScheduledRetry::split(payload).1
                    != encoded.as_slice()
                {
                    return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
                }
                let needs_alias = !hit;
                if needs_alias && (!wire.is_pn() || !has_lid_candidate(bytes, wire)) {
                    return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
                }
                drop(evidence);
                let info = self
                    .refresh_retry_roster(&request.chat, needs_alias.then_some(wire))
                    .await?;
                encryption_jid = self.resolve_encryption_jid(wire).await;
                if needs_alias
                    && (!encryption_jid.is_lid()
                        || !info
                            .phone_jid_for_lid_user(&encryption_jid.user)
                            .is_some_and(|pn| same_participant_jid(pn, wire)))
                {
                    return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
                }
                Some(RetryRoster::Refreshed { info, generation })
            }
        } else {
            matches!(route, RetransmissionRoute::Group).then_some(RetryRoster::Public)
        };
        if matches!(route, RetransmissionRoute::Status) {
            let chat_key = request.chat.to_string();
            self.mark_forget_sender_key(&chat_key, std::slice::from_ref(&encryption_jid))
                .await?;
        }

        let MessageRetransmission {
            chat,
            requester: wire_requester,
            message,
            message_id,
            retry_count,
            recipient,
            group_metadata_freshness: _,
        } = request;
        let message_id = message_id.into_string();
        let pre_encoded = Arc::new(encoded);
        // Recaching plain bytes renews retention. The recheck
        // narrows the envelope-overwrite window but does not close
        // it: closing it would need a conditional store write.
        let has_envelope_now = has_envelope
            || self.has_audience_commit(&chat, &message_id)
            || self
                .recent_message_bytes(&chat, &message_id)
                .await
                .as_deref()
                .is_some_and(|bytes| strip_group_audience(bytes).is_some());
        let recache = if ordinary_group && record_read_safely && !has_envelope_now {
            let own = self.persistence_manager.get_device_snapshot();
            own_device_verified(
                &[wire_requester.clone(), encryption_jid.clone()],
                own.pn.as_ref(),
                own.lid.as_ref(),
            )
        } else {
            !ordinary_group
        };
        if scheduled.is_none() && !history && !has_envelope_now && recache {
            // An existing envelope unit stays untouched; recaching
            // supplied bytes over it would strip its evidence.
            self.add_recent_message(&chat, &message_id, &message, Some(Arc::clone(&pre_encoded)))
                .await;
        }
        self.retransmit_message_prepared(PreparedRetransmission {
            scheduled,
            route,
            session_policy: RetrySessionPolicy::AllowPq,
            wire_requester,
            encryption_jid,
            chat,
            message: Arc::new(message),
            message_id,
            retry_count,
            recipient,
            group_info,
            pre_encoded: Some(pre_encoded),
            audience_envelope: None,
        })
        .await
    }

    /// Non-blocking admission for one detached retry-receipt task. The
    /// caller moves the guard into the spawned future, so capacity is
    /// released when the task ends or is dropped before its first poll.
    #[inline(never)]
    pub(crate) fn try_acquire_retry_task_permit(&self) -> Option<async_lock::SemaphoreGuardArc> {
        let permit = self.retry_task_permits.try_acquire_arc()?;
        // Diagnostic counter only, never synchronization for other data:
        // the fast path is one relaxed load, and the swap runs solely when
        // a saturation episode was recorded. Concurrent rejections may be
        // attributed to the next summary; no count is lost, but episode
        // boundaries are best-effort.
        if self
            .retry_task_saturation_drops
            .load(std::sync::atomic::Ordering::Relaxed)
            > 0
        {
            let dropped = self
                .retry_task_saturation_drops
                .swap(0, std::sync::atomic::Ordering::Relaxed);
            if dropped > 0 {
                log::warn!("Retry task capacity recovered after {dropped} dropped receipts");
            }
        }
        Some(permit)
    }

    fn admit_retry_task(&self) -> Option<Arc<async_lock::SemaphoreGuardArc>> {
        let Some(permit) = self.try_acquire_retry_task_permit() else {
            self.record_retry_task_saturation();
            return None;
        };
        Some(Arc::new(permit))
    }

    /// One slot covers the receipt and any retirement that outlives it.
    /// At capacity the callback never runs and no task is spawned.
    pub(crate) fn spawn_admitted_retry_task<F, Fut>(&self, task: F) -> bool
    where
        F: FnOnce(Arc<async_lock::SemaphoreGuardArc>) -> Fut,
        Fut: Future<Output = ()> + wacore::runtime::Spawnable,
    {
        let Some(permit) = self.admit_retry_task() else {
            return false;
        };
        let future = task(Arc::clone(&permit));
        self.runtime.spawn_detached(Box::pin(async move {
            let _permit = permit;
            future.await;
        }));
        true
    }

    /// Record one saturation rejection. Warns once per saturation episode;
    /// the counter is summarized and reset by the next successful admission.
    #[cold]
    pub(crate) fn record_retry_task_saturation(&self) {
        let counter = &self.retry_task_saturation_drops;
        let first = loop {
            let current = counter.load(std::sync::atomic::Ordering::Relaxed);
            let next = current.saturating_add(1);
            if counter
                .compare_exchange_weak(
                    current,
                    next,
                    std::sync::atomic::Ordering::Relaxed,
                    std::sync::atomic::Ordering::Relaxed,
                )
                .is_ok()
            {
                break current == 0;
            }
        };
        if first {
            log::warn!("Dropping retry receipts: retry task capacity full");
        }
    }

    #[cfg(test)]
    pub(crate) async fn handle_retry_receipt(
        self: &Arc<Self>,
        receipt: &Receipt,
        node: &Arc<OwnedNodeRef>,
    ) -> Result<(), RetryReceiptError> {
        let Some(permit) = self.admit_retry_task() else {
            return Ok(());
        };
        self.handle_admitted_retry_receipt(receipt, node, &permit)
            .await
    }

    /// Handle an inbound `<receipt type="retry">`.
    ///
    /// WA Web authorizes these through `isRetryEligible` (`WAWebApiMessageInfoStore`).
    /// We enforce the reject reasons that need no per-recipient state:
    /// `HIGH_RETRY_COUNT` (the `MAX_RETRY_COUNT` refusal), `MESSAGE_EXPIRED` /
    /// `RECORD_MISSING` (the recent-message cache miss), and `DEVICE_NOT_IN_DATABASE`
    /// (`should_drop_unknown_device_retry`); identity changes are handled during
    /// repair (reg-id mismatch + base-key collision in `reconcile_retry_session`).
    /// `ALREADY_DELIVERED` and `DEVICE_NOT_RECIPIENT` need a per-(message, device)
    /// receipt store we do not keep, so they are a known parity gap, not enforced here.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.retry.handle_receipt", level = "debug", skip_all, fields(chat = %receipt.source.chat.observe(), sender = %receipt.source.sender.observe(), count = tracing::field::Empty), err(Debug)))]
    pub(crate) async fn handle_admitted_retry_receipt(
        self: &Arc<Self>,
        receipt: &Receipt,
        node: &Arc<OwnedNodeRef>,
        permit: &Arc<async_lock::SemaphoreGuardArc>,
    ) -> Result<(), RetryReceiptError> {
        let Some(head) = self.parse_retry_receipt_head(receipt, node)? else {
            return Ok(());
        };
        let claim = self
            .pending_retries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .claim(
                &head.processing_key,
                head.retry_count,
                head.has_keys,
                || QueuedRetry {
                    retry_count: head.retry_count,
                    has_keys: head.has_keys,
                    receipt: receipt.clone(),
                    node: Arc::clone(node),
                    account: head.account.clone(),
                    account_revision: head.account_revision,
                },
            );
        let owner = match claim {
            RetryClaim::Owner(owner) => owner,
            RetryClaim::Coalesced => {
                log::debug!(
                    "Coalescing retry for message {} in {} from {}: a retry is already in progress, the highest count runs next.",
                    ObservedId::new(&head.message_id),
                    head.info.chat.observe(),
                    head.info.requester.observe()
                );
                return Ok(());
            }
        };
        // The guard releases the entry if this task is cancelled
        // mid-iteration; normal completion disarms it after draining.
        let mut guard = PendingRetryGuard {
            pending: Arc::clone(&self.pending_retries),
            key: head.processing_key.clone(),
            owner,
            armed: true,
        };
        let mut first_error = None;
        let mut current: Option<(RetryReceiptHead, Option<Box<QueuedRetry>>)> = Some((head, None));
        while let Some((head, owned)) = current.take() {
            let (receipt, node) = match &owned {
                Some(queued) => (&queued.receipt, &queued.node),
                None => (receipt, node),
            };
            if let Err(error) = self
                .process_retry_receipt(head, receipt, node, permit)
                .await
                && first_error.is_none()
            {
                first_error = Some(error);
            }
            // Drain the coalesced successor, if any, under the same
            // ownership; a successor that no longer parses still leaves
            // room for a newer one queued behind it.
            current = loop {
                let next = self
                    .pending_retries
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .finish(&guard.key, owner);
                match next {
                    None => break None,
                    Some(queued) => {
                        match self.parse_retry_receipt_head(&queued.receipt, &queued.node) {
                            Ok(Some(mut head)) => {
                                head.account = queued.account.clone();
                                head.account_revision = queued.account_revision;
                                break Some((head, Some(queued)));
                            }
                            Ok(None) => continue,
                            Err(error) => {
                                if first_error.is_none() {
                                    first_error = Some(error);
                                }
                                continue;
                            }
                        }
                    }
                }
            };
        }
        guard.armed = false;
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn parse_retry_receipt_head(
        &self,
        receipt: &Receipt,
        node: &Arc<OwnedNodeRef>,
    ) -> Result<Option<RetryReceiptHead>, RetryReceiptError> {
        let nr = node.get();
        let retry_child = nr
            .get_optional_child("retry")
            .ok_or(RetryReceiptError::MissingRetryChild)?;
        let message_id = retry_child
            .get_attr("id")
            .map(|v| v.as_str())
            .ok_or(RetryReceiptError::MissingRetryId)?
            .into_owned();
        let declared_count = retry_child.get_attr("count").map(|v| v.as_str());
        let retry_count = match wacore::protocol::retry::parse_retry_count(
            declared_count.as_deref(),
        ) {
            wacore::protocol::retry::RetryCount::Admitted(count) => count,
            wacore::protocol::retry::RetryCount::Refused => {
                // Logged at debug: remote-driven, expected and fully handled —
                // WA Web emits this refusal via WALogger.LOG, not WARN.
                debug!(
                    "Skipping retry for message {} from {} with an invalid count or a count at or above {}",
                    ObservedId::new(&message_id),
                    receipt.source.sender.observe(),
                    MAX_RETRY_COUNT
                );
                wacore::telemetry::retry_refused();
                return Ok(None);
            }
        };
        // Record the count on the span so retry-storm depth is aggregable per
        // sender.
        #[cfg(feature = "tracing")]
        tracing::Span::current().record("count", retry_count);

        let (device_snapshot, account_revision) = self
            .persistence_manager
            .get_device_snapshot_and_account_revision();
        let account = crate::store::persistence_manager::effective_paired_identity(
            device_snapshot.pn.as_ref(),
            device_snapshot.lid.as_ref(),
        )
        .map(|jid| jid.to_non_ad());
        let Some(info) = resolve_retry_chat_info(
            receipt,
            nr,
            device_snapshot.pn.as_ref(),
            device_snapshot.lid.as_ref(),
        ) else {
            return Ok(None);
        };
        let route = match validate_retransmission_route(
            &info.chat,
            &info.requester,
            &message_id,
            info.recipient.as_ref(),
        ) {
            Ok(route) => route,
            Err(error) => {
                debug!("Ignoring malformed retry request: {error}");
                return Ok(None);
            }
        };
        // A malformed bundle is rejected before the claim, so it can neither
        // spend the resend token nor displace a valid queued successor by
        // winning the key-bundle tie-break.
        if let Some(keys_node) = nr.get_optional_child("keys")
            && let Err(error) = validate_retry_key_bundle_shape(
                nr,
                keys_node,
                &info.requester,
                info.is_fbid_bot_retry,
            )
        {
            log::warn!(
                "Key bundle present but rejected for {}: {error} — aborting retry resend",
                info.requester.observe()
            );
            return Ok(None);
        }
        let processing_key = build_retry_processing_key(&info.chat, &message_id, &info.requester);
        Ok(Some(RetryReceiptHead {
            message_id,
            retry_count,
            has_keys: nr.get_optional_child("keys").is_some(),
            info,
            route,
            processing_key,
            device_snapshot,
            account,
            account_revision,
        }))
    }

    async fn process_retry_receipt(
        self: &Arc<Self>,
        head: RetryReceiptHead,
        receipt: &Receipt,
        node: &Arc<OwnedNodeRef>,
        permit: &Arc<async_lock::SemaphoreGuardArc>,
    ) -> Result<(), RetryReceiptError> {
        let nr = node.get();
        let RetryReceiptHead {
            message_id,
            retry_count,
            has_keys: keys_node_present,
            mut info,
            route,
            processing_key: _,
            device_snapshot,
            account,
            account_revision,
        } = head;

        // A retry from a device missing from our registry signals a stale device
        // list for this user, so refresh it (rate-limited, dedup'd) to learn the
        // device for the next send. Done before the message-cache lookup so an
        // evicted retry still triggers it.
        let sender_device_id = info.requester.device();
        let device_known = self
            .has_device_for_jid(&info.requester, sender_device_id)
            .await;
        if !device_known {
            // Parity with WA Web's MdRetryFromUnknownDevice WAM (id 2178), which
            // commits here only — not from the shared inbound device sync, which
            // schedule_unknown_device_sync is also called from elsewhere.
            wacore::telemetry::retry_unknown_device(if sender_device_id == 0 {
                "primary"
            } else {
                "companion"
            });
            self.schedule_unknown_device_sync_bound(
                info.requester.to_non_ad(),
                receipt.offline,
                account,
                account_revision,
            )
            .await;
        }

        let Some(admission) = route.device_checked(device_known, keys_node_present) else {
            warn!(
                "handle_retry_receipt: device not found for device={}, user={}",
                sender_device_id,
                info.requester.observe()
            );
            return Ok(());
        };

        // Check if this is a retry from our own device (peer).
        let is_peer = is_own_account_jid(
            &info.requester,
            device_snapshot.pn.as_ref(),
            device_snapshot.lid.as_ref(),
        );

        // Volume-throttling inbound retries diverges from WA Web (which
        // processes every receipt), so it is an operator opt-in, gated here
        // before the expensive repair stages below. Own devices (`is_peer`) and
        // DMs are never gated: dropping their retries has no safe SKDM fallback.
        if admission.operator_policy_applies(is_peer)
            && let Some(policy) = self.retry_admission.as_ref()
            && policy.decide(&crate::RetryContext {
                chat: &info.chat,
                requester: &info.requester,
                retry_count,
            }) == crate::RetryDecision::Drop
        {
            debug!(
                "Retry receipt from {} in {} dropped by RetryAdmission policy",
                info.requester.observe(),
                info.chat.observe()
            );
            return Ok(());
        }

        // Lookup before any repair: the aggregate rate cap below must be
        // spent only on receipts that will actually resend, and it must
        // gate every destructive repair step after it.
        let lookup = admission.admitted();

        if matches!(route, RetransmissionRoute::Group)
            && !self.wait_for_audience_commit(&info.chat, &message_id).await
        {
            debug!(
                "Dropping retry for message {} in {}: audience write still pending past budget",
                ObservedId::new(&message_id),
                info.chat.observe()
            );
            return Ok(());
        }
        let Some((record, alt_chat)) = self
            .lookup_retry_record(&info.chat, &message_id, false)
            .await
        else {
            // The cache cannot say whether this ID was a pairwise
            // history bundle, so consult the ID registry: bundles
            // must never trigger sender-key repair, while unknown
            // IDs fail closed toward the ordinary repair path.
            let is_history_bundle = self.history_payload_kind(&info.chat, &message_id)
                == Some(HistoryPayloadKind::Bundle);
            // No resend follows a miss, so no rate budget is spent; the
            // bundle install and fresh-SKDM mark are the only repair left.
            if lookup.install_missing_keys() {
                let jid = self
                    .resolve_retransmission_encryption_jid(route, &info.requester)
                    .await?;
                if self
                    .install_retry_key_bundle(&info, &jid, nr, is_peer)
                    .await
                    .is_none()
                {
                    return Ok(());
                }
                if lookup.repair_missing_sender_key(is_history_bundle) {
                    let roster = sender_key::cached_roster(self, &info.chat).await;
                    self.mark_requester_for_fresh_skdm(&info, &jid, roster.as_deref())
                        .await;
                }
            }
            log::debug!(
                "Ignoring retry for message {message_id}: already handled or not found in cache.",
                message_id = ObservedId::new(&message_id)
            );
            return Ok(());
        };
        if let Some(history) = record.history.as_ref()
            && let Ok(mut registry) = self.history_payload_registry().lock()
        {
            registry.insert(
                HistoryPayloadKey {
                    group: info.chat.clone(),
                    message_id: message_id.clone(),
                },
                history.clone(),
            );
        }
        if wacore::send::contains_group_history_payload(&record.message) {
            self.resolve_history_retry_provenance(&info.chat, &message_id, &record.message)
                .await
                .map_err(SendError::from)?;
        }
        if record.consumed {
            if let Some(envelope) = record.audience_envelope.clone() {
                // Restore the exact enveloped unit (scheduled wrapper
                // included) instead of re-encoding plain bytes over it.
                self.store_wrapped_audience_record(&info.chat, &message_id, (*envelope).clone())
                    .await;
            } else if let Some(retry) = record.scheduled {
                if let Err(error) = self
                    .store_scheduled_retry(&info.chat, &message_id, &record.message, retry)
                    .await
                {
                    log::warn!(
                        "Failed to restore scheduled retry record {}: {error}",
                        ObservedId::new(&message_id)
                    );
                }
            } else if let Some(history) = record.history {
                if let Some(bytes) = history.encode(&record.message)
                    && let Err(error) = self
                        .persistence_manager
                        .backend()
                        .store_sent_message(&info.chat.to_string(), &message_id, &bytes)
                        .await
                {
                    log::warn!("Failed to restore published group history for retry: {error}");
                }
            } else {
                self.add_recent_message(&info.chat, &message_id, &record.message, None)
                    .await;
            }
        }

        // When message was found via alternate PN<->LID key, the Signal session
        // lives in the stored message's namespace (not the receipt's). Build the
        // encryption JID from that namespace + requester's device, skipping
        // resolve_encryption_jid (which would map back to the primary namespace).
        // WA Web: `e.from.isBot() ? (p = e.from) : (p = d.isLid() ? toLid(e.from) : toPn(e.from))`
        // Bots skip namespace normalization (WAWebHandleRetryRequest:311-312).
        // For peer retries (`is_peer`) in a 1:1 chat with another user, `alt_chat`
        // is the conversation partner's alternate JID, not our own device's
        // account; resolve our own device's encryption namespace through
        // `resolve_retransmission_encryption_jid`. For self-chat, `alt_chat` is
        // our own account's alternate namespace and still identifies the session.
        let resolved_jid = if let Some(alt_chat) = alt_chat
            && !info.is_bot
            && (!is_peer
                || is_own_account_jid(
                    &alt_chat,
                    device_snapshot.pn.as_ref(),
                    device_snapshot.lid.as_ref(),
                )) {
            let requester = &info.requester;
            info.requester = Jid {
                user: alt_chat.user,
                server: alt_chat.server.with_hosting(requester.is_hosted()),
                device: requester.device,
                agent: requester.agent,
                integrator: requester.integrator,
            };
            info.requester.clone()
        } else {
            self.resolve_retransmission_encryption_jid(route, &info.requester)
                .await?
        };

        let scheduled = record.scheduled;
        let original_msg = record.message;
        let is_history_bundle = !original_msg.message_history_bundle.is_unset();
        // Aggregate per-chat cap on every route, spent only now that the
        // message is known to exist and before install, the fresh-SKDM
        // mark, rotation, reconcile or session deletion can mutate state
        // for a resend that will not happen. A throttled receipt is dropped
        // without repair; only another eligible receipt recovers it.
        let rate_admission = lookup.found(is_history_bundle);
        if !self
            .resend_rate_limiter
            .try_acquire_with_clock(&info.chat, || self.runtime.monotonic_time())
            .await
        {
            debug!(
                "Throttling resend of {} to {}: per-chat resend rate cap reached",
                ObservedId::new(&message_id),
                info.chat.observe()
            );
            return Ok(());
        }
        let session_repair = rate_admission.admitted();

        let generation = self
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let cached_group_info = if info.chat.is_group() && !is_history_bundle {
            self.groups().retry_roster(&info.chat).await
        } else {
            None
        };

        // Authorize ordinary group resends before install or
        // sender-key marking can mutate state for a resend that
        // will not happen. The return is deferred until after the
        // pre-existing unknown-device rotation below, preserving
        // the established install-then-rotate order on the accepted
        // path; on the denied path only that rotation runs. The
        // common gate in retransmit_message_prepared_inner
        // rechecks authoritatively.
        let mut authorized = true;
        let mut member = None;
        if matches!(route, RetransmissionRoute::Group)
            && !wacore::send::contains_group_history_payload(&original_msg)
        {
            let stored;
            let bytes: &[u8] = match &record.audience_envelope {
                Some(envelope) => envelope,
                None => {
                    stored = self.recent_message_bytes(&info.chat, &message_id).await;
                    stored.as_ref().map_or(&[][..], |v| v.as_slice())
                }
            };
            let audience = envelope_authorizes(
                self,
                bytes,
                &info.requester,
                &resolved_jid,
                device_snapshot.pn.as_ref(),
                device_snapshot.lid.as_ref(),
                cached_group_info
                    .as_ref()
                    .map(|roster| roster.info.as_ref()),
                Some(&info.chat),
                scheduled.map(|retry| (retry.kind as u8, retry.scheduled_at)),
                &original_msg,
                None,
            )
            .await;
            authorized = audience.is_ok();
            member = audience.ok().and_then(|audience| audience.member());
            if !authorized {
                debug!(
                    "Dropping group resend of {} to {}: requester is not a verified recipient",
                    ObservedId::new(&message_id),
                    info.requester.observe()
                );
            }
        }

        // Install only after rate admission, on every route, and
        // only for an authorized resend. The installed policy is
        // honored on direct receipts; group-like routes resend
        // classic, as they did when they installed before the lookup.
        let mut session_policy = RetrySessionPolicy::Classic;
        if authorized {
            let Some(installed_policy) = self
                .install_retry_key_bundle(&info, &resolved_jid, nr, is_peer)
                .await
            else {
                return Ok(());
            };
            session_policy = if matches!(route, RetransmissionRoute::Direct) {
                installed_policy
            } else {
                RetrySessionPolicy::Classic
            };
            // Publish cold only once the session can carry the SKDM: the mark
            // waits on the distribution guard, the install above does not.
            if session_repair.refresh_sender_key() {
                self.mark_requester_for_fresh_skdm(
                    &info,
                    &resolved_jid,
                    cached_group_info
                        .as_ref()
                        .map(|snapshot| snapshot.info.as_ref()),
                )
                .await;
            }
        }

        // Missing local metadata for a history notice says nothing about
        // the sender. Its separate history policy resolves membership later.
        let mut rotated_sender_key = false;
        if session_repair.rotate_sender_key(info.requester.is_lid(), false)
            && (original_msg.message_history_notice.is_unset() || cached_group_info.is_some())
        {
            let group_jid = info.chat.to_string();
            // WAWebApiParticipantStore distinguishes a tracked device from
            // an unknown PN. Tracking alone never grants resend permission.
            let skip_rotation = match &cached_group_info {
                _ if is_peer => true,
                Some(g) => g
                    .participants
                    .iter()
                    .any(|p| same_account_user(p, &info.requester)),
                None if !authorized => {
                    // Bounded: a stalled tracking read must not hold
                    // the denied receipt. Unknown tracking skips
                    // rotation; the resend is already denied.
                    let check = async {
                        // Tracking and intent share the read budget so the
                        // optional roster can still establish a departure.
                        let deadline = self.runtime.sleep(crate::send::OWNED_MARKING_WAIT * 5 / 6);
                        let devices = self.skdm_device_map(&group_jid).await;
                        let tracked_lid =
                            resolved_jid.is_lid() && devices.key_status(&resolved_jid).is_some();
                        let tracked = tracked_lid || devices.key_status(&info.requester).is_some();
                        let groups = self.groups();
                        let member = async {
                            match groups.retry_membership_hint(&info.chat).await {
                                None => tracked,
                                Some(hint) => {
                                    hint.participants
                                        .iter()
                                        .any(|p| same_participant_jid(p, &info.requester))
                                        || (tracked_lid
                                            && groups.tracked_lid_in_hint(
                                                &info.chat,
                                                &hint,
                                                &info.requester,
                                                &resolved_jid,
                                            ))
                                }
                            }
                        };
                        if tracked {
                            self.finish_pending_retry_retirement(
                                &info.chat, deadline, permit, member,
                            )
                            .await
                        } else {
                            member.await
                        }
                    };
                    wacore::runtime::timeout(&*self.runtime, crate::send::OWNED_MARKING_WAIT, check)
                        .await
                        .unwrap_or(true)
                }
                None => true,
            };

            if !skip_rotation {
                log::warn!(
                    "Unknown device {} in group {} — forcing full sender key rotation \
                     (matches WA Web's rotateKey behavior)",
                    info.requester.observe(),
                    info.chat.observe()
                );
                let _distribution_guard = self.group_distribution_lock(&info.chat).await;

                // WA Web: deleteGroupSenderKeyInfo(groupWid, ownWid) — delete our own
                // sender key for forward secrecy. When addressing mode is known,
                // delete only that namespace; otherwise both.
                let addressing_mode = cached_group_info.as_ref().map(|g| g.addressing_mode);
                use wacore::types::message::AddressingMode;
                let own = match addressing_mode {
                    Some(AddressingMode::Lid) => [device_snapshot.lid.as_ref(), None],
                    Some(AddressingMode::Pn) => [device_snapshot.pn.as_ref(), None],
                    None => [device_snapshot.lid.as_ref(), device_snapshot.pn.as_ref()],
                };
                for own_jid in own.into_iter().flatten() {
                    use wacore::libsignal::store::sender_key_name::SenderKeyName;
                    let sk_name = SenderKeyName::from_parts(
                        &group_jid,
                        own_jid.to_protocol_address().as_str(),
                    );
                    self.signal_cache
                        .delete_sender_key(sk_name.cache_key())
                        .await;
                }

                // DB first, then cache invalidate — prevents a concurrent
                // resolve_skdm_targets from reviving stale cache entries.
                if let Err(e) = self.reset_sender_key_device_tracking(&group_jid).await {
                    log::warn!("Failed to clear sender key devices for rotation: {}", e);
                }
                rotated_sender_key = true;
            }
        }
        if rotated_sender_key {
            self.flush_signal_cache_batch_safe_logged("unknown-participant rotation", None)
                .await;
        }
        if !authorized {
            return Ok(());
        }

        self.reconcile_retry_session(&resolved_jid, &message_id, retry_count, nr, session_policy)
            .await;

        // A keyless retry can also retire a ratchet that silently fell out
        // of sync without a registration mismatch or base-key collision.
        if nr.get_optional_child("keys").is_none() {
            let pq_address = if session_policy == RetrySessionPolicy::AllowPq {
                self.pq_resend_address(&resolved_jid).await
            } else {
                None
            };
            let ordinary = resolved_jid.to_protocol_address();
            let classic_guard = if pq_address.is_some() {
                Some(
                    self.session_lock_for(ordinary.as_str())
                        .await
                        .lock_arc()
                        .await,
                )
            } else {
                None
            };
            let signal_address = pq_address.as_ref().unwrap_or(&ordinary);
            let lock = self.session_lock_for(signal_address.as_str()).await;
            let guard = lock.lock().await;
            if let Some(reason) = self
                .should_recreate_session(retry_count, signal_address)
                .await
            {
                info!(
                    "Recreating session with {} for retry of {message_id}: {reason}",
                    resolved_jid.observe(),
                    message_id = ObservedId::new(&message_id)
                );
                self.signal_cache.delete_session(signal_address).await;
                if pq_address.is_some() {
                    self.signal_cache.delete_session(&ordinary).await;
                    session_policy = RetrySessionPolicy::Classic;
                }
                drop(guard);
                drop(classic_guard);
                self.flush_signal_cache_batch_safe_logged(
                    "should_recreate_session",
                    Some(&message_id),
                )
                .await;
            }
        }

        info!(
            "Resending message {} to {} (retry #{})",
            ObservedId::new(&message_id),
            info.chat.observe(),
            retry_count
        );

        let route = session_repair.reconciled().route();
        let wire_requester = if matches!(route, RetransmissionRoute::Direct) {
            info.original_from
        } else {
            info.requester
        };
        self.retransmit_message_prepared(PreparedRetransmission {
            scheduled,
            route,
            session_policy,
            chat: info.chat,
            wire_requester,
            encryption_jid: resolved_jid,
            message: Arc::new(original_msg),
            message_id,
            retry_count,
            recipient: info.recipient,
            group_info: matches!(route, RetransmissionRoute::Group).then_some(
                RetryRoster::Receipt {
                    member,
                    info: cached_group_info,
                    generation,
                },
            ),
            pre_encoded: None,
            audience_envelope: record.audience_envelope.clone(),
        })
        .await?;

        Ok(())
    }

    async fn send_retry_stanza(
        &self,
        stanza: wacore::session_engine::publication::CommittingSignal<Node>,
    ) -> Result<(), SendError> {
        let confirmation = self.confirm_signal_state_pre_wire(None).await?;
        self.send_node(stanza.confirm(confirmation).into_payload())
            .await?;
        Ok(())
    }

    #[inline(never)]
    fn authorize_history_retry_send<'a>(
        &'a self,
        chat: &'a Jid,
        provenance: &'a HistoryPayloadProvenance,
        message: &'a wa::Message,
        recipients: &'a [Jid; 2],
        prepared_routing: Option<Arc<wacore::client::context::GroupRoutingInfo>>,
        cold_receipt_generation: Option<u64>,
    ) -> wacore::runtime::BoxFuture<'a, Result<HistoryRetryAuthorization, SendError>> {
        Box::pin(async move {
            let before_wire = prepared_routing.is_some();
            let owner_matches = || {
                crate::features::account_matches_owner(
                    &self.persistence_manager.get_device_snapshot(),
                    provenance.owner_pn.as_ref(),
                    provenance.owner_lid.as_ref(),
                )
            };
            if !owner_matches() {
                return Err(RetryPrepareError::HistoryOwnerMismatch.into());
            }

            let groups = self.groups();
            let policy = groups
                .group_history_send_context(chat, provenance.mode)
                .await
                .map_err(|reason| {
                    if before_wire {
                        RetryPrepareError::HistoryPolicyChanged(reason)
                    } else {
                        RetryPrepareError::HistoryUnauthorized(reason)
                    }
                })?;
            if provenance.kind == HistoryPayloadKind::Notice {
                let membership =
                    history_notice_membership(self, &policy.metadata.participants, recipients)
                        .await;
                // A conditional routing answer can omit the roster and its
                // count. Keep both full replies for the retirement decision.
                if let (NoticeMembership::Absent(addresses), Some(generation)) =
                    (&membership, cold_receipt_generation)
                    && addresses[0].is_pn()
                    && same_exact_jid(&policy.metadata.id, chat)
                    && let Some(guard) = groups
                        .lock_history_retirement(chat, &policy.metadata)
                        .await?
                    && let Ok(Ok(routing)) = wacore::runtime::timeout(
                        &*self.runtime,
                        crate::send::OWNED_MARKING_WAIT,
                        groups.query_metadata_uncoalesced(chat),
                    )
                    .await
                    && notice_confirms_departure(
                        chat,
                        message,
                        &policy.metadata,
                        &routing,
                        addresses,
                    )
                    && self
                        .connection_generation
                        .load(std::sync::atomic::Ordering::Acquire)
                        == generation
                    && owner_matches()
                    && let Err(error) = guard.force_retire_sender_key_on_remove().await
                {
                    warn!(
                        "Failed to retire group sender key after history retry for {}: {}",
                        chat.observe(),
                        crate::features::sender_key_failure_reason(&error)
                    );
                }
                if !matches!(membership, NoticeMembership::Member)
                    || !crate::features::notice_receivers_are_current(
                        message,
                        &policy.metadata.participants,
                    )
                {
                    return Err(RetryPrepareError::HistoryNoticeRequiresGroupMembers.into());
                }
            }
            let routing = match prepared_routing {
                Some(routing) => routing,
                None => match groups
                    .routing_info_with_freshness_bounded(chat, crate::cache::Freshness::Refresh)
                    .await
                {
                    Ok(routing) => routing,
                    Err(crate::GroupError::Internal(source))
                        if source
                            .downcast_ref::<crate::send::SendInternalError>()
                            .is_some_and(|error| {
                                matches!(
                                    error,
                                    crate::send::SendInternalError::GroupDistributionLockTimeout
                                )
                            }) =>
                    {
                        return Err(RetryPrepareError::HistoryRoutingTimeout.into());
                    }
                    Err(error) => return Err(error.into()),
                },
            };
            let deadline = match provenance.kind {
                HistoryPayloadKind::Bundle => {
                    let deadline =
                        validate_history_bundle_retry(self, &policy, message, recipients).await?;
                    let history_deadline = crate::features::group_history_bundle_deadline(
                        message,
                        policy.limits,
                        self.runtime.wall_time_secs_u64(),
                    )
                    .ok_or(if before_wire {
                        RetryPrepareError::HistoryBundleExpired
                    } else {
                        RetryPrepareError::HistoryBundleOutsideLimits
                    })?;
                    Some(history_deadline.min(deadline.unwrap_or(u64::MAX)))
                }
                HistoryPayloadKind::Notice => None,
            };
            if !owner_matches() {
                return Err(RetryPrepareError::HistoryOwnerMismatch.into());
            }
            Ok(HistoryRetryAuthorization { routing, deadline })
        })
    }

    pub(crate) async fn retransmit_message_prepared(
        &self,
        request: PreparedRetransmission,
    ) -> Result<(), SendError> {
        let generation = self
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let Some(mut pending) = self
            .retransmit_message_prepared_inner(request, generation, None)
            .await?
        else {
            return Ok(());
        };
        let client = self
            .self_weak
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or(RetryPrepareError::HistoryRoutingTimeout)?;
        let key =
            build_retry_processing_key(&pending.chat, &pending.message_id, &pending.wire_requester);
        let Some(owner) = self
            .pending_retries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .claim_deferred(&key)
        else {
            return Ok(());
        };
        let shutdown = self.connection_shutdown_signal();
        self.runtime.spawn_detached(Box::pin(async move {
            // Each attempt already waited for the lane deadline. Recheck
            // authorization and expiry from scratch while still connected.
            while !shutdown.is_fired()
                && client
                    .connection_generation
                    .load(std::sync::atomic::Ordering::Acquire)
                    == generation
            {
                match client
                    .retransmit_message_prepared_inner(*pending, generation, None)
                    .await
                {
                    Ok(Some(next)) => pending = next,
                    Ok(None) => break,
                    Err(error) => {
                        log::warn!("deferred history retransmission failed: {error}");
                        break;
                    }
                }
            }
            client
                .pending_retries
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .release_deferred(&key, owner);
        }));
        Ok(())
    }

    pub(crate) async fn retransmit_dm_repair_prepared(
        &self,
        request: PreparedRetransmission,
        upgrade: Option<&crate::send::DmRepairUpgrade>,
    ) -> Result<(), SendError> {
        let generation = self
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let deferred = self
            .retransmit_message_prepared_inner(request, generation, upgrade)
            .await?;
        debug_assert!(deferred.is_none());
        Ok(())
    }

    /// Only automatic receipts can defer a history routing timeout. Public
    /// callers need the error so they can decide whether to retry.
    #[inline(never)]
    async fn retransmit_message_prepared_inner(
        &self,
        request: PreparedRetransmission,
        retry_generation: u64,
        dm_repair_upgrade: Option<&crate::send::DmRepairUpgrade>,
    ) -> Result<Option<Box<PreparedRetransmission>>, SendError> {
        let mut group_info = None;
        let mut admission_snapshot = None;
        let mut own_mode = None;
        let mut alias_check = None;
        let has_any_history_payload =
            wacore::send::contains_group_history_payload(&request.message);
        let history = !request.message.message_history_bundle.is_unset()
            || !request.message.message_history_notice.is_unset();
        if has_any_history_payload && !history {
            return Err(RetryPrepareError::HistoryNestedPayloadNotAllowed.into());
        }
        let history_recipients = history.then(|| {
            [
                request.wire_requester.clone(),
                request.encryption_jid.clone(),
            ]
        });

        let (history_provenance, history_deadline) = if history {
            if !matches!(request.route, RetransmissionRoute::Group) || !request.chat.is_group() {
                return Err(RetryPrepareError::HistoryRequiresGroupRoute.into());
            }
            let provenance = self
                .resolve_history_retry_provenance(
                    &request.chat,
                    &request.message_id,
                    &request.message,
                )
                .await?;
            let recipients = history_recipients
                .as_ref()
                .ok_or(RetryPrepareError::HistoryProvenanceUnavailable)?;
            let cold_receipt_generation = match &request.group_info {
                Some(RetryRoster::Receipt {
                    info: None,
                    generation,
                    ..
                }) => Some(*generation),
                _ => None,
            };
            let authorization = match self
                .authorize_history_retry_send(
                    &request.chat,
                    &provenance,
                    &request.message,
                    recipients,
                    None,
                    cold_receipt_generation,
                )
                .await
            {
                Ok(authorization) => authorization,
                Err(SendError::RetryPreparation(source))
                    if matches!(request.group_info, Some(RetryRoster::Receipt { .. }))
                        && matches!(source.as_ref(), RetryPrepareError::HistoryRoutingTimeout) =>
                {
                    return Ok(Some(Box::new(request)));
                }
                Err(error) => return Err(error),
            };
            group_info = Some(authorization.routing);
            (Some(provenance), authorization.deadline)
        } else {
            (None, None)
        };

        let PreparedRetransmission {
            scheduled,
            route,
            session_policy,
            chat,
            wire_requester,
            encryption_jid,
            message,
            message_id,
            retry_count,
            recipient,
            group_info: roster,
            pre_encoded,
            audience_envelope,
        } = request;
        let public_group = matches!(
            roster,
            Some(
                RetryRoster::Public
                    | RetryRoster::Refreshed { .. }
                    | RetryRoster::OwnRefresh { .. }
            )
        );
        if matches!(route, RetransmissionRoute::Group) && !history {
            // The single record unit carries both payload and
            // evidence: it counts only when its payload is this exact
            // content, scanned without materializing the device list.
            // Content encoding is deferred until the scan hit, current
            // participation, and a non-own requester all hold; callers
            // that already carry canonical bytes reuse them as-is.
            if !self.wait_for_audience_commit(&chat, &message_id).await {
                return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
            }
            let own = self.persistence_manager.get_device_snapshot();
            let stored;
            let bytes: &[u8] = match &audience_envelope {
                Some(envelope) => envelope,
                None => {
                    stored = self.recent_message_bytes(&chat, &message_id).await;
                    stored.as_ref().map_or(&[][..], |v| v.as_slice())
                }
            };
            // Receipts already checked the stored roster before session repair.
            // Explicit refresh verified its own write under the publication lock.
            let check_stored = matches!(roster, None | Some(RetryRoster::Public));
            let requesters = [wire_requester.clone(), encryption_jid.clone()];
            if requesters.iter().any(|jid| jid.is_hosted())
                || history_requester_is_sending_device(
                    &requesters,
                    own.pn.as_ref(),
                    own.lid.as_ref(),
                )
            {
                return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
            }
            let own_request = own_device_verified(&requesters, own.pn.as_ref(), own.lid.as_ref());
            let mut verified_member = None;
            let mut snapshot = match roster {
                Some(RetryRoster::Receipt {
                    info,
                    generation,
                    member,
                }) => {
                    if retry_generation != generation || own_request != member.is_none() {
                        return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
                    }
                    verified_member = member;
                    info
                }
                Some(RetryRoster::OwnRefresh { generation, mode }) => {
                    if retry_generation != generation
                        || !own_request
                        || !requesters.iter().all(|jid| {
                            history_requester_is_owner(jid, own.pn.as_ref(), own.lid.as_ref())
                        })
                    {
                        return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
                    }
                    own_mode = Some(mode);
                    None
                }
                Some(RetryRoster::Refreshed { info, generation }) => {
                    if retry_generation != generation || own_request {
                        return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
                    }
                    Some(info)
                }
                _ => self.groups().retry_roster(&chat).await,
            };
            // A removal this backend could not apply may have landed
            // after the snapshot was read; its addressing is unconfirmed.
            if own_request && snapshot.is_some() && self.groups().retry_needs_confirmation(&chat) {
                snapshot = None;
            }
            group_info = snapshot.as_ref().map(|s| Arc::clone(&s.info));
            if !own_request {
                admission_snapshot =
                    Some(snapshot.ok_or(RetryPrepareError::GroupRecipientUnauthorized)?);
            }
            if own_request && group_info.is_none() && own_mode.is_none() {
                group_info = self.groups().retry_routing_for_own_device(&chat).await?;
            }
            alias_check = match envelope_authorizes(
                self,
                bytes,
                &wire_requester,
                &encryption_jid,
                own.pn.as_ref(),
                own.lid.as_ref(),
                group_info.as_deref(),
                check_stored.then_some(&chat),
                scheduled.map(|retry| (retry.kind as u8, retry.scheduled_at)),
                &message,
                pre_encoded.as_deref().map(|v| &**v),
            )
            .await?
            {
                RetryAudience::Own => None,
                RetryAudience::Member { index, alias } => {
                    if verified_member.is_some_and(|previous| previous != index) {
                        return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
                    }
                    alias
                }
            };
        }
        if public_group && message.message_history_bundle.is_unset() {
            self.mark_forget_sender_key_scoped(
                &chat.to_string(),
                &sender_key::targets(
                    self,
                    &chat,
                    &wire_requester,
                    &encryption_jid,
                    group_info.as_deref(),
                )
                .await,
                history.then_some(retry_generation),
            )
            .await?;
        }

        if matches!(route, RetransmissionRoute::Status) {
            self.retransmit_status_message(
                chat,
                encryption_jid,
                message,
                message_id,
                pre_encoded.as_deref().map(|bytes| bytes.as_slice()),
            )
            .await?;
            return Ok(None);
        }

        let comment_meta = if matches!(route, RetransmissionRoute::Group)
            && let Some(key) = message
                .enc_comment_message
                .as_option()
                .and_then(|comment| comment.target_message_key.as_option())
        {
            Some(self.comment_thread_meta(key).await?)
        } else {
            None
        };
        let own = self.persistence_manager.get_device_snapshot();
        // WAWebUserUtils.isMeAccount checks account and addressing family;
        // `to_user_jid` maps hosted devices onto PN/LID without conflating
        // PN, LID, or bot servers.
        let wire_requester_user = wire_requester.to_user_jid();
        let requester_is_own_device = own
            .pn
            .as_ref()
            .is_some_and(|pn| wire_requester_user.is_same_chat_as(pn))
            || own
                .lid
                .as_ref()
                .is_some_and(|lid| wire_requester_user.is_same_chat_as(lid));
        let peer_recipient_pn = if matches!(route, RetransmissionRoute::Direct)
            && requester_is_own_device
            && let Some(chat) = recipient.as_ref()
        {
            self.resolve_current_peer_recipient_pn(chat).await?
        } else {
            None
        };
        let pre_encoded = if matches!(route, RetransmissionRoute::Direct)
            && crate::client::is_muse_bot(&wire_requester)
            && !wacore::send::is_bot_request_welcome_message(&message)
        {
            let wrapped = self
                .encrypt_wasa_message(&wire_requester.to_non_ad(), &message_id, &message, None)
                .await?;
            Some(Arc::new(wrapped))
        } else if (matches!(route, RetransmissionRoute::Direct)
            || (matches!(route, RetransmissionRoute::Group) && !history))
            && requester_is_own_device
            && message.device_sent_message.is_unset()
        {
            // Own devices expect DM and group retransmissions wrapped in a
            // DeviceSentMessage carrying the logical chat destination JID,
            // matching initial DM fan-out and WA Web's group device-stanza
            // wrap. Encoding into `pre_encoded` keeps `&message` unwrapped
            // for stanza and media classification (e.g.,
            // `lottie_sticker_message`). The Direct condition is unchanged
            // from #2438 (a history payload on a non-group route already
            // returned above); the history guard applies only to Group.
            // Group history retries remain unwrapped.
            let destination_jid = if matches!(route, RetransmissionRoute::Group) {
                chat.to_user_jid()
            } else {
                recipient.as_ref().unwrap_or(&chat).to_user_jid()
            };
            let wrapped = wacore::messages::MessageUtils::encode_own_device_wire_bytes(
                &message,
                pre_encoded.as_deref().map(|bytes| bytes.as_slice()),
                &destination_jid,
            );
            Some(Arc::new(
                wacore::types::byte_roles::RecipientPlaintext::from_vec(wrapped),
            ))
        } else {
            pre_encoded.map(|bytes| {
                Arc::new(wacore::types::byte_roles::RecipientPlaintext::from_vec(
                    (*bytes).clone(),
                ))
            })
        };
        // A 1:1 resend uses the requester's PQ session when one exists,
        // including the one just built from the receipt's Kyber key.
        let pq_address = if session_policy == RetrySessionPolicy::AllowPq
            && matches!(route, RetransmissionRoute::Direct)
            && !requester_is_own_device
            && !chat.is_bot()
            && !wire_requester.is_bot()
        {
            self.pq_resend_address(&encryption_jid).await
        } else {
            None
        };
        let pq_guards = if let Some(address) = pq_address {
            let account_guard = self.lock_companion_account(&encryption_jid).await;
            let session_guard = self
                .session_lock_for(address.as_str())
                .await
                .lock_arc()
                .await;
            self.signal_cache
                .has_session(&address, self.persistence_manager.backend_ref())
                .await?
                .then_some((account_guard, session_guard))
        } else {
            None
        };
        let (account_guard, session_guard, pq_session) = if let Some((account, session)) = pq_guards
        {
            (account, session, true)
        } else {
            self.ensure_e2e_sessions_resolved(std::slice::from_ref(&encryption_jid))
                .await?;
            let address = encryption_jid.to_protocol_address();
            let account = self.lock_companion_account(&encryption_jid).await;
            let session = self
                .session_lock_for(address.as_str())
                .await
                .lock_arc()
                .await;
            (account, session, false)
        };
        if dm_repair_upgrade.is_some_and(|proof| !proof.identity_is_current(self)) {
            return Ok(None);
        }
        let mut store_adapter = self.signal_adapter();
        let device_snapshot = self.persistence_manager.get_device_snapshot();
        let edit = wacore::types::message::EditAttribute::infer_from_message(&message);
        let check_history_deadline = || {
            if history_deadline.is_some_and(|deadline| self.runtime.wall_time_secs_u64() > deadline)
            {
                return Err(RetryPrepareError::HistoryBundleExpired);
            }
            Ok(())
        };
        check_history_deadline()?;

        let destination = match route {
            RetransmissionRoute::Direct => wacore::send::PairwiseRetryDestination::Direct {
                to: wire_requester,
                recipient,
            },
            RetransmissionRoute::Group => {
                let addressing_mode = own_mode
                    .or_else(|| group_info.as_ref().map(|info| info.addressing_mode))
                    .unwrap_or_default();
                wacore::send::PairwiseRetryDestination::Participant {
                    to: chat.clone(),
                    participant: wire_requester,
                    addressing_mode: Some(addressing_mode),
                }
            }
            RetransmissionRoute::BroadcastList => {
                wacore::send::PairwiseRetryDestination::Participant {
                    to: chat.clone(),
                    participant: wire_requester,
                    addressing_mode: None,
                }
            }
            RetransmissionRoute::Status => unreachable!("status handled above"),
        };
        let before_encrypt = || {
            check_history_deadline().map_err(|error| {
                wacore::libsignal::protocol::SignalProtocolError::InvalidState(
                    "pairwise retry",
                    error.to_string(),
                )
            })
        };
        let guard = history_deadline
            .is_some()
            .then_some(&before_encrypt as wacore::libsignal::protocol::PairwiseEncryptGuard<'_>);
        let mut node = wacore::send::prepare_pairwise_retry_stanza_guarded(
            &mut store_adapter.session_store,
            &mut store_adapter.identity_store,
            wacore::send::PairwiseRetryRequest {
                destination,
                encryption_jid,
                message: &message,
                message_id,
                retry_count,
                account: device_snapshot.account.as_deref(),
                edit,
                pre_encoded: pre_encoded.as_deref().map(|bytes| bytes.as_slice()),
                pq_session,
            },
            self.sending_identity_role(),
            guard,
        )
        .await?;
        if let Some(phone) = peer_recipient_pn {
            node.attrs.insert("peer_recipient_pn", phone);
        }
        if let Some(retry) = scheduled {
            retry.kind.apply_retry(&mut node);
        }
        if let (Some(meta), Some(NodeContent::Nodes(children))) = (comment_meta, &mut node.content)
        {
            children.push(meta);
        }
        let stanza = wacore::session_engine::publication::PreparedSignal::new(node).begin_commit();

        // Persistence may need the processing permit, whose holder may in turn
        // need this session lock. Release it before the durability gate.
        drop(session_guard);
        drop(account_guard);
        let confirmation = self.confirm_signal_state_pre_wire(None).await?;
        if dm_repair_upgrade.is_some_and(|proof| !proof.identity_is_current(self)) {
            return Ok(None);
        }
        let observer = if let Some(provenance) = history_provenance {
            let recipients = history_recipients
                .as_ref()
                .ok_or(RetryPrepareError::HistoryProvenanceUnavailable)?;
            let routing = group_info
                .take()
                .ok_or(RetryPrepareError::HistoryProvenanceUnavailable)?;
            let authorization = self
                .authorize_history_retry_send(
                    &chat,
                    &provenance,
                    &message,
                    recipients,
                    Some(routing),
                    None,
                )
                .await?;
            if self
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire)
                != retry_generation
            {
                return Err(RetryPrepareError::HistoryConnectionChanged.into());
            }
            authorization.deadline.map(|deadline| {
                Box::new(crate::send_observer::InternalSendObserver::HistoryDeadline(
                    crate::send::HistoryDeadlineObserver {
                        runtime: self.runtime.clone(),
                        deadline: deadline.min(history_deadline.unwrap_or(u64::MAX)),
                        inner: None,
                    },
                ))
            })
        } else {
            None
        };
        drop(group_info);
        if let Some(expected) = admission_snapshot.as_ref() {
            let socket = self.get_noise_socket()?;
            let guard = self
                .groups()
                .metadata_guard(&chat, true)
                .await
                .map_err(|_| RetryPrepareError::GroupRecipientUnauthorized)?;
            if alias_check
                .as_ref()
                .is_some_and(|alias| self.groups().retry_alias_pending(&chat, alias))
            {
                return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
            }
            let shutdown = self.connection_shutdown_signal();
            let scope = crate::client::NotificationScope::new(retry_generation, &shutdown);
            if !scope.is_current(self) {
                return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
            }
            let plaintext =
                self.marshal_checked_node(stanza.confirm(confirmation).into_payload())?;
            // Admission commits the frame. A stalled transport must not keep
            // membership changes waiting after the queue has taken ownership.
            let enqueue = socket.enqueue_send(plaintext.into());
            futures::pin_mut!(enqueue);
            let mut validation = None;
            let receiver = {
                let mut roster = std::pin::pin!(guard.matches_retry_snapshot(expected));
                let admission = std::future::poll_fn(|cx| {
                    use std::future::Future;
                    use std::task::Poll;
                    // A pending roster read or enqueue drops this guard. Each
                    // subsequent poll must validate the mapping again.
                    let _mutation = if let Some(alias) = &alias_check {
                        let check =
                            validation.get_or_insert_with(|| Box::pin(alias.validate(self)));
                        let Some(lock) = std::task::ready!(check.as_mut().poll(cx)) else {
                            return Poll::Ready(None);
                        };
                        check.as_mut().set(alias.validate(self));
                        Some(lock)
                    } else {
                        None
                    };
                    // The group lane orders removals, but TTL or capacity eviction
                    // can still occur during marshalling or a capacity wait.
                    if !std::task::ready!(roster.as_mut().poll(cx)) {
                        return Poll::Ready(None);
                    }
                    roster.as_mut().set(guard.matches_retry_snapshot(expected));
                    enqueue.as_mut().poll(cx).map(Some)
                });
                wacore::runtime::timeout(
                    &*self.runtime,
                    crate::send::OWNED_MARKING_WAIT,
                    scope.run(self, admission),
                )
                .await
                .map_err(|_| RetryPrepareError::GroupRetryQueueTimeout)?
                .flatten()
                .ok_or(RetryPrepareError::GroupRecipientUnauthorized)??
            };
            drop(guard);
            drop(admission_snapshot);
            crate::socket::NoiseSocket::await_send(receiver).await?;
            return Ok(None);
        }
        self.send_node_observed(stanza.confirm(confirmation).into_payload(), observer)
            .await?;
        Ok(None)
    }

    /// Rebuild a status message for exactly the requesting device. The retry
    /// count remains an operation-level guard; the captured status wire does not
    /// encode it on either the skmsg or SKDM `<enc>` node.
    async fn retransmit_status_message(
        &self,
        chat: Jid,
        requester: Jid,
        message: Arc<wa::Message>,
        message_id: String,
        pre_encoded: Option<&[u8]>,
    ) -> Result<(), SendError> {
        // The receipt handler does not reschedule a failed retry, so
        // a lane timeout here must not drop it: the caller wait stays
        // bounded, and a detached continuation takes the lane when it
        // frees and runs the same retransmission.
        match self.group_distribution_lock_bounded(&chat).await {
            Ok(guard) => {
                self.retransmit_status_message_locked(
                    chat,
                    requester,
                    message,
                    message_id,
                    pre_encoded,
                    guard,
                )
                .await
            }
            Err(error) => {
                let Some(client) = self.self_weak.get().and_then(std::sync::Weak::upgrade) else {
                    return Err(error);
                };
                let key = build_retry_processing_key(&chat, &message_id, &requester);
                let Some(owner) = self
                    .pending_retries
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .claim_deferred(&key)
                else {
                    return Ok(());
                };
                let pre_encoded = pre_encoded.map(<[u8]>::to_vec);
                let generation = self
                    .connection_generation
                    .load(std::sync::atomic::Ordering::Acquire);
                let runtime = Arc::clone(&self.runtime);
                let shutdown = self.connection_shutdown_signal();
                runtime.spawn_detached(Box::pin(async move {
                    // Bounded lane waits, rechecked against the
                    // connection generation, so a stuck lane or a
                    // reconnect releases the deferred slot instead
                    // of parking it forever. The locked path reads
                    // the current account and socket, so a stale
                    // retry must stop instead of sending through
                    // the replacement connection.
                    let Some(guard) = client
                        .wait_distribution_lane_bounded(&chat, &shutdown, generation)
                        .await
                    else {
                        client
                            .pending_retries
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .release_deferred(&key, owner);
                        return;
                    };
                    if let Err(error) = client
                        .retransmit_status_message_locked(
                            chat,
                            requester,
                            message,
                            message_id,
                            pre_encoded.as_deref(),
                            guard,
                        )
                        .await
                    {
                        log::warn!("deferred status retry retransmission failed: {error}");
                    }
                    client
                        .pending_retries
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .release_deferred(&key, owner);
                }));
                Ok(())
            }
        }
    }

    #[inline(never)]
    async fn retransmit_status_message_locked(
        &self,
        chat: Jid,
        requester: Jid,
        message: Arc<wa::Message>,
        message_id: String,
        pre_encoded: Option<&[u8]>,
        distribution_guard: async_lock::MutexGuardArc<()>,
    ) -> Result<(), SendError> {
        let snapshot = self.persistence_manager.get_device_snapshot();
        let own_pn = snapshot
            .pn
            .as_ref()
            .ok_or(crate::client::ClientError::NotLoggedIn)?;
        let own_lid = snapshot
            .lid
            .as_ref()
            .ok_or(RetryPrepareError::StatusMissingDeviceLid)?;
        let is_sending_device =
            same_user_device(&requester, own_pn) || same_user_device(&requester, own_lid);
        if is_sending_device {
            return Err(RetryPrepareError::StatusTargetIsSelf.into());
        }

        let chat_key = chat.to_string();
        // A targeted retry may create the chain for the requester alone, so
        // only after tracking is cleared: warm rows left by a retired chain
        // would otherwise validate against the new one on the next send.
        {
            use wacore::libsignal::store::sender_key_name::SenderKeyName;
            let sender_key_name =
                SenderKeyName::from_parts(&chat_key, own_lid.to_protocol_address().as_str());
            let key_exists = self
                .signal_cache
                .get_sender_key(&sender_key_name, &*snapshot.backend)
                .await?
                .as_deref()
                .and_then(wacore::send::SenderChainIdentity::from_record)
                .is_some();
            if !key_exists {
                self.reset_sender_key_device_tracking(&chat_key).await?;
            }
        }
        let topology_generation = self.device_topology.current();
        let group_info = wacore::client::context::GroupRoutingInfo::new(
            Vec::new(),
            wacore::types::message::AddressingMode::Lid,
        );

        let can_reuse_encoding = message.message_context_info.is_unset();
        let encoded_fallback = (pre_encoded.is_none() && can_reuse_encoding)
            .then(|| waproto::codec::message_to_vec(&message));
        let encoded = pre_encoded
            .filter(|_| can_reuse_encoding)
            .or(encoded_fallback.as_deref());
        let device_store = self.persistence_manager.clone();
        let mut store_adapter = self.signal_adapter_from(device_store);
        let mut stores = store_adapter.as_signal_stores();
        let edit = wacore::types::message::EditAttribute::infer_from_message(&message);
        let prepared = match wacore::send::prepare_group_stanza(
            &*self.runtime,
            &mut stores,
            self,
            wacore::send::GroupStanzaRequest {
                group: &group_info,
                own_jid: own_pn,
                own_lid,
                account: snapshot.account.as_deref(),
                to: &chat,
                message: &message,
                message_id: &message_id,
                force_distribution: false,
                distribution_targets: Some(vec![requester]),
                distribution_policy: wacore::send::SenderKeyDistributionPolicy::Required,
                phash_devices: None,
                edit: edit.as_ref(),
                extra_nodes: &[],
                pre_encoded: encoded,
            },
        )
        .await
        {
            Ok(prepared) => prepared,
            Err(error) => {
                // Do not hold the sender-key distribution lane across registry
                // I/O. The typed failure retains the original source chain and
                // identifies only users whose pre-key lookup returned 406.
                drop(distribution_guard);
                if let wacore::send::GroupStanzaError::RequiredDistribution(failure) = &error {
                    for user in failure.stale_device_users() {
                        self.invalidate_device_cache(user).await;
                    }
                }
                return Err(error.into());
            }
        };
        self.send_retry_stanza(
            wacore::session_engine::publication::PreparedSignal::new(prepared.node).begin_commit(),
        )
        .await?;
        let mut distribution_guard = Some(distribution_guard);
        self.update_sender_key_devices_guarded(
            &chat_key,
            &prepared.skdm_devices,
            topology_generation,
            Some(Arc::new(group_info.clone())),
            Some(own_lid),
            &mut distribution_guard,
        )
        .await;
        drop(distribution_guard);
        for user in &prepared.stale_device_users {
            self.invalidate_device_cache(user).await;
        }
        Ok(())
    }

    /// WA Web's `markForgetSenderKey` (`Update/LocalSignalSession.js` L33-38),
    /// kept in the caller so it runs before the recent-message lookup. Rust
    /// unifies group and status under one storage keyed by the chat JID, so both
    /// `@g.us` and `status@broadcast` pass through as an opaque group_jid.
    async fn mark_requester_for_fresh_skdm(
        &self,
        info: &RetryChatInfo,
        resolved_jid: &Jid,
        roster: Option<&wacore::client::context::GroupRoutingInfo>,
    ) {
        let group_jid = info.chat.to_string();
        match self
            .mark_forget_sender_key(
                &group_jid,
                &sender_key::targets(self, &info.chat, &info.requester, resolved_jid, roster).await,
            )
            .await
        {
            Ok(()) => {
                let chat_type = if info.chat.is_status_broadcast() {
                    "status broadcast"
                } else {
                    "group"
                };
                // debug, not info: one line per retry receipt, and a broken
                // cohort in a large group emits tens of thousands per day
                // (WA Web logs the same event at its verbose LOG level).
                debug!(
                    "Marked {} for fresh SKDM in {} {} due to retry receipt",
                    resolved_jid.observe(),
                    chat_type,
                    info.chat.observe()
                );
            }
            Err(e) => log::warn!(
                "Failed to mark sender key forget for {} in {}: {}",
                info.requester.observe(),
                info.chat.observe(),
                e
            ),
        }
    }

    /// Step 1 of WAWebUpdateLocalSignalSession: install the bundle the receipt
    /// carries. Purely additive and free of network I/O, since the `<keys>` are
    /// already in hand, which is what lets the sender-key routes run it before
    /// the recent-message lookup. Returns false when a bundle was present and
    /// rejected, which aborts the retry.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.retry.install_key_bundle", level = "debug", skip_all, fields(chat = %info.chat.observe(), peer = %resolved_jid.observe())))]
    async fn install_retry_key_bundle(
        &self,
        info: &RetryChatInfo,
        resolved_jid: &Jid,
        node: &NodeRef<'_>,
        is_peer: bool,
    ) -> Option<RetrySessionPolicy> {
        // Previously gated behind `!is_status_broadcast()`; WA Web (L51) runs it
        // unconditionally.
        let error = match self
            .process_retry_key_bundle(node, resolved_jid, is_peer, info.is_fbid_bot_retry)
            .await
        {
            Ok(policy) => return Some(policy),
            Err(error) => error,
        };

        if node.get_optional_child("keys").is_none() {
            // The happy path for a peer retry without a re-key: no bundle to
            // install, and the reg-ID branch of the reconcile below handles it.
            log::debug!(
                "No key bundle in retry receipt for {}: {error}",
                resolved_jid.observe()
            );
            return Some(RetrySessionPolicy::AllowPq);
        }

        log::warn!(
            "Key bundle present but rejected for {}: {error} — aborting retry resend",
            resolved_jid.observe()
        );
        None
    }

    /// The rest of WAWebUpdateLocalSignalSession
    /// (`WAWeb/Update/LocalSignalSession.js`); its leading `markForgetSenderKey`
    /// is hoisted into `mark_requester_for_fresh_skdm`. The routine is split in
    /// two so the destructive half stays behind the rate cap:
    ///
    ///   1. processKeyBundle if `<keys>` present — [`Self::install_retry_key_bundle`]
    ///   2. If no bundle AND stored regId differs → delete session
    ///   3. retry == 2 → save current base key, return (no delete)
    ///   4. retry > 2 AND same base key → delete session (force re-establish)
    ///
    /// Steps 2-4 live here. Every one of them either deletes a session or writes
    /// a row keyed by the message id, and both are only undone by the resend the
    /// lookup gates: a deleted session is rebuilt by the pairwise
    /// `ensure_e2e_sessions_resolved` call in `retransmit_message_prepared` (the
    /// status route rebuilds it inside `prepare_group_stanza` under
    /// `SenderKeyDistributionPolicy::Required`), and a saved base key is cleared
    /// only by a later retry for the same id. So this stays behind the lookup for
    /// every route, and a retry naming a message we no longer hold changes nothing.
    ///
    /// Unlike the previous DM-only path, this does NOT unconditionally delete
    /// the session on every retry — WA Web preserves it on retry==1 and on
    /// retry>2 when the base key already changed (session was regenerated
    /// legitimately).
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.retry.reconcile_session", level = "debug", skip_all, fields(peer = %resolved_jid.observe(), retry = retry_count)))]
    async fn reconcile_retry_session(
        &self,
        resolved_jid: &Jid,
        message_id: &str,
        retry_count: u8,
        node: &NodeRef<'_>,
        policy: RetrySessionPolicy,
    ) {
        let signal_address = resolved_jid.to_protocol_address();

        // Both branches below decide to delete from a session they just read,
        // and retry receipts for different message_ids from the same peer
        // dispatch concurrently, so reading outside the lock would let a resend
        // rebuild the session in between and this delete take the new one. Hold
        // the per-peer lock across read, decision and delete. Same shape, and
        // the same lock, as the recreate check in the caller.
        // WA Web's `deleteRetrySessions` drops the PQ session with the
        // classic one, since a 1:1 resend may use either. Its lock comes
        // after the classic one, the order every path takes them in.
        let pq_address = if policy == RetrySessionPolicy::AllowPq
            && node
                .attrs()
                .optional_jid("from")
                .is_some_and(|from| self.is_pq_retry_peer(&from))
            && self.pq_gates().await.one_to_one
        {
            wacore::types::jid::pq_send_address(resolved_jid)
        } else {
            None
        };
        let reason = {
            let lock = self.session_lock_for(signal_address.as_str()).await;
            let _guard = lock.lock().await;
            let pq_lock = match &pq_address {
                Some(address) => Some(self.session_lock_for(address.as_str()).await),
                None => None,
            };
            let _pq_guard = match &pq_lock {
                Some(lock) => Some(lock.lock().await),
                None => None,
            };
            let backend = self.persistence_manager.backend_ref();
            let selected_address = if let Some(address) = &pq_address
                && matches!(
                    self.signal_cache.has_session(address, backend).await,
                    Ok(true)
                ) {
                address
            } else {
                &signal_address
            };
            self.reconcile_under_session_lock(
                &signal_address,
                selected_address,
                pq_address.as_ref(),
                message_id,
                retry_count,
                node,
            )
            .await
        };
        // The flush waits for the guard to drop: it can need the processing
        // permit, whose holder may in turn want this session lock.
        if let Some(reason) = reason {
            self.flush_signal_cache_batch_safe_logged(reason, None)
                .await;
        }
    }

    /// The body of [`Self::reconcile_retry_session`], with the peer's session
    /// lock already held. Returns the flush reason when it deleted a session,
    /// since the flush has to happen after the guard is released.
    async fn reconcile_under_session_lock(
        &self,
        signal_address: &wacore::libsignal::protocol::ProtocolAddress,
        selected_address: &wacore::libsignal::protocol::ProtocolAddress,
        pq_address: Option<&wacore::libsignal::protocol::ProtocolAddress>,
        message_id: &str,
        retry_count: u8,
        node: &NodeRef<'_>,
    ) -> Option<&'static str> {
        let device_snapshot = self.persistence_manager.get_device_snapshot();

        // 2. No bundle + regId mismatch → delete session (WA Web L52-65).
        //    A present bundle was already installed (or aborted the retry) in
        //    `install_retry_key_bundle`, so reaching here with one means it
        //    succeeded and neither branch below applies.
        if node.get_optional_child("keys").is_none()
            && let Some(received_reg_id) =
                wacore::protocol::retry::extract_registration_id_from_node_ref(node)
        {
            let session = self
                .signal_cache
                .peek_session(selected_address, &*device_snapshot.backend)
                .await
                .ok()
                .flatten();

            if let Some(session) = session
                && let Ok(stored_reg_id) = session.remote_registration_id()
                && registration_mismatch(stored_reg_id, received_reg_id)
            {
                info!(
                    "Registration ID mismatch for {} (stored: {}, received: {}). \
                     Deleting session since no key bundle provided.",
                    signal_address.observe(),
                    stored_reg_id,
                    received_reg_id
                );
                self.signal_cache.delete_session(signal_address).await;
                if let Some(pq_address) = pq_address {
                    self.signal_cache.delete_session(pq_address).await;
                }
                return Some("reg ID mismatch session deletion");
            }
        }

        // 3-4. Base-key collision logic (WA Web L66-80). Applied to ALL chat
        //      types now — previously only ran in the DM branch.
        let session = self
            .signal_cache
            .peek_session(selected_address, &*device_snapshot.backend)
            .await
            .ok()
            .flatten();

        let session = session?;
        let Ok(current_base_key) = session.alice_base_key() else {
            return None;
        };

        let addr_str = selected_address.as_str();
        if base_key_action(retry_count) == BaseKeyAction::Save {
            // retry == 2: save base key, do NOT delete (WA Web L66-67).
            match device_snapshot
                .backend
                .save_base_key(addr_str, message_id, &current_base_key)
                .await
            {
                Ok(()) => info!(
                    "Saved base key for {} at retry #{} for collision detection",
                    signal_address.observe(),
                    retry_count
                ),
                Err(e) => warn!(
                    "Failed to save base key for {}: {}",
                    signal_address.observe(),
                    e
                ),
            }
            return None;
        }

        if base_key_action(retry_count) == BaseKeyAction::Check {
            match device_snapshot
                .backend
                .has_same_base_key(addr_str, message_id, &current_base_key)
                .await
            {
                Ok(true) => {
                    // Informational, not WARN: this is the corrective action WA
                    // Web takes here too (WAWebUpdateLocalSignalSession logs the
                    // same-base-key delete via WALogger.LOG), and the three
                    // sibling branches of this routine already log at info.
                    info!(
                        "Base key collision detected for {} (msg {}) at retry #{}. \
                         Session hasn't been regenerated. Forcing fresh session.",
                        signal_address.observe(),
                        ObservedId::new(message_id),
                        retry_count
                    );
                    wacore::telemetry::base_key_collision();
                    let _ = device_snapshot
                        .backend
                        .delete_base_key(addr_str, message_id)
                        .await;
                    self.signal_cache.delete_session(signal_address).await;
                    if let Some(pq_address) = pq_address {
                        self.signal_cache.delete_session(pq_address).await;
                    }
                    return Some("base key collision — forcing fresh session");
                }
                Ok(false) => {
                    info!(
                        "Base key changed for {} (msg {}) at retry #{} - session regenerated",
                        signal_address.observe(),
                        ObservedId::new(message_id),
                        retry_count
                    );
                    let _ = device_snapshot
                        .backend
                        .delete_base_key(addr_str, message_id)
                        .await;
                }
                Err(e) => {
                    warn!(
                        "Failed to check base key for {}: {}",
                        signal_address.observe(),
                        e
                    );
                }
            }
        }
        None
    }

    /// Mirrors whatsmeow's `shouldRecreateSession`. Returns `Some(reason)`
    /// and bumps the history clock if we should drop the local session for
    /// `jid`; `None` otherwise. Two conditions trigger:
    ///   1. No session present locally.
    ///   2. `retry_count >= 2` and >`RECREATE_SESSION_TIMEOUT` since the
    ///      last recreate for this JID.
    ///
    /// Callers pair this with `signal_cache.delete_session` so the next
    /// `ensure_e2e_sessions_resolved` does the prekey fetch + rebuild.
    async fn should_recreate_session(
        &self,
        retry_count: u8,
        address: &wacore::libsignal::protocol::ProtocolAddress,
    ) -> Option<&'static str> {
        self.should_recreate_session_at(retry_count, address, self.runtime.monotonic_time())
            .await
    }

    /// Injectable-clock variant for testing the throttle expiry path.
    /// wacore::time::Instant is std::time::Instant-backed so subtracting a
    /// Duration to fabricate a "past" stamp saturates to 0 in young test
    /// runtimes; passing a future `now` instead exercises the same branch.
    async fn should_recreate_session_at(
        &self,
        retry_count: u8,
        address: &wacore::libsignal::protocol::ProtocolAddress,
        now: wacore::time::Instant,
    ) -> Option<&'static str> {
        let device_snapshot = self.persistence_manager.get_device_snapshot();
        // Whatsmeow returns `false` on `ContainsSession` errors so a transient
        // backend read failure doesn't masquerade as "no session" and trigger
        // an unnecessary delete + prekey fetch (`retry.go:161-163`).
        let has_session = match self
            .signal_cache
            .has_session(address, &*device_snapshot.backend)
            .await
        {
            Ok(present) => present,
            Err(e) => {
                warn!(
                    "should_recreate_session: has_session failed for {}: {} — skipping recreate",
                    address.observe(),
                    e
                );
                return None;
            }
        };

        let history = &self.session_recreate_history;
        let previous = if has_session && retry_count >= MIN_RETRY_FOR_BASE_KEY_CHECK {
            history.get(address).await
        } else {
            None
        };
        let decision = session_recreation(retry_count, has_session, previous, now)?;
        history.insert(address.clone(), now).await;
        Some(decision.reason())
    }

    /// Extracts and processes the key bundle from a retry receipt.
    /// This allows us to establish a new session with the requester using their fresh prekeys.
    ///
    /// # Arguments
    /// * `node` - The retry receipt node containing the key bundle
    /// * `requester_jid` - The JID of the device requesting the retry
    /// * `is_peer` - Whether this is a peer device (our own device)
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.retry.process_key_bundle", level = "debug", skip_all, fields(peer = %requester_jid.observe(), is_peer, is_fbid_bot_retry), err(Debug)))]
    async fn process_retry_key_bundle(
        &self,
        node: &NodeRef<'_>,
        requester_jid: &Jid,
        is_peer: bool,
        is_fbid_bot_retry: bool,
    ) -> Result<RetrySessionPolicy, RetryKeyBundleError> {
        let keys_node = node
            .get_optional_child("keys")
            .ok_or(RetryKeyBundleError::MissingKeysChild)?;
        validate_retry_prekey_presence(keys_node, is_fbid_bot_retry)?;

        // Use the centralized extractor so the >4-byte rejection rule applies
        // here too, not just on the no-keys retry path.
        let registration_id =
            wacore::protocol::retry::extract_registration_id_from_node_ref(node).unwrap_or(0);

        if registration_id == 0 {
            return Err(RetryKeyBundleError::InvalidRegistrationId);
        }

        // Use requester_jid directly — the caller already resolved the correct
        // namespace (including alternate PN/LID normalization). Re-resolving
        // here would undo that normalization.
        let signal_address = requester_jid.to_protocol_address();

        // Observe freshness before the session read can park on backend I/O.
        // Otherwise recovery during that wait makes an old receipt appear new.
        let primary_identity_snapshot = if requester_jid.device == 0 {
            Some(self.cached_adv_account_identity(requester_jid).await?)
        } else {
            None
        };

        // Check if the registration ID changed (indicates device reinstall).
        // Read session through cache for consistent state.
        {
            let device_snapshot = self.persistence_manager.get_device_snapshot();
            let session = self
                .signal_cache
                .peek_session(&signal_address, &*device_snapshot.backend)
                .await
                .ok()
                .flatten();

            if let Some(session) = session {
                let existing_reg_id = session.remote_registration_id()?;
                if existing_reg_id != 0 && existing_reg_id != registration_id {
                    // WhatsApp Web throws an error for peer device registration ID changes.
                    // This is a security measure - peer devices should maintain consistent identity.
                    if is_peer {
                        return Err(RetryKeyBundleError::PeerRegistrationIdChanged {
                            address: signal_address.observe().to_string(),
                            previous: existing_reg_id,
                            current: registration_id,
                        });
                    }
                    info!(
                        "Registration ID changed for {} (was {}, now {}). Session will be replaced.",
                        signal_address.observe(),
                        existing_reg_id,
                        registration_id
                    );
                }
            }
        }

        // Extract identity key.
        let identity_bytes = keys_node
            .get_optional_child("identity")
            .and_then(get_bytes_content_ref)
            .ok_or(RetryKeyBundleError::MissingIdentityKey)?;
        let identity_key = PublicKey::from_djb_public_key_bytes(identity_bytes)
            .map_err(wacore::libsignal::protocol::SignalProtocolError::from)?;

        // A companion retry must carry a certificate anchored to the primary,
        // just like a fetched prekey bundle. Missing proof fails closed.
        let mut authenticated_account = None;
        if requester_jid.device != 0
            && let Some(device_identity) = keys_node
                .get_optional_child("device-identity")
                .and_then(get_bytes_content_ref)
        {
            let fetched_identity =
                wacore::types::byte_roles::IdentityKeyBytes::try_from(identity_bytes)
                    .map_err(|_| RetryKeyBundleError::IdentityKeyNot32Bytes)?;
            let account_identity = Some(self.ensure_adv_account_identity(requester_jid).await?);
            match wacore::adv::validate_adv_with_identity_key(
                device_identity,
                &fetched_identity,
                account_identity.as_ref(),
                requester_jid,
            ) {
                wacore::adv::AdvValidation::Valid => authenticated_account = account_identity,
                wacore::adv::AdvValidation::Invalid => {
                    return Err(RetryKeyBundleError::CompanionAdvValidationFailed(
                        requester_jid.observe().to_string(),
                    ));
                }
                wacore::adv::AdvValidation::NoAccountKey => {
                    return Err(RetryKeyBundleError::CompanionAccountIdentityUnavailable);
                }
            }
        } else if requester_jid.device != 0 {
            return Err(RetryKeyBundleError::CompanionOmitsDeviceIdentity);
        }

        // Extract prekey (optional in some cases).
        let prekey_data = if let Some(key_ref) = keys_node.get_optional_child("key") {
            let prekey_node = OneTimePreKeyNode::try_from_node_ref(key_ref)?;
            let prekey_public =
                PublicKey::from_djb_public_key_bytes(prekey_node.public_bytes.as_bytes())
                    .map_err(wacore::libsignal::protocol::SignalProtocolError::from)?;
            Some((prekey_node.id.into(), prekey_public))
        } else {
            None
        };

        // Extract signed prekey.
        let skey_ref = keys_node
            .get_optional_child("skey")
            .ok_or(RetryKeyBundleError::MissingSignedPreKey)?;

        let signed_prekey = SignedPreKeyNode::try_from_node_ref(skey_ref)?;
        let skey_public =
            PublicKey::from_djb_public_key_bytes(signed_prekey.public_bytes.as_bytes())
                .map_err(wacore::libsignal::protocol::SignalProtocolError::from)?;
        let skey_signature: [u8; 64] = signed_prekey.signature.into_bytes();

        // Build and process the prekey bundle.
        let mut bundle = PreKeyBundle::new(
            registration_id,
            u32::from(requester_jid.device).into(),
            prekey_data,
            signed_prekey.id.into(),
            skey_public,
            skey_signature,
            identity_key.into(),
        )?;
        if let Some(account) = authenticated_account {
            bundle = bundle.with_account_identity(
                PublicKey::from_djb_public_key_bytes(account.as_bytes())
                    .map_err(wacore::libsignal::protocol::SignalProtocolError::from)?
                    .into(),
            );
        }

        let mut adapter = self.signal_adapter();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        if let Some(previous) = primary_identity_snapshot {
            bundle.set_identity_snapshot(previous.map(|key| key.into_bytes()));
        }
        let may_use_pq = node
            .attrs()
            .optional_jid("from")
            .is_some_and(|from| self.is_pq_retry_peer(&from));
        let mut kyber = may_use_pq
            .then(|| wacore::iq::prekeys::KyberPreKeyNode::from_bundle_node(keys_node))
            .flatten();

        use crate::pq_signal::PqRetryRefresh;

        // A receipt carries only one X25519 one-time key. If the PQ resend
        // takes it, a later classic send must fetch its own bundle.
        let pq_gets_one_time = kyber.is_some() && bundle.pre_key_id()?.is_some();
        let pq_refresh = if pq_gets_one_time {
            Box::pin(self.refresh_pq_session_from_retry(
                requester_jid,
                kyber.take(),
                &bundle,
                crate::client::SessionInstallMode::ReplacePqAndInvalidateClassic,
                &mut adapter,
                &mut rng,
            ))
            .await?
        } else {
            PqRetryRefresh::Classic
        };
        if !matches!(pq_refresh, PqRetryRefresh::Installed) {
            self.install_prekey_bundle_cached(requester_jid, &bundle, &mut adapter, &mut rng)
                .await?;
        }
        let pq_refresh = if may_use_pq && !pq_gets_one_time {
            Box::pin(self.refresh_pq_session_from_retry(
                requester_jid,
                kyber,
                &bundle,
                crate::client::SessionInstallMode::Replace,
                &mut adapter,
                &mut rng,
            ))
            .await?
        } else {
            pq_refresh
        };
        let policy = match pq_refresh {
            PqRetryRefresh::Installed => RetrySessionPolicy::AllowPq,
            PqRetryRefresh::Classic => RetrySessionPolicy::Classic,
            PqRetryRefresh::RetireAfterClassic { address, previous } => {
                self.retire_pq_session_after_classic_retry(&address, &previous)
                    .await?;
                RetrySessionPolicy::Classic
            }
        };

        // Logged, not propagated: the session is installed either way, and the
        // caller reads an error from here as "the peer's bundle was rejected",
        // which would skip the cold mark and strand a device a later flush is
        // still going to persist. `send_retry_stanza`'s pre-wire gate is what
        // keeps an undurable advance off the wire.
        self.flush_signal_cache_batch_safe_logged("retry key bundle install", None)
            .await;

        info!(
            "Processed key bundle from retry receipt for {}",
            signal_address.observe()
        );

        Ok(policy)
    }

    /// Sends a retry receipt to request the sender to resend a message.
    ///
    /// # Arguments
    /// * `info` - The message info for the failed message
    /// * `retry_count` - The retry attempt number (1-5). This is sent to the sender so they
    ///   know which attempt this is. The sender may use this to decide whether to resend.
    /// * `reason` - The retry reason code (matches WhatsApp Web's RetryReason enum). This helps
    ///   the sender understand why the message couldn't be decrypted.
    /// * `decrypt_fail_mode` - How the failing stanza asked its failures to be surfaced,
    ///   reported back in the receipt's `<meta mode>` bitmask.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.retry.send_receipt", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), sender = %info.source.sender.observe(), retry = retry_count), err(Debug)))]
    pub(crate) async fn send_retry_receipt(
        &self,
        info: &crate::types::message::MessageInfo,
        retry_count: u8,
        reason: RetryReason,
        force_include_keys: bool,
        decrypt_fail_mode: crate::types::events::DecryptFailMode,
    ) -> Result<RetryReceiptSendOutcome, RetryRequestError> {
        let device_snapshot = self.persistence_manager.get_device_snapshot();

        if retry_receipt_always_suppressed(info) {
            log::debug!(
                "Skipping retry receipt for message {} from bot {} in non-bot chat {}",
                ObservedId::new(info.id.as_str()),
                info.source.sender.observe(),
                info.source.chat.observe()
            );
            return Ok(RetryReceiptSendOutcome::Suppressed);
        }

        debug!(
            "Sending retry receipt #{} for message {} in chat {} from {} (reason: {:?})",
            retry_count,
            ObservedId::new(info.id.as_str()),
            info.source.chat.observe(),
            info.source.sender.observe(),
            reason
        );

        // Build the retry element with the error code (matches WhatsApp Web's format)
        let mut retry_builder = NodeBuilder::new("retry")
            .attr("v", "1")
            .attr("id", info.id.clone())
            .attr("t", info.timestamp.as_secs())
            .attr("count", retry_count);

        // Include the error code if it's not UnknownError (matches WhatsApp Web's behavior
        // where error is only included when there's a specific reason)
        if reason != RetryReason::UnknownError {
            retry_builder = retry_builder.attr("error", reason as u8);
        }

        let retry_node = retry_builder.build();

        let registration_id_bytes = device_snapshot.registration_id.to_be_bytes().to_vec();
        let registration_node = NodeBuilder::new("registration")
            .bytes(registration_id_bytes)
            .build();

        let receipt_to = if info.source.is_group {
            &info.source.chat
        } else {
            &info.source.sender
        };
        let include_keys = wacore::protocol::retry::should_include_keys_with_policy(
            retry_count,
            force_include_keys,
            receipt_to.is_hosted(),
        );

        let keys_node = if include_keys {
            // Resolve the validated role before reserving a one-time prekey.
            // Primaries may omit ADV under their explicit policy; Companion and
            // Unknown still fail before mutating the upload window.
            let device_identity_bytes = wacore::send::needs_device_identity_for_role(
                true,
                device_snapshot.account.as_deref(),
                self.sending_identity_role(),
            )?;

            // markKeyAsUploaded: the retry prekey goes directly to the peer, so
            // it must not also be re-offered to the server pool (a third party
            // could consume the same one-time id and fail to decrypt). Hold
            // prekey_upload_lock so get-or-gen and the mark are one atomic step
            // against the batch upload path.
            let prekey_guard = self.prekey_upload_lock.lock().await;
            let (new_prekey_id, new_prekey_public) = self.get_or_gen_single_pre_key().await?;
            self.mark_single_prekey_uploaded(&prekey_guard, new_prekey_id)
                .await?;
            drop(prekey_guard);

            // WAWebSendRetryReceiptJob's is1on1: a user that is neither a bot
            // nor this account gets the Kyber last-resort key as well.
            let kyber_pre_key = if !info.source.is_group
                && matches!(
                    receipt_to.server,
                    wacore_binary::Server::Pn | wacore_binary::Server::Lid
                )
                && !receipt_to.is_bot()
                && !is_own_account(&device_snapshot, receipt_to)
            {
                self.retry_receipt_kyber_key().await
            } else {
                None
            };

            Some(wacore::protocol::retry::build_retry_keys_node_with_kyber(
                &device_snapshot.identity_key.public_key,
                new_prekey_id,
                &new_prekey_public,
                device_snapshot.signed_pre_key_id,
                &device_snapshot.signed_pre_key.public_key,
                device_snapshot.signed_pre_key_signature,
                kyber_pre_key.as_ref(),
                device_identity_bytes,
            ))
        } else {
            None
        };

        // Build the receipt node. For group messages, include the participant attribute
        // to identify which group member should resend. For DMs, omit it since the
        // "to" address already identifies the sender.
        let mut builder = NodeBuilder::new("receipt")
            .attr("to", receipt_to)
            .attr("id", info.id.clone())
            .attr("type", "retry");

        if info.source.is_group {
            builder = builder.attr("participant", &info.source.sender);
        }

        // Handle peer vs device sync messages (matches WhatsApp Web's sendRetryReceipt):
        // WhatsApp Web checks: if (to.isUser()) { if (isMeAccount(to)) { ... } }
        // This means the category/recipient logic ONLY applies to DMs (not groups).
        // For groups, only the participant attribute is set (handled above).
        if !info.source.is_group {
            let is_from_own_account = is_own_account(&device_snapshot, &info.source.sender);

            if is_from_own_account {
                if info.category == MessageCategory::Peer {
                    builder = builder.attr("category", MessageCategory::Peer.as_str());
                } else {
                    // Include recipient so the sender can look up the original message.
                    // Without this, the retry fails silently (getTargetChat returns null).
                    let recipient = info.source.recipient.as_ref().unwrap_or(&info.source.chat);
                    builder = builder.attr("recipient", recipient);
                }
            }
        }

        // Only the bit this client can observe: the stanza carried an
        // `<enc decrypt-fail="hide">`, so its failure was never shown.
        //
        // Two independent props, both required. `receipt_mode_bitmask_enabled`
        // introduces the `<meta mode>` node at all; `web_send_hid_failed_decrypt_
        // in_receipts_enabled` is a separate experiment covering this one bit,
        // so an account in the first and not the second must not send it. Both
        // default to false, which is also what a cold props cache reads, so
        // early receipts go out in the shape this client has always sent.
        let mode = if decrypt_fail_mode == crate::types::events::DecryptFailMode::Hide
            && self
                .ab_props()
                .is_enabled(wacore::iq::abprops::web::RECEIPT_MODE_BITMASK_ENABLED)
                .await
            && self
                .ab_props()
                .is_enabled(
                    wacore::iq::abprops::web::WEB_SEND_HID_FAILED_DECRYPT_IN_RECEIPTS_ENABLED,
                )
                .await
        {
            wacore::protocol::retry::RECEIPT_MODE_HID_FAILED_DECRYPT
        } else {
            0
        };
        let meta_node = wacore::protocol::retry::build_receipt_meta_node(mode);

        // Build the final child list after the policy has decided whether this
        // request carries key material.
        let mut children = Vec::with_capacity(4);
        children.push(retry_node);
        children.push(registration_node);
        if let Some(keys) = keys_node {
            children.push(keys);
        }
        if let Some(meta) = meta_node {
            children.push(meta);
        }
        let receipt_node = builder.children(children).build();

        drop(device_snapshot);
        self.send_node(receipt_node).await?;
        Ok(RetryReceiptSendOutcome::Sent {
            included_keys: include_keys,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::store::persistence_manager::PersistenceManager;
    use crate::test_utils::MockHttpClient;
    use std::borrow::Cow;
    use std::sync::Arc;
    use wacore::libsignal::protocol::{IdentityKeyPair, KeyPair};
    use wacore::proto_helpers::MessageBuilderExt;
    use wacore::socket::noise_socket::SendObserver as _;
    use wacore::types::jid::JidExt as _;
    use wacore_binary::{Jid, JidExt};
    use waproto::whatsapp as wa;

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn keyed_primary_retry_without_adv_reaches_the_wire() {
        use wacore::handshake::NoiseCipher;
        use wacore::send::PrimaryDeviceIdentityPolicy::{AttachWhenAvailable, Omit};

        for policy in [Omit, AttachWhenAvailable] {
            let client =
                crate::test_utils::primary_startup_client_with_identity_policy(policy).await;
            let transport =
                crate::transport::mock::CapturingMockTransportFactory::new().transport();
            let socket = crate::socket::NoiseSocket::with_observers(
                client.runtime.clone(),
                transport.clone() as Arc<dyn crate::transport::Transport>,
                NoiseCipher::new(&[0; 32]).unwrap(),
                NoiseCipher::new(&[0; 32]).unwrap(),
                crate::socket::noise_socket::SendObservers::with_stats(client.stats.clone()),
            );
            *client.noise_socket.lock().unwrap() = Some(Arc::new(socket));
            client.set_connected_for_test(true);
            client.set_driver_running_for_test(true, std::sync::atomic::Ordering::Release);
            client.enter_live_mode_for_tests();
            let peer = Jid::pn("15550000002");
            let info = crate::types::message::MessageInfo {
                id: "PRIMARYKEYRETRY".into(),
                source: crate::types::message::MessageSource {
                    chat: peer.clone(),
                    sender: peer,
                    ..Default::default()
                },
                ..Default::default()
            };
            assert!(matches!(
                client
                    .send_retry_receipt(
                        &info,
                        2,
                        RetryReason::UnknownError,
                        false,
                        crate::types::events::DecryptFailMode::Show,
                    )
                    .await
                    .unwrap(),
                RetryReceiptSendOutcome::Sent {
                    included_keys: true
                }
            ));
            let frames = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
            assert_eq!(frames.len(), 1);
            let unpacked = wacore_binary::util::unpack(&frames[0]).unwrap();
            let node = OwnedNodeRef::new(unpacked.into_owned()).unwrap();
            let keys = node.get().get_optional_child("keys").unwrap();
            assert!(keys.get_optional_child("device-identity").is_none());
            assert!(keys.get_optional_child("identity").is_some());
            assert!(keys.get_optional_child("key").is_some());
            assert!(keys.get_optional_child("skey").is_some());
            client.notify_connection_shutdown();
        }
    }

    #[tokio::test]
    async fn keyed_companion_retry_without_adv_does_not_reserve_a_prekey() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetAccount(None))
            .await;
        let before = client.persistence_manager.get_device_snapshot();
        let peer = Jid::pn("15550000002");
        let info = crate::types::message::MessageInfo {
            id: "COMPANIONKEYRETRY".into(),
            source: crate::types::message::MessageSource {
                chat: peer.clone(),
                sender: peer,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(
            client
                .send_retry_receipt(
                    &info,
                    2,
                    RetryReason::UnknownError,
                    false,
                    crate::types::events::DecryptFailMode::Show,
                )
                .await
                .is_err()
        );
        let after = client.persistence_manager.get_device_snapshot();
        assert_eq!(after.next_pre_key_id, before.next_pre_key_id);
        assert_eq!(
            after.first_unupload_pre_key_id,
            before.first_unupload_pre_key_id
        );
        assert_eq!(transport.sent_count(), 0);
        client.notify_connection_shutdown();
    }

    #[tokio::test]
    async fn retry_logs_keep_context_without_dedup_keys_or_legacy_phones() {
        use crate::test_utils::log_capture;
        use wacore_binary::builder::NodeBuilder;

        if log_capture::delegated_to_child(
            "retry::tests::retry_logs_keep_context_without_dedup_keys_or_legacy_phones",
        ) {
            return;
        }
        let client = crate::test_utils::create_test_client_with_name("retry_log_privacy").await;
        let group: Jid = "19990000051-1700000000@g.us".parse().unwrap();
        let requester: Jid = "19990000052:2@s.whatsapp.net".parse().unwrap();
        let id = "synthetic-private-retry-id";
        let info = RetryChatInfo {
            chat: group.clone(),
            requester: requester.clone(),
            original_from: group.clone(),
            recipient: None,
            is_bot: false,
            is_fbid_bot_retry: false,
        };
        let capture = log_capture::session();
        client
            .mark_requester_for_fresh_skdm(&info, &requester, None)
            .await;
        let key = build_retry_processing_key(&group, id, &requester);
        let owner = match client
            .pending_retries
            .lock()
            .unwrap()
            .claim(&key, 1, false, || unreachable!("first claim owns"))
        {
            RetryClaim::Owner(owner) => owner,
            RetryClaim::Coalesced => panic!("first claim must own the key"),
        };
        let node = NodeBuilder::new("receipt")
            .attr("participant", &requester)
            .children([NodeBuilder::new("retry")
                .attr("id", id)
                .attr("count", "1")
                .build()])
            .build();
        let receipt = Receipt::builder()
            .source(crate::types::message::MessageSource {
                chat: group,
                sender: requester,
                is_group: true,
                ..Default::default()
            })
            .message_ids(vec![id.into()])
            .timestamp(wacore::time::now_utc())
            .r#type(crate::types::presence::ReceiptType::Retry)
            .offline(false)
            .build();
        client
            .handle_retry_receipt(&receipt, &crate::test_utils::node_to_owned_ref(&node))
            .await
            .unwrap();
        // The receipt coalesced behind the manual owner instead of being
        // dropped: finishing drains it, finishing again releases the key.
        let queued = client
            .pending_retries
            .lock()
            .unwrap()
            .finish(&key, owner)
            .expect("coalesced receipt is queued for the owner");
        assert_eq!(queued.retry_count, 1);
        assert!(
            client
                .pending_retries
                .lock()
                .unwrap()
                .finish(&key, owner)
                .is_none()
        );
        assert_eq!(client.pending_retries.lock().unwrap().len(), 0);
        let records = capture.records_for("whatsapp_rust::retry");
        assert!(
            records
                .iter()
                .any(|(_, text)| text.contains("Marked") && text.contains("fresh SKDM"))
        );
        assert!(
            records
                .iter()
                .any(|(_, text)| text.contains("already in progress")
                    && text.contains(&ObservedId::new(id).to_string()))
        );
        for (_, text) in records {
            assert!(!text.contains(id));
            assert!(text.contains("-1700000000@g.us"));
            if !cfg!(feature = "tracing-pii") {
                assert!(!text.contains("19990000051"));
                assert!(!text.contains("19990000052"));
            }
        }
    }

    fn resolve_retry_chat_info(
        receipt: &Receipt,
        node: &NodeRef<'_>,
        own_pn: Option<&Jid>,
        own_lid: Option<&Jid>,
    ) -> RetryChatInfo {
        super::resolve_retry_chat_info(receipt, node, own_pn, own_lid)
            .expect("retry should resolve a target chat")
    }

    fn maybe_resolve_retry_chat_info(
        receipt: &Receipt,
        node: &NodeRef<'_>,
        own_pn: Option<&Jid>,
        own_lid: Option<&Jid>,
    ) -> Option<RetryChatInfo> {
        super::resolve_retry_chat_info(receipt, node, own_pn, own_lid)
    }

    async fn attach_mock_noise_socket(client: &Client) {
        use crate::socket::NoiseSocket;
        use crate::transport::mock::MockTransport;
        use wacore::handshake::NoiseCipher;

        let key = [0u8; 32];
        let socket = NoiseSocket::new(
            Arc::new(crate::runtime_impl::TokioRuntime),
            Arc::new(MockTransport),
            NoiseCipher::new(&key).expect("write cipher"),
            NoiseCipher::new(&key).expect("read cipher"),
        );
        *client.noise_socket.lock().unwrap() = Some(Arc::new(socket));
    }

    async fn seed_retry_lease(
        client: &Client,
        address: &wacore::libsignal::protocol::ProtocolAddress,
        durable: bool,
    ) {
        use wacore::libsignal::protocol::SessionRecord;

        let mut record = SessionRecord::new_fresh();
        record.reserve_sender_chain_counters(0);
        client.signal_cache.put_session(address, record).await;
        if !durable {
            return;
        }

        client.flush_signal_cache().await.expect("durable lease");
        let snapshot = client.persistence_manager.get_device_snapshot();
        let record = client
            .signal_cache
            .get_session(address, &*snapshot.backend)
            .await
            .expect("session read")
            .expect("leased session");
        assert!(record.reserved_sender_chain_index() > 0);
        client.signal_cache.put_session(address, record).await;
    }

    #[tokio::test]
    async fn retry_pre_wire_flush_failure_never_reaches_send_node() {
        use std::sync::atomic::Ordering;

        let client =
            crate::test_utils::create_test_client_with_name("retry_pre_wire_failure").await;
        attach_mock_noise_socket(&client).await;
        let address = Jid::lid_device("100000000001035".to_string(), 7).to_protocol_address();
        seed_retry_lease(&client, &address, false).await;
        assert!(client.signal_cache.needs_pre_wire_flush().await);

        client.inbound_commit_batch.reset();
        client
            .inbound_commit_batch
            .fail_flushes
            .store(true, Ordering::Release);

        let id = "RETRY_PRE_WIRE_FAILURE";
        let mut waiter =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id));
        let result = client
            .send_retry_stanza(
                wacore::session_engine::publication::PreparedSignal::new(
                    NodeBuilder::new("message").attr("id", id).build(),
                )
                .begin_commit(),
            )
            .await;

        client
            .inbound_commit_batch
            .fail_flushes
            .store(false, Ordering::Release);
        assert!(result.is_err(), "the failed durability gate must abort");
        assert!(
            waiter.try_recv().expect("waiter stays live").is_none(),
            "send_node must not observe a stanza before durability"
        );
        assert!(
            client.signal_cache.needs_pre_wire_flush().await,
            "the failed reservation must remain gated"
        );
    }

    #[tokio::test]
    async fn retry_inside_durable_lease_skips_synchronous_full_flush() {
        use std::sync::atomic::Ordering;

        let client =
            crate::test_utils::create_test_client_with_name("retry_covered_by_lease").await;
        attach_mock_noise_socket(&client).await;
        let address = Jid::lid_device("100000000001036".to_string(), 8).to_protocol_address();
        seed_retry_lease(&client, &address, true).await;
        assert!(!client.signal_cache.needs_pre_wire_flush().await);

        client.inbound_commit_batch.reset();
        client
            .inbound_commit_batch
            .fail_flushes
            .store(true, Ordering::Release);

        let id = "RETRY_COVERED_BY_LEASE";
        let waiter =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id));
        let result = client
            .send_retry_stanza(
                wacore::session_engine::publication::PreparedSignal::new(
                    NodeBuilder::new("message").attr("id", id).build(),
                )
                .begin_commit(),
            )
            .await;

        client
            .inbound_commit_batch
            .fail_flushes
            .store(false, Ordering::Release);
        result.expect("an existing durable lease must not synchronously flush");
        let sent = waiter.await.expect("retry stanza reached send_node");
        assert_eq!(sent.attrs().required_string("id").unwrap(), id);
    }

    #[tokio::test]
    async fn retry_metadata_reaches_transport_and_matches_decrypted_payload() {
        use crate::store::commands::DeviceCommand;
        use wacore::libsignal::protocol::{
            PreKeyBundle, PreKeySignalMessage, SessionStore, SignalMessage, UsePQRatchet,
            message_decrypt_prekey, message_decrypt_signal, process_prekey_bundle,
        };

        let client = retry_repair_client("retry_metadata_sender").await;
        let receiver = retry_repair_client("retry_metadata_receiver").await;
        attach_mock_noise_socket(&client).await;
        let sender: Jid = "15550000001:1@s.whatsapp.net".parse().unwrap();
        let requester: Jid = "15550000002@s.whatsapp.net".parse().unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(sender.clone())))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetAccount(Some({
                let mut proto = wa::ADVSignedDeviceIdentity::default();
                proto.details = Some(vec![0; 32]);
                proto.account_signature_key = Some(vec![0; 32]);
                proto.account_signature = Some(vec![0; 64]);
                proto.device_signature = Some(vec![0; 64]);
                proto
            })))
            .await;
        let (prekey_id, prekey) = receiver.get_or_gen_single_pre_key().await.unwrap();
        let snapshot = receiver.persistence_manager.get_device_snapshot();
        let bundle = PreKeyBundle::new(
            snapshot.registration_id,
            1u32.into(),
            Some((prekey_id.into(), prekey)),
            snapshot.signed_pre_key_id.into(),
            snapshot.signed_pre_key.public_key,
            snapshot.signed_pre_key_signature.as_bytes().to_vec(),
            wacore::libsignal::protocol::IdentityKey::new(snapshot.identity_key.public_key),
        )
        .unwrap();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut adapter = client.signal_adapter();
        process_prekey_bundle(
            &requester.to_protocol_address(),
            &mut adapter.session_store,
            &mut adapter.identity_store,
            &bundle,
            &mut rng,
            UsePQRatchet::No,
        )
        .await
        .unwrap();
        drop(adapter);
        let image = {
            let mut proto = wa::Message::default();
            proto.image_message = Some({
                let mut proto = wa::message::ImageMessage::default();
                proto.view_once = Some(true);
                proto.caption = Some("synthetic view-once retry".into());
                proto
            })
            .into();
            proto
        };

        // The public API supplies canonical bytes; the receipt path has only the
        // cached semantic message. Both must meet the same publication boundary.
        for automatic in [false, true] {
            let id = if automatic {
                "AUTO_META"
            } else {
                "PUBLIC_META"
            };
            if automatic {
                let address = requester.to_protocol_address();
                let mut adapter = client.signal_adapter();
                let mut session = adapter
                    .session_store
                    .load_session(&address)
                    .await
                    .unwrap()
                    .unwrap();
                session
                    .session_state_mut()
                    .unwrap()
                    .clear_unacknowledged_pre_key_message();
                adapter
                    .session_store
                    .store_session(&address, session)
                    .await
                    .unwrap();
                client
                    .add_recent_message(&requester, id, &image, None)
                    .await;
            }
            let waiter =
                client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id));
            if automatic {
                drive_retry(&client, &requester, None, id, "1", false, [])
                    .await
                    .unwrap();
            } else {
                client
                    .retransmit_message(MessageRetransmission::new(
                        requester.clone(),
                        requester.clone(),
                        image.clone(),
                        crate::MessageId::new(id).unwrap(),
                        1,
                    ))
                    .await
                    .unwrap();
            }
            let sent = waiter.await.unwrap();
            let node = sent.as_node_ref();
            assert_eq!(node.get_children_by_tag("meta").count(), 1);
            assert_eq!(
                node.get_optional_child("meta")
                    .unwrap()
                    .attrs()
                    .required_string("view_once")
                    .unwrap(),
                "true"
            );
            assert!(node.get_optional_child("participants").is_none());
            assert_eq!(node.attrs().required_jid("to").unwrap(), requester);
            let enc = node.get_optional_child("enc").unwrap();
            assert_eq!(enc.attrs().required_string("mediatype").unwrap(), "image");
            assert_eq!(enc.attrs().required_string("count").unwrap(), "1");
            assert_eq!(
                node.get_optional_child("device-identity").is_some(),
                !automatic
            );
            let bytes = enc.content_bytes().unwrap();
            let mut adapter = receiver.signal_adapter();
            let address = sender.to_protocol_address();
            let plaintext = if automatic {
                message_decrypt_signal(
                    &SignalMessage::try_from(bytes).unwrap(),
                    &address,
                    &mut adapter.session_store,
                    &mut adapter.identity_store,
                    &mut rng,
                )
                .await
                .unwrap()
                .plaintext
            } else {
                message_decrypt_prekey(
                    &PreKeySignalMessage::try_from(bytes).unwrap(),
                    &address,
                    &mut adapter.session_store,
                    &mut adapter.identity_store,
                    &mut adapter.pre_key_store,
                    &adapter.signed_pre_key_store,
                    &mut rng,
                    UsePQRatchet::No,
                )
                .await
                .unwrap()
                .plaintext
            };
            assert_eq!(
                wacore::messages::decode_plaintext(&plaintext, 2).unwrap(),
                image
            );
        }
    }

    #[tokio::test]
    async fn self_device_retry_classifies_dsm_content_without_changing_routing() {
        use crate::store::commands::DeviceCommand;
        let client = retry_repair_client("self_device_meta").await;
        attach_mock_noise_socket(&client).await;
        let own: Jid = "15550000001:1@s.whatsapp.net".parse().unwrap();
        let requester = own.with_device(7);
        let chat: Jid = "15550000002@s.whatsapp.net".parse().unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(own)))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetAccount(Some({
                let mut proto = wa::ADVSignedDeviceIdentity::default();
                proto.details = Some(vec![0; 32]);
                proto.account_signature_key = Some(vec![0; 32]);
                proto.account_signature = Some(vec![0; 64]);
                proto.device_signature = Some(vec![0; 64]);
                proto
            })))
            .await;
        crate::test_utils::seed_peer_session(&client, &requester).await;
        let message = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = Some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.destination_jid = Some(chat.to_string());
                proto.message = Some({
                    let mut proto = wa::Message::default();
                    proto.ephemeral_message = Some({
                        let mut proto = wa::message::FutureProofMessage::default();
                        proto.message = Some({
                            let mut proto = wa::Message::default();
                            proto.view_once_message_v2 = Some({
                                let mut proto = wa::message::FutureProofMessage::default();
                                proto.message = Some({
                                    let mut proto = wa::Message::default();
                                    proto.video_message = Some(Default::default()).into();
                                    proto
                                })
                                .into();
                                proto
                            })
                            .into();
                            proto
                        })
                        .into();
                        proto
                    })
                    .into();
                    proto
                })
                .into();
                proto
            })
            .into();
            proto
        };
        let id = "SELF_DSM_META";
        let waiter =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id));
        client
            .retransmit_message(
                MessageRetransmission::new(
                    chat.clone(),
                    requester.clone(),
                    message,
                    crate::MessageId::new(id).unwrap(),
                    1,
                )
                .with_recipient(chat.clone()),
            )
            .await
            .unwrap();
        let sent = waiter.await.unwrap();
        assert_eq!(sent.attrs().required_jid("to").unwrap(), requester);
        assert_eq!(sent.attrs().required_jid("recipient").unwrap(), chat);
        assert!(sent.get_optional_child("participants").is_none());
        assert_eq!(sent.get_children_by_tag("meta").count(), 1);
        assert_eq!(
            sent.get_optional_child("meta")
                .unwrap()
                .attrs()
                .required_string("view_once")
                .unwrap(),
            "true"
        );
        assert_eq!(
            sent.get_optional_child("enc")
                .unwrap()
                .attrs()
                .required_string("mediatype")
                .unwrap(),
            "video"
        );
        assert_eq!(
            sent.get_optional_child("enc")
                .unwrap()
                .attrs()
                .required_string("count")
                .unwrap(),
            "1"
        );
    }

    struct OwnDeviceRetryFixture {
        client: Arc<Client>,
        own_primary: Arc<Client>,
        own_companion_5: Arc<Client>,
        peer_receiver: Arc<Client>,
        own_companion: Jid,
        own_lid: Jid,
        own_lid_primary: Jid,
        own_phone: Jid,
        own_comp_5: Jid,
        peer_pn: Jid,
        peer_lid: Jid,
        rng: rand::rngs::StdRng,
    }

    impl OwnDeviceRetryFixture {
        async fn new(prefix: &str) -> Self {
            let client = retry_repair_client(&format!("{prefix}_sender")).await;
            Self::with_sender(prefix, client).await
        }

        async fn with_sender(prefix: &str, client: Arc<Client>) -> Self {
            use crate::store::commands::DeviceCommand;

            let own_primary = retry_repair_client(&format!("{prefix}_primary")).await;
            let own_companion_5 = retry_repair_client(&format!("{prefix}_comp5")).await;
            let peer_receiver = retry_repair_client(&format!("{prefix}_peer")).await;
            attach_mock_noise_socket(&client).await;

            let own_companion: Jid = "15550000010:2@s.whatsapp.net".parse().unwrap();
            let own_lid: Jid = "100000000000010:2@lid".parse().unwrap();
            let own_lid_primary = own_lid.to_non_ad();
            let own_phone: Jid = "15550000010@s.whatsapp.net".parse().unwrap();
            let own_comp_5: Jid = "15550000010:5@s.whatsapp.net".parse().unwrap();
            let peer_pn: Jid = "15550000020@s.whatsapp.net".parse().unwrap();
            let peer_lid: Jid = "200000000000020@lid".parse().unwrap();

            client
                .persistence_manager
                .process_command(DeviceCommand::SetId(Some(own_companion.clone())))
                .await;
            client
                .persistence_manager
                .process_command(DeviceCommand::SetLid(Some(own_lid.clone())))
                .await;
            client
                .persistence_manager
                .process_command(DeviceCommand::SetAccount(Some({
                    let mut proto = wa::ADVSignedDeviceIdentity::default();
                    proto.details = Some(vec![0; 32]);
                    proto.account_signature_key = Some(vec![0; 32]);
                    proto.account_signature = Some(vec![0; 64]);
                    proto.device_signature = Some(vec![0; 64]);
                    proto
                })))
                .await;

            let backend = client.persistence_manager.backend();
            backend
                .update_device_list(wacore::store::traits::DeviceListRecord {
                    user: own_phone.user.as_str().into(),
                    devices: [0u16, 2, 5]
                        .into_iter()
                        .map(|id| wacore::store::traits::DeviceInfo::new(id, None))
                        .collect(),
                    timestamp: 1_700_000_000,
                    phash: None,
                    raw_id: None,
                })
                .await
                .unwrap();
            backend
                .update_device_list(wacore::store::traits::DeviceListRecord {
                    user: peer_pn.user.as_str().into(),
                    devices: [wacore::store::traits::DeviceInfo::new(0, None)]
                        .into_iter()
                        .collect(),
                    timestamp: 1_700_000_000,
                    phash: None,
                    raw_id: None,
                })
                .await
                .unwrap();

            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            Self::establish_session(&client, &own_primary, &own_phone, &mut rng).await;
            Self::establish_session(&client, &own_companion_5, &own_comp_5, &mut rng).await;
            Self::establish_session(&client, &peer_receiver, &peer_pn, &mut rng).await;

            Self {
                client,
                own_primary,
                own_companion_5,
                peer_receiver,
                own_companion,
                own_lid,
                own_lid_primary,
                own_phone,
                own_comp_5,
                peer_pn,
                peer_lid,
                rng,
            }
        }

        async fn establish_session(
            sender_client: &Client,
            receiver_client: &Client,
            receiver_jid: &Jid,
            rng: &mut rand::rngs::StdRng,
        ) {
            use wacore::libsignal::protocol::{PreKeyBundle, UsePQRatchet, process_prekey_bundle};

            let (prekey_id, prekey) = receiver_client.get_or_gen_single_pre_key().await.unwrap();
            let snapshot = receiver_client.persistence_manager.get_device_snapshot();
            let bundle = PreKeyBundle::new(
                snapshot.registration_id,
                1u32.into(),
                Some((prekey_id.into(), prekey)),
                snapshot.signed_pre_key_id.into(),
                snapshot.signed_pre_key.public_key,
                snapshot.signed_pre_key_signature.as_bytes().to_vec(),
                wacore::libsignal::protocol::IdentityKey::new(snapshot.identity_key.public_key),
            )
            .unwrap();
            let mut adapter = sender_client.signal_adapter();
            process_prekey_bundle(
                &receiver_jid.to_protocol_address(),
                &mut adapter.session_store,
                &mut adapter.identity_store,
                &bundle,
                rng,
                UsePQRatchet::No,
            )
            .await
            .unwrap();
        }

        async fn decrypt_retry_payload(
            receiver_client: &Client,
            sender_jid: &Jid,
            enc: &Node,
            rng: &mut rand::rngs::StdRng,
        ) -> wa::Message {
            use wacore::libsignal::protocol::{
                PreKeySignalMessage, SignalMessage, UsePQRatchet, message_decrypt_prekey,
                message_decrypt_signal,
            };

            let mut adapter = receiver_client.signal_adapter();
            let address = sender_jid.to_protocol_address();
            let enc_ref = enc.as_node_ref();
            let bytes = enc_ref.content_bytes().unwrap();
            let plaintext = match enc_ref.attrs().required_string("type").unwrap().as_ref() {
                "pkmsg" => {
                    message_decrypt_prekey(
                        &PreKeySignalMessage::try_from(bytes).unwrap(),
                        &address,
                        &mut adapter.session_store,
                        &mut adapter.identity_store,
                        &mut adapter.pre_key_store,
                        &adapter.signed_pre_key_store,
                        rng,
                        UsePQRatchet::No,
                    )
                    .await
                    .unwrap()
                    .plaintext
                }
                _ => {
                    message_decrypt_signal(
                        &SignalMessage::try_from(bytes).unwrap(),
                        &address,
                        &mut adapter.session_store,
                        &mut adapter.identity_store,
                        rng,
                    )
                    .await
                    .unwrap()
                    .plaintext
                }
            };
            wacore::messages::decode_plaintext(&plaintext, 2).unwrap()
        }

        fn build_dm_retry_receipt(
            from: &Jid,
            recipient: Option<&Jid>,
            msg_id: &str,
            registration_id: u32,
        ) -> (Arc<OwnedNodeRef>, Receipt) {
            use wacore_binary::builder::NodeBuilder;

            let retry_node = NodeBuilder::new("retry")
                .attr("id", msg_id)
                .attr("count", "1")
                .build();
            let reg_node = NodeBuilder::new("registration")
                .bytes(registration_id.to_be_bytes())
                .build();
            let mut receipt_node = NodeBuilder::new("receipt")
                .attr("from", from)
                .attr("id", msg_id)
                .attr("type", "retry");
            if let Some(recipient) = recipient {
                receipt_node = receipt_node.attr("recipient", recipient);
            }
            let built = receipt_node.children([retry_node, reg_node]).build();
            let receipt = Receipt::builder()
                .source(crate::types::message::MessageSource {
                    chat: from.clone(),
                    sender: from.clone(),
                    ..Default::default()
                })
                .message_ids(vec![msg_id.into()])
                .timestamp(wacore::time::now_utc())
                .r#type(crate::types::presence::ReceiptType::Retry)
                .offline(false)
                .build();
            (crate::test_utils::node_to_owned_ref(&built), receipt)
        }

        async fn add_lid_pn_mapping(&self, lid: &Jid, pn: &Jid) {
            self.client
                .lid_pn_cache
                .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                    lid.user.as_str().to_string(),
                    pn.user.as_str().to_string(),
                    1_700_000_000,
                    crate::lid_pn_cache::LearningSource::Usync,
                ))
                .await;
        }
    }

    #[tokio::test]
    async fn own_device_self_chat_retry_wraps_dsm_and_hoists_message_context_info() {
        let mut f = OwnDeviceRetryFixture::new("own_dsm_self_chat").await;
        let self_msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("self chat msg".into());
            let mut ctx = wa::MessageContextInfo::default();
            ctx.message_secret = Some(vec![0x22; 32]);
            proto.message_context_info = waproto::protobuf::MessageField::some(ctx);
            proto
        };
        let self_id = "OWN_DSM_RETRY_SELF";
        f.client
            .add_recent_message(&f.own_phone, self_id, &self_msg, None)
            .await;

        let own_primary_reg = f
            .own_primary
            .persistence_manager
            .get_device_snapshot()
            .registration_id;
        let (node, receipt) = OwnDeviceRetryFixture::build_dm_retry_receipt(
            &f.own_phone,
            Some(&f.own_phone),
            self_id,
            own_primary_reg,
        );
        let waiter = f
            .client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", self_id));
        f.client
            .handle_retry_receipt(&receipt, &node)
            .await
            .unwrap();
        let sent = waiter.await.unwrap();
        assert_eq!(sent.attrs().required_jid("to").unwrap(), f.own_phone);
        assert_eq!(sent.attrs().required_jid("recipient").unwrap(), f.own_phone);

        let decoded = OwnDeviceRetryFixture::decrypt_retry_payload(
            &f.own_primary,
            &f.own_companion,
            sent.get_optional_child("enc").unwrap(),
            &mut f.rng,
        )
        .await;
        assert_eq!(
            decoded
                .message_context_info
                .as_option()
                .and_then(|c| c.message_secret.as_deref()),
            Some([0x22u8; 32].as_slice())
        );
        let dsm = decoded
            .device_sent_message
            .as_option()
            .expect("self-chat retry must wrap in DeviceSentMessage");
        assert_eq!(
            dsm.destination_jid.as_deref(),
            Some("15550000010@s.whatsapp.net")
        );
        let inner = dsm.message.as_option().unwrap();
        assert!(inner.message_context_info.is_unset());
        assert_eq!(inner.conversation.as_deref(), Some("self chat msg"));
    }

    #[tokio::test]
    async fn own_primary_device_peer_dm_retry_preserves_requester_and_wraps_dsm() {
        let mut f = OwnDeviceRetryFixture::new("own_dsm_primary_peer").await;
        let peer_dm_msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("peer dm own primary".into());
            proto
        };
        let primary_peer_id = "OWN_DSM_RETRY_PRIMARY_PEER";
        f.client
            .add_recent_message(&f.peer_pn, primary_peer_id, &peer_dm_msg, None)
            .await;

        let own_primary_reg = f
            .own_primary
            .persistence_manager
            .get_device_snapshot()
            .registration_id;
        let (node, receipt) = OwnDeviceRetryFixture::build_dm_retry_receipt(
            &f.own_phone,
            Some(&f.peer_pn),
            primary_peer_id,
            own_primary_reg,
        );
        let waiter = f.client.wait_for_sent_node(
            crate::client::NodeFilter::tag("message").attr("id", primary_peer_id),
        );
        f.client
            .handle_retry_receipt(&receipt, &node)
            .await
            .unwrap();
        let sent = waiter.await.unwrap();
        assert_eq!(sent.attrs().required_jid("to").unwrap(), f.own_phone);
        assert_eq!(sent.attrs().required_jid("recipient").unwrap(), f.peer_pn);

        let decoded = OwnDeviceRetryFixture::decrypt_retry_payload(
            &f.own_primary,
            &f.own_companion,
            sent.get_optional_child("enc").unwrap(),
            &mut f.rng,
        )
        .await;
        let dsm = decoded
            .device_sent_message
            .as_option()
            .expect("own primary peer-DM retry must wrap in DeviceSentMessage");
        assert_eq!(
            dsm.destination_jid.as_deref(),
            Some("15550000020@s.whatsapp.net")
        );
        assert_eq!(
            dsm.message
                .as_option()
                .and_then(|m| m.conversation.as_deref()),
            Some("peer dm own primary")
        );
    }

    #[tokio::test]
    async fn external_peer_dm_retry_stays_unwrapped() {
        let mut f = OwnDeviceRetryFixture::new("own_dsm_external_peer").await;
        let ext_msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("external peer dm".into());
            proto
        };
        let ext_id = "OWN_DSM_RETRY_EXTERNAL";
        f.client
            .add_recent_message(&f.peer_pn, ext_id, &ext_msg, None)
            .await;

        let peer_reg = f
            .peer_receiver
            .persistence_manager
            .get_device_snapshot()
            .registration_id;
        let (node, receipt) =
            OwnDeviceRetryFixture::build_dm_retry_receipt(&f.peer_pn, None, ext_id, peer_reg);
        let waiter = f
            .client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", ext_id));
        f.client
            .handle_retry_receipt(&receipt, &node)
            .await
            .unwrap();
        let sent = waiter.await.unwrap();
        assert_eq!(sent.attrs().required_jid("to").unwrap(), f.peer_pn);

        let decoded = OwnDeviceRetryFixture::decrypt_retry_payload(
            &f.peer_receiver,
            &f.own_companion,
            sent.get_optional_child("enc").unwrap(),
            &mut f.rng,
        )
        .await;
        assert!(decoded.device_sent_message.is_unset());
        assert_eq!(decoded.conversation.as_deref(), Some("external peer dm"));
    }

    #[tokio::test]
    async fn own_companion_peer_dm_alt_chat_retry_preserves_requester_and_wraps_dsm() {
        let mut f = OwnDeviceRetryFixture::new("own_dsm_peer_alt").await;
        let alt_msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("peer dm alt-chat".into());
            proto
        };
        let alt_id = "OWN_DSM_RETRY_ALT";
        f.client
            .add_recent_message(&f.peer_pn, alt_id, &alt_msg, None)
            .await;
        f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;

        let own_comp5_reg = f
            .own_companion_5
            .persistence_manager
            .get_device_snapshot()
            .registration_id;
        let (node, receipt) = OwnDeviceRetryFixture::build_dm_retry_receipt(
            &f.own_comp_5,
            Some(&f.peer_lid),
            alt_id,
            own_comp5_reg,
        );
        let waiter = f
            .client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", alt_id));
        f.client
            .handle_retry_receipt(&receipt, &node)
            .await
            .unwrap();
        let sent = waiter.await.unwrap();
        assert_eq!(sent.attrs().required_jid("to").unwrap(), f.own_comp_5);
        assert_eq!(sent.attrs().required_jid("recipient").unwrap(), f.peer_lid);

        let decoded = OwnDeviceRetryFixture::decrypt_retry_payload(
            &f.own_companion_5,
            &f.own_companion,
            sent.get_optional_child("enc").unwrap(),
            &mut f.rng,
        )
        .await;
        let dsm = decoded
            .device_sent_message
            .as_option()
            .expect("own companion alt-chat retry must wrap in DeviceSentMessage");
        assert_eq!(dsm.destination_jid.as_deref(), Some("200000000000020@lid"));
        assert_eq!(
            dsm.message
                .as_option()
                .and_then(|m| m.conversation.as_deref()),
            Some("peer dm alt-chat")
        );
    }

    #[tokio::test]
    async fn own_device_self_chat_alt_chat_retry_preserves_pre_migration_session() {
        let mut f = OwnDeviceRetryFixture::new("own_dsm_self_alt").await;
        let self_alt_msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("self chat alt-chat".into());
            proto
        };
        let self_alt_id = "OWN_DSM_RETRY_SELF_ALT";
        f.client
            .add_recent_message(&f.own_phone, self_alt_id, &self_alt_msg, None)
            .await;
        f.add_lid_pn_mapping(&f.own_lid, &f.own_phone).await;

        let own_primary_reg = f
            .own_primary
            .persistence_manager
            .get_device_snapshot()
            .registration_id;
        let (node, receipt) = OwnDeviceRetryFixture::build_dm_retry_receipt(
            &f.own_lid_primary,
            Some(&f.own_lid_primary),
            self_alt_id,
            own_primary_reg,
        );
        let waiter = f
            .client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", self_alt_id));
        f.client
            .handle_retry_receipt(&receipt, &node)
            .await
            .unwrap();
        let sent = waiter.await.unwrap();
        assert_eq!(sent.attrs().required_jid("to").unwrap(), f.own_lid_primary);
        assert_eq!(
            sent.attrs().required_jid("recipient").unwrap(),
            f.own_lid_primary
        );
        assert_eq!(
            sent.attrs().optional_jid("peer_recipient_pn"),
            Some(f.own_phone.clone())
        );

        let decoded = OwnDeviceRetryFixture::decrypt_retry_payload(
            &f.own_primary,
            &f.own_companion,
            sent.get_optional_child("enc").unwrap(),
            &mut f.rng,
        )
        .await;
        let dsm = decoded
            .device_sent_message
            .as_option()
            .expect("self-chat alt-chat retry must wrap in DeviceSentMessage");
        assert_eq!(dsm.destination_jid.as_deref(), Some("100000000000010@lid"));
        assert_eq!(
            dsm.message
                .as_option()
                .and_then(|m| m.conversation.as_deref()),
            Some("self chat alt-chat")
        );
    }

    #[tokio::test]
    async fn own_hosted_device_dm_retry_wraps_dsm_with_user_destination_jid() {
        let mut f = OwnDeviceRetryFixture::new("own_dsm_hosted").await;
        let own_hosted_pn_rx = retry_repair_client("own_dsm_hosted_pn_rx").await;
        let own_hosted_lid_rx = retry_repair_client("own_dsm_hosted_lid_rx").await;

        let own_hosted_pn = f.own_phone.with_device_hosting(99, true);
        let own_hosted_lid = f.own_lid.with_device_hosting(99, true);
        let peer_hosted_pn = f.peer_pn.with_device_hosting(99, true);
        let peer_hosted_lid = f.peer_lid.with_device_hosting(99, true);

        let backend = f.client.persistence_manager.backend();
        backend
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: f.own_phone.user.as_str().into(),
                devices: [0u16, 2, 5, 99]
                    .into_iter()
                    .map(|id| wacore::store::traits::DeviceInfo::new(id, None))
                    .collect(),
                timestamp: 1_700_000_000,
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
        backend
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: f.own_lid.user.as_str().into(),
                devices: [0u16, 2, 99]
                    .into_iter()
                    .map(|id| wacore::store::traits::DeviceInfo::new(id, None))
                    .collect(),
                timestamp: 1_700_000_000,
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();

        OwnDeviceRetryFixture::establish_session(
            &f.client,
            &own_hosted_pn_rx,
            &own_hosted_pn,
            &mut f.rng,
        )
        .await;
        OwnDeviceRetryFixture::establish_session(
            &f.client,
            &own_hosted_lid_rx,
            &own_hosted_lid,
            &mut f.rng,
        )
        .await;

        // @hosted PN own device retry normalizes destination_jid to bare PN user JID.
        let pn_msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hosted pn own device".into());
            proto
        };
        let pn_id = "OWN_DSM_HOSTED_PN";
        f.client
            .add_recent_message(&f.peer_pn, pn_id, &pn_msg, None)
            .await;
        let pn_reg = own_hosted_pn_rx
            .persistence_manager
            .get_device_snapshot()
            .registration_id;
        let (node_pn, receipt_pn) = OwnDeviceRetryFixture::build_dm_retry_receipt(
            &own_hosted_pn,
            Some(&peer_hosted_pn),
            pn_id,
            pn_reg,
        );
        let waiter_pn = f
            .client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", pn_id));
        f.client
            .handle_retry_receipt(&receipt_pn, &node_pn)
            .await
            .unwrap();
        let sent_pn = waiter_pn.await.unwrap();
        assert_eq!(sent_pn.attrs().required_jid("to").unwrap(), own_hosted_pn);
        let decoded_pn = OwnDeviceRetryFixture::decrypt_retry_payload(
            &own_hosted_pn_rx,
            &f.own_companion,
            sent_pn.get_optional_child("enc").unwrap(),
            &mut f.rng,
        )
        .await;
        let dsm_pn = decoded_pn
            .device_sent_message
            .as_option()
            .expect("hosted PN own-device retry must wrap in DeviceSentMessage");
        assert_eq!(
            dsm_pn.destination_jid.as_deref(),
            Some("15550000020@s.whatsapp.net")
        );
        assert_eq!(
            dsm_pn
                .message
                .as_option()
                .and_then(|m| m.conversation.as_deref()),
            Some("hosted pn own device")
        );

        // @hosted.lid own device retry normalizes destination_jid to bare LID user JID.
        let lid_msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hosted lid own device".into());
            proto
        };
        let lid_id = "OWN_DSM_HOSTED_LID";
        f.client
            .add_recent_message(&f.peer_lid, lid_id, &lid_msg, None)
            .await;
        let lid_reg = own_hosted_lid_rx
            .persistence_manager
            .get_device_snapshot()
            .registration_id;
        let (node_lid, receipt_lid) = OwnDeviceRetryFixture::build_dm_retry_receipt(
            &own_hosted_lid,
            Some(&peer_hosted_lid),
            lid_id,
            lid_reg,
        );
        let waiter_lid = f
            .client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", lid_id));
        f.client
            .handle_retry_receipt(&receipt_lid, &node_lid)
            .await
            .unwrap();
        let sent_lid = waiter_lid.await.unwrap();
        assert_eq!(sent_lid.attrs().required_jid("to").unwrap(), own_hosted_lid);
        let decoded_lid = OwnDeviceRetryFixture::decrypt_retry_payload(
            &own_hosted_lid_rx,
            &f.own_companion,
            sent_lid.get_optional_child("enc").unwrap(),
            &mut f.rng,
        )
        .await;
        let dsm_lid = decoded_lid
            .device_sent_message
            .as_option()
            .expect("hosted LID own-device retry must wrap in DeviceSentMessage");
        assert_eq!(
            dsm_lid.destination_jid.as_deref(),
            Some("200000000000020@lid")
        );
        assert_eq!(
            dsm_lid
                .message
                .as_option()
                .and_then(|m| m.conversation.as_deref()),
            Some("hosted lid own device")
        );
    }

    #[tokio::test]
    async fn own_device_retransmit_handles_lottie_pre_encoded_and_already_wrapped_dsm() {
        let mut f = OwnDeviceRetryFixture::new("own_dsm_variants").await;

        // Lottie sticker preserves `mediatype="sticker"` while wrapping into DSM wire bytes.
        let lottie = {
            let mut img = wa::Message::default();
            img.image_message = Some(Default::default()).into();
            let mut fp = wa::message::FutureProofMessage::default();
            fp.message = Some(img).into();
            let mut proto = wa::Message::default();
            proto.lottie_sticker_message = Some(fp).into();
            proto
        };
        let lottie_id = "OWN_DSM_RETRY_LOTTIE";
        let waiter_lottie = f
            .client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", lottie_id));
        f.client
            .retransmit_message(
                MessageRetransmission::new(
                    f.peer_pn.clone(),
                    f.own_phone.clone(),
                    lottie,
                    crate::MessageId::new(lottie_id).unwrap(),
                    1,
                )
                .with_recipient(f.peer_pn.clone()),
            )
            .await
            .unwrap();
        let sent_lottie = waiter_lottie.await.unwrap();
        assert_eq!(
            sent_lottie.attrs().required_string("type").unwrap(),
            "media"
        );
        let enc_lottie = sent_lottie.get_optional_child("enc").unwrap();
        assert_eq!(
            enc_lottie.attrs().required_string("mediatype").unwrap(),
            "sticker"
        );
        let decoded_lottie = OwnDeviceRetryFixture::decrypt_retry_payload(
            &f.own_primary,
            &f.own_companion,
            enc_lottie,
            &mut f.rng,
        )
        .await;
        let dsm_lottie = decoded_lottie
            .device_sent_message
            .as_option()
            .expect("lottie sticker retry must wrap in DeviceSentMessage");
        assert_eq!(
            dsm_lottie.destination_jid.as_deref(),
            Some("15550000020@s.whatsapp.net")
        );
        assert!(
            dsm_lottie
                .message
                .as_option()
                .is_some_and(|m| m.lottie_sticker_message.is_set())
        );

        // Already-wrapped DeviceSentMessage must NOT be double-wrapped.
        let already_dsm = {
            let mut inner = wa::Message::default();
            inner.conversation = Some("already wrapped dsm".into());
            let mut dsm = wa::message::DeviceSentMessage::default();
            dsm.destination_jid = Some(f.peer_pn.to_string());
            dsm.message = Some(inner).into();
            let mut proto = wa::Message::default();
            proto.device_sent_message = Some(dsm).into();
            proto
        };
        let already_wrapped_id = "OWN_DSM_RETRY_ALREADY_WRAPPED";
        let waiter_wrapped = f.client.wait_for_sent_node(
            crate::client::NodeFilter::tag("message").attr("id", already_wrapped_id),
        );
        f.client
            .retransmit_message(
                MessageRetransmission::new(
                    f.peer_pn.clone(),
                    f.own_phone.clone(),
                    already_dsm,
                    crate::MessageId::new(already_wrapped_id).unwrap(),
                    1,
                )
                .with_recipient(f.peer_pn.clone()),
            )
            .await
            .unwrap();
        let sent_wrapped = waiter_wrapped.await.unwrap();
        let decoded_wrapped = OwnDeviceRetryFixture::decrypt_retry_payload(
            &f.own_primary,
            &f.own_companion,
            sent_wrapped.get_optional_child("enc").unwrap(),
            &mut f.rng,
        )
        .await;
        let dsm_wrapped = decoded_wrapped
            .device_sent_message
            .as_option()
            .expect("already-wrapped retry keeps outer DeviceSentMessage");
        assert_eq!(
            dsm_wrapped.destination_jid.as_deref(),
            Some("15550000020@s.whatsapp.net")
        );
        let inner_wrapped = dsm_wrapped.message.as_option().unwrap();
        assert!(
            inner_wrapped.device_sent_message.is_unset(),
            "already-wrapped DeviceSentMessage must not be double-wrapped"
        );
        assert_eq!(
            inner_wrapped.conversation.as_deref(),
            Some("already wrapped dsm")
        );

        // `pre_encoded` Direct resend (as used by `resend_dm_to_uncovered_devices`) wraps raw
        // inner bytes into DeviceSentMessage.
        let pre_msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("phash uncovered own device".into());
            proto
        };
        let raw_bytes = Arc::new(waproto::codec::message_to_vec(&pre_msg));
        let pre_id = "OWN_DSM_RETRY_PRE_ENCODED";
        let waiter_pre = f
            .client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", pre_id));
        f.client
            .retransmit_message_prepared(PreparedRetransmission {
                scheduled: None,
                route: RetransmissionRoute::Direct,
                session_policy: RetrySessionPolicy::AllowPq,
                chat: f.peer_pn.clone(),
                wire_requester: f.own_comp_5.clone(),
                encryption_jid: f.own_comp_5.clone(),
                message: Arc::new(pre_msg),
                message_id: pre_id.to_owned(),
                retry_count: 1,
                recipient: Some(f.peer_pn.clone()),
                group_info: None,
                pre_encoded: Some(raw_bytes),
                audience_envelope: None,
            })
            .await
            .unwrap();
        let sent_pre = waiter_pre.await.unwrap();
        assert_eq!(sent_pre.attrs().required_jid("to").unwrap(), f.own_comp_5);
        assert_eq!(
            sent_pre.attrs().required_jid("recipient").unwrap(),
            f.peer_pn
        );
        let decoded_pre = OwnDeviceRetryFixture::decrypt_retry_payload(
            &f.own_companion_5,
            &f.own_companion,
            sent_pre.get_optional_child("enc").unwrap(),
            &mut f.rng,
        )
        .await;
        let dsm_pre = decoded_pre
            .device_sent_message
            .as_option()
            .expect("pre_encoded Direct resend to own device must wrap in DeviceSentMessage");
        assert_eq!(
            dsm_pre.destination_jid.as_deref(),
            Some("15550000020@s.whatsapp.net")
        );
        assert_eq!(
            dsm_pre
                .message
                .as_option()
                .and_then(|m| m.conversation.as_deref()),
            Some("phash uncovered own device")
        );
    }

    #[tokio::test]
    async fn own_device_group_retry_wraps_dsm_with_group_destination() {
        let mut f = OwnDeviceRetryFixture::new("own_dsm_group").await;
        let group_jid: Jid = "120363021033254949@g.us".parse().unwrap();
        seed_roster_cache(&f, &group_jid, vec![f.own_phone.to_non_ad()]).await;
        let group_msg = {
            let mut proto = wa::Message::default();
            proto.image_message = Some({
                let mut proto = wa::message::ImageMessage::default();
                proto.caption = Some("group retry own device".into());
                proto
            })
            .into();
            let mut ctx = wa::MessageContextInfo::default();
            ctx.message_secret = Some(vec![0x33; 32]);
            proto.message_context_info = waproto::protobuf::MessageField::some(ctx);
            proto
        };
        // Mirror the hot/cache path: canonical bytes of the same message.
        let pre_encoded = Arc::new(waproto::codec::message_to_vec(&group_msg));
        let group_retry_id = "OWN_DSM_RETRY_GROUP";
        let waiter = f.client.wait_for_sent_node(
            crate::client::NodeFilter::tag("message").attr("id", group_retry_id),
        );
        f.client
            .retransmit_message_prepared(PreparedRetransmission {
                scheduled: None,
                route: RetransmissionRoute::Group,
                session_policy: RetrySessionPolicy::Classic,
                chat: group_jid.clone(),
                wire_requester: f.own_phone.clone(),
                encryption_jid: f.own_phone.clone(),
                message: Arc::new(group_msg),
                message_id: group_retry_id.to_owned(),
                retry_count: 1,
                recipient: None,
                group_info: None,
                pre_encoded: Some(pre_encoded),
                audience_envelope: None,
            })
            .await
            .unwrap();
        let sent = waiter.await.unwrap();
        assert_eq!(sent.attrs().required_jid("to").unwrap(), group_jid);
        assert_eq!(
            sent.attrs().required_jid("participant").unwrap(),
            f.own_phone
        );
        assert_eq!(sent.attrs().required_string("type").unwrap(), "media");
        let decoded = OwnDeviceRetryFixture::decrypt_retry_payload(
            &f.own_primary,
            &f.own_companion,
            sent.get_optional_child("enc").unwrap(),
            &mut f.rng,
        )
        .await;
        assert_eq!(
            sent.get_optional_child("enc")
                .unwrap()
                .attrs()
                .required_string("count")
                .unwrap(),
            "1"
        );
        assert_eq!(
            sent.get_optional_child("enc")
                .unwrap()
                .attrs()
                .required_string("mediatype")
                .unwrap(),
            "image"
        );
        assert_eq!(
            decoded
                .message_context_info
                .as_option()
                .and_then(|c| c.message_secret.as_deref()),
            Some([0x33u8; 32].as_slice()),
            "message_context_info must be hoisted onto the DSM wrapper"
        );
        let dsm = decoded
            .device_sent_message
            .as_option()
            .expect("group retry to own device must wrap in DeviceSentMessage");
        assert_eq!(
            dsm.destination_jid.as_deref(),
            Some("120363021033254949@g.us")
        );
        let inner = dsm.message.as_option().expect("inner DSM message");
        assert!(inner.message_context_info.is_unset());
        assert!(inner.device_sent_message.is_unset());
        assert_eq!(
            inner
                .image_message
                .as_option()
                .and_then(|i| i.caption.as_deref()),
            Some("group retry own device")
        );

        // An already-wrapped message must not gain a second wrapper.
        let already_wrapped = wacore::messages::wrap_device_sent(
            {
                let mut proto = wa::Message::default();
                proto.conversation = Some("already wrapped".into());
                proto
            },
            group_jid.to_string(),
        );
        let second_id = "OWN_DSM_RETRY_GROUP_WRAP2";
        let waiter = f
            .client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", second_id));
        f.client
            .retransmit_message_prepared(PreparedRetransmission {
                scheduled: None,
                route: RetransmissionRoute::Group,
                session_policy: RetrySessionPolicy::Classic,
                chat: group_jid.clone(),
                wire_requester: f.own_phone.clone(),
                encryption_jid: f.own_phone.clone(),
                message: Arc::new(already_wrapped),
                message_id: second_id.to_owned(),
                retry_count: 1,
                recipient: None,
                group_info: None,
                pre_encoded: None,
                audience_envelope: None,
            })
            .await
            .unwrap();
        let sent = waiter.await.unwrap();
        let decoded = OwnDeviceRetryFixture::decrypt_retry_payload(
            &f.own_primary,
            &f.own_companion,
            sent.get_optional_child("enc").unwrap(),
            &mut f.rng,
        )
        .await;
        let dsm = decoded
            .device_sent_message
            .as_option()
            .expect("pre-wrapped group retry keeps its wrapper");
        assert_eq!(
            dsm.destination_jid.as_deref(),
            Some("120363021033254949@g.us")
        );
        let inner = dsm.message.as_option().expect("inner DSM message");
        assert!(
            inner.device_sent_message.is_unset(),
            "group retry must not double-wrap"
        );
        assert_eq!(inner.conversation.as_deref(), Some("already wrapped"));
    }

    #[tokio::test]
    async fn external_group_retry_stays_unwrapped() {
        let mut f = OwnDeviceRetryFixture::new("ext_dsm_group").await;
        let group_jid: Jid = "120363021033254949@g.us".parse().unwrap();
        seed_roster_cache(&f, &group_jid, vec![f.peer_pn.to_non_ad()]).await;
        let group_msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("group retry external".into());
            let mut ctx = wa::MessageContextInfo::default();
            ctx.message_secret = Some(vec![0x35; 32]);
            proto.message_context_info = waproto::protobuf::MessageField::some(ctx);
            proto
        };
        let group_retry_id = "EXT_DSM_RETRY_GROUP";
        bind_peer(&f, &group_jid, group_retry_id, &group_msg).await;
        let waiter = f.client.wait_for_sent_node(
            crate::client::NodeFilter::tag("message").attr("id", group_retry_id),
        );
        f.client
            .retransmit_message_prepared(PreparedRetransmission {
                scheduled: None,
                route: RetransmissionRoute::Group,
                session_policy: RetrySessionPolicy::Classic,
                chat: group_jid.clone(),
                wire_requester: f.peer_pn.clone(),
                encryption_jid: f.peer_pn.clone(),
                message: Arc::new(group_msg),
                message_id: group_retry_id.to_owned(),
                retry_count: 1,
                recipient: None,
                group_info: None,
                pre_encoded: None,
                audience_envelope: None,
            })
            .await
            .unwrap();
        let sent = waiter.await.unwrap();
        assert_eq!(sent.attrs().required_jid("to").unwrap(), group_jid);
        assert_eq!(sent.attrs().required_jid("participant").unwrap(), f.peer_pn);
        assert_eq!(
            sent.get_optional_child("enc")
                .unwrap()
                .attrs()
                .required_string("count")
                .unwrap(),
            "1"
        );
        let decoded = OwnDeviceRetryFixture::decrypt_retry_payload(
            &f.peer_receiver,
            &f.own_companion,
            sent.get_optional_child("enc").unwrap(),
            &mut f.rng,
        )
        .await;
        assert!(decoded.device_sent_message.is_unset());
        assert_eq!(
            decoded
                .message_context_info
                .as_option()
                .and_then(|c| c.message_secret.as_deref()),
            Some([0x35u8; 32].as_slice())
        );
        assert_eq!(
            decoded.conversation.as_deref(),
            Some("group retry external")
        );
    }

    #[tokio::test]
    async fn external_group_retry_without_bound_evidence_is_denied() {
        let f = OwnDeviceRetryFixture::new("ext_unbound_group").await;
        let group_jid: Jid = "120363021033254949@g.us".parse().unwrap();
        seed_roster_cache(&f, &group_jid, vec![f.peer_pn.to_non_ad()]).await;
        let group_msg = wa::Message::text("group retry unbound");
        let result = f
            .client
            .retransmit_message_prepared(PreparedRetransmission {
                scheduled: None,
                route: RetransmissionRoute::Group,
                session_policy: RetrySessionPolicy::Classic,
                chat: group_jid.clone(),
                wire_requester: f.peer_pn.clone(),
                encryption_jid: f.peer_pn.clone(),
                message: Arc::new(group_msg),
                message_id: "EXT_UNBOUND_GROUP".to_owned(),
                retry_count: 1,
                recipient: None,
                group_info: None,
                pre_encoded: None,
                audience_envelope: None,
            })
            .await;
        let error = result.expect_err("no bound evidence must fail closed");
        assert!(
            error.to_string().contains("not a verified recipient"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn external_group_retry_after_leaving_group_is_denied() {
        let f = OwnDeviceRetryFixture::new("ext_revoked_group").await;
        let group_jid: Jid = "120363021033254949@g.us".parse().unwrap();
        seed_roster_cache(&f, &group_jid, vec![Jid::pn("15550000099")]).await;
        let group_msg = wa::Message::text("group retry revoked");
        let message_id = "EXT_REVOKED_GROUP";
        // The requesting device was admitted when the message was sent.
        bind_peer(&f, &group_jid, message_id, &group_msg).await;
        // The current roster no longer contains that user.
        let result = f
            .client
            .retransmit_message_prepared(PreparedRetransmission {
                scheduled: None,
                route: RetransmissionRoute::Group,
                session_policy: RetrySessionPolicy::Classic,
                chat: group_jid.clone(),
                wire_requester: f.peer_pn.clone(),
                encryption_jid: f.peer_pn.clone(),
                message: Arc::new(group_msg),
                message_id: message_id.to_owned(),
                retry_count: 1,
                recipient: None,
                group_info: None,
                audience_envelope: None,
                pre_encoded: None,
            })
            .await;
        let error = result.expect_err("original admission alone must not survive leaving");
        assert!(
            error.to_string().contains("not a verified recipient"),
            "{error}"
        );
    }

    fn synthetic_group_roster_error_response(id: &str) -> Node {
        use wacore_binary::builder::NodeBuilder;

        NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", id)
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "synthetic roster failure")
                .attr("type", "cancel")
                .build()])
            .build()
    }

    async fn answer_group_roster_query(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        from_index: usize,
        build: impl FnOnce(&str) -> Node,
    ) {
        let id = crate::test_utils::pending_group_query(transport, from_index).await;
        crate::test_utils::answer_iq(client, &id, &build(&id)).await;
    }

    async fn count_group_queries(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        from_index: usize,
    ) -> usize {
        let mut count = 0;
        let mut index = from_index;
        while index < transport.sent_count() {
            let sent = crate::test_utils::decode_sent_iq(transport, index).await;
            let node = sent.get();
            if node.tag == "iq" && node.attrs().optional_string("xmlns").as_deref() == Some("w:g2")
            {
                count += 1;
            }
            index += 1;
        }
        count
    }

    fn install_capturing_roster_socket(
        f: &OwnDeviceRetryFixture,
    ) -> Arc<crate::transport::mock::CapturingMockTransport> {
        let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
        crate::test_utils::install_iq_test_socket(&f.client, Arc::clone(&transport));
        transport
    }

    async fn seed_roster_cache(f: &OwnDeviceRetryFixture, group_jid: &Jid, participants: Vec<Jid>) {
        f.client
            .get_group_cache()
            .insert(
                group_jid.clone(),
                Arc::new(wacore::client::context::GroupRoutingInfo::new(
                    participants,
                    wacore::types::message::AddressingMode::Pn,
                )),
            )
            .await;
    }

    async fn bind_peer(f: &OwnDeviceRetryFixture, group: &Jid, id: &str, message: &wa::Message) {
        assert!(
            f.client
                .store_group_audience_record(
                    group,
                    id,
                    &waproto::codec::message_to_vec(message),
                    std::slice::from_ref(&f.peer_pn)
                )
                .await
        );
    }

    fn peer_request(
        f: &OwnDeviceRetryFixture,
        group: &Jid,
        message: wa::Message,
        id: &str,
    ) -> MessageRetransmission {
        MessageRetransmission::new(
            group.clone(),
            f.peer_pn.clone(),
            message,
            crate::MessageId::new(id).unwrap(),
            1,
        )
    }

    #[tokio::test]
    async fn own_retry_distinguishes_routing_timeout_from_absence() {
        let f = OwnDeviceRetryFixture::new("own_routing_timeout").await;
        let transport = install_capturing_roster_socket(&f);
        let chat: Jid = "120363021033254949@g.us".parse().unwrap();
        let request = |id: &str| PreparedRetransmission {
            scheduled: None,
            route: RetransmissionRoute::Group,
            session_policy: RetrySessionPolicy::Classic,
            chat: chat.clone(),
            wire_requester: f.own_phone.clone(),
            encryption_jid: f.own_phone.clone(),
            message: Arc::new(hello()),
            message_id: id.to_owned(),
            retry_count: 1,
            recipient: None,
            group_info: None,
            audience_envelope: None,
            pre_encoded: None,
        };
        let guard = f.client.lock_group_metadata(&chat).await;
        tokio::time::pause();
        let result = f
            .client
            .retransmit_message_prepared(request("ROUTING-TIMEOUT"))
            .await;
        tokio::time::resume();
        drop(guard);
        assert_retry_prepare_error(&result.unwrap_err(), "addressing metadata unavailable");
        assert_eq!(transport.sent_count(), 0);
        f.client
            .retransmit_message_prepared(request("ROUTING-ABSENT"))
            .await
            .unwrap();
        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(
            sent.get()
                .attrs()
                .required_string("addressing_mode")
                .unwrap(),
            "pn"
        );
    }

    async fn rebind_retry_peer(f: &OwnDeviceRetryFixture) {
        let replacement = Jid::lid("200000000000077");
        f.client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                replacement.user.to_string(),
                f.peer_pn.user.to_string(),
                1_700_000_001,
                crate::lid_pn_cache::LearningSource::Usync,
            ))
            .await;
        assert_eq!(
            f.client.resolve_encryption_jid(&f.peer_pn).await,
            replacement
        );
    }

    async fn fill_retry_queue(
        socket: &crate::socket::NoiseSocket,
        transport: &crate::transport::mock::CapturingMockTransport,
    ) {
        drop(socket.enqueue_send(bytes::Bytes::new()).await.unwrap());
        while transport.sends_started() == 0 {
            tokio::task::yield_now().await;
        }
        for _ in 0..8 {
            drop(socket.enqueue_send(bytes::Bytes::new()).await.unwrap());
        }
    }

    #[tokio::test]
    async fn group_retry_holds_membership_until_queue_admission_only() {
        for (full, rebind) in [(true, false), (false, false), (true, true)] {
            let f = OwnDeviceRetryFixture::new("retry_queue").await;
            let transport = install_capturing_roster_socket(&f);
            let group: Jid = "120363021033254949@g.us".parse().unwrap();
            let id = "GROUP-RETRY-ADMISSION";
            if rebind {
                f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
                crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
            }
            seed_roster_cache(&f, &group, vec![f.peer_pn.clone()]).await;
            bind_peer(&f, &group, id, &hello()).await;
            let blocked = transport.hold_sends().await;
            let socket = f.client.get_noise_socket().unwrap();
            if full {
                fill_retry_queue(&socket, &transport).await;
            }
            let marshaled = f
                .client
                .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id));
            let request = peer_request(&f, &group, hello(), id);
            let client = f.client.clone();
            let task = tokio::spawn(async move { client.retransmit_message(request).await });
            tokio::time::timeout(std::time::Duration::from_secs(5), marshaled)
                .await
                .unwrap()
                .unwrap();
            assert!(!task.is_finished());
            assert_eq!(
                f.client.try_group_distribution_lock(&group).await.is_none(),
                full
            );
            if rebind {
                tokio::time::timeout(std::time::Duration::from_secs(5), rebind_retry_peer(&f))
                    .await
                    .unwrap();
                drop(blocked);
                assert_retry_prepare_error(
                    &task.await.unwrap().unwrap_err(),
                    "not a verified recipient",
                );
                socket.encrypt_and_send(bytes::Bytes::new()).await.unwrap();
                assert_eq!(transport.sent_count(), 10);
            } else if full {
                tokio::time::pause();
                tokio::time::advance(
                    crate::send::OWNED_MARKING_WAIT + std::time::Duration::from_secs(1),
                )
                .await;
                assert_retry_prepare_error(
                    &task.await.unwrap().unwrap_err(),
                    "timed out waiting to enqueue",
                );
                tokio::time::resume();
                assert!(f.client.try_group_distribution_lock(&group).await.is_some());
                drop(blocked);
                socket.encrypt_and_send(bytes::Bytes::new()).await.unwrap();
                assert_eq!(
                    transport.sent_count(),
                    10,
                    "only fillers and the final barrier reached the wire"
                );
            } else {
                let cache = f.client.get_group_cache();
                let roster = Arc::downgrade(&cache.get(&group).await.unwrap());
                cache.try_invalidate(&group).await.unwrap();
                assert!(
                    roster.upgrade().is_none(),
                    "transport retained the admitted roster"
                );
                drop(blocked);
                task.await.unwrap().unwrap();
                assert_eq!(transport.sent_count(), 1);
            }
        }
    }

    #[tokio::test]
    async fn group_retry_rejects_eviction_during_marshalling_without_a_queue_wait() {
        use futures::FutureExt as _;
        use std::task::{Context, Wake, Waker};
        struct Evict(Arc<Client>, Jid);
        impl Wake for Evict {
            fn wake(self: Arc<Self>) {
                self.0
                    .get_group_cache()
                    .try_invalidate(&self.1)
                    .now_or_never()
                    .unwrap()
                    .unwrap();
            }
        }

        let f = OwnDeviceRetryFixture::new("retry_immediate").await;
        let transport = install_capturing_roster_socket(&f);
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let id = "RETRY-IMMEDIATE";
        seed_roster_cache(&f, &group, vec![f.peer_pn.clone()]).await;
        bind_peer(&f, &group, id, &hello()).await;
        // The sent-node observer runs synchronously before the queue poll.
        let mut waiter = f
            .client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id));
        let waker = Waker::from(Arc::new(Evict(f.client.clone(), group.clone())));
        assert!(
            Future::poll(
                std::pin::Pin::new(&mut waiter),
                &mut Context::from_waker(&waker)
            )
            .is_pending()
        );
        let result = f
            .client
            .retransmit_message(peer_request(&f, &group, hello(), id))
            .await;
        assert!(waiter.try_recv().unwrap().is_some());
        assert!(f.client.get_group_cache().get(&group).await.is_none());
        assert_eq!(transport.sent_count(), 0);
        assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
    }

    #[tokio::test]
    async fn group_retry_rechecks_eviction_after_queue_capacity_wait() {
        for (alias, evict) in [(false, true), (true, true), (false, false), (true, false)] {
            let f = OwnDeviceRetryFixture::new("retry_capacity").await;
            let transport = install_capturing_roster_socket(&f);
            let group: Jid = "120363021033254949@g.us".parse().unwrap();
            let id = "GROUP-RETRY-CAPACITY";
            if alias {
                f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
                crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
            }
            seed_roster_cache(&f, &group, vec![f.peer_pn.clone()]).await;
            bind_peer(&f, &group, id, &hello()).await;
            let blocked = transport.hold_sends().await;
            let socket = f.client.get_noise_socket().unwrap();
            fill_retry_queue(&socket, &transport).await;
            let marshaled = f
                .client
                .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id));
            let request = peer_request(&f, &group, hello(), id);
            let client = f.client.clone();
            let task = tokio::spawn(async move { client.retransmit_message(request).await });
            tokio::time::timeout(std::time::Duration::from_secs(5), marshaled)
                .await
                .unwrap()
                .unwrap();
            assert!(!task.is_finished());
            assert!(f.client.try_group_distribution_lock(&group).await.is_none());
            if evict {
                // CLOCK gives the recently read roster a second chance.
                for n in 0..2 * f.client.cache_config.group_cache.capacity {
                    let other: Jid = format!("1203630000001{n:05}@g.us").parse().unwrap();
                    seed_roster_cache(&f, &other, vec![f.peer_pn.clone()]).await;
                }
                assert!(f.client.get_group_cache().get(&group).await.is_none());
            }
            drop(blocked);
            let result = task.await.unwrap();
            socket.encrypt_and_send(bytes::Bytes::new()).await.unwrap();
            if evict {
                assert_eq!(
                    transport.sent_count(),
                    10,
                    "only fillers and the barrier may reach the wire"
                );
                assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
            } else {
                result.unwrap();
                assert_eq!(transport.sent_count(), 11);
            }
            assert!(f.client.try_group_distribution_lock(&group).await.is_some());
        }
    }

    #[tokio::test]
    async fn explicit_retry_refresh_uses_fresh_addressing_only_for_own_device_on_write_failure() {
        use std::sync::atomic::AtomicBool;

        for own in [false, true] {
            let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
            probe.fail_before_method =
                Some(("put_group_metadata", Arc::new(AtomicBool::new(true))));
            let sender = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
            let f = OwnDeviceRetryFixture::with_sender("fresh_addressing", sender).await;
            let transport = install_capturing_roster_socket(&f);
            let group: Jid = "120363021033254949@g.us".parse().unwrap();
            let id = "RETRY-FRESH-ADDRESSING";
            let requester = if own {
                f.own_phone.clone()
            } else {
                f.peer_pn.clone()
            };
            bind_peer(&f, &group, id, &hello()).await;
            let request = MessageRetransmission::new(
                group.clone(),
                requester.clone(),
                hello(),
                crate::MessageId::new(id).unwrap(),
                1,
            )
            .with_group_metadata_freshness(crate::cache::Freshness::Refresh);
            let (result, ()) = tokio::join!(
                f.client.retransmit_message(request),
                answer_group_roster_query(&f.client, &transport, 0, |iq_id| {
                    let participant = if own { &f.own_lid_primary } else { &requester };
                    let mut reply = crate::test_utils::routing_full_result(
                        iq_id,
                        &group,
                        std::slice::from_ref(participant),
                    );
                    if own {
                        let Some(NodeContent::Nodes(children)) = &mut reply.content else {
                            unreachable!()
                        };
                        children[0].attrs.insert("addressing_mode", "lid");
                    }
                    reply
                })
            );
            assert!(f.client.groups().routing_snapshot(&group).await.is_none());
            assert_eq!(count_group_queries(&transport, 0).await, 1);
            if own {
                result.unwrap();
                let sent = crate::test_utils::decode_sent_iq(&transport, 1).await;
                assert_eq!(
                    sent.get()
                        .attrs()
                        .required_string("addressing_mode")
                        .unwrap(),
                    "lid"
                );
                assert_eq!(transport.sent_count(), 2);
            } else {
                assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
                assert_eq!(transport.sent_count(), 1);
            }
        }
    }

    #[tokio::test]
    async fn explicit_retry_refresh_rejects_conflicting_phone_pairs_before_learning() {
        check_conflicting_pairs(true).await;
        check_conflicting_pairs(false).await;
    }

    async fn check_conflicting_pairs(require_phone: bool) {
        let f = OwnDeviceRetryFixture::new("retry_conflicting_alias").await;
        let transport = install_capturing_roster_socket(&f);
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let groups = f.client.groups();
        for (index, (lid, pn)) in [
            (f.peer_lid.clone(), Jid::pn("1555000999")),
            (Jid::lid("200000000000044"), f.peer_pn.clone()),
            (f.peer_lid.clone(), Jid::pn("1555000999")),
        ]
        .into_iter()
        .enumerate()
        {
            let departed = Jid::pn("1555000777");
            if index == 2 {
                let old = Arc::new(wacore::client::context::GroupRoutingInfo::new(
                    vec![departed.clone()],
                    wacore::types::message::AddressingMode::Pn,
                ));
                assert!(
                    f.client
                        .lock_group_metadata(&group)
                        .await
                        .publish(old)
                        .await
                );
                assert!(groups.retry_roster(&group).await.is_some());
            }
            let (result, ()) = tokio::join!(
                groups.refresh_retry_routing(&group, require_phone.then_some(&f.peer_pn)),
                answer_group_roster_query(&f.client, &transport, index, |id| {
                    let participant = |lid: &Jid, pn: &Jid| {
                        NodeBuilder::new("participant")
                            .attr("jid", lid)
                            .attr("phone_number", pn)
                            .build()
                    };
                    NodeBuilder::new("iq")
                        .attr("type", "result")
                        .attr("id", id)
                        .attr("from", &group)
                        .children([NodeBuilder::new("group")
                            .attr("id", group.to_string())
                            .attr("subject", "Synthetic group")
                            .attr("addressing_mode", "lid")
                            .children([
                                participant(&lid, &pn),
                                participant(&f.peer_lid, &f.peer_pn),
                            ])
                            .build()])
                        .build()
                })
            );
            assert!(result.is_err());
            assert_eq!(f.client.resolve_encryption_jid(&f.peer_pn).await, f.peer_pn);
            assert!(groups.routing_snapshot(&group).await.is_none());
            assert!(groups.retry_roster(&group).await.is_none());
            if index == 2 {
                let stale = wacore::client::context::GroupRoutingInfo::new(
                    vec![departed.clone()],
                    wacore::types::message::AddressingMode::Pn,
                );
                assert!(
                    !groups
                        .retry_membership_agrees(&group, &stale, &departed)
                        .await
                );
            }
        }
    }

    #[tokio::test]
    async fn retry_refresh_never_inherits_a_phone_assigned_to_another_member() {
        let f = OwnDeviceRetryFixture::new("wire_phone_owner").await;
        let socket = install_capturing_roster_socket(&f);
        let group: Jid = "120363000000000287@g.us".parse().unwrap();
        let old = Jid::lid("200000000000099");
        let new = Jid::lid("200000000000044");
        let phone = Jid::pn("1555000999");
        f.add_lid_pn_mapping(&old, &phone).await;
        let groups = f.client.groups();
        let (result, ()) = tokio::join!(
            groups.refresh_retry_routing(&group, Some(&f.peer_pn)),
            answer_group_roster_query(&f.client, &socket, 0, |id| {
                NodeBuilder::new("iq")
                    .attr("id", id)
                    .attr("type", "result")
                    .attr("from", &group)
                    .children([NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("subject", "Synthetic group")
                        .attr("addressing_mode", "lid")
                        .children([
                            NodeBuilder::new("participant")
                                .attr("jid", &f.peer_lid)
                                .attr("phone_number", &f.peer_pn)
                                .build(),
                            NodeBuilder::new("participant")
                                .attr("jid", &new)
                                .attr("phone_number", &phone)
                                .build(),
                            NodeBuilder::new("participant").attr("jid", &old).build(),
                        ])
                        .build()])
                    .build()
            })
        );
        let info = result.unwrap();
        assert_eq!(info.phone_jid_for_lid_user(&old.user), None);
        assert_eq!(info.phone_jid_for_lid_user(&new.user), Some(&phone));
        assert_eq!(info.lid_user_for_phone_user(&phone.user), Some(&new.user));
    }

    #[tokio::test]
    async fn retry_refresh_enriches_other_members_without_filling_the_requester() {
        let f = OwnDeviceRetryFixture::new("retry_other_mapping").await;
        let socket = install_capturing_roster_socket(&f);
        let group: Jid = "120363000000000284@g.us".parse().unwrap();
        let other = Jid::lid("200000000000044");
        let phone = Jid::pn("1555000999");
        f.add_lid_pn_mapping(&other, &phone).await;
        f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
        let groups = f.client.groups();
        let (result, ()) = tokio::join!(
            groups.refresh_retry_routing(&group, Some(&f.peer_pn)),
            answer_group_roster_query(&f.client, &socket, 0, |id| {
                let mut reply = crate::test_utils::routing_full_result(
                    id,
                    &group,
                    &[other.clone(), f.peer_lid.clone()],
                );
                let Some(NodeContent::Nodes(children)) = &mut reply.content else {
                    unreachable!()
                };
                children[0].attrs.insert("addressing_mode", "lid");
                reply
            })
        );
        assert!(result.is_err());
        let info = groups.routing_snapshot(&group).await.unwrap();
        assert_eq!(info.phone_jid_for_lid_user(&other.user), Some(&phone));
        assert_eq!(info.phone_jid_for_lid_user(&f.peer_lid.user), None);
        let bytes = f
            .client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .unwrap();
        let saved: wacore::client::context::GroupRoutingInfo =
            serde_json::from_slice(&bytes).unwrap();
        assert!(info.same_roster(&saved));
    }

    #[tokio::test]
    async fn explicit_retry_refresh_can_verify_a_missing_pn_to_lid_mapping() {
        for (valid, with_phone, stale) in [
            (true, true, false),
            (false, true, false),
            (true, false, false),
            (true, true, true),
            (false, true, true),
            (true, false, true),
        ] {
            let f = OwnDeviceRetryFixture::new("retry_unknown_lid").await;
            let transport = install_capturing_roster_socket(&f);
            let group: Jid = "120363021033254949@g.us".parse().unwrap();
            let id = "RETRY-LID-ONLY";
            let peer = if valid {
                f.peer_lid.clone()
            } else {
                Jid::lid("200000000000044")
            };
            assert!(
                f.client
                    .store_group_audience_record(
                        &group,
                        id,
                        &waproto::codec::message_to_vec(&hello()),
                        std::slice::from_ref(&f.peer_lid)
                    )
                    .await
            );
            assert_eq!(f.client.resolve_encryption_jid(&f.peer_pn).await, f.peer_pn);
            if stale {
                rebind_retry_peer(&f).await;
            }
            seed_roster_cache(&f, &group, vec![Jid::pn("1555000999")]).await;
            crate::test_utils::seed_peer_session(&f.client, &peer).await;
            let request = peer_request(&f, &group, hello(), id)
                .with_group_metadata_freshness(crate::cache::Freshness::Refresh);
            let client = f.client.clone();
            let task = tokio::spawn(async move { client.retransmit_message(request).await });
            answer_group_roster_query(&f.client, &transport, 0, |iq_id| {
                let mut participant = NodeBuilder::new("participant").attr("jid", &peer);
                if with_phone {
                    participant = participant.attr("phone_number", &f.peer_pn);
                }
                NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", iq_id)
                    .attr("from", &group)
                    .children([NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("subject", "Synthetic group")
                        .attr("addressing_mode", "lid")
                        .children([participant.build()])
                        .build()])
                    .build()
            })
            .await;
            let result = tokio::time::timeout(std::time::Duration::from_secs(5), task)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                f.client
                    .groups()
                    .routing_snapshot(&group)
                    .await
                    .unwrap()
                    .participants,
                vec![peer.clone()]
            );
            if valid && with_phone {
                result.unwrap();
                assert_eq!(transport.sent_count(), 2);
                assert_eq!(
                    f.client.resolve_encryption_jid(&f.peer_pn).await,
                    f.peer_lid
                );
            } else {
                assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
                assert_eq!(transport.sent_count(), 1);
            }
        }
    }

    #[tokio::test]
    async fn cancelled_phone_change_does_not_restore_the_previous_number() {
        check_cancelled_phone_change(true).await;
        check_cancelled_phone_change(false).await;
    }

    async fn check_cancelled_phone_change(warm: bool) {
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let (entered, reading) = async_channel::bounded(1);
        let (_release, paused) = async_channel::bounded(1);
        probe.gate_method = "get_lid_mapping";
        probe.gate_once = true;
        probe.entered = Some(entered);
        probe.gate = Some(paused);
        let sender = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&sender).await;
        let f = OwnDeviceRetryFixture::with_sender("changed_number", sender).await;
        let socket = install_capturing_roster_socket(&f);
        let group: Jid = "120363000000000294@g.us".parse().unwrap();
        let other = Jid::lid("200000000000045");
        let members = [f.peer_lid.clone(), other.clone()];
        if warm {
            f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
        } else {
            f.client
                .persistence_manager
                .backend()
                .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
                    lid: f.peer_lid.user.to_string(),
                    phone_number: f.peer_pn.user.to_string(),
                    created_at: 1,
                    updated_at: 1,
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
        }
        crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
        let old = wacore::client::context::GroupRoutingInfo::with_lid_to_pn_map(
            members.to_vec(),
            wacore::types::message::AddressingMode::Lid,
            if warm {
                std::collections::HashMap::from([(f.peer_lid.user.clone(), f.peer_pn.clone())])
            } else {
                std::collections::HashMap::new()
            },
        );
        assert!(
            f.client
                .lock_group_metadata(&group)
                .await
                .publish(Arc::new(old))
                .await
        );
        let query = tokio::spawn({
            let client = f.client.clone();
            let group = group.clone();
            async move { client.groups().refresh_retry_routing(&group, None).await }
        });
        answer_group_roster_query(&f.client, &socket, 0, |id| {
            lid_routing_reply(
                id,
                &group,
                &members,
                &[(&f.peer_lid, &Jid::pn("1555000998"))],
            )
        })
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), reading.recv())
            .await
            .unwrap()
            .unwrap();
        query.abort();
        assert!(query.await.unwrap_err().is_cancelled());
        if !warm {
            assert!(
                f.client
                    .get_lid_pn_entry_by_user(&f.peer_lid.user, true)
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        let groups = f.client.groups();
        let (result, ()) = tokio::join!(
            groups.refresh_retry_routing(&group, None),
            answer_group_roster_query(&f.client, &socket, 1, |id| lid_routing_reply(
                id,
                &group,
                &members,
                &[]
            ))
        );
        result.unwrap();
        let id = "OLD-PHONE";
        bind_peer(&f, &group, id, &hello()).await;
        let result = f
            .client
            .retransmit_message(peer_request(&f, &group, hello(), id))
            .await;
        assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
        assert_eq!(socket.sent_count(), 2);
    }

    fn lid_routing_reply(id: &str, group: &Jid, members: &[Jid], pairs: &[(&Jid, &Jid)]) -> Node {
        let participants = members.iter().map(|member| {
            let node = NodeBuilder::new("participant").attr("jid", member);
            match pairs.iter().find(|(lid, _)| *lid == member) {
                Some((_, phone)) => node.attr("phone_number", *phone).build(),
                None => node.build(),
            }
        });
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("from", group)
            .attr("id", id)
            .children([NodeBuilder::new("group")
                .attr("id", group.to_string())
                .attr("subject", "Synthetic group")
                .attr("addressing_mode", "lid")
                .children(participants)
                .build()])
            .build()
    }

    #[tokio::test]
    async fn unrelated_durable_patch_preserves_the_verified_retry_pair() {
        check_unrelated_alias_update(true).await;
    }

    #[tokio::test]
    async fn unrelated_private_number_preserves_the_verified_retry_pair() {
        check_unrelated_alias_update(false).await;
    }

    async fn check_unrelated_alias_update(patch: bool) {
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        probe.noop_group_metadata_put = !patch;
        let backend = Arc::new(probe);
        let sender = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let f = OwnDeviceRetryFixture::with_sender("unrelated_alias", sender).await;
        let transport = install_capturing_roster_socket(&f);
        let group: Jid = "120363000000000295@g.us".parse().unwrap();
        let other = Jid::lid("200000000000044");
        let members = vec![other.clone(), f.peer_lid.clone()];
        f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
        crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
        let old = wacore::client::context::GroupRoutingInfo::with_lid_to_pn_map(
            members.clone(),
            wacore::types::message::AddressingMode::Lid,
            std::collections::HashMap::from([
                (f.peer_lid.user.clone(), f.peer_pn.clone()),
                (other.user.clone(), Jid::pn("1555000999")),
            ]),
        );
        assert!(
            f.client
                .lock_group_metadata(&group)
                .await
                .publish(Arc::new(old))
                .await
        );
        let (peer, socket) = crate::test_utils::create_iq_test_client_with_backend(backend).await;
        if patch {
            let metadata = peer.lock_group_membership_change(&group, None, true).await;
            let mut loaded = metadata.current_or_persisted().await.unwrap().unwrap();
            loaded
                .info_mut()
                .remove_participants(&[other.user.as_str()]);
            metadata.publish_patch_scoped(loaded, None).await.unwrap();
        } else {
            let groups = peer.groups();
            let (reply, ()) = tokio::join!(
                groups.refresh_retry_routing(&group, None),
                answer_group_roster_query(&peer, &socket, 0, |id| lid_routing_reply(
                    id,
                    &group,
                    &members,
                    &[(&f.peer_lid, &f.peer_pn)]
                ))
            );
            assert!(reply.unwrap().phone_jid_for_lid_user(&other.user).is_none());
        }
        for automatic in [false, true] {
            let id = if automatic {
                "PAIR-AUTO"
            } else {
                "PAIR-PUBLIC"
            };
            bind_peer(&f, &group, id, &hello()).await;
            if automatic {
                drive_retry(&f.client, &group, Some(&f.peer_pn), id, "1", false, [])
                    .await
                    .unwrap();
            } else {
                f.client
                    .retransmit_message(peer_request(&f, &group, hello(), id))
                    .await
                    .unwrap();
            }
        }
        assert_eq!(transport.sent_count(), 2);
        assert_eq!(count_group_queries(&transport, 0).await, 0);
    }

    #[tokio::test]
    async fn conflicting_recovery_quarantines_a_warm_roster() {
        let f = OwnDeviceRetryFixture::new("warm_conflict").await;
        let socket = install_capturing_roster_socket(&f);
        let group: Jid = "120363000000000297@g.us".parse().unwrap();
        let old = Arc::new(wacore::client::context::GroupRoutingInfo::new(
            vec![f.peer_pn.clone()],
            wacore::types::message::AddressingMode::Pn,
        ));
        assert!(
            f.client
                .lock_group_metadata(&group)
                .await
                .publish(old.clone())
                .await
        );
        let groups = f.client.groups();
        let first = Jid::lid("200000000000044");
        let second = Jid::lid("200000000000045");
        let (result, ()) = tokio::join!(
            groups.routing_info_with_freshness(&group, crate::cache::Freshness::Refresh),
            answer_group_roster_query(&f.client, &socket, 0, |id| lid_routing_reply(
                id,
                &group,
                &[first.clone(), second.clone()],
                &[(&first, &f.peer_pn), (&second, &f.peer_pn)]
            ))
        );
        assert!(result.is_err());
        assert!(groups.retry_roster(&group).await.is_none());
        assert!(
            !groups
                .retry_membership_agrees(&group, &old, &f.peer_pn)
                .await
        );
    }

    #[tokio::test]
    async fn routing_recovery_rejects_conflicting_phone_claims() {
        let f = OwnDeviceRetryFixture::new("recovery_conflict").await;
        let socket = install_capturing_roster_socket(&f);
        let group: Jid = "120363000000000296@g.us".parse().unwrap();
        let other = Jid::lid("200000000000044");
        let groups = f.client.groups();
        let (result, ()) = tokio::join!(
            groups.routing_info(&group),
            answer_group_roster_query(&f.client, &socket, 0, |id| lid_routing_reply(
                id,
                &group,
                &[other.clone(), f.peer_lid.clone()],
                &[(&other, &f.peer_pn), (&f.peer_lid, &f.peer_pn)]
            ))
        );
        assert!(result.is_err());
        assert!(groups.retry_roster(&group).await.is_none());
        assert!(
            f.client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            f.client
                .lid_pn_cache
                .get_current_lid(&f.peer_pn.user)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn cancelled_alias_refresh_cannot_fall_back_to_an_old_durable_pair() {
        check_cancelled_alias_refresh(false, false).await;
        check_cancelled_alias_refresh(true, false).await;
        check_cancelled_alias_refresh(true, true).await;
    }

    async fn check_cancelled_alias_refresh(warm: bool, roster_knows_owner: bool) {
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let (entered, reading) = async_channel::bounded(1);
        let (_release, paused) = async_channel::bounded(1);
        probe.gate_method = "get_lid_mapping";
        probe.gate_once = true;
        probe.entered = Some(entered);
        probe.gate = Some(paused);
        let sender = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&sender).await;
        let f = OwnDeviceRetryFixture::with_sender("cold_remap", sender).await;
        let socket = install_capturing_roster_socket(&f);
        let group: Jid = "120363000000000293@g.us".parse().unwrap();
        let other = Jid::lid("200000000000044");
        let unrelated = Jid::lid("200000000000045");
        if warm {
            f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
        }
        f.client
            .persistence_manager
            .backend()
            .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
                lid: f.peer_lid.user.to_string(),
                phone_number: f.peer_pn.user.to_string(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();
        let mut roster = wacore::client::context::GroupRoutingInfo::new(
            vec![other.clone(), f.peer_lid.clone(), unrelated.clone()],
            wacore::types::message::AddressingMode::Lid,
        );
        if roster_knows_owner {
            roster.set_lid_to_pn_map(std::collections::HashMap::from([(
                other.user.clone(),
                f.peer_pn.clone(),
            )]));
        }
        assert!(
            f.client
                .lock_group_metadata(&group)
                .await
                .publish(Arc::new(roster))
                .await
        );
        let query = tokio::spawn({
            let client = f.client.clone();
            let group = group.clone();
            async move { client.groups().refresh_retry_routing(&group, None).await }
        });
        answer_group_roster_query(&f.client, &socket, 0, |id| {
            NodeBuilder::new("iq")
                .attr("id", id)
                .attr("type", "result")
                .attr("from", &group)
                .children([NodeBuilder::new("group")
                    .attr("id", group.to_string())
                    .attr("subject", "Synthetic group")
                    .attr("addressing_mode", "lid")
                    .children([
                        NodeBuilder::new("participant")
                            .attr("jid", &other)
                            .attr("phone_number", &f.peer_pn)
                            .build(),
                        NodeBuilder::new("participant")
                            .attr("jid", &f.peer_lid)
                            .build(),
                        NodeBuilder::new("participant")
                            .attr("jid", &unrelated)
                            .build(),
                    ])
                    .build()])
                .build()
        })
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), reading.recv())
            .await
            .unwrap()
            .unwrap();
        query.abort();
        assert!(query.await.unwrap_err().is_cancelled());
        assert!(
            f.client
                .get_lid_pn_entry_by_user(&f.peer_lid.user, true)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            f.client.resolve_encryption_jid(&f.peer_pn).await,
            f.peer_lid
        );
        crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
        let id = "COLD-ALIAS";
        bind_peer(&f, &group, id, &hello()).await;
        let result = f
            .client
            .retransmit_message(peer_request(&f, &group, hello(), id))
            .await;
        assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
        assert_eq!(socket.sent_count(), 1);
        let groups = f.client.groups();
        let (result, ()) = tokio::join!(
            groups.refresh_retry_routing(&group, None),
            answer_group_roster_query(&f.client, &socket, 1, |id| {
                let mut reply = crate::test_utils::routing_full_result(
                    id,
                    &group,
                    &[other.clone(), f.peer_lid.clone(), unrelated.clone()],
                );
                let Some(NodeContent::Nodes(children)) = &mut reply.content else {
                    unreachable!()
                };
                children[0].attrs.insert("addressing_mode", "lid");
                reply
            })
        );
        result.unwrap();
        let next = "COLD-ALIAS-OMITTED";
        bind_peer(&f, &group, next, &hello()).await;
        let result = f
            .client
            .retransmit_message(peer_request(&f, &group, hello(), next))
            .await;
        assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
        assert_eq!(socket.sent_count(), 2);
        let (confirmed, ()) = tokio::join!(
            groups.refresh_retry_routing(&group, None),
            answer_group_roster_query(&f.client, &socket, 2, |id| {
                NodeBuilder::new("iq")
                    .attr("id", id)
                    .attr("type", "result")
                    .attr("from", &group)
                    .children([NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("subject", "Synthetic group")
                        .attr("addressing_mode", "lid")
                        .children([
                            NodeBuilder::new("participant").attr("jid", &other).build(),
                            NodeBuilder::new("participant")
                                .attr("jid", &f.peer_lid)
                                .attr("phone_number", &f.peer_pn)
                                .build(),
                            NodeBuilder::new("participant")
                                .attr("jid", &unrelated)
                                .build(),
                        ])
                        .build()])
                    .build()
            })
        );
        confirmed.unwrap();
        let next = "ALIAS-CONFIRMED";
        bind_peer(&f, &group, next, &hello()).await;
        f.client
            .retransmit_message(peer_request(&f, &group, hello(), next))
            .await
            .unwrap();
        assert_eq!(socket.sent_count(), 4);
    }

    #[tokio::test]
    async fn retry_alias_must_agree_with_a_peer_even_if_members_are_unchanged() {
        for persist in [true, false] {
            let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
            probe.noop_group_metadata_put = !persist;
            let backend = Arc::new(probe);
            let sender = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
            let f = OwnDeviceRetryFixture::with_sender("peer_alias", sender).await;
            let transport = install_capturing_roster_socket(&f);
            let group: Jid = "120363000000000292@g.us".parse().unwrap();
            let other = Jid::lid("200000000000044");
            f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
            crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
            let old = wacore::client::context::GroupRoutingInfo::with_lid_to_pn_map(
                vec![other.clone(), f.peer_lid.clone()],
                wacore::types::message::AddressingMode::Lid,
                std::collections::HashMap::from([(f.peer_lid.user.clone(), f.peer_pn.clone())]),
            );
            assert!(
                f.client
                    .lock_group_metadata(&group)
                    .await
                    .publish(Arc::new(old))
                    .await
            );
            let (peer, socket) =
                crate::test_utils::create_iq_test_client_with_backend(backend).await;
            let groups = peer.groups();
            let (result, ()) = tokio::join!(
                groups.refresh_retry_routing(&group, None),
                answer_group_roster_query(&peer, &socket, 0, |id| {
                    NodeBuilder::new("iq")
                        .attr("id", id)
                        .attr("type", "result")
                        .attr("from", &group)
                        .children([NodeBuilder::new("group")
                            .attr("id", group.to_string())
                            .attr("subject", "Synthetic group")
                            .attr("addressing_mode", "lid")
                            .children([
                                NodeBuilder::new("participant")
                                    .attr("jid", &other)
                                    .attr("phone_number", &f.peer_pn)
                                    .build(),
                                NodeBuilder::new("participant")
                                    .attr("jid", &f.peer_lid)
                                    .build(),
                            ])
                            .build()])
                        .build()
                })
            );
            assert_eq!(
                result.unwrap().lid_user_for_phone_user(&f.peer_pn.user),
                Some(&other.user)
            );
            let id = "PEER-ALIAS";
            bind_peer(&f, &group, id, &hello()).await;
            let result = f
                .client
                .retransmit_message(peer_request(&f, &group, hello(), id))
                .await;
            assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
            assert_eq!(transport.sent_count(), 0);
        }
    }

    #[tokio::test]
    async fn group_retry_rejects_alias_contradicted_by_the_roster() {
        let f = OwnDeviceRetryFixture::new("conflicting_roster_alias").await;
        let transport = install_capturing_roster_socket(&f);
        let group: Jid = "120363000000000290@g.us".parse().unwrap();
        let other = Jid::lid("200000000000044");
        f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
        crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
        let roster = wacore::client::context::GroupRoutingInfo::with_lid_to_pn_map(
            vec![other.clone(), f.peer_lid.clone()],
            wacore::types::message::AddressingMode::Lid,
            std::collections::HashMap::from([(other.user, f.peer_pn.clone())]),
        );
        assert!(
            f.client
                .lock_group_metadata(&group)
                .await
                .publish(Arc::new(roster))
                .await
        );
        for automatic in [false, true] {
            let id = if automatic {
                "REMAPPED-AUTO"
            } else {
                "REMAPPED-PUBLIC"
            };
            bind_peer(&f, &group, id, &hello()).await;
            if automatic {
                drive_retry(&f.client, &group, Some(&f.peer_pn), id, "1", false, [])
                    .await
                    .unwrap();
            } else {
                let result = f
                    .client
                    .retransmit_message(peer_request(&f, &group, hello(), id))
                    .await;
                assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
            }
            assert_eq!(transport.sent_count(), 0);
        }
    }

    #[tokio::test]
    async fn group_retry_rejects_a_rebound_alias_after_session_wait() {
        let f = OwnDeviceRetryFixture::new("retry_rebound").await;
        let transport = install_capturing_roster_socket(&f);
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let id = "RETRY-REBIND";
        f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
        crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
        seed_roster_cache(&f, &group, vec![f.peer_lid.clone()]).await;
        bind_peer(&f, &group, id, &hello()).await;
        let key = group.to_string();
        let device = f.peer_lid.to_string();
        f.client
            .persistence_manager
            .set_sender_key_status(&key, &[(&device, true)])
            .await
            .unwrap();
        let lock = f
            .client
            .session_lock_for(f.peer_lid.to_protocol_address().as_str())
            .await;
        let guard = lock.lock().await;
        let request = peer_request(&f, &group, hello(), id);
        let client = f.client.clone();
        let task = tokio::spawn(async move { client.retransmit_message(request).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !f
                .client
                .persistence_manager
                .get_sender_key_devices(&key)
                .await
                .unwrap()
                .iter()
                .any(|(jid, warm)| jid == &device && !warm)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        rebind_retry_peer(&f).await;
        drop(guard);
        assert_retry_prepare_error(
            &task.await.unwrap().unwrap_err(),
            "not a verified recipient",
        );
        assert_eq!(transport.sent_count(), 0);
    }

    #[tokio::test]
    async fn receipt_retry_cannot_switch_the_verified_member_after_repair() {
        let f = OwnDeviceRetryFixture::new("receipt_member").await;
        let transport = install_capturing_roster_socket(&f);
        let group: Jid = "120363000000000276@g.us".parse().unwrap();
        let next = Jid::pn("1555000598");
        let id = "RETRY-MEMBER";
        f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
        crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
        seed_roster_cache(&f, &group, vec![f.peer_pn.to_non_ad(), next.clone()]).await;
        let saved = wacore::client::context::GroupRoutingInfo::new(
            vec![f.peer_pn.to_non_ad()],
            wacore::types::message::AddressingMode::Pn,
        );
        f.client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&saved).unwrap())
            .await
            .unwrap();
        let mut request = prepared_history_retry(&group, &f.peer_lid, hello(), id);
        let bytes = wrap_group_audience(
            &waproto::codec::message_to_vec(&request.message),
            std::slice::from_ref(&f.peer_lid),
        )
        .unwrap();
        let snapshot = f.client.groups().retry_roster(&group).await.unwrap();
        let own = f.client.persistence_manager.get_device_snapshot();
        let audience = envelope_authorizes(
            &f.client,
            &bytes,
            &f.peer_lid,
            &f.peer_lid,
            own.pn.as_ref(),
            own.lid.as_ref(),
            Some(&snapshot.info),
            Some(&group),
            None,
            &request.message,
            None,
        )
        .await
        .unwrap();
        request.audience_envelope = Some(Arc::new(bytes));
        request.group_info = Some(RetryRoster::Receipt {
            member: audience.member(),
            info: Some(snapshot),
            generation: f
                .client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire),
        });
        f.client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                f.peer_lid.user.to_string(),
                next.user.to_string(),
                1_700_000_001,
                crate::lid_pn_cache::LearningSource::Usync,
            ))
            .await;
        assert_eq!(
            f.client
                .known_history_recipient_alias(&f.peer_lid)
                .await
                .unwrap()
                .user,
            next.user
        );
        let result = f.client.retransmit_message_prepared(request).await;
        assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
        assert_eq!(transport.sent_count(), 0);
    }

    #[tokio::test]
    async fn retry_uses_verified_shared_refresh_over_an_older_private_roster() {
        check_shared_refresh_over_private_roster(1).await;
        check_shared_refresh_over_private_roster(2).await;
    }

    async fn check_shared_refresh_over_private_roster(refreshes: usize) {
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        config.cache_stores.group_cache =
            Some(Arc::new(crate::test_utils::FailingCacheStore::default()));
        let sender = crate::test_utils::create_test_client_with_config(
            "refresh_sender",
            Arc::new(MockHttpClient),
            config.clone(),
        )
        .await;
        let f = OwnDeviceRetryFixture::with_sender("fresh_member", sender).await;
        let transport = install_capturing_roster_socket(&f);
        let (peer, socket) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            crate::test_utils::create_test_backend().await,
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        let group: Jid = "120363000000000278@g.us".parse().unwrap();
        let old = Arc::new(wacore::client::context::GroupRoutingInfo::new(
            vec![f.own_phone.clone()],
            wacore::types::message::AddressingMode::Pn,
        ));
        assert!(
            f.client
                .lock_group_metadata(&group)
                .await
                .publish(old)
                .await
        );
        let groups = peer.groups();
        for index in 0..refreshes {
            let (result, ()) = tokio::join!(
                groups.refresh_retry_routing(&group, None),
                answer_group_roster_query(&peer, &socket, index, |iq_id| {
                    crate::test_utils::routing_full_result(
                        iq_id,
                        &group,
                        &[f.own_phone.clone(), f.peer_pn.to_non_ad()],
                    )
                })
            );
            let fresh = result.unwrap();
            assert!(fresh.participants.contains(&f.peer_pn.to_non_ad()));
            drop(fresh);
        }
        for automatic in [false, true] {
            let id = if automatic {
                "JOINED-AUTO"
            } else {
                "JOINED-PUBLIC"
            };
            bind_peer(&f, &group, id, &hello()).await;
            if automatic {
                drive_retry(&f.client, &group, Some(&f.peer_pn), id, "1", false, [])
                    .await
                    .unwrap();
            } else {
                f.client
                    .retransmit_message(peer_request(&f, &group, hello(), id))
                    .await
                    .unwrap();
            }
        }
        assert_eq!(transport.sent_count(), 2);
        assert_eq!(count_group_queries(&transport, 0).await, 0);
        let id = "REMOVED-AGAIN";
        bind_peer(&f, &group, id, &hello()).await;
        let newer = wacore::client::context::GroupRoutingInfo::new(
            vec![f.own_phone.clone()],
            wacore::types::message::AddressingMode::Pn,
        );
        f.client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&newer).unwrap())
            .await
            .unwrap();
        let denied = f
            .client
            .retransmit_message(peer_request(&f, &group, hello(), id))
            .await
            .unwrap_err();
        assert_retry_prepare_error(&denied, "not a verified recipient");
        assert_eq!(transport.sent_count(), 2);
    }

    #[tokio::test]
    async fn cache_only_retry_denies_a_peer_removal_before_capture() {
        for automatic in [false, true] {
            let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
            backend.noop_group_metadata_put = true;
            let sender =
                crate::test_utils::create_test_client_with_backend(Arc::new(backend)).await;
            let f = OwnDeviceRetryFixture::with_sender("private_cache", sender).await;
            let transport = install_capturing_roster_socket(&f);
            let group: Jid = "120363000000000279@g.us".parse().unwrap();
            let id = "RETRY-CACHE-ONLY";
            let backend = f.client.persistence_manager.backend();
            let key = group.to_string();
            let device = f.peer_pn.to_string();
            let roster = Arc::new(wacore::client::context::GroupRoutingInfo::new(
                vec![f.own_phone.clone(), f.peer_pn.to_non_ad()],
                wacore::types::message::AddressingMode::Pn,
            ));
            let peer = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
            peer.get_group_cache()
                .insert(group.clone(), roster.clone())
                .await;
            assert!(
                f.client
                    .lock_group_metadata(&group)
                    .await
                    .publish(roster)
                    .await
            );
            bind_peer(&f, &group, id, &hello()).await;
            f.client
                .persistence_manager
                .set_sender_key_status(&key, &[(&device, true)])
                .await
                .unwrap();
            {
                let metadata = peer.lock_group_membership_change(&group, None, true).await;
                let mut loaded = metadata.current_or_persisted().await.unwrap().unwrap();
                loaded
                    .info_mut()
                    .remove_participants(&[f.peer_pn.user.as_str()]);
                assert_eq!(loaded.info().participants, vec![f.own_phone.clone()]);
                metadata.publish_patch_scoped(loaded, None).await.unwrap();
            }
            drop(peer);
            assert!(backend.get_group_metadata(&key).await.unwrap().is_none());
            assert!(
                f.client
                    .get_group_cache()
                    .get(&group)
                    .await
                    .unwrap()
                    .participants
                    .contains(&f.peer_pn)
            );
            if automatic {
                drive_retry(&f.client, &group, Some(&f.peer_pn), id, "1", false, [])
                    .await
                    .unwrap();
            } else {
                let result = f
                    .client
                    .retransmit_message(peer_request(&f, &group, hello(), id))
                    .await;
                assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
            }
            assert_eq!(transport.sent_count(), 0);
            assert_eq!(
                f.client
                    .persistence_manager
                    .get_sender_key_devices(&key)
                    .await
                    .unwrap(),
                vec![(device, true)]
            );
            let groups = f.client.groups();
            let (result, ()) = tokio::join!(
                groups.refresh_retry_routing(&group, None),
                answer_group_roster_query(&f.client, &transport, 0, |id| {
                    crate::test_utils::routing_full_result(
                        id,
                        &group,
                        &[f.own_phone.clone(), f.peer_pn.clone()],
                    )
                })
            );
            result.unwrap();
            let next = "RETRY-CACHE-ONLY-REJOIN";
            bind_peer(&f, &group, next, &hello()).await;
            f.client
                .retransmit_message(peer_request(&f, &group, hello(), next))
                .await
                .unwrap();
            assert_eq!(transport.sent_count(), 2);
            assert_eq!(count_group_queries(&transport, 0).await, 1);
        }
    }

    #[tokio::test]
    async fn failed_local_write_keeps_a_tracked_lid_member_for_rotation_only() {
        use std::sync::atomic::AtomicBool;
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        probe.fail_before_method = Some(("put_group_metadata", Arc::new(AtomicBool::new(true))));
        let sender = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        let f = OwnDeviceRetryFixture::with_sender("failed_local_write", sender).await;
        let transport = install_capturing_roster_socket(&f);
        let group: Jid = "120363000000000327@g.us".parse().unwrap();
        f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
        crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
        let info = GroupRoutingInfo::with_lid_to_pn_map(
            vec![f.peer_lid.to_non_ad()],
            AddressingMode::Lid,
            std::collections::HashMap::from([(f.peer_lid.user.clone(), f.peer_pn.to_non_ad())]),
        );
        assert!(
            !f.client
                .lock_group_metadata(&group)
                .await
                .publish(Arc::new(info))
                .await
        );
        let key = group.to_string();
        let device = f.peer_lid.to_string();
        f.client
            .persistence_manager
            .set_sender_key_status(&key, &[(&device, true)])
            .await
            .unwrap();
        let id = "TRACKED-ALIAS";
        bind_peer(&f, &group, id, &hello()).await;
        drive_retry(&f.client, &group, Some(&f.peer_pn), id, "1", false, [])
            .await
            .unwrap();
        assert_eq!(transport.sent_count(), 0);
        assert_eq!(
            f.client
                .persistence_manager
                .get_sender_key_devices(&key)
                .await
                .unwrap(),
            vec![(device, true)]
        );
    }

    #[tokio::test]
    async fn failed_peer_removal_vetoes_matching_old_copies() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for use_alias in [true, false] {
            let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
            let failed = Arc::new(AtomicBool::new(false));
            probe.fail_before_method = Some(("put_group_metadata", failed.clone()));
            let backend = Arc::new(probe);
            let sender = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
            let f = OwnDeviceRetryFixture::with_sender("failed_remove", sender).await;
            let transport = install_capturing_roster_socket(&f);
            let group: Jid = "120363000000000301@g.us".parse().unwrap();
            let member = if use_alias {
                f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
                crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
                f.peer_lid.clone()
            } else {
                f.peer_pn.clone()
            };
            let old = if use_alias {
                wacore::client::context::GroupRoutingInfo::with_lid_to_pn_map(
                    vec![member.clone()],
                    wacore::types::message::AddressingMode::Lid,
                    std::collections::HashMap::from([(member.user.clone(), f.peer_pn.clone())]),
                )
            } else {
                wacore::client::context::GroupRoutingInfo::new(
                    vec![member.clone()],
                    wacore::types::message::AddressingMode::Pn,
                )
            };
            assert!(
                f.client
                    .lock_group_metadata(&group)
                    .await
                    .publish(Arc::new(old))
                    .await
            );
            let peer = crate::test_utils::create_test_client_with_backend(backend).await;
            let guard = peer.lock_group_membership_change(&group, None, true).await;
            let mut loaded = guard.current_or_persisted().await.unwrap().unwrap();
            loaded
                .info_mut()
                .remove_participants(&[member.user.as_str()]);
            assert!(loaded.info().participants.is_empty());
            failed.store(true, Ordering::SeqCst);
            assert!(guard.publish_patch_scoped(loaded, None).await.is_err());
            drop(guard);
            drop(peer);
            failed.store(false, Ordering::SeqCst);
            let third = crate::test_utils::create_test_client_with_backend(
                f.client.persistence_manager.backend(),
            )
            .await;
            let update = third.lock_group_membership_change(&group, None, true).await;
            let mut loaded = update.current_or_persisted().await.unwrap().unwrap();
            loaded.info_mut().participants.push(if use_alias {
                Jid::lid("200000000000055")
            } else {
                Jid::pn("1555000555")
            });
            update.publish_patch_scoped(loaded, None).await.unwrap();
            drop(update);
            let key = group.to_string();
            let device = member.to_string();
            f.client
                .persistence_manager
                .set_sender_key_status(&key, &[(&device, true)])
                .await
                .unwrap();
            for automatic in [false, true] {
                let id = if automatic {
                    "FAILED-REMOVE-AUTO"
                } else {
                    "FAILED-REMOVE-PUBLIC"
                };
                bind_peer(&f, &group, id, &hello()).await;
                if automatic {
                    drive_retry(&f.client, &group, Some(&f.peer_pn), id, "1", false, [])
                        .await
                        .unwrap();
                } else {
                    let result = f
                        .client
                        .retransmit_message(peer_request(&f, &group, hello(), id))
                        .await;
                    assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
                }
                assert_eq!(transport.sent_count(), 0);
                if automatic && use_alias {
                    // A PN absent from the LID roster still triggers the
                    // independent unknown-participant rotation.
                    assert!(
                        f.client
                            .persistence_manager
                            .get_sender_key_devices(&key)
                            .await
                            .unwrap()
                            .is_empty()
                    );
                    continue;
                }
                assert_eq!(
                    f.client
                        .persistence_manager
                        .get_sender_key_devices(&key)
                        .await
                        .unwrap(),
                    vec![(device.clone(), true)]
                );
            }
        }
    }

    #[tokio::test]
    async fn pending_alias_during_disk_read_prevents_receipt_repair() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let (entered, reading) = async_channel::bounded(1);
        let (release, paused) = async_channel::bounded(1);
        let enabled = Arc::new(AtomicBool::new(false));
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        probe.gate_enabled = Some(enabled.clone());
        probe.entered = Some(entered);
        probe.gate = Some(paused);
        let (lookup, waiting) = async_channel::bounded(1);
        let (_hold, blocked) = async_channel::bounded(1);
        let start_lookup = Arc::new(AtomicBool::new(false));
        probe.second_gate_method = "get_lid_mapping";
        probe.second_gate_enabled = Some(start_lookup.clone());
        probe.second_entered = Some(lookup);
        probe.second_gate = Some(blocked);
        probe.second_gate_once = true;
        let (mut tracking, _) = crate::store::release::tests::ProbeBackend::new();
        let (clearing, rotation) = async_channel::bounded(1);
        let (finish, hold) = async_channel::bounded(1);
        tracking.gate_method = "clear_sender_key_devices";
        tracking.gate_once = true;
        tracking.entered = Some(clearing);
        tracking.gate = Some(hold);
        probe.backend = Arc::new(tracking);
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        let f = OwnDeviceRetryFixture::with_sender("pending_read", client).await;
        let socket = install_capturing_roster_socket(&f);
        let group: Jid = "120363000000000302@g.us".parse().unwrap();
        f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
        crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
        let members = [f.peer_lid.clone(), Jid::lid("200000000000044")];
        let old = wacore::client::context::GroupRoutingInfo::new(
            members.to_vec(),
            wacore::types::message::AddressingMode::Lid,
        );
        assert!(
            f.client
                .lock_group_metadata(&group)
                .await
                .publish(Arc::new(old))
                .await
        );
        let id = "PENDING-REPAIR";
        bind_peer(&f, &group, id, &hello()).await;
        let key = group.to_string();
        let device = f.peer_lid.to_string();
        f.client
            .persistence_manager
            .set_sender_key_status(&key, &[(&device, true)])
            .await
            .unwrap();
        enabled.store(true, Ordering::SeqCst);
        let receipt = tokio::spawn({
            let client = f.client.clone();
            let group = group.clone();
            let pn = f.peer_pn.clone();
            async move { drive_retry(&client, &group, Some(&pn), id, "1", false, []).await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), reading.recv())
            .await
            .unwrap()
            .unwrap();
        start_lookup.store(true, Ordering::SeqCst);
        let refresh = tokio::spawn({
            let client = f.client.clone();
            let group = group.clone();
            async move { client.groups().refresh_retry_routing(&group, None).await }
        });
        answer_group_roster_query(&f.client, &socket, 0, |id| {
            lid_routing_reply(id, &group, &members, &[(&f.peer_lid, &f.peer_pn)])
        })
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), waiting.recv())
            .await
            .unwrap()
            .unwrap();
        refresh.abort();
        assert!(refresh.await.unwrap_err().is_cancelled());
        release.send(()).await.unwrap();
        // Inspect the row before the independent unknown-PN rotation clears it.
        tokio::time::timeout(std::time::Duration::from_secs(5), rotation.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(socket.sent_count(), 1);
        assert_eq!(
            f.client
                .persistence_manager
                .get_sender_key_devices(&key)
                .await
                .unwrap(),
            vec![(device, true)]
        );
        finish.send(()).await.unwrap();
        receipt.await.unwrap().unwrap();
        assert!(
            f.client
                .persistence_manager
                .get_sender_key_devices(&key)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(socket.sent_count(), 1);
    }

    #[tokio::test]
    async fn shared_refresh_can_replace_a_members_old_phone() {
        check_shared_phone_change(true, false).await;
        check_shared_phone_change(false, false).await;
    }

    #[tokio::test]
    async fn shared_join_accepts_an_independently_verified_alias() {
        check_shared_phone_change(false, true).await;
    }

    async fn check_shared_phone_change(supplied: bool, joined: bool) {
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        config.cache_stores.group_cache =
            Some(Arc::new(crate::test_utils::FailingCacheStore::default()));
        let sender = crate::test_utils::create_test_client_with_config(
            "phone_change_sender",
            Arc::new(MockHttpClient),
            config.clone(),
        )
        .await;
        let f = OwnDeviceRetryFixture::with_sender("phone_change", sender).await;
        let socket = install_capturing_roster_socket(&f);
        let (peer, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            crate::test_utils::create_test_backend().await,
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        let group: Jid = "120363000000000303@g.us".parse().unwrap();
        if !supplied {
            peer.persistence_manager
                .backend()
                .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
                    lid: f.peer_lid.user.to_string(),
                    phone_number: f.peer_pn.user.to_string(),
                    created_at: 1,
                    updated_at: 1,
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
        }
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;
        let old = if joined {
            GroupRoutingInfo::new(vec![f.own_lid_primary.clone()], AddressingMode::Lid)
        } else {
            GroupRoutingInfo::with_lid_to_pn_map(
                vec![f.peer_lid.clone()],
                AddressingMode::Lid,
                std::collections::HashMap::from([(f.peer_lid.user.clone(), Jid::pn("1555000999"))]),
            )
        };
        assert!(
            f.client
                .lock_group_metadata(&group)
                .await
                .publish(Arc::new(old))
                .await
        );
        let pairs = [(&f.peer_lid, &f.peer_pn)];
        let groups = peer.groups();
        let (reply, ()) = tokio::join!(
            groups.refresh_retry_routing(&group, None),
            answer_group_roster_query(&peer, &transport, 0, |id| lid_routing_reply(
                id,
                &group,
                std::slice::from_ref(&f.peer_lid),
                if supplied { &pairs } else { &[] }
            ))
        );
        assert_eq!(
            reply.unwrap().phone_jid_for_lid_user(&f.peer_lid.user),
            Some(&f.peer_pn)
        );
        f.add_lid_pn_mapping(&f.peer_lid, &f.peer_pn).await;
        crate::test_utils::seed_peer_session(&f.client, &f.peer_lid).await;
        if !supplied && !joined {
            let id = "UNCONFIRMED-PHONE";
            bind_peer(&f, &group, id, &hello()).await;
            let result = f
                .client
                .retransmit_message(peer_request(&f, &group, hello(), id))
                .await;
            assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
            assert_eq!(socket.sent_count(), 0);
            return;
        }
        for automatic in [false, true] {
            let id = if automatic {
                "NEW-PHONE-AUTO"
            } else {
                "NEW-PHONE-PUBLIC"
            };
            bind_peer(&f, &group, id, &hello()).await;
            if automatic {
                drive_retry(&f.client, &group, Some(&f.peer_pn), id, "1", false, [])
                    .await
                    .unwrap();
            } else {
                f.client
                    .retransmit_message(peer_request(&f, &group, hello(), id))
                    .await
                    .unwrap();
            }
        }
        assert_eq!(socket.sent_count(), 2);
        assert_eq!(count_group_queries(&socket, 0).await, 0);
    }

    #[tokio::test]
    async fn group_retry_denies_a_peer_removal_committed_before_capture() {
        for (automatic, removed) in [(false, true), (true, true), (false, false), (true, false)] {
            let f = OwnDeviceRetryFixture::new("prior_peer_removal").await;
            let transport = install_capturing_roster_socket(&f);
            let group: Jid = "120363000000000275@g.us".parse().unwrap();
            let id = "RETRY-PRIOR-REMOVAL";
            let roster = Arc::new(wacore::client::context::GroupRoutingInfo::new(
                vec![f.own_phone.clone(), f.peer_pn.to_non_ad()],
                wacore::types::message::AddressingMode::Pn,
            ));
            assert!(
                f.client
                    .lock_group_metadata(&group)
                    .await
                    .publish(roster)
                    .await
            );
            bind_peer(&f, &group, id, &hello()).await;
            let device = f.peer_pn.to_string();
            let key = group.to_string();
            f.client
                .persistence_manager
                .set_sender_key_status(&key, &[(&device, true)])
                .await
                .unwrap();
            {
                let (peer, _) = crate::test_utils::create_iq_test_client_with_backend(
                    f.client.persistence_manager.backend(),
                )
                .await;
                let metadata = peer.lock_group_membership_change(&group, None, true).await;
                let mut loaded = metadata.current_or_persisted().await.unwrap().unwrap();
                if removed {
                    loaded
                        .info_mut()
                        .remove_participants(&[f.peer_pn.user.as_str()]);
                    assert_eq!(loaded.info().participants, vec![f.own_phone.clone()]);
                }
                loaded
                    .info_mut()
                    .participants
                    .insert(0, Jid::pn("1555000597"));
                metadata.publish_patch_scoped(loaded, None).await.unwrap();
            }
            assert!(
                f.client
                    .get_group_cache()
                    .get(&group)
                    .await
                    .unwrap()
                    .participants
                    .contains(&f.peer_pn.to_non_ad())
            );
            if automatic {
                drive_retry(&f.client, &group, Some(&f.peer_pn), id, "1", false, [])
                    .await
                    .unwrap();
            } else {
                let result = f
                    .client
                    .retransmit_message(peer_request(&f, &group, hello(), id))
                    .await;
                if removed {
                    assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
                } else {
                    result.unwrap();
                }
            }
            if removed {
                assert_eq!(
                    f.client
                        .persistence_manager
                        .get_sender_key_devices(&key)
                        .await
                        .unwrap(),
                    vec![(device, true)]
                );
            }
            assert_eq!(transport.sent_count(), usize::from(!removed));
        }
    }

    #[tokio::test]
    async fn group_retry_rechecks_membership_after_session_wait() {
        enum Change {
            Replace,
            Evict,
            PeerRemoval,
        }
        for (change, refresh) in [
            (Change::Replace, false),
            (Change::Evict, false),
            (Change::Evict, true),
            (Change::PeerRemoval, true),
            (Change::PeerRemoval, false),
        ] {
            let f = OwnDeviceRetryFixture::new("retry_departure").await;
            let transport = install_capturing_roster_socket(&f);
            let group: Jid = "120363021033254949@g.us".parse().unwrap();
            let id = "RETRY-DEPARTURE";
            seed_roster_cache(&f, &group, vec![f.peer_pn.to_non_ad()]).await;
            let initial = f.client.get_group_cache().get(&group).await.unwrap();
            f.client
                .persistence_manager
                .backend()
                .put_group_metadata(&group.to_string(), &serde_json::to_vec(&initial).unwrap())
                .await
                .unwrap();
            bind_peer(&f, &group, id, &hello()).await;
            let key = group.to_string();
            let device = f.peer_pn.to_string();
            f.client
                .persistence_manager
                .set_sender_key_status(&key, &[(&device, true)])
                .await
                .unwrap();
            let lock = f
                .client
                .session_lock_for(f.peer_pn.to_protocol_address().as_str())
                .await;
            let guard = lock.lock().await;
            let mut request = peer_request(&f, &group, hello(), id);
            if refresh {
                request = request.with_group_metadata_freshness(crate::cache::Freshness::Refresh);
            }
            let client = f.client.clone();
            let task = tokio::spawn(async move { client.retransmit_message(request).await });
            if refresh {
                answer_group_roster_query(&f.client, &transport, 0, |id| {
                    crate::test_utils::routing_full_result(id, &group, &[f.peer_pn.to_non_ad()])
                })
                .await;
            }
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !f
                    .client
                    .persistence_manager
                    .get_sender_key_devices(&key)
                    .await
                    .unwrap()
                    .iter()
                    .any(|(jid, warm)| jid == &device && !warm)
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            match change {
                Change::PeerRemoval => {
                    let (peer, _) = crate::test_utils::create_iq_test_client_with_backend(
                        f.client.persistence_manager.backend(),
                    )
                    .await;
                    let metadata = peer.lock_group_membership_change(&group, None, true).await;
                    let mut loaded = metadata.current_or_persisted().await.unwrap().unwrap();
                    loaded
                        .info_mut()
                        .remove_participants(&[f.peer_pn.user.as_str()]);
                    assert!(loaded.info().participants.is_empty());
                    metadata.publish_patch_scoped(loaded, None).await.unwrap();
                }
                Change::Evict => {
                    f.client
                        .get_group_cache()
                        .try_invalidate(&group)
                        .await
                        .unwrap();
                }
                Change::Replace => {
                    seed_roster_cache(&f, &group, vec![Jid::pn("15550000099")]).await
                }
            }
            drop(guard);
            assert_retry_prepare_error(
                &task.await.unwrap().unwrap_err(),
                "not a verified recipient",
            );
            assert_eq!(transport.sent_count(), usize::from(refresh));
        }
    }

    #[tokio::test]
    async fn unknown_pn_sharing_digits_with_lid_participant_still_rotates_sender_key() {
        let client = retry_repair_client("pn_lid_digit_collision_rotates").await;
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let lid_member: Jid = "15550000022@lid".parse().unwrap();
        let other_member: Jid = "15550000033@lid".parse().unwrap();
        let colliding_pn = "15550000022@s.whatsapp.net";

        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(wacore::client::context::GroupRoutingInfo::new(
                    vec![lid_member.clone(), other_member.clone()],
                    wacore::types::message::AddressingMode::Lid,
                )),
            )
            .await;
        client
            .add_recent_message(&group, "NO-AUDIENCE", &hello(), None)
            .await;
        client
            .persistence_manager
            .set_sender_key_status(
                &group.to_string(),
                &[
                    (&lid_member.to_string(), true),
                    (&other_member.to_string(), true),
                ],
            )
            .await
            .unwrap();

        drive_group_retry(&client, &group, colliding_pn, "NO-AUDIENCE", false).await;

        let states = client
            .persistence_manager
            .get_sender_key_devices(&group.to_string())
            .await
            .unwrap();
        assert!(
            states.is_empty(),
            "a PN whose digits match a cached LID participant must not skip sender-key rotation"
        );
    }

    #[tokio::test]
    async fn hosted_device_of_cached_pn_participant_skips_sender_key_rotation() {
        let client = retry_repair_client("hosted_pn_participant_skips_rotation").await;
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let pn_member: Jid = "15550000022@s.whatsapp.net".parse().unwrap();
        let other_member: Jid = "15550000033@s.whatsapp.net".parse().unwrap();
        let hosted_companion = "15550000022:99@hosted";

        // Without a registry row the handler stops at device admission, before
        // the participant comparison.
        client
            .persistence_manager
            .backend()
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: pn_member.user.as_str().into(),
                devices: [0u16, 99]
                    .into_iter()
                    .map(|id| wacore::store::traits::DeviceInfo::new(id, None))
                    .collect(),
                timestamp: 1_700_000_000,
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
        assert!(
            client
                .has_device_for_jid(&hosted_companion.parse().unwrap(), 99)
                .await
        );

        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(wacore::client::context::GroupRoutingInfo::new(
                    vec![pn_member.clone(), other_member.clone()],
                    wacore::types::message::AddressingMode::Pn,
                )),
            )
            .await;
        client
            .add_recent_message(&group, "NO-AUDIENCE", &hello(), None)
            .await;
        client
            .persistence_manager
            .set_sender_key_status(
                &group.to_string(),
                &[
                    (&pn_member.to_string(), true),
                    (&other_member.to_string(), true),
                ],
            )
            .await
            .unwrap();

        drive_group_retry(&client, &group, hosted_companion, "NO-AUDIENCE", false).await;

        let states = client
            .persistence_manager
            .get_sender_key_devices(&group.to_string())
            .await
            .unwrap();
        assert!(states.contains(&(pn_member.to_string(), true)));
        assert!(states.contains(&(other_member.to_string(), true)));
    }

    #[tokio::test]
    async fn denied_retry_from_tracked_pn_device_does_not_rotate_on_cache_miss() {
        let client = retry_repair_client("tracked_cold_retry").await;
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let participant = "15550000022@s.whatsapp.net";
        let other = "15550000033@s.whatsapp.net";
        client
            .add_recent_message(&group, "NO-AUDIENCE", &hello(), None)
            .await;
        client
            .persistence_manager
            .set_sender_key_status(&group.to_string(), &[(participant, true), (other, true)])
            .await
            .unwrap();
        drive_group_retry(&client, &group, participant, "NO-AUDIENCE", false).await;
        let states = client
            .persistence_manager
            .get_sender_key_devices(&group.to_string())
            .await
            .unwrap();
        assert!(states.contains(&(other.to_owned(), true)));
        assert!(states.contains(&(participant.to_owned(), true)));
    }

    #[tokio::test]
    async fn denied_receipt_bounds_a_stalled_tracking_read() {
        check_denied_receipt_storage(ReceiptStorageFailure::TrackingRead).await;
    }

    #[tokio::test]
    async fn denied_receipt_cannot_infer_retirement_from_a_read_error() {
        check_denied_receipt_storage(ReceiptStorageFailure::IntentRead).await;
    }

    #[tokio::test]
    async fn denied_receipt_releases_its_claim_while_admitted_retirement_finishes() {
        check_denied_receipt_storage(ReceiptStorageFailure::IntentWrite).await;
    }

    #[tokio::test]
    async fn cancelled_receipt_hands_off_only_its_pending_write() {
        check_denied_receipt_storage(ReceiptStorageFailure::CancelledWrite).await;
    }

    #[tokio::test]
    async fn denied_receipt_does_not_rotate_again_behind_a_slow_retirement() {
        check_denied_receipt_storage(ReceiptStorageFailure::IntentWriteWithDeparture).await;
    }

    enum ReceiptStorageFailure {
        TrackingRead,
        IntentRead,
        IntentWrite,
        CancelledWrite,
        IntentWriteWithDeparture,
    }

    async fn check_denied_receipt_storage(failure: ReceiptStorageFailure) {
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let raw = probe.backend.clone();
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, seen) = async_channel::bounded(1);
        match failure {
            ReceiptStorageFailure::IntentRead => {
                probe.fail_before_method =
                    Some(("group_retirement_intent", Arc::new(AtomicBool::new(true))));
            }
            ReceiptStorageFailure::TrackingRead
            | ReceiptStorageFailure::IntentWrite
            | ReceiptStorageFailure::CancelledWrite
            | ReceiptStorageFailure::IntentWriteWithDeparture => {
                probe.gate_method = if matches!(failure, ReceiptStorageFailure::TrackingRead) {
                    "get_sender_key_devices"
                } else {
                    "put_group_retirement_intent"
                };
                probe.gate_once = true;
                probe.gate = Some(parked);
                probe.entered = Some(entered);
            }
        }
        let departed = matches!(failure, ReceiptStorageFailure::IntentWriteWithDeparture);
        let cancel = matches!(failure, ReceiptStorageFailure::CancelledWrite);
        let blocked_write =
            departed || cancel || matches!(failure, ReceiptStorageFailure::IntentWrite);
        if departed {
            probe.fail_before_method =
                Some(("put_group_metadata", Arc::new(AtomicBool::new(true))));
        }
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363000000000328@g.us".parse().unwrap();
        let participant = "1555000597@s.whatsapp.net";
        let id = "DENIED-STORAGE";
        let key = group.to_string();
        if departed {
            let roster = wacore::client::context::GroupRoutingInfo::new(
                vec![Jid::pn("1555000598")],
                wacore::types::message::AddressingMode::Pn,
            );
            assert!(
                !client
                    .lock_group_metadata(&group)
                    .await
                    .publish(Arc::new(roster))
                    .await
            );
        }
        client.add_recent_message(&group, id, &hello(), None).await;
        raw.set_sender_key_status(&key, &[(participant, true)])
            .await
            .unwrap();
        if blocked_write {
            raw.put_group_retirement_intent(
                &key,
                &crate::GroupRetirementToken::from_bytes([5; 16]),
            )
            .await
            .unwrap();
        }
        let _held: Vec<_> = (1..RETRY_TASK_CAPACITY)
            .map(|_| client.try_acquire_retry_task_permit().unwrap())
            .collect();
        tokio::time::pause();
        let mut receipt = Box::pin(drive_group_retry(&client, &group, participant, id, false));
        if blocked_write {
            assert!(futures::poll!(&mut receipt).is_pending());
            assert!(!seen.is_empty(), "the receipt itself must start the write");
        }
        if cancel {
            drop(receipt);
        } else {
            tokio::time::timeout(
                crate::send::OWNED_MARKING_WAIT + Duration::from_secs(1),
                receipt,
            )
            .await
            .expect("denied receipt must finish");
        }
        tokio::time::resume();
        assert_eq!(client.pending_retries.lock().unwrap().len(), 0);
        if !matches!(failure, ReceiptStorageFailure::IntentRead) {
            seen.try_recv().expect("the storage call reached the gate");
        }
        if blocked_write {
            assert!(client.try_group_distribution_lock(&group).await.is_none());
            assert!(client.try_acquire_retry_task_permit().is_none());
            unpark.send(()).await.unwrap();
            drop(
                tokio::time::timeout(Duration::from_secs(5), client.lock_group_metadata(&group))
                    .await
                    .unwrap(),
            );
            assert!(raw.get_sender_key_devices(&key).await.unwrap().is_empty());
            assert!(client.try_acquire_retry_task_permit().is_some());
        } else {
            assert_eq!(
                raw.get_sender_key_devices(&key).await.unwrap(),
                vec![(participant.into(), true)]
            );
        }
        assert!(raw.group_retirement_intent(&key).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn delayed_tracking_and_stalled_intent_leave_time_for_departure_evidence() {
        check_delayed_tracking(false).await;
    }

    #[tokio::test]
    async fn departure_after_an_intent_timeout_clears_the_previous_retirement() {
        check_delayed_tracking(true).await;
    }

    async fn check_delayed_tracking(recorded: bool) {
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let raw = probe.backend.clone();
        let (unlock, blocked) = async_channel::bounded(1);
        let (entered, started) = async_channel::bounded(1);
        let (_hold, stalled) = async_channel::bounded(1);
        let (reading, seen) = async_channel::bounded(1);
        probe.gate_method = "get_sender_key_devices";
        probe.gate_once = true;
        probe.gate = Some(blocked);
        probe.entered = Some(entered);
        probe.second_gate_method = "group_retirement_intent";
        probe.second_gate = Some(stalled);
        probe.second_entered = Some(reading);
        probe.fail_before_method = Some(("put_group_metadata", Arc::new(AtomicBool::new(true))));
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        let group = Jid::group("120363000000000332");
        let key = group.to_string();
        let participant = "1555000597@s.whatsapp.net";
        let roster = wacore::client::context::GroupRoutingInfo::new(
            vec![Jid::pn("1555000598")],
            wacore::types::message::AddressingMode::Pn,
        );
        assert!(
            !client
                .lock_group_metadata(&group)
                .await
                .publish(Arc::new(roster))
                .await
        );
        client
            .add_recent_message(&group, "DELAY", &hello(), None)
            .await;
        raw.set_sender_key_status(&key, &[(participant, true)])
            .await
            .unwrap();
        if recorded {
            raw.put_group_retirement_intent(
                &key,
                &crate::GroupRetirementToken::from_bytes([5; 16]),
            )
            .await
            .unwrap();
        }
        tokio::time::pause();
        tokio::time::timeout(
            crate::send::OWNED_MARKING_WAIT + Duration::from_secs(1),
            async {
                tokio::join!(
                    drive_group_retry(&client, &group, participant, "DELAY", false),
                    async {
                        started.recv().await.unwrap();
                        tokio::time::sleep(Duration::from_secs(6)).await;
                        unlock.send(()).await.unwrap();
                    }
                );
            },
        )
        .await
        .unwrap();
        tokio::time::resume();
        seen.try_recv().unwrap();
        assert!(raw.get_sender_key_devices(&key).await.unwrap().is_empty());
        assert!(raw.group_retirement_intent(&key).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn denied_receipt_recovers_a_slow_durable_retirement() {
        use std::time::Duration;
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let raw = probe.backend.clone();
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, seen) = async_channel::bounded(1);
        probe.gate_method = "group_retirement_intent";
        probe.gate_once = true;
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        let group = Jid::group("120363000000000331");
        let key = group.to_string();
        let participant = "1555000597@s.whatsapp.net";
        let id = "SLOW-INTENT";
        client.add_recent_message(&group, id, &hello(), None).await;
        raw.set_sender_key_status(&key, &[(participant, true)])
            .await
            .unwrap();
        raw.put_group_retirement_intent(&key, &crate::GroupRetirementToken::from_bytes([5; 16]))
            .await
            .unwrap();
        tokio::time::pause();
        tokio::time::timeout(crate::send::OWNED_MARKING_WAIT, async {
            tokio::join!(
                drive_group_retry(&client, &group, participant, id, false),
                async {
                    seen.recv().await.unwrap();
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    unpark.send(()).await.unwrap();
                }
            );
        })
        .await
        .unwrap();
        tokio::time::resume();
        assert!(raw.group_retirement_intent(&key).await.unwrap().is_none());
        assert!(raw.get_sender_key_devices(&key).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn dispatched_retry_retires_with_the_last_available_permit() {
        use wacore_binary::builder::NodeBuilder;
        let client = retry_repair_client("last_retirement_slot").await;
        let group = Jid::group("120363000000000333");
        let key = group.to_string();
        let participant = "1555000597@s.whatsapp.net";
        let backend = client.persistence_manager.backend();
        backend
            .set_sender_key_status(&key, &[(participant, true)])
            .await
            .unwrap();
        backend
            .put_group_retirement_intent(&key, &crate::GroupRetirementToken::from_bytes([5; 16]))
            .await
            .unwrap();
        let id = "LAST-SLOT";
        client.add_recent_message(&group, id, &hello(), None).await;
        let _held: Vec<_> = (1..RETRY_TASK_CAPACITY)
            .map(|_| client.try_acquire_retry_task_permit().unwrap())
            .collect();
        let node = NodeBuilder::new("receipt")
            .attr("type", "retry")
            .attr("from", &group)
            .attr("id", id)
            .attr("participant", participant)
            .children([NodeBuilder::new("retry")
                .attr("id", id)
                .attr("count", "1")
                .build()])
            .build();
        client.handle_receipt_inline(crate::test_utils::node_to_owned_ref(&node));
        assert!(client.try_acquire_retry_task_permit().is_none());
        let _released = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.retry_task_permits.acquire_arc(),
        )
        .await
        .unwrap();
        assert!(
            backend
                .group_retirement_intent(&key)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            backend
                .get_sender_key_devices(&key)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn saturated_retry_workers_leave_retirement_pending_for_the_next_receipt() {
        let client = retry_repair_client("saturated_retirement").await;
        let group: Jid = "120363000000000330@g.us".parse().unwrap();
        let key = group.to_string();
        let participant = "1555000597@s.whatsapp.net";
        let backend = client.persistence_manager.backend();
        backend
            .set_sender_key_status(&key, &[(participant, true)])
            .await
            .unwrap();
        backend
            .put_group_retirement_intent(&key, &crate::GroupRetirementToken::from_bytes([5; 16]))
            .await
            .unwrap();
        let mut held: Vec<_> = (0..RETRY_TASK_CAPACITY)
            .map(|_| client.try_acquire_retry_task_permit().unwrap())
            .collect();
        for id in ["SATURATED", "RECOVERED"] {
            client.add_recent_message(&group, id, &hello(), None).await;
            drive_group_retry(&client, &group, participant, id, false).await;
            let pending = held.len() == RETRY_TASK_CAPACITY;
            assert_eq!(
                backend
                    .group_retirement_intent(&key)
                    .await
                    .unwrap()
                    .is_some(),
                pending
            );
            assert_eq!(
                backend
                    .get_sender_key_devices(&key)
                    .await
                    .unwrap()
                    .is_empty(),
                !pending
            );
            assert!(client.try_group_distribution_lock(&group).await.is_some());
            drop(held.pop());
        }
    }

    #[tokio::test]
    async fn tracked_device_does_not_suppress_pending_retirement_on_cold_retry() {
        let client = retry_repair_client("tracked_pending_retirement").await;
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let participant = "15550000022@s.whatsapp.net";
        let key = group.to_string();
        let backend = client.persistence_manager.backend();
        for warm in [true, false] {
            client
                .add_recent_message(&group, "RETIRE-PENDING", &hello(), None)
                .await;
            client
                .persistence_manager
                .set_sender_key_status(&key, &[(participant, warm)])
                .await
                .unwrap();
            backend
                .put_group_retirement_intent(
                    &key,
                    &crate::GroupRetirementToken::from_bytes([5; 16]),
                )
                .await
                .unwrap();
            drive_group_retry(&client, &group, participant, "RETIRE-PENDING", false).await;
            assert!(
                backend
                    .group_retirement_intent(&key)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                client
                    .persistence_manager
                    .get_sender_key_devices(&key)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn history_retry_retirement_requires_agreeing_complete_pn_rosters() {
        use wacore::types::message::AddressingMode;
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let requester = Jid::pn("15550000022");
        let other = Jid::pn("15550000033");
        let notice = synthetic_history_notice_message(&requester);
        let pair = [requester.clone(), requester.clone()];
        let mut metadata = crate::features::GroupMetadata::new(group.clone());
        metadata.addressing_mode = AddressingMode::Pn;
        metadata
            .participants
            .push(crate::features::GroupParticipant::new(other.clone()));
        let mut routing = metadata.clone();
        routing.participant_count = Some(1);
        let confirms = |message: &wa::Message,
                        metadata: &crate::features::GroupMetadata,
                        routing: &crate::features::GroupMetadata| {
            notice_confirms_departure(&group, message, metadata, routing, &pair)
        };
        assert!(!confirms(&notice, &metadata, &routing));
        metadata.participant_count = Some(1);
        assert!(confirms(&notice, &metadata, &routing));
        assert!(!confirms(
            &synthetic_history_notice_message(&other),
            &metadata,
            &routing
        ));
        metadata.participant_count = Some(2);
        assert!(!confirms(&notice, &metadata, &routing));
        metadata.participant_count = Some(1);
        routing.addressing_mode = AddressingMode::Lid;
        assert!(!confirms(&notice, &metadata, &routing));
        routing.addressing_mode = AddressingMode::Pn;
        routing.participant_count = Some(2);
        metadata.participant_count = Some(2);
        metadata
            .participants
            .push(crate::features::GroupParticipant::new(Jid::pn(
                "15550000011",
            )));
        routing.participants.insert(
            0,
            crate::features::GroupParticipant::new(Jid::pn_device("15550000011", 3)),
        );
        assert!(confirms(&notice, &metadata, &routing));
        routing.participants[0] = routing.participants[1].clone();
        assert!(!confirms(&notice, &metadata, &routing));
        routing.participants[0] = crate::features::GroupParticipant::new(requester);
        assert!(!confirms(&notice, &metadata, &routing));
    }

    #[tokio::test]
    async fn cold_history_notice_retires_keys_when_history_confirms_departure() {
        let (client, transport, owner) = setup_history_retry_contract_client(true).await;
        assert_history_departure_retires_keys(client, transport, owner).await;
    }

    #[tokio::test]
    async fn history_retry_retirement_survives_roster_eviction() {
        for persist in [true, false] {
            let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
            probe.noop_group_metadata_put = !persist;
            let config = crate::cache_config::CacheConfig::default()
                .with_group_cache(crate::cache_config::CacheEntryConfig::new(None, 0));
            let (client, transport) =
                crate::test_utils::create_iq_test_client_with_runtime_and_config(
                    Arc::new(probe),
                    Arc::new(crate::runtime_impl::TokioRuntime),
                    config,
                )
                .await;
            let owner = configure_history_retry_contract(&client, true).await;
            assert_history_departure_retires_keys(client, transport, owner).await;
        }
    }

    async fn assert_history_departure_retires_keys(
        client: Arc<Client>,
        transport: Arc<crate::transport::mock::CapturingMockTransport>,
        owner: Jid,
    ) {
        check_history_retirement(client, transport, owner, "15550000033", 2, true).await;
    }

    #[tokio::test]
    async fn history_retry_rejects_different_members_with_equal_counts() {
        let (client, transport, owner) = setup_history_retry_contract_client(true).await;
        check_history_retirement(client, transport, owner, "15550000044", 2, false).await;
    }

    #[tokio::test]
    async fn history_retry_rejects_a_partial_second_roster() {
        let (client, transport, owner) = setup_history_retry_contract_client(true).await;
        check_history_retirement(client, transport, owner, "15550000033", 3, false).await;
    }

    fn cold_history_request(
        client: &Client,
        group: &Jid,
        requester: &Jid,
        id: &str,
    ) -> PreparedRetransmission {
        let message = synthetic_history_notice_message(requester);
        client.note_history_payload(
            group.clone(),
            id.into(),
            HistoryPayloadKind::Notice,
            crate::features::GroupHistoryShareKind::PostJoin {
                newest_timestamp: std::num::NonZeroU64::new(
                    client.runtime.wall_time_secs_u64() - 60,
                )
                .unwrap(),
            },
            &message,
        );
        let mut request = prepared_history_retry(group, requester, message, id);
        request.group_info = Some(RetryRoster::Receipt {
            member: None,
            info: None,
            generation: client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire),
        });
        request
    }

    #[tokio::test]
    async fn public_history_routing_timeout_returns_an_error_without_deferring() {
        for kind in [HistoryPayloadKind::Bundle, HistoryPayloadKind::Notice] {
            let (client, transport, owner) = setup_history_retry_contract_client(true).await;
            let group: Jid = "120363021033254949@g.us".parse().unwrap();
            let requester = Jid::pn("15550000022");
            let id = "HISTORY-PUBLIC-TIMEOUT";
            let now = client.runtime.wall_time_secs_u64();
            let message = match kind {
                HistoryPayloadKind::Bundle => {
                    synthetic_history_bundle_message(&requester, 1, (now - 60) as i64)
                }
                HistoryPayloadKind::Notice => synthetic_history_notice_message(&requester),
            };
            client.note_history_payload(
                group.clone(),
                id.into(),
                kind,
                crate::features::GroupHistoryShareKind::PostJoin {
                    newest_timestamp: std::num::NonZeroU64::new(now - 60).unwrap(),
                },
                &message,
            );
            let key = group.to_string();
            let device = requester.to_string();
            client
                .persistence_manager
                .set_sender_key_status(&key, &[(&device, true)])
                .await
                .unwrap();
            let request = MessageRetransmission::new(
                group.clone(),
                requester.clone(),
                message,
                crate::MessageId::new(id).unwrap(),
                1,
            );
            let sender = client.clone();
            let task = tokio::spawn(async move { sender.retransmit_message(request).await });
            answer_history_iq(&client, &transport, 0, |id| {
                synthetic_history_group_query_response(
                    id,
                    &group,
                    &owner,
                    true,
                    (&requester, Some(now - 30)),
                )
            })
            .await;
            let guard = client.lock_group_metadata(&group).await;
            tokio::time::pause();
            answer_history_iq(
                &client,
                &transport,
                1,
                synthetic_history_group_props_response,
            )
            .await;
            let result = task.await.unwrap();
            tokio::time::resume();
            assert_retry_prepare_error(
                &result.unwrap_err(),
                &RetryPrepareError::HistoryRoutingTimeout.to_string(),
            );
            assert_eq!(client.pending_retries.lock().unwrap().len(), 0);
            drop(guard);
            assert_eq!(transport.sent_count(), 2);
            assert_eq!(
                client
                    .persistence_manager
                    .get_sender_key_devices(&key)
                    .await
                    .unwrap(),
                vec![(device, true)]
            );
        }
    }

    #[tokio::test]
    async fn public_history_notice_preserves_new_delivery_after_a_generation_change() {
        let (client, transport, owner) = setup_history_retry_contract_client(true).await;
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let requester = Jid::pn("15550000022");
        let id = "HISTORY-RECONNECTED";
        let notice = cold_history_request(&client, &group, &requester, id);
        let request = MessageRetransmission::new(
            group.clone(),
            requester.clone(),
            Arc::try_unwrap(notice.message).unwrap(),
            crate::MessageId::new(id).unwrap(),
            1,
        );
        let sender = client.clone();
        let task = tokio::spawn(async move { sender.retransmit_message(request).await });
        let reply = |id: &str| {
            synthetic_history_group_query_response(id, &group, &owner, false, (&requester, None))
        };
        answer_history_iq(&client, &transport, 0, reply).await;
        answer_history_iq(
            &client,
            &transport,
            1,
            synthetic_history_group_props_response,
        )
        .await;
        crate::test_utils::pending_group_query(&transport, 2).await;
        client.advance_generation_for_test(1, std::sync::atomic::Ordering::AcqRel);
        let key = group.to_string();
        let device = requester.to_string();
        client
            .persistence_manager
            .set_sender_key_status(&key, &[(&device, true)])
            .await
            .unwrap();
        answer_history_iq(&client, &transport, 2, reply).await;
        tokio::time::pause();
        let result = task.await.unwrap();
        tokio::time::resume();
        assert!(client.pending_sender_key_cold(&key).is_empty());
        assert_eq!(
            client
                .persistence_manager
                .get_sender_key_devices(&key)
                .await
                .unwrap(),
            vec![(device, true)]
        );
        assert_retry_prepare_error(
            &result.unwrap_err(),
            &RetryPrepareError::HistoryConnectionChanged.to_string(),
        );
        assert_eq!(transport.sent_count(), 3);
    }

    #[tokio::test]
    async fn public_history_notice_cannot_defer_a_mark_under_a_new_generation() {
        for timeout in [false, true] {
            let (client, _, _) = setup_history_retry_contract_client(true).await;
            let group: Jid = "120363021033254949@g.us".parse().unwrap();
            let key = group.to_string();
            let requester = Jid::pn("15550000022");
            let device = requester.to_string();
            let held = client.group_distribution_lock(&group).await;
            tokio::time::pause();
            let generation = client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire);
            let marking = client.mark_forget_sender_key_scoped(
                &key,
                std::slice::from_ref(&requester),
                Some(generation),
            );
            tokio::pin!(marking);
            assert!(futures::poll!(&mut marking).is_pending());
            client.advance_generation_for_test(1, std::sync::atomic::Ordering::AcqRel);
            client
                .persistence_manager
                .set_sender_key_status(&key, &[(&device, true)])
                .await
                .unwrap();
            if timeout {
                tokio::time::advance(
                    crate::send::OWNED_MARKING_WAIT + std::time::Duration::from_secs(1),
                )
                .await;
            } else {
                drop(held);
            }
            let result = marking.await;
            tokio::time::resume();
            assert!(client.pending_sender_key_cold(&key).is_empty());
            assert_eq!(
                client
                    .persistence_manager
                    .get_sender_key_devices(&key)
                    .await
                    .unwrap(),
                vec![(device, true)]
            );
            assert_retry_prepare_error(
                &result.unwrap_err(),
                &RetryPrepareError::HistoryConnectionChanged.to_string(),
            );
        }
    }

    #[tokio::test]
    async fn deferred_history_retry_rechecks_policy_after_lane_timeout() {
        let (client, transport, owner) = setup_history_retry_contract_client(true).await;
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let requester = Jid::pn("15550000022");
        let other = Jid::pn("15550000033");
        let id = "HISTORY-DEFERRED";
        let request = cold_history_request(&client, &group, &requester, id);
        let guard = client.lock_group_metadata(&group).await;
        let sender = client.clone();
        let task = tokio::spawn(async move { sender.retransmit_message_prepared(request).await });
        answer_history_iq(&client, &transport, 0, |id| {
            synthetic_history_group_query_response(id, &group, &owner, false, (&other, None))
        })
        .await;
        tokio::time::pause();
        answer_history_iq(
            &client,
            &transport,
            1,
            synthetic_history_group_props_response,
        )
        .await;
        task.await.unwrap().unwrap();
        tokio::time::resume();
        assert_eq!(client.pending_retries.lock().unwrap().len(), 1);
        drop(guard);
        answer_history_iq(&client, &transport, 2, |id| {
            NodeBuilder::new("iq")
                .attr("type", "error")
                .attr("id", id)
                .attr("from", &group)
                .children([NodeBuilder::new("error").attr("code", "403").build()])
                .build()
        })
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while client.pending_retries.lock().unwrap().len() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(transport.sent_count(), 3);
    }

    async fn check_history_retirement(
        client: Arc<Client>,
        transport: Arc<crate::transport::mock::CapturingMockTransport>,
        owner: Jid,
        second_member: &str,
        second_size: u32,
        retire: bool,
    ) {
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let requester = Jid::pn("15550000022");
        let other = Jid::pn("15550000033");
        let id = "HISTORY-DEPARTURE";
        let request = cold_history_request(&client, &group, &requester, id);
        client
            .persistence_manager
            .set_sender_key_status(&group.to_string(), &[(&other.to_string(), true)])
            .await
            .unwrap();
        let sender = client.clone();
        let task = tokio::spawn(async move { sender.retransmit_message_prepared(request).await });
        let answer = |id: &str| {
            synthetic_history_group_query_response(id, &group, &owner, false, (&other, None))
        };
        answer_history_iq(&client, &transport, 0, answer).await;
        answer_history_iq(
            &client,
            &transport,
            1,
            synthetic_history_group_props_response,
        )
        .await;
        crate::test_utils::pending_group_query(&transport, 2).await;
        let next = client.lock_group_metadata(&group);
        tokio::pin!(next);
        assert!(futures::poll!(&mut next).is_pending());
        answer_history_iq(&client, &transport, 2, |id| {
            let mut response = synthetic_history_group_query_response(
                id,
                &group,
                &owner,
                false,
                (&Jid::pn(second_member), None),
            );
            let Some(NodeContent::Nodes(children)) = &mut response.content else {
                unreachable!()
            };
            children[0].attrs.insert("size", second_size.to_string());
            response
        })
        .await;
        let _next = tokio::time::timeout(std::time::Duration::from_secs(5), next)
            .await
            .unwrap();
        let error = task.await.unwrap().unwrap_err();
        assert_retry_prepare_error(
            &error,
            &RetryPrepareError::HistoryNoticeRequiresGroupMembers.to_string(),
        );
        assert_eq!(transport.sent_count(), 3);
        let devices = client
            .persistence_manager
            .get_sender_key_devices(&group.to_string())
            .await
            .unwrap();
        if retire {
            assert!(devices.is_empty());
        } else {
            assert_eq!(devices, vec![(other.to_string(), true)]);
        }
    }

    #[tokio::test]
    async fn cold_history_notice_does_not_rotate_unrelated_sender_keys() {
        let client = retry_repair_client("retry_cold_notice").await;
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let participant = Jid::pn("15550000022");
        let other = "15550000033@s.whatsapp.net";
        let id = "HISTORY-COLD-NOTICE";
        let owner = Jid::pn("15550000011");
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                owner.clone(),
            )))
            .await;
        let message = synthetic_history_notice_message(&participant);
        let bytes = HistoryPayloadProvenance {
            kind: HistoryPayloadKind::Notice,
            mode: crate::features::GroupHistoryShareKind::DirectAdd,
            owner_pn: Some(owner),
            owner_lid: None,
            payload_digest: None,
        }
        .encode(&message)
        .unwrap();
        client
            .add_recent_message(&group, id, &message, Some(Arc::new(bytes)))
            .await;
        let device = participant.to_string();
        client
            .persistence_manager
            .set_sender_key_status(&group.to_string(), &[(&device, true), (other, true)])
            .await
            .unwrap();
        drive_group_retry(&client, &group, &device, id, false).await;
        let states = client
            .persistence_manager
            .get_sender_key_devices(&group.to_string())
            .await
            .unwrap();
        assert!(states.contains(&(device, false)));
        assert!(states.contains(&(other.to_owned(), true)));
    }

    #[tokio::test]
    async fn cold_own_retry_reads_persisted_lid_addressing_without_a_query() {
        let f = OwnDeviceRetryFixture::new("retry_cold_own").await;
        let transport = install_capturing_roster_socket(&f);
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let info = wacore::client::context::GroupRoutingInfo::new(
            vec![f.own_lid_primary.clone()],
            wacore::types::message::AddressingMode::Lid,
        );
        f.client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&info).unwrap())
            .await
            .unwrap();
        assert!(f.client.get_group_cache().get(&group).await.is_none());
        let request = MessageRetransmission::new(
            group.clone(),
            f.own_phone.clone(),
            hello(),
            crate::MessageId::new("COLD-OWN").unwrap(),
            1,
        );
        f.client.retransmit_message(request).await.unwrap();
        assert_eq!(transport.sent_count(), 1);
        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(
            sent.get()
                .attrs()
                .required_string("addressing_mode")
                .unwrap(),
            "lid"
        );
        assert!(f.client.get_group_cache().get(&group).await.is_none());

        let other = "15550000033@s.whatsapp.net";
        f.client
            .persistence_manager
            .set_sender_key_status(&group.to_string(), &[(other, true)])
            .await
            .unwrap();
        f.client
            .add_recent_message(&group, "COLD-OWN-AUTO", &hello(), None)
            .await;
        drive_retry(
            &f.client,
            &group,
            Some(&f.own_phone),
            "COLD-OWN-AUTO",
            "1",
            false,
            [],
        )
        .await
        .unwrap();
        assert_eq!(transport.sent_count(), 2);
        let sent = crate::test_utils::decode_sent_iq(&transport, 1).await;
        assert_eq!(
            sent.get()
                .attrs()
                .required_string("addressing_mode")
                .unwrap(),
            "lid"
        );
        assert_eq!(
            f.client
                .persistence_manager
                .get_sender_key_devices(&group.to_string())
                .await
                .unwrap(),
            vec![(other.to_owned(), true)]
        );
    }

    #[tokio::test]
    async fn disk_only_roster_cannot_authorize_group_retry() {
        let f = OwnDeviceRetryFixture::new("retry_disk_only").await;
        let transport = install_capturing_roster_socket(&f);
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let id = "DISK-ONLY-ROSTER";
        bind_peer(&f, &group, id, &hello()).await;
        let old = wacore::client::context::GroupRoutingInfo::new(
            vec![f.peer_pn.clone()],
            wacore::types::message::AddressingMode::Pn,
        );
        f.client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&old).unwrap())
            .await
            .unwrap();
        let request = peer_request(&f, &group, hello(), id);
        let error = f.client.retransmit_message(request).await.unwrap_err();
        assert_retry_prepare_error(&error, "not a verified recipient");
        drive_group_retry(&f.client, &group, &f.peer_pn.to_string(), id, false).await;
        assert_eq!(transport.sent_count(), 0);
    }

    #[tokio::test]
    async fn ordinary_external_retry_without_local_roster_denies_without_querying() {
        let f = OwnDeviceRetryFixture::new("retry_cold_external").await;
        let transport = install_capturing_roster_socket(&f);
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let id = "NO-LOCAL-ROSTER";
        bind_peer(&f, &group, id, &hello()).await;
        let request = peer_request(&f, &group, hello(), id);
        let error = f.client.retransmit_message(request).await.unwrap_err();
        assert_retry_prepare_error(&error, "not a verified recipient");
        assert_eq!(transport.sent_count(), 0);
    }

    #[tokio::test]
    async fn retry_roster_rejects_warm_replacement_and_eviction_without_requerying() {
        for replace in [true, false] {
            let f = OwnDeviceRetryFixture::new("warm_roster_race").await;
            let transport = install_capturing_roster_socket(&f);
            let group: Jid = "120363021033254949@g.us".parse().unwrap();
            seed_roster_cache(&f, &group, vec![f.peer_pn.to_non_ad()]).await;
            let client = f.client.clone();
            let chat = group.clone();
            let task = tokio::spawn(async move { client.refresh_retry_roster(&chat, None).await });
            crate::test_utils::decode_sent_iq(&transport, 0).await;
            if replace {
                seed_roster_cache(
                    &f,
                    &group,
                    vec![f.peer_pn.to_non_ad(), Jid::pn("15550000099")],
                )
                .await;
            } else {
                f.client
                    .get_group_cache()
                    .try_invalidate(&group)
                    .await
                    .unwrap();
            }
            answer_group_roster_query(&f.client, &transport, 0, |id| {
                crate::test_utils::routing_full_result(id, &group, &[Jid::pn("15550000099")])
            })
            .await;
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(2), task)
                    .await
                    .unwrap()
                    .unwrap()
                    .is_err()
            );
            assert_eq!(count_group_queries(&transport, 0).await, 1);
        }
    }

    #[tokio::test]
    async fn public_retry_rejects_changed_payload_before_query_or_repair() {
        let f = OwnDeviceRetryFixture::new("retry_mismatched_payload").await;
        let transport = install_capturing_roster_socket(&f);
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let id = "RETRY-MISMATCH";
        let device = f.peer_pn.to_string();
        f.client
            .persistence_manager
            .set_sender_key_status(&group.to_string(), &[(&device, true)])
            .await
            .unwrap();
        bind_peer(&f, &group, id, &hello()).await;
        for freshness in [
            crate::cache::Freshness::CachePreferred,
            crate::cache::Freshness::Refresh,
        ] {
            let request = peer_request(&f, &group, wa::Message::default(), id)
                .with_group_metadata_freshness(freshness);
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                f.client.retransmit_message(request),
            )
            .await
            .unwrap();
            assert_retry_prepare_error(&result.unwrap_err(), "not a verified recipient");
            assert_eq!(transport.sent_count(), 0);
            assert_eq!(
                f.client
                    .persistence_manager
                    .get_sender_key_devices(&group.to_string())
                    .await
                    .unwrap(),
                vec![(device.clone(), true)]
            );
        }
    }

    #[tokio::test]
    async fn stale_positive_roster_denied_after_fresh_negative_consult() {
        let f = OwnDeviceRetryFixture::new("ext_fresh_negative").await;
        let transport = install_capturing_roster_socket(&f);
        let group_jid: Jid = "120363021033254949@g.us".parse().unwrap();
        let group_msg = wa::Message::text("group retry stale roster");
        let message_id = "EXT_FRESH_NEGATIVE";
        bind_peer(&f, &group_jid, message_id, &group_msg).await;
        let baseline = transport.sent_count();
        seed_roster_cache(&f, &group_jid, vec![f.peer_pn.to_non_ad()]).await;
        let prepared = peer_request(&f, &group_jid, group_msg, message_id)
            .with_group_metadata_freshness(crate::cache::Freshness::Refresh);
        let client = Arc::clone(&f.client);
        let task = tokio::spawn(async move { client.retransmit_message(prepared).await });
        let other = Jid::pn("15550000099");
        answer_group_roster_query(&f.client, &transport, baseline, |id| {
            crate::test_utils::routing_full_result(id, &group_jid, &[other])
        })
        .await;
        let result = task.await.unwrap();
        let error = result.expect_err("a fresh roster without the user must deny");
        assert!(
            error.to_string().contains("not a verified recipient"),
            "{error}"
        );
        assert_eq!(
            count_group_queries(&transport, baseline).await,
            1,
            "an explicit refresh queries the group exactly once"
        );
    }

    #[tokio::test]
    async fn stale_positive_roster_denied_when_fresh_consult_fails() {
        let f = OwnDeviceRetryFixture::new("ext_fresh_failure").await;
        let transport = install_capturing_roster_socket(&f);
        let group_jid: Jid = "120363021033254949@g.us".parse().unwrap();
        let group_msg = wa::Message::text("group retry roster failure");
        let message_id = "EXT_FRESH_FAILURE";
        bind_peer(&f, &group_jid, message_id, &group_msg).await;
        let baseline = transport.sent_count();
        seed_roster_cache(&f, &group_jid, vec![f.peer_pn.to_non_ad()]).await;
        let prepared = peer_request(&f, &group_jid, group_msg, message_id)
            .with_group_metadata_freshness(crate::cache::Freshness::Refresh);
        let client = Arc::clone(&f.client);
        let task = tokio::spawn(async move { client.retransmit_message(prepared).await });
        answer_group_roster_query(
            &f.client,
            &transport,
            baseline,
            synthetic_group_roster_error_response,
        )
        .await;
        let result = task.await.unwrap();
        let error = result.expect_err("a failed roster consult must fail closed");
        assert!(
            error.to_string().contains("not a verified recipient"),
            "{error}"
        );
        assert_eq!(
            count_group_queries(&transport, baseline).await,
            1,
            "failed consult is attempted once, with no cache fallback"
        );
    }

    #[tokio::test]
    async fn fresh_positive_consult_allows_despite_stale_negative_roster() {
        let f = OwnDeviceRetryFixture::new("ext_fresh_positive").await;
        let transport = install_capturing_roster_socket(&f);
        let group_jid: Jid = "120363021033254949@g.us".parse().unwrap();
        let group_msg = wa::Message::text("group retry fresh positive");
        let message_id = "EXT_FRESH_POSITIVE";
        bind_peer(&f, &group_jid, message_id, &group_msg).await;
        let baseline = transport.sent_count();
        let waiter = f
            .client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", message_id));
        seed_roster_cache(&f, &group_jid, vec![Jid::pn("15550000099")]).await;
        let prepared = peer_request(&f, &group_jid, group_msg, message_id)
            .with_group_metadata_freshness(crate::cache::Freshness::Refresh);
        let client = Arc::clone(&f.client);
        let peer = f.peer_pn.clone();
        let task = tokio::spawn(async move { client.retransmit_message(prepared).await });
        answer_group_roster_query(&f.client, &transport, baseline, |id| {
            crate::test_utils::routing_full_result(id, &group_jid, &[peer])
        })
        .await;
        task.await.unwrap().unwrap();
        let sent = waiter.await.unwrap();
        assert_eq!(sent.attrs().required_jid("participant").unwrap(), f.peer_pn);
        assert_eq!(
            count_group_queries(&transport, baseline).await,
            1,
            "an allowed explicit refresh queries the group exactly once"
        );
    }

    #[tokio::test]
    async fn external_group_retry_without_evidence_consults_no_roster_source() {
        let f = OwnDeviceRetryFixture::new("ext_fresh_ineligible").await;
        let transport = install_capturing_roster_socket(&f);
        let group_jid: Jid = "120363021033254949@g.us".parse().unwrap();
        let group_msg = wa::Message::text("group retry ineligible");
        let baseline = transport.sent_count();
        seed_roster_cache(&f, &group_jid, vec![f.peer_pn.to_non_ad()]).await;
        let prepared = peer_request(&f, &group_jid, group_msg, "EXT_FRESH_INELIGIBLE")
            .with_group_metadata_freshness(crate::cache::Freshness::Refresh);
        let result = f.client.retransmit_message(prepared).await;
        let error = result.expect_err("no bound evidence must deny before any consult");
        assert!(
            error.to_string().contains("not a verified recipient"),
            "{error}"
        );
        assert_eq!(
            count_group_queries(&transport, baseline).await,
            0,
            "ineligible request must not consult the roster source"
        );
    }

    #[tokio::test]
    async fn cache_change_during_roster_resolution_is_not_authoritative_proof() {
        let f = OwnDeviceRetryFixture::new("ext_roster_provenance").await;
        let transport = install_capturing_roster_socket(&f);
        let group_jid: Jid = "120363021033254949@g.us".parse().unwrap();
        let baseline = transport.sent_count();
        let client = Arc::clone(&f.client);
        let fetch_group = group_jid.clone();
        let task =
            tokio::spawn(async move { client.refresh_retry_roster(&fetch_group, None).await });
        // Observing the query frame proves the fetch entered its consult
        // branch. Changing the cache now, while it is parked on the reply,
        // must not turn the inserted roster into the result.
        let query_id = crate::test_utils::pending_group_query(&transport, baseline).await;
        seed_roster_cache(&f, &group_jid, vec![f.peer_pn.to_non_ad()]).await;
        let other = Jid::pn("15550000099");
        crate::test_utils::answer_iq(
            &f.client,
            &query_id,
            &crate::test_utils::routing_full_result(
                &query_id,
                &group_jid,
                std::slice::from_ref(&other),
            ),
        )
        .await;
        let info = task
            .await
            .unwrap()
            .expect("a completed consult must return the server answer");
        assert_eq!(
            info.participants,
            vec![other],
            "the mid-resolution cache insert must not become the result"
        );
    }

    async fn assert_early_receipt_waits_for_pending_audience_write(
        client: &Arc<Client>,
        write_before_release: bool,
    ) {
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Poll};
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let device: Jid = "10001:2@s.whatsapp.net".parse().unwrap();
        let message = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("early".into());
            proto
        };
        let plain = waproto::codec::message_to_vec(&message);

        client.wait_for_audience_commit(&group, "EARLY001").await;
        // Reservation itself locks the gate: pending is sticky from
        // this moment, before any writer task is scheduled.
        let permit = client
            .reserve_audience_permit(
                &group,
                "EARLY001",
                audience_charge(plain.len(), std::slice::from_ref(&device).iter(), false),
            )
            .unwrap();
        let waiter_client = Arc::clone(client);
        let waiter_group = group.clone();
        let mut waiter = tokio::spawn(async move {
            waiter_client
                .wait_for_audience_commit(&waiter_group, "EARLY001")
                .await;
            waiter_client
                .recent_message_bytes(&waiter_group, "EARLY001")
                .await
        });
        // Deterministic pending check: one poll cannot complete
        // while the writer holds the gate.
        futures::future::poll_fn(
            |cx: &mut Context<'_>| match Pin::new(&mut waiter).poll(cx) {
                Poll::Pending => Poll::Ready(()),
                Poll::Ready(_) => Poll::Pending,
            },
        )
        .await;

        // The writer/owner takes the guard, writes, and only then
        // releases readers by dropping the permit. Readers never
        // conclude or remove the entry.
        let held = permit
            .take_guard()
            .expect("guard held by the reserved permit");
        assert!(
            permit.take_guard().is_none(),
            "only the claim holder may write"
        );
        if write_before_release {
            assert!(
                client
                    .store_group_audience_record(&group, "EARLY001", &plain, &[device])
                    .await
            );
        }
        drop(held);
        drop(permit);
        let seen = waiter.await.unwrap();
        if write_before_release {
            let seen = seen.expect("record visible after the gated write");
            assert_eq!(strip_group_audience(&seen), Some(plain.as_slice()));
        } else {
            assert!(seen.is_none(), "failed write leaves no record");
        }
        let registry = client.history_payload_registry();
        assert!(registry.lock().unwrap().audience_committing.is_empty());
    }

    #[tokio::test]
    async fn early_receipt_waits_for_pending_audience_write_with_l1() {
        let client = retry_repair_client("audience_commit_l1").await;
        assert_early_receipt_waits_for_pending_audience_write(&client, true).await;
    }

    #[tokio::test]
    async fn early_receipt_waits_for_pending_audience_write_without_l1() {
        let client = crate::test_utils::create_test_client().await;
        assert_early_receipt_waits_for_pending_audience_write(&client, true).await;
    }

    #[tokio::test]
    async fn audience_commit_release_without_write_leaves_record_absent() {
        let client = crate::test_utils::create_test_client().await;
        assert_early_receipt_waits_for_pending_audience_write(&client, false).await;
    }

    #[tokio::test]
    async fn audience_commit_wait_timeout_fails_closed_and_cleans_up() {
        let client = crate::test_utils::create_test_client().await;
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let permit = client
            .reserve_audience_permit(&group, "TIMEOUT001", 1)
            .unwrap();
        assert!(
            !client
                .wait_for_audience_commit_with(
                    &group,
                    "TIMEOUT001",
                    std::time::Duration::from_millis(50),
                )
                .await,
            "budget expiry must report unsettled so callers deny"
        );
        assert!(
            client
                .recent_message_bytes(&group, "TIMEOUT001")
                .await
                .is_none()
        );
        assert!(
            permit.take_guard().is_some(),
            "guard still held by the permit after reader timeout"
        );
        drop(permit);
        assert!(
            client
                .history_payload_registry()
                .lock()
                .unwrap()
                .audience_committing
                .is_empty()
        );
    }

    #[tokio::test]
    async fn audience_writer_holds_capacity_until_backend_write_completes() {
        use std::sync::Arc;
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "store_sent_message";
        probe.gate_once = true;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let (client, _) = crate::test_utils::create_iq_test_client_with_backend(backend).await;
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let device: Jid = "10001:2@s.whatsapp.net".parse().unwrap();
        let message = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("gated write".into());
            proto
        };
        let plain = waproto::codec::message_to_vec(&message);

        let mut filler = Vec::new();
        for i in 0..(AUDIENCE_PERMIT_MAX_COUNT - 1) {
            filler.push(
                client
                    .reserve_audience_permit(&group, &format!("FILL{i}"), 1)
                    .unwrap(),
            );
        }
        let permit = client
            .reserve_audience_permit(
                &group,
                "GATED001",
                audience_charge(plain.len(), std::slice::from_ref(&device).iter(), false),
            )
            .unwrap();
        assert!(matches!(
            client.reserve_audience_permit(&group, "SATX", 1),
            Err(AudienceCapacityUnavailable)
        ));

        let held = permit.take_guard().expect("writer claim");
        let writer_client = Arc::clone(&client);
        let writer_group = group.clone();
        let writer_plain = plain.clone();
        let writer = tokio::spawn(async move {
            let _held = held;
            let _permit = permit;
            writer_client
                .store_group_audience_record(&writer_group, "GATED001", &writer_plain, &[device])
                .await
        });
        entered_rx.recv().await.unwrap();
        assert!(
            matches!(
                client.reserve_audience_permit(&group, "SATX", 1),
                Err(AudienceCapacityUnavailable)
            ),
            "capacity stays reserved while the backend write is parked"
        );
        release_tx.send(()).await.unwrap();
        assert!(writer.await.unwrap(), "gated write completes after release");
        assert!(
            client.reserve_audience_permit(&group, "SATX", 1).is_ok(),
            "capacity returns only after the write finished"
        );
        drop(filler);
    }

    #[tokio::test]
    async fn audience_writer_failure_after_backend_block_releases_capacity() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let failing = Arc::new(AtomicBool::new(false));
        probe.gate_method = "store_sent_message";
        probe.gate_once = true;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        probe.fail_before_method = Some(("store_sent_message", Arc::clone(&failing)));
        let backend: Arc<dyn wacore::store::traits::Backend> = Arc::new(probe);
        let (client, _) = crate::test_utils::create_iq_test_client_with_backend(backend).await;
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let device: Jid = "10001:2@s.whatsapp.net".parse().unwrap();
        let message = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("gated failure".into());
            proto
        };
        let plain = waproto::codec::message_to_vec(&message);

        let mut filler = Vec::new();
        for i in 0..(AUDIENCE_PERMIT_MAX_COUNT - 1) {
            filler.push(
                client
                    .reserve_audience_permit(&group, &format!("FILL{i}"), 1)
                    .unwrap(),
            );
        }
        let permit = client
            .reserve_audience_permit(
                &group,
                "GATEDFAIL001",
                audience_charge(plain.len(), std::slice::from_ref(&device).iter(), false),
            )
            .unwrap();
        let held = permit.take_guard().expect("writer claim");
        let writer_client = Arc::clone(&client);
        let writer_group = group.clone();
        let writer_plain = plain.clone();
        let writer = tokio::spawn(async move {
            let _held = held;
            let _permit = permit;
            writer_client
                .store_group_audience_record(
                    &writer_group,
                    "GATEDFAIL001",
                    &writer_plain,
                    &[device],
                )
                .await
        });
        entered_rx.recv().await.unwrap();
        assert!(matches!(
            client.reserve_audience_permit(&group, "SATX", 1),
            Err(AudienceCapacityUnavailable)
        ));
        failing.store(true, Ordering::SeqCst);
        release_tx.send(()).await.unwrap();
        assert!(!writer.await.unwrap(), "blocked backend write fails");
        assert!(
            client.reserve_audience_permit(&group, "SATX", 1).is_ok(),
            "capacity returns only after the failed write finished"
        );
        assert!(
            client
                .lookup_retry_record(&group, "GATEDFAIL001", false)
                .await
                .is_none(),
            "failure leaves no record to authorize from"
        );
        drop(filler);
    }

    #[tokio::test]
    async fn audience_guard_reads_recover_poisoned_registry_lock() {
        let client = crate::test_utils::create_test_client().await;
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let permit = client
            .reserve_audience_permit(&group, "POISON001", 1)
            .unwrap();

        let registry = Arc::clone(client.history_payload_registry());
        let poisoned = std::thread::spawn(move || {
            let _live = registry.lock().unwrap();
            panic!("synthetic poison");
        });
        assert!(poisoned.join().is_err());

        assert!(
            client.has_audience_commit(&group, "POISON001"),
            "poisoned lock must read as pending, never as absent"
        );
        assert!(
            !client
                .wait_for_audience_commit_with(
                    &group,
                    "POISON001",
                    std::time::Duration::from_millis(50),
                )
                .await,
            "poisoned lock must not report settled while the permit is held"
        );
        drop(permit);
        assert!(
            client
                .wait_for_audience_commit_with(
                    &group,
                    "POISON001",
                    std::time::Duration::from_millis(50),
                )
                .await,
            "settled once the owner drops the guard"
        );
        assert!(
            !client.has_audience_commit(&group, "POISON001"),
            "recovered cleanup removes the marker itself, not just the lock"
        );
        let reserve_same_key = client
            .reserve_audience_permit(&group, "POISON001", AUDIENCE_PERMIT_MAX_BYTES)
            .unwrap();
        drop(reserve_same_key);
    }

    #[tokio::test]
    async fn recent_message_cache_insert_and_take() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        // Enable L1 cache so MockBackend (which doesn't persist) works for this test
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        let (client, _sync_rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm.clone())
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .with_cache_config(config)
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let chat: Jid = "120363021033254949@g.us"
            .parse()
            .expect("test JID should be valid");
        let msg_id = "ABC123".to_string();
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hello".into());
            proto
        };

        // Insert via the new async API
        client.add_recent_message(&chat, &msg_id, &msg, None).await;

        // First take should return and remove it from cache
        let taken = client.take_recent_message(&chat, &msg_id).await;
        assert!(taken.is_some());
        let (msg, alt_chat) = taken.unwrap();
        assert!(alt_chat.is_none(), "primary key should match");
        assert_eq!(msg.conversation.as_deref(), Some("hello"));

        // Second take should return None
        let taken_again = client.take_recent_message(&chat, &msg_id).await;
        assert!(taken_again.is_none());
    }

    /// DB-only path (no L1 cache, capacity 0 -- the harness/default): the wave
    /// that resolves the chat directly and stores the caller's borrowed id must
    /// still round-trip through the backend, so take_recent_message finds it.
    #[tokio::test]
    async fn recent_message_db_only_round_trip() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        // Capacity 0 keeps the L1 cache off, so the store + retrieve goes through
        // the backend -- exactly the DB-only branch add_recent_message took.
        let config = crate::cache_config::CacheConfig::default();
        assert_eq!(
            config.recent_messages.capacity, 0,
            "this test asserts the DB-only (capacity 0) path"
        );
        let (client, _sync_rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm.clone())
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .with_cache_config(config)
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let chat: Jid = "120363021033254949@g.us"
            .parse()
            .expect("test JID should be valid");
        let msg_id = "DBONLY1".to_string();
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("db-only".into());
            proto
        };

        client.add_recent_message(&chat, &msg_id, &msg, None).await;

        let taken = client.take_recent_message(&chat, &msg_id).await;
        assert!(
            taken.is_some(),
            "a DB-only stored message must be retrievable from the backend"
        );
        let (got, _alt) = taken.unwrap();
        assert_eq!(got.conversation.as_deref(), Some("db-only"));

        let again = client.take_recent_message(&chat, &msg_id).await;
        assert!(again.is_none(), "take consumes the DB-only message");
    }

    #[tokio::test]
    async fn peek_recent_message_does_not_consume() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        let (client, _sync_rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm.clone())
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .with_cache_config(config)
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let chat: Jid = "120363021033254949@g.us".parse().unwrap();
        let msg_id = "PEEK1".to_string();
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };
        client.add_recent_message(&chat, &msg_id, &msg, None).await;

        // Peeking twice both return the message and leave it in the cache...
        for _ in 0..2 {
            let peeked = client.peek_recent_message(&chat, &msg_id).await;
            let (m, alt) = peeked.expect("peek should find the cached message");
            assert!(alt.is_none());
            assert_eq!(m.conversation.as_deref(), Some("hi"));
        }
        // ...so a subsequent take still finds it (peek didn't remove it).
        assert!(client.take_recent_message(&chat, &msg_id).await.is_some());
    }

    #[test]
    fn get_bytes_content_extracts_bytes() {
        use wacore_binary::{Attrs, Node};

        // Test with bytes content
        let node = Node {
            tag: Cow::Borrowed("test"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Bytes(vec![1, 2, 3, 4])),
        };
        assert_eq!(get_bytes_content(&node), Some(&[1, 2, 3, 4][..]));

        // Test with string content (should return None)
        let node_str = Node {
            tag: Cow::Borrowed("test"),
            attrs: Attrs::new(),
            content: Some(NodeContent::String("hello".into())),
        };
        assert_eq!(get_bytes_content(&node_str), None);

        // Test with no content
        let node_empty = Node {
            tag: Cow::Borrowed("test"),
            attrs: Attrs::new(),
            content: None,
        };
        assert_eq!(get_bytes_content(&node_empty), None);
    }

    #[test]
    fn peer_detection_logic() {
        let our_jid = Jid::pn("559911112222");
        let peer_jid = Jid::pn_device("559911112222", 1);
        let other_jid = Jid::pn("559933334444");

        assert_eq!(our_jid.user, peer_jid.user);
        assert_ne!(our_jid.user, other_jid.user);
    }

    /// Integration test for retry receipt attribute logic.
    /// Tests the fix for lost device sync messages (AC7B18EBD4445BFC55C0EA3CF9F913F8 case).
    /// Matches WhatsApp Web's sendRetryReceipt: if (to.isUser()) { if (isMeAccount(to)) { ... } }
    #[test]
    fn retry_receipt_attributes_for_device_sync_vs_peer_vs_group() {
        use wacore::types::message::{MessageCategory, MessageInfo, MessageSource};
        use wacore_binary::builder::NodeBuilder;

        let our_pn = Jid::pn("559999999999");
        let our_lid = Jid::lid("100000000000001");

        fn build_retry_receipt(info: &MessageInfo, our_pn: &Jid, our_lid: &Jid) -> Node {
            // Mirror production routing: groups → chat JID, DMs → sender JID
            let receipt_to = if info.source.is_group {
                &info.source.chat
            } else {
                &info.source.sender
            };
            let mut builder = NodeBuilder::new("receipt")
                .attr("to", receipt_to)
                .attr("id", info.id.clone())
                .attr("type", "retry");

            if info.source.is_group {
                builder = builder.attr("participant", &info.source.sender);
            }

            if !info.source.is_group {
                let is_from_own_account = info.source.sender.is_same_user_as(our_pn)
                    || info.source.sender.is_same_user_as(our_lid);

                if is_from_own_account {
                    if info.category == MessageCategory::Peer {
                        builder = builder.attr("category", MessageCategory::Peer.as_str());
                    } else {
                        let recipient = info.source.recipient.as_ref().unwrap_or(&info.source.chat);
                        builder = builder.attr("recipient", recipient);
                    }
                }
            }

            builder.build()
        }

        // Case 1: Device sync DM
        let recipient_lid = Jid::lid("200000000000002");
        let device_sync_info = MessageInfo {
            id: "DEVICE_SYNC_MSG_001".into(),
            source: MessageSource {
                chat: recipient_lid.clone(),
                sender: our_lid.clone(),
                is_from_me: true,
                is_group: false,
                recipient: Some(recipient_lid.clone()),
                ..Default::default()
            },
            category: MessageCategory::default(),
            ..Default::default()
        };

        let node = build_retry_receipt(&device_sync_info, &our_pn, &our_lid);
        assert_eq!(
            node.attrs
                .get("recipient")
                .map(|v| v == "200000000000002@lid"),
            Some(true),
            "Device sync DM should include recipient"
        );
        assert!(
            node.attrs.get("category").is_none(),
            "Device sync DM should NOT have category=peer"
        );
        assert!(
            node.attrs.get("participant").is_none(),
            "DM should NOT have participant"
        );

        // Case 2: Peer DM with category="peer"
        let other_pn = Jid::pn("551188888888");
        let peer_info = MessageInfo {
            id: "PEER123".into(),
            source: MessageSource {
                chat: other_pn.clone(),
                sender: our_pn.clone(),
                is_from_me: true,
                is_group: false,
                recipient: None,
                ..Default::default()
            },
            category: MessageCategory::Peer,
            ..Default::default()
        };

        let node = build_retry_receipt(&peer_info, &our_pn, &our_lid);
        assert_eq!(
            node.attrs.get("category").map(|v| v == "peer"),
            Some(true),
            "Peer DM should have category=peer"
        );
        assert!(
            node.attrs.get("recipient").is_none(),
            "Peer DM should NOT have recipient"
        );

        // Case 3: Group message from our own account
        let group_info = MessageInfo {
            id: "GROUP123".into(),
            source: MessageSource {
                chat: "123456789@g.us".parse().unwrap(),
                sender: our_lid.clone(),
                is_from_me: true,
                is_group: true,
                recipient: None,
                ..Default::default()
            },
            category: MessageCategory::default(),
            ..Default::default()
        };

        let node = build_retry_receipt(&group_info, &our_pn, &our_lid);
        assert!(
            node.attrs.get("participant").is_some(),
            "Group should have participant"
        );
        assert!(
            node.attrs.get("category").is_none(),
            "Group should NOT have category"
        );
        assert!(
            node.attrs.get("recipient").is_none(),
            "Group should NOT have recipient"
        );

        // Case 4: DM from someone else
        let other_dm_info = MessageInfo {
            id: "OTHER123".into(),
            source: MessageSource {
                chat: other_pn.clone(),
                sender: other_pn.clone(),
                is_from_me: false,
                is_group: false,
                recipient: None,
                ..Default::default()
            },
            category: MessageCategory::default(),
            ..Default::default()
        };

        let node = build_retry_receipt(&other_dm_info, &our_pn, &our_lid);
        assert!(
            node.attrs.get("category").is_none(),
            "DM from other should NOT have category"
        );
        assert!(
            node.attrs.get("recipient").is_none(),
            "DM from other should NOT have recipient"
        );
    }

    #[test]
    fn prekey_id_parsing() {
        // PreKey IDs are 3 bytes big-endian
        let id_bytes = [0x01, 0x02, 0x03];
        let prekey_id = u32::from_be_bytes([0, id_bytes[0], id_bytes[1], id_bytes[2]]);
        assert_eq!(prekey_id, 0x00010203);

        // Signed prekey IDs follow the same format
        let skey_id_bytes = [0xFF, 0xFE, 0xFD];
        let skey_id = u32::from_be_bytes([0, skey_id_bytes[0], skey_id_bytes[1], skey_id_bytes[2]]);
        assert_eq!(skey_id, 0x00FFFEFD);
    }

    #[tokio::test]
    async fn base_key_store_operations() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;

        let address = "12345.0:1";
        let msg_id = "ABC123";
        let base_key = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10];

        // Initially, has_same_base_key should return false (no saved key)
        let result = backend.has_same_base_key(address, msg_id, &base_key).await;
        assert!(result.is_ok());
        assert!(!result.unwrap());

        // Save the base key
        let save_result = backend.save_base_key(address, msg_id, &base_key).await;
        assert!(save_result.is_ok());

        // Same key should now match (collision detected)
        let result = backend.has_same_base_key(address, msg_id, &base_key).await;
        assert!(result.is_ok());
        assert!(result.unwrap());

        // Different key should NOT match (no collision)
        let different_key = vec![10, 9, 8, 7, 6, 5, 4, 3, 2, 1];
        let result = backend
            .has_same_base_key(address, msg_id, &different_key)
            .await;
        assert!(result.is_ok());
        assert!(!result.unwrap());

        // Delete the base key
        let delete_result = backend.delete_base_key(address, msg_id).await;
        assert!(delete_result.is_ok());

        // After deletion, has_same_base_key should return false
        let result = backend.has_same_base_key(address, msg_id, &base_key).await;
        assert!(result.is_ok());
        assert!(!result.unwrap());
    }

    #[tokio::test]
    async fn base_key_store_upsert() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;

        let address = "12345.0:1";
        let msg_id = "MSG001";
        let first_key = vec![1, 2, 3];
        let second_key = vec![4, 5, 6];

        // Save first key
        backend
            .save_base_key(address, msg_id, &first_key)
            .await
            .unwrap();
        assert!(
            backend
                .has_same_base_key(address, msg_id, &first_key)
                .await
                .unwrap()
        );
        assert!(
            !backend
                .has_same_base_key(address, msg_id, &second_key)
                .await
                .unwrap()
        );

        // Save second key (upsert should replace)
        backend
            .save_base_key(address, msg_id, &second_key)
            .await
            .unwrap();
        assert!(
            !backend
                .has_same_base_key(address, msg_id, &first_key)
                .await
                .unwrap()
        );
        assert!(
            backend
                .has_same_base_key(address, msg_id, &second_key)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn base_key_store_multiple_messages() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;

        let address = "12345.0:1";
        let msg_id_1 = "MSG001";
        let msg_id_2 = "MSG002";
        let key_1 = vec![1, 2, 3];
        let key_2 = vec![4, 5, 6];

        // Save keys for different messages
        backend
            .save_base_key(address, msg_id_1, &key_1)
            .await
            .unwrap();
        backend
            .save_base_key(address, msg_id_2, &key_2)
            .await
            .unwrap();

        // Each message should have its own key
        assert!(
            backend
                .has_same_base_key(address, msg_id_1, &key_1)
                .await
                .unwrap()
        );
        assert!(
            !backend
                .has_same_base_key(address, msg_id_1, &key_2)
                .await
                .unwrap()
        );
        assert!(
            !backend
                .has_same_base_key(address, msg_id_2, &key_1)
                .await
                .unwrap()
        );
        assert!(
            backend
                .has_same_base_key(address, msg_id_2, &key_2)
                .await
                .unwrap()
        );

        // Delete one message's key, other should remain
        backend.delete_base_key(address, msg_id_1).await.unwrap();
        assert!(
            !backend
                .has_same_base_key(address, msg_id_1, &key_1)
                .await
                .unwrap()
        );
        assert!(
            backend
                .has_same_base_key(address, msg_id_2, &key_2)
                .await
                .unwrap()
        );
    }

    /// Build a minimal `<receipt>` Node representing an incoming retry receipt
    /// without `<keys>`. Used by tests that exercise the no-bundle path of
    /// `reconcile_retry_session`.
    fn build_retry_receipt_without_keys() -> Node {
        use wacore_binary::builder::NodeBuilder;
        NodeBuilder::new("receipt").build()
    }

    /// Build a `<receipt>` with a `<registration>` child carrying `reg_id` (big
    /// endian). Used to exercise the reg-ID-mismatch branch without a full
    /// `<keys>` bundle.
    fn build_retry_receipt_with_registration(reg_id: u32) -> Node {
        use wacore_binary::builder::NodeBuilder;
        NodeBuilder::new("receipt")
            .children([NodeBuilder::new("registration")
                .bytes(reg_id.to_be_bytes().to_vec())
                .build()])
            .build()
    }

    // Produces a parseable SessionRecord so peek_session succeeds and
    // alice_base_key/remote_registration_id return meaningful values.
    fn valid_serialized_session(remote_regid: u32, base_key: Vec<u8>) -> Vec<u8> {
        crate::test_utils::synthetic_serialized_session(remote_regid, Some(&base_key))
    }

    /// WA Web compliance: at retry #1 with no `<keys>`, `updateLocalSignalSession`
    /// does NOT delete the session. Previously the Rust DM path unconditionally
    /// deleted on every retry — this regressed legitimate sessions and forced
    /// unnecessary prekey bundle fetches.
    /// Ref: `WAWeb/Update/LocalSignalSession.js` (no delete on retry==1)
    #[tokio::test]
    async fn reconcile_retry_session_preserves_dm_session_at_retry_1() {
        let client =
            crate::test_utils::create_test_client_with_failing_http("retry_preserve_retry_1").await;
        let user = "100000000000088".to_string();
        let resolved_jid = Jid::lid_device(user.clone(), 33);

        let backend = client.persistence_manager.backend();
        let device_0 = Jid::lid_device(user.clone(), 0).to_protocol_address();
        let device_33 = Jid::lid_device(user, 33).to_protocol_address();

        // Real serializable SessionRecords — peek_session must return Some(...)
        // so the function reaches the base-key branch at retry==1 and exercises
        // the "no delete" rule. Invalid bytes would short-circuit via .ok().flatten().
        let session_bytes_33 = valid_serialized_session(4242, vec![0xAA; 32]);
        let session_bytes_0 = valid_serialized_session(4243, vec![0xBB; 32]);
        backend
            .put_session(device_0.as_str(), &session_bytes_0)
            .await
            .unwrap();
        backend
            .put_session(device_33.as_str(), &session_bytes_33)
            .await
            .unwrap();

        let node = build_retry_receipt_without_keys();
        let node_ref = node.as_node_ref();
        client
            .reconcile_retry_session(
                &resolved_jid,
                "MSG-RETRY-1",
                1,
                &node_ref,
                RetrySessionPolicy::AllowPq,
            )
            .await;
        client.flush_signal_cache().await.unwrap();

        assert!(
            backend
                .get_session(device_0.as_str())
                .await
                .unwrap()
                .is_some(),
            "non-requesting device session must be preserved"
        );
        assert!(
            backend
                .get_session(device_33.as_str())
                .await
                .unwrap()
                .is_some(),
            "requesting device session with valid record must be preserved at retry #1"
        );
    }

    /// Production scenario from debug-1776271138: peer sends retry receipt
    /// without `<keys>` but with `<registration>` whose reg_id differs from
    /// our stored session. WA Web deletes the session (LocalSignalSession.js
    /// L52-65) so the next ensureE2ESessions fetches a fresh bundle.
    #[tokio::test]
    async fn reconcile_retry_session_deletes_on_regid_mismatch() {
        let client =
            crate::test_utils::create_test_client_with_failing_http("retry_regid_mismatch").await;
        let resolved_jid = Jid::lid_device("100000000000099".to_string(), 17);
        let signal_address = resolved_jid.to_protocol_address();
        let backend = client.persistence_manager.backend();

        let stored_regid = 4242u32;
        let session_bytes = valid_serialized_session(stored_regid, vec![0xAA; 32]);
        backend
            .put_session(signal_address.as_str(), &session_bytes)
            .await
            .unwrap();

        let received_regid = 0xDEAD_BEEFu32;
        assert_ne!(stored_regid, received_regid);
        let node = build_retry_receipt_with_registration(received_regid);
        let node_ref = node.as_node_ref();
        client
            .reconcile_retry_session(
                &resolved_jid,
                "MSG-REGID",
                1,
                &node_ref,
                RetrySessionPolicy::AllowPq,
            )
            .await;
        client.flush_signal_cache().await.unwrap();

        assert!(
            backend
                .get_session(signal_address.as_str())
                .await
                .unwrap()
                .is_none(),
            "session must be deleted when retry has no keys and reg IDs differ"
        );
    }

    /// Unparseable session bytes: peek_session returns None via .ok().flatten(),
    /// so every branch that dereferences a session is skipped. Verifies we
    /// don't panic or re-process stale bytes when the record can't decode.
    #[tokio::test]
    async fn reconcile_retry_session_handles_unparseable_session_gracefully() {
        let client =
            crate::test_utils::create_test_client_with_failing_http("retry_unparseable_session")
                .await;
        let resolved_jid = Jid::lid_device("100000000000099".to_string(), 17);
        let signal_address = resolved_jid.to_protocol_address();
        let backend = client.persistence_manager.backend();

        backend
            .put_session(signal_address.as_str(), b"invalid-session")
            .await
            .unwrap();

        let node = build_retry_receipt_with_registration(0xDEAD_BEEF);
        let node_ref = node.as_node_ref();
        client
            .reconcile_retry_session(
                &resolved_jid,
                "MSG-REGID",
                1,
                &node_ref,
                RetrySessionPolicy::AllowPq,
            )
            .await;
        client.flush_signal_cache().await.unwrap();

        assert!(
            backend
                .get_session(signal_address.as_str())
                .await
                .unwrap()
                .is_some(),
            "unparseable bytes skip every branch; nothing should delete them"
        );
    }

    /// Verify the function is a safe no-op when there is no session at all.
    /// This is the common case for retries from devices we haven't messaged
    /// yet (e.g., a new companion device).
    #[tokio::test]
    async fn reconcile_retry_session_no_session_is_noop() {
        let client =
            crate::test_utils::create_test_client_with_failing_http("retry_no_session").await;
        let resolved_jid = Jid::lid_device("100000000000199".to_string(), 42);
        let node = build_retry_receipt_without_keys();
        let node_ref = node.as_node_ref();
        client
            .reconcile_retry_session(
                &resolved_jid,
                "MSG-NOSESS",
                1,
                &node_ref,
                RetrySessionPolicy::AllowPq,
            )
            .await;
    }

    /// The retry==1 short-circuit holds for a session reached through the
    /// group/status route: the routine takes no chat info, so every route lands
    /// on the same branch and none of them may delete at retry #1.
    #[tokio::test]
    async fn reconcile_retry_session_preserves_group_session_at_retry_1() {
        let client =
            crate::test_utils::create_test_client_with_failing_http("retry_group_preserve").await;
        let resolved_jid = Jid::lid_device("100000000000088".to_string(), 33);
        let signal_address = resolved_jid.to_protocol_address();
        let backend = client.persistence_manager.backend();

        let session_bytes = valid_serialized_session(9999, vec![0xCC; 32]);
        backend
            .put_session(signal_address.as_str(), &session_bytes)
            .await
            .unwrap();

        let node = build_retry_receipt_without_keys();
        let node_ref = node.as_node_ref();
        client
            .reconcile_retry_session(
                &resolved_jid,
                "MSG-GRP-1",
                1,
                &node_ref,
                RetrySessionPolicy::AllowPq,
            )
            .await;
        client.flush_signal_cache().await.unwrap();

        assert!(
            backend
                .get_session(signal_address.as_str())
                .await
                .unwrap()
                .is_some(),
            "group retry at #1 should not delete the session"
        );
    }

    /// The cold mark applies to the namespace the session was resolved into, not
    /// the namespace the receipt arrived in: a PN requester resolved to LID must
    /// cool the LID row and leave the PN row alone.
    #[tokio::test]
    async fn fresh_skdm_mark_cools_resolved_sender_key_namespace() {
        let client = crate::test_utils::create_test_client_with_failing_http(
            "retry_sender_key_resolved_namespace",
        )
        .await;
        let group = "120363000000000006@g.us";
        let requester_pn: Jid = "12025550108:33@s.whatsapp.net".parse().unwrap();
        let resolved_lid: Jid = "100000000000088:33@lid".parse().unwrap();
        client
            .persistence_manager
            .set_sender_key_status(
                group,
                &[
                    ("12025550108:33@s.whatsapp.net", true),
                    ("100000000000088:33@lid", true),
                ],
            )
            .await
            .unwrap();

        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        let cached = client
            .sender_key_device_cache
            .get_or_init(group, async {
                Arc::new(crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&rows))
            })
            .await;

        let info = RetryChatInfo {
            chat: group.parse().unwrap(),
            requester: requester_pn,
            original_from: group.parse().unwrap(),
            recipient: None,
            is_bot: false,
            is_fbid_bot_retry: false,
        };
        client
            .mark_requester_for_fresh_skdm(
                &info,
                &resolved_lid,
                Some(&wacore::client::context::GroupRoutingInfo::new(
                    Vec::new(),
                    wacore::types::message::AddressingMode::Lid,
                )),
            )
            .await;

        assert_eq!(cached.device_has_key("100000000000088", 33), Some(false));
        assert_eq!(cached.device_has_key("12025550108", 33), Some(true));
        let persisted = crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(
            &client
                .persistence_manager
                .get_sender_key_devices(group)
                .await
                .unwrap(),
        );
        assert_eq!(persisted.device_has_key("100000000000088", 33), Some(false));
        assert_eq!(persisted.device_has_key("12025550108", 33), Some(true));
    }

    #[tokio::test]
    async fn status_retransmission_resolution_is_cache_aside_with_pn_fallback() {
        let client = crate::test_utils::create_test_client_with_failing_http(
            "retry_status_requester_resolution",
        )
        .await;
        client
            .add_lid_pn_mapping(
                "100000000000089",
                "12025550109",
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        client.lid_pn_cache.clear().await;

        let mapped_pn: Jid = "12025550109:19@s.whatsapp.net".parse().unwrap();
        let mapped = client
            .resolve_retransmission_encryption_jid(RetransmissionRoute::Status, &mapped_pn)
            .await
            .unwrap();
        assert_eq!(mapped, "100000000000089:19@lid".parse::<Jid>().unwrap());

        let unmapped_pn: Jid = "12025550110:20@s.whatsapp.net".parse().unwrap();
        let fallback = client
            .resolve_retransmission_encryption_jid(RetransmissionRoute::Status, &unmapped_pn)
            .await
            .unwrap();
        assert_eq!(fallback, unmapped_pn);
    }

    /// `should_recreate_session` mirrors whatsmeow `shouldRecreateSession`:
    /// 1) no session → always recreate;
    /// 2) session exists + retry<2 → never recreate;
    /// 3) session exists + retry≥2 + first time (or >1h since last) → recreate.
    /// 4) session exists + retry≥2 + recreated <1h ago → throttled, do not recreate.
    #[tokio::test]
    async fn should_recreate_session_matrix() {
        let client =
            crate::test_utils::create_test_client_with_failing_http("should_recreate_session")
                .await;

        // Use disjoint JIDs per scenario so the negative-cache populated by
        // `has_session` on the "no session" branch can't shadow the later
        // backend put for the "session present" branches.
        let jid_with = Jid::lid_device("999999999999991".to_string(), 3);
        let jid_without = Jid::lid_device("999999999999992".to_string(), 3);

        // Seed a session for jid_with BEFORE the first has_session lookup so
        // the cache caches the hit, not the miss.
        let session_bytes = valid_serialized_session(7777, vec![0xEE; 32]);
        client
            .persistence_manager
            .backend()
            .put_session(jid_with.to_protocol_address().as_str(), &session_bytes)
            .await
            .unwrap();

        // 1) session present + retry<2 → never recreate, no history stamp.
        assert!(
            client
                .should_recreate_session(1, &jid_with.to_protocol_address())
                .await
                .is_none(),
            "retry<2 with session present should not recreate"
        );
        assert!(
            client
                .session_recreate_history
                .get(&jid_with.to_protocol_address())
                .await
                .is_none(),
            "no-op path must not stamp the history"
        );

        // 2) session present + retry≥2 + cold history → recreate, stamp history.
        assert!(
            client
                .should_recreate_session(2, &jid_with.to_protocol_address())
                .await
                .is_some_and(|r| r.contains("retry count > 1")),
            "retry≥2 with cold history should recreate"
        );
        let after_first = client
            .session_recreate_history
            .get(&jid_with.to_protocol_address())
            .await;
        assert!(after_first.is_some(), "first recreate must stamp history");

        // 3) session present + retry≥2 + recent history → throttled.
        assert!(
            client
                .should_recreate_session(3, &jid_with.to_protocol_address())
                .await
                .is_none(),
            "retry≥2 within {}s should be throttled",
            RECREATE_SESSION_TIMEOUT.as_secs()
        );
        let after_second = client
            .session_recreate_history
            .get(&jid_with.to_protocol_address())
            .await;
        assert_eq!(
            after_first, after_second,
            "throttled path must not re-stamp the history"
        );

        // 4) Past the throttle window → fresh recreate. Use a future `now`
        // (subtracting from a young runtime's Instant would saturate to zero).
        let stamp_then = after_first.expect("first recreate stamped history");
        let well_past = stamp_then + RECREATE_SESSION_TIMEOUT + std::time::Duration::from_secs(1);
        assert!(
            client
                .should_recreate_session_at(3, &jid_with.to_protocol_address(), well_past)
                .await
                .is_some_and(|r| r.contains("over an hour")),
            "entry past the throttle window must allow a fresh recreate"
        );

        // 5) no session → recreate regardless of retry count.
        assert!(
            client
                .should_recreate_session(0, &jid_without.to_protocol_address())
                .await
                .is_some_and(|r| r.contains("don't have a Signal session")),
            "missing session should recreate"
        );
    }

    /// The `session_recreate_history` is capacity-bounded (256), unlike the
    /// old age-only prune which never evicted a still-recent entry. Under more
    /// than that many distinct peers retrying within the window, the cache can evict
    /// a recent entry, costing at most one extra recreate for that peer
    /// (bounded and self-healing: re-stamped on the next receipt), never the
    /// unbounded prekey loop the throttle prevents. Documents that trade-off.
    #[tokio::test]
    async fn session_recreate_history_is_capacity_bounded() {
        let client =
            crate::test_utils::create_test_client_with_failing_http("session_recreate_history_cap")
                .await;
        let now = wacore::time::Instant::now();
        let cap: u64 = 256;

        // Insert well over the cap of distinct, all-recent peers.
        for i in 0..(cap * 2) {
            let jid = Jid::lid_device(format!("{}", 900_000_000_000_000u64 + i), 3);
            client
                .session_recreate_history
                .insert(jid.to_protocol_address(), now)
                .await;
        }
        client.session_recreate_history.run_pending_tasks().await;

        let count = client.session_recreate_history.entry_count();
        assert!(
            count <= cap,
            "capacity must bound the throttle history (got {count}, cap {cap}); \
             a still-recent entry can be evicted under heavy peer load"
        );
    }

    /// The resend rate limiter is reachable and tunable through the public
    /// `Client` API, and its drops surface on `stats().resends_throttled`. Covers
    /// the wiring the `handle_retry_receipt` hook relies on; the bucket logic
    /// itself is unit-tested in `resend_rate_limiter`.
    #[tokio::test]
    async fn client_resend_rate_limiter_is_wired_and_tunable() {
        let client =
            crate::test_utils::create_test_client_with_failing_http("resend_rl_wired").await;
        let chat: Jid = "120363021033254949@g.us".parse().unwrap();

        // Tight ceiling, no refill: the bucket holds exactly `burst` tokens.
        client.set_resend_rate_limit(3, 0);
        let mut allowed = 0;
        for _ in 0..10 {
            if client.resend_rate_limiter.try_acquire(&chat).await {
                allowed += 1;
            }
        }
        assert_eq!(allowed, 3, "client honors the configured per-chat burst");
        assert_eq!(
            client.stats().resends_throttled,
            7,
            "public counter tracks dropped resends"
        );

        // Disabling restores unthrottled behavior.
        client.set_resend_rate_limit(0, 0);
        let other: Jid = "120363000000000001@g.us".parse().unwrap();
        for _ in 0..50 {
            assert!(client.resend_rate_limiter.try_acquire(&other).await);
        }
    }

    /// Admission: below capacity a permit is granted, the next one fails
    /// explicitly without a task, saturation rejections aggregate behind
    /// one counter, and releasing a guard, including a fictional task
    /// dropped before or after its first poll, readmits work.
    #[tokio::test]
    async fn retry_task_admission_fails_at_capacity_and_recovers_on_release() {
        let client = crate::test_utils::create_test_client_with_name("retry_task_admission").await;

        let first = client
            .try_acquire_retry_task_permit()
            .expect("below capacity admits");
        let mut held: Vec<_> = (1..RETRY_TASK_CAPACITY)
            .map(|_| {
                client
                    .try_acquire_retry_task_permit()
                    .expect("below capacity admits")
            })
            .collect();
        held.push(first);
        assert_eq!(held.len(), RETRY_TASK_CAPACITY);
        assert!(
            client.try_acquire_retry_task_permit().is_none(),
            "the next admission fails explicitly at capacity"
        );
        client.record_retry_task_saturation();
        client.record_retry_task_saturation();
        assert_eq!(
            client
                .retry_task_saturation_drops
                .load(std::sync::atomic::Ordering::Relaxed),
            2,
            "saturation rejections aggregate in one counter"
        );

        drop(held.pop());
        let released = client
            .try_acquire_retry_task_permit()
            .expect("a released permit readmits");
        assert_eq!(
            client
                .retry_task_saturation_drops
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "recovery admission summarizes and resets the counter"
        );

        // Dropped before its first poll: no task ran, and the guard drop
        // alone must release the permit.
        let never_started = Box::pin(async move {
            let _permit = released;
            std::future::pending::<()>().await;
        });
        drop(never_started);
        let released = client
            .try_acquire_retry_task_permit()
            .expect("pre-start drop releases the permit");

        // Cancelled after its first poll, synchronized by the task itself:
        // the send proves the guard was captured before the abort.
        let (started_tx, started_rx) = futures::channel::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _permit = released;
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        });
        started_rx
            .await
            .expect("fictional task reached its first poll");
        task.abort();
        let _ = task.await;
        assert!(
            client.try_acquire_retry_task_permit().is_some(),
            "normal cancellation also releases the permit"
        );

        // Diagnostic counter saturation: recording at the maximum must
        // saturate instead of wrapping, without a large loop.
        client
            .retry_task_saturation_drops
            .store(usize::MAX, std::sync::atomic::Ordering::Relaxed);
        client.record_retry_task_saturation();
        client.record_retry_task_saturation();
        assert_eq!(
            client
                .retry_task_saturation_drops
                .load(std::sync::atomic::Ordering::Relaxed),
            usize::MAX,
            "the diagnostic counter saturates instead of wrapping"
        );
    }

    /// Scheduling entrypoint: at capacity the admitted-spawn helper does
    /// not invoke its callback, so no future is built and nothing spawns;
    /// below capacity the callback runs once, and cancelling the spawned
    /// fictional task after its first poll releases the permit.
    #[tokio::test]
    async fn admitted_spawn_skips_callback_at_capacity_and_releases_on_cancel() {
        let client = crate::test_utils::create_test_client_with_name("retry_task_spawn").await;
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut held: Vec<_> = (0..RETRY_TASK_CAPACITY)
            .map(|_| {
                client
                    .try_acquire_retry_task_permit()
                    .expect("below capacity admits")
            })
            .collect();

        let calls_at_capacity = Arc::clone(&calls);
        let spawned = client.spawn_admitted_retry_task(move |_| {
            calls_at_capacity.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            async {}
        });
        assert!(!spawned, "saturation declines admission");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "saturation does not invoke the spawn callback"
        );
        assert_eq!(
            client
                .retry_task_saturation_drops
                .load(std::sync::atomic::Ordering::Relaxed),
            1,
            "the declined admission recorded one aggregated rejection"
        );

        drop(held.pop());
        let (started_tx, started_rx) = futures::channel::oneshot::channel::<()>();
        let (cancel_tx, cancel_rx) = futures::channel::oneshot::channel::<()>();
        let calls_below = Arc::clone(&calls);
        let spawned = client.spawn_admitted_retry_task(move |_| {
            calls_below.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            async move {
                let _ = started_tx.send(());
                let _ = cancel_rx.await;
            }
        });
        assert!(spawned, "below capacity admits and spawns");

        tokio::time::timeout(std::time::Duration::from_secs(5), started_rx)
            .await
            .expect("spawned fictional task started promptly")
            .expect("spawned fictional task reached its first poll");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "the callback ran exactly once, after admission"
        );
        assert_eq!(
            client
                .retry_task_saturation_drops
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "recovery admission summarized and reset the counter"
        );
        assert!(
            client.try_acquire_retry_task_permit().is_none(),
            "the permit stays held while the spawned fictional task is pending"
        );
        drop(cancel_tx);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if client.try_acquire_retry_task_permit().is_some() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancelled spawned task releases its permit");
    }

    /// End-to-end: a throttled group retry drops the resend (returns Ok, sends
    /// nothing) while the path up to the limiter still runs, and the cached
    /// message is retained for the device's later re-request. Exercises the hook
    /// placement and the no-resend-on-refusal semantics the unit tests cannot.
    #[tokio::test]
    async fn handle_retry_receipt_drops_throttled_group_resend() {
        use wacore_binary::builder::NodeBuilder;

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(PersistenceManager::new(backend).await.unwrap());
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm)
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .with_cache_config(config)
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let msg_id = "RLMSG001";
        client
            .add_recent_message(
                &group,
                msg_id,
                &{
                    let mut proto = wa::Message::default();
                    proto.conversation = Some("hi".into());
                    proto
                },
                None,
            )
            .await;

        // Drain the single token so the incoming retry must be throttled; the
        // throttle returns before any network resend, keeping the test offline.
        client.set_resend_rate_limit(1, 0);
        assert!(client.resend_rate_limiter.try_acquire(&group).await);

        // Inbound group retry from a device-0 LID participant: has_device's
        // device-0 fast path makes it known, LID skips rotateKey, and no <keys>
        // leaves the session repair a noop on a missing session.
        let node = NodeBuilder::new("receipt")
            .attr("participant", "555000111@lid")
            .children([NodeBuilder::new("retry")
                .attr("id", msg_id)
                .attr("count", "1")
                .build()])
            .build();
        let node_ref = crate::test_utils::node_to_owned_ref(&node);
        let receipt = Receipt::builder()
            .source(crate::types::message::MessageSource {
                chat: group.clone(),
                sender: "555000111@lid".parse().unwrap(),
                is_group: true,
                ..Default::default()
            })
            .message_ids(vec![msg_id.into()])
            .timestamp(wacore::time::now_utc())
            .r#type(crate::types::presence::ReceiptType::Retry)
            .offline(false)
            .build();

        let result = client.handle_retry_receipt(&receipt, &node_ref).await;
        assert!(
            result.is_ok(),
            "a throttled retry returns Ok(()), not an error"
        );
        assert_eq!(
            client.stats().resends_throttled,
            1,
            "the resend was dropped by the limiter"
        );
        assert!(
            client.peek_recent_message(&group, msg_id).await.is_some(),
            "throttling keeps the message cached for the device's re-request"
        );
        assert_eq!(
            client.pending_retries.lock().unwrap().len(),
            0,
            "the in-progress marker is cleared after the throttled return"
        );
    }

    /// Status resends pay the same aggregate cap as group and direct: the
    /// whole audience shares the one `status@broadcast` bucket.
    #[tokio::test]
    async fn handle_retry_receipt_drops_throttled_status_resend() {
        let client = retry_repair_client("retry_status_throttled").await;
        let status = Jid::status_broadcast();
        let participant: Jid = "555000222@lid".parse().unwrap();
        client
            .add_recent_message(&status, "STATUSRL001", &hello(), None)
            .await;
        drain_resend_limiter(&client, &status).await;

        drive_retry(
            &client,
            &status,
            Some(&participant),
            "STATUSRL001",
            "1",
            false,
            [],
        )
        .await
        .unwrap();
        assert_eq!(client.stats().resends_throttled, 1);
        assert!(
            client
                .peek_recent_message(&status, "STATUSRL001")
                .await
                .is_some(),
            "throttling keeps the status cached for the device's re-request"
        );
    }

    /// A throttled receipt runs no repair: its key bundle must not install a
    /// session for a resend that will not happen.
    #[tokio::test]
    async fn throttled_retry_installs_no_key_bundle() {
        let client = retry_repair_client("retry_throttled_no_install").await;
        let group: Jid = "120363021033254962@g.us".parse().unwrap();
        let participant: Jid = "555000333@lid".parse().unwrap();
        client
            .add_recent_message(&group, "THROTTLEKEYS001", &hello(), None)
            .await;
        drain_resend_limiter(&client, &group).await;

        drive_retry(
            &client,
            &group,
            Some(&participant),
            "THROTTLEKEYS001",
            "2",
            false,
            retry_key_bundle_children(),
        )
        .await
        .unwrap();
        assert_eq!(client.stats().resends_throttled, 1);
        assert!(
            !has_session(&client, &participant).await,
            "the rate cap precedes key installation"
        );
    }

    /// A rejected bundle spends no resend token: with one token in the
    /// bucket, a malformed `<keys>` leaves it for the next valid receipt.
    #[tokio::test]
    async fn malformed_bundle_spends_no_resend_token() {
        use wacore_binary::builder::NodeBuilder;

        let client = retry_repair_client("retry_malformed_no_token").await;
        let group: Jid = "120363021033254963@g.us".parse().unwrap();
        let participant: Jid = "555000444@lid".parse().unwrap();
        client
            .add_recent_message(&group, "MALFORMEDKEYS001", &hello(), None)
            .await;
        client.set_resend_rate_limit(1, 0);

        // No one-time prekey, a full bundle without its registration, then
        // a bundle whose signed-prekey signature does not verify: all are
        // rejected before the token is spent.
        let [_, keys] = retry_key_bundle_children();
        for malformed in [
            vec![NodeBuilder::new("keys").build()],
            vec![keys],
            retry_key_bundle_children_signed(false).into(),
        ] {
            drive_retry(
                &client,
                &group,
                Some(&participant),
                "MALFORMEDKEYS001",
                "2",
                false,
                malformed,
            )
            .await
            .unwrap();
            assert_eq!(client.stats().resends_throttled, 0);
        }

        // The token is still there for a valid receipt (its resend has no
        // transport here, but it must not be throttled).
        let _ = drive_retry(
            &client,
            &group,
            Some(&participant),
            "MALFORMEDKEYS001",
            "3",
            false,
            [],
        )
        .await;
        assert_eq!(
            client.stats().resends_throttled,
            0,
            "the malformed bundle left the token for the valid receipt"
        );
    }

    /// A malformed keyed receipt must not displace a valid keyless successor
    /// already queued behind the running owner by winning the tie-break.
    #[tokio::test]
    async fn malformed_keyed_receipt_does_not_displace_queued_successor() {
        use wacore_binary::builder::NodeBuilder;

        let client = retry_repair_client("retry_malformed_no_displace").await;
        let group: Jid = "120363021033254964@g.us".parse().unwrap();
        let participant: Jid = "555000555@lid".parse().unwrap();
        let msg_id = "DISPLACE001";
        let key = build_retry_processing_key(&group, msg_id, &participant);
        let owner = match client
            .pending_retries
            .lock()
            .unwrap()
            .claim(&key, 1, false, || unreachable!("first claim owns"))
        {
            RetryClaim::Owner(owner) => owner,
            RetryClaim::Coalesced => panic!("first claim must own"),
        };

        // Valid keyless count-2 queues behind the owner.
        drive_retry(&client, &group, Some(&participant), msg_id, "2", false, [])
            .await
            .unwrap();
        // Malformed keyed count-2 receipts are rejected before the claim,
        // including one whose signed-prekey signature does not verify.
        drive_retry(
            &client,
            &group,
            Some(&participant),
            msg_id,
            "2",
            false,
            [NodeBuilder::new("keys").build()],
        )
        .await
        .unwrap();
        drive_retry(
            &client,
            &group,
            Some(&participant),
            msg_id,
            "2",
            false,
            retry_key_bundle_children_signed(false),
        )
        .await
        .unwrap();

        let queued = client
            .pending_retries
            .lock()
            .unwrap()
            .finish(&key, owner)
            .expect("valid successor still queued");
        assert_eq!((queued.retry_count, queued.has_keys), (2, false));
        assert!(
            client
                .pending_retries
                .lock()
                .unwrap()
                .finish(&key, owner)
                .is_none()
        );
    }

    /// L1 recent-message cache enabled, matching the shape the retry path is
    /// tuned for (the default is DB-only).
    pub(super) async fn retry_repair_client(name: &str) -> Arc<Client> {
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        crate::test_utils::create_test_client_with_config(name, Arc::new(MockHttpClient), config)
            .await
    }

    /// One inbound retry receipt. `participant` names the group or broadcast
    /// member the retry came from; a DM passes `None`, where the chat is itself
    /// the sender. `extra` carries whatever the case needs beyond `<retry>`,
    /// typically the `<registration>` + `<keys>` pair.
    fn retry_receipt(
        chat: &Jid,
        participant: Option<&Jid>,
        msg_id: &str,
        count: &str,
        offline: bool,
        extra: impl IntoIterator<Item = Node>,
    ) -> (Arc<OwnedNodeRef>, Receipt) {
        use wacore_binary::builder::NodeBuilder;

        let mut children = vec![
            NodeBuilder::new("retry")
                .attr("id", msg_id)
                .attr("count", count)
                .build(),
        ];
        children.extend(extra);

        let mut node = NodeBuilder::new("receipt");
        if let Some(participant) = participant {
            node = node.attr("participant", participant);
        }
        let node = node.children(children).build();

        let receipt = Receipt::builder()
            .source(crate::types::message::MessageSource {
                chat: chat.clone(),
                sender: participant.unwrap_or(chat).clone(),
                is_group: chat.is_group(),
                ..Default::default()
            })
            .message_ids(vec![msg_id.into()])
            .timestamp(wacore::time::now_utc())
            .r#type(crate::types::presence::ReceiptType::Retry)
            .offline(offline)
            .build();

        (crate::test_utils::node_to_owned_ref(&node), receipt)
    }

    /// Hand one retry receipt to the handler. Returns its result: the routes
    /// that reach a resend need a transport, so a cached case surfaces that
    /// error and the repair is what the caller asserts.
    async fn drive_retry(
        client: &Arc<Client>,
        chat: &Jid,
        participant: Option<&Jid>,
        msg_id: &str,
        count: &str,
        offline: bool,
        extra: impl IntoIterator<Item = Node>,
    ) -> Result<(), RetryReceiptError> {
        let (node_ref, receipt) = retry_receipt(chat, participant, msg_id, count, offline, extra);
        client.handle_retry_receipt(&receipt, &node_ref).await
    }

    /// Drives one inbound group retry receipt through repair. The resend
    /// itself has no transport to reach, so its error is ignored; callers
    /// assert the repair state.
    pub(crate) async fn drive_group_retry(
        client: &Arc<Client>,
        group: &Jid,
        participant: &str,
        msg_id: &str,
        offline: bool,
    ) {
        drive_group_retry_at(client, group, participant, msg_id, "1", offline).await
    }

    /// `drive_group_retry` with an explicit retry count, for the branches of the
    /// repair that only run at counts 2 and above.
    async fn drive_group_retry_at(
        client: &Arc<Client>,
        group: &Jid,
        participant: &str,
        msg_id: &str,
        count: &str,
        offline: bool,
    ) {
        let participant: Jid = participant.parse().unwrap();
        let _ = drive_retry(
            client,
            group,
            Some(&participant),
            msg_id,
            count,
            offline,
            [],
        )
        .await;
    }

    /// The per-chat resend cap, spent, so a group retry returns at the throttle
    /// instead of reaching the transport.
    async fn drain_resend_limiter(client: &Client, chat: &Jid) {
        client.set_resend_rate_limit(1, 0);
        assert!(client.resend_rate_limiter.try_acquire(chat).await);
    }

    fn hello() -> wa::Message {
        {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        }
    }

    #[tokio::test]
    async fn group_retry_repairs_sender_key_only_for_cached_sender_key_messages() {
        for (message, stays_warm) in [
            (None, false),
            (Some(hello()), false),
            (
                Some({
                    let mut proto = wa::Message::default();
                    proto.message_history_bundle = Some(Default::default()).into();
                    proto
                }),
                true,
            ),
            (
                Some({
                    let mut proto = wa::Message::default();
                    proto.message_history_notice = Some(Default::default()).into();
                    proto
                }),
                false,
            ),
        ] {
            let client = retry_repair_client("retry_repair_cache_miss").await;
            let group: Jid = "120363021033254951@g.us".parse().unwrap();
            let group_key = group.to_string();
            let participant = "555000111@lid";
            let msg_id = "REPAIRMISS001";
            client
                .persistence_manager
                .process_command(crate::store::commands::DeviceCommand::SetId(Some(Jid::pn(
                    "15550000001",
                ))))
                .await;

            client
                .persistence_manager
                .set_sender_key_status(&group_key, &[(participant, true)])
                .await
                .unwrap();
            if let Some(message) = message {
                let kind = if !message.message_history_bundle.is_unset() {
                    Some(HistoryPayloadKind::Bundle)
                } else if !message.message_history_notice.is_unset() {
                    Some(HistoryPayloadKind::Notice)
                } else {
                    None
                };
                let participant_jid: Jid = participant.parse().unwrap();
                let encoded = match kind {
                    Some(kind) => Some(Arc::new(
                        HistoryPayloadProvenance {
                            kind,
                            mode: crate::features::GroupHistoryShareKind::DirectAdd,
                            owner_pn: Some(Jid::pn("15550000001")),
                            owner_lid: None,
                            payload_digest: None,
                        }
                        .encode(&message)
                        .unwrap(),
                    )),
                    // Plain sender-key cache hit: bound record admitting
                    // the requesting device, as a confirmed send stores.
                    None => Some(Arc::new(
                        wrap_group_audience(
                            &waproto::codec::message_to_vec(&message),
                            std::slice::from_ref(&participant_jid),
                        )
                        .unwrap(),
                    )),
                };
                client
                    .get_group_cache()
                    .insert(
                        group.clone(),
                        Arc::new(wacore::client::context::GroupRoutingInfo::new(
                            vec![participant_jid],
                            wacore::types::message::AddressingMode::Pn,
                        )),
                    )
                    .await;
                client
                    .add_recent_message(&group, msg_id, &message, encoded)
                    .await;
            }

            drive_group_retry(&client, &group, participant, msg_id, false).await;

            assert_eq!(
                client
                    .persistence_manager
                    .get_sender_key_devices(&group_key)
                    .await
                    .unwrap(),
                vec![(participant.to_string(), stays_warm)],
                "a missing or sender-key message must mark the device cold"
            );
        }
    }

    #[test]
    fn history_payload_registry_borrows_nothing_and_evicts_oldest_first() {
        let mut registry = HistoryPayloadRegistry::default();
        let group: Jid = "120363021033254950@g.us".parse().unwrap();
        let other_group: Jid = "120363021033254959@g.us".parse().unwrap();
        let owner_pn: Jid = "555000001@s.whatsapp.net".parse().unwrap();
        let make_provenance = |kind, mode| HistoryPayloadProvenance {
            kind,
            mode,
            owner_pn: Some(owner_pn.clone()),
            owner_lid: None,
            payload_digest: None,
        };
        let live_key = HistoryPayloadKey {
            group: group.clone(),
            message_id: "bundle-1".into(),
        };
        let live_gate = Arc::new(async_lock::Mutex::new(()));
        registry.committing.insert(
            live_key.clone(),
            HistoryRetryCommit {
                gate: Arc::clone(&live_gate),
                cached: None,
            },
        );
        assert_eq!(registry.kind_of(&group, "unknown"), None);
        registry.insert(
            HistoryPayloadKey {
                group: group.clone(),
                message_id: "bundle-1".into(),
            },
            make_provenance(
                HistoryPayloadKind::Bundle,
                crate::features::GroupHistoryShareKind::DirectAdd,
            ),
        );
        registry.insert(
            HistoryPayloadKey {
                group: group.clone(),
                message_id: "notice-1".into(),
            },
            make_provenance(
                HistoryPayloadKind::Notice,
                crate::features::GroupHistoryShareKind::PostJoin {
                    newest_timestamp: std::num::NonZeroU64::new(1_700_000_000).unwrap(),
                },
            ),
        );
        assert_eq!(
            registry.kind_of(&group, "bundle-1"),
            Some(HistoryPayloadKind::Bundle)
        );
        assert_eq!(registry.kind_of(&other_group, "bundle-1"), None);
        assert_eq!(
            registry.kind_of(&group, "notice-1"),
            Some(HistoryPayloadKind::Notice)
        );
        for index in 0..HistoryPayloadRegistry::CAPACITY {
            registry.insert(
                HistoryPayloadKey {
                    group: group.clone(),
                    message_id: format!("filler-{index}"),
                },
                make_provenance(
                    HistoryPayloadKind::Notice,
                    crate::features::GroupHistoryShareKind::DirectAdd,
                ),
            );
        }
        assert_eq!(registry.len(), HistoryPayloadRegistry::CAPACITY);
        assert_eq!(registry.kind_of(&group, "bundle-1"), None);
        assert_eq!(registry.kind_of(&group, "notice-1"), None);
        assert!(Arc::ptr_eq(
            &registry.committing.get(&live_key).unwrap().gate,
            &live_gate
        ));
    }

    #[tokio::test]
    async fn idle_history_retry_tracking_stays_uninitialized() {
        let client = retry_repair_client("idle_history_tracking").await;
        let group: Jid = "120363021033254950@g.us".parse().unwrap();
        assert_eq!(client.memory_report().await.history_payload_ids, 0);
        assert!(client.history_payload_kind(&group, "missing").is_none());
        assert!(
            client
                .pending_history_retry_bytes(&group, "missing", false)
                .await
                .is_none()
        );
        assert!(client.history_payload_ids.get().is_none());
    }

    #[tokio::test]
    async fn history_handoff_keeps_authorized_envelope_when_database_write_fails() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::AtomicBool;

        let (mut backend, _) = ProbeBackend::new();
        backend.fail_before_method = Some(("store_sent_message", Arc::new(AtomicBool::new(true))));
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        let (client, _) = crate::test_utils::create_iq_test_client_with_http(
            Arc::new(backend),
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
            Arc::new(MockHttpClient),
        )
        .await;
        let owner = Jid::pn("15550000001");
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                owner.clone(),
            )))
            .await;
        let group: Jid = "120363021033254950@g.us".parse().unwrap();
        let message = synthetic_history_notice_message(&Jid::pn("15550000002"));
        let (observer, gate, _) = client
            .prepare_history_retry_observer(
                &group,
                "HANDOFF",
                &message,
                crate::features::GroupHistoryShareKind::DirectAdd,
            )
            .await
            .unwrap();
        assert!(!observer.should_discard());
        observer.sending();
        drop(gate.lock().await);
        let key = client.make_chat_message_id(&group, "HANDOFF").await;
        assert!(
            client
                .persistence_manager
                .backend()
                .get_sent_message(&group.to_string(), "HANDOFF")
                .await
                .unwrap()
                .is_none()
        );
        let bytes = client.recent_messages.get(&key).await.unwrap();
        let (provenance, payload) = HistoryPayloadProvenance::split(&bytes).unwrap();
        assert_eq!(provenance.owner_pn, Some(owner));
        assert_eq!(provenance.kind, HistoryPayloadKind::Notice);
        assert_eq!(waproto::codec::message_decode(payload).unwrap(), message);
    }

    #[tokio::test]
    async fn history_handoff_reads_l1_bytes_while_db_only_lookups_wait() {
        let client = retry_repair_client("history_live_commit").await;
        let group: Jid = "120363021033254950@g.us".parse().unwrap();
        let id = "LIVE-COMMIT";
        let gate = Arc::new(async_lock::Mutex::new(()));
        let guard = gate.lock_arc().await;
        let message = hello();
        let key = HistoryPayloadKey {
            group: group.clone(),
            message_id: id.into(),
        };
        client
            .history_payload_registry()
            .lock()
            .unwrap()
            .committing
            .insert(
                key.clone(),
                HistoryRetryCommit {
                    gate,
                    cached: Some(Arc::new(waproto::codec::message_to_vec(&message))),
                },
            );
        let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            tokio::join!(
                client.lookup_retry_record(&group, id, false),
                client.recent_message_bytes(&group, id)
            )
        })
        .await
        .unwrap();
        assert_eq!(a.unwrap().0.message, message);
        assert!(b.is_some());
        client
            .history_payload_registry()
            .lock()
            .unwrap()
            .committing
            .get_mut(&key)
            .unwrap()
            .cached = None;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(30),
                client.lookup_retry_record(&group, id, false)
            )
            .await
            .is_err()
        );
        drop(guard);
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_secs(1),
                client.lookup_retry_record(&group, id, false)
            )
            .await
            .unwrap()
            .is_none()
        );
    }

    #[tokio::test]
    async fn group_retry_cache_miss_skips_repair_for_known_history_bundles() {
        for (kind, stays_warm) in [
            (Some(HistoryPayloadKind::Bundle), true),
            (Some(HistoryPayloadKind::Notice), false),
            (None, false),
        ] {
            let client = retry_repair_client("retry_repair_history_miss").await;
            client
                .persistence_manager
                .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                    "555000001@s.whatsapp.net".parse().unwrap(),
                )))
                .await;
            let group: Jid = "120363021033254952@g.us".parse().unwrap();
            let group_key = group.to_string();
            let participant = "555000222@lid";
            let msg_id = "HISTORYMISS001";

            client
                .persistence_manager
                .set_sender_key_status(&group_key, &[(participant, true)])
                .await
                .unwrap();
            if let Some(kind) = kind {
                client.note_history_payload(
                    group.clone(),
                    msg_id.into(),
                    kind,
                    crate::features::GroupHistoryShareKind::DirectAdd,
                    &wa::Message::default(),
                );
            }

            drive_group_retry(&client, &group, participant, msg_id, false).await;

            assert_eq!(
                client
                    .persistence_manager
                    .get_sender_key_devices(&group_key)
                    .await
                    .unwrap(),
                vec![(participant.to_string(), stays_warm)],
                "cache miss with {kind:?} must skip sender-key repair only for bundles"
            );
        }
    }

    fn synthetic_history_bundle_message(
        receiver: &Jid,
        message_count: i64,
        oldest_timestamp: i64,
    ) -> wa::Message {
        let mut msg = wa::Message::default();
        msg.message_history_bundle = waproto::protobuf::MessageField::some({
            let mut bundle = wa::message::MessageHistoryBundle::default();
            bundle.message_history_metadata = waproto::protobuf::MessageField::some({
                let mut meta = wa::message::MessageHistoryMetadata::default();
                meta.history_receivers = vec![receiver.to_string()];
                meta.message_count = Some(message_count);
                meta.oldest_message_timestamp_in_bundle = Some(oldest_timestamp);
                meta
            });
            bundle
        });
        msg
    }

    fn synthetic_history_notice_message(receiver: &Jid) -> wa::Message {
        let mut msg = wa::Message::default();
        msg.message_history_notice = waproto::protobuf::MessageField::some({
            let mut notice = wa::message::MessageHistoryNotice::default();
            notice.message_history_metadata = waproto::protobuf::MessageField::some({
                let mut meta = wa::message::MessageHistoryMetadata::default();
                meta.history_receivers = vec![receiver.to_string()];
                meta
            });
            notice
        });
        msg
    }

    fn assert_retry_prepare_error(err: &SendError, expected_substr: &str) {
        match err {
            SendError::RetryPreparation(inner) => {
                let msg = inner.to_string();
                assert!(
                    msg.contains(expected_substr),
                    "expected RetryPrepareError containing {expected_substr:?}, got {msg:?}"
                );
            }
            other => {
                panic!("expected SendError::RetryPreparation(RetryPrepareError), got {other:?}")
            }
        }
    }

    async fn setup_history_retry_contract_client(
        after_join_enabled: bool,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Jid,
    ) {
        let backend = crate::test_utils::create_test_backend().await;
        let (client, transport) = crate::test_utils::create_iq_test_client_with_http(
            backend,
            Arc::new(crate::runtime_impl::TokioRuntime),
            crate::cache_config::CacheConfig::default(),
            Arc::new(MockHttpClient),
        )
        .await;
        let owner = configure_history_retry_contract(&client, after_join_enabled).await;
        (client, transport, owner)
    }

    async fn configure_history_retry_contract(client: &Client, after_join_enabled: bool) -> Jid {
        use wacore::iq::abprops;
        let own_pn = Jid::pn("15550000001");
        let own_lid = Jid::lid("100000000000001");
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                own_pn.clone(),
            )))
            .await;
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(own_lid)))
            .await;
        let ab_cache = client.ab_props();
        ab_cache.begin_generation(1).await;
        ab_cache
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [
                    (
                        abprops::web::GROUP_HISTORY_SEND_DEFAULT_ON.code,
                        wacore_binary::CompactString::from("1"),
                    ),
                    (
                        abprops::web::GROUP_HISTORY_SEND_AFTER_JOIN.code,
                        wacore_binary::CompactString::from(if after_join_enabled {
                            "1"
                        } else {
                            "0"
                        }),
                    ),
                    (
                        abprops::web::GROUP_HISTORY_NEW_USER_THRESHOLD_SECS.code,
                        wacore_binary::CompactString::from("86400"),
                    ),
                    (
                        abprops::web::GROUP_HISTORY_MESSAGES_TIME_LIMIT_SECS.code,
                        wacore_binary::CompactString::from("86400"),
                    ),
                    (
                        abprops::web::GROUP_HISTORY_MESSAGE_COUNT_LIMIT.code,
                        wacore_binary::CompactString::from("50"),
                    ),
                ]
                .into_iter(),
            )
            .await;
        own_pn
    }

    async fn answer_history_iq(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
        build: impl FnOnce(&str) -> Node,
    ) {
        let sent = crate::test_utils::decode_sent_iq(transport, index).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("an IQ carries an id")
            .to_string();
        let node = build(&id);
        crate::test_utils::answer_iq(client, &id, &node).await;
    }

    fn synthetic_history_group_query_response(
        id: &str,
        group: &Jid,
        own_pn: &Jid,
        direct_add_enabled: bool,
        participant: (&Jid, Option<u64>),
    ) -> Node {
        use wacore_binary::builder::NodeBuilder;

        let mut children = vec![
            NodeBuilder::new("participant")
                .attr("jid", own_pn)
                .attr("type", "admin")
                .build(),
        ];
        let mut p = NodeBuilder::new("participant").attr("jid", participant.0);
        if let Some(join_time) = participant.1 {
            p = p.attr("join_time", join_time.to_string());
        }
        children.push(p.build());
        if direct_add_enabled {
            children.push(NodeBuilder::new("group_history").build());
        }
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", id)
            .attr("from", group)
            .children([NodeBuilder::new("group")
                .attr("id", group.to_string())
                .attr("subject", "Synthetic History Group")
                .attr("size", 2u32)
                .attr("addressing_mode", "pn")
                .children(children)
                .build()])
            .build()
    }

    fn synthetic_history_group_props_response(id: &str) -> Node {
        use wacore_binary::builder::NodeBuilder;

        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", id)
            .children([NodeBuilder::new("props")
                .attr("hash", "synthetic-group-props-hash")
                .build()])
            .build()
    }

    fn prepared_history_retry(
        group: &Jid,
        requester: &Jid,
        message: wa::Message,
        message_id: &str,
    ) -> PreparedRetransmission {
        PreparedRetransmission {
            scheduled: None,
            route: RetransmissionRoute::Group,
            chat: group.clone(),
            wire_requester: requester.clone(),
            encryption_jid: requester.clone(),
            message: Arc::new(message),
            message_id: message_id.to_owned(),
            retry_count: 1,
            recipient: None,
            group_info: None,
            pre_encoded: None,
            audience_envelope: None,
            session_policy: RetrySessionPolicy::Classic,
        }
    }

    #[tokio::test]
    async fn history_retry_accepts_signal_alias_with_pn_only_group_metadata() {
        use crate::features::{GroupHistoryLimits, GroupMetadata, GroupParticipant};

        let (client, _, _) = setup_history_retry_contract_client(true).await;
        let pn = Jid::pn("15550000002");
        let lid = Jid::lid("100000000000002");
        let member = GroupParticipant::new(pn.clone());
        let recipients = [pn.clone(), lid.clone()];
        let mut metadata = GroupMetadata::new("120363021033254960@g.us".parse().unwrap());
        metadata.participants.push(member.clone());
        let policy = GroupHistorySendContext {
            metadata,
            limits: GroupHistoryLimits {
                max_messages: 5,
                time_window_seconds: 3_600,
            },
            post_join_window: None,
        };
        let bundle = synthetic_history_bundle_message(
            &pn,
            1,
            (client.runtime.wall_time_secs_u64() - 60) as i64,
        );
        assert!(
            validate_history_bundle_retry(&client, &policy, &bundle, &recipients)
                .await
                .is_err()
        );
        assert!(!matches!(
            history_notice_membership(&client, std::slice::from_ref(&member), &recipients,).await,
            NoticeMembership::Member
        ));

        let mapping = |jid: &Jid, timestamp| {
            crate::lid_pn_cache::LidPnEntry::with_timestamp(
                jid.user.to_string(),
                pn.user.to_string(),
                timestamp,
                crate::lid_pn_cache::LearningSource::Usync,
            )
        };
        client.lid_pn_cache.add(&mapping(&lid, 100)).await;
        assert!(matches!(
            history_notice_membership(&client, std::slice::from_ref(&member), &recipients).await,
            NoticeMembership::Member
        ));
        assert!(!matches!(
            history_notice_membership(&client, &[], &recipients).await,
            NoticeMembership::Member
        ));
        assert!(
            validate_history_bundle_retry(&client, &policy, &bundle, &recipients)
                .await
                .is_ok()
        );
        assert!(
            validate_history_bundle_retry(&client, &policy, &bundle, &[lid.clone(), lid.clone()])
                .await
                .is_ok()
        );
        assert!(
            validate_history_bundle_retry(
                &client,
                &policy,
                &bundle,
                &[pn.clone(), Jid::lid("100000000000003")],
            )
            .await
            .is_err()
        );
        assert!(matches!(
            history_notice_membership(
                &client,
                std::slice::from_ref(&member),
                &[lid.clone(), lid.clone()]
            )
            .await,
            NoticeMembership::Member
        ));
        let hosted = lid.with_device_hosting(3, true);
        let alias = client.known_history_recipient_alias(&hosted).await.unwrap();
        assert_eq!(alias.server, wacore_binary::Server::Hosted);
        assert_eq!(alias.device(), 3);

        client
            .lid_pn_cache
            .add(&mapping(&Jid::lid("100000000000003"), 200))
            .await;
        assert!(client.get_lid_pn_entry(&lid).await.unwrap().is_some());
        assert!(client.known_history_recipient_alias(&lid).await.is_none());
        let old = [lid.clone(), lid];
        assert!(
            validate_history_bundle_retry(&client, &policy, &bundle, &old)
                .await
                .is_err()
        );
        assert!(!matches!(
            history_notice_membership(&client, &[member], &old).await,
            NoticeMembership::Member
        ));
    }

    #[tokio::test]
    async fn history_retry_survives_registry_loss_only_after_transport_handoff() {
        use crate::features::GroupHistoryShareKind;

        let (client, transport, _) = setup_history_retry_contract_client(true).await;
        let group: Jid = "120363021033254960@g.us".parse().unwrap();
        let member = Jid::pn("15550000002");
        let now = client.runtime.wall_time_secs_u64();
        let bundle = synthetic_history_bundle_message(&member, 1, (now - 60) as i64);
        let mode = GroupHistoryShareKind::PostJoin {
            newest_timestamp: std::num::NonZeroU64::new(now - 60).unwrap(),
        };
        let message_id = "HIST-DURABLE-1";

        let (_waiter, generation) = client.try_register_ack_waiter(message_id).unwrap();
        let waiter_guard = crate::request::ResponseWaiterGuard::new(
            client.response_waiters.clone(),
            message_id.to_owned(),
            generation,
        );
        assert!(matches!(
            client
                .send_group_direct_message(&group, &[member], &bundle, message_id, mode)
                .await,
            Err(crate::send::GroupDirectSendError::AckAlreadyPending)
        ));
        drop(waiter_guard);
        assert!(client.history_payload_kind(&group, message_id).is_none());
        assert!(
            client
                .lookup_retry_record(&group, message_id, false)
                .await
                .is_none()
        );

        let (observer, commit, _) = client
            .prepare_history_retry_observer(&group, message_id, &bundle, mode)
            .await
            .unwrap();
        drop(observer);
        drop(commit.lock().await);
        assert!(
            client
                .lookup_retry_record(&group, message_id, false)
                .await
                .is_none()
        );

        let (observer, _, _) = client
            .prepare_history_retry_observer(&group, message_id, &bundle, mode)
            .await
            .unwrap();
        client
            .send_node_observed(
                NodeBuilder::new("message")
                    .attr("to", group.clone())
                    .attr("id", message_id)
                    .build(),
                Some(observer),
            )
            .await
            .unwrap();
        let (record, _) = client
            .lookup_retry_record(&group, message_id, false)
            .await
            .unwrap();
        assert_eq!(record.message, bundle);
        assert_eq!(record.history.unwrap().mode, mode);
        assert_eq!(transport.sent().len(), 1);

        *client.history_payload_registry().lock().unwrap() = HistoryPayloadRegistry::default();
        assert_eq!(
            client
                .resolve_history_retry_provenance(&group, message_id, &bundle)
                .await
                .unwrap()
                .mode,
            mode
        );
        let mut changed = bundle;
        changed.conversation = Some("changed".into());
        assert!(matches!(
            client
                .resolve_history_retry_provenance(&group, message_id, &changed)
                .await,
            Err(RetryPrepareError::HistoryPayloadKindMismatch)
        ));
    }

    #[tokio::test]
    async fn history_retry_fails_closed_without_provenance_or_with_mismatched_scope_or_owner() {
        let (client, _transport, _own_pn) = setup_history_retry_contract_client(true).await;
        let group: Jid = "120363021033254960@g.us".parse().unwrap();
        let other_group: Jid = "120363021033254961@g.us".parse().unwrap();
        let requester = Jid::pn("15550000002");
        let now = client.runtime.wall_time_secs_u64();
        let bundle = synthetic_history_bundle_message(&requester, 1, (now - 60) as i64);

        // 1. Missing provenance (simulates restart or cache eviction) -> fail closed.
        let err = client
            .retransmit_message_prepared(prepared_history_retry(
                &group,
                &requester,
                bundle.clone(),
                "HIST-MISSING-1",
            ))
            .await
            .expect_err("missing provenance must fail closed");
        assert_retry_prepare_error(
            &err,
            &RetryPrepareError::HistoryProvenanceUnavailable.to_string(),
        );

        // 2. Provenance scoped to a different group does not satisfy this group.
        client.note_history_payload(
            other_group,
            "HIST-SCOPED-1".into(),
            HistoryPayloadKind::Bundle,
            crate::features::GroupHistoryShareKind::DirectAdd,
            &bundle,
        );
        let err = client
            .retransmit_message_prepared(prepared_history_retry(
                &group,
                &requester,
                bundle.clone(),
                "HIST-SCOPED-1",
            ))
            .await
            .expect_err("provenance from another group must fail closed");
        assert_retry_prepare_error(
            &err,
            &RetryPrepareError::HistoryProvenanceUnavailable.to_string(),
        );

        client.note_history_payload(
            group.clone(),
            "HIST-CONTENT-1".into(),
            HistoryPayloadKind::Bundle,
            crate::features::GroupHistoryShareKind::DirectAdd,
            &bundle,
        );
        assert!(
            client
                .resolve_history_retry_provenance(&group, "HIST-CONTENT-1", &bundle)
                .await
                .is_ok()
        );
        let mut changed = bundle.clone();
        changed.conversation = Some("different payload".into());
        assert!(
            client
                .resolve_history_retry_provenance(&group, "HIST-CONTENT-1", &changed)
                .await
                .is_err()
        );

        // 3. Kind mismatch (recorded as Notice, retried as Bundle) -> fail closed.
        client.note_history_payload(
            group.clone(),
            "HIST-KIND-1".into(),
            HistoryPayloadKind::Notice,
            crate::features::GroupHistoryShareKind::DirectAdd,
            &bundle,
        );
        let err = client
            .retransmit_message_prepared(prepared_history_retry(
                &group,
                &requester,
                bundle.clone(),
                "HIST-KIND-1",
            ))
            .await
            .expect_err("kind mismatch must fail closed");
        assert_retry_prepare_error(
            &err,
            &RetryPrepareError::HistoryPayloadKindMismatch.to_string(),
        );

        // 4. Nested history payload -> fail closed.
        let mut nested = wa::Message::default();
        nested.ephemeral_message = waproto::protobuf::MessageField::some({
            let mut ext = wa::message::FutureProofMessage::default();
            ext.message = waproto::protobuf::MessageField::some(bundle.clone());
            ext
        });
        let err = client
            .retransmit_message_prepared(prepared_history_retry(
                &group,
                &requester,
                nested,
                "HIST-NESTED-1",
            ))
            .await
            .expect_err("nested history payload must fail closed");
        assert_retry_prepare_error(
            &err,
            &RetryPrepareError::HistoryNestedPayloadNotAllowed.to_string(),
        );

        // 5. Owner mismatch -> fail closed.
        client.note_history_payload(
            group.clone(),
            "HIST-OWNER-1".into(),
            HistoryPayloadKind::Bundle,
            crate::features::GroupHistoryShareKind::DirectAdd,
            &bundle,
        );
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(Jid::pn(
                "15550000099",
            ))))
            .await;
        let err = client
            .retransmit_message_prepared(prepared_history_retry(
                &group,
                &requester,
                bundle,
                "HIST-OWNER-1",
            ))
            .await
            .expect_err("owner mismatch must fail closed");
        assert_retry_prepare_error(&err, &RetryPrepareError::HistoryOwnerMismatch.to_string());
    }

    #[tokio::test]
    async fn history_retry_never_switches_modes_when_policy_flags_change() {
        let group: Jid = "120363021033254962@g.us".parse().unwrap();
        let requester = Jid::pn("15550000002");

        // Case A: DirectAdd provenance cannot fall back to PostJoin when DirectAdd is disabled.
        {
            let (client, transport, own_pn) = setup_history_retry_contract_client(true).await;
            let now = client.runtime.wall_time_secs_u64();
            let bundle = synthetic_history_bundle_message(&requester, 1, (now - 60) as i64);
            client.note_history_payload(
                group.clone(),
                "HIST-DIRECT-1".into(),
                HistoryPayloadKind::Bundle,
                crate::features::GroupHistoryShareKind::DirectAdd,
                &bundle,
            );

            let base = transport.sent().len();
            let task = tokio::spawn({
                let client = client.clone();
                let group = group.clone();
                let requester = requester.clone();
                async move {
                    client
                        .retransmit_message_prepared(prepared_history_retry(
                            &group,
                            &requester,
                            bundle,
                            "HIST-DIRECT-1",
                        ))
                        .await
                }
            });
            answer_history_iq(&client, &transport, base, |id| {
                synthetic_history_group_query_response(
                    id,
                    &group,
                    &own_pn,
                    false,
                    (&requester, Some(now - 30)),
                )
            })
            .await;
            let err = task
                .await
                .expect("retry task")
                .expect_err("DirectAdd must not fall back to PostJoin");
            assert_retry_prepare_error(&err, "no longer authorized");
        }

        // Case B: PostJoin provenance cannot switch to DirectAdd when PostJoin is disabled.
        {
            let (client, transport, own_pn) = setup_history_retry_contract_client(false).await;
            let now = client.runtime.wall_time_secs_u64();
            let bundle = synthetic_history_bundle_message(&requester, 1, (now - 60) as i64);
            client.note_history_payload(
                group.clone(),
                "HIST-POSTJOIN-1".into(),
                HistoryPayloadKind::Bundle,
                crate::features::GroupHistoryShareKind::PostJoin {
                    newest_timestamp: std::num::NonZeroU64::new(now - 60).unwrap(),
                },
                &bundle,
            );

            let base = transport.sent().len();
            let task = tokio::spawn({
                let client = client.clone();
                let group = group.clone();
                let requester = requester.clone();
                async move {
                    client
                        .retransmit_message_prepared(prepared_history_retry(
                            &group,
                            &requester,
                            bundle,
                            "HIST-POSTJOIN-1",
                        ))
                        .await
                }
            });
            answer_history_iq(&client, &transport, base, |id| {
                synthetic_history_group_query_response(
                    id,
                    &group,
                    &own_pn,
                    true,
                    (&requester, Some(now - 30)),
                )
            })
            .await;
            answer_history_iq(
                &client,
                &transport,
                base + 1,
                synthetic_history_group_props_response,
            )
            .await;
            let err = task
                .await
                .expect("retry task")
                .expect_err("PostJoin must not switch to DirectAdd");
            assert_retry_prepare_error(&err, "no longer authorized");
        }

        // Case C: PostJoin provenance still enforces PostJoin join_time threshold even if DirectAdd is enabled.
        {
            let (client, transport, own_pn) = setup_history_retry_contract_client(true).await;
            let now = client.runtime.wall_time_secs_u64();
            let bundle = synthetic_history_bundle_message(&requester, 1, (now - 60) as i64);
            client.note_history_payload(
                group.clone(),
                "HIST-POSTJOIN-2".into(),
                HistoryPayloadKind::Bundle,
                crate::features::GroupHistoryShareKind::PostJoin {
                    newest_timestamp: std::num::NonZeroU64::new(now - 60).unwrap(),
                },
                &bundle,
            );

            let base = transport.sent().len();
            let task = tokio::spawn({
                let client = client.clone();
                let group = group.clone();
                let requester = requester.clone();
                async move {
                    client
                        .retransmit_message_prepared(prepared_history_retry(
                            &group,
                            &requester,
                            bundle,
                            "HIST-POSTJOIN-2",
                        ))
                        .await
                }
            });
            answer_history_iq(&client, &transport, base, |id| {
                synthetic_history_group_query_response(
                    id,
                    &group,
                    &own_pn,
                    true,
                    (&requester, Some(now.saturating_sub(200_000))),
                )
            })
            .await;
            answer_history_iq(
                &client,
                &transport,
                base + 1,
                synthetic_history_group_props_response,
            )
            .await;
            // routing_info_with_freshness(Refresh) also queries the group before audience check
            answer_history_iq(&client, &transport, base + 2, |id| {
                synthetic_history_group_query_response(
                    id,
                    &group,
                    &own_pn,
                    true,
                    (&requester, Some(now.saturating_sub(200_000))),
                )
            })
            .await;
            let err = task
                .await
                .expect("retry task")
                .expect_err("PostJoin must enforce new_user_threshold_seconds");
            assert_retry_prepare_error(
                &err,
                &RetryPrepareError::HistoryRecipientLeftGroup.to_string(),
            );
        }
    }

    #[tokio::test]
    async fn history_retry_distinct_notice_and_bundle_validation_bound_to_mode() {
        let group: Jid = "120363021033254963@g.us".parse().unwrap();
        let existing_member = Jid::pn("15550000003");

        // PostJoin Notice to an existing group member (no join_time) passes Notice policy
        // validation and proceeds to Signal session resolution (unlike a Bundle).
        let (client, transport, own_pn) = setup_history_retry_contract_client(true).await;
        let notice = synthetic_history_notice_message(&existing_member);
        client.note_history_payload(
            group.clone(),
            "HIST-NOTICE-1".into(),
            HistoryPayloadKind::Notice,
            crate::features::GroupHistoryShareKind::PostJoin {
                newest_timestamp: std::num::NonZeroU64::new(
                    client.runtime.wall_time_secs_u64() - 60,
                )
                .unwrap(),
            },
            &notice,
        );

        let base = transport.sent().len();
        let task = tokio::spawn({
            let client = client.clone();
            let group = group.clone();
            let existing_member = existing_member.clone();
            async move {
                client
                    .retransmit_message_prepared(prepared_history_retry(
                        &group,
                        &existing_member,
                        notice,
                        "HIST-NOTICE-1",
                    ))
                    .await
            }
        });
        answer_history_iq(&client, &transport, base, |id| {
            synthetic_history_group_query_response(
                id,
                &group,
                &own_pn,
                false,
                (&existing_member, None),
            )
        })
        .await;
        answer_history_iq(
            &client,
            &transport,
            base + 1,
            synthetic_history_group_props_response,
        )
        .await;
        answer_history_iq(&client, &transport, base + 2, |id| {
            synthetic_history_group_query_response(
                id,
                &group,
                &own_pn,
                false,
                (&existing_member, None),
            )
        })
        .await;
        // Fail the subsequent prekey IQ immediately so the test does not wait for IQ timeout.
        answer_history_iq(&client, &transport, base + 3, |id| {
            NodeBuilder::new("iq")
                .attr("type", "error")
                .attr("id", id)
                .build()
        })
        .await;
        let err = task
            .await
            .expect("retry task")
            .expect_err("no Signal session is installed in this synthetic client");
        assert!(
            !matches!(err, SendError::RetryPreparation(_)),
            "PostJoin Notice for a current group member must pass history policy checks, got {err:?}"
        );
    }

    #[tokio::test]
    async fn public_retransmission_preserves_envelope_on_take_only_backend() {
        let inner: Arc<dyn wacore::store::traits::Backend> =
            Arc::new(wacore::store::InMemoryBackend::new());
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        probe.backend = Arc::clone(&inner);
        probe.unsupported_get_sent_message = true;
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363021033254971@g.us".parse().unwrap();
        let participant: Jid = "555000444@lid".parse().unwrap();
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(wacore::client::context::GroupRoutingInfo::new(
                    vec![participant.clone()],
                    wacore::types::message::AddressingMode::Pn,
                )),
            )
            .await;
        let message = hello();
        let plain = waproto::codec::message_to_vec(&message);
        let envelope = wrap_group_audience(&plain, std::slice::from_ref(&participant)).unwrap();
        inner
            .store_sent_message(&group.to_string(), "TAKEONLY001", &envelope)
            .await
            .unwrap();

        // The resend itself may fail later for lack of sender-key
        // state in this fixture; the evidence must survive regardless.
        let _ = client
            .retransmit_message(MessageRetransmission::new(
                group.clone(),
                participant.clone(),
                message,
                crate::MessageId::new("TAKEONLY001").unwrap(),
                1,
            ))
            .await;

        let mut preserved = false;
        for _ in 0..1000 {
            if inner
                .get_sent_message(&group.to_string(), "TAKEONLY001")
                .await
                .unwrap()
                .as_deref()
                == Some(envelope.as_slice())
            {
                preserved = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            preserved,
            "a public retransmission must not erase stored audience evidence on a take-only backend"
        );
    }

    #[tokio::test]
    async fn repaired_device_returns_to_the_skdm_target_set_after_a_cached_retry() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;

        let client = retry_repair_client("retry_repair_skdm_targets").await;
        let group: Jid = "120363021033254953@g.us".parse().unwrap();
        let group_key = group.to_string();
        let participant = "555000444@lid";
        let device: Jid = participant.parse().unwrap();
        let own: Jid = "999999999999999:1@lid".parse().unwrap();

        client
            .persistence_manager
            .set_sender_key_status(&group_key, &[(participant, true)])
            .await
            .unwrap();
        let warm = SenderKeyDeviceMap::from_db_rows(
            &client
                .persistence_manager
                .get_sender_key_devices(&group_key)
                .await
                .unwrap(),
        );
        assert!(
            client
                .filter_skdm_targets(&group_key, std::slice::from_ref(&device), &warm, &own)
                .is_empty(),
            "a warm device is excluded from SKDM, which is what makes a missed repair absorbing"
        );

        // Bound record admitting this exact device, with the device
        // in the current roster: the legitimate-repair fixture the
        // authorization gate requires.
        let encoded = waproto::codec::message_to_vec(&hello());
        let bound = wrap_group_audience(&encoded, std::slice::from_ref(&device)).unwrap();
        client
            .add_recent_message(&group, "SKDMTARGET001", &hello(), Some(Arc::new(bound)))
            .await;
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(wacore::client::context::GroupRoutingInfo::new(
                    vec![device.clone()],
                    wacore::types::message::AddressingMode::Pn,
                )),
            )
            .await;
        drive_group_retry(&client, &group, participant, "SKDMTARGET001", false).await;

        let repaired = SenderKeyDeviceMap::from_db_rows(
            &client
                .persistence_manager
                .get_sender_key_devices(&group_key)
                .await
                .unwrap(),
        );
        assert_eq!(
            client.filter_skdm_targets(&group_key, std::slice::from_ref(&device), &repaired, &own),
            vec![device],
            "the next send distributes to the repaired device again"
        );
    }

    /// A send marks its whole distribution list warm in its epilogue, under the
    /// group distribution guard, so a cold mark that lands mid-send would be
    /// overwritten by a device the send never distributed to. The repair takes
    /// the same guard: it waits for the in-flight send and lands after it.
    #[tokio::test]
    async fn the_repair_waits_for_an_in_flight_group_distribution() {
        let client = retry_repair_client("retry_repair_distribution_lock").await;
        let group: Jid = "120363021033254954@g.us".parse().unwrap();
        let group_key = group.to_string();
        let participant = "555000555@lid";

        let locked_device: Jid = participant.parse().unwrap();
        let encoded = waproto::codec::message_to_vec(&hello());
        let bound = wrap_group_audience(&encoded, std::slice::from_ref(&locked_device)).unwrap();
        client
            .add_recent_message(&group, "LOCKED001", &hello(), Some(Arc::new(bound)))
            .await;
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(wacore::client::context::GroupRoutingInfo::new(
                    vec![locked_device],
                    wacore::types::message::AddressingMode::Pn,
                )),
            )
            .await;

        client
            .persistence_manager
            .set_sender_key_status(&group_key, &[(participant, true)])
            .await
            .unwrap();

        let guard = client.group_distribution_lock(&group).await;
        let mut repair = {
            let client = Arc::clone(&client);
            let group = group.clone();
            tokio::spawn(async move {
                drive_group_retry(&client, &group, participant, "LOCKED001", false).await;
            })
        };

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), &mut repair)
                .await
                .is_err(),
            "the repair must not proceed while a send holds the distribution guard"
        );
        assert_eq!(
            client
                .persistence_manager
                .get_sender_key_devices(&group_key)
                .await
                .unwrap(),
            vec![(participant.to_string(), true)],
            "nothing is marked cold until the guard is released"
        );

        drop(guard);
        repair.await.unwrap();
        assert_eq!(
            client
                .persistence_manager
                .get_sender_key_devices(&group_key)
                .await
                .unwrap(),
            vec![(participant.to_string(), false)],
            "the repair lands once the send releases the guard"
        );
    }

    /// WA Web's `hasDevice` gate returns from `handleRetryRequest` before
    /// `updateLocalSignalSession`, so an unknown device is not a repair trigger.
    /// The message is cached here, so only the gate can stop the repair.
    #[tokio::test]
    async fn unknown_device_retry_returns_without_repairing_the_sender_key() {
        let client = retry_repair_client("retry_repair_unknown_device").await;
        let group: Jid = "120363021033254952@g.us".parse().unwrap();
        let group_key = group.to_string();
        let participant = "555000333:7@lid";
        let msg_id = "UNKNOWNDEV001";

        client
            .persistence_manager
            .set_sender_key_status(&group_key, &[(participant, true)])
            .await
            .unwrap();
        client
            .add_recent_message(&group, msg_id, &hello(), None)
            .await;

        // offline: the unknown-device sync is queued instead of dispatched.
        drive_group_retry(&client, &group, participant, msg_id, true).await;

        assert_eq!(
            client
                .persistence_manager
                .get_sender_key_devices(&group_key)
                .await
                .unwrap(),
            vec![(participant.to_string(), true)],
            "the hasDevice gate returns before the repair"
        );
    }

    /// The hoisted repair stays inside the sender-key routes. A DM retry whose
    /// message is gone still returns at the lookup and marks nothing cold: a DM
    /// has no sender key to repair.
    #[tokio::test]
    async fn dm_retry_cache_miss_returns_before_any_sender_key_repair() {
        use wacore_binary::builder::NodeBuilder;

        let client = retry_repair_client("retry_repair_dm_miss").await;
        let peer: Jid = "12025550122@s.whatsapp.net".parse().unwrap();
        let chat_key = peer.to_string();

        // A row keyed by the DM JID is not something the send path writes; it is
        // here purely so a repair leaking out of group/status would flip it.
        client
            .persistence_manager
            .set_sender_key_status(&chat_key, &[(chat_key.as_str(), true)])
            .await
            .unwrap();

        let node = NodeBuilder::new("receipt")
            .children([NodeBuilder::new("retry")
                .attr("id", "DMMISS001")
                .attr("count", "1")
                .build()])
            .build();
        let node_ref = crate::test_utils::node_to_owned_ref(&node);
        let receipt = Receipt::builder()
            .source(crate::types::message::MessageSource {
                chat: peer.clone(),
                sender: peer,
                ..Default::default()
            })
            .message_ids(vec!["DMMISS001".into()])
            .timestamp(wacore::time::now_utc())
            .r#type(crate::types::presence::ReceiptType::Retry)
            .offline(false)
            .build();

        client
            .handle_retry_receipt(&receipt, &node_ref)
            .await
            .unwrap();

        assert_eq!(
            client
                .persistence_manager
                .get_sender_key_devices(&chat_key)
                .await
                .unwrap(),
            vec![(chat_key.clone(), true)],
            "a DM cache miss must not reach the sender-key repair"
        );
    }

    /// The `<registration>` + `<keys>` pair a retrying device attaches to its
    /// receipt. Its callers request as device 0, which skips ADV validation, so
    /// the empty `<device-identity>` is never read.
    fn retry_key_bundle_children() -> [Node; 2] {
        retry_key_bundle_children_signed(true)
    }

    fn retry_key_bundle_children_signed(valid_signature: bool) -> [Node; 2] {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let identity = IdentityKeyPair::generate(&mut rng);
        let prekey = KeyPair::generate(&mut rng);
        let signed_prekey = KeyPair::generate(&mut rng);
        let signature = if valid_signature {
            identity
                .private_key()
                .calculate_signature(&signed_prekey.public_key.serialize(), &mut rng)
                .expect("signed prekey signature")
                .to_vec()
        } else {
            vec![9; 64]
        };

        [
            NodeBuilder::new("registration")
                .bytes(4242u32.to_be_bytes().to_vec())
                .build(),
            wacore::protocol::retry::build_retry_keys_node(
                identity.identity_key().public_key(),
                7,
                &prekey.public_key,
                100,
                &signed_prekey.public_key,
                crate::SignedPreKeySignature::try_from(signature).unwrap(),
                crate::DeviceIdentityBytes::from_vec(Vec::new()),
            ),
        ]
    }

    #[tokio::test]
    async fn a_pq_retry_bundle_uses_the_one_time_prekey_in_only_one_session() {
        use wacore::iq::{abprops::web, prekeys::KyberPreKeyNode};
        use wacore::libsignal::protocol::{KyberPreKeyRecord, Timestamp};
        let (client, _) = crate::test_utils::create_iq_test_client().await;
        client.set_pq_signal_policy(crate::pq_signal::PqSignalPolicy::FollowServer);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [
                    (web::PQ_KEYS_UPLOAD.code, "1".into()),
                    (web::PQ_1ON1_MESSAGE_ENABLED.code, "1".into()),
                ]
                .into_iter(),
            )
            .await;
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let identity = IdentityKeyPair::generate(&mut rng);
        let prekey = KeyPair::generate(&mut rng);
        let signed = KeyPair::generate(&mut rng);
        let signature = identity
            .private_key()
            .calculate_signature(&signed.public_key.serialize(), &mut rng)
            .unwrap();
        let kyber = KyberPreKeyRecord::generate(
            101.into(),
            &identity,
            Timestamp::from_epoch_millis(1),
            true,
            &mut rng,
        )
        .unwrap();
        let peer = Jid::lid("100000000000089");
        let classic = peer.to_protocol_address();
        let backend = client.persistence_manager.backend();
        backend
            .put_session(
                classic.as_str(),
                &valid_serialized_session(12, vec![0xAA; 32]),
            )
            .await
            .unwrap();
        let receipt_for = |kyber_node: &KyberPreKeyNode| {
            let keys = wacore::protocol::retry::build_retry_keys_node_with_kyber(
                identity.identity_key().public_key(),
                7,
                &prekey.public_key,
                100,
                &signed.public_key,
                crate::SignedPreKeySignature::from_bytes(signature),
                Some(kyber_node),
                None,
            );
            NodeBuilder::new("receipt")
                .attr("from", peer.clone())
                .children([
                    NodeBuilder::new("registration")
                        .bytes(4242u32.to_be_bytes().to_vec())
                        .build(),
                    keys,
                ])
                .build()
        };
        let kyber = KyberPreKeyNode::from_record(&kyber);
        let receipt = receipt_for(&kyber);
        client
            .process_retry_key_bundle(&receipt.as_node_ref(), &peer, false, false)
            .await
            .unwrap();

        assert!(client.pq_resend_address(&peer).await.is_some());
        assert!(
            !client
                .signal_cache
                .has_session(&classic, backend.as_ref())
                .await
                .unwrap()
        );
        assert!(
            backend
                .get_session(classic.as_str())
                .await
                .unwrap()
                .is_none()
        );

        let mut invalid = kyber;
        invalid.signature.as_mut_bytes()[0] ^= 1;
        let receipt = receipt_for(&invalid);
        let policy = client
            .process_retry_key_bundle(&receipt.as_node_ref(), &peer, false, false)
            .await
            .unwrap();
        assert_eq!(policy, RetrySessionPolicy::Classic);
        assert!(client.pq_resend_address(&peer).await.is_none());
        assert!(
            client
                .signal_cache
                .has_session(&classic, backend.as_ref())
                .await
                .unwrap()
        );
    }

    /// A retry already parked on its initial storage read must not treat an
    /// identity published during that wait as the receipt's original anchor.
    #[tokio::test]
    async fn primary_retry_cannot_rollback_recovery_during_its_initial_session_read() {
        use crate::store::release::tests::ProbeBackend;
        use wacore::libsignal::protocol::SignalProtocolError;
        let (mut probe, _) = ProbeBackend::new();
        let (release, gate) = async_channel::unbounded();
        let (entered, arrived) = async_channel::unbounded();
        probe.gate = Some(gate);
        probe.entered = Some(entered);
        probe.gate_method = "get_session";
        let (client, _) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let user = Jid::pn("12025550196");
        let children = retry_key_bundle_children();
        let old: Vec<u8> = get_bytes_content_ref(
            children[1]
                .as_node_ref()
                .get_optional_child("identity")
                .unwrap(),
        )
        .unwrap()
        .to_vec();
        client
            .signal_cache
            .put_identity(&user.to_protocol_address(), &old)
            .await;
        let receipt = NodeBuilder::new("receipt").children(children).build();
        let retry = {
            let client = client.clone();
            let user = user.clone();
            tokio::spawn(async move {
                client
                    .process_retry_key_bundle(&receipt.as_node_ref(), &user, false, false)
                    .await
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
            .await
            .unwrap()
            .unwrap();
        let replacement = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        client
            .signal_cache
            .put_identity(
                &user.to_protocol_address(),
                replacement.public_key.public_key_bytes(),
            )
            .await;
        release.send(()).await.unwrap();
        let error = tokio::time::timeout(std::time::Duration::from_secs(5), retry)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(
            crate::error::ErrorChainExt::sources(&error).any(|source| matches!(
                source.downcast_ref::<SignalProtocolError>(),
                Some(SignalProtocolError::InvalidArgument(reason))
                    if reason.contains("before a newer identity was published")
            )),
            "{error:#}"
        );
        assert_eq!(
            client.cached_adv_account_identity(&user).await.unwrap(),
            Some(crate::IdentityKeyBytes::from_bytes(
                *replacement.public_key.public_key_bytes()
            ))
        );
        client.signal_shutdown_sync();
    }

    async fn has_session(client: &Client, jid: &Jid) -> bool {
        let snapshot = client.persistence_manager.get_device_snapshot();
        client
            .signal_cache
            .peek_session(&jid.to_protocol_address(), &*snapshot.backend)
            .await
            .expect("session lookup should succeed")
            .is_some()
    }

    /// Like `drive_group_retry`, with the requester's key bundle attached.
    async fn drive_group_retry_with_keys(
        client: &Arc<Client>,
        group: &Jid,
        participant: &Jid,
        msg_id: &str,
    ) {
        let _ = drive_retry(
            client,
            group,
            Some(participant),
            msg_id,
            "1",
            false,
            retry_key_bundle_children(),
        )
        .await;
    }

    /// Reading the session outside the per-peer lock let a concurrent resend
    /// rebuild it between the read and the delete, so the delete took the new
    /// session and left the peer worse off than before the retry. The read now
    /// happens under the lock the delete uses, so a session that appears while
    /// the lock is held is the one the decision is made against.
    #[tokio::test]
    async fn reconcile_reads_the_session_under_the_lock_it_deletes_with() {
        use wacore::libsignal::protocol::SessionRecord;

        let client = retry_repair_client("retry_repair_reconcile_lock").await;
        let peer = Jid::lid_device("100000000000123".to_string(), 5);
        let address = peer.to_protocol_address();

        // Stale session: its reg ID differs from the receipt's, so a reconcile
        // that reads it decides to delete.
        client
            .persistence_manager
            .backend()
            .put_session(
                address.as_str(),
                &valid_serialized_session(4242, vec![0xAA; 32]),
            )
            .await
            .unwrap();

        let lock = client.session_lock_for(address.as_str()).await;
        let guard = lock.lock().await;
        let reconcile = {
            let client = Arc::clone(&client);
            let peer = peer.clone();
            tokio::spawn(async move {
                let node = build_retry_receipt_with_registration(9999);
                client
                    .reconcile_retry_session(
                        &peer,
                        "RECONCILELOCK001",
                        1,
                        &node.as_node_ref(),
                        RetrySessionPolicy::AllowPq,
                    )
                    .await;
            })
        };
        // Let it run until it blocks on the lock. Reading before that point is
        // exactly the bug: it would pin the stale session as its decision.
        tokio::task::yield_now().await;

        // The resend that rebuilds the session, in the window the old order left
        // open. Its reg ID matches the receipt, so nothing should delete it.
        client
            .signal_cache
            .put_session(
                &address,
                SessionRecord::deserialize(&valid_serialized_session(9999, vec![0xBB; 32]))
                    .unwrap(),
            )
            .await;

        drop(guard);
        reconcile.await.unwrap();

        assert!(
            has_session(&client, &peer).await,
            "a session rebuilt while the lock was held must survive the reconcile"
        );
    }

    /// The cold mark is what invites the next send to distribute, so it may not
    /// be published before the session can carry the SKDM. A send holding the
    /// distribution guard would otherwise see a cold device, fail its SKDM
    /// against the still-missing session, and mark the whole list warm on its
    /// way out, putting the device right back in the state this repair exists
    /// to clear. The guard doubles as the observation point: while it is held,
    /// the install must already be visible and the mark must not be.
    #[tokio::test]
    async fn the_bundle_lands_before_the_device_is_published_cold() {
        let client = retry_repair_client("retry_repair_mark_order").await;
        let group: Jid = "120363021033254961@g.us".parse().unwrap();
        let group_key = group.to_string();
        let participant: Jid = "555003333@lid".parse().unwrap();

        // Bound record admitting this exact device, with the device
        // in the current roster: the legitimate-repair fixture the
        // authorization gate requires.
        let encoded = waproto::codec::message_to_vec(&hello());
        let bound = wrap_group_audience(&encoded, std::slice::from_ref(&participant)).unwrap();
        client
            .add_recent_message(&group, "MARKORDER001", &hello(), Some(Arc::new(bound)))
            .await;
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(wacore::client::context::GroupRoutingInfo::new(
                    vec![participant.clone()],
                    wacore::types::message::AddressingMode::Pn,
                )),
            )
            .await;

        client
            .persistence_manager
            .set_sender_key_status(&group_key, &[(participant.to_string().as_str(), true)])
            .await
            .unwrap();

        let guard = client.group_distribution_lock(&group).await;
        let repair = {
            let client = Arc::clone(&client);
            let group = group.clone();
            let participant = participant.clone();
            tokio::spawn(async move {
                drive_group_retry_with_keys(&client, &group, &participant, "MARKORDER001").await;
            })
        };

        // The install runs outside the guard, so it lands while the mark waits.
        let installed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !has_session(&client, &participant).await {
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(
            installed.is_ok(),
            "the bundle must install without waiting on the distribution guard"
        );
        assert_eq!(
            client
                .persistence_manager
                .get_sender_key_devices(&group_key)
                .await
                .unwrap(),
            vec![(participant.to_string(), true)],
            "the device stays warm until its session exists, so a send that holds \
             the guard skips it instead of failing an SKDM against it"
        );

        drop(guard);
        repair.await.unwrap();
        assert_eq!(
            client
                .persistence_manager
                .get_sender_key_devices(&group_key)
                .await
                .unwrap(),
            vec![(participant.to_string(), false)],
            "and the cold mark lands once the send releases the guard"
        );
    }

    /// The abort contract the hoist has to preserve, now that it fires before
    /// the lookup: a bundle that is present and rejected stops the retry, while
    /// an absent one is the ordinary keyless receipt and stops nothing.
    #[tokio::test]
    async fn install_retry_key_bundle_aborts_only_on_a_rejected_bundle() {
        use wacore_binary::builder::NodeBuilder;

        let client = retry_repair_client("retry_repair_bundle_abort").await;
        let group: Jid = "120363021033254960@g.us".parse().unwrap();
        let requester: Jid = "555002222@lid".parse().unwrap();
        let info = RetryChatInfo {
            chat: group.clone(),
            requester: requester.clone(),
            original_from: group,
            recipient: None,
            is_bot: false,
            is_fbid_bot_retry: false,
        };

        let keyless = NodeBuilder::new("receipt").build();
        assert!(
            client
                .install_retry_key_bundle(&info, &requester, &keyless.as_node_ref(), false)
                .await
                .is_some(),
            "a receipt with no <keys> has nothing to install and must not abort"
        );

        // A `<keys>` without the one-time `<key>`, which only an fbid bot may omit.
        let [registration, keys] = retry_key_bundle_children();
        let stripped: Vec<Node> = keys
            .children()
            .unwrap_or_default()
            .iter()
            .filter(|child| child.tag != "key")
            .cloned()
            .collect();
        let malformed = NodeBuilder::new("receipt")
            .children([
                registration,
                NodeBuilder::new("keys").children(stripped).build(),
            ])
            .build();
        assert!(
            !client
                .install_retry_key_bundle(&info, &requester, &malformed.as_node_ref(), false)
                .await
                .is_some(),
            "a present but rejected bundle must abort the retry"
        );
        assert!(
            !has_session(&client, &requester).await,
            "and must leave no half-built session behind"
        );
    }

    /// The base-key collision delete forces a fresh session, which only the
    /// resend rebuilds. So it stays behind the lookup: on a miss it would strand
    /// the device with no session at all, and no bundle to build one from.
    #[tokio::test]
    async fn base_key_collision_does_not_delete_the_session_without_the_message() {
        for cached in [true, false] {
            let client = retry_repair_client("retry_repair_collision").await;
            let group: Jid = "120363021033254958@g.us".parse().unwrap();
            let participant: Jid = "555000999@lid".parse().unwrap();
            let address = participant.to_protocol_address();
            let msg_id = "COLLISIONMISS001";
            let base_key = vec![0xAB; 32];

            let backend = client.persistence_manager.backend();
            backend
                .put_session(
                    address.as_str(),
                    &valid_serialized_session(4242, base_key.clone()),
                )
                .await
                .unwrap();
            // The stamp retry #2 would have left, so retry #3 sees an unchanged
            // base key and calls the session diverged.
            backend
                .save_base_key(address.as_str(), msg_id, &base_key)
                .await
                .unwrap();
            if cached {
                // Bound record admitting the requesting device, with
                // the device in the current roster.
                let encoded = waproto::codec::message_to_vec(&hello());
                let bound =
                    wrap_group_audience(&encoded, std::slice::from_ref(&participant)).unwrap();
                client
                    .add_recent_message(&group, msg_id, &hello(), Some(Arc::new(bound)))
                    .await;
                client
                    .get_group_cache()
                    .insert(
                        group.clone(),
                        Arc::new(wacore::client::context::GroupRoutingInfo::new(
                            vec![participant.clone()],
                            wacore::types::message::AddressingMode::Pn,
                        )),
                    )
                    .await;
            }

            drive_group_retry_at(&client, &group, "555000999@lid", msg_id, "3", false).await;
            client.flush_signal_cache().await.unwrap();

            assert_eq!(
                backend
                    .get_session(address.as_str())
                    .await
                    .unwrap()
                    .is_none(),
                cached,
                "cached={cached}: only a retry that resends may force a fresh session"
            );
        }
    }

    /// The retry #2 base-key stamp is keyed by message id and cleared only by a
    /// later retry for that same id, so a peer naming ids we never sent could
    /// grow the table without bound. Keeping the write behind the lookup bounds
    /// it to messages we actually hold.
    #[tokio::test]
    async fn base_key_is_not_stamped_for_a_message_we_no_longer_hold() {
        for cached in [true, false] {
            let client = retry_repair_client("retry_repair_base_key_stamp").await;
            let group: Jid = "120363021033254959@g.us".parse().unwrap();
            let participant: Jid = "555001111@lid".parse().unwrap();
            let address = participant.to_protocol_address();
            let msg_id = "BASEKEYSTAMP001";
            let base_key = vec![0xCD; 32];

            let backend = client.persistence_manager.backend();
            backend
                .put_session(
                    address.as_str(),
                    &valid_serialized_session(4243, base_key.clone()),
                )
                .await
                .unwrap();
            if cached {
                // Bound record admitting the requesting device, with
                // the device in the current roster.
                let encoded = waproto::codec::message_to_vec(&hello());
                let bound =
                    wrap_group_audience(&encoded, std::slice::from_ref(&participant)).unwrap();
                client
                    .add_recent_message(&group, msg_id, &hello(), Some(Arc::new(bound)))
                    .await;
                client
                    .get_group_cache()
                    .insert(
                        group.clone(),
                        Arc::new(wacore::client::context::GroupRoutingInfo::new(
                            vec![participant.clone()],
                            wacore::types::message::AddressingMode::Pn,
                        )),
                    )
                    .await;
            }

            drive_group_retry_at(&client, &group, "555001111@lid", msg_id, "2", false).await;

            assert_eq!(
                backend
                    .has_same_base_key(address.as_str(), msg_id, &base_key)
                    .await
                    .unwrap(),
                cached,
                "cached={cached}: a retry for an absent message must stamp nothing"
            );
        }
    }

    /// A broadcast-list participant is pairwise, so it has no sender key to mark
    /// cold, but its bundle is just as stranded: the route never consults the
    /// stored message's namespace, so its repair belongs ahead of the lookup with
    /// the sender-key routes rather than behind it with the DMs.
    #[tokio::test]
    async fn broadcast_list_retry_installs_the_key_bundle_without_the_cached_message() {
        for cached in [true, false] {
            let client = retry_repair_client("retry_repair_broadcast").await;
            let list: Jid = "12025550199@broadcast".parse().unwrap();
            assert!(list.is_broadcast_list());
            let participant: Jid = "12025550198@s.whatsapp.net".parse().unwrap();
            let msg_id = "BROADCASTMISS001";

            if cached {
                client
                    .add_recent_message(&list, msg_id, &hello(), None)
                    .await;
            }
            assert!(!has_session(&client, &participant).await);

            // The cached case resends, which needs a transport; the repair is
            // what is asserted either way.
            let _ = drive_retry(
                &client,
                &list,
                Some(&participant),
                msg_id,
                "1",
                false,
                retry_key_bundle_children(),
            )
            .await;

            assert!(
                has_session(&client, &participant).await,
                "cached={cached}: a broadcast-list bundle must install either way"
            );
            assert!(
                client
                    .persistence_manager
                    .get_sender_key_devices(&list.to_string())
                    .await
                    .unwrap()
                    .is_empty(),
                "cached={cached}: a pairwise route has no sender key to mark cold"
            );
        }
    }

    /// A device the server returns no prekey bundle for is dropped from the SKDM
    /// fan-out, so the `<keys>` its own receipt carries is the only session repair
    /// it will ever get. Behind the recent-message lookup, an expired message threw
    /// that bundle away and the device stayed unreachable across restarts.
    #[tokio::test]
    async fn group_retry_installs_the_key_bundle_without_the_cached_message() {
        for cached in [true, false] {
            let client = retry_repair_client("retry_repair_key_bundle").await;
            let group: Jid = "120363021033254955@g.us".parse().unwrap();
            let participant: Jid = "555000666@lid".parse().unwrap();
            let msg_id = "KEYBUNDLEMISS001";

            if cached {
                // Bound record admitting the requesting device, with
                // the device in the current roster: the authorized
                // path installs the bundle exactly as before.
                let encoded = waproto::codec::message_to_vec(&hello());
                let bound =
                    wrap_group_audience(&encoded, std::slice::from_ref(&participant)).unwrap();
                client
                    .add_recent_message(&group, msg_id, &hello(), Some(Arc::new(bound)))
                    .await;
                client
                    .get_group_cache()
                    .insert(
                        group.clone(),
                        Arc::new(wacore::client::context::GroupRoutingInfo::new(
                            vec![participant.clone()],
                            wacore::types::message::AddressingMode::Pn,
                        )),
                    )
                    .await;
            }
            assert!(!has_session(&client, &participant).await);

            drive_group_retry_with_keys(&client, &group, &participant, msg_id).await;

            assert!(
                has_session(&client, &participant).await,
                "cached={cached}: the receipt's key bundle must install a session either way"
            );
        }
    }

    /// WA Web's `hasDevice` gate returns from `handleRetryRequest` before
    /// `updateLocalSignalSession`, and the hoisted repair stays behind it: a
    /// keyless retry from an unknown device must not reach the session work,
    /// whose reg-ID branch would delete the stored session.
    #[tokio::test]
    async fn unknown_device_keyless_retry_returns_before_the_session_repair() {
        use wacore_binary::builder::NodeBuilder;

        let client = retry_repair_client("retry_repair_keyless_unknown").await;
        let group: Jid = "120363021033254956@g.us".parse().unwrap();
        // A companion device: device 0 is always known to the registry.
        let participant: Jid = "555000777:7@lid".parse().unwrap();
        let msg_id = "KEYLESSUNKNOWN001";

        client
            .persistence_manager
            .backend()
            .put_session(
                participant.to_protocol_address().as_str(),
                &valid_serialized_session(8888, vec![0xCC; 32]),
            )
            .await
            .unwrap();
        client
            .add_recent_message(&group, msg_id, &hello(), None)
            .await;

        drain_resend_limiter(&client, &group).await;
        // A reg ID that differs from the seeded session, so the reconcile would
        // delete it if the gate ever let the retry through.
        let registration = NodeBuilder::new("registration")
            .bytes(9999u32.to_be_bytes().to_vec())
            .build();
        drive_retry(
            &client,
            &group,
            Some(&participant),
            msg_id,
            "1",
            false,
            [registration],
        )
        .await
        .unwrap();

        assert!(
            has_session(&client, &participant).await,
            "the hasDevice gate returns before the reg-ID mismatch delete"
        );
    }

    /// The reported symptom: every message from the bot stuck on "waiting for
    /// this message" for one member, across reconnects. Once the cache-missed
    /// bundle lands, the pairwise encrypt the SKDM fan-out runs per target
    /// succeeds again, so that member is back in the next send.
    #[tokio::test]
    async fn skdm_encrypts_again_after_a_cache_missed_bundle_repair() {
        use wacore::libsignal::protocol::{CiphertextMessageType, message_encrypt};

        let client = retry_repair_client("retry_repair_skdm_encrypt").await;
        let group: Jid = "120363021033254957@g.us".parse().unwrap();
        let participant: Jid = "555000888@lid".parse().unwrap();
        let address = participant.to_protocol_address();

        let mut adapter = client.signal_adapter();
        assert!(
            message_encrypt(
                b"skdm",
                &address,
                &mut adapter.session_store,
                &mut adapter.identity_store,
            )
            .await
            .is_err(),
            "the device starts with no session, which is what strands it"
        );

        // No add_recent_message: the retry arrives after the message expired.
        drive_group_retry_with_keys(&client, &group, &participant, "SKDMENCRYPT001").await;

        let mut adapter = client.signal_adapter();
        let encrypted = message_encrypt(
            b"skdm",
            &address,
            &mut adapter.session_store,
            &mut adapter.identity_store,
        )
        .await
        .expect("the repaired session must encrypt the SKDM");
        assert_eq!(
            encrypted.message_type(),
            CiphertextMessageType::PreKey,
            "a session built from the receipt bundle sends its first SKDM as a pkmsg"
        );
    }

    /// A DM's encryption JID is only settled by the stored message: an alternate
    /// PN/LID hit rewrites it. So the DM repair stays behind the lookup, and a
    /// cache miss keeps returning before it rather than installing the bundle in
    /// a namespace the resend never uses.
    #[tokio::test]
    async fn dm_retry_cache_miss_keeps_the_repair_behind_the_lookup() {
        let client = retry_repair_client("retry_repair_dm_bundle_miss").await;
        let peer: Jid = "12025550123@s.whatsapp.net".parse().unwrap();

        drive_retry(
            &client,
            &peer,
            None,
            "DMBUNDLEMISS001",
            "1",
            false,
            retry_key_bundle_children(),
        )
        .await
        .unwrap();

        assert!(
            !has_session(&client, &peer).await,
            "a DM cache miss returns at the lookup, ahead of the key bundle"
        );
    }

    /// The other half of that choice: when the message IS cached under the
    /// alternate namespace, the rewrite still decides where the DM repair lands.
    /// Hoisting it would have installed the bundle under the LID address the
    /// resend never addresses.
    #[tokio::test]
    async fn dm_alt_chat_rewrite_still_places_the_repaired_session() {
        let client = retry_repair_client("retry_repair_dm_alt_chat").await;
        let pn: Jid = "12025550124@s.whatsapp.net".parse().unwrap();
        let lid: Jid = "236395184570387@lid".parse().unwrap();
        let msg_id = "DMALTCHAT001";

        // Stored before the mapping exists, so it lands under the PN key while
        // the retry's primary lookup resolves to LID and misses.
        client.add_recent_message(&pn, msg_id, &hello(), None).await;
        client
            .lid_pn_cache
            .add(&wacore::types::lid_pn::LidPnEntry {
                lid: lid.user.as_str().into(),
                phone_number: pn.user.as_str().into(),
                created_at: 0,
                learning_source: wacore::types::lid_pn::LearningSource::Usync,
            })
            .await;

        // The resend itself needs a transport; the repair is what is asserted.
        let _ = drive_retry(
            &client,
            &pn,
            None,
            msg_id,
            "1",
            false,
            retry_key_bundle_children(),
        )
        .await;

        assert!(
            has_session(&client, &pn).await,
            "the alternate hit puts the DM session in the stored message's namespace"
        );
        assert!(
            !has_session(&client, &lid).await,
            "and not in the namespace resolve_encryption_jid would have picked"
        );
    }

    #[tokio::test]
    #[allow(clippy::disallowed_methods)]
    async fn dm_alt_chat_rewrite_hosted_lid_preserves_hosted_server() {
        use wacore::adv::test_util;
        use waproto::protobuf::Message;

        let client = retry_repair_client("retry_repair_dm_alt_chat_hosted").await;
        let pn: Jid = "12025550124@s.whatsapp.net".parse().unwrap();
        let lid: Jid = "236395184570387@lid".parse().unwrap();
        let hosted_lid = lid.with_device_hosting(99, true);
        let hosted_pn = pn.with_device_hosting(99, true);
        let regular_pn = pn.with_device_hosting(99, false);
        let msg_id = "DMALTCHATHOSTED001";

        // Generate hosted companion keys with valid ADV proof
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let signed_prekey = KeyPair::generate(&mut rng);
        let one_time_prekey = KeyPair::generate(&mut rng);
        let identity = device.public_key.public_key_bytes();
        let account_key = account.public_key.public_key_bytes();
        let prekey_signature = device
            .private_key
            .calculate_signature(&signed_prekey.public_key.serialize(), &mut rng)
            .unwrap();

        let details = {
            let mut proto = wa::ADVDeviceIdentity::default();
            proto.key_index = Some(0);
            proto.device_type = Some(wa::ADVEncryptionType::HOSTED);
            proto
        }
        .encode_to_vec();

        let signed = test_util::signed_identity(
            &account,
            &device,
            &details,
            test_util::account_prefix(Some(wa::ADVEncryptionType::HOSTED)),
            Some(&[6, 6]),
            true,
        );

        let keys_node = NodeBuilder::new("keys")
            .children([
                NodeBuilder::new("type").bytes(vec![5]).build(),
                NodeBuilder::new("identity")
                    .bytes(identity.to_vec())
                    .build(),
                OneTimePreKeyNode::new(
                    1,
                    crate::OneTimePreKeyPublicKey::from_bytes(
                        *one_time_prekey.public_key.public_key_bytes(),
                    ),
                )
                .into_node(),
                SignedPreKeyNode::new(
                    2,
                    crate::SignedPreKeyPublicKey::from_bytes(
                        *signed_prekey.public_key.public_key_bytes(),
                    ),
                    crate::SignedPreKeySignature::from_bytes(prekey_signature),
                )
                .into_node(),
                NodeBuilder::new("device-identity")
                    .bytes(waproto::codec::adv_signed_device_identity_to_vec(&signed))
                    .build(),
            ])
            .build();

        // Seed account identity key in cache for ADV validation
        client
            .signal_cache
            .put_identity(
                &wacore::types::jid::adv_account_jid(&hosted_pn).to_protocol_address(),
                account_key,
            )
            .await;
        client
            .signal_cache
            .put_identity(
                &wacore::types::jid::adv_account_jid(&hosted_lid).to_protocol_address(),
                account_key,
            )
            .await;

        // Seed device list record with device 99 so device_known is true
        client
            .persistence_manager
            .backend()
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: lid.user.clone().into(),
                devices: [
                    wacore::store::traits::DeviceInfo::new(0, None),
                    wacore::store::traits::DeviceInfo::new(99, None),
                ]
                .into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();

        // Stored under PN key before LID mapping exists
        client.add_recent_message(&pn, msg_id, &hello(), None).await;
        client
            .lid_pn_cache
            .add(&wacore::types::lid_pn::LidPnEntry {
                lid: lid.user.as_str().into(),
                phone_number: pn.user.as_str().into(),
                created_at: 0,
                learning_source: wacore::types::lid_pn::LearningSource::Usync,
            })
            .await;

        let extra_nodes = [
            NodeBuilder::new("registration")
                .bytes(12345u32.to_be_bytes().to_vec())
                .build(),
            keys_node,
        ];

        let _ = drive_retry(&client, &hosted_lid, None, msg_id, "1", false, extra_nodes).await;

        assert!(
            has_session(&client, &hosted_pn).await,
            "alternate hit must install session under hosted PN server, not ordinary PN"
        );
        assert!(
            !has_session(&client, &regular_pn).await,
            "session must not be installed under non-hosted PN device"
        );
        assert!(
            !has_session(&client, &hosted_lid).await,
            "session must not remain under receipt's hosted LID namespace on alternate hit"
        );
    }

    #[test]
    fn alt_chat_rewrite_hosted_to_hosted_lid_preserves_hosted_variant() {
        use wacore_binary::Server;
        let requester = Jid::new("5511999999999", Server::Hosted).with_device(99);
        let alt_chat = Jid::lid("236395184570387");
        let resolved = Jid {
            user: alt_chat.user,
            server: alt_chat.server.with_hosting(requester.is_hosted()),
            device: requester.device,
            agent: requester.agent,
            integrator: requester.integrator,
        };
        assert_eq!(resolved.server, Server::HostedLid);
        assert_eq!(resolved.user, "236395184570387");
        assert_eq!(resolved.device, 99);
        assert!(resolved.is_hosted());
    }

    #[test]
    fn alt_chat_rewrite_hosted_lid_to_hosted_pn_preserves_hosted_variant() {
        use wacore_binary::Server;
        let requester = Jid::new("236395184570387", Server::HostedLid).with_device(99);
        let alt_chat = Jid::pn("5511999999999");
        let resolved = Jid {
            user: alt_chat.user,
            server: alt_chat.server.with_hosting(requester.is_hosted()),
            device: requester.device,
            agent: requester.agent,
            integrator: requester.integrator,
        };
        assert_eq!(resolved.server, Server::Hosted);
        assert_eq!(resolved.user, "5511999999999");
        assert_eq!(resolved.device, 99);
        assert!(resolved.is_hosted());
    }

    #[tokio::test]
    async fn unknown_participant_rotation_is_durable_after_the_retry() {
        use wacore::libsignal::protocol::{SENDERKEY_MESSAGE_CURRENT_VERSION, SenderKeyRecord};
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        use wacore_binary::builder::NodeBuilder;

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(PersistenceManager::new(backend.clone()).await.unwrap());
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm)
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .with_cache_config(config)
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let own_lid: Jid = "100000000001040:13@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own_lid.clone(),
            )))
            .await;
        let group: Jid = "120363021033254950@g.us".parse().unwrap();
        let group_id = group.to_string();
        let sender_key_name =
            SenderKeyName::from_parts(&group_id, own_lid.to_protocol_address().as_str());
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let key_pair = KeyPair::generate(&mut rng);
        let mut record = SenderKeyRecord::new_empty();
        record
            .add_sender_key_state(
                SENDERKEY_MESSAGE_CURRENT_VERSION,
                9,
                0,
                &[7; 32],
                key_pair.public_key,
                Some(key_pair.private_key),
            )
            .unwrap();
        client
            .signal_cache
            .put_sender_key(&sender_key_name, record)
            .await;
        client.flush_signal_cache().await.unwrap();
        assert!(
            backend
                .get_sender_key(sender_key_name.cache_key())
                .await
                .unwrap()
                .is_some()
        );

        client.enter_live_mode_for_tests();
        let msg_id = "ROTATEFLUSH001";
        client
            .add_recent_message(
                &group,
                msg_id,
                &{
                    let mut proto = wa::Message::default();
                    proto.conversation = Some("hi".into());
                    proto
                },
                None,
            )
            .await;
        let requester: Jid = "15551234002@s.whatsapp.net".parse().unwrap();
        let node = NodeBuilder::new("receipt")
            .attr("participant", &requester)
            .children([NodeBuilder::new("retry")
                .attr("id", msg_id)
                .attr("count", "1")
                .build()])
            .build();
        let node_ref = crate::test_utils::node_to_owned_ref(&node);
        let receipt = Receipt::builder()
            .source(crate::types::message::MessageSource {
                chat: group.clone(),
                sender: requester,
                is_group: true,
                ..Default::default()
            })
            .message_ids(vec![msg_id.into()])
            .timestamp(wacore::time::now_utc())
            .r#type(crate::types::presence::ReceiptType::Retry)
            .offline(false)
            .build();

        let _ = client.handle_retry_receipt(&receipt, &node_ref).await;
        assert!(
            backend
                .get_sender_key(sender_key_name.cache_key())
                .await
                .unwrap()
                .is_none(),
            "rotation must not leave the retired key durable"
        );
    }

    /// Atomicity guard for the per-peer session lock the retry caller wraps
    /// around the recreate check+stamp. The cache's get+insert is not atomic, and
    /// same-peer retries for different message_ids dispatch concurrently, so
    /// without the lock both could observe a cold history and recreate. Holding
    /// `session_lock_for` serializes the decision: exactly one recreate fires.
    /// (Mirrors the caller's lock; the matrix test covers the sequential logic.)
    #[tokio::test]
    async fn concurrent_same_peer_recreate_check_is_serialized() {
        let client =
            crate::test_utils::create_test_client_with_failing_http("concurrent_recreate").await;
        let jid = Jid::lid_device("999999999999993".to_string(), 3);

        // Seed a session so the retry>=2 throttle branch is exercised (the
        // no-session branch always stamps and would not show serialization).
        let session_bytes = valid_serialized_session(8888, vec![0xCC; 32]);
        client
            .persistence_manager
            .backend()
            .put_session(jid.to_protocol_address().as_str(), &session_bytes)
            .await
            .unwrap();

        let c1 = client.clone();
        let j1 = jid.clone();
        let task1 = async move {
            let addr = j1.to_protocol_address();
            let lock = c1.session_lock_for(addr.as_str()).await;
            let _g = lock.lock().await;
            c1.should_recreate_session(2, &j1.to_protocol_address())
                .await
                .is_some()
        };
        let c2 = client.clone();
        let j2 = jid.clone();
        let task2 = async move {
            let addr = j2.to_protocol_address();
            let lock = c2.session_lock_for(addr.as_str()).await;
            let _g = lock.lock().await;
            c2.should_recreate_session(2, &j2.to_protocol_address())
                .await
                .is_some()
        };
        let (a, b) = tokio::join!(task1, task2);

        assert_eq!(
            usize::from(a) + usize::from(b),
            1,
            "exactly one of two concurrent same-peer recreate checks may fire; \
             the per-peer session lock serializes the non-atomic get+insert"
        );
    }

    /// WA Web calls `ensureE2ESessions([g])` before resending for all chat types
    /// (RetryRequest.js:200). When the session already exists, this MUST be a
    /// fast no-op — otherwise group/status retries would hit the network on
    /// every receipt, defeating the cache. Regression guard for the group-branch
    /// call added alongside this test.
    #[tokio::test]
    async fn ensure_e2e_sessions_resolved_is_noop_when_session_exists() {
        use std::sync::atomic::Ordering;

        let client = crate::test_utils::create_test_client_with_failing_http(
            "group_retry_ensure_sessions_noop",
        )
        .await;

        // Bypass the offline-delivery wait that ensureE2ESessions does first.
        client.offline_sync_completed.store(true, Ordering::Relaxed);

        let resolved_jid = Jid::lid_device("100000000000199".to_string(), 17);
        let signal_address = resolved_jid.to_protocol_address();

        let session_bytes = valid_serialized_session(5555, vec![0xDD; 32]);
        client
            .persistence_manager
            .backend()
            .put_session(signal_address.as_str(), &session_bytes)
            .await
            .unwrap();

        // With a session present, no prekey fetch should happen (the test
        // client has no wired IQ responder, so a fetch would hang/error).
        client
            .ensure_e2e_sessions_resolved(std::slice::from_ref(&resolved_jid))
            .await
            .expect("no-op when session exists");
    }

    #[tokio::test]
    #[allow(clippy::disallowed_methods)]
    async fn retry_key_bundle_validates_hosted_adv_before_installing_session() {
        use wacore::adv::test_util;
        use waproto::protobuf::Message;
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let device = KeyPair::generate(&mut rng);
        let signed_prekey = KeyPair::generate(&mut rng);
        let one_time_prekey = KeyPair::generate(&mut rng);
        let identity = device.public_key.public_key_bytes();
        let account_key = account.public_key.public_key_bytes();
        let prekey_signature = device
            .private_key
            .calculate_signature(&signed_prekey.public_key.serialize(), &mut rng)
            .unwrap();
        for (jid, hosted_device) in test_util::device_cases() {
            for device_type in test_util::ENCRYPTION_TYPES {
                let details = {
                    let mut proto = wa::ADVDeviceIdentity::default();
                    proto.key_index = Some(0);
                    proto.device_type = device_type;
                    proto
                }
                .encode_to_vec();
                let acct_prefix = test_util::account_prefix(device_type);
                for include_account_key in [false, true] {
                    let client =
                        crate::test_utils::create_test_client_with_failing_http("retry_hosted_adv")
                            .await;
                    client
                        .signal_cache
                        .put_identity(
                            &wacore::types::jid::adv_account_jid(&jid).to_protocol_address(),
                            account_key,
                        )
                        .await;
                    for valid in [false, true] {
                        let dev_prefix: &[u8; 2] = if hosted_device == valid {
                            &[6, 6]
                        } else {
                            &[6, 1]
                        };
                        let signed = test_util::signed_identity(
                            &account,
                            &device,
                            &details,
                            acct_prefix,
                            Some(dev_prefix),
                            include_account_key,
                        );
                        let keys = NodeBuilder::new("keys")
                            .children([
                                NodeBuilder::new("type").bytes(vec![5]).build(),
                                NodeBuilder::new("identity")
                                    .bytes(identity.to_vec())
                                    .build(),
                                OneTimePreKeyNode::new(
                                    1,
                                    crate::OneTimePreKeyPublicKey::from_bytes(
                                        *one_time_prekey.public_key.public_key_bytes(),
                                    ),
                                )
                                .into_node(),
                                SignedPreKeyNode::new(
                                    2,
                                    crate::SignedPreKeyPublicKey::from_bytes(
                                        *signed_prekey.public_key.public_key_bytes(),
                                    ),
                                    crate::SignedPreKeySignature::from_bytes(prekey_signature),
                                )
                                .into_node(),
                                NodeBuilder::new("device-identity")
                                    .bytes(waproto::codec::adv_signed_device_identity_to_vec(
                                        &signed,
                                    ))
                                    .build(),
                            ])
                            .build();
                        let receipt = NodeBuilder::new("receipt")
                            .children([
                                NodeBuilder::new("registration")
                                    .bytes(12345u32.to_be_bytes().to_vec())
                                    .build(),
                                keys,
                            ])
                            .build();
                        let addr = jid.to_protocol_address();
                        let result = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            client.process_retry_key_bundle(
                                &receipt.as_node_ref(),
                                &jid,
                                false,
                                false,
                            ),
                        )
                        .await
                        .expect("retry bundle processing must complete");
                        if valid {
                            result.unwrap_or_else(|e| panic!("jid={jid} device_type={device_type:?} in_blob={include_account_key}: {e}"));
                        } else {
                            assert!(
                                result
                                    .unwrap_err()
                                    .to_string()
                                    .contains("device-identity ADV validation failed")
                            );
                        }
                        let snapshot = client.persistence_manager.get_device_snapshot();
                        let session = client
                            .signal_cache
                            .peek_session(&addr, &*snapshot.backend)
                            .await
                            .unwrap();
                        assert_eq!(
                            session.is_some(),
                            valid,
                            "jid={jid} device_type={device_type:?} in_blob={include_account_key}"
                        );
                        if let Some(session) = session {
                            assert_eq!(session.remote_registration_id().unwrap(), 12345);
                        }
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn retry_key_bundle_requires_one_time_prekey_except_fbid_bot() {
        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let (client, _sync_rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm)
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let remote_identity = IdentityKeyPair::generate(&mut rng);
        let signed_prekey = KeyPair::generate(&mut rng);
        let signed_prekey_signature = remote_identity
            .private_key()
            .calculate_signature(&signed_prekey.public_key.serialize(), &mut rng)
            .expect("signed prekey signature should be valid");

        let regular_requester = Jid::pn_device("559922223333", 1);
        let keys = NodeBuilder::new("keys")
            .children([
                NodeBuilder::new("type").bytes(vec![5]).build(),
                NodeBuilder::new("identity")
                    .bytes(
                        remote_identity
                            .identity_key()
                            .public_key()
                            .public_key_bytes()
                            .to_vec(),
                    )
                    .build(),
                SignedPreKeyNode::new(
                    100,
                    crate::SignedPreKeyPublicKey::from_bytes(
                        *signed_prekey.public_key.public_key_bytes(),
                    ),
                    crate::SignedPreKeySignature::from_bytes(signed_prekey_signature),
                )
                .into_node(),
            ])
            .build();
        let receipt = NodeBuilder::new("receipt")
            .children([
                NodeBuilder::new("registration")
                    .bytes(12345u32.to_be_bytes().to_vec())
                    .build(),
                keys,
            ])
            .build();

        let err = client
            .process_retry_key_bundle(&receipt.as_node_ref(), &regular_requester, false, false)
            .await
            .expect_err("regular retry without one-time prekey must be rejected");
        assert!(
            err.to_string()
                .contains("regular retry key bundle missing one-time prekey")
        );

        let fbid_bot_requester = Jid::new("200000000000002", wacore_binary::Server::Bot);
        client
            .process_retry_key_bundle(&receipt.as_node_ref(), &fbid_bot_requester, false, true)
            .await
            .expect("fbid bot retry without one-time prekey should establish a session");

        let snapshot = client.persistence_manager.get_device_snapshot();
        let session = client
            .signal_cache
            .peek_session(
                &fbid_bot_requester.to_protocol_address(),
                &*snapshot.backend,
            )
            .await
            .expect("session lookup should succeed");
        assert!(session.is_some());
    }

    #[test]
    fn bot_jid_detection() {
        // Test bot JID detection for bot message filtering
        use wacore_binary::JidExt as _;

        // Regular user JID - not a bot
        let regular_user: Jid = "1234567890@s.whatsapp.net".parse().unwrap();
        assert!(!regular_user.is_bot());

        // Bot JID with bot server
        let bot_server: Jid = "somebot@bot".parse().unwrap();
        assert!(bot_server.is_bot());

        // Legacy bot JID pattern (1313555...)
        let legacy_bot: Jid = "1313555123456@s.whatsapp.net".parse().unwrap();
        assert!(legacy_bot.is_bot());

        // Legacy bot JID pattern (131655500...)
        let legacy_bot2: Jid = "131655500123456@s.whatsapp.net".parse().unwrap();
        assert!(legacy_bot2.is_bot());

        // Similar but not bot (doesn't start with exact prefix)
        let not_bot: Jid = "1313556123456@s.whatsapp.net".parse().unwrap();
        assert!(!not_bot.is_bot());
    }

    #[test]
    fn extract_registration_id_from_node_test() {
        use wacore::protocol::retry::{
            extract_registration_id_from_node, extract_registration_id_from_node_ref,
        };
        use wacore_binary::{Attrs, Node};

        let reg_receipt = |bytes: Vec<u8>| Node {
            tag: Cow::Borrowed("receipt"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Nodes(vec![Node {
                tag: Cow::Borrowed("registration"),
                attrs: Attrs::new(),
                content: Some(NodeContent::Bytes(bytes)),
            }])),
        };

        // 4-byte registration ID.
        let parent = reg_receipt(vec![0x00, 0x01, 0x02, 0x03]);
        assert_eq!(extract_registration_id_from_node(&parent), Some(0x00010203));
        assert_eq!(
            extract_registration_id_from_node_ref(&parent.as_node_ref()),
            Some(0x00010203)
        );

        // 3-byte registration ID (variable length, left zero-padded).
        let parent_short = reg_receipt(vec![0x01, 0x02, 0x03]);
        assert_eq!(
            extract_registration_id_from_node(&parent_short),
            Some(0x00010203)
        );
        assert_eq!(
            extract_registration_id_from_node_ref(&parent_short.as_node_ref()),
            Some(0x00010203)
        );

        // Oversized (>4 byte) payload: rejected, not truncated, on both paths.
        let parent_oversized = reg_receipt(vec![0x01, 0x02, 0x03, 0x04, 0x05]);
        assert_eq!(extract_registration_id_from_node(&parent_oversized), None);
        assert_eq!(
            extract_registration_id_from_node_ref(&parent_oversized.as_node_ref()),
            None
        );

        // No registration node.
        let parent_no_reg = Node {
            tag: Cow::Borrowed("receipt"),
            attrs: Attrs::new(),
            content: Some(NodeContent::Nodes(vec![])),
        };
        assert_eq!(extract_registration_id_from_node(&parent_no_reg), None);
        assert_eq!(
            extract_registration_id_from_node_ref(&parent_no_reg.as_node_ref()),
            None
        );

        // Empty bytes.
        let parent_empty = reg_receipt(vec![]);
        assert_eq!(extract_registration_id_from_node(&parent_empty), None);
        assert_eq!(
            extract_registration_id_from_node_ref(&parent_empty.as_node_ref()),
            None
        );
    }

    #[test]
    fn group_or_status_detection_for_sender_key_handling() {
        // Test that both groups and status broadcasts trigger sender key handling
        use wacore_binary::JidExt as _;

        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        let status: Jid = "status@broadcast".parse().unwrap();
        let dm: Jid = "1234567890@s.whatsapp.net".parse().unwrap();

        // Both group and status should trigger sender key deletion
        assert!(group.is_group() || group.is_status_broadcast());
        assert!(status.is_group() || status.is_status_broadcast());

        // DM should NOT trigger sender key deletion
        assert!(!(dm.is_group() || dm.is_status_broadcast()));
    }

    #[test]
    fn retransmission_route_validation_is_strict_and_typed() {
        let direct: Jid = "12025550100@s.whatsapp.net".parse().unwrap();
        let requester: Jid = "12025550100:7@s.whatsapp.net".parse().unwrap();
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let status = Jid::status_broadcast();
        let broadcast: Jid = "1234567890@broadcast".parse().unwrap();

        assert!(matches!(
            validate_retransmission(&direct, &requester, "DM1", 1, Some(&direct)),
            Ok(RetransmissionRoute::Direct)
        ));
        assert!(matches!(
            validate_retransmission(&group, &requester, "GROUP1", 1, None),
            Ok(RetransmissionRoute::Group)
        ));
        assert!(matches!(
            validate_retransmission(&status, &requester, "STATUS1", 1, None),
            Ok(RetransmissionRoute::Status)
        ));
        assert!(matches!(
            validate_retransmission(&broadcast, &requester, "BROADCAST1", 1, None),
            Ok(RetransmissionRoute::BroadcastList)
        ));

        for (id, count) in [("ZERO", 0), ("", 1), ("MAX", MAX_RETRY_COUNT)] {
            assert!(
                validate_retransmission(&direct, &requester, id, count, None).is_err(),
                "invalid id/count pair must fail: {id:?}/{count}"
            );
        }
        assert!(
            validate_retransmission(&group, &requester, "GROUP2", 1, Some(&direct)).is_err(),
            "recipient is only meaningful on a direct retry"
        );
        assert!(
            validate_retransmission(&status, &group, "STATUS2", 1, None).is_err(),
            "a group JID cannot be a requesting status device"
        );
    }

    #[tokio::test]
    async fn public_peer_retransmission_requires_a_recipient() {
        let client = crate::test_utils::create_test_client().await;
        let own_pn: Jid = "12025550100:13@s.whatsapp.net".parse().unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                own_pn.clone(),
            )))
            .await;

        let chat: Jid = "12025550101@s.whatsapp.net".parse().unwrap();
        let requester = own_pn.with_device(7);
        let request = MessageRetransmission::new(
            chat,
            requester,
            wa::Message::default(),
            crate::MessageId::new("PEER-RETRY-1").unwrap(),
            1,
        );

        let error = client
            .retransmit_message(request)
            .await
            .expect_err("a peer route without its actual chat cannot be sent");
        assert!(matches!(error, SendError::InvalidRequest(_)));
        assert!(error.to_string().contains("requires a recipient"));
    }

    #[tokio::test]
    async fn public_direct_retransmission_binds_chat_to_routing_identity() {
        let client = crate::test_utils::create_test_client().await;
        let chat = Jid::pn("12025550104");
        let requester = Jid::pn_device("12025550105", 7);
        let bot_requester: Jid = "200000000000002@bot".parse().unwrap();

        for request in [
            MessageRetransmission::new(
                chat.clone(),
                requester,
                wa::Message::default(),
                crate::MessageId::new("DIRECT-CHAT-MISMATCH-1").unwrap(),
                1,
            ),
            MessageRetransmission::new(
                chat.clone(),
                bot_requester,
                wa::Message::default(),
                crate::MessageId::new("DIRECT-RECIPIENT-MISMATCH-1").unwrap(),
                1,
            )
            .with_recipient(Jid::pn("12025550106")),
        ] {
            let error = client
                .retransmit_message(request)
                .await
                .expect_err("an unrelated routing identity must be rejected");
            assert!(matches!(error, SendError::InvalidRequest(_)));
            assert!(error.to_string().contains("routing identity"));
        }
    }

    #[tokio::test]
    async fn public_direct_recipient_rejects_an_unrelated_requester() {
        let client = crate::test_utils::create_test_client().await;
        let chat = Jid::pn("12025550108");
        let request = MessageRetransmission::new(
            chat.clone(),
            Jid::pn_device("12025550109", 7),
            wa::Message::default(),
            crate::MessageId::new("DIRECT-RECIPIENT-SOURCE-1").unwrap(),
            1,
        )
        .with_recipient(chat);

        let error = client
            .retransmit_message(request)
            .await
            .expect_err("a normal remote user cannot declare a recipient route");
        assert!(matches!(error, SendError::InvalidRequest(_)));
        assert!(error.to_string().contains("local device or bot"));
    }

    #[tokio::test]
    async fn direct_retransmission_reports_identity_store_failure() {
        use crate::store::release::tests::ProbeBackend;
        let (mut probe, _) = ProbeBackend::new();
        probe.fail_before_method = Some((
            "get_lid_mapping",
            Arc::new(std::sync::atomic::AtomicBool::new(true)),
        ));
        let (client, _) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let request = MessageRetransmission::new(
            Jid::pn("12025550107"),
            Jid::lid("100000000000107"),
            wa::Message::default(),
            crate::MessageId::new("DIRECT-STORE-FAILURE").unwrap(),
            1,
        );
        let error = client.retransmit_message(request).await.unwrap_err();
        assert!(matches!(error, SendError::Store(_)));
        assert!(std::error::Error::source(&error).is_some());
    }

    #[tokio::test]
    async fn direct_retransmission_chat_accepts_known_pn_lid_alias() {
        let client = crate::test_utils::create_test_client().await;
        let pn = Jid::pn("12025550107");
        let lid = Jid::lid("100000000000107");
        client
            .lid_pn_cache
            .add(&wacore::types::lid_pn::LidPnEntry {
                lid: lid.user.as_str().into(),
                phone_number: pn.user.as_str().into(),
                created_at: 1,
                learning_source: wacore::types::lid_pn::LearningSource::Usync,
            })
            .await;

        assert!(client.jids_share_user_identity(&pn, &lid).await.unwrap());
        assert!(client.jids_share_user_identity(&lid, &pn).await.unwrap());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn public_retransmission_recaches_the_supplied_message() {
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 16;
        let client = crate::test_utils::create_test_client_with_config(
            "public_retransmission_cache",
            Arc::new(MockHttpClient),
            config,
        )
        .await;
        let chat = Jid::pn("12025550103");
        let requester = chat.with_device(7);
        crate::test_utils::seed_peer_session(&client, &requester).await;
        let message = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("retry me".into());
            proto
        };
        let message_id = "PUBLIC-RETRY-CACHE-1";

        // The fresh test session emits pkmsg and this client intentionally has
        // no device identity, so the wire attempt fails after the public API has
        // accepted and cached the supplied message.
        let result = client
            .retransmit_message(MessageRetransmission::new(
                chat.clone(),
                requester,
                message,
                crate::MessageId::new(message_id).unwrap(),
                1,
            ))
            .await;
        assert!(result.is_err());

        let (cached, alternate) = client
            .peek_recent_message(&chat, message_id)
            .await
            .expect("a later retry count must find the retransmitted message");
        assert!(alternate.is_none());
        assert_eq!(cached.conversation.as_deref(), Some("retry me"));
    }

    #[test]
    fn resolve_retry_chat_info_broadcast_uses_participant_device() {
        let broadcast = "1234567890@broadcast";
        let participant = "12025550101:9@s.whatsapp.net";
        let node = NodeBuilder::new("receipt")
            .attr("participant", participant)
            .build();
        let receipt = make_test_receipt(broadcast);
        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        assert!(info.chat.is_broadcast_list());
        assert_eq!(info.requester, participant.parse::<Jid>().unwrap());
    }

    /// The key-bundle policy is driven only by explicit force, stateless routing,
    /// and the retry threshold. The diagnostic reason must not change the wire
    /// shape of a first retry.
    #[test]
    fn retry_key_inclusion_matches_canonical_policy() {
        use wacore::protocol::retry::{should_include_keys, should_include_keys_with_policy};

        assert!(!should_include_keys(1, RetryReason::NoSession));
        assert!(!should_include_keys(
            1,
            RetryReason::UnknownCompanionNoPrekey
        ));
        assert!(should_include_keys_with_policy(1, true, false));
        assert!(should_include_keys_with_policy(1, false, true));
        assert!(should_include_keys(2, RetryReason::InvalidMessage));
        assert!(should_include_keys(3, RetryReason::BadMac));
    }

    /// Helper to build a DM Receipt for testing resolve_retry_chat_info.
    fn make_test_receipt(from: &str) -> Receipt {
        Receipt::builder()
            .source(crate::types::message::MessageSource {
                chat: from.parse().unwrap(),
                sender: from.parse().unwrap(),
                ..Default::default()
            })
            .message_ids(vec!["MSG001".into()])
            .timestamp(wacore::time::now_utc())
            .r#type(crate::types::presence::ReceiptType::Retry)
            .offline(false)
            .build()
    }

    #[test]
    fn resolve_retry_chat_info_dm_with_device() {
        use wacore_binary::builder::NodeBuilder;

        // Node attrs are unused in the DM branch (no participant lookup)
        let node = NodeBuilder::new("receipt").build();
        let receipt = make_test_receipt("5511999999999:33@s.whatsapp.net");
        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        // chat should be bare (device stripped)
        assert_eq!(info.chat.device(), 0);
        assert_eq!(info.chat.user, "5511999999999");
        assert!(info.chat.is_pn());

        // requester should preserve device 33
        assert_eq!(info.requester.device(), 33);
        assert_eq!(info.requester.user, "5511999999999");
    }

    #[test]
    fn resolve_retry_chat_info_lid_dm_with_device() {
        use wacore_binary::builder::NodeBuilder;

        let node = NodeBuilder::new("receipt").build();
        let receipt = make_test_receipt("236395184570386:5@lid");
        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        // chat should be bare LID (device stripped)
        assert_eq!(info.chat.device(), 0);
        assert_eq!(info.chat.user, "236395184570386");
        assert!(info.chat.is_lid());

        // requester should preserve device 5
        assert_eq!(info.requester.device(), 5);
        assert_eq!(info.requester.user, "236395184570386");
        assert!(info.requester.is_lid());
    }

    /// `info.recipient` must come from the receipt's `recipient` attribute,
    /// not derived from `info.chat`. Pre-fix, the DM resend used
    /// `info.chat.clone()` for the stanza's `recipient` — fine on the primary
    /// namespace but wrong whenever `take_recent_message` hit `alt_chat` (the
    /// original was sent under PN while the receipt arrived under LID, or
    /// vice-versa). WA Web's `WAWebHandleRetryRequest` forwards the receipt
    /// attr verbatim (`f && (k.recipient = f)`), so the resend's `recipient`
    /// matches the original outbound's namespace regardless of how the
    /// receipt's `from` was addressed.
    #[test]
    fn resolve_retry_chat_info_forwards_recipient_attribute_verbatim() {
        use wacore_binary::builder::NodeBuilder;

        // Cross-namespace shape: receipt `from` is LID, `recipient` is PN.
        let node = NodeBuilder::new("receipt")
            .attr("recipient", "5500000000123@s.whatsapp.net")
            .build();
        let receipt = make_test_receipt("100000000000456:5@lid");
        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        let recipient = info
            .recipient
            .as_ref()
            .expect("recipient must be populated from the node attr");
        assert_eq!(recipient.user, "5500000000123");
        assert!(recipient.is_pn(), "recipient namespace must be PN");
        assert_ne!(
            recipient.user, info.chat.user,
            "recipient must come from the node attr, not info.chat"
        );

        // Inverse: absent attr → None (drops `recipient` from the resend
        // stanza, mirroring WA Web's `f && (k.recipient = f)`).
        let node_no_recipient = NodeBuilder::new("receipt").build();
        let info_no_recipient =
            resolve_retry_chat_info(&receipt, &node_no_recipient.as_node_ref(), None, None);
        assert!(
            info_no_recipient.recipient.is_none(),
            "missing `recipient` attr must propagate as None"
        );
    }

    #[test]
    fn resolve_retry_chat_info_dm_bare() {
        use wacore_binary::builder::NodeBuilder;

        let node = NodeBuilder::new("receipt").build();
        let receipt = make_test_receipt("5511999999999@s.whatsapp.net");
        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        assert_eq!(info.chat.device(), 0);
        assert_eq!(info.requester.device(), 0);
        assert_eq!(info.chat, info.requester);
    }

    #[test]
    fn resolve_retry_chat_info_group() {
        use wacore_binary::builder::NodeBuilder;

        let node = NodeBuilder::new("receipt")
            .attr("from", "120363021033254949@g.us")
            .attr("id", "MSG001")
            .attr("participant", "236395184570386:33@lid")
            .attr("type", "retry")
            .build();
        let receipt = Receipt::builder()
            .source(crate::types::message::MessageSource {
                chat: "120363021033254949@g.us".parse().unwrap(),
                sender: "236395184570386:33@lid".parse().unwrap(),
                ..Default::default()
            })
            .message_ids(vec!["MSG001".into()])
            .timestamp(wacore::time::now_utc())
            .r#type(crate::types::presence::ReceiptType::Retry)
            .offline(false)
            .build();
        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        assert!(info.chat.is_group());
        assert_eq!(info.chat.user, "120363021033254949");
        assert!(info.requester.is_lid());
        assert_eq!(info.requester.device(), 33);
    }

    #[test]
    fn resolve_retry_chat_info_group_bot_device_marks_bot_namespace_only() {
        use wacore_binary::builder::NodeBuilder;

        let node = NodeBuilder::new("receipt")
            .attr("participant", "somebot:4@bot")
            .build();
        let receipt = Receipt::builder()
            .source(crate::types::message::MessageSource {
                chat: "120363021033254949@g.us".parse().unwrap(),
                sender: "somebot:4@bot".parse().unwrap(),
                ..Default::default()
            })
            .message_ids(vec!["MSG001".into()])
            .timestamp(wacore::time::now_utc())
            .r#type(crate::types::presence::ReceiptType::Retry)
            .offline(false)
            .build();

        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        assert!(info.chat.is_group());
        assert!(info.is_bot);
        assert!(!info.is_fbid_bot_retry);
    }

    #[test]
    fn resolve_retry_chat_info_group_primary_fbid_bot_marks_bot_retry() {
        use wacore_binary::builder::NodeBuilder;

        let node = NodeBuilder::new("receipt")
            .attr("participant", "somebot@bot")
            .build();
        let receipt = Receipt::builder()
            .source(crate::types::message::MessageSource {
                chat: "120363021033254949@g.us".parse().unwrap(),
                sender: "somebot@bot".parse().unwrap(),
                ..Default::default()
            })
            .message_ids(vec!["MSG001".into()])
            .timestamp(wacore::time::now_utc())
            .r#type(crate::types::presence::ReceiptType::Retry)
            .offline(false)
            .build();

        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        assert!(info.chat.is_group());
        assert!(info.is_bot);
        assert!(info.is_fbid_bot_retry);
    }

    /// A status retry may create the sender chain for the requester alone,
    /// but only once tracking is cleared. With the clear and its cold-mark
    /// fallback both failing, the retry must fail closed instead of leaving
    /// warm rows from the retired chain to validate against the new one.
    #[tokio::test]
    async fn status_retry_fails_closed_when_chain_creation_cannot_clear_tracking() {
        use std::str::FromStr;
        use wacore::libsignal::store::sender_key_name::SenderKeyName;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let own_pn = Jid::from_str("155500000201@s.whatsapp.net").unwrap();
        let own_lid = Jid::from_str("100000000000201@lid").unwrap();
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                own_pn.clone(),
            )))
            .await;
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own_lid.clone(),
            )))
            .await;
        let account = {
            let mut proto = wa::ADVSignedDeviceIdentity::default();
            proto.details = Some(vec![0u8; 32]);
            proto.account_signature_key = Some(vec![0u8; 32]);
            proto.account_signature = Some(vec![0u8; 64]);
            proto.device_signature = Some(vec![0u8; 64]);
            proto
        };
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetAccount(Some(
                account,
            )))
            .await;
        let requester = Jid::from_str("100000000000202:5@lid").unwrap();
        let other = Jid::from_str("100000000000203:0@lid").unwrap();
        crate::test_utils::seed_peer_session(&client, &requester).await;

        let chat = Jid::status_broadcast();
        let chat_key = chat.to_string();
        client
            .set_sender_key_status_for_devices(&chat_key, std::slice::from_ref(&other), true, false)
            .await
            .unwrap();
        let name = SenderKeyName::from_parts(&chat_key, own_lid.to_protocol_address().as_str());
        let backend = client.persistence_manager.backend();

        client
            .persistence_manager
            .fail_sender_key_device_status_writes_for_tests(true);
        client
            .persistence_manager
            .fail_sender_key_device_clears_for_tests(true);
        let failed = client
            .retransmit_status_message(
                chat.clone(),
                requester.clone(),
                Arc::new(wa::Message::text("status retry")),
                "STATUS-RETRY-CLEAR-1".to_string(),
                None,
            )
            .await;
        assert!(
            failed.is_err(),
            "the retry must fail closed when tracking cannot be cleared"
        );
        assert_eq!(
            transport.sent_count(),
            0,
            "no stanza may leave when the clear failed"
        );
        assert!(
            backend
                .get_sender_key(name.cache_key())
                .await
                .unwrap()
                .is_none(),
            "no chain may be created for the requester alone"
        );

        client
            .persistence_manager
            .fail_sender_key_device_status_writes_for_tests(false);
        client
            .persistence_manager
            .fail_sender_key_device_clears_for_tests(false);
        client
            .retransmit_status_message(
                chat.clone(),
                requester.clone(),
                Arc::new(wa::Message::text("status retry")),
                "STATUS-RETRY-CLEAR-2".to_string(),
                None,
            )
            .await
            .expect("the retry redistributes once tracking clears");
        assert!(transport.sent_count() > 0, "the retry stanza left");
        let rows = client
            .persistence_manager
            .get_sender_key_devices(&chat_key)
            .await
            .unwrap();
        let map = crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&rows);
        assert_eq!(
            map.device_has_key(&requester.user, requester.device),
            Some(true),
            "the requester holds the recreated chain"
        );
        assert_ne!(
            map.device_has_key(&other.user, other.device),
            Some(true),
            "the cleared recipient must redistribute, not stay warm"
        );
    }

    #[test]
    fn resolve_retry_chat_info_status_broadcast() {
        use wacore_binary::builder::NodeBuilder;

        let node = NodeBuilder::new("receipt")
            .attr("from", "status@broadcast")
            .attr("id", "3EB06D00CAB92340790621")
            .attr("participant", "236395184570386@lid")
            .attr("type", "retry")
            .build();
        let receipt = make_test_receipt("status@broadcast");
        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        assert!(info.chat.is_status_broadcast());
        // requester should be the participant, not status@broadcast
        assert!(info.requester.is_lid());
        assert_eq!(info.requester.user, "236395184570386");
    }

    #[test]
    fn resolve_retry_chat_info_status_broadcast_no_participant() {
        use wacore_binary::builder::NodeBuilder;

        // Missing participant attr (edge case) — falls back to sender
        let node = NodeBuilder::new("receipt")
            .attr("from", "status@broadcast")
            .attr("id", "MSG001")
            .attr("type", "retry")
            .build();
        let receipt = make_test_receipt("status@broadcast");
        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        assert!(info.chat.is_status_broadcast());
        assert!(info.requester.is_status_broadcast());
    }

    #[test]
    fn pending_retries_include_deferred_continuations_in_count() {
        let mut retries = PendingRetries::default();
        assert_eq!(retries.len(), 0);
        let owner = retries.claim_deferred("synthetic-retry").unwrap();
        assert_eq!(retries.len(), 1);
        retries.release_deferred("synthetic-retry", owner);
        assert_eq!(retries.len(), 0);
    }

    #[test]
    fn pending_retries_coalesce_to_the_highest_count_across_iterations() {
        fn queued(retry_count: u8, has_keys: bool) -> QueuedRetry {
            QueuedRetry {
                retry_count,
                has_keys,
                receipt: make_test_receipt("120363000000000001@g.us"),
                node: crate::test_utils::node_to_owned_ref(&NodeBuilder::new("receipt").build()),
                account: None,
                account_revision: 0,
            }
        }
        let mut pending = PendingRetries::default();
        let owner = match pending.claim("k", 1, false, || unreachable!("first claim owns")) {
            RetryClaim::Owner(owner) => owner,
            RetryClaim::Coalesced => panic!("first claim must own"),
        };
        // A lower count, then the higher count carrying keys, then an equal
        // count without keys: only the highest-count bundle survives.
        for (count, has_keys) in [(2, false), (3, true), (3, false), (2, true)] {
            assert!(matches!(
                pending.claim("k", count, has_keys, || queued(count, has_keys)),
                RetryClaim::Coalesced
            ));
        }
        assert_eq!(pending.len(), 1, "coalescing retains one entry per key");
        let next = pending.finish("k", owner).expect("successor queued");
        assert_eq!((next.retry_count, next.has_keys), (3, true));
        // Second iteration: a receipt arriving while the successor runs
        // coalesces the same way instead of being dropped.
        assert!(matches!(
            pending.claim("k", 4, true, || queued(4, true)),
            RetryClaim::Coalesced
        ));
        let next = pending.finish("k", owner).expect("second successor queued");
        assert_eq!(next.retry_count, 4);
        assert!(pending.finish("k", owner).is_none());
        assert_eq!(pending.len(), 0);

        // A disconnect clear retires the owner: its finish must not drain
        // or release the entry a later connection claimed under the key.
        let stale = match pending.claim("k", 1, false, || unreachable!()) {
            RetryClaim::Owner(owner) => owner,
            RetryClaim::Coalesced => panic!("claim after release must own"),
        };
        pending.clear();
        let fresh = match pending.claim("k", 1, false, || unreachable!()) {
            RetryClaim::Owner(owner) => owner,
            RetryClaim::Coalesced => panic!("claim after clear must own"),
        };
        assert_ne!(stale, fresh);
        assert!(pending.finish("k", stale).is_none());
        assert_eq!(pending.len(), 1, "stale owner left the fresh entry alone");
        assert!(pending.finish("k", fresh).is_none());
        assert_eq!(pending.len(), 0);
    }

    // Different participants get different keys; same participant keeps the same
    // key across retry counts so pending_retries serializes concurrent receipts.
    #[test]
    fn retry_processing_key_per_participant() {
        let msg_id = "3EB06D00CAB92340790621";

        let status_chat = Jid::status_broadcast();
        let status_participant_a: Jid = "236395184570386@lid".parse().unwrap();
        let status_participant_b: Jid = "559985213786@s.whatsapp.net".parse().unwrap();
        let status_key_a = build_retry_processing_key(&status_chat, msg_id, &status_participant_a);
        let status_key_b = build_retry_processing_key(&status_chat, msg_id, &status_participant_b);
        assert_ne!(
            status_key_a, status_key_b,
            "Different status participants must have different processing keys"
        );
        assert_eq!(
            status_key_a,
            build_retry_processing_key(&status_chat, msg_id, &status_participant_a),
            "Same participant must produce the same key — any retry count for that \
             participant serializes through pending_retries"
        );

        let dm_chat = Jid::pn("559911112222");
        let dm_device_a = Jid::pn_device("559922223333", 1);
        let dm_device_b = Jid::pn_device("559922223333", 2);
        let dm_key_a = build_retry_processing_key(&dm_chat, msg_id, &dm_device_a);
        let dm_key_b = build_retry_processing_key(&dm_chat, msg_id, &dm_device_b);
        assert_ne!(
            dm_key_a, dm_key_b,
            "Different DM requester devices must have different processing keys"
        );
        assert_eq!(
            dm_key_a,
            build_retry_processing_key(&dm_chat, msg_id, &dm_device_a),
            "Same DM requester device must produce the same processing key"
        );
    }

    /// Test that the recent message cache supports re-addition after take.
    /// This is critical for multi-device retries where another device can
    /// ask for the same message after the first retry already consumed it.
    #[tokio::test]
    async fn recent_message_cache_readd_after_take() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        // Enable L1 cache so MockBackend (which doesn't persist) works for this test
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        let (client, _sync_rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm.clone())
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .with_cache_config(config)
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("status text".to_string());
                proto
            });
            proto
        };

        for (chat, msg_id) in [
            (Jid::status_broadcast(), "STATUS_MSG_001".to_string()),
            (Jid::pn("559911112222"), "DM_MSG_001".to_string()),
        ] {
            client.add_recent_message(&chat, &msg_id, &msg, None).await;

            let taken = client.take_recent_message(&chat, &msg_id).await;
            assert!(taken.is_some(), "First take should succeed for {chat}");

            let (taken_msg, _) = taken.unwrap();
            client
                .add_recent_message(&chat, &msg_id, &taken_msg, None)
                .await;

            let taken2 = client.take_recent_message(&chat, &msg_id).await;
            assert!(
                taken2.is_some(),
                "Second take should succeed after re-add for {chat}"
            );
            assert_eq!(
                taken2
                    .unwrap()
                    .0
                    .extended_text_message
                    .as_option()
                    .unwrap()
                    .text
                    .as_deref(),
                Some("status text")
            );
        }
    }

    /// Message stored under bare JID should be found when looking up via bare
    /// JID (the path resolve_retry_chat_info now provides for DMs).
    #[tokio::test]
    async fn dm_retry_message_lookup_uses_bare_jid() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        let (client, _sync_rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm.clone())
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .with_cache_config(config)
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let bare_jid: Jid = "5511999999999@s.whatsapp.net".parse().unwrap();
        let msg_id = "RETRY_MSG_001";
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("test dm".into());
            proto
        };

        // Store under bare JID (how send_message stores it)
        client
            .add_recent_message(&bare_jid, msg_id, &msg, None)
            .await;

        // Lookup via bare JID should succeed (this is what info.chat provides)
        let taken = client.take_recent_message(&bare_jid, msg_id).await;
        assert!(taken.is_some(), "Lookup via bare JID should succeed");
        let (msg_out, alt_chat) = taken.unwrap();
        assert!(alt_chat.is_none(), "primary key should match for bare JID");

        // Re-add under bare JID
        client
            .add_recent_message(&bare_jid, msg_id, &msg_out, None)
            .await;

        // Second take should also work
        let taken2 = client.take_recent_message(&bare_jid, msg_id).await;
        assert!(
            taken2.is_some(),
            "Second lookup via bare JID should succeed after re-add"
        );
    }

    /// Alternate PN/LID key lookup: a message stored under PN should be found
    /// when the primary lookup resolves to LID (because a mapping was added
    /// between send time and retry time).
    #[tokio::test]
    async fn alternate_key_lookup_pn_to_lid() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        let (client, _sync_rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm.clone())
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .with_cache_config(config)
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let pn_jid: Jid = "5511999999999@s.whatsapp.net".parse().unwrap();
        let lid_jid: Jid = "236395184570386@lid".parse().unwrap();
        let msg_id = "RETRY_ALT_001";
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("alternate key test".into());
            proto
        };

        // Store under PN (no LID mapping existed at send time)
        client.add_recent_message(&pn_jid, msg_id, &msg, None).await;

        // Now add a LID mapping (simulates mapping arriving between send and retry)
        client
            .lid_pn_cache
            .add(&wacore::types::lid_pn::LidPnEntry {
                lid: lid_jid.user.as_str().into(),
                phone_number: pn_jid.user.as_str().into(),
                created_at: 0,
                learning_source: wacore::types::lid_pn::LearningSource::Usync,
            })
            .await;

        // Lookup via LID: primary key resolves to LID (miss),
        // alternate key falls back to PN (hit)
        let taken = client.take_recent_message(&lid_jid, msg_id).await;
        assert!(
            taken.is_some(),
            "Alternate PN key lookup should find message stored under PN"
        );
        let (msg_out, alt_chat) = taken.unwrap();
        let alt_chat = alt_chat.expect("should be found via alternate key");
        assert!(alt_chat.is_pn(), "alternate chat should be PN");
        assert_eq!(alt_chat.user, pn_jid.user);
        assert_eq!(msg_out.conversation.as_deref(), Some("alternate key test"));
    }

    /// swap_pn_lid_namespace should swap between PN and LID while preserving
    /// device/agent — this is the shared helper used for both alternate key
    /// computation and requester normalization after an alternate hit.
    #[tokio::test]
    async fn swap_pn_lid_namespace_preserves_device() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let (client, _sync_rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm.clone())
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let pn_jid: Jid = "5511999999999@s.whatsapp.net".parse().unwrap();
        let lid_jid: Jid = "236395184570386@lid".parse().unwrap();

        client
            .lid_pn_cache
            .add(&wacore::types::lid_pn::LidPnEntry {
                lid: lid_jid.user.as_str().into(),
                phone_number: pn_jid.user.as_str().into(),
                created_at: 0,
                learning_source: wacore::types::lid_pn::LearningSource::Usync,
            })
            .await;

        // LID:5 → PN:5
        let lid_with_device: Jid = "236395184570386:5@lid".parse().unwrap();
        let swapped = client.swap_pn_lid_namespace(&lid_with_device).await;
        let swapped = swapped.expect("should resolve LID→PN");
        assert!(swapped.is_pn());
        assert_eq!(swapped.user, "5511999999999");
        assert_eq!(swapped.device(), 5);

        // PN:3 → LID:3
        let pn_with_device: Jid = "5511999999999:3@s.whatsapp.net".parse().unwrap();
        let swapped = client.swap_pn_lid_namespace(&pn_with_device).await;
        let swapped = swapped.expect("should resolve PN→LID");
        assert!(swapped.is_lid());
        assert_eq!(swapped.user, "236395184570386");
        assert_eq!(swapped.device(), 3);

        // Group JID → None
        let group: Jid = "120363021033254949@g.us".parse().unwrap();
        assert!(client.swap_pn_lid_namespace(&group).await.is_none());
    }

    /// Alternate key lookup via PN input: message stored under PN, LID mapping
    /// added later, lookup via PN. Exercises the `server != server` optimization
    /// where `to` is used directly as alternate (no cache round-trip).
    #[tokio::test]
    async fn alternate_key_lookup_pn_input_server_changed() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        let (client, _sync_rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm.clone())
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .with_cache_config(config)
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let pn_jid: Jid = "5511999999999@s.whatsapp.net".parse().unwrap();
        let lid_jid: Jid = "236395184570386@lid".parse().unwrap();
        let msg_id = "RETRY_ALT_PN";
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("pn input alternate".into());
            proto
        };

        // Store under PN (no mapping at send time)
        client.add_recent_message(&pn_jid, msg_id, &msg, None).await;

        // Add LID mapping
        client
            .lid_pn_cache
            .add(&wacore::types::lid_pn::LidPnEntry {
                lid: lid_jid.user.as_str().into(),
                phone_number: pn_jid.user.as_str().into(),
                created_at: 0,
                learning_source: wacore::types::lid_pn::LearningSource::Usync,
            })
            .await;

        // Lookup via PN: resolve_encryption_jid maps to LID (primary),
        // primary misses, server changed (Lid != Pn) → uses `to` directly
        let taken = client.take_recent_message(&pn_jid, msg_id).await;
        assert!(
            taken.is_some(),
            "Should find message via server-changed path"
        );
        let (msg_out, alt_chat) = taken.unwrap();
        let alt_chat = alt_chat.expect("should be alternate hit");
        assert!(
            alt_chat.is_pn(),
            "alternate chat should be PN (the original input)"
        );
        assert_eq!(alt_chat.user, pn_jid.user);
        assert_eq!(msg_out.conversation.as_deref(), Some("pn input alternate"));
    }

    /// When no PN/LID mapping exists, no alternate is tried and take returns None.
    #[tokio::test]
    async fn no_alternate_without_mapping() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        let (client, _sync_rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm.clone())
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .with_cache_config(config)
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let lid_jid: Jid = "236395184570386@lid".parse().unwrap();
        let msg_id = "RETRY_NO_ALT";
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("no alternate".into());
            proto
        };

        // Store under LID, no PN mapping exists
        client
            .add_recent_message(&lid_jid, msg_id, &msg, None)
            .await;

        // Lookup via LID: primary hits directly (same namespace)
        let taken = client.take_recent_message(&lid_jid, msg_id).await;
        assert!(taken.is_some());
        let (_, alt_chat) = taken.unwrap();
        assert!(alt_chat.is_none(), "primary hit should have no alt_chat");

        // Now try looking up a message that doesn't exist at all
        let missing = client.take_recent_message(&lid_jid, "NONEXISTENT").await;
        assert!(missing.is_none(), "non-existent message should return None");
    }

    /// When both primary and alternate miss, take returns None.
    #[tokio::test]
    async fn alternate_key_both_miss() {
        let _ = env_logger::builder().is_test(true).try_init();

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let mut config = crate::cache_config::CacheConfig::default();
        config.recent_messages.capacity = 1_000;
        let (client, _sync_rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm.clone())
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .with_cache_config(config)
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let pn_jid: Jid = "5511999999999@s.whatsapp.net".parse().unwrap();
        let lid_jid: Jid = "236395184570386@lid".parse().unwrap();

        // Add mapping but don't store any message
        client
            .lid_pn_cache
            .add(&wacore::types::lid_pn::LidPnEntry {
                lid: lid_jid.user.as_str().into(),
                phone_number: pn_jid.user.as_str().into(),
                created_at: 0,
                learning_source: wacore::types::lid_pn::LearningSource::Usync,
            })
            .await;

        // Lookup via PN: primary (LID) misses, alternate (PN) also misses
        let taken = client.take_recent_message(&pn_jid, "MISSING").await;
        assert!(taken.is_none(), "both primary and alternate miss → None");
    }

    // --- Peer device / bot / original_from tests ---

    #[test]
    fn resolve_retry_chat_info_peer_device_with_recipient() {
        use wacore_binary::builder::NodeBuilder;

        // Peer retry: from=our own JID, recipient=the actual chat partner
        let our_pn: Jid = "5511999999999@s.whatsapp.net".parse().unwrap();
        let recipient: Jid = "5522888888888@s.whatsapp.net".parse().unwrap();

        let node = NodeBuilder::new("receipt")
            .attr("recipient", "5522888888888@s.whatsapp.net")
            .build();
        let receipt = make_test_receipt("5511999999999:2@s.whatsapp.net");

        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), Some(&our_pn), None);

        // Chat should be the recipient (the actual conversation partner)
        assert_eq!(info.chat.user, recipient.user);
        assert_eq!(info.chat.device(), 0, "chat should be bare");
        // Requester is still our device
        assert_eq!(info.requester.user, our_pn.user);
        assert_eq!(info.requester.device(), 2);
    }

    #[test]
    fn resolve_retry_chat_info_peer_primary_device_with_recipient() {
        use wacore_binary::builder::NodeBuilder;

        let our_pn: Jid = "15550000010@s.whatsapp.net".parse().unwrap();
        let partner: Jid = "15550000020@s.whatsapp.net".parse().unwrap();

        let node = NodeBuilder::new("receipt")
            .attr("recipient", "15550000020@s.whatsapp.net")
            .build();
        let receipt = make_test_receipt("15550000010@s.whatsapp.net");

        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), Some(&our_pn), None);

        assert_eq!(info.chat, partner);
        assert_eq!(info.requester, our_pn);
        assert_eq!(info.original_from, our_pn);
    }

    #[test]
    fn resolve_retry_chat_info_peer_device_without_recipient() {
        use wacore_binary::builder::NodeBuilder;

        // Peer retry without recipient attr has no target chat in WA Web.
        let our_pn: Jid = "5511999999999@s.whatsapp.net".parse().unwrap();
        let node = NodeBuilder::new("receipt").build();
        let receipt = make_test_receipt("5511999999999:2@s.whatsapp.net");

        let info =
            maybe_resolve_retry_chat_info(&receipt, &node.as_node_ref(), Some(&our_pn), None);

        assert!(info.is_none());
    }

    #[test]
    fn resolve_retry_chat_info_bot_with_recipient() {
        use wacore_binary::builder::NodeBuilder;

        // Bot retry: from=bot JID, recipient=actual chat
        let node = NodeBuilder::new("receipt")
            .attr("recipient", "5522888888888@s.whatsapp.net")
            .build();
        let receipt = make_test_receipt("131355500001@s.whatsapp.net");

        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        assert!(info.is_bot, "bot JID should be detected");
        assert!(
            !info.is_fbid_bot_retry,
            "legacy PN bots use the regular retry parser"
        );
        // Chat should be the recipient; requester stays the bot JID.
        assert_eq!(info.chat.user, "5522888888888");
        assert_eq!(info.chat.device(), 0);
        assert_eq!(info.requester.user, "131355500001");
        assert_eq!(info.requester.device(), 0);
    }

    #[test]
    fn resolve_retry_chat_info_bot_without_recipient() {
        use wacore_binary::builder::NodeBuilder;

        // Bot retry without recipient — falls through to normal DM path
        let node = NodeBuilder::new("receipt").build();
        let receipt = make_test_receipt("131355500001@s.whatsapp.net");

        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        assert!(info.is_bot);
        assert!(!info.is_fbid_bot_retry);
        // Without recipient, falls to from.to_non_ad()
        assert_eq!(info.chat.user, "131355500001");
    }

    #[test]
    fn resolve_retry_chat_info_fbid_bot_dm_marks_bot_retry() {
        use wacore_binary::builder::NodeBuilder;

        let node = NodeBuilder::new("receipt")
            .attr("recipient", "5522888888888@s.whatsapp.net")
            .build();
        let receipt = make_test_receipt("200000000000002@bot");

        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        assert!(info.is_bot);
        assert!(info.is_fbid_bot_retry);
        assert_eq!(info.chat.user, "5522888888888");
        assert_eq!(
            info.requester,
            "200000000000002@bot".parse::<Jid>().unwrap()
        );
    }

    #[test]
    fn resolve_retry_chat_info_preserves_original_from() {
        use wacore_binary::builder::NodeBuilder;

        // DM with device suffix — original_from preserves the raw receipt from
        // (WA Web: variable m = e.from, used as-is for stanza to)
        let node = NodeBuilder::new("receipt").build();
        let receipt = make_test_receipt("5511999999999:33@s.whatsapp.net");

        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        // original_from keeps the full JID including device
        assert_eq!(info.original_from.device(), 33);
        assert_eq!(info.original_from.user, "5511999999999");

        // chat is bare
        assert_eq!(info.chat.device(), 0);
        assert_eq!(info.chat.user, "5511999999999");
    }

    #[test]
    fn resolve_retry_chat_info_peer_via_lid() {
        use wacore_binary::builder::NodeBuilder;

        // Peer retry detected via LID (not PN)
        let our_lid: Jid = "236395184570386@lid".parse().unwrap();
        let recipient: Jid = "5522888888888@s.whatsapp.net".parse().unwrap();

        let node = NodeBuilder::new("receipt")
            .attr("recipient", "5522888888888@s.whatsapp.net")
            .build();
        let receipt = make_test_receipt("236395184570386:5@lid");

        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, Some(&our_lid));

        assert_eq!(info.chat.user, recipient.user);
        assert_eq!(info.chat.device(), 0);
        assert_eq!(info.requester.device(), 5);
    }

    #[test]
    fn resolve_retry_chat_info_hosted_requester_resolves_to_account_chat() {
        use wacore_binary::Server;
        use wacore_binary::builder::NodeBuilder;

        let node = NodeBuilder::new("receipt").build();
        let receipt = make_test_receipt("5511999999999:99@hosted");

        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        // Chat resolves to the ordinary account key (Server::Pn)
        assert_eq!(info.chat.server, Server::Pn);
        assert_eq!(info.chat.user, "5511999999999");
        assert_eq!(info.chat.device(), 0);

        // Requester preserves the exact retrying hosted device
        assert_eq!(info.requester.server, Server::Hosted);
        assert_eq!(info.requester.user, "5511999999999");
        assert_eq!(info.requester.device(), 99);

        // original_from preserves the raw receipt from
        assert_eq!(info.original_from.server, Server::Hosted);
        assert_eq!(info.original_from.device(), 99);
    }

    #[test]
    fn resolve_retry_chat_info_hosted_lid_requester_resolves_to_account_chat() {
        use wacore_binary::Server;
        use wacore_binary::builder::NodeBuilder;

        let node = NodeBuilder::new("receipt").build();
        let receipt = make_test_receipt("236395184570386:99@hosted.lid");

        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

        // Chat resolves to the ordinary account key (Server::Lid)
        assert_eq!(info.chat.server, Server::Lid);
        assert_eq!(info.chat.user, "236395184570386");
        assert_eq!(info.chat.device(), 0);

        // Requester preserves the exact retrying hosted.lid device
        assert_eq!(info.requester.server, Server::HostedLid);
        assert_eq!(info.requester.user, "236395184570386");
        assert_eq!(info.requester.device(), 99);
    }
    include!("retry_conformance_tests.rs");
}
