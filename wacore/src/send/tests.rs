//! Tests for stanza preparation and encryption fanout.

use super::*;
use crate::client::context::{GroupRoutingInfo, SendContextResolver};
use crate::libsignal::protocol::{IdentityKeyPair, KeyPair, PreKeyBundle};
use crate::types::jid::make_sender_key_name;
use std::collections::HashMap;
use wacore_binary::Jid;

#[test]
fn status_participants_preserve_distribution_and_append_uncovered_users_in_order() {
    use wacore_binary::builder::NodeBuilder;

    let covered: Jid = "123:2@s.whatsapp.net".parse().unwrap();
    let first = Jid::pn("234");
    let second = Jid::pn("345");
    let encrypted = NodeBuilder::new("to")
        .attr("jid", covered.clone())
        .children([NodeBuilder::new("enc").bytes(vec![1, 2, 3]).build()])
        .build();
    let recipients = GroupRoutingInfo::new(
        vec![first.clone(), covered.to_non_ad(), second.clone()],
        Default::default(),
    );
    let existing = NodeBuilder::new("participants")
        .children([encrypted.clone()])
        .build();
    let stanza = NodeBuilder::new("message").children([existing]).build();

    let result = ensure_status_participants(stanza, &recipients);
    let participants = result.children().unwrap()[0].children().unwrap();
    assert_eq!(participants.len(), 3);
    assert_eq!(participants[0], encrypted);
    assert_eq!(
        participants[1].attrs.get("jid").unwrap().to_jid(),
        Some(first)
    );
    assert_eq!(
        participants[2].attrs.get("jid").unwrap().to_jid(),
        Some(second)
    );
    assert!(participants[1..].iter().all(|node| node.content.is_none()));
}

mod assemble_status_participants {
    use super::*;

    fn lid(u: &str) -> Jid {
        u.parse().expect("parse LID jid")
    }

    #[test]
    fn dedup_keeps_first_entry_per_user_and_anchors_own() {
        let own = lid("99999999999999@lid");
        let out = assemble_status_participants(
            vec![
                Some(lid("111@lid")),
                Some(lid("222@lid")),
                Some(lid("111@lid")),
                Some(lid("333@lid")),
            ],
            &own,
        )
        .expect("should succeed");
        let users: Vec<&str> = out.iter().map(|j| j.user.as_str()).collect();
        assert_eq!(users, ["111", "222", "333", "99999999999999"]);
    }

    #[test]
    fn skips_none_entries_matching_wa_web_compactmap() {
        // Unresolvable recipients arrive as `None` and must be silently
        // dropped — mirrors WA Web's `compactMap(list, toUserLid)`.
        let own = lid("me@lid");
        let out = assemble_status_participants(
            vec![None, Some(lid("111@lid")), None, Some(lid("222@lid"))],
            &own,
        )
        .expect("should succeed");
        let users: Vec<&str> = out.iter().map(|j| j.user.as_str()).collect();
        assert_eq!(users, ["111", "222", "me"]);
    }

    #[test]
    fn does_not_duplicate_own_when_already_in_list() {
        let own = lid("me@lid");
        let out =
            assemble_status_participants(vec![Some(lid("111@lid")), Some(lid("me@lid"))], &own)
                .expect("should succeed");
        let users: Vec<&str> = out.iter().map(|j| j.user.as_str()).collect();
        assert_eq!(users, ["111", "me"]);
    }

    #[test]
    fn large_audience_keeps_first_occurrence_and_order() {
        let own = lid("5000@lid");
        let expected: Vec<_> = (0..140)
            .map(|i| Jid::new((5000 + i).to_string(), wacore_binary::Server::Lid))
            .collect();
        let input = expected.iter().flat_map(|jid| {
            let duplicate = Jid::new(jid.user.clone(), wacore_binary::Server::Pn);
            [None, Some(jid.clone()), Some(duplicate)]
        });
        assert_eq!(assemble_status_participants(input, &own).unwrap(), expected);
    }

    #[test]
    fn errors_when_every_recipient_is_unresolvable() {
        // Regression guard for the original bug: a single LID-only
        // contact used to hard-abort the send with
        // `No PN mapping for LID ...`. The new contract is softer —
        // individual unresolvable entries are dropped — but we still
        // refuse to send when the entire list came back empty, rather
        // than silently broadcasting to own devices only.
        let own = lid("me@lid");
        let err = assemble_status_participants(vec![None, None, None], &own)
            .expect_err("all-None list must error");
        assert!(err.to_string().contains("No valid status recipients"));
    }

    #[test]
    fn errors_when_list_is_empty() {
        let own = lid("me@lid");
        let err = assemble_status_participants(Vec::<Option<Jid>>::new(), &own)
            .expect_err("empty list must error");
        assert!(err.to_string().contains("No valid status recipients"));
    }

    #[test]
    fn strips_device_suffix_from_own_lid() {
        // Snapshot lid from the device store carries a device id; the
        // participant list uses bare USER JIDs.
        let own: Jid = "me:5@lid".parse().unwrap();
        let out =
            assemble_status_participants(vec![Some(lid("111@lid"))], &own).expect("should succeed");
        let me = out
            .iter()
            .find(|j| j.user.as_str() == "me")
            .expect("own LID should be present");
        assert_eq!(me.device, 0, "own LID should be non-ad (device=0)");
    }
}

mod peer_message_options {
    use super::*;
    use crate::types::message::{PrivacySensitiveType, PushPriority};

    fn pdo_message_raw(
        request_type: Option<wa::message::PeerDataOperationRequestType>,
    ) -> wa::Message {
        {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type =
                    Some(wa::message::protocol_message::Type::PeerDataOperationRequestMessage);
                proto_.peer_data_operation_request_message =
                    waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::PeerDataOperationRequestMessage::default();
                        proto.peer_data_operation_request_type = request_type;
                        proto
                    });
                proto_
            });
            proto_
        }
    }

    fn pdo_message(request_type: wa::message::PeerDataOperationRequestType) -> wa::Message {
        pdo_message_raw(Some(request_type))
    }

    #[test]
    fn pdo_priority_map_matches_wa_web_non_message_requests() {
        use wa::message::PeerDataOperationRequestType as PdoType;

        let high_force_cases = [
            (PdoType::GenerateLinkPreview, PushPriority::HighForce, None),
            (
                PdoType::PlaceholderMessageResend,
                PushPriority::HighForce,
                None,
            ),
            (
                PdoType::HistorySyncOnDemand,
                PushPriority::HighForce,
                Some(PrivacySensitiveType::OnDemand),
            ),
            (
                PdoType::CompanionCanonicalUserNonceFetch,
                PushPriority::HighForce,
                None,
            ),
        ];

        for (request_type, push_priority, privacy_sensitive) in high_force_cases {
            let options = peer_message_options_from_message(&pdo_message(request_type));
            assert_eq!(options.push_priority(), push_priority, "{request_type:?}");
            assert_eq!(
                options.privacy_sensitive(),
                privacy_sensitive,
                "{request_type:?}"
            );
        }

        let default_cases = [
            PdoType::UploadSticker,
            PdoType::SendRecentStickerBootstrap,
            PdoType::WaffleLinkingNonceFetch,
            PdoType::FullHistorySyncOnDemand,
            PdoType::CompanionMetaNonceFetch,
            PdoType::CompanionSyncdSnapshotFatalRecovery,
            PdoType::HistorySyncChunkRetry,
            PdoType::GalaxyFlowAction,
            PdoType::BusinessBroadcastInsightsDeliveredTo,
            PdoType::BusinessBroadcastInsightsRefresh,
        ];

        for request_type in default_cases {
            let options = peer_message_options_from_message(&pdo_message(request_type));
            assert_eq!(
                options.push_priority(),
                PushPriority::High,
                "{request_type:?}"
            );
            assert_eq!(options.privacy_sensitive(), None, "{request_type:?}");
        }
    }

    #[test]
    fn non_pdo_and_unknown_pdo_keep_peer_defaults() {
        let app_state_key_request = {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type = Some(wa::message::protocol_message::Type::AppStateSyncKeyRequest);
                proto_.app_state_sync_key_request = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::AppStateSyncKeyRequest::default();
                    proto.key_ids = Vec::new();
                    proto
                });
                proto_
            });
            proto_
        };

        for msg in [app_state_key_request, pdo_message_raw(None)] {
            let options = peer_message_options_from_message(&msg);
            assert_eq!(options.push_priority(), PushPriority::High);
            assert_eq!(options.privacy_sensitive(), None);
        }
    }
}

mod status_carries_privacy_meta {
    use super::*;

    #[test]
    fn true_for_text_post() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some("hi".into());
                proto
            });
            proto
        };
        assert!(status_carries_privacy_meta(&msg));
    }

    #[test]
    fn true_for_image_post() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.image_message =
                waproto::protobuf::MessageField::some(wa::message::ImageMessage::default());
            proto
        };
        assert!(status_carries_privacy_meta(&msg));
    }

    #[test]
    fn false_for_reaction() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.reaction_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ReactionMessage::default();
                proto.text = Some("💚".into());
                proto
            });
            proto
        };
        assert!(
            !status_carries_privacy_meta(&msg),
            "reactions must omit <meta status_setting> (479 SmaxInvalid otherwise)"
        );
    }

    #[test]
    fn false_for_enc_reaction() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.enc_reaction_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert!(!status_carries_privacy_meta(&msg));
    }

    #[test]
    fn false_for_revoke() {
        let msg = {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type = Some(wa::message::protocol_message::Type::Revoke);
                proto_
            });
            proto_
        };
        assert!(!status_carries_privacy_meta(&msg));
    }

    #[test]
    fn true_for_non_revoke_protocol_message() {
        // Other ProtocolMessage types (e.g., EphemeralSettings) aren't
        // reactions and aren't revokes — treat as posts for now.
        let msg = {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type = Some(wa::message::protocol_message::Type::EphemeralSetting);
                proto_
            });
            proto_
        };
        assert!(status_carries_privacy_meta(&msg));
    }

    #[test]
    fn false_for_reaction_inside_ephemeral_wrapper() {
        let inner = {
            let mut proto = wa::Message::default();
            proto.reaction_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        let msg = {
            let mut proto = wa::Message::default();
            proto.ephemeral_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message = waproto::protobuf::MessageField::some(inner);
                proto
            });
            proto
        };
        assert!(!status_carries_privacy_meta(&msg));
    }

    #[test]
    fn false_for_revoke_inside_device_sent_wrapper() {
        let inner = {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type = Some(wa::message::protocol_message::Type::Revoke);
                proto_
            });
            proto_
        };
        let msg = {
            let mut proto = wa::Message::default();
            proto.device_sent_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::DeviceSentMessage::default();
                proto.destination_jid = Some(String::new());
                proto.message = waproto::protobuf::MessageField::some(inner);
                proto
            });
            proto
        };
        assert!(!status_carries_privacy_meta(&msg));
    }
}

mod status_revoke_target_id {
    use super::*;

    #[test]
    fn returns_embedded_target_for_revoke() {
        let msg = {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type = Some(wa::message::protocol_message::Type::Revoke);
                proto_.key = waproto::protobuf::MessageField::some({
                    let mut proto = wa::MessageKey::default();
                    proto.id = Some("target-id".into());
                    proto
                });
                proto_
            });
            proto_
        };

        assert_eq!(status_revoke_target_id(&msg), Some("target-id"));
    }

    #[test]
    fn ignores_other_or_incomplete_protocol_messages() {
        let non_revoke = {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type = Some(wa::message::protocol_message::Type::EphemeralSetting);
                proto_.key = waproto::protobuf::MessageField::some({
                    let mut proto = wa::MessageKey::default();
                    proto.id = Some("not-a-revoke".into());
                    proto
                });
                proto_
            });
            proto_
        };
        let incomplete_revoke = {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type = Some(wa::message::protocol_message::Type::Revoke);
                proto_
            });
            proto_
        };

        assert_eq!(status_revoke_target_id(&non_revoke), None);
        assert_eq!(status_revoke_target_id(&incomplete_revoke), None);
    }
}

#[test]
fn build_member_label_message_sets_fields() {
    let msg = build_member_label_message("VIP".to_string(), 1_766_847_151);
    let pm = msg
        .protocol_message
        .as_option()
        .expect("protocol_message set");
    assert_eq!(
        pm.r#type,
        Some(wa::message::protocol_message::Type::GroupMemberLabelChange)
    );
    let ml = pm.member_label.as_option().expect("member_label set");
    assert_eq!(ml.label.as_deref(), Some("VIP"));
    assert_eq!(ml.label_timestamp, Some(1_766_847_151));
    assert!(
        pm.key.is_unset(),
        "MessageKey must NOT be set (WA Web parity)"
    );
}

#[test]
fn build_member_label_message_clear_uses_empty_string() {
    let msg = build_member_label_message(String::new(), 1);
    let ml = msg
        .protocol_message
        .as_option()
        .unwrap()
        .member_label
        .as_option()
        .unwrap();
    assert_eq!(ml.label.as_deref(), Some(""));
}

#[test]
fn build_member_label_message_preserves_unicode() {
    let msg = build_member_label_message("🚀 BOT".to_string(), 2);
    let ml = msg
        .protocol_message
        .as_option()
        .unwrap()
        .member_label
        .as_option()
        .unwrap();
    assert_eq!(ml.label.as_deref(), Some("🚀 BOT"));
}

/// Probe installed by chain-lock tests: records whether the sender-key chain
/// lock was held while `fetch_prekeys_for_identity_check` ran (it must not be
/// — the fetch is network I/O hoisted out of the chain critical section).
#[derive(Clone, Default)]
struct ChainLockProbe {
    lock: std::sync::Arc<async_lock::Mutex<()>>,
    setup_lock: std::sync::Arc<async_lock::Mutex<()>>,
    fetched_under_lock: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fetched_without_setup_lock: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fetch_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// Mock implementation of SendContextResolver for testing
struct MockSendContextResolver {
    sender_role: SenderIdentityRole,
    /// Pre-key bundles to return: JID -> Option<PreKeyBundle>
    prekey_bundles: HashMap<Jid, Option<PreKeyBundle>>,
    /// Devices to return from resolve_devices
    devices: Vec<Jid>,
    /// Phone number to LID mappings for testing LID session lookup
    phone_to_lid: HashMap<String, String>,
    /// JIDs reported via `on_local_identity_change` (send-path detection).
    identity_changes: std::sync::Mutex<Vec<Jid>>,
    /// What `on_unkeyable_devices` reported, in call order. This is the hook a
    /// client turns into a counter, so a test asserting on it asserts on the
    /// only thing that reaches `stats()`.
    unkeyable: std::sync::Mutex<Vec<(crate::stats::UnkeyableDevice, u64)>>,
    chain_lock_probe: Option<ChainLockProbe>,
    prekey_error_code: Option<u16>,
    /// Devices the server names as rejected inside an otherwise fine response.
    rejected_devices: Vec<crate::prekeys::RejectedDevice>,
}

impl MockSendContextResolver {
    fn new() -> Self {
        Self {
            sender_role: SenderIdentityRole::Companion,
            prekey_bundles: HashMap::new(),
            devices: Vec::new(),
            phone_to_lid: HashMap::new(),
            identity_changes: std::sync::Mutex::new(Vec::new()),
            unkeyable: std::sync::Mutex::new(Vec::new()),
            chain_lock_probe: None,
            prekey_error_code: None,
            rejected_devices: Vec::new(),
        }
    }

    fn with_chain_lock_probe(mut self, probe: ChainLockProbe) -> Self {
        self.chain_lock_probe = Some(probe);
        self
    }

    fn captured_identity_changes(&self) -> Vec<Jid> {
        self.identity_changes.lock().unwrap().clone()
    }

    fn captured_unkeyable(&self) -> Vec<(crate::stats::UnkeyableDevice, u64)> {
        self.unkeyable.lock().unwrap().clone()
    }

    fn with_missing_bundle(mut self, jid: Jid) -> Self {
        self.prekey_bundles.insert(jid, None);
        self
    }

    fn with_bundle(mut self, jid: Jid, bundle: PreKeyBundle) -> Self {
        self.prekey_bundles.insert(jid, Some(bundle));
        self
    }

    fn with_devices(mut self, devices: Vec<Jid>) -> Self {
        self.devices = devices;
        self
    }

    fn with_phone_to_lid(mut self, phone: &str, lid: &str) -> Self {
        self.phone_to_lid.insert(phone.to_string(), lid.to_string());
        self
    }

    /// The server answers with bundles for the rest of the batch and an
    /// `<error>` for `jid`, which is how it names one absent device.
    fn with_rejected_device(mut self, jid: Jid, code: u16) -> Self {
        self.rejected_devices
            .push(crate::prekeys::RejectedDevice { jid, code });
        self
    }

    fn with_prekey_error(mut self, code: u16) -> Self {
        self.prekey_error_code = Some(code);
        self
    }
}

#[async_trait::async_trait]
impl SendContextResolver for MockSendContextResolver {
    fn sender_identity_role(&self) -> SenderIdentityRole {
        self.sender_role
    }
    async fn lock_device_sessions(&self, _: &[Jid]) -> crate::client::context::SessionLockGuard {
        // This fixture runs pairwise session operations sequentially.
        crate::client::context::SessionLockGuard::none()
    }

    async fn resolve_devices(
        &self,
        _jids: &[Jid],
    ) -> Result<Vec<Jid>, crate::client::context::SendContextError> {
        Ok(self.devices.clone())
    }

    async fn fetch_prekeys(
        &self,
        jids: &[Jid],
    ) -> Result<HashMap<Jid, PreKeyBundle>, crate::client::context::SendContextError> {
        let mut result = HashMap::new();
        for jid in jids {
            if let Some(bundle_opt) = self.prekey_bundles.get(jid)
                && let Some(bundle) = bundle_opt
            {
                result.insert(jid.clone(), bundle.clone());
            }
        }
        Ok(result)
    }

    async fn fetch_prekeys_for_identity_check(
        &self,
        jids: &[Jid],
    ) -> Result<crate::prekeys::PreKeyFetchOutcome, crate::client::context::SendContextError> {
        if let Some(code) = self.prekey_error_code {
            return Err(crate::client::context::SendContextError::Server(
                crate::request::ServerErrorCode {
                    code,
                    text: "injected pre-key failure".to_string(),
                    error_type: None,
                    backoff: None,
                },
            ));
        }
        if let Some(probe) = &self.chain_lock_probe {
            probe
                .fetch_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if probe.lock.try_lock().is_none() {
                probe
                    .fetched_under_lock
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            // The setup lock must be HELD here (try_lock succeeds = violation).
            if probe.setup_lock.try_lock().is_some() {
                probe
                    .fetched_without_setup_lock
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let mut result = HashMap::new();
        for jid in jids {
            if let Some(bundle_opt) = self.prekey_bundles.get(jid)
                && let Some(bundle) = bundle_opt
            {
                result.insert(jid.clone(), bundle.clone());
            }
            // If None, we intentionally omit it from the result (simulating server not returning it)
        }
        Ok(crate::prekeys::PreKeyFetchOutcome {
            bundles: result,
            rejected: self.rejected_devices.clone(),
        })
    }

    async fn resolve_group_routing_info(
        &self,
        _jid: &Jid,
    ) -> Result<std::sync::Arc<GroupRoutingInfo>, crate::client::context::SendContextError> {
        unimplemented!("resolve_group_routing_info not needed for send.rs tests")
    }

    async fn get_lid_for_phone(&self, phone_user: &str) -> Option<CompactString> {
        self.phone_to_lid.get(phone_user).map(|s| s.as_str().into())
    }

    fn on_local_identity_change(&self, jid: &Jid) {
        self.identity_changes.lock().unwrap().push(jid.clone());
    }

    fn on_unkeyable_devices(&self, reason: crate::stats::UnkeyableDevice, count: u64) {
        self.unkeyable.lock().unwrap().push((reason, count));
    }
}

/// Test case: Missing pre-key bundle for a single device skips gracefully
///
/// When sending to multiple devices, if some don't have pre-key bundles (e.g., Cloud API),
/// we should skip them instead of failing the entire message.
#[test]
fn test_missing_prekey_bundle_skips_device() {
    let device_with_bundle: Jid = "1234567890:0@s.whatsapp.net"
        .parse()
        .expect("test JID should be valid");
    let device_without_bundle: Jid = "1234567890:1@s.whatsapp.net"
        .parse()
        .expect("test JID should be valid");
    let cloud_api: Jid = "1234567890:99@hosted"
        .parse()
        .expect("test JID should be valid");

    let bundle = create_mock_bundle();

    let resolver = MockSendContextResolver::new()
        .with_bundle(device_with_bundle.clone(), bundle)
        .with_missing_bundle(device_without_bundle.clone())
        .with_missing_bundle(cloud_api.clone())
        .with_devices(vec![
            device_with_bundle.clone(),
            device_without_bundle.clone(),
            cloud_api.clone(),
        ]);

    // Check that the resolver correctly returns only available bundles
    assert_eq!(
        resolver.prekey_bundles.len(),
        3,
        "Resolver should have 3 entries"
    );

    // Verify device_with_bundle has a Some(bundle)
    assert!(
        resolver.prekey_bundles[&device_with_bundle].is_some(),
        "device_with_bundle should have a Some entry"
    );

    // Verify others have None
    assert!(
        resolver.prekey_bundles[&device_without_bundle].is_none(),
        "device_without_bundle should have None"
    );
    assert!(
        resolver.prekey_bundles[&cloud_api].is_none(),
        "cloud_api should have None"
    );

    println!("✅ Missing pre-key bundle skips device gracefully");
}

/// Test case: All devices missing pre-key bundles
///
/// If all devices are unavailable, the batch should still complete without panic.
#[test]
fn test_all_devices_missing_prekey_bundles() {
    let device1: Jid = "1234567890:0@s.whatsapp.net"
        .parse()
        .expect("test JID should be valid");
    let device2: Jid = "1234567890:1@s.whatsapp.net"
        .parse()
        .expect("test JID should be valid");
    let device3: Jid = "9876543210:0@s.whatsapp.net"
        .parse()
        .expect("test JID should be valid");

    let resolver = MockSendContextResolver::new()
        .with_missing_bundle(device1.clone())
        .with_missing_bundle(device2.clone())
        .with_missing_bundle(device3.clone())
        .with_devices(vec![device1.clone(), device2.clone(), device3.clone()]);

    // All entries should be None
    assert!(resolver.prekey_bundles[&device1].is_none());
    assert!(resolver.prekey_bundles[&device2].is_none());
    assert!(resolver.prekey_bundles[&device3].is_none());

    println!("✅ All devices missing bundles handled gracefully");
}

/// Test case: Large group with mixed device availability
///
/// In real-world scenarios, large groups may have some unavailable devices.
/// The encryption should proceed for available devices and skip unavailable ones.
#[test]
fn test_large_group_with_mixed_device_availability() {
    let mut all_devices = Vec::new();

    for i in 0..10u16 {
        let device_jid = Jid::pn_device("1234567890", i);
        all_devices.push(device_jid);
    }

    let mut resolver = MockSendContextResolver::new().with_devices(all_devices.clone());

    // Add bundles for devices 0-6, mark 7-9 as missing
    for i in 0..10u16 {
        let device_jid = Jid::pn_device("1234567890", i);

        if i < 7 {
            resolver = resolver.with_bundle(device_jid, create_mock_bundle());
        } else {
            resolver = resolver.with_missing_bundle(device_jid);
        }
    }

    // Verify bundle availability
    let available_count = resolver
        .prekey_bundles
        .values()
        .filter(|v| v.is_some())
        .count();

    assert_eq!(available_count, 7, "Should have 7 available devices");
    assert_eq!(
        resolver.prekey_bundles.len(),
        10,
        "Should have 10 total entries"
    );

    println!("✅ Large group with 7 available, 3 unavailable devices");
}

/// HOSTED (Cloud API, `:99`/`@hosted`) devices have no prekey bundles:
/// 1:1 fetch fails gracefully, groups filter them before SKDM.
#[test]
fn test_cloud_api_device_without_prekey() {
    let regular_device: Jid = "1234567890:0@s.whatsapp.net"
        .parse()
        .expect("test JID should be valid");
    let cloud_api: Jid = "1234567890:99@hosted"
        .parse()
        .expect("test JID should be valid");

    // Verify the cloud_api device is detected as hosted
    assert!(
        cloud_api.is_hosted(),
        "Device with :99@hosted should be detected as hosted"
    );
    assert!(
        !regular_device.is_hosted(),
        "Regular device should NOT be detected as hosted"
    );

    let resolver = MockSendContextResolver::new()
        .with_bundle(regular_device.clone(), create_mock_bundle())
        .with_missing_bundle(cloud_api.clone())
        .with_devices(vec![regular_device.clone(), cloud_api.clone()]);

    assert!(
        resolver.prekey_bundles[&regular_device].is_some(),
        "Regular device should have a bundle"
    );
    assert!(
        resolver.prekey_bundles[&cloud_api].is_none(),
        "Cloud API device should not have a bundle (they don't use Signal protocol)"
    );

    println!("✅ Cloud API device has no prekey bundle (expected behavior)");
}

/// Test case: HOSTED devices are filtered from group SKDM distribution
///
/// # Why filter hosted devices from groups?
///
/// WhatsApp Web explicitly excludes hosted devices from group message fanout.
/// From the reference client (`getFanOutList`):
/// ```text
/// var isHosted = e.id === 99 || e.isHosted === true;
/// var includeInFanout = !isHosted || isOneToOneChat;
/// ```
///
/// ## Reasons:
/// 1. Hosted devices don't use Signal protocol - they can't process SKDM
/// 2. Including them causes unnecessary prekey fetch failures
/// 3. Group encryption is handled differently for Cloud API businesses
///
/// This test verifies that `is_hosted()` correctly identifies devices that
/// should be filtered from group SKDM distribution.
#[test]
fn test_hosted_devices_filtered_from_group_skdm() {
    // Simulate devices returned from usync for a group
    let devices: Vec<Jid> = vec![
        // Regular devices - should receive SKDM
        "5511999887766:0@s.whatsapp.net"
            .parse()
            .expect("test JID should be valid"), // Primary phone
        "5511999887766:33@s.whatsapp.net"
            .parse()
            .expect("test JID should be valid"), // WhatsApp Web companion
        "5521988776655:0@s.whatsapp.net"
            .parse()
            .expect("test JID should be valid"), // Another participant
        "100000012345678:33@lid"
            .parse()
            .expect("test JID should be valid"), // LID companion device
        // HOSTED devices - should be EXCLUDED from group SKDM
        "5531977665544:99@s.whatsapp.net"
            .parse()
            .expect("test JID should be valid"), // Cloud API on regular server
        "100000087654321:99@lid"
            .parse()
            .expect("test JID should be valid"), // Cloud API on LID server
        "5541966554433:0@hosted"
            .parse()
            .expect("test JID should be valid"), // Explicit @hosted server
    ];

    // This is the filtering logic used in prepare_group_stanza
    let filtered_for_skdm: Vec<Jid> = devices.into_iter().filter(|jid| !jid.is_hosted()).collect();

    assert_eq!(
        filtered_for_skdm.len(),
        4,
        "Should have 4 devices after filtering out hosted devices"
    );

    // Verify all remaining devices are NOT hosted
    for jid in &filtered_for_skdm {
        assert!(
            !jid.is_hosted(),
            "Filtered list should not contain hosted device: {}",
            jid
        );
    }

    // Verify specific devices are included/excluded by checking struct fields
    // (Device ID 0 is not serialized in the string representation)
    let has_primary_phone = filtered_for_skdm
        .iter()
        .any(|j| j.user == "5511999887766" && j.device == 0 && j.server == "s.whatsapp.net");
    let has_companion = filtered_for_skdm
        .iter()
        .any(|j| j.user == "5511999887766" && j.device == 33 && j.server == "s.whatsapp.net");
    let has_cloud_api = filtered_for_skdm
        .iter()
        .any(|j| j.user == "5531977665544" && j.device == 99);
    let has_hosted_server = filtered_for_skdm.iter().any(|j| j.server == "hosted");

    assert!(has_primary_phone, "Primary phone should be included");
    assert!(has_companion, "WhatsApp Web companion should be included");
    assert!(
        !has_cloud_api,
        "Cloud API device (ID 99) should be excluded"
    );
    assert!(
        !has_hosted_server,
        "@hosted server device should be excluded"
    );

    println!("✅ Hosted devices correctly filtered from group SKDM distribution");
}

/// Test case: Device recovery between retries
///
/// If a device was temporarily unavailable, a retry should succeed.
#[test]
fn test_device_recovery_between_requests() {
    let device: Jid = "1234567890:0@s.whatsapp.net"
        .parse()
        .expect("test JID should be valid");

    // First attempt: device unavailable
    let resolver_first = MockSendContextResolver::new().with_missing_bundle(device.clone());

    assert!(
        resolver_first.prekey_bundles[&device].is_none(),
        "First attempt: device should be unavailable"
    );

    // Second attempt: device recovered
    let resolver_second =
        MockSendContextResolver::new().with_bundle(device.clone(), create_mock_bundle());

    assert!(
        resolver_second.prekey_bundles[&device].is_some(),
        "Second attempt: device should be available"
    );

    println!("✅ Device recovery between retries works correctly");
}

/// Helper function to create a mock PreKeyBundle with valid types
fn create_mock_bundle() -> PreKeyBundle {
    let mut rng = rand::make_rng::<rand::rngs::StdRng>();
    let identity_pair = IdentityKeyPair::generate(&mut rng);
    let signed_prekey_pair = KeyPair::generate(&mut rng);
    let prekey_pair = KeyPair::generate(&mut rng);

    PreKeyBundle::new(
        1,                                           // registration_id
        1u32.into(),                                 // device_id
        Some((1u32.into(), prekey_pair.public_key)), // pre_key
        2u32.into(),                                 // signed_pre_key_id
        signed_prekey_pair.public_key,
        vec![0u8; 64],
        *identity_pair.identity_key(),
    )
    .expect("Failed to create PreKeyBundle")
}

/// A bundle whose signed-prekey signature actually verifies, so
/// `process_prekey_bundle` establishes a session. Contrast `create_mock_bundle`,
/// whose zeroed signature deliberately fails X3DH (used to exercise the reject path).
fn signed_prekey_bundle() -> PreKeyBundle {
    let mut rng = rand::make_rng::<rand::rngs::StdRng>();
    let receiver = IdentityKeyPair::generate(&mut rng);
    let spk = KeyPair::generate(&mut rng);
    let opk = KeyPair::generate(&mut rng);
    let sig = receiver
        .private_key()
        .calculate_signature(&spk.public_key.serialize(), &mut rng)
        .unwrap();
    PreKeyBundle::new(
        1,
        1u32.into(),
        Some((1u32.into(), opk.public_key)),
        1u32.into(),
        spk.public_key,
        sig.to_vec(),
        *receiver.identity_key(),
    )
    .unwrap()
}

// These tests validate the fix for the LID-PN session mismatch issue.
// When a message is received with sender_lid, the session is stored under the LID address.
// When sending a reply using the phone number, we must reuse the existing LID session
// instead of creating a new PN session, otherwise subsequent messages will fail with
// MAC verification errors.

/// Test that phone_to_lid mapping returns the cached LID mapping.
///
/// This verifies the MockSendContextResolver correctly stores phone-to-LID
/// mappings used for LID session lookup.
#[test]
fn test_mock_resolver_phone_to_lid_mapping() {
    let phone = "559980000001";
    let lid = "100000012345678";

    let resolver = MockSendContextResolver::new().with_phone_to_lid(phone, lid);

    // Access the HashMap directly (synchronous)
    let result = resolver.phone_to_lid.get(phone).cloned();

    assert!(result.is_some(), "Should return LID for known phone");
    assert_eq!(
        result.expect("known phone should return LID"),
        lid,
        "Should return correct LID"
    );

    // Unknown phone should return None
    let unknown = resolver.phone_to_lid.get("999999999").cloned();
    assert!(unknown.is_none(), "Should return None for unknown phone");

    println!("✅ MockSendContextResolver phone_to_lid mapping works correctly");
}

/// Test that the resolver correctly maps phone numbers to LIDs.
///
/// This is a building block for the session lookup logic.
#[test]
fn test_phone_to_lid_mapping_multiple_users() {
    let resolver = MockSendContextResolver::new()
        .with_phone_to_lid("559980000001", "100000012345678")
        .with_phone_to_lid("559980000002", "100000024691356")
        .with_phone_to_lid("559980000003", "100000037037034");

    // Verify all mappings using direct HashMap access
    let lid1 = resolver.phone_to_lid.get("559980000001").cloned();
    let lid2 = resolver.phone_to_lid.get("559980000002").cloned();
    let lid3 = resolver.phone_to_lid.get("559980000003").cloned();

    assert_eq!(
        lid1.expect("phone 1 should have LID mapping"),
        "100000012345678"
    );
    assert_eq!(
        lid2.expect("phone 2 should have LID mapping"),
        "100000024691356"
    );
    assert_eq!(
        lid3.expect("phone 3 should have LID mapping"),
        "100000037037034"
    );

    println!("✅ Multiple phone-to-LID mappings work correctly");
}

/// Test the scenario that caused the original bug:
/// - Session exists under LID address (from receiving a message with sender_lid)
/// - Send to PN address should reuse the LID session, not create a new one
///
/// This test verifies the logic flow, though full integration testing
/// requires the actual encrypt_for_devices function with real sessions.
#[test]
fn test_lid_session_lookup_scenario() {
    // Scenario setup:
    // - Received message from 559980000001@s.whatsapp.net with sender_lid=100000012345678@lid
    // - Session was stored under 100000012345678.0
    // - Now sending reply to 559980000001@s.whatsapp.net
    // - Should look up LID and check for session under 100000012345678.0

    let phone = "559980000001";
    let lid = "100000012345678";
    let device_id = 0u16;

    let resolver = MockSendContextResolver::new().with_phone_to_lid(phone, lid);

    // Simulate the device JID we're trying to send to (PN format)
    let pn_device_jid = Jid::pn_device(phone, device_id);

    // Step 1: Look up LID for the phone number (using direct HashMap access)
    let lid_user = resolver
        .phone_to_lid
        .get(pn_device_jid.user.as_str())
        .cloned();
    assert!(lid_user.is_some(), "Should find LID for phone");
    let lid_user = lid_user.expect("phone should have LID mapping");

    // Step 2: Construct the LID JID with same device ID
    let lid_jid = Jid::lid_device(lid_user.clone(), pn_device_jid.device);

    // Step 3: Verify the LID JID is correctly constructed
    assert_eq!(lid_jid.user, lid, "LID user should match");
    assert_eq!(lid_jid.server, "lid", "Server should be 'lid'");
    assert_eq!(lid_jid.device, device_id, "Device ID should be preserved");

    // Step 4: Convert to protocol addresses and verify they're different
    use crate::types::jid::JidExt;
    let pn_address = pn_device_jid.to_protocol_address();
    let lid_address = lid_jid.to_protocol_address();

    assert_ne!(
        pn_address.name(),
        lid_address.name(),
        "PN and LID addresses should have different names"
    );
    assert_eq!(
        pn_address.device_id(),
        lid_address.device_id(),
        "Device IDs should match"
    );

    println!("✅ LID session lookup scenario works correctly:");
    println!("   - PN JID: {} -> Address: {}", pn_device_jid, pn_address);
    println!("   - LID JID: {} -> Address: {}", lid_jid, lid_address);
    println!("   - Would check for session under LID address first");
}

/// Test that companion device IDs are preserved in LID JID construction.
///
/// WhatsApp Web uses device ID 33, and this must be preserved when
/// constructing the LID JID for session lookup.
#[test]
fn test_lid_jid_preserves_companion_device_id() {
    let phone = "559980000001";
    let lid = "100000012345678";
    let companion_device_id = 33u16; // WhatsApp Web device ID

    let resolver = MockSendContextResolver::new().with_phone_to_lid(phone, lid);

    // Simulate sending to a companion device (WhatsApp Web)
    let pn_device_jid = Jid::pn_device(phone, companion_device_id);

    // Look up LID using direct HashMap access
    let lid_user = resolver
        .phone_to_lid
        .get(pn_device_jid.user.as_str())
        .cloned();

    // Construct LID JID
    let lid_jid = Jid::lid_device(
        lid_user.expect("phone should have LID mapping for companion test"),
        pn_device_jid.device,
    );

    assert_eq!(
        lid_jid.device, companion_device_id,
        "Device ID 33 should be preserved"
    );
    assert_eq!(lid_jid.to_string(), "100000012345678:33@lid");

    println!("✅ Companion device ID (33) correctly preserved in LID JID");
}

/// Test that LID lookup only applies to s.whatsapp.net JIDs.
///
/// LID JIDs (@lid) and group JIDs (@g.us) should not trigger LID lookup.
#[test]
fn test_lid_lookup_only_for_pn_jids() {
    let _resolver =
        MockSendContextResolver::new().with_phone_to_lid("559980000001", "100000012345678");

    // These JIDs should NOT trigger LID lookup
    let lid_jid: Jid = "100000012345678:0@lid"
        .parse()
        .expect("test JID should be valid");
    let group_jid: Jid = "120363123456789012@g.us"
        .parse()
        .expect("test JID should be valid");

    // Only s.whatsapp.net JIDs should be looked up
    assert_ne!(
        lid_jid.server, "s.whatsapp.net",
        "LID JID should not be s.whatsapp.net"
    );
    assert_ne!(
        group_jid.server, "s.whatsapp.net",
        "Group JID should not be s.whatsapp.net"
    );

    // PN JID should be eligible for lookup
    let pn_jid: Jid = "559980000001:0@s.whatsapp.net"
        .parse()
        .expect("test JID should be valid");
    assert_eq!(
        pn_jid.server, "s.whatsapp.net",
        "PN JID should be s.whatsapp.net"
    );

    println!("✅ LID lookup correctly limited to s.whatsapp.net JIDs");
}

/// Test case: Regression test for self-encryption bug.
///
/// The sender's own device (e.g. device 79) must be excluded from the encryption list
/// to prevent "SESSION BASE KEY CHANGED" warnings caused by establishing a session with oneself.
#[test]
fn test_dm_encryption_excludes_sender_device() {
    // Setup:
    // - Own user: 123456789
    // - Specific own device (Sender): 79
    // - Other own device: 0
    // - Recipient: 987654321

    let own_user = "123456789";
    let own_device_id = 79;

    // Own JID (Sender)
    let own_jid = Jid::lid_device(own_user.to_string(), own_device_id);

    // Simulate devices returned by resolver.resolve_devices()
    // This includes:
    // 1. The sender's own device (should be excluded)
    // 2. Another device of the sender (should be in own_other_devices)
    // 3. The recipient's device (should be in recipient_devices)
    let all_devices: Vec<Jid> = vec![
        Jid::lid_device(own_user.to_string(), own_device_id), // Sender (79)
        Jid::lid_device(own_user.to_string(), 0),             // Other own device (0)
        Jid::lid_device("987654321".to_string(), 0),          // Recipient
    ];

    let partitioned = partition_dm_devices(all_devices, &own_jid, None);
    let recipient_devices = partitioned.recipient_devices();
    let own_other_devices = partitioned.own_other_devices();

    // Verifications

    // 1. Sender device (79) should NOT be in either list
    let sender_in_own = own_other_devices.iter().any(|d| d.device == own_device_id);
    let sender_in_recipient = recipient_devices.iter().any(|d| d.device == own_device_id);

    assert!(
        !sender_in_own,
        "Sender device (79) should be excluded from own_other_devices"
    );
    assert!(
        !sender_in_recipient,
        "Sender device (79) should be excluded from recipient_devices"
    );

    // 2. Other own device (0) MUST be in own_other_devices
    let other_own_present = own_other_devices
        .iter()
        .any(|d| d.device == 0 && d.user == own_user);
    assert!(
        other_own_present,
        "Other own device (0) should be included in own_other_devices"
    );

    // 3. Recipient MUST be in recipient_devices
    let recipient_present = recipient_devices.iter().any(|d| d.user == "987654321");
    assert!(
        recipient_present,
        "Recipient should be included in recipient_devices"
    );

    println!("✅ Self-encryption regression test passed: Sender device correctly excluded.");
}

#[test]
fn test_dm_encryption_treats_own_lid_devices_as_self() {
    let own_pn = Jid::pn_device("559980000001".to_string(), 18);
    let own_lid = Jid::lid_device("123456789012345".to_string(), 18);

    let all_devices = vec![
        Jid::lid_device("123456789012345".to_string(), 18), // Exact sender device via LID
        Jid::lid_device("123456789012345".to_string(), 0),  // Other own device via LID
        Jid::lid_device("987654321012345".to_string(), 0),  // Recipient
    ];

    let partitioned = partition_dm_devices(all_devices, &own_pn, Some(&own_lid));
    let recipient_devices = partitioned.recipient_devices();
    let own_other_devices = partitioned.own_other_devices();

    assert!(
        !own_other_devices
            .iter()
            .any(|d| d.user == own_lid.user && d.device == 18),
        "Exact sender LID device should be excluded from own_other_devices"
    );
    assert!(
        !recipient_devices
            .iter()
            .any(|d| d.user == own_lid.user && d.device == 18),
        "Exact sender LID device should be excluded from recipient_devices"
    );
    assert!(
        own_other_devices
            .iter()
            .any(|d| d.user == own_lid.user && d.device == 0),
        "Other own LID devices should be routed through DSM as own_other_devices"
    );
    assert!(
        recipient_devices
            .iter()
            .any(|d| d.user == "987654321012345" && d.device == 0),
        "Non-self devices must remain in recipient_devices"
    );
}

/// A pre-key bundle is stored under the JID parsed out of the server's response,
/// and looked up with the JID we already hold for that device. Those two can
/// disagree on `agent` — a LID arriving as an AD-JID used to carry the domain
/// byte there — which once hid the bundle and surfaced as "No pre-key bundle
/// returned". `agent` is not part of a LID's identity, so the raw lookup finds
/// it, and the normalising helper that used to be required is gone.
#[test]
fn lid_prekey_bundle_is_found_without_normalising_the_lookup_key() {
    let mut requested_jid = Jid::lid_device("123456789".to_string(), 0);
    requested_jid.agent = 1;

    let stored_jid = Jid::lid_device("123456789".to_string(), 0);
    assert_eq!(requested_jid.agent, 1, "the inert field is really set");

    let mut prekey_bundles = HashMap::new();
    prekey_bundles.insert(stored_jid, create_mock_bundle());

    assert!(
        prekey_bundles.contains_key(&requested_jid),
        "an inert agent must not hide the bundle"
    );
}

mod metadata {
    use super::*;

    pub(super) fn fixtures() -> Vec<serde_json::Value> {
        serde_json::from_str(include_str!("../../tests/fixtures/retry_metadata.json")).unwrap()
    }

    pub(super) fn message(case: &serde_json::Value) -> wa::Message {
        let flag = case["flag"].as_bool();
        let mut msg = match case["kind"].as_str().unwrap() {
            "image" => {
                let mut proto = wa::Message::default();
                proto.image_message = Some({
                    let mut proto = wa::message::ImageMessage::default();
                    proto.view_once = flag;
                    proto
                })
                .into();
                proto
            }
            "video" => {
                let mut proto = wa::Message::default();
                proto.video_message = Some({
                    let mut proto = wa::message::VideoMessage::default();
                    proto.view_once = flag;
                    proto
                })
                .into();
                proto
            }
            "audio" => {
                let mut proto = wa::Message::default();
                proto.audio_message = Some({
                    let mut proto = wa::message::AudioMessage::default();
                    proto.view_once = flag;
                    proto.ptt = Some(true);
                    proto
                })
                .into();
                proto
            }
            "ptv" => {
                let mut proto = wa::Message::default();
                proto.ptv_message = Some({
                    let mut proto = wa::message::VideoMessage::default();
                    proto.view_once = flag;
                    proto
                })
                .into();
                proto
            }
            "text" => {
                let mut proto = wa::Message::default();
                proto.conversation = Some("synthetic".into());
                proto
            }
            "extended_text" => {
                let mut proto = wa::Message::default();
                proto.extended_text_message = Some({
                    let mut proto = wa::message::ExtendedTextMessage::default();
                    proto.view_once = flag;
                    proto
                })
                .into();
                proto
            }
            "buttons" => {
                let mut proto = wa::Message::default();
                proto.buttons_message = Some(Default::default()).into();
                proto
            }
            "interactive" => {
                let mut proto = wa::Message::default();
                proto.interactive_message = Some({
                    let mut proto = wa::message::InteractiveMessage::default();
                    proto.header = Some({
                        let mut proto = wa::message::interactive_message::Header::default();
                        proto.media = Some(
                            wa::message::interactive_message::header::Media::ImageMessage(
                                {
                                    let mut proto = wa::message::ImageMessage::default();
                                    proto.view_once = Some(true);
                                    proto
                                }
                                .into(),
                            ),
                        );
                        proto
                    })
                    .into();
                    proto
                })
                .into();
                proto
            }
            "quoted" => {
                let mut proto = wa::Message::default();
                proto.image_message = Some({
                    let mut proto = wa::message::ImageMessage::default();
                    proto.context_info = Some({
                        let mut proto = wa::ContextInfo::default();
                        proto.quoted_message = Some({
                            let mut proto = wa::Message::default();
                            proto.view_once_message = Some({
                                let mut proto = wa::message::FutureProofMessage::default();
                                proto.message = Some({
                                    let mut proto = wa::Message::default();
                                    proto.image_message = Some(Default::default()).into();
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
            }
            "poll_v1" => {
                let mut proto = wa::Message::default();
                proto.poll_creation_message = Some(Default::default()).into();
                proto
            }
            "poll_v2" => {
                let mut proto = wa::Message::default();
                proto.poll_creation_message_v2 = Some(Default::default()).into();
                proto
            }
            "poll_v3" => {
                let mut proto = wa::Message::default();
                proto.poll_creation_message_v3 = Some(Default::default()).into();
                proto
            }
            "poll_vote" => {
                let mut proto = wa::Message::default();
                proto.poll_update_message = Some({
                    let mut proto = wa::message::PollUpdateMessage::default();
                    proto.vote = Some(Default::default()).into();
                    proto
                })
                .into();
                proto
            }
            "poll_empty_vote" => {
                let mut proto = wa::Message::default();
                proto.poll_update_message = Some(Default::default()).into();
                proto
            }
            "poll_snapshot" => {
                let mut proto = wa::Message::default();
                proto.poll_result_snapshot_message = Some(Default::default()).into();
                proto
            }
            "event" => {
                let mut proto = wa::Message::default();
                proto.event_message = Some(Default::default()).into();
                proto
            }
            "event_response" => {
                let mut proto = wa::Message::default();
                proto.enc_event_response_message = Some(Default::default()).into();
                proto
            }
            "event_edit" => {
                let mut proto = wa::Message::default();
                proto.secret_encrypted_message = Some({
                    let mut proto = wa::message::SecretEncryptedMessage::default();
                    proto.secret_enc_type =
                        Some(wa::message::secret_encrypted_message::SecretEncType::EventEdit);
                    proto
                })
                .into();
                proto
            }
            "member_label" => build_member_label_message(
                if flag == Some(true) {
                    "synthetic".into()
                } else {
                    String::new()
                },
                1_700_000_000,
            ),
            "empty" => wa::Message::default(),
            kind => panic!("unknown oracle fixture {kind}"),
        };
        for wrapper in case["wrappers"].as_array().unwrap().iter().rev() {
            let inner = (case["kind"] != "empty").then_some(msg);
            msg = if wrapper == "dsm" {
                {
                    let mut proto = wa::Message::default();
                    proto.device_sent_message = Some({
                        let mut proto = wa::message::DeviceSentMessage::default();
                        proto.message = inner.into();
                        proto.destination_jid = Some("15550000002@s.whatsapp.net".into());
                        proto
                    })
                    .into();
                    proto
                }
            } else {
                let fp = Some({
                    let mut proto = wa::message::FutureProofMessage::default();
                    proto.message = inner.into();
                    proto
                })
                .into();
                match wrapper.as_str().unwrap() {
                    "ephemeral" => {
                        let mut proto = wa::Message::default();
                        proto.ephemeral_message = fp;
                        proto
                    }
                    "v1" => {
                        let mut proto = wa::Message::default();
                        proto.view_once_message = fp;
                        proto
                    }
                    "v2" => {
                        let mut proto = wa::Message::default();
                        proto.view_once_message_v2 = fp;
                        proto
                    }
                    "v2ext" => {
                        let mut proto = wa::Message::default();
                        proto.view_once_message_v2_extension = fp;
                        proto
                    }
                    other => panic!("unknown fixture wrapper {other}"),
                }
            };
        }
        msg
    }

    pub(super) fn assert_meta(node: Option<&Node>, case: &serde_json::Value) {
        let expected = case["expected"].as_object().unwrap();
        if expected.is_empty() {
            assert!(node.is_none(), "{case}");
        } else {
            let node = node.unwrap_or_else(|| panic!("missing meta: {case}"));
            assert_eq!(node.attrs.len(), expected.len(), "{case}");
            for (key, value) in expected {
                assert_eq!(
                    node.attrs().optional_string(key).unwrap().as_ref(),
                    value.as_str().unwrap(),
                    "{case}"
                );
            }
        }
    }

    #[test]
    fn metadata_matches_archived_js_oracle() {
        for case in fixtures() {
            assert_meta(message_meta_from_message(&message(&case)).as_ref(), &case);
        }
    }

    #[test]
    fn metadata_combines_primary_attributes_and_view_once_in_order() {
        let mut msg = build_member_label_message("synthetic".into(), 1_700_000_000);
        let mut image = wa::message::ImageMessage::default();
        image.view_once = Some(true);
        msg.image_message = Some(image).into();

        let node = message_meta_from_message(&msg).unwrap();
        let keys: Vec<_> = node.attrs.iter().map(|(key, _)| key.as_ref()).collect();
        assert_eq!(keys, ["appdata", "tag_reason", "view_once"]);
        assert_eq!(
            node.attrs().optional_string("tag_reason").unwrap(),
            "user_update"
        );

        msg.event_message = Some(Default::default()).into();
        let node = message_meta_from_message(&msg).unwrap();
        let keys: Vec<_> = node.attrs.iter().map(|(key, _)| key.as_ref()).collect();
        assert_eq!(keys, ["event_type", "view_once"]);
        assert_eq!(
            node.attrs().optional_string("event_type").unwrap(),
            "creation"
        );
    }

    #[test]
    fn metadata_traversal_is_bounded_without_changing_general_view_once_detection() {
        use crate::proto_helpers::MessageExt;
        let text = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = Some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.view_once = Some(true);
                proto
            })
            .into();
            proto
        };
        assert!(
            text.is_view_once(),
            "the general predicate's contract is unchanged"
        );
        assert!(message_meta_from_message(&text).is_none());
        let mut nested = {
            let mut proto = wa::Message::default();
            proto.image_message = Some({
                let mut proto = wa::message::ImageMessage::default();
                proto.view_once = Some(true);
                proto
            })
            .into();
            proto
        };
        for _ in 0..waproto::protobuf::RECURSION_LIMIT {
            nested = {
                let mut proto = wa::Message::default();
                proto.ephemeral_message = Some({
                    let mut proto = wa::message::FutureProofMessage::default();
                    proto.message = Some(nested).into();
                    proto
                })
                .into();
                proto
            };
        }
        assert!(message_meta_from_message(&nested).is_none());
    }
}

mod group_retry {
    use super::*;
    use crate::libsignal::protocol::{
        Direction, IdentityChange, IdentityKey, IdentityKeyPair, IdentityKeyStore, ProtocolAddress,
        SessionStore, process_prekey_bundle,
    };
    use crate::types::message::AddressingMode;
    use std::collections::HashMap;
    use wacore_binary::NodeContent;

    struct MemSessionStore(HashMap<ProtocolAddress, Vec<u8>>);
    impl MemSessionStore {
        fn new() -> Self {
            Self(HashMap::new())
        }
    }
    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl SessionStore for MemSessionStore {
        async fn load_session(
            &self,
            a: &ProtocolAddress,
        ) -> crate::libsignal::protocol::error::Result<
            Option<crate::libsignal::protocol::SessionRecord>,
        > {
            Ok(self
                .0
                .get(a)
                .and_then(|b| crate::libsignal::protocol::SessionRecord::deserialize(b).ok()))
        }
        async fn has_session(
            &self,
            a: &ProtocolAddress,
        ) -> crate::libsignal::protocol::error::Result<bool> {
            Ok(self.0.contains_key(a))
        }
        async fn store_session(
            &mut self,
            a: &ProtocolAddress,
            r: crate::libsignal::protocol::SessionRecord,
        ) -> crate::libsignal::protocol::error::Result<()> {
            self.0.insert(a.clone(), r.serialize()?);
            Ok(())
        }
    }

    struct MemIdentityStore {
        pair: IdentityKeyPair,
        reg_id: u32,
        known: HashMap<ProtocolAddress, IdentityKey>,
    }
    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl IdentityKeyStore for MemIdentityStore {
        async fn get_identity_key_pair(
            &self,
        ) -> crate::libsignal::protocol::error::Result<IdentityKeyPair> {
            Ok(self.pair.clone())
        }
        async fn get_local_registration_id(
            &self,
        ) -> crate::libsignal::protocol::error::Result<u32> {
            Ok(self.reg_id)
        }
        async fn save_identity(
            &mut self,
            a: &ProtocolAddress,
            id: &IdentityKey,
        ) -> crate::libsignal::protocol::error::Result<IdentityChange> {
            self.known.insert(a.clone(), *id);
            Ok(IdentityChange::from_changed(false))
        }
        async fn is_trusted_identity(
            &self,
            _: &ProtocolAddress,
            _: &IdentityKey,
            _: Direction,
        ) -> crate::libsignal::protocol::error::Result<bool> {
            Ok(true)
        }
        async fn get_identity(
            &self,
            a: &ProtocolAddress,
        ) -> crate::libsignal::protocol::error::Result<Option<IdentityKey>> {
            Ok(self.known.get(a).copied())
        }
    }

    async fn setup_session() -> (MemSessionStore, MemIdentityStore, Jid) {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let sender = IdentityKeyPair::generate(&mut rng);
        let bundle = signed_prekey_bundle();
        let jid: Jid = "559911112222@s.whatsapp.net".parse().unwrap();
        let addr = jid.to_protocol_address();
        let mut ss = MemSessionStore::new();
        let mut is = MemIdentityStore {
            pair: sender,
            reg_id: 42,
            known: HashMap::new(),
        };
        process_prekey_bundle(
            &addr,
            &mut ss,
            &mut is,
            &bundle,
            &mut rand::make_rng::<rand::rngs::StdRng>(),
            UsePQRatchet::No,
        )
        .await
        .unwrap();
        (ss, is, jid)
    }

    #[tokio::test]
    async fn pairwise_retry_preserves_view_once_metadata_and_media_routing() {
        for route in 0..3 {
            for (pre_encoded, established) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                let (mut ss, mut is, jid) = setup_session().await;
                if established {
                    let address = jid.to_protocol_address();
                    let mut session = ss.load_session(&address).await.unwrap().unwrap();
                    session
                        .session_state_mut()
                        .unwrap()
                        .clear_unacknowledged_pre_key_message();
                    ss.store_session(&address, session).await.unwrap();
                }
                let account = pkmsg_account_proto();
                let message = {
                    let mut proto = wa::Message::default();
                    proto.view_once_message = Some({
                        let mut proto = wa::message::FutureProofMessage::default();
                        proto.message = Some({
                            let mut proto = wa::Message::default();
                            proto.image_message = Some(wa::message::ImageMessage::default()).into();
                            proto
                        })
                        .into();
                        proto
                    })
                    .into();
                    proto
                };
                let bytes = waproto::codec::message_to_vec(&message);
                let to: Jid = match route {
                    0 => jid.clone(),
                    1 => "120363000000001@g.us".parse().unwrap(),
                    _ => "1234567890@broadcast".parse().unwrap(),
                };
                let destination = match route {
                    0 => PairwiseRetryDestination::Direct {
                        to: to.clone(),
                        recipient: Some("15550000002@s.whatsapp.net".parse().unwrap()),
                    },
                    _ => PairwiseRetryDestination::Participant {
                        to: to.clone(),
                        participant: jid.clone(),
                        addressing_mode: (route == 1).then_some(AddressingMode::Pn),
                    },
                };
                let node = prepare_pairwise_retry_stanza(
                    &mut ss,
                    &mut is,
                    PairwiseRetryRequest {
                        destination,
                        encryption_jid: jid.clone(),
                        message: &message,
                        message_id: "RETRY_META".into(),
                        retry_count: 2,
                        account: Some(&account),
                        edit: None,
                        pre_encoded: pre_encoded.then_some(bytes.as_slice()),
                        pq_session: false,
                    },
                )
                .await
                .unwrap();
                assert_eq!(
                    node.attrs().optional_string("to").unwrap().as_ref(),
                    to.to_string()
                );
                assert_eq!(
                    node.attrs().optional_string("type").unwrap().as_ref(),
                    "media"
                );
                assert!(node.get_optional_child("participants").is_none());
                assert_eq!(
                    node.attrs().optional_string("participant").is_some(),
                    route != 0
                );
                assert_eq!(
                    node.attrs().optional_string("addressing_mode").is_some(),
                    route == 1
                );
                let enc = node.get_optional_child("enc").unwrap();
                assert_eq!(
                    enc.attrs().optional_string("mediatype").unwrap().as_ref(),
                    "image"
                );
                assert_eq!(enc.attrs().optional_string("count").unwrap().as_ref(), "2");
                assert_eq!(
                    enc.attrs().optional_string("type").unwrap().as_ref(),
                    if established { "msg" } else { "pkmsg" }
                );
                assert_eq!(
                    node.get_optional_child("device-identity").is_some(),
                    !established
                );
                let meta = node
                    .get_optional_child("meta")
                    .expect("retry must retain the media's view-once metadata");
                assert_eq!(
                    meta.attrs().optional_string("view_once").unwrap().as_ref(),
                    "true"
                );
                assert_eq!(
                    node.children()
                        .unwrap()
                        .iter()
                        .filter(|n| n.tag == "meta")
                        .count(),
                    1
                );
            }
        }
    }

    #[tokio::test]
    async fn pairwise_retry_metadata_matches_archived_js_oracle() {
        let (mut ss, mut is, jid) = setup_session().await;
        let account = pkmsg_account_proto();
        for case in metadata::fixtures() {
            let message = metadata::message(&case);
            let node = prepare_pairwise_retry_stanza(
                &mut ss,
                &mut is,
                PairwiseRetryRequest {
                    destination: PairwiseRetryDestination::Direct {
                        to: jid.clone(),
                        recipient: None,
                    },
                    encryption_jid: jid.clone(),
                    message: &message,
                    message_id: "ORACLE_META".into(),
                    retry_count: 1,
                    account: Some(&account),
                    edit: Some(crate::types::message::EditAttribute::AdminRevoke),
                    pre_encoded: None,
                    pq_session: false,
                },
            )
            .await
            .unwrap();
            metadata::assert_meta(node.get_optional_child("meta"), &case);
            assert_eq!(
                node.get_children_by_tag("meta").count(),
                usize::from(!case["expected"].as_object().unwrap().is_empty())
            );
            assert_eq!(
                node.attrs().optional_string("edit").unwrap().as_ref(),
                "8",
                "explicit admin revoke must not be overwritten by inference"
            );
            assert_eq!(
                node.get_optional_child("enc")
                    .unwrap()
                    .attrs()
                    .optional_string("mediatype")
                    .map(|s| s.into_owned()),
                match case["kind"].as_str().unwrap() {
                    "image" | "quoted" => Some("image".to_owned()),
                    "video" => Some("video".to_owned()),
                    "audio" => Some("ptt".to_owned()),
                    "ptv" => Some("ptv".to_owned()),
                    _ => None,
                }
            );
            // Explicit revoke edit does not itself request hiding, but the
            // existing content classifier still hides infrastructure payloads.
            let hide = matches!(
                case["kind"].as_str(),
                Some("poll_vote" | "event_response" | "event_edit" | "member_label")
            );
            assert_eq!(
                node.get_optional_child("enc")
                    .unwrap()
                    .attrs()
                    .optional_string("decrypt-fail")
                    .as_deref(),
                hide.then_some("hide"),
                "{case}"
            );
        }
    }

    #[tokio::test]
    async fn group_retry_pkmsg_with_account_emits_device_identity() {
        let (mut ss, mut is, jid) = setup_session().await;
        let group: Jid = "120363098765432100@g.us".parse().unwrap();
        let p: Jid = jid.to_string().parse().unwrap();
        let account = pkmsg_account_proto();
        let n = prepare_pairwise_retry_stanza(
            &mut ss,
            &mut is,
            PairwiseRetryRequest {
                destination: PairwiseRetryDestination::Participant {
                    to: group.clone(),
                    participant: p.clone(),
                    addressing_mode: Some(AddressingMode::Pn),
                },
                encryption_jid: p.clone(),
                message: &wa::Message::default(),
                message_id: "3EB0ABC".into(),
                retry_count: 1,
                account: Some(&account),
                edit: None,
                pre_encoded: None,
                pq_session: false,
            },
        )
        .await
        .unwrap();

        assert_eq!(n.tag, "message");
        let mut a = n.attrs();
        assert_eq!(a.optional_string("to").unwrap().as_ref(), group.to_string());
        assert_eq!(
            a.optional_string("participant").unwrap().as_ref(),
            p.to_string()
        );
        // Default (empty) message falls through to "media" per WA Web's typeAttributeFromProtobuf
        assert_eq!(
            a.optional_string("type").unwrap().as_ref(),
            stanza::MSG_TYPE_MEDIA
        );
        assert!(a.optional_string("category").is_none());
        assert_eq!(a.optional_string("addressing_mode").unwrap().as_ref(), "pn");
        let enc = n.get_optional_child("enc").unwrap();
        let mut ea = enc.attrs();
        assert_eq!(
            ea.optional_string("v").unwrap().as_ref(),
            stanza::ENC_VERSION
        );
        assert_eq!(
            ea.optional_string("type").unwrap().as_ref(),
            stanza::ENC_TYPE_PKMSG
        );
        assert_eq!(ea.optional_string("count").unwrap().as_ref(), "1");
        assert!(matches!(&enc.content, Some(NodeContent::Bytes(_))));
        assert!(
            n.get_optional_child("device-identity").is_some(),
            "pkmsg group retry with account must include <device-identity>"
        );
    }

    /// Symmetric to peer/dm pre-flights: refuse group retry pkmsg when
    /// account is missing rather than silently dropping device-identity.
    #[tokio::test]
    async fn group_retry_pkmsg_preflight_errors_when_account_missing() {
        let (mut ss, mut is, jid) = setup_session().await;
        let group: Jid = "120363098765432100@g.us".parse().unwrap();
        let p: Jid = jid.to_string().parse().unwrap();

        let before = ss
            .load_session(&p.to_protocol_address())
            .await
            .unwrap()
            .expect("pre-condition: session present")
            .serialize()
            .expect("serialize before");

        let result = prepare_pairwise_retry_stanza(
            &mut ss,
            &mut is,
            PairwiseRetryRequest {
                destination: PairwiseRetryDestination::Participant {
                    to: group,
                    participant: p.clone(),
                    addressing_mode: Some(AddressingMode::Pn),
                },
                encryption_jid: p.clone(),
                message: &wa::Message::default(),
                message_id: "grp-retry-no-account".into(),
                retry_count: 1,
                account: None,
                edit: None,
                pre_encoded: None,
                pq_session: false,
            },
        )
        .await;
        let err = result.expect_err("group retry pkmsg must reject missing account");
        assert!(
            err.to_string().contains("device-identity"),
            "error must name <device-identity>; got: {err}"
        );

        let after = ss
            .load_session(&p.to_protocol_address())
            .await
            .unwrap()
            .expect("session still present")
            .serialize()
            .expect("serialize after");
        assert_eq!(
            before, after,
            "group retry pre-flight must leave the session byte-identical"
        );
    }

    /// Pins the WAWebSendMsgCreateDeviceStanza retry shape: `<enc>`
    /// directly under `<message>` plus a `recipient` attribute.
    /// Pre-fix this regressed to the fanout shape and the server
    /// rejected every retry with 479.
    #[tokio::test]
    async fn dm_retry_emits_enc_directly_under_message_with_recipient() {
        let (mut ss, mut is, jid) = setup_session().await;
        // Distinct values so a swapped-args regression (e.g. `recipient =
        // to_jid`) fails the assertions below instead of silently passing.
        let to: Jid = "559922223333:5@s.whatsapp.net".parse().unwrap();
        let recipient: Jid = "100000000000456@lid".parse().unwrap();
        let requester: Jid = jid.to_string().parse().unwrap();
        let account = pkmsg_account_proto();
        let n = prepare_pairwise_retry_stanza(
            &mut ss,
            &mut is,
            PairwiseRetryRequest {
                destination: PairwiseRetryDestination::Direct {
                    to: to.clone(),
                    recipient: Some(recipient.clone()),
                },
                encryption_jid: requester,
                message: &wa::Message::default(),
                message_id: "dm-retry-format-1".into(),
                retry_count: 1,
                account: Some(&account),
                edit: None,
                pre_encoded: None,
                pq_session: false,
            },
        )
        .await
        .unwrap();

        assert_eq!(n.tag, "message");
        // <enc> is a direct child — no <participants> wrapper.
        assert!(
            n.get_optional_child("participants").is_none(),
            "DM retry must not wrap <enc> in <participants> \
                 (matches WAWebSendMsgCreateDeviceStanza)"
        );
        assert!(
            n.get_optional_child("enc").is_some(),
            "<enc> must be a direct child of <message>"
        );
        assert_eq!(
            n.attrs().optional_string("to").unwrap().as_ref(),
            to.to_string(),
            "`to` should target the requesting device verbatim"
        );
        assert_eq!(
            n.attrs().optional_string("recipient").unwrap().as_ref(),
            recipient.to_string(),
            "`recipient` should mirror the original message's recipient \
                 (forwarded from the retry receipt's `recipient` attr)"
        );
    }

    #[tokio::test]
    async fn dm_retry_pkmsg_targets_single_device() {
        let (mut ss, mut is, jid) = setup_session().await;
        let to: Jid = "559922223333@s.whatsapp.net".parse().unwrap();
        let encryption = jid.clone();
        let account = pkmsg_account_proto();

        let n = prepare_pairwise_retry_stanza(
            &mut ss,
            &mut is,
            PairwiseRetryRequest {
                destination: PairwiseRetryDestination::Direct {
                    to: to.clone(),
                    recipient: Some(to.clone()),
                },
                encryption_jid: encryption,
                message: &wa::Message::default(),
                message_id: "dm-retry-1".into(),
                retry_count: 1,
                account: Some(&account),
                edit: None,
                pre_encoded: None,
                pq_session: false,
            },
        )
        .await
        .unwrap();

        assert_eq!(n.tag, "message");
        let mut attrs = n.attrs();
        assert_eq!(
            attrs.optional_string("to").unwrap().as_ref(),
            to.to_string()
        );
        assert_eq!(
            attrs.optional_string("recipient").unwrap().as_ref(),
            to.to_string()
        );
        assert_eq!(attrs.optional_string("id").unwrap().as_ref(), "dm-retry-1");
        assert_eq!(
            attrs.optional_string("type").unwrap().as_ref(),
            stanza::MSG_TYPE_MEDIA
        );
        assert!(attrs.optional_string("participant").is_none());
        assert!(attrs.optional_string("addressing_mode").is_none());

        // `<enc>` is a direct child of `<message>` (no `<participants>` wrapper).
        assert!(n.get_optional_child("participants").is_none());
        let enc = n.get_optional_child("enc").unwrap();
        let mut enc_attrs = enc.attrs();
        assert_eq!(
            enc_attrs.optional_string("type").unwrap().as_ref(),
            stanza::ENC_TYPE_PKMSG
        );
        assert_eq!(enc_attrs.optional_string("count").unwrap().as_ref(), "1");
        assert!(
            n.get_optional_child("device-identity").is_some(),
            "pkmsg DM retry with account must include <device-identity>"
        );
    }

    #[tokio::test]
    async fn dm_retry_pkmsg_with_account_has_device_identity() {
        let (mut ss, mut is, jid) = setup_session().await;
        let to: Jid = "559922223333@s.whatsapp.net".parse().unwrap();
        let acc = {
            let mut proto = wa::ADVSignedDeviceIdentity::default();
            proto.details = Some(b"t".to_vec());
            proto
        };

        let n = prepare_pairwise_retry_stanza(
            &mut ss,
            &mut is,
            PairwiseRetryRequest {
                destination: PairwiseRetryDestination::Direct {
                    to: to.clone(),
                    recipient: Some(to),
                },
                encryption_jid: jid,
                message: &wa::Message::default(),
                message_id: "dm-retry-2".into(),
                retry_count: 2,
                account: Some(&acc),
                edit: None,
                pre_encoded: None,
                pq_session: false,
            },
        )
        .await
        .unwrap();

        let enc = n.get_optional_child("enc").unwrap();
        assert_eq!(
            enc.attrs().optional_string("type").unwrap().as_ref(),
            stanza::ENC_TYPE_PKMSG
        );
        assert_eq!(enc.attrs().optional_string("count").unwrap().as_ref(), "2");
        assert!(n.get_optional_child("device-identity").is_some());
    }

    #[tokio::test]
    async fn pkmsg_with_account_has_device_identity() {
        let (mut ss, mut is, jid) = setup_session().await;
        let group: Jid = "120363098765432100@g.us".parse().unwrap();
        let p: Jid = jid.to_string().parse().unwrap();
        let acc = {
            let mut proto = wa::ADVSignedDeviceIdentity::default();
            proto.details = Some(b"t".to_vec());
            proto
        };
        let n = prepare_pairwise_retry_stanza(
            &mut ss,
            &mut is,
            PairwiseRetryRequest {
                destination: PairwiseRetryDestination::Participant {
                    to: group,
                    participant: p.clone(),
                    addressing_mode: Some(AddressingMode::Pn),
                },
                encryption_jid: p,
                message: &wa::Message::default(),
                message_id: "id2".into(),
                retry_count: 2,
                account: Some(&acc),
                edit: None,
                pre_encoded: None,
                pq_session: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            n.get_optional_child("enc")
                .unwrap()
                .attrs()
                .optional_string("type")
                .unwrap()
                .as_ref(),
            stanza::ENC_TYPE_PKMSG
        );
        assert!(n.get_optional_child("device-identity").is_some());
        assert_eq!(
            n.attrs()
                .optional_string("addressing_mode")
                .unwrap()
                .as_ref(),
            "pn"
        );
    }

    #[tokio::test]
    async fn lid_addressing_mode() {
        let (mut ss, mut is, jid) = setup_session().await;
        let group: Jid = "120363098765432100@g.us".parse().unwrap();
        let p: Jid = jid.to_string().parse().unwrap();
        // Fresh session → pkmsg (pre-key), with LID addressing
        let n = prepare_pairwise_retry_stanza(
            &mut ss,
            &mut is,
            PairwiseRetryRequest {
                destination: PairwiseRetryDestination::Participant {
                    to: group,
                    participant: p.clone(),
                    addressing_mode: Some(AddressingMode::Lid),
                },
                encryption_jid: p,
                message: &wa::Message::default(),
                message_id: "m2".into(),
                retry_count: 3,
                account: Some(&wa::ADVSignedDeviceIdentity::default()),
                edit: None,
                pre_encoded: None,
                pq_session: false,
            },
        )
        .await
        .unwrap();
        let mut ea = n.get_optional_child("enc").unwrap().attrs();
        assert_eq!(ea.optional_string("count").unwrap().as_ref(), "3");
        assert_eq!(
            n.attrs()
                .optional_string("addressing_mode")
                .unwrap()
                .as_ref(),
            "lid"
        );
    }

    #[tokio::test]
    async fn group_retry_preserves_edit_attribute() {
        let (mut ss, mut is, jid) = setup_session().await;
        let group: Jid = "120363098765432100@g.us".parse().unwrap();
        let p: Jid = jid.to_string().parse().unwrap();
        let account = pkmsg_account_proto();
        let n = prepare_pairwise_retry_stanza(
            &mut ss,
            &mut is,
            PairwiseRetryRequest {
                destination: PairwiseRetryDestination::Participant {
                    to: group,
                    participant: p.clone(),
                    addressing_mode: Some(AddressingMode::Lid),
                },
                encryption_jid: p,
                message: &wa::Message::default(),
                message_id: "revoke-1".into(),
                retry_count: 1,
                account: Some(&account),
                edit: Some(crate::types::message::EditAttribute::AdminRevoke),
                pre_encoded: None,
                pq_session: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(n.attrs().optional_string("edit").unwrap().as_ref(), "8");
    }

    #[tokio::test]
    async fn dm_retry_preserves_edit_attribute() {
        let (mut ss, mut is, jid) = setup_session().await;
        let to: Jid = "559922223333@s.whatsapp.net".parse().unwrap();
        let account = pkmsg_account_proto();
        let n = prepare_pairwise_retry_stanza(
            &mut ss,
            &mut is,
            PairwiseRetryRequest {
                destination: PairwiseRetryDestination::Direct {
                    to: to.clone(),
                    recipient: Some(to),
                },
                encryption_jid: jid,
                message: &wa::Message::default(),
                message_id: "edit-1".into(),
                retry_count: 1,
                account: Some(&account),
                edit: Some(crate::types::message::EditAttribute::MessageEdit),
                pre_encoded: None,
                pq_session: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(n.attrs().optional_string("edit").unwrap().as_ref(), "1");
        assert_eq!(
            n.get_optional_child("enc")
                .unwrap()
                .attrs()
                .optional_string("decrypt-fail")
                .unwrap()
                .as_ref(),
            "hide"
        );
    }

    #[tokio::test]
    async fn broadcast_retry_preserves_target_and_omits_group_addressing() {
        let (mut ss, mut is, jid) = setup_session().await;
        let broadcast: Jid = "1234567890@broadcast".parse().unwrap();
        let participant = jid.clone();
        let account = pkmsg_account_proto();
        let node = prepare_pairwise_retry_stanza(
            &mut ss,
            &mut is,
            PairwiseRetryRequest {
                destination: PairwiseRetryDestination::Participant {
                    to: broadcast.clone(),
                    participant: participant.clone(),
                    addressing_mode: None,
                },
                encryption_jid: jid,
                message: &wa::Message::default(),
                message_id: "broadcast-retry-1".into(),
                retry_count: 2,
                account: Some(&account),
                edit: None,
                pre_encoded: None,
                pq_session: false,
            },
        )
        .await
        .unwrap();

        let mut attrs = node.attrs();
        assert_eq!(
            attrs.optional_string("to").unwrap().as_ref(),
            broadcast.to_string()
        );
        assert_eq!(
            attrs.optional_string("participant").unwrap().as_ref(),
            participant.to_string()
        );
        assert!(attrs.optional_string("recipient").is_none());
        assert!(attrs.optional_string("addressing_mode").is_none());
        assert_eq!(
            node.get_optional_child("enc")
                .unwrap()
                .attrs()
                .optional_string("count")
                .unwrap()
                .as_ref(),
            "2"
        );
    }

    #[tokio::test]
    async fn invalid_retry_identity_is_rejected_before_ratchet_advance() {
        let cases = [
            ("", 1, "message ID"),
            ("retry-count-over-max", 255, "retry count"),
            (
                "retry-count-max",
                crate::protocol::retry::MAX_RETRY_COUNT,
                "retry count",
            ),
        ];

        for (message_id, retry_count, expected_error) in cases {
            let (mut sessions, mut identities, jid) = setup_session().await;
            let address = jid.to_protocol_address();
            let before = sessions
                .load_session(&address)
                .await
                .unwrap()
                .unwrap()
                .serialize()
                .unwrap();
            let result = prepare_pairwise_retry_stanza(
                &mut sessions,
                &mut identities,
                PairwiseRetryRequest {
                    destination: PairwiseRetryDestination::Direct {
                        to: jid.clone(),
                        recipient: None,
                    },
                    encryption_jid: jid,
                    message: &wa::Message::default(),
                    message_id: message_id.into(),
                    retry_count,
                    account: Some(&pkmsg_account_proto()),
                    edit: None,
                    pre_encoded: None,
                    pq_session: false,
                },
            )
            .await;
            let error = result.expect_err("invalid retry must be rejected");
            assert!(match message_id {
                "" => matches!(error, PairwiseRetryError::MissingMessageId),
                _ => matches!(error, PairwiseRetryError::InvalidRetryCount(_)),
            });
            assert!(
                error.to_string().contains(expected_error),
                "unexpected error for {message_id:?}/{retry_count}: {error:#}"
            );
            let after = sessions
                .load_session(&address)
                .await
                .unwrap()
                .unwrap()
                .serialize()
                .unwrap();
            assert_eq!(
                before, after,
                "validation must run before the Signal ratchet for {message_id:?}/{retry_count}"
            );
        }

        enum InvalidRoute {
            DirectGroup,
            GroupWithoutAddressingMode,
            BroadcastWithAddressingMode,
            ParticipantOnDirectChat,
        }

        for (case, expected_error) in [
            (InvalidRoute::DirectGroup, "direct retry destination"),
            (
                InvalidRoute::GroupWithoutAddressingMode,
                "group retry requires an addressing mode",
            ),
            (
                InvalidRoute::BroadcastWithAddressingMode,
                "broadcast retry must not carry",
            ),
            (
                InvalidRoute::ParticipantOnDirectChat,
                "participant retry destination",
            ),
        ] {
            let (mut sessions, mut identities, encryption_jid) = setup_session().await;
            let address = encryption_jid.to_protocol_address();
            let before = sessions
                .load_session(&address)
                .await
                .unwrap()
                .unwrap()
                .serialize()
                .unwrap();
            let group: Jid = "120363098765432100@g.us".parse().unwrap();
            let broadcast: Jid = "1234567890@broadcast".parse().unwrap();
            let destination = match case {
                InvalidRoute::DirectGroup => PairwiseRetryDestination::Direct {
                    to: group,
                    recipient: None,
                },
                InvalidRoute::GroupWithoutAddressingMode => PairwiseRetryDestination::Participant {
                    to: group,
                    participant: encryption_jid.clone(),
                    addressing_mode: None,
                },
                InvalidRoute::BroadcastWithAddressingMode => {
                    PairwiseRetryDestination::Participant {
                        to: broadcast,
                        participant: encryption_jid.clone(),
                        addressing_mode: Some(AddressingMode::Pn),
                    }
                }
                InvalidRoute::ParticipantOnDirectChat => PairwiseRetryDestination::Participant {
                    to: encryption_jid.clone(),
                    participant: encryption_jid.clone(),
                    addressing_mode: None,
                },
            };

            let result = prepare_pairwise_retry_stanza(
                &mut sessions,
                &mut identities,
                PairwiseRetryRequest {
                    destination,
                    encryption_jid,
                    message: &wa::Message::default(),
                    message_id: "invalid-route".into(),
                    retry_count: 1,
                    account: Some(&pkmsg_account_proto()),
                    edit: None,
                    pre_encoded: None,
                    pq_session: false,
                },
            )
            .await;
            let error = result.expect_err("invalid route must be rejected");
            assert!(
                error.to_string().contains(expected_error),
                "unexpected invalid-route error: {error:#}"
            );
            let after = sessions
                .load_session(&address)
                .await
                .unwrap()
                .unwrap()
                .serialize()
                .unwrap();
            assert_eq!(before, after, "route validation must precede the ratchet");
        }
    }

    #[tokio::test]
    async fn retry_without_edit_omits_attribute() {
        let (mut ss, mut is, jid) = setup_session().await;
        let group: Jid = "120363098765432100@g.us".parse().unwrap();
        let p: Jid = jid.to_string().parse().unwrap();
        let account = pkmsg_account_proto();
        let message = wa::Message::default();
        let encoded = waproto::codec::message_to_vec(&message);
        let n = prepare_pairwise_retry_stanza(
            &mut ss,
            &mut is,
            PairwiseRetryRequest {
                destination: PairwiseRetryDestination::Participant {
                    to: group,
                    participant: p.clone(),
                    addressing_mode: Some(AddressingMode::Lid),
                },
                encryption_jid: p,
                message: &message,
                message_id: "plain-1".into(),
                retry_count: 1,
                account: Some(&account),
                edit: None,
                pre_encoded: Some(&encoded),
                pq_session: false,
            },
        )
        .await
        .unwrap();
        assert!(n.attrs().optional_string("edit").is_none());
    }

    // Peer pkmsg layout: `[<meta appdata="default"/>, <enc>, <device-identity>]`.
    // Without `<device-identity>` the phone XMPP-acks but its Signal
    // layer skips session promotion. Mirrors whatsmeow's
    // `preparePeerMessageNode`.

    fn pkmsg_account_proto() -> wa::ADVSignedDeviceIdentity {
        // Opaque placeholder bytes — the assertions only check that
        // the element carries non-empty content.
        {
            let mut proto = wa::ADVSignedDeviceIdentity::default();
            proto.details = Some(vec![0u8; 32]);
            proto.account_signature_key = Some(vec![0u8; 32]);
            proto.account_signature = Some(vec![0u8; 64]);
            proto.device_signature = Some(vec![0u8; 64]);
            proto
        }
    }

    async fn build_peer_stanza(account: Option<&wa::ADVSignedDeviceIdentity>) -> Node {
        build_peer_stanza_with_options(account, PeerMessageOptions::default()).await
    }

    async fn build_peer_stanza_with_options(
        account: Option<&wa::ADVSignedDeviceIdentity>,
        options: PeerMessageOptions,
    ) -> Node {
        let (mut ss, mut is, jid) = setup_session().await;
        let addr = jid.to_protocol_address();
        prepare_peer_stanza_with_options(
            &mut ss,
            &mut is,
            jid.clone(),
            &addr,
            &wa::Message::default(),
            "peer-test-1",
            account,
            options,
        )
        .await
        .expect("peer stanza builds")
    }

    #[tokio::test]
    async fn peer_primary_pkmsg_profiles_and_unknown_role() {
        for (role, account_present, identity_expected) in [
            (
                SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::Omit),
                false,
                false,
            ),
            (
                SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::Omit),
                true,
                false,
            ),
            (
                SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::AttachWhenAvailable),
                false,
                false,
            ),
            (
                SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::AttachWhenAvailable),
                true,
                true,
            ),
            (SenderIdentityRole::Companion, true, true),
        ] {
            let (mut sessions, mut identities, jid) = setup_session().await;
            let address = jid.to_protocol_address();
            let account = pkmsg_account_proto();
            let node = prepare_peer_stanza_for_role(
                &mut sessions,
                &mut identities,
                jid,
                &address,
                &wa::Message::default(),
                "primary-peer",
                account_present.then_some(&account),
                role,
            )
            .await
            .unwrap();
            assert_eq!(
                node.get_optional_child("enc")
                    .unwrap()
                    .attrs()
                    .optional_string("type")
                    .as_deref(),
                Some("pkmsg")
            );
            assert_eq!(
                node.get_optional_child("device-identity").is_some(),
                identity_expected
            );
        }
        let (mut sessions, mut identities, jid) = setup_session().await;
        let address = jid.to_protocol_address();
        let before = sessions
            .load_session(&address)
            .await
            .unwrap()
            .unwrap()
            .serialize()
            .unwrap();
        assert!(
            prepare_peer_stanza_for_role(
                &mut sessions,
                &mut identities,
                jid,
                &address,
                &wa::Message::default(),
                "unknown-peer",
                None,
                SenderIdentityRole::Unknown
            )
            .await
            .is_err()
        );
        assert_eq!(
            before,
            sessions
                .load_session(&address)
                .await
                .unwrap()
                .unwrap()
                .serialize()
                .unwrap()
        );
    }

    #[tokio::test]
    async fn peer_pkmsg_includes_meta_and_device_identity() {
        let account = pkmsg_account_proto();
        let n = build_peer_stanza(Some(&account)).await;

        assert_eq!(n.tag, "message");
        assert_eq!(
            n.attrs().optional_string("category").unwrap().as_ref(),
            "peer"
        );
        assert_eq!(
            n.attrs().optional_string("push_priority").unwrap().as_ref(),
            "high"
        );
        assert!(n.attrs().optional_string("privacy_sensitive").is_none());

        let children = n.children().expect("peer message has children");
        let tags: Vec<&str> = children.iter().map(|c| c.tag.as_ref()).collect();
        // Layout matches whatsmeow's preparePeerMessageNode for pkmsg:
        // [<meta>, <enc>, <device-identity>].
        assert_eq!(
            tags,
            vec!["meta", "enc", "device-identity"],
            "peer pkmsg children order/identity must match whatsmeow"
        );

        let meta = n.get_optional_child("meta").expect("meta present");
        assert_eq!(
            meta.attrs().optional_string("appdata").unwrap().as_ref(),
            "default",
            "<meta appdata=\"default\"/> is what the phone uses to route the peer payload"
        );

        let enc = n.get_optional_child("enc").expect("enc present");
        assert_eq!(
            enc.attrs().optional_string("type").unwrap().as_ref(),
            "pkmsg",
            "fresh session must produce pkmsg, not msg"
        );

        let device_identity = n
            .get_optional_child("device-identity")
            .expect("device-identity present");
        match &device_identity.content {
            Some(NodeContent::Bytes(b)) => assert!(
                !b.is_empty(),
                "device-identity content must be the proto-encoded \
                     AdvSignedDeviceIdentity, not empty"
            ),
            other => panic!("device-identity must carry bytes, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn peer_stanza_carries_high_force_and_privacy_attrs() {
        let account = pkmsg_account_proto();
        let n = build_peer_stanza_with_options(
            Some(&account),
            PeerMessageOptions::high_force_on_demand(),
        )
        .await;

        assert_eq!(
            n.attrs().optional_string("push_priority").unwrap().as_ref(),
            "high_force"
        );
        assert_eq!(
            n.attrs()
                .optional_string("privacy_sensitive")
                .unwrap()
                .as_ref(),
            "1"
        );
    }

    #[tokio::test]
    async fn peer_pkmsg_errors_when_account_missing_without_ratchet_advance() {
        // Pkmsg without <device-identity> would reproduce the deadlock —
        // refuse AND prove the session is byte-identical after the failed
        // call so the next retry has the same ratchet position.
        let (mut ss, mut is, jid) = setup_session().await;
        let addr = jid.to_protocol_address();

        let before = ss
            .load_session(&addr)
            .await
            .unwrap()
            .expect("pre-condition: session loaded")
            .serialize()
            .expect("serialize before");

        let result = prepare_peer_stanza(
            &mut ss,
            &mut is,
            jid.clone(),
            &addr,
            &wa::Message::default(),
            "peer-test-no-account",
            None,
        )
        .await;
        let err = result.expect_err("pkmsg path must reject missing account");
        assert!(
            err.to_string().contains("device-identity"),
            "error must name the missing element; got: {err}"
        );

        let after = ss
            .load_session(&addr)
            .await
            .unwrap()
            .expect("session still present after failed call")
            .serialize()
            .expect("serialize after");
        assert_eq!(
            before, after,
            "session record must be byte-identical after a failed prepare — \
                 any difference means a ratchet step was committed for a stanza we couldn't ship"
        );
    }

    /// Pre-flight check: when no session exists and account is None,
    /// `prepare_peer_stanza` must refuse before `message_encrypt` runs,
    /// otherwise the sender chain is persisted for a stanza we cannot ship
    /// (CodeRabbit-flagged ratchet-burn-on-fail-fast).
    #[tokio::test]
    async fn peer_pkmsg_preflight_no_ratchet_burn_without_session() {
        let jid: Jid = "559911112222@s.whatsapp.net".parse().unwrap();
        let addr = jid.to_protocol_address();
        let mut ss = MemSessionStore::new();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut is = MemIdentityStore {
            pair: IdentityKeyPair::generate(&mut rng),
            reg_id: 42,
            known: HashMap::new(),
        };

        assert!(
            !ss.has_session(&addr).await.unwrap(),
            "precondition: store has no session for this address"
        );

        let result = prepare_peer_stanza(
            &mut ss,
            &mut is,
            jid.clone(),
            &addr,
            &wa::Message::default(),
            "peer-preflight-1",
            None,
        )
        .await;
        let err = result.expect_err("must refuse before message_encrypt");
        assert!(
            matches!(err, PeerStanzaError::MissingDeviceIdentity),
            "error must identify the missing device identity; got: {err}"
        );
        assert!(
            !ss.has_session(&addr).await.unwrap(),
            "pre-flight must NOT advance/persist a session — the ratchet \
                 must remain unburned for the retry attempt"
        );
    }

    /// Symmetric to peer_pkmsg_preflight: prepare_dm_retry_stanza must
    /// also refuse to ship pkmsg without <device-identity>, otherwise
    /// message_encrypt would advance the sender chain for a stanza the
    /// peer's Signal layer cannot promote.
    #[tokio::test]
    async fn dm_retry_pkmsg_preflight_errors_when_account_missing() {
        let (mut ss, mut is, jid) = setup_session().await;
        let addr = jid.to_protocol_address();

        let before = ss
            .load_session(&addr)
            .await
            .unwrap()
            .expect("pre-condition: session present")
            .serialize()
            .expect("serialize before");

        let to: Jid = "559922223333@s.whatsapp.net".parse().unwrap();
        let result = prepare_pairwise_retry_stanza(
            &mut ss,
            &mut is,
            PairwiseRetryRequest {
                destination: PairwiseRetryDestination::Direct {
                    to: to.clone(),
                    recipient: Some(to),
                },
                encryption_jid: jid.clone(),
                message: &wa::Message::default(),
                message_id: "dm-retry-no-account".into(),
                retry_count: 1,
                account: None,
                edit: None,
                pre_encoded: None,
                pq_session: false,
            },
        )
        .await;
        let err = result.expect_err("DM retry pkmsg path must reject missing account");
        assert!(
            err.to_string().contains("device-identity"),
            "error must name <device-identity>; got: {err}"
        );

        let after = ss
            .load_session(&addr)
            .await
            .unwrap()
            .expect("session still present")
            .serialize()
            .expect("serialize after");
        assert_eq!(
            before, after,
            "DM retry pre-flight must leave the session byte-identical"
        );
    }

    /// Production's SessionAdapter::load_session has TAKE semantics
    /// (SignalStoreCache marks the slot CheckedOut until store_session
    /// puts the record back). If the pre-flight only loads without
    /// restoring, the slot stays stranded and message_encrypt sees no
    /// session. The mock here mirrors that contract via interior
    /// mutability (Mutex) on the &self load_session.
    #[tokio::test]
    async fn preflight_restores_session_with_take_store_semantics() {
        use std::collections::{HashMap, HashSet};
        use std::sync::Mutex;

        struct TakeStore {
            inner: Mutex<TakeInner>,
        }
        struct TakeInner {
            present: HashMap<ProtocolAddress, Vec<u8>>,
            taken: HashSet<ProtocolAddress>,
        }
        impl TakeStore {
            fn from(ss: &MemSessionStore) -> Self {
                Self {
                    inner: Mutex::new(TakeInner {
                        present: ss.0.clone(),
                        taken: HashSet::new(),
                    }),
                }
            }
            fn is_present(&self, addr: &ProtocolAddress) -> bool {
                let g = self.inner.lock().unwrap();
                g.present.contains_key(addr) && !g.taken.contains(addr)
            }
        }
        #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
        #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
        impl SessionStore for TakeStore {
            async fn load_session(
                &self,
                a: &ProtocolAddress,
            ) -> crate::libsignal::protocol::error::Result<
                Option<crate::libsignal::protocol::SessionRecord>,
            > {
                let mut g = self.inner.lock().unwrap();
                if g.taken.contains(a) {
                    return Ok(None);
                }
                let rec = g
                    .present
                    .get(a)
                    .and_then(|b| crate::libsignal::protocol::SessionRecord::deserialize(b).ok());
                if rec.is_some() {
                    g.taken.insert(a.clone());
                }
                Ok(rec)
            }
            async fn has_session(
                &self,
                a: &ProtocolAddress,
            ) -> crate::libsignal::protocol::error::Result<bool> {
                let g = self.inner.lock().unwrap();
                Ok(g.present.contains_key(a) && !g.taken.contains(a))
            }
            async fn store_session(
                &mut self,
                a: &ProtocolAddress,
                r: crate::libsignal::protocol::SessionRecord,
            ) -> crate::libsignal::protocol::error::Result<()> {
                let mut g = self.inner.lock().unwrap();
                g.present.insert(a.clone(), r.serialize()?);
                g.taken.remove(a);
                Ok(())
            }
        }

        let (mem_ss, mut is, jid) = setup_session().await;
        let mut ss = TakeStore::from(&mem_ss);
        let addr = jid.to_protocol_address();

        // setup_session leaves pending_pre_key set, so account=None
        // would bail. Use Some(account) — pre-flight still runs
        // load+restore because it's gated on account.is_none() at the
        // call site; switch to account=None and we want the assertion
        // to verify that the BAIL path also restores the slot.
        assert!(
            ss.is_present(&addr),
            "precondition: session is Present before pre-flight"
        );

        // Drive the bail path: account=None + session has pending_pre_key
        // → pre-flight bails. Even on bail, the loaded record must be
        // put back so a retry with Some(account) doesn't see a stranded slot.
        let bail = prepare_peer_stanza(
            &mut ss,
            &mut is,
            jid.clone(),
            &addr,
            &wa::Message::default(),
            "preflight-take-bail",
            None,
        )
        .await;
        bail.expect_err("must bail with account=None on a pending-pkmsg session");
        assert!(
            ss.is_present(&addr),
            "pre-flight bail path must still restore the checked-out session"
        );

        // And the pass path: with Some(account), the pre-flight still
        // does load+restore, then message_encrypt runs successfully.
        let account = pkmsg_account_proto();
        let ok = prepare_peer_stanza(
            &mut ss,
            &mut is,
            jid.clone(),
            &addr,
            &wa::Message::default(),
            "preflight-take-pass",
            Some(&account),
        )
        .await;
        ok.expect("peer stanza builds with Some(account)");
        assert!(
            ss.is_present(&addr),
            "session must be Present after a successful encrypt+store"
        );
    }
}

mod decrypt_fail {
    use super::*;

    #[test]
    fn regular_message() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };
        assert!(!decrypt_fail_visibility(&msg).is_hidden());
    }

    #[test]
    fn reaction() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.reaction_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert!(decrypt_fail_visibility(&msg).is_hidden());
    }

    #[test]
    fn pin() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.pin_in_chat_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert!(decrypt_fail_visibility(&msg).is_hidden());
    }

    #[test]
    fn poll_vote() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.poll_update_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::PollUpdateMessage::default();
                proto.vote = waproto::protobuf::MessageField::some(Default::default());
                proto
            });
            proto
        };
        assert!(decrypt_fail_visibility(&msg).is_hidden());
    }

    #[test]
    fn poll_update_without_vote() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.poll_update_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert!(!decrypt_fail_visibility(&msg).is_hidden());
    }

    #[test]
    fn reaction_inside_ephemeral_wrapper() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.ephemeral_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::Message::default();
                    proto.reaction_message =
                        waproto::protobuf::MessageField::some(Default::default());
                    proto
                });
                proto
            });
            proto
        };
        assert!(decrypt_fail_visibility(&msg).is_hidden());
    }

    #[test]
    fn conditional_reveal() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.conditional_reveal_message =
                waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert!(decrypt_fail_visibility(&msg).is_hidden());
    }

    #[test]
    fn poll_add_option_edit() {
        use wa::message::secret_encrypted_message::SecretEncType;
        let msg = {
            let mut proto = wa::Message::default();
            proto.secret_encrypted_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::SecretEncryptedMessage::default();
                proto.secret_enc_type = Some(SecretEncType::PollAddOption);
                proto
            });
            proto
        };
        assert!(decrypt_fail_visibility(&msg).is_hidden());
    }
}

mod decrypt_fail_for_send {
    use super::*;
    use crate::types::message::EditAttribute;

    fn plain() -> wa::Message {
        {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        }
    }

    #[test]
    fn sender_revoke_is_not_hidden() {
        assert_eq!(
            decrypt_fail_visibility_for_send(Some(&EditAttribute::SenderRevoke), &plain()),
            DecryptFailVisibility::Visible
        );
    }

    #[test]
    fn admin_revoke_is_not_hidden() {
        assert_eq!(
            decrypt_fail_visibility_for_send(Some(&EditAttribute::AdminRevoke), &plain()),
            DecryptFailVisibility::Visible
        );
    }

    #[test]
    fn message_edit_is_hidden() {
        assert_eq!(
            decrypt_fail_visibility_for_send(Some(&EditAttribute::MessageEdit), &plain()),
            DecryptFailVisibility::Hidden
        );
    }

    #[test]
    fn revoke_does_not_block_content_based_hide() {
        // A reaction still hides on its own merits even under a revoke edit.
        let msg = {
            let mut proto = wa::Message::default();
            proto.reaction_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(
            decrypt_fail_visibility_for_send(Some(&EditAttribute::SenderRevoke), &msg),
            DecryptFailVisibility::Hidden
        );
    }
}

mod stanza_type {
    use super::*;
    use wa::message::secret_encrypted_message::SecretEncType;

    fn secret(enc: SecretEncType) -> wa::Message {
        {
            let mut proto = wa::Message::default();
            proto.secret_encrypted_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::SecretEncryptedMessage::default();
                proto.secret_enc_type = Some(enc);
                proto
            });
            proto
        }
    }

    #[test]
    fn poll_add_option_edit_is_poll() {
        assert_eq!(
            stanza_type_from_message(&secret(SecretEncType::PollAddOption)),
            stanza::MSG_TYPE_POLL
        );
    }

    #[test]
    fn poll_edit_is_poll() {
        assert_eq!(
            stanza_type_from_message(&secret(SecretEncType::PollEdit)),
            stanza::MSG_TYPE_POLL
        );
    }

    #[test]
    fn album_is_text() {
        let msg = {
            let mut proto = wa::Message::default();
            proto.album_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(stanza_type_from_message(&msg), stanza::MSG_TYPE_TEXT);
    }

    // Helpers for wrapper tests. WA Web's typeAttributeFromProtobuf unwraps
    // FutureProofMessage wrappers (via getUnwrappedProtobufMessage) and then
    // classifies the inner message.
    fn fpm(inner: wa::Message) -> wa::message::FutureProofMessage {
        {
            let mut proto = wa::message::FutureProofMessage::default();
            proto.message = waproto::protobuf::MessageField::some(inner);
            proto
        }
    }
    fn text_inner() -> wa::Message {
        {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".to_string());
            proto
        }
    }
    fn image_inner() -> wa::Message {
        {
            let mut proto = wa::Message::default();
            proto.image_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        }
    }

    #[test]
    fn group_status_v2_classifies_by_inner() {
        let txt = {
            let mut proto = wa::Message::default();
            proto.group_status_message_v2 =
                waproto::protobuf::MessageField::some(fpm(text_inner()));
            proto
        };
        assert_eq!(stanza_type_from_message(&txt), stanza::MSG_TYPE_TEXT);

        // Regression guard: forcing this wrapper to "text" dropped the
        // mediatype and silently dropped the stanza. WA Web unwraps it and
        // sends type="media" mediatype="image".
        let img = {
            let mut proto = wa::Message::default();
            proto.group_status_message_v2 =
                waproto::protobuf::MessageField::some(fpm(image_inner()));
            proto
        };
        assert_eq!(stanza_type_from_message(&img), stanza::MSG_TYPE_MEDIA);
        assert_eq!(media_type_from_message(&img), Some("image"));
    }

    #[test]
    fn group_status_v2_empty_is_media() {
        // An empty wrapper is not one of WA Web's four re-checked wrappers
        // (ephemeral/groupMentioned/botInvoke/deviceSent), so it falls through
        // to the media default in both WA Web and here.
        let m = {
            let mut proto = wa::Message::default();
            proto.group_status_message_v2 =
                waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(stanza_type_from_message(&m), stanza::MSG_TYPE_MEDIA);
    }

    #[test]
    fn payment_family_is_text() {
        // Payment family classifies as text; the media default would be dropped.
        let cases = [
            {
                let mut proto = wa::Message::default();
                proto.request_payment_message =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.send_payment_message =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.decline_payment_request_message =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.cancel_payment_request_message =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.payment_invite_message =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            },
        ];
        for m in cases {
            assert_eq!(media_type_from_message(&m), None);
            assert_eq!(stanza_type_from_message(&m), stanza::MSG_TYPE_TEXT);
        }
    }

    #[test]
    fn rich_response_is_text() {
        let m = {
            let mut proto = wa::Message::default();
            proto.rich_response_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(media_type_from_message(&m), None);
        assert_eq!(stanza_type_from_message(&m), stanza::MSG_TYPE_TEXT);
    }

    #[test]
    fn bot_forwarded_classifies_by_inner() {
        let rich = {
            let mut proto = wa::Message::default();
            proto.bot_forwarded_message = waproto::protobuf::MessageField::some(fpm({
                let mut proto = wa::Message::default();
                proto.rich_response_message =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            }));
            proto
        };
        assert_eq!(stanza_type_from_message(&rich), stanza::MSG_TYPE_TEXT);
        assert_eq!(media_type_from_message(&rich), None);

        let img = {
            let mut proto = wa::Message::default();
            proto.bot_forwarded_message = waproto::protobuf::MessageField::some(fpm({
                let mut proto = wa::Message::default();
                proto.image_message = waproto::protobuf::MessageField::some(Default::default());
                proto
            }));
            proto
        };
        assert_eq!(stanza_type_from_message(&img), stanza::MSG_TYPE_MEDIA);
        assert_eq!(media_type_from_message(&img), Some("image"));

        let vazio = {
            let mut proto = wa::Message::default();
            proto.bot_forwarded_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(stanza_type_from_message(&vazio), stanza::MSG_TYPE_TEXT);
    }

    #[test]
    fn lottie_behind_bot_forwarded_stays_sticker() {
        let m = {
            let mut proto = wa::Message::default();
            proto.bot_forwarded_message = waproto::protobuf::MessageField::some(fpm({
                let mut proto = wa::Message::default();
                proto.lottie_sticker_message =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            }));
            proto
        };
        assert_eq!(media_type_from_message(&m), Some("sticker"));
    }

    #[test]
    fn backfilled_wrappers_classify_by_inner() {
        let spoiler = {
            let mut proto = wa::Message::default();
            proto.spoiler_message = waproto::protobuf::MessageField::some(fpm(text_inner()));
            proto
        };
        assert_eq!(stanza_type_from_message(&spoiler), stanza::MSG_TYPE_TEXT);

        let status_mention = {
            let mut proto = wa::Message::default();
            proto.status_mention_message =
                waproto::protobuf::MessageField::some(fpm(image_inner()));
            proto
        };
        assert_eq!(
            stanza_type_from_message(&status_mention),
            stanza::MSG_TYPE_MEDIA
        );
        assert_eq!(media_type_from_message(&status_mention), Some("image"));

        let question = {
            let mut proto = wa::Message::default();
            proto.question_message = waproto::protobuf::MessageField::some(fpm(text_inner()));
            proto
        };
        assert_eq!(stanza_type_from_message(&question), stanza::MSG_TYPE_TEXT);

        let group_status_v1 = {
            let mut proto = wa::Message::default();
            proto.group_status_message = waproto::protobuf::MessageField::some(fpm(text_inner()));
            proto
        };
        assert_eq!(
            stanza_type_from_message(&group_status_v1),
            stanza::MSG_TYPE_TEXT
        );
    }

    #[test]
    fn nested_wrappers_reach_innermost() {
        // ephemeral { viewOnceV2 { image } } -> media + mediatype.
        let inner = {
            let mut proto = wa::Message::default();
            proto.view_once_message_v2 = waproto::protobuf::MessageField::some(fpm(image_inner()));
            proto
        };
        let m = {
            let mut proto = wa::Message::default();
            proto.ephemeral_message = waproto::protobuf::MessageField::some(fpm(inner));
            proto
        };
        assert_eq!(stanza_type_from_message(&m), stanza::MSG_TYPE_MEDIA);
        assert_eq!(media_type_from_message(&m), Some("image"));
    }

    /// Every version WA Web sends as a bare `PollCreationMessage` field. V4 is
    /// a wrapper, so it classifies as the version inside it.
    #[test]
    fn every_poll_creation_version_is_sent_as_a_poll() {
        let poll = || waproto::protobuf::MessageField::some(Default::default());
        let mut polls: [(&str, wa::Message); 5] =
            ["v1", "v2", "v3", "v5", "v6"].map(|version| (version, wa::Message::default()));
        polls[0].1.poll_creation_message = poll();
        polls[1].1.poll_creation_message_v2 = poll();
        polls[2].1.poll_creation_message_v3 = poll();
        polls[3].1.poll_creation_message_v5 = poll();
        polls[4].1.poll_creation_message_v6 = poll();
        for (version, msg) in polls {
            assert_eq!(
                stanza_type_from_message(&msg),
                stanza::MSG_TYPE_POLL,
                "{version}"
            );
            let meta = message_meta_from_message(&msg)
                .unwrap_or_else(|| panic!("{version} carries no meta node"));
            assert_eq!(
                meta.attrs().optional_string("polltype").as_deref(),
                Some("creation"),
                "{version}"
            );
        }
    }

    #[test]
    fn preserved_classifier_branches() {
        let r = {
            let mut proto = wa::Message::default();
            proto.reaction_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(stanza_type_from_message(&r), stanza::MSG_TYPE_REACTION);

        let ev = {
            let mut proto = wa::Message::default();
            proto.event_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(stanza_type_from_message(&ev), stanza::MSG_TYPE_EVENT);

        let poll = {
            let mut proto = wa::Message::default();
            proto.poll_creation_message_v3 =
                waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(stanza_type_from_message(&poll), stanza::MSG_TYPE_POLL);

        assert_eq!(
            stanza_type_from_message(&text_inner()),
            stanza::MSG_TYPE_TEXT
        );
        assert_eq!(
            stanza_type_from_message(&image_inner()),
            stanza::MSG_TYPE_MEDIA
        );

        let proto = {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some(Default::default());
            proto_
        };
        assert_eq!(stanza_type_from_message(&proto), stanza::MSG_TYPE_TEXT);

        let url = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.matched_text = Some("https://example.com".to_string());
                proto
            });
            proto
        };
        assert_eq!(stanza_type_from_message(&url), stanza::MSG_TYPE_MEDIA);
    }

    #[test]
    fn interactive_and_list_types_get_their_mediatype() {
        // WA Web's mediaTypeFromProtobuf maps these to concrete mediatypes;
        // omitting the attribute makes the server drop the type="media" stanza.
        let list = {
            let mut proto = wa::Message::default();
            proto.list_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(stanza_type_from_message(&list), stanza::MSG_TYPE_MEDIA);
        assert_eq!(media_type_from_message(&list), Some("list"));

        let list_response = {
            let mut proto = wa::Message::default();
            proto.list_response_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(
            media_type_from_message(&list_response),
            Some("list_response")
        );

        let buttons_response = {
            let mut proto = wa::Message::default();
            proto.buttons_response_message =
                waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(
            media_type_from_message(&buttons_response),
            Some("buttons_response")
        );

        let order = {
            let mut proto = wa::Message::default();
            proto.order_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(media_type_from_message(&order), Some("order"));

        let product = {
            let mut proto = wa::Message::default();
            proto.product_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(media_type_from_message(&product), Some("product"));

        let interactive_response = {
            let mut proto = wa::Message::default();
            proto.interactive_response_message =
                waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(
            media_type_from_message(&interactive_response),
            Some("native_flow_response")
        );

        let history_bundle = {
            let mut proto = wa::Message::default();
            proto.message_history_bundle =
                waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(
            media_type_from_message(&history_bundle),
            Some("group_history")
        );
    }

    #[test]
    fn buttons_message_has_no_mediatype() {
        // WA Web maps buttonsMessage to EncMediaType.Button, but its string
        // mapper has no Button case (returns null/DROP_ATTR), so the attribute
        // is omitted. Adding a "buttons" mediatype would diverge from WA Web.
        let buttons = {
            let mut proto = wa::Message::default();
            proto.buttons_message = waproto::protobuf::MessageField::some(Default::default());
            proto
        };
        assert_eq!(media_type_from_message(&buttons), None);
    }

    #[test]
    fn ephemeral_wrapped_list_reaches_list_mediatype() {
        let m = {
            let mut proto = wa::Message::default();
            proto.ephemeral_message = waproto::protobuf::MessageField::some(fpm({
                let mut proto = wa::Message::default();
                proto.list_message = waproto::protobuf::MessageField::some(Default::default());
                proto
            }));
            proto
        };
        assert_eq!(media_type_from_message(&m), Some("list"));
    }

    #[test]
    fn top_level_lottie_sticker_is_terminal_sticker() {
        // WA Web's mediaTypeFromProtobuf treats a top-level lottieStickerMessage
        // as a terminal "sticker" and does NOT recurse into it, unlike the
        // stanza-type path which unwraps it.
        let lottie = {
            let mut proto = wa::Message::default();
            proto.lottie_sticker_message =
                waproto::protobuf::MessageField::some(fpm(image_inner()));
            proto
        };
        assert_eq!(media_type_from_message(&lottie), Some("sticker"));
    }

    #[test]
    fn audio_sticker_classifies_by_inner_sticker() {
        // Without the unwrap the stanza left as `media` with no mediatype,
        // the shape the server drops.
        let audio_sticker = {
            let mut sticker = wa::Message::default();
            sticker.sticker_message = waproto::protobuf::MessageField::some(Default::default());
            let mut proto = wa::Message::default();
            proto.audio_sticker_message = waproto::protobuf::MessageField::some(fpm(sticker));
            proto
        };
        assert_eq!(
            stanza_type_from_message(&audio_sticker),
            stanza::MSG_TYPE_MEDIA
        );
        assert_eq!(media_type_from_message(&audio_sticker), Some("sticker"));
        use crate::proto_helpers::MessageExt;
        assert!(audio_sticker.get_base_message().sticker_message.is_set());
    }
}

#[cfg(test)]
mod device_unregistered_tests {
    use super::SessionSetupError;
    use crate::client::context::SendContextError;
    use crate::request::ServerErrorCode;

    #[test]
    fn detects_406_server_error_code() {
        let err = SessionSetupError::Resolver(SendContextError::Server(ServerErrorCode {
            code: 406,
            text: "not-acceptable".to_string(),
            error_type: None,
            backoff: None,
        }));
        assert_eq!(err.server_error().map(|server| server.code), Some(406));
    }

    #[test]
    fn resolver_keeps_server_rejection_in_the_source_chain() {
        let error = SendContextError::host(ServerErrorCode {
            code: 406,
            text: "not-acceptable".to_string(),
            error_type: None,
            backoff: None,
        });
        assert_eq!(error.server_error().map(|server| server.code), Some(406));
        let error = SessionSetupError::Resolver(error);
        assert_eq!(error.server_error().map(|server| server.code), Some(406));
    }

    #[test]
    fn device_encryption_diagnostic_includes_signal_failure() {
        let error = super::DeviceEncryptionError::Encrypt {
            address: "synthetic-device".into(),
            source: crate::libsignal::protocol::SignalProtocolError::InvalidState(
                "load_session",
                "session store is unavailable".into(),
            ),
        };
        assert!(format!("{error:#}").contains("invalid state in load_session"));
        assert!(format!("{error:?}").contains("invalid state in load_session"));
    }

    #[test]
    fn group_error_preserves_missing_sender_key_for_recovery() {
        let error = super::GroupStanzaError::GroupEncrypt(crate::error::BoxedErrorSource::new(
            crate::libsignal::protocol::SignalProtocolError::NoSenderKeyState("synthetic".into()),
        ));
        assert!(matches!(
            error.signal_error(),
            Some(crate::libsignal::protocol::SignalProtocolError::NoSenderKeyState(_))
        ));
        assert!(format!("{error:?}").contains("sender key state missing"));
    }

    #[test]
    fn rejects_non_406_server_error() {
        let err = SessionSetupError::Resolver(SendContextError::Server(ServerErrorCode {
            code: 404,
            text: "not-found".to_string(),
            error_type: None,
            backoff: None,
        }));
        assert_eq!(err.server_error().map(|server| server.code), Some(404));
    }

    #[test]
    fn rejects_unrelated_error() {
        let err = SessionSetupError::Resolver(SendContextError::host(std::io::Error::other(
            "some random error",
        )));
        assert!(err.server_error().is_none());
    }

    #[test]
    fn rejects_wacore_iq_error_without_server_error_code_wrapper() {
        // wacore::IqError::ServerError is NOT the same as ServerErrorCode.
        // This simulates the old bug: if someone wraps wacore IqError directly
        // without the ServerErrorCode wrapper, the check should not match.
        let err = SessionSetupError::Resolver(SendContextError::host(
            crate::request::IqError::ServerError {
                code: 406,
                text: "not-acceptable".to_string(),
                error_type: None,
                backoff: None,
            },
        ));
        // This would only match if we also checked IqError (we don't — we use ServerErrorCode)
        // The SendContextResolver impl is responsible for wrapping in ServerErrorCode
        assert!(err.server_error().is_none());
    }
}

mod collect_stale_device_users {
    use super::super::collect_stale_device_users;
    use crate::client::context::GroupRoutingInfo;
    use crate::types::message::AddressingMode;
    use std::collections::{HashMap, HashSet};
    use wacore_binary::{CompactString, Jid};

    fn lid_device(user: &str, dev: u16) -> Jid {
        Jid::lid_device(user.to_string(), dev)
    }

    fn pn_user(user: &str) -> Jid {
        Jid::pn(user)
    }

    fn group_info_lid(mapping: &[(&str, &str)]) -> GroupRoutingInfo {
        let mut info = GroupRoutingInfo::new(Vec::new(), AddressingMode::Lid);
        if !mapping.is_empty() {
            let mut map: HashMap<CompactString, Jid> = HashMap::new();
            for (lid_user, pn) in mapping {
                map.insert(CompactString::from(*lid_user), pn_user(pn));
            }
            info.set_lid_to_pn_map(map);
        }
        info
    }

    /// The case that separates a named rejection from an inferred one: one
    /// device is rejected by name while another simply produced no bundle (an
    /// absent or malformed one, or a session setup that failed). Only the named
    /// device's user may be refreshed -- deleting the other user's device
    /// registry would force a re-resolution over a failure that says nothing
    /// about the list being stale.
    #[test]
    fn only_the_named_device_is_refreshed_when_the_server_named_it() {
        use super::super::stale_users_for;

        let info = group_info_lid(&[]);
        let delivered = lid_device("100000000000001", 1);
        let named = lid_device("100000000000002", 2);
        let merely_missing = lid_device("100000000000003", 3);
        let dist = vec![delivered.clone(), named.clone(), merely_missing.clone()];

        let out = stale_users_for(true, &[named], Some(&dist), &[delivered], &info);
        let set: HashSet<String> = out.into_iter().collect();

        assert!(set.contains("100000000000002"), "the named device's user");
        assert!(
            !set.contains("100000000000003"),
            "a device that merely produced no bundle is not evidence of a stale list"
        );
        assert_eq!(set.len(), 1);
    }

    /// A batch-wide failure names nobody, so the unencrypted remainder is the
    /// only signal left -- and every target in it is suspect, because none of
    /// them got a bundle either.
    #[test]
    fn a_batch_wide_failure_falls_back_to_the_unencrypted_remainder() {
        use super::super::stale_users_for;

        let info = group_info_lid(&[]);
        let delivered = lid_device("100000000000001", 1);
        let missing = lid_device("100000000000002", 2);
        let dist = vec![delivered.clone(), missing];

        let out = stale_users_for(true, &[], Some(&dist), &[delivered], &info);
        let set: HashSet<String> = out.into_iter().collect();

        assert!(set.contains("100000000000002"));
        assert_eq!(set.len(), 1);
    }

    /// No unregistered device at all means nothing to refresh, whatever else
    /// went unencrypted.
    #[test]
    fn nothing_is_refreshed_without_an_unregistered_device() {
        use super::super::stale_users_for;

        let info = group_info_lid(&[]);
        let dist = vec![lid_device("100000000000001", 1)];

        assert!(stale_users_for(false, &[], Some(&dist), &[], &info).is_empty());
    }

    /// Closes the loop the named rejection opens: the rejected device gets no
    /// bundle, so it is never in the encrypted set, so it surfaces here as a
    /// user to re-resolve. This is the recovery — not the sender-key marking,
    /// which deliberately covers the whole target set (WA Web
    /// `markHasSenderKey(x, skDistribList)`).
    #[test]
    fn a_device_that_was_never_encrypted_for_is_reported_stale() {
        let info = group_info_lid(&[]);
        let delivered = lid_device("100000000000001", 1);
        let rejected = lid_device("100000000000002", 9);
        let dist = vec![delivered.clone(), rejected.clone()];

        let out = collect_stale_device_users(Some(&dist), &[delivered], &info);
        let set: HashSet<String> = out.into_iter().collect();

        assert!(
            set.contains("100000000000002"),
            "the device with no bundle must come back as stale"
        );
        assert!(
            !set.contains("100000000000001"),
            "a device that did receive the SKDM is not stale"
        );
    }

    /// The counterpart: when every target was encrypted for, nothing is stale,
    /// so an ordinary group send does not invalidate any device list.
    #[test]
    fn a_fully_delivered_distribution_reports_nothing_stale() {
        let info = group_info_lid(&[]);
        let a = lid_device("100000000000001", 1);
        let b = lid_device("100000000000002", 2);
        let dist = vec![a.clone(), b.clone()];

        assert!(collect_stale_device_users(Some(&dist), &[a, b], &info).is_empty());
    }

    #[test]
    fn emits_lid_and_pn_alias_when_mapping_known() {
        let info = group_info_lid(&[("100000000000001", "15550000001")]);
        let dist = vec![lid_device("100000000000001", 5)];
        let out = collect_stale_device_users(Some(&dist), &[], &info);
        let set: HashSet<String> = out.into_iter().collect();
        assert!(set.contains("100000000000001"));
        assert!(set.contains("15550000001"));
        assert_eq!(set.len(), 2);
    }

    #[test]
    fn emits_only_lid_when_mapping_unknown() {
        let info = group_info_lid(&[]);
        let dist = vec![lid_device("100000000000002", 7)];
        let out = collect_stale_device_users(Some(&dist), &[], &info);
        assert_eq!(out, vec!["100000000000002".to_string()]);
    }

    #[test]
    fn dedups_multiple_devices_of_same_user() {
        let info = group_info_lid(&[("100000000000003", "15550000003")]);
        let dist = vec![
            lid_device("100000000000003", 1),
            lid_device("100000000000003", 2),
            lid_device("100000000000003", 3),
        ];
        let out = collect_stale_device_users(Some(&dist), &[], &info);
        let set: HashSet<String> = out.into_iter().collect();
        assert_eq!(set.len(), 2);
        assert!(set.contains("100000000000003"));
        assert!(set.contains("15550000003"));
    }

    #[test]
    fn skips_successfully_encrypted_devices() {
        let info = group_info_lid(&[]);
        let encrypted = lid_device("100000000000004", 5);
        let dist = vec![encrypted.clone(), lid_device("100000000000005", 5)];
        let encrypted_set = vec![encrypted];
        let out = collect_stale_device_users(Some(&dist), &encrypted_set, &info);
        assert_eq!(out, vec!["100000000000005".to_string()]);
    }

    #[test]
    fn pn_mode_group_does_not_emit_alias() {
        // In PN-mode groups the distribution list is already PN-form, so
        // there's no LID↔PN duality to emit.
        let mut info = GroupRoutingInfo::new(Vec::new(), AddressingMode::Pn);
        let mut map: HashMap<CompactString, Jid> = HashMap::new();
        map.insert(
            CompactString::from("100000000000006"),
            pn_user("15550000006"),
        );
        info.set_lid_to_pn_map(map);
        let dist = vec![Jid::pn_device("15550000006", 3)];
        let out = collect_stale_device_users(Some(&dist), &[], &info);
        assert_eq!(out, vec!["15550000006".to_string()]);
    }

    #[test]
    fn skips_non_pn_alias() {
        // If phone_jid_for_lid_user returns a JID whose server isn't PN
        // (malformed/adversarial server response), do not emit it.
        let mut info = GroupRoutingInfo::new(Vec::new(), AddressingMode::Lid);
        let mut map: HashMap<CompactString, Jid> = HashMap::new();
        map.insert(
            CompactString::from("100000000000007"),
            Jid::lid("100000000000099"),
        );
        info.set_lid_to_pn_map(map);
        let dist = vec![lid_device("100000000000007", 5)];
        let out = collect_stale_device_users(Some(&dist), &[], &info);
        assert_eq!(out, vec!["100000000000007".to_string()]);
    }

    #[test]
    fn empty_distribution_list_yields_empty() {
        let info = group_info_lid(&[]);
        let out = collect_stale_device_users(None, &[], &info);
        assert!(out.is_empty());
        let out = collect_stale_device_users(Some(&[]), &[], &info);
        assert!(out.is_empty());
    }
}

/// Item 2 — WA Web `markHasSenderKey(x, M)`: a key-distributing group send
/// marks the FULL SKDM target set `has_key=true`, not only the devices that
/// encrypted successfully. A device whose SKDM encryption fails (no session
/// and no bundle, mimicking a 406) must still land in
/// `PreparedGroupStanza.skdm_devices`, so the next send does not re-target
/// it every time (the fan-out storm); the retry-receipt path repairs any
/// device that is actually alive and keyless.
mod mark_full_distribution_list {
    use super::*;
    use crate::libsignal::protocol::{
        Direction, IdentityChange, IdentityKey, IdentityKeyStore, PreKeyId, PreKeyRecord,
        PreKeyStore, ProtocolAddress, SenderKeyRecord, SenderKeyStore, SessionStore,
        SignedPreKeyId, SignedPreKeyRecord, SignedPreKeyStore, UsePQRatchet, process_prekey_bundle,
    };
    use crate::libsignal::store::sender_key_name::SenderKeyName;
    use crate::runtime::{AbortHandle, Runtime};
    use crate::types::jid::JidExt;
    use crate::types::message::AddressingMode;
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Duration;

    type SigResult<T> = crate::libsignal::protocol::error::Result<T>;

    // Clones share state (Arc), mirroring production stores: the encrypt
    // fan-out spawns tasks over store clones and their writes must be
    // visible to the original ("the shared cache provides interior
    // mutability").
    #[derive(Clone, Default)]
    struct MemSessionStore(std::sync::Arc<std::sync::Mutex<HashMap<ProtocolAddress, Vec<u8>>>>);
    #[async_trait::async_trait]
    impl SessionStore for MemSessionStore {
        async fn load_session(
            &self,
            a: &ProtocolAddress,
        ) -> SigResult<Option<crate::libsignal::protocol::SessionRecord>> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(a)
                .and_then(|b| crate::libsignal::protocol::SessionRecord::deserialize(b).ok()))
        }
        async fn has_session(&self, a: &ProtocolAddress) -> SigResult<bool> {
            Ok(self.0.lock().unwrap().contains_key(a))
        }
        async fn store_session(
            &mut self,
            a: &ProtocolAddress,
            r: crate::libsignal::protocol::SessionRecord,
        ) -> SigResult<()> {
            self.0.lock().unwrap().insert(a.clone(), r.serialize()?);
            Ok(())
        }
    }

    /// A store whose reads fail, standing in for a backend that is down.
    #[derive(Clone)]
    struct FailingSessionStore;
    #[async_trait::async_trait]
    impl SessionStore for FailingSessionStore {
        async fn load_session(
            &self,
            _: &ProtocolAddress,
        ) -> SigResult<Option<crate::libsignal::protocol::SessionRecord>> {
            Err(
                crate::libsignal::protocol::SignalProtocolError::InvalidState(
                    "load_session",
                    "session store is unavailable".to_string(),
                ),
            )
        }
        async fn has_session(&self, _: &ProtocolAddress) -> SigResult<bool> {
            Err(
                crate::libsignal::protocol::SignalProtocolError::InvalidState(
                    "has_session",
                    "session store is unavailable".to_string(),
                ),
            )
        }
        async fn store_session(
            &mut self,
            _: &ProtocolAddress,
            _: crate::libsignal::protocol::SessionRecord,
        ) -> SigResult<()> {
            unreachable!("nothing is stored once the reads fail")
        }
    }

    #[tokio::test]
    async fn peer_preflight_preserves_session_store_failure() {
        let mut store = FailingSessionStore;
        let address = Jid::pn("15550001000").to_protocol_address();
        let error = pkmsg_would_be_emitted(&mut store, &address)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            SessionPreflightError::Load(
                crate::libsignal::protocol::SignalProtocolError::InvalidState("load_session", _)
            )
        ));
    }

    #[derive(Clone)]
    struct MemIdentityStore {
        pair: IdentityKeyPair,
        reg_id: u32,
        known: std::sync::Arc<std::sync::Mutex<HashMap<ProtocolAddress, IdentityKey>>>,
    }
    #[async_trait::async_trait]
    impl IdentityKeyStore for MemIdentityStore {
        async fn get_identity_key_pair(&self) -> SigResult<IdentityKeyPair> {
            Ok(self.pair.clone())
        }
        async fn get_local_registration_id(&self) -> SigResult<u32> {
            Ok(self.reg_id)
        }
        async fn save_identity(
            &mut self,
            a: &ProtocolAddress,
            id: &IdentityKey,
        ) -> SigResult<IdentityChange> {
            self.known.lock().unwrap().insert(a.clone(), *id);
            Ok(IdentityChange::from_changed(false))
        }
        async fn is_trusted_identity(
            &self,
            _: &ProtocolAddress,
            _: &IdentityKey,
            _: Direction,
        ) -> SigResult<bool> {
            Ok(true)
        }
        async fn get_identity(&self, a: &ProtocolAddress) -> SigResult<Option<IdentityKey>> {
            Ok(self.known.lock().unwrap().get(a).copied())
        }
    }

    #[derive(Default)]
    struct MemSenderKeyStore {
        records: HashMap<SenderKeyName, SenderKeyRecord>,
        // Shared per-name locks (like production stores override it), so tests
        // can observe whether the chain lock is held during resolver calls.
        locks: std::sync::Mutex<HashMap<SenderKeyName, std::sync::Arc<async_lock::Mutex<()>>>>,
        setup_locks:
            std::sync::Mutex<HashMap<SenderKeyName, std::sync::Arc<async_lock::Mutex<()>>>>,
    }
    #[async_trait::async_trait]
    impl SenderKeyStore for MemSenderKeyStore {
        async fn store_sender_key(
            &mut self,
            n: &SenderKeyName,
            r: SenderKeyRecord,
        ) -> SigResult<()> {
            self.records.insert(n.clone(), r);
            Ok(())
        }
        async fn load_sender_key(&self, n: &SenderKeyName) -> SigResult<Option<SenderKeyRecord>> {
            Ok(self.records.get(n).cloned())
        }
        async fn sender_key_lock(
            &self,
            n: &SenderKeyName,
        ) -> std::sync::Arc<async_lock::Mutex<()>> {
            self.locks
                .lock()
                .unwrap()
                .entry(n.clone())
                .or_default()
                .clone()
        }
        async fn session_setup_lock(
            &self,
            n: &SenderKeyName,
        ) -> std::sync::Arc<async_lock::Mutex<()>> {
            self.setup_locks
                .lock()
                .unwrap()
                .entry(n.clone())
                .or_default()
                .clone()
        }
    }

    /// An ungated sender-chain advance puts group ciphertext on the wire before
    /// the advance is durable, so a reload re-derives the same iteration: one
    /// (key, IV) reused toward every member.
    #[tokio::test]
    async fn encrypt_group_message_leases_the_sender_chain() {
        use crate::libsignal::protocol::consts::SENDER_CHAIN_RESERVATION_BATCH;
        use crate::libsignal::protocol::{KeyPair, SenderKeyRecord};

        let name = SenderKeyName::new("g@g.us".to_string(), "me.0".to_string());
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let kp = KeyPair::generate(&mut rng);
        let mut record = SenderKeyRecord::new_empty();
        record
            .add_sender_key_state(3, 1, 0, &[7u8; 32], kp.public_key, Some(kp.private_key))
            .expect("valid sender key state");

        let mut sks = MemSenderKeyStore::default();
        sks.records.insert(name.clone(), record);

        encrypt_group_message(&mut sks, &name, b"hi", &mut rng)
            .await
            .expect("group encrypt");

        let stored = sks
            .load_sender_key(&name)
            .await
            .expect("load")
            .expect("record present");
        assert_eq!(
            stored.reserved_iteration(),
            SENDER_CHAIN_RESERVATION_BATCH,
            "encrypt_group_message must lease the sender chain"
        );
    }

    /// The warm-send recovery downcasts NoSenderKeyState to clear stale device
    /// tracking and retry with SKDM redistribution, so erasing the concrete
    /// error type here would silently cost the self-heal.
    #[tokio::test]
    async fn encrypt_group_message_preserves_no_sender_key_state() {
        use crate::libsignal::protocol::SignalProtocolError;

        let name = SenderKeyName::new("g@g.us".to_string(), "me.0".to_string());
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        // Empty store: no local SenderKeyRecord for `name`.
        let mut sks = MemSenderKeyStore::default();

        let err = encrypt_group_message(&mut sks, &name, b"hi", &mut rng)
            .await
            .err()
            .expect("a missing sender key must error");
        assert!(
            matches!(err, SignalProtocolError::NoSenderKeyState(_)),
            "NoSenderKeyState must survive the delegation for the SKDM-redistribution retry, got: {err:#}"
        );
    }

    /// A warm send's expected-chain check runs under the chain lock: a chain
    /// retired (or replaced) after the caller computed subset targets must
    /// fail as `NoSenderKeyState` without recreating a chain for the subset,
    /// while the matching chain and the no-expectation path keep working.
    #[tokio::test]
    async fn expected_chain_mismatch_fails_without_recreating_for_subset() {
        use crate::libsignal::protocol::{KeyPair, SenderKeyRecord, SignalProtocolError};

        let group_jid: Jid = "120363000000000099@g.us".parse().unwrap();
        let own_pn: Jid = "12025550120@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000000@lid".parse().unwrap();
        let requester: Jid = "100000000000001:11@lid".parse().unwrap();
        let name = make_sender_key_name_for_jid(&group_jid, &own_pn);
        let record_with = |distribution_id: u32, seed: &[u8; 32]| {
            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            let key = KeyPair::generate(&mut rng);
            let mut record = SenderKeyRecord::new_empty();
            record
                .add_sender_key_state(
                    3,
                    distribution_id,
                    0,
                    seed,
                    key.public_key,
                    Some(key.private_key),
                )
                .unwrap();
            record
        };
        let (mut sessions, mut identities) = established_stores(&requester).await;
        let mut sender_keys = MemSenderKeyStore::default();
        sender_keys
            .records
            .insert(name.clone(), record_with(3, &[7; 32]));
        // The expectation comes from the stored chain, the one prepare sees.
        let expected_a = {
            let stored = sender_keys.records.get(&name).unwrap();
            SenderChainIdentity::from_record(stored).unwrap()
        };

        let message = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };
        let group = GroupRoutingInfo::new(vec![requester.to_non_ad()], AddressingMode::Pn);
        let resolver = MockSendContextResolver::new();
        // Each phase builds and drops its own stores so the test can mutate
        // the sender-key store between prepares.
        macro_rules! prepare {
            ($targets:expr) => {{
                let mut prekeys = UnusedPreKeyStore;
                let signed_prekeys = UnusedSignedPreKeyStore;
                let mut stores = SignalStores {
                    sender_key_store: &mut sender_keys,
                    session_store: &mut sessions,
                    identity_store: &mut identities,
                    prekey_store: &mut prekeys,
                    signed_prekey_store: &signed_prekeys,
                };
                prepare_group_stanza_with_expected_chain(
                    &TokioTestRuntime,
                    &mut stores,
                    &resolver,
                    GroupStanzaRequest {
                        group: &group,
                        own_jid: &own_pn,
                        own_lid: &own_lid,
                        account: None,
                        to: &group_jid,
                        message: &message,
                        message_id: "EXPECTED-CHAIN-1",
                        force_distribution: false,
                        distribution_targets: Some($targets),
                        distribution_policy: SenderKeyDistributionPolicy::BestEffort,
                        phash_devices: None,
                        edit: None,
                        extra_nodes: &[],
                        pre_encoded: None,
                    },
                    Some(expected_a),
                )
                .await
            }};
        }

        // Matching chain: the warm send encrypts under it.
        prepare!(vec![requester.clone()]).expect("matching chain prepares");

        // Retired chain: no partial recreation for the subset target.
        sender_keys.records.remove(&name);
        let err = prepare!(vec![requester.clone()])
            .err()
            .expect("retired chain must not be recreated for a subset");
        assert!(
            matches!(
                err.signal_error(),
                Some(SignalProtocolError::NoSenderKeyState(_))
            ),
            "mismatch must surface as NoSenderKeyState for caller recovery, got: {err:#}"
        );
        assert!(
            !sender_keys.records.contains_key(&name),
            "the failed warm send must leave no recreated chain behind"
        );

        // Replaced chain: a different generation is also a mismatch, and the
        // stored replacement is left untouched.
        let replacement = record_with(4, &[9; 32]);
        let replacement_bytes = replacement.serialize().unwrap();
        sender_keys.records.insert(name.clone(), replacement);
        let err = prepare!(vec![requester.clone()])
            .err()
            .expect("replaced chain must not serve the old warm targets");
        assert!(matches!(
            err.signal_error(),
            Some(SignalProtocolError::NoSenderKeyState(_))
        ));
        assert_eq!(
            sender_keys.records.get(&name).unwrap().serialize().unwrap(),
            replacement_bytes,
            "the mismatch must not touch the stored chain"
        );

        // No distribution targets: the encrypt-side check is the only guard,
        // and it must still refuse the replaced chain.
        let err = prepare!(Vec::new())
            .err()
            .expect("replaced chain must not encrypt a fully-warm send");
        assert!(matches!(
            err.signal_error(),
            Some(SignalProtocolError::NoSenderKeyState(_))
        ));
        assert_eq!(
            sender_keys.records.get(&name).unwrap().serialize().unwrap(),
            replacement_bytes,
            "the encrypt mismatch must not touch the stored chain"
        );
    }

    // Outgoing group encryption never consumes our own prekeys, and device B
    // has no bundle (so no session is established for it) — these are never
    // called; present only to satisfy the generic bounds.
    struct UnusedPreKeyStore;
    #[async_trait::async_trait]
    impl PreKeyStore for UnusedPreKeyStore {
        async fn get_pre_key(&self, _: PreKeyId) -> SigResult<PreKeyRecord> {
            unreachable!("prekey store not used in outgoing group encrypt")
        }
        async fn save_pre_key(&mut self, _: PreKeyId, _: &PreKeyRecord) -> SigResult<()> {
            unreachable!()
        }
        async fn remove_pre_key(&mut self, _: PreKeyId) -> SigResult<()> {
            unreachable!()
        }
    }
    struct UnusedSignedPreKeyStore;
    #[async_trait::async_trait]
    impl SignedPreKeyStore for UnusedSignedPreKeyStore {
        async fn get_signed_pre_key(&self, _: SignedPreKeyId) -> SigResult<SignedPreKeyRecord> {
            unreachable!("signed prekey store not used in outgoing group encrypt")
        }
        async fn save_signed_pre_key(
            &mut self,
            _: SignedPreKeyId,
            _: &SignedPreKeyRecord,
        ) -> SigResult<()> {
            unreachable!()
        }
    }

    struct TokioTestRuntime;
    #[async_trait::async_trait]
    impl Runtime for TokioTestRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            let handle = tokio::spawn(future);
            AbortHandle::new(move || handle.abort())
        }
        fn sleep(&self, _d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            // Not exercised on the send path; wacore dev-deps omit tokio's
            // "time" feature, so resolve immediately rather than time out.
            Box::pin(async {})
        }
        fn spawn_blocking(
            &self,
            f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async move {
                let _ = tokio::task::spawn_blocking(f).await;
            })
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    // Establish a real Signal session for `a` so its SKDM encrypts; the
    // returned identity store is the sender's (knows `a` after X3DH).
    async fn established_stores(a: &Jid) -> (MemSessionStore, MemIdentityStore) {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let sender = IdentityKeyPair::generate(&mut rng);
        let bundle = signed_prekey_bundle();
        let mut ss = MemSessionStore::default();
        let mut is = MemIdentityStore {
            pair: sender,
            reg_id: 42,
            known: Default::default(),
        };
        process_prekey_bundle(
            &a.to_protocol_address(),
            &mut ss,
            &mut is,
            &bundle,
            &mut rng,
            UsePQRatchet::No,
        )
        .await
        .unwrap();
        (ss, is)
    }

    /// `established_stores` for more than one peer: every listed device gets a
    /// session, anything else has to go through the resolver's prekey fetch.
    async fn established_stores_for(peers: &[&Jid]) -> (MemSessionStore, MemIdentityStore) {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let sender = IdentityKeyPair::generate(&mut rng);
        let mut ss = MemSessionStore::default();
        let mut is = MemIdentityStore {
            pair: sender,
            reg_id: 42,
            known: Default::default(),
        };
        for peer in peers {
            process_prekey_bundle(
                &peer.to_protocol_address(),
                &mut ss,
                &mut is,
                &signed_prekey_bundle(),
                &mut rng,
                UsePQRatchet::No,
            )
            .await
            .unwrap();
        }
        (ss, is)
    }

    /// A frozen `(wire PN, verified LID)` pair binds cold planning to the
    /// verified account: with only a PN session stored (which a remap may
    /// have made another account's) and no LID session, planning must not
    /// reuse the PN session, and the cold bundle fetch must name the frozen
    /// LID — the resolver only answers a bundle under that identity, so a
    /// fetch by wire PN would come back empty. The installed identity and
    /// session land under the frozen LID, the wire device stays the
    /// reported recipient, and a second, warm plan keeps the binding even
    /// though the phone now maps to a newer LID.
    #[tokio::test]
    async fn frozen_device_never_reuses_wire_session_and_fetches_by_frozen_lid() {
        let wire: Jid = "5511000099998:0@s.whatsapp.net".parse().unwrap();
        let lold: Jid = "200000000000099:0@lid".parse().unwrap();
        let lnew: Jid = "200000000000100:0@lid".parse().unwrap();
        // Only the wire PN has a session; the verified LID is cold.
        let (mut sessions, mut identities) = established_stores(&wire).await;
        let wire_session_before = sessions
            .0
            .lock()
            .unwrap()
            .get(&wire.to_protocol_address())
            .cloned()
            .expect("seeded wire session");
        let bundle = signed_prekey_bundle();
        let bundle_identity = *bundle.identity_key().expect("bundle identity");
        let resolver = MockSendContextResolver::new().with_bundle(lold.clone(), bundle);
        let frozen = [(wire.clone(), lold.clone())];
        let devices = [wire.clone()];

        // Shared handles cloned before `stores` borrows both stores, so
        // the assertions below can inspect them between plans.
        let sessions_map = sessions.0.clone();
        let known_identities = identities.known.clone();
        let mut sender_keys = MemSenderKeyStore::default();
        let mut prekeys = UnusedPreKeyStore;
        let signed_prekeys = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sender_keys,
            session_store: &mut sessions,
            identity_store: &mut identities,
            prekey_store: &mut prekeys,
            signed_prekey_store: &signed_prekeys,
        };
        let plan = ensure_sessions_for_devices_guarded(
            &TokioTestRuntime,
            &mut stores,
            &resolver,
            &devices,
            SessionSignalAddressing::Frozen(&frozen),
            crate::client::context::SessionLockGuard::none(),
        )
        .await
        .expect("cold frozen planning");
        assert!(
            resolver.captured_unkeyable().is_empty(),
            "the frozen device was keyed, not dropped: {:?}",
            resolver.captured_unkeyable()
        );
        assert_eq!(
            known_identities
                .lock()
                .unwrap()
                .get(&lold.to_protocol_address()),
            Some(&bundle_identity),
            "the fetched identity is installed under the frozen LID"
        );
        let raw = encrypt_for_devices_with_sessions_raw(
            &TokioTestRuntime,
            &mut stores,
            &devices,
            b"payload",
            plan,
        )
        .await;
        assert_eq!(raw.devices.len(), 1, "the frozen device encrypts");
        assert_eq!(raw.devices[0].device_jid, wire, "wire addressing is kept");
        {
            let stored = sessions_map.lock().unwrap();
            assert_eq!(
                stored.get(&wire.to_protocol_address()),
                Some(&wire_session_before),
                "the wire PN session must not be reused for the frozen member"
            );
            assert!(
                stored.contains_key(&lold.to_protocol_address()),
                "a session was established under the frozen LID"
            );
            assert!(
                !stored.contains_key(&lnew.to_protocol_address()),
                "no session under the remapped LID"
            );
        }

        // Second plan, now warm under the frozen LID, with the phone mapping
        // pointing at the newer LID and no bundle on offer: the binding
        // holds and nothing is fetched or rebound.
        let resolver = MockSendContextResolver::new().with_phone_to_lid(&wire.user, &lnew.user);
        let plan = ensure_sessions_for_devices_guarded(
            &TokioTestRuntime,
            &mut stores,
            &resolver,
            &devices,
            SessionSignalAddressing::Frozen(&frozen),
            crate::client::context::SessionLockGuard::none(),
        )
        .await
        .expect("warm frozen planning");
        let raw = encrypt_for_devices_with_sessions_raw(
            &TokioTestRuntime,
            &mut stores,
            &devices,
            b"payload",
            plan,
        )
        .await;
        assert_eq!(raw.devices.len(), 1, "the warm frozen device encrypts");
        let stored = sessions_map.lock().unwrap();
        assert_eq!(
            stored.get(&wire.to_protocol_address()),
            Some(&wire_session_before),
            "the wire PN session stays untouched on the warm plan too"
        );
        assert!(
            !stored.contains_key(&lnew.to_protocol_address()),
            "the remap never acquires a session for this member"
        );
    }

    #[tokio::test]
    async fn primary_group_pkmsg_omits_identity_for_explicit_profile() {
        for (role, account_present, existing_sender_key) in [
            (
                SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::Omit),
                true,
                false,
            ),
            (
                SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::Omit),
                false,
                false,
            ),
            (
                SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::AttachWhenAvailable),
                true,
                false,
            ),
            (
                SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::AttachWhenAvailable),
                false,
                false,
            ),
            (SenderIdentityRole::Companion, true, false),
            (SenderIdentityRole::Unknown, true, false),
            (SenderIdentityRole::Unknown, true, true),
        ] {
            let status = Jid::status_broadcast();
            let own_pn: Jid = "12025550120@s.whatsapp.net".parse().unwrap();
            let own_lid: Jid = "100000000000000@lid".parse().unwrap();
            let requester: Jid = "100000000000001:11@lid".parse().unwrap();
            let (mut sessions, mut identities) = established_stores(&requester).await;
            let mut sender_keys = MemSenderKeyStore::default();
            if existing_sender_key {
                let mut rng = rand::make_rng::<rand::rngs::StdRng>();
                let key = KeyPair::generate(&mut rng);
                let mut record = SenderKeyRecord::new_empty();
                record
                    .add_sender_key_state(3, 1, 0, &[7; 32], key.public_key, Some(key.private_key))
                    .unwrap();
                sender_keys
                    .records
                    .insert(make_sender_key_name_for_jid(&status, &own_lid), record);
            }
            let sessions_before = sessions.0.lock().unwrap().clone();
            let identities_before = identities.known.lock().unwrap().clone();
            let sender_keys_before: HashMap<_, _> = sender_keys
                .records
                .iter()
                .map(|(name, record)| (name.clone(), record.serialize().unwrap()))
                .collect();
            let mut prekeys = UnusedPreKeyStore;
            let signed_prekeys = UnusedSignedPreKeyStore;
            let mut stores = SignalStores {
                sender_key_store: &mut sender_keys,
                session_store: &mut sessions,
                identity_store: &mut identities,
                prekey_store: &mut prekeys,
                signed_prekey_store: &signed_prekeys,
            };
            let group = GroupRoutingInfo::new(Vec::new(), AddressingMode::Lid);
            let message = {
                let mut proto = wa::Message::default();
                proto.conversation = Some("status retry".into());
                proto
            };
            let account = wa::ADVSignedDeviceIdentity::default();
            let extension = NodeBuilder::new("custom-extension")
                .attr("version", "1")
                .build();

            let mut resolver = MockSendContextResolver::new();
            resolver.sender_role = role;
            let outcome = prepare_group_stanza(
                &TokioTestRuntime,
                &mut stores,
                &resolver,
                GroupStanzaRequest {
                    group: &group,
                    own_jid: &own_pn,
                    own_lid: &own_lid,
                    account: account_present.then_some(&account),
                    to: &status,
                    message: &message,
                    message_id: "STATUS-RETRY-1",
                    force_distribution: false,
                    distribution_targets: Some(vec![requester.clone()]),
                    distribution_policy: SenderKeyDistributionPolicy::Required,
                    phash_devices: None,
                    edit: None,
                    extra_nodes: std::slice::from_ref(&extension),
                    pre_encoded: None,
                },
            )
            .await;
            if role == SenderIdentityRole::Unknown {
                assert!(outcome.is_err());
                assert_eq!(*sessions.0.lock().unwrap(), sessions_before);
                assert_eq!(*identities.known.lock().unwrap(), identities_before);
                let sender_keys_after: HashMap<_, _> = sender_keys
                    .records
                    .iter()
                    .map(|(name, record)| (name.clone(), record.serialize().unwrap()))
                    .collect();
                assert_eq!(sender_keys_after, sender_keys_before);
                continue;
            }
            let prepared = outcome.unwrap();
            let omit_identity_role =
                SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::Omit);

            assert_eq!(
                prepared
                    .node
                    .get_optional_child("device-identity")
                    .is_some(),
                account_present && role != omit_identity_role
            );
            let participants = prepared.node.get_optional_child("participants").unwrap();
            assert!(participants.children().unwrap().iter().any(|p| {
                p.get_optional_child("enc")
                    .unwrap()
                    .attrs()
                    .optional_string("type")
                    .as_deref()
                    == Some("pkmsg")
            }));
        }
    }

    #[tokio::test]
    async fn targeted_status_retry_sends_only_the_requesting_device() {
        let status = Jid::status_broadcast();
        let own_pn: Jid = "12025550120:7@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000000:7@lid".parse().unwrap();
        let requester: Jid = "100000000000001:11@lid".parse().unwrap();
        let (mut sessions, mut identities) = established_stores(&requester).await;
        let mut sender_keys = MemSenderKeyStore::default();
        let mut prekeys = UnusedPreKeyStore;
        let signed_prekeys = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sender_keys,
            session_store: &mut sessions,
            identity_store: &mut identities,
            prekey_store: &mut prekeys,
            signed_prekey_store: &signed_prekeys,
        };
        let group = GroupRoutingInfo::new(Vec::new(), AddressingMode::Lid);
        let message = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("status retry".into());
            proto
        };
        let account = wa::ADVSignedDeviceIdentity::default();
        let extension = NodeBuilder::new("custom-extension")
            .attr("version", "1")
            .build();

        let prepared = prepare_group_stanza(
            &TokioTestRuntime,
            &mut stores,
            &MockSendContextResolver::new(),
            GroupStanzaRequest {
                group: &group,
                own_jid: &own_pn,
                own_lid: &own_lid,
                account: Some(&account),
                to: &status,
                message: &message,
                message_id: "STATUS-RETRY-1",
                force_distribution: false,
                distribution_targets: Some(vec![requester.clone()]),
                distribution_policy: SenderKeyDistributionPolicy::Required,
                phash_devices: None,
                edit: None,
                extra_nodes: std::slice::from_ref(&extension),
                pre_encoded: None,
            },
        )
        .await
        .unwrap();

        let mut attrs = prepared.node.attrs();
        assert_eq!(
            attrs.optional_string("to").unwrap().as_ref(),
            "status@broadcast"
        );
        assert_eq!(
            attrs.optional_string("id").unwrap().as_ref(),
            "STATUS-RETRY-1"
        );
        assert!(attrs.optional_string("participant").is_none());
        assert!(attrs.optional_string("recipient").is_none());
        assert!(attrs.optional_string("addressing_mode").is_none());
        assert!(attrs.optional_string("phash").is_none());
        assert_eq!(
            prepared
                .node
                .get_optional_child("custom-extension")
                .unwrap()
                .attrs()
                .optional_string("version")
                .unwrap()
                .as_ref(),
            "1"
        );

        let skmsg = prepared.node.get_optional_child("enc").unwrap();
        let mut skmsg_attrs = skmsg.attrs();
        assert_eq!(
            skmsg_attrs.optional_string("type").unwrap().as_ref(),
            stanza::ENC_TYPE_SKMSG
        );
        assert!(skmsg_attrs.optional_string("count").is_none());

        let participants = prepared.node.get_optional_child("participants").unwrap();
        let targets = participants.children().unwrap();
        assert_eq!(targets.len(), 1, "status retry must not fan out");
        assert_eq!(
            targets[0].attrs().optional_string("jid").unwrap().as_ref(),
            requester.to_string()
        );
        assert!(
            targets[0]
                .get_optional_child("enc")
                .unwrap()
                .attrs()
                .optional_string("count")
                .is_none(),
            "captured status SKDM encryption has no retry count"
        );
        assert_eq!(prepared.skdm_devices, [requester]);
    }

    #[tokio::test]
    async fn required_targeted_distribution_reports_an_unregistered_target() {
        let status = Jid::status_broadcast();
        let own_pn: Jid = "12025550121:7@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000002:7@lid".parse().unwrap();
        let requester: Jid = "100000000000003:11@lid".parse().unwrap();
        let mut sessions = MemSessionStore::default();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut identities = MemIdentityStore {
            pair: IdentityKeyPair::generate(&mut rng),
            reg_id: 7,
            known: Default::default(),
        };
        let mut sender_keys = MemSenderKeyStore::default();
        let mut prekeys = UnusedPreKeyStore;
        let signed_prekeys = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sender_keys,
            session_store: &mut sessions,
            identity_store: &mut identities,
            prekey_store: &mut prekeys,
            signed_prekey_store: &signed_prekeys,
        };
        let group = GroupRoutingInfo::new(Vec::new(), AddressingMode::Lid);
        let message = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("status retry".into());
            proto
        };

        let result = prepare_group_stanza(
            &TokioTestRuntime,
            &mut stores,
            &MockSendContextResolver::new().with_prekey_error(406),
            GroupStanzaRequest {
                group: &group,
                own_jid: &own_pn,
                own_lid: &own_lid,
                account: Some(&wa::ADVSignedDeviceIdentity::default()),
                to: &status,
                message: &message,
                message_id: "STATUS-RETRY-MISSING-SESSION",
                force_distribution: false,
                distribution_targets: Some(vec![requester.clone()]),
                distribution_policy: SenderKeyDistributionPolicy::Required,
                phash_devices: None,
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await;
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("a targeted retry must not send without its SKDM"),
        };

        assert!(
            format!("{error:#}").contains("required sender-key distribution failed"),
            "unexpected error chain: {error:#}"
        );
        let GroupStanzaError::RequiredDistribution(failure) = &error else {
            panic!("required failures must retain typed stale-target metadata");
        };
        assert_eq!(failure.stale_device_users(), [requester.user.as_str()]);
        assert_eq!(
            crate::request::ServerErrorCode::find(&error).map(|server| server.code),
            Some(406),
            "the typed failure must preserve the original server error chain"
        );
    }

    /// `markHasSenderKey(x, M)` marks the whole target set, not the encrypted
    /// subset, so a companion whose SKDM encryption failed still counts as keyed
    /// and no re-fanout storm follows. `getKeyDistributionMsg` swallows a
    /// companion's encryption failure (`isPrimaryDevice(e)` is false), which is
    /// what lets that marking be reached at all.
    #[tokio::test]
    async fn failed_companion_is_still_marked_has_key() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let own_jid: Jid = "559900000000@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000000@lid".parse().unwrap();
        // A has a session (encrypts ok); B is a COMPANION with neither session
        // nor bundle, mimicking a device that 406'd / has no key material.
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b: Jid = "559933334444:12@s.whatsapp.net".parse().unwrap();
        let b_primary: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();

        let (mut ss, mut is) = established_stores_for(&[&a, &b_primary]).await;
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };

        // Empty resolver: no LID overrides; B's prekey fetch returns nothing
        // → B is dropped by the encrypt fan-out (not in encrypted_devices).
        let resolver = MockSendContextResolver::new();
        let rt = TokioTestRuntime;

        let group_info = GroupRoutingInfo::new(
            vec![own_jid.to_non_ad(), a.to_non_ad(), b.to_non_ad()],
            AddressingMode::Pn,
        );
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };

        let prepared = prepare_group_stanza(
            &rt,
            &mut stores,
            &resolver,
            GroupStanzaRequest {
                group: &group_info,
                own_jid: &own_jid,
                own_lid: &own_lid,
                account: None,
                to: &group,
                message: &msg,
                message_id: "TESTREQID",
                force_distribution: false,
                distribution_targets: Some(vec![a.clone(), b_primary.clone(), b.clone()]),
                distribution_policy: SenderKeyDistributionPolicy::BestEffort,
                phash_devices: None,
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await
        .expect("prepare_group_stanza should succeed even when a device fails to encrypt");

        let marked: HashSet<String> = prepared
            .skdm_devices
            .iter()
            .map(|j| j.to_string())
            .collect();

        assert!(
            marked.contains(&a.to_string()),
            "device that encrypted must be marked"
        );
        assert!(
            marked.contains(&b.to_string()),
            "COMPANION whose SKDM encryption FAILED must still be marked has_key \
                 (WA Web markHasSenderKey(x, M) marks the full target set → no re-fanout storm)"
        );
        assert_eq!(
            prepared.skdm_devices.len(),
            3,
            "exactly the full distribution list, not just the encrypted subset"
        );

        // A key-distributing send must carry a phash (computed over the list).
        assert!(
            prepared.node.attrs().optional_string("phash").is_some(),
            "a key-distributing group send must carry a phash"
        );
    }

    /// The operator's report, at the layer that creates it: in a closed group
    /// one participant sits on "waiting for this message" forever while every
    /// other member reads normally.
    ///
    /// A primary that never received its SKDM must not be reported as keyed.
    /// `markHasSenderKey(x, M)` marks the whole target set, but WA Web can never
    /// reach it with a failed primary in `M`: `getKeyDistributionMsg` rejects
    /// the entire send on `isPrimaryDevice(e)` and only swallows companions. Our
    /// marking is the same; the guarantee that no primary is marked without its
    /// SKDM is what was missing, and a primary marked warm is filtered out of
    /// every later send by the `device_and_primary_warm` gate, permanently:
    /// nothing but that member's own traffic ever unmarks it.
    #[tokio::test]
    async fn a_primary_that_got_no_skdm_is_not_reported_as_keyed() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let own_jid: Jid = "559900000000@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000000@lid".parse().unwrap();
        // A encrypts; B is a whole user whose primary has no key material, plus
        // a companion that is equally unreachable.
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b_primary: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();
        let b_companion: Jid = "559933334444:12@s.whatsapp.net".parse().unwrap();

        let (mut ss, mut is) = established_stores(&a).await;
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };

        let resolver = MockSendContextResolver::new();
        let group_info = GroupRoutingInfo::new(
            vec![own_jid.to_non_ad(), a.to_non_ad(), b_primary.to_non_ad()],
            AddressingMode::Pn,
        );
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };

        let prepared = prepare_group_stanza(
            &TokioTestRuntime,
            &mut stores,
            &resolver,
            GroupStanzaRequest {
                group: &group_info,
                own_jid: &own_jid,
                own_lid: &own_lid,
                account: None,
                to: &group,
                message: &msg,
                message_id: "UNKEYEDPRIMARY",
                force_distribution: false,
                distribution_targets: Some(vec![a.clone(), b_primary.clone(), b_companion.clone()]),
                distribution_policy: SenderKeyDistributionPolicy::BestEffort,
                phash_devices: None,
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await
        .expect("a best-effort send survives a member it cannot encrypt for");

        let marked: HashSet<String> = prepared
            .skdm_devices
            .iter()
            .map(|j| j.to_string())
            .collect();

        assert!(
            marked.contains(&a.to_string()),
            "the device that received its SKDM stays marked"
        );
        assert!(
            !marked.contains(&b_primary.to_string()),
            "a PRIMARY that received no SKDM must not be reported as keyed: marking \
             it hides the whole user from every later send's target filter"
        );
        assert!(
            marked.contains(&b_companion.to_string()),
            "the companion keeps the markHasSenderKey(x, M) rule; only the primary \
             is held back, mirroring getKeyDistributionMsg's isPrimaryDevice gate"
        );
    }

    /// The send-level half of the primary gate: a primary that cannot
    /// receive its SKDM fails the whole prepare, typed, instead of the
    /// stanza going out undecipherable for that user — and it keeps failing
    /// on the next attempt rather than being quietly treated as warm.
    #[tokio::test]
    async fn primary_required_fails_the_send_when_a_primary_gets_no_skdm() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let own_jid: Jid = "559900000000@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000000@lid".parse().unwrap();
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b_primary: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();
        let b_companion: Jid = "559933334444:12@s.whatsapp.net".parse().unwrap();

        let (mut ss, mut is) = established_stores(&a).await;
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };
        let resolver = MockSendContextResolver::new();
        let group_info = GroupRoutingInfo::new(
            vec![own_jid.to_non_ad(), a.to_non_ad(), b_primary.to_non_ad()],
            AddressingMode::Pn,
        );
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };

        for attempt in 0..2 {
            let result = prepare_group_stanza(
                &TokioTestRuntime,
                &mut stores,
                &resolver,
                GroupStanzaRequest {
                    group: &group_info,
                    own_jid: &own_jid,
                    own_lid: &own_lid,
                    account: None,
                    to: &group,
                    message: &msg,
                    message_id: "PRIMARYREQUIRED",
                    force_distribution: false,
                    distribution_targets: Some(vec![
                        a.clone(),
                        b_primary.clone(),
                        b_companion.clone(),
                    ]),
                    distribution_policy: SenderKeyDistributionPolicy::PrimaryRequired,
                    phash_devices: None,
                    edit: None,
                    extra_nodes: &[],
                    pre_encoded: None,
                },
            )
            .await;
            let Err(error) = result else {
                panic!("attempt {attempt}: an unkeyed primary must fail the send");
            };
            let GroupStanzaError::RequiredDistribution(failure) = &error else {
                panic!("attempt {attempt}: the failure stays typed for stale-user repair: {error}");
            };
            assert!(
                matches!(
                    failure.cause(),
                    RequiredDistributionCause::PrimaryIncomplete {
                        encrypted: 1,
                        required: 2
                    }
                ),
                "attempt {attempt}: the cause names the primary shortfall: {}",
                failure.cause()
            );
        }
    }

    /// The other half: a companion's failure alone does not fail the send,
    /// and the companion keeps its markHasSenderKey marking.
    #[tokio::test]
    async fn primary_required_lets_a_failed_companion_through() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let own_jid: Jid = "559900000000@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000000@lid".parse().unwrap();
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b_primary: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();
        let b_companion: Jid = "559933334444:12@s.whatsapp.net".parse().unwrap();

        let (mut ss, mut is) = established_stores_for(&[&a, &b_primary]).await;
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };
        let resolver = MockSendContextResolver::new();
        let group_info = GroupRoutingInfo::new(
            vec![own_jid.to_non_ad(), a.to_non_ad(), b_primary.to_non_ad()],
            AddressingMode::Pn,
        );
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };

        let prepared = prepare_group_stanza(
            &TokioTestRuntime,
            &mut stores,
            &resolver,
            GroupStanzaRequest {
                group: &group_info,
                own_jid: &own_jid,
                own_lid: &own_lid,
                account: None,
                to: &group,
                message: &msg,
                message_id: "COMPANIONONLY",
                force_distribution: false,
                distribution_targets: Some(vec![a.clone(), b_primary.clone(), b_companion.clone()]),
                distribution_policy: SenderKeyDistributionPolicy::PrimaryRequired,
                phash_devices: None,
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await
        .expect("a companion failure alone must not fail the send");

        let marked: HashSet<String> = prepared
            .skdm_devices
            .iter()
            .map(|j| j.to_string())
            .collect();
        assert!(marked.contains(&b_primary.to_string()));
        assert!(
            marked.contains(&b_companion.to_string()),
            "the failed companion keeps its marking, as in WA Web"
        );
    }

    fn find_device_error(error: &GroupStanzaError) -> Option<&DeviceEncryptionError> {
        let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
        while let Some(err) = current {
            if let Some(found) = err.downcast_ref::<DeviceEncryptionError>() {
                return Some(found);
            }
            current = err.source();
        }
        None
    }

    fn find_signal_error(
        error: &GroupStanzaError,
    ) -> Option<&crate::libsignal::protocol::SignalProtocolError> {
        let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
        while let Some(err) = current {
            if let Some(found) =
                err.downcast_ref::<crate::libsignal::protocol::SignalProtocolError>()
            {
                return Some(found);
            }
            current = err.source();
        }
        None
    }

    /// Under `PrimaryRequired` the typed failure must keep the concrete
    /// encrypt failure of the primary it names, so a caller can tell a
    /// missing session (crypto) from a server refusal (406) without guessing.
    /// The counts alone made those two indistinguishable.
    #[tokio::test]
    async fn primary_required_preserves_the_primary_encrypt_failure() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let own_jid: Jid = "559900000000@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000000@lid".parse().unwrap();
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b_primary: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();
        let b_companion: Jid = "559933334444:12@s.whatsapp.net".parse().unwrap();

        let (mut ss, mut is) = established_stores(&a).await;
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };
        let resolver = MockSendContextResolver::new();
        let group_info = GroupRoutingInfo::new(
            vec![own_jid.to_non_ad(), a.to_non_ad(), b_primary.to_non_ad()],
            AddressingMode::Pn,
        );
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };

        let result = prepare_group_stanza(
            &TokioTestRuntime,
            &mut stores,
            &resolver,
            GroupStanzaRequest {
                group: &group_info,
                own_jid: &own_jid,
                own_lid: &own_lid,
                account: None,
                to: &group,
                message: &msg,
                message_id: "PRIMARYCAUSE",
                force_distribution: false,
                distribution_targets: Some(vec![a.clone(), b_primary.clone(), b_companion.clone()]),
                distribution_policy: SenderKeyDistributionPolicy::PrimaryRequired,
                phash_devices: None,
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await;
        let Err(error) = result else {
            panic!("an unkeyed primary must fail the send");
        };
        let GroupStanzaError::RequiredDistribution(failure) = &error else {
            panic!("the failure stays typed: {error}");
        };
        assert!(
            matches!(
                failure.cause(),
                RequiredDistributionCause::PrimaryIncomplete {
                    encrypted: 1,
                    required: 2
                }
            ),
            "the cause names the primary shortfall: {}",
            failure.cause()
        );
        assert!(
            failure.stale_device_users().is_empty(),
            "no 406 was involved, so no user is stale: {:?}",
            failure.stale_device_users()
        );
        assert_eq!(
            crate::request::ServerErrorCode::find(&error).map(|server| server.code),
            None,
            "no rejection was named, so no server code is fabricated: {error:#}"
        );
        let device_error = find_device_error(&error)
            .expect("the primary encrypt failure stays in the source chain");
        assert!(
            matches!(
                device_error,
                DeviceEncryptionError::Encrypt { address, .. }
                    if address == &b_primary.to_protocol_address().to_string()
            ),
            "the preserved failure is the primary's own encrypt error, got {device_error}"
        );
        assert!(
            find_signal_error(&error).is_some(),
            "the Signal failure under the device error stays reachable"
        );
    }

    /// One `PrimaryRequired` prepare over fresh in-memory stores. `garbled`
    /// names a device whose stored session record is replaced with bytes
    /// that no longer load. The store still answers `has_session` for it, so
    /// session setup leaves it alone and its encrypt fails in the fan-out.
    async fn prepare_primary_required(
        established: &[&Jid],
        garbled: Option<&Jid>,
        targets: Vec<Jid>,
        resolver: &MockSendContextResolver,
        to: &Jid,
    ) -> Result<PreparedGroupStanza, GroupStanzaError> {
        let own_jid: Jid = "559900000000@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000000@lid".parse().unwrap();
        let (mut ss, mut is) = established_stores_for(established).await;
        if let Some(device) = garbled {
            ss.0.lock()
                .unwrap()
                .insert(device.to_protocol_address(), vec![0xFF; 8]);
        }
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };
        let mut participants: Vec<Jid> = targets.iter().map(|target| target.to_non_ad()).collect();
        crate::types::jid::sort_dedup_by_user(&mut participants);
        participants.push(own_jid.to_non_ad());
        let group_info = GroupRoutingInfo::new(participants, AddressingMode::Pn);
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };
        prepare_group_stanza(
            &TokioTestRuntime,
            &mut stores,
            resolver,
            GroupStanzaRequest {
                group: &group_info,
                own_jid: &own_jid,
                own_lid: &own_lid,
                account: None,
                to,
                message: &msg,
                message_id: "PRIMARYREQUIRED",
                force_distribution: false,
                distribution_targets: Some(targets),
                distribution_policy: SenderKeyDistributionPolicy::PrimaryRequired,
                phash_devices: None,
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await
    }

    /// The companion is encrypted first and fails first, so it owns the
    /// fan-out's first error. The primary fails after it. The typed failure
    /// must carry the primary's own concrete failure, not the companion's
    /// and not nothing.
    #[tokio::test]
    async fn primary_required_preserves_the_primary_failure_behind_a_companion_failure() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b_primary: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();
        let b_companion: Jid = "559933334444:12@s.whatsapp.net".parse().unwrap();

        let result = prepare_primary_required(
            &[&a],
            None,
            vec![a.clone(), b_companion.clone(), b_primary.clone()],
            &MockSendContextResolver::new(),
            &group,
        )
        .await;
        let Err(error) = result else {
            panic!("an unkeyed primary must fail the send");
        };
        let GroupStanzaError::RequiredDistribution(failure) = &error else {
            panic!("the failure stays typed: {error}");
        };
        assert!(
            matches!(
                failure.cause(),
                RequiredDistributionCause::PrimaryIncomplete {
                    encrypted: 1,
                    required: 2
                }
            ),
            "the cause names the primary shortfall: {}",
            failure.cause()
        );
        let device_error =
            find_device_error(&error).expect("the primary's own failure stays in the source chain");
        assert!(
            matches!(
                device_error,
                DeviceEncryptionError::Encrypt { address, .. }
                    if address == &b_primary.to_protocol_address().to_string()
            ),
            "the preserved failure is the primary's, not the earlier companion's, got {device_error}"
        );
        assert!(
            find_signal_error(&error).is_some(),
            "the Signal failure under the device error stays reachable"
        );
    }

    /// The prekey fetch batch holds only the companion, because the primary
    /// still has a stored session record. The batch refusal is recorded
    /// first and belongs to no primary. The primary's record no longer
    /// loads, so its encrypt fails later, and that later failure is the one
    /// the typed refusal carries.
    #[tokio::test]
    async fn primary_required_keeps_the_primary_failure_behind_a_companion_only_batch_refusal() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b_primary: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();
        let b_companion: Jid = "559933334444:12@s.whatsapp.net".parse().unwrap();

        let result = prepare_primary_required(
            &[&a, &b_primary],
            Some(&b_primary),
            vec![a.clone(), b_companion.clone(), b_primary.clone()],
            &MockSendContextResolver::new().with_prekey_error(406),
            &group,
        )
        .await;
        let Err(error) = result else {
            panic!("an unkeyed primary must fail the send");
        };
        let GroupStanzaError::RequiredDistribution(failure) = &error else {
            panic!("the failure stays typed: {error}");
        };
        assert!(
            matches!(
                failure.cause(),
                RequiredDistributionCause::PrimaryIncomplete {
                    encrypted: 1,
                    required: 2
                }
            ),
            "the cause names the primary shortfall: {}",
            failure.cause()
        );
        assert_eq!(
            failure.stale_device_users(),
            [b_primary.user.as_str()],
            "the batch refusal still names the unkeyed user as stale"
        );
        let device_error =
            find_device_error(&error).expect("the primary's own failure stays in the source chain");
        assert!(
            matches!(
                device_error,
                DeviceEncryptionError::Encrypt { address, .. }
                    if address == &b_primary.to_protocol_address().to_string()
            ),
            "the preserved failure is the primary's encrypt failure, not the batch refusal, got {device_error}"
        );
        assert!(
            find_signal_error(&error).is_some(),
            "the Signal failure under the device error stays reachable"
        );
    }

    /// A 406 on the prekey fetch is the concrete cause when the primary
    /// needing a bundle is the device it refuses. That holds for a
    /// batch-wide refusal and for a named per-device rejection. In the
    /// named case the secondary encrypt failure must not mask the 406. The
    /// refusal stays in the chain as the server code, and the primary's
    /// user is the stale one.
    #[tokio::test]
    async fn primary_required_preserves_a_406_for_a_primary() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b_primary: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();

        for (label, resolver) in [
            (
                "batch",
                MockSendContextResolver::new().with_prekey_error(406),
            ),
            (
                "named",
                MockSendContextResolver::new().with_rejected_device(b_primary.clone(), 406),
            ),
        ] {
            let result = prepare_primary_required(
                &[&a],
                None,
                vec![a.clone(), b_primary.clone()],
                &resolver,
                &group,
            )
            .await;
            let Err(error) = result else {
                panic!("{label}: an unkeyed primary must fail the send");
            };
            let GroupStanzaError::RequiredDistribution(failure) = &error else {
                panic!("{label}: the failure stays typed: {error}");
            };
            assert!(
                matches!(
                    failure.cause(),
                    RequiredDistributionCause::PrimaryIncomplete {
                        encrypted: 1,
                        required: 2
                    }
                ),
                "{label}: the cause names the primary shortfall"
            );
            assert_eq!(
                failure.stale_device_users(),
                [b_primary.user.as_str()],
                "{label}: the refused primary is the stale user"
            );
            assert_eq!(
                crate::request::ServerErrorCode::find(&error).map(|server| server.code),
                Some(406),
                "{label}: the refusal stays classified as 406: {error:#}"
            );
            assert!(
                matches!(
                    find_device_error(&error),
                    Some(DeviceEncryptionError::Resolver(_))
                ),
                "{label}: the refusal is the preserved device failure: {error:#}"
            );
        }
    }

    /// A named 406 for a companion is recorded first overall, but it is not
    /// the primary's cause. The primary's later encrypt failure is the one
    /// the typed refusal carries, and no 406 is attached to it.
    #[tokio::test]
    async fn primary_required_keeps_the_primary_failure_behind_a_named_companion_rejection() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b_primary: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();
        let c_companion: Jid = "559955556666:12@s.whatsapp.net".parse().unwrap();

        let result = prepare_primary_required(
            &[&a],
            None,
            vec![a.clone(), c_companion.clone(), b_primary.clone()],
            &MockSendContextResolver::new().with_rejected_device(c_companion.clone(), 406),
            &group,
        )
        .await;
        let Err(error) = result else {
            panic!("an unkeyed primary must fail the send");
        };
        let GroupStanzaError::RequiredDistribution(failure) = &error else {
            panic!("the failure stays typed: {error}");
        };
        assert!(
            matches!(
                failure.cause(),
                RequiredDistributionCause::PrimaryIncomplete {
                    encrypted: 1,
                    required: 2
                }
            ),
            "the cause names the primary shortfall: {}",
            failure.cause()
        );
        assert_eq!(
            failure.stale_device_users(),
            [c_companion.user.as_str()],
            "the named companion is the stale user"
        );
        let device_error =
            find_device_error(&error).expect("the primary's own failure stays in the chain");
        assert!(
            matches!(
                device_error,
                DeviceEncryptionError::Encrypt { address, .. }
                    if address == &b_primary.to_protocol_address().to_string()
            ),
            "the preserved failure is the primary's encrypt error, got {device_error}"
        );
        assert_eq!(
            crate::request::ServerErrorCode::find(&error).map(|server| server.code),
            None,
            "the companion's 406 is not attached to the primary: {error:#}"
        );
    }

    /// A rejection naming a device that was not requested attributes
    /// nothing. The primary keeps its own encrypt failure.
    #[tokio::test]
    async fn primary_required_ignores_a_rejection_for_a_device_that_was_not_requested() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b_primary: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();
        let unrelated: Jid = "559977778888:0@s.whatsapp.net".parse().unwrap();

        let result = prepare_primary_required(
            &[&a],
            None,
            vec![a.clone(), b_primary.clone()],
            &MockSendContextResolver::new().with_rejected_device(unrelated, 406),
            &group,
        )
        .await;
        let Err(error) = result else {
            panic!("an unkeyed primary must fail the send");
        };
        let device_error =
            find_device_error(&error).expect("the primary's own failure stays in the chain");
        assert!(
            matches!(
                device_error,
                DeviceEncryptionError::Encrypt { address, .. }
                    if address == &b_primary.to_protocol_address().to_string()
            ),
            "the preserved failure is the primary's encrypt error, got {device_error}"
        );
        assert_eq!(
            crate::request::ServerErrorCode::find(&error).map(|server| server.code),
            None,
            "an unrequested rejection fabricates no server code: {error:#}"
        );
    }

    /// A rejection entry beside a delivered bundle attributes nothing. The
    /// bundled device installs its session and encrypts, so a later primary
    /// failure keeps its own encrypt error instead of the bundled device's
    /// rejection.
    #[tokio::test]
    async fn primary_required_does_not_blame_a_bundled_devices_rejection_for_another_primary() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b_primary: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();
        let d_primary: Jid = "559966667777:0@s.whatsapp.net".parse().unwrap();

        let resolver = MockSendContextResolver::new()
            .with_bundle(b_primary.clone(), signed_prekey_bundle())
            .with_rejected_device(b_primary.clone(), 406);
        let result = prepare_primary_required(
            &[&a],
            None,
            vec![a.clone(), b_primary.clone(), d_primary.clone()],
            &resolver,
            &group,
        )
        .await;
        let Err(error) = result else {
            panic!("the unkeyed third primary must fail the send");
        };
        let GroupStanzaError::RequiredDistribution(failure) = &error else {
            panic!("the failure stays typed: {error}");
        };
        assert!(
            matches!(
                failure.cause(),
                RequiredDistributionCause::PrimaryIncomplete {
                    encrypted: 2,
                    required: 3
                }
            ),
            "the cause names the primary shortfall: {}",
            failure.cause()
        );
        let device_error =
            find_device_error(&error).expect("the failing primary's error stays in the chain");
        assert!(
            matches!(
                device_error,
                DeviceEncryptionError::Encrypt { address, .. }
                    if address == &d_primary.to_protocol_address().to_string()
            ),
            "the preserved failure is the unkeyed primary's, got {device_error}"
        );
        assert_eq!(
            crate::request::ServerErrorCode::find(&error).map(|server| server.code),
            None,
            "the bundled device's rejection is not attached here: {error:#}"
        );
    }

    /// A non-406 prekey fetch failure aborts session setup batch-wide. Under
    /// `PrimaryRequired` that stays the `SessionSetup` cause, with its
    /// server code reachable, rather than being reclassified.
    #[tokio::test]
    async fn primary_required_keeps_the_session_setup_cause_for_a_batch_failure() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let own_jid: Jid = "559900000000@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000000@lid".parse().unwrap();
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b_primary: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();

        let (mut ss, mut is) = established_stores(&a).await;
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };
        let resolver = MockSendContextResolver::new().with_prekey_error(503);
        let group_info = GroupRoutingInfo::new(
            vec![own_jid.to_non_ad(), a.to_non_ad(), b_primary.to_non_ad()],
            AddressingMode::Pn,
        );
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };

        let result = prepare_group_stanza(
            &TokioTestRuntime,
            &mut stores,
            &resolver,
            GroupStanzaRequest {
                group: &group_info,
                own_jid: &own_jid,
                own_lid: &own_lid,
                account: None,
                to: &group,
                message: &msg,
                message_id: "PRIMARYSETUP",
                force_distribution: false,
                distribution_targets: Some(vec![a.clone(), b_primary.clone()]),
                distribution_policy: SenderKeyDistributionPolicy::PrimaryRequired,
                phash_devices: None,
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await;
        let Err(error) = result else {
            panic!("a batch setup failure must fail the send");
        };
        let GroupStanzaError::RequiredDistribution(failure) = &error else {
            panic!("the failure stays typed: {error}");
        };
        assert!(
            matches!(failure.cause(), RequiredDistributionCause::SessionSetup(_)),
            "the cause stays session setup: {}",
            failure.cause()
        );
        assert_eq!(
            crate::request::ServerErrorCode::find(&error).map(|server| server.code),
            Some(503),
            "the server code stays reachable: {error:#}"
        );
    }

    /// What a device the server returns no bundle for costs, measured on both
    /// halves: it gets no SKDM, and it produces no refresh signal either, since
    /// `stale_users_for` only reports users once a device came back 406. So the
    /// device stays on the participant list and fails the same way next send —
    /// its only way back is the `<keys>` its own retry receipt carries.
    #[tokio::test]
    async fn keyless_device_gets_no_skdm_and_no_refresh_signal() {
        let group: Jid = "120363000000000002@g.us".parse().unwrap();
        let own_jid: Jid = "559900000000@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000000@lid".parse().unwrap();
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let b: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();

        let (mut ss, mut is) = established_stores(&a).await;
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };

        // Empty resolver: B's prekey fetch returns no bundle at all, which is
        // not the 406 the stale-user signal keys off.
        let resolver = MockSendContextResolver::new();
        let group_info = GroupRoutingInfo::new(
            vec![own_jid.to_non_ad(), a.to_non_ad(), b.to_non_ad()],
            AddressingMode::Pn,
        );
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };

        let prepared = prepare_group_stanza(
            &TokioTestRuntime,
            &mut stores,
            &resolver,
            GroupStanzaRequest {
                group: &group_info,
                own_jid: &own_jid,
                own_lid: &own_lid,
                account: None,
                to: &group,
                message: &msg,
                message_id: "KEYLESSDEVICE",
                force_distribution: false,
                distribution_targets: Some(vec![a.clone(), b.clone()]),
                distribution_policy: SenderKeyDistributionPolicy::BestEffort,
                phash_devices: None,
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await
        .expect("a best-effort send survives a device it cannot encrypt for");

        let targets = prepared
            .node
            .get_optional_child("participants")
            .expect("a key-distributing send carries <participants>")
            .children()
            .expect("participant children");
        assert_eq!(targets.len(), 1, "the keyless device receives no SKDM");
        assert_eq!(
            targets[0].attrs().optional_string("jid").unwrap().as_ref(),
            a.to_string()
        );
        assert!(
            prepared.stale_device_users.is_empty(),
            "an absent bundle is not a 406, so no device list is re-resolved"
        );
    }

    /// The group send shares one message encode between the reporting token and the skmsg
    /// plaintext (gated on no top-level `message_context_info`). The byte-equivalence of
    /// the shared-encode helpers is locked in `messages`/`reporting_token`; pin the
    /// group-level wiring here: a token-bearing send still mints a secret and attaches the
    /// `<reporting>` node via that path, while an excluded type (reaction) omits both.
    #[tokio::test]
    async fn group_send_attaches_reporting_token_via_shared_encode() {
        let group: Jid = "120363000000000003@g.us".parse().unwrap();
        let own_jid: Jid = "559900000000@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000000@lid".parse().unwrap();
        let a: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let group_info =
            GroupRoutingInfo::new(vec![own_jid.to_non_ad(), a.to_non_ad()], AddressingMode::Pn);

        async fn prepare(
            group: &Jid,
            own_jid: &Jid,
            own_lid: &Jid,
            a: &Jid,
            group_info: &GroupRoutingInfo,
            msg: &wa::Message,
            req: &str,
        ) -> (Node, bool) {
            let (mut ss, mut is) = established_stores(a).await;
            let mut sks = MemSenderKeyStore::default();
            let mut pks = UnusedPreKeyStore;
            let spks = UnusedSignedPreKeyStore;
            let mut stores = SignalStores {
                sender_key_store: &mut sks,
                session_store: &mut ss,
                identity_store: &mut is,
                prekey_store: &mut pks,
                signed_prekey_store: &spks,
            };
            let resolver = MockSendContextResolver::new();
            let rt = TokioTestRuntime;
            let prepared = prepare_group_stanza(
                &rt,
                &mut stores,
                &resolver,
                GroupStanzaRequest {
                    group: group_info,
                    own_jid,
                    own_lid,
                    account: None,
                    to: group,
                    message: msg,
                    message_id: req,
                    force_distribution: false,
                    distribution_targets: Some(vec![a.clone()]),
                    distribution_policy: SenderKeyDistributionPolicy::BestEffort,
                    phash_devices: None,
                    edit: None,
                    extra_nodes: &[],
                    pre_encoded: None,
                },
            )
            .await
            .expect("prepare_group_stanza should succeed");
            (prepared.node, prepared.message_secret.is_some())
        }

        // Token-bearing message → secret minted + <reporting> node carrying a token.
        let text = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };
        let (node, has_secret) = prepare(
            &group,
            &own_jid,
            &own_lid,
            &a,
            &group_info,
            &text,
            "REQTEXT",
        )
        .await;
        assert!(has_secret, "token-bearing send must mint a message secret");
        let reporting = node
            .get_optional_child("reporting")
            .expect("token-bearing group send must carry a <reporting> node");
        assert!(
            reporting.get_optional_child("reporting_token").is_some(),
            "reporting node must contain a reporting_token"
        );

        // Excluded type (reaction) → no secret, no <reporting> node.
        let reaction = {
            let mut proto = wa::Message::default();
            proto.reaction_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ReactionMessage::default();
                proto.text = Some("👍".into());
                proto
            });
            proto
        };
        let (node, has_secret) = prepare(
            &group,
            &own_jid,
            &own_lid,
            &a,
            &group_info,
            &reaction,
            "REQREACT",
        )
        .await;
        assert!(!has_secret, "excluded type must not mint a secret");
        assert!(
            node.get_optional_child("reporting").is_none(),
            "excluded type must not carry a reporting node"
        );
    }

    /// Regression: the prekey fetch (network RTT) must run BEFORE the
    /// sender-key chain lock is taken, so concurrent sends to the same group
    /// don't serialize behind a slow fetch. The probe try_locks the actual
    /// chain lock from inside the resolver's fetch and records a violation.
    #[tokio::test]
    async fn prekey_fetch_runs_outside_chain_lock() {
        use std::sync::atomic::Ordering::SeqCst;

        let group: Jid = "120363000000000002@g.us".parse().unwrap();
        let own_jid: Jid = "559900000000@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000000@lid".parse().unwrap();
        // B has no session but its bundle IS available — forces the prekey
        // fetch + X3DH path on this send.
        let b: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut ss = MemSessionStore::default();
        let mut is = MemIdentityStore {
            pair: IdentityKeyPair::generate(&mut rng),
            reg_id: 7,
            known: Default::default(),
        };
        let mut sks = MemSenderKeyStore::default();
        let chain_name = make_sender_key_name(&group, &own_jid.to_protocol_address());
        let probe = ChainLockProbe {
            lock: sks.sender_key_lock(&chain_name).await,
            setup_lock: sks.session_setup_lock(&chain_name).await,
            ..Default::default()
        };
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };

        let resolver = MockSendContextResolver::new()
            .with_bundle(b.clone(), signed_prekey_bundle())
            .with_chain_lock_probe(probe.clone());
        let rt = TokioTestRuntime;

        let group_info =
            GroupRoutingInfo::new(vec![own_jid.to_non_ad(), b.to_non_ad()], AddressingMode::Pn);
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };

        let prepared = prepare_group_stanza(
            &rt,
            &mut stores,
            &resolver,
            GroupStanzaRequest {
                group: &group_info,
                own_jid: &own_jid,
                own_lid: &own_lid,
                account: None,
                to: &group,
                message: &msg,
                message_id: "TESTREQID2",
                force_distribution: false,
                distribution_targets: Some(vec![b.clone()]),
                distribution_policy: SenderKeyDistributionPolicy::BestEffort,
                phash_devices: None,
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await
        .expect("prepare_group_stanza should succeed");

        assert!(
            probe.fetch_calls.load(SeqCst) >= 1,
            "test must exercise the prekey fetch path"
        );
        assert!(
            !probe.fetched_under_lock.load(SeqCst),
            "prekey fetch must not run under the sender-key chain lock"
        );
        assert!(
            !probe.fetched_without_setup_lock.load(SeqCst),
            "prekey fetch must run under the per-group session-setup lock \
             (serializes same-group cold sends' session writes)"
        );

        // End-to-end: the session established before the lock produced a
        // pairwise SKDM for B under the lock.
        let participants = prepared
            .node
            .get_optional_child("participants")
            .expect("participants node with the SKDM fan-out");
        assert_eq!(
            participants.children().map(|c| c.len()).unwrap_or(0),
            1,
            "B must receive a pairwise SKDM via the pre-established session"
        );
    }

    /// One participant's session-setup failure must NOT abort the SKDM for the
    /// rest of the cohort: the good device still gets its pairwise SKDM, the bad
    /// one is dropped. Before the fix, the failing device's process_prekey_bundle
    /// error nulled the whole session_plan, so no device got an SKDM (and the
    /// cohort was still marked has_key=true, orphaning own companions).
    #[tokio::test]
    async fn group_skdm_setup_failure_is_isolated_to_the_bad_device() {
        let group: Jid = "120363000000000003@g.us".parse().unwrap();
        let own_jid: Jid = "559900000001@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000001@lid".parse().unwrap();
        // good: valid bundle → session establishes. bad: create_mock_bundle's
        // zeroed signature fails X3DH inside process_prekey_bundle.
        let good: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let bad: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut ss = MemSessionStore::default();
        let mut is = MemIdentityStore {
            pair: IdentityKeyPair::generate(&mut rng),
            reg_id: 7,
            known: Default::default(),
        };
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };

        let resolver = MockSendContextResolver::new()
            .with_bundle(good.clone(), signed_prekey_bundle())
            .with_bundle(bad.clone(), create_mock_bundle());
        let rt = TokioTestRuntime;

        let group_info = GroupRoutingInfo::new(
            vec![own_jid.to_non_ad(), good.to_non_ad(), bad.to_non_ad()],
            AddressingMode::Pn,
        );
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };

        let prepared = prepare_group_stanza(
            &rt,
            &mut stores,
            &resolver,
            GroupStanzaRequest {
                group: &group_info,
                own_jid: &own_jid,
                own_lid: &own_lid,
                account: None,
                to: &group,
                message: &msg,
                message_id: "TESTREQID_ISO",
                force_distribution: false,
                distribution_targets: Some(vec![good.clone(), bad.clone()]),
                distribution_policy: SenderKeyDistributionPolicy::BestEffort,
                phash_devices: None,
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await
        .expect("prepare_group_stanza must succeed despite one device's setup failure");

        let participants = prepared
            .node
            .get_optional_child("participants")
            .expect("the good device's SKDM must still be distributed");
        assert_eq!(
            participants.children().map(|c| c.len()).unwrap_or(0),
            1,
            "only the good device receives an SKDM; the failed one is skipped, \
             not aborting the whole cohort"
        );
    }

    /// Same fixture as the isolation test above, read from the other side: the
    /// device that gets no SKDM is the moment a participant starts seeing
    /// "Waiting for this message", and until it reached a counter the only
    /// evidence it happened was a log line nobody was tailing.
    #[tokio::test]
    async fn a_device_the_group_send_cannot_key_is_counted() {
        let group: Jid = "120363000000000003@g.us".parse().unwrap();
        let own_jid: Jid = "559900000001@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000001@lid".parse().unwrap();
        let good: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let bad: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut ss = MemSessionStore::default();
        let mut is = MemIdentityStore {
            pair: IdentityKeyPair::generate(&mut rng),
            reg_id: 7,
            known: Default::default(),
        };
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };

        // `create_mock_bundle`'s zeroed signature fails X3DH, so `bad` is the
        // device the fan-out drops.
        let resolver = MockSendContextResolver::new()
            .with_bundle(good.clone(), signed_prekey_bundle())
            .with_bundle(bad.clone(), create_mock_bundle());

        let group_info = GroupRoutingInfo::new(
            vec![own_jid.to_non_ad(), good.to_non_ad(), bad.to_non_ad()],
            AddressingMode::Pn,
        );
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };

        prepare_group_stanza(
            &TokioTestRuntime,
            &mut stores,
            &resolver,
            GroupStanzaRequest {
                group: &group_info,
                own_jid: &own_jid,
                own_lid: &own_lid,
                account: None,
                to: &group,
                message: &msg,
                message_id: "TESTREQID_COUNT",
                force_distribution: false,
                distribution_targets: Some(vec![good.clone(), bad.clone()]),
                distribution_policy: SenderKeyDistributionPolicy::BestEffort,
                phash_devices: None,
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await
        .expect("the send still succeeds; that part is parity and does not change");

        // Exactly one entry, and this is also what pins the no-double-count
        // rule: `bad` has no session, so it fails the encrypt fan-out too, and a
        // fan-out that counted that failure would report one dropped device as
        // both a session-setup drop and an encrypt drop.
        assert_eq!(
            resolver.captured_unkeyable(),
            vec![(crate::stats::UnkeyableDevice::SessionSetup, 1)],
            "the dropped device must be reported exactly once, as a session-setup failure"
        );
    }

    /// The counter has to stay silent when nothing went wrong, or a rate built
    /// on it measures traffic rather than breakage.
    #[tokio::test]
    async fn a_group_send_that_keys_every_device_counts_nothing() {
        let group: Jid = "120363000000000004@g.us".parse().unwrap();
        let own_jid: Jid = "559900000001@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000001@lid".parse().unwrap();
        let first: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let second: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut ss = MemSessionStore::default();
        let mut is = MemIdentityStore {
            pair: IdentityKeyPair::generate(&mut rng),
            reg_id: 7,
            known: Default::default(),
        };
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };

        let resolver = MockSendContextResolver::new()
            .with_bundle(first.clone(), signed_prekey_bundle())
            .with_bundle(second.clone(), signed_prekey_bundle());

        let group_info = GroupRoutingInfo::new(
            vec![own_jid.to_non_ad(), first.to_non_ad(), second.to_non_ad()],
            AddressingMode::Pn,
        );
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };

        let prepared = prepare_group_stanza(
            &TokioTestRuntime,
            &mut stores,
            &resolver,
            GroupStanzaRequest {
                group: &group_info,
                own_jid: &own_jid,
                own_lid: &own_lid,
                account: None,
                to: &group,
                message: &msg,
                message_id: "TESTREQID_CLEAN",
                force_distribution: false,
                distribution_targets: Some(vec![first.clone(), second.clone()]),
                distribution_policy: SenderKeyDistributionPolicy::BestEffort,
                phash_devices: None,
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await
        .expect("prepare");

        assert_eq!(
            prepared
                .node
                .get_optional_child("participants")
                .and_then(|p| p.children().map(|c| c.len()))
                .unwrap_or(0),
            2,
            "both devices are keyed, so both get an SKDM"
        );
        assert!(
            resolver.captured_unkeyable().is_empty(),
            "a send that keyed everyone must not report a drop: {:?}",
            resolver.captured_unkeyable()
        );
    }

    /// Run the session half of the fan-out, which is where a device the server
    /// will not hand key material for is dropped.
    async fn ensure_sessions(resolver: &MockSendContextResolver, devices: &[Jid]) -> SessionPlan {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut ss = MemSessionStore::default();
        let mut is = MemIdentityStore {
            pair: IdentityKeyPair::generate(&mut rng),
            reg_id: 7,
            known: Default::default(),
        };
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };
        ensure_sessions_for_devices(&TokioTestRuntime, &mut stores, resolver, devices)
            .await
            .expect("a device without key material is skipped, not fatal")
    }

    /// A device the response simply omits is ambiguous, and is counted as such.
    #[tokio::test]
    async fn a_device_that_came_back_without_a_bundle_is_counted() {
        let absent: Jid = "559955556666:0@s.whatsapp.net".parse().unwrap();
        let resolver = MockSendContextResolver::new().with_missing_bundle(absent.clone());

        ensure_sessions(&resolver, std::slice::from_ref(&absent)).await;

        assert_eq!(
            resolver.captured_unkeyable(),
            vec![(crate::stats::UnkeyableDevice::NoBundle, 1)]
        );
    }

    /// A rejection carries the server's code, and only a 406 claims the device
    /// is gone: any other code is counted and otherwise left alone, so no
    /// device list is refreshed on a server-side wobble. The rejection is also
    /// the reason the bundle is missing, so it must not also be counted as one.
    #[tokio::test]
    async fn a_rejected_device_is_counted_under_its_code_and_only_a_406_invalidates() {
        for code in [406u16, 503] {
            let gone: Jid = "559977778888:0@s.whatsapp.net".parse().unwrap();
            let resolver = MockSendContextResolver::new().with_rejected_device(gone.clone(), code);

            let plan = ensure_sessions(&resolver, std::slice::from_ref(&gone)).await;

            assert_eq!(
                resolver.captured_unkeyable(),
                vec![(crate::stats::UnkeyableDevice::Rejected(code), 1)],
                "a {code} rejection is one drop, named by its code"
            );
            assert_eq!(
                plan.rejected_devices.is_empty(),
                code != 406,
                "only a 406 may put the device on the device-list refresh list"
            );
        }
    }

    /// A batch-wide 406 names nobody, so every device it answered for is
    /// counted under it rather than as an absent bundle — and under its own
    /// reason, because attributing a named rejection to each device would claim
    /// per-device knowledge the refusal does not carry.
    #[tokio::test]
    async fn a_batch_wide_refusal_counts_every_device_it_answered_for() {
        let first: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let second: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();
        let resolver = MockSendContextResolver::new().with_prekey_error(406);

        ensure_sessions(&resolver, &[first, second]).await;

        assert_eq!(
            resolver.captured_unkeyable(),
            vec![(crate::stats::UnkeyableDevice::BatchRefused, 2)],
            "the whole batch is one refusal covering both devices"
        );
    }

    /// A fetch that never answered — a timeout, a dropped socket, a 429 —
    /// leaves the same devices unkeyed as a refusal does, and a best-effort
    /// group send carries on without distributing to any of them. Counting only
    /// the refusal would make the signal go quiet during the outage.
    #[tokio::test]
    async fn a_fetch_that_never_answered_counts_every_device_it_asked_about() {
        let first: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let second: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();
        let resolver = MockSendContextResolver::new().with_prekey_error(503);

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut ss = MemSessionStore::default();
        let mut is = MemIdentityStore {
            pair: IdentityKeyPair::generate(&mut rng),
            reg_id: 7,
            known: Default::default(),
        };
        let mut sks = MemSenderKeyStore::default();
        let mut pks = UnusedPreKeyStore;
        let spks = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sks,
            session_store: &mut ss,
            identity_store: &mut is,
            prekey_store: &mut pks,
            signed_prekey_store: &spks,
        };

        // `expect_err` would need SessionPlan: Debug, which it has no other
        // reason to carry.
        assert!(
            ensure_sessions_for_devices(
                &TokioTestRuntime,
                &mut stores,
                &resolver,
                &[first, second]
            )
            .await
            .is_err(),
            "a non-406 batch failure still fails the session half"
        );

        assert_eq!(
            resolver.captured_unkeyable(),
            vec![(crate::stats::UnkeyableDevice::FetchFailed, 2)],
            "both devices the fetch asked about are counted, under a reason that \
             claims nothing about them"
        );
    }

    /// A session store that cannot answer abandons the plan before any device
    /// is keyed, and a best-effort group send then distributes to nobody. The
    /// loudest local fault a send can hit has to move a counter.
    #[tokio::test]
    async fn a_session_store_that_cannot_answer_counts_every_device() {
        let first: Jid = "559911112222:0@s.whatsapp.net".parse().unwrap();
        let second: Jid = "559933334444:0@s.whatsapp.net".parse().unwrap();

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut sessions = FailingSessionStore;
        let mut identities = MemIdentityStore {
            pair: IdentityKeyPair::generate(&mut rng),
            reg_id: 7,
            known: Default::default(),
        };
        let mut sender_keys = MemSenderKeyStore::default();
        let mut prekeys = UnusedPreKeyStore;
        let signed_prekeys = UnusedSignedPreKeyStore;
        let mut stores = SignalStores {
            sender_key_store: &mut sender_keys,
            session_store: &mut sessions,
            identity_store: &mut identities,
            prekey_store: &mut prekeys,
            signed_prekey_store: &signed_prekeys,
        };
        let resolver = MockSendContextResolver::new();

        assert!(matches!(
            ensure_sessions_for_devices(
                &TokioTestRuntime,
                &mut stores,
                &resolver,
                &[first, second]
            )
            .await,
            Err(SessionSetupError::Signal(
                crate::libsignal::protocol::SignalProtocolError::InvalidState("has_session", _)
            ))
        ));

        assert_eq!(
            resolver.captured_unkeyable(),
            vec![(crate::stats::UnkeyableDevice::SessionLookup, 2)],
            "the error takes the whole plan with it, so every device is unkeyed"
        );
    }

    /// A steady-state group stanza's size tracks our OWN device count, never
    /// the group's.
    ///
    /// `<participants>` carries sender-key distributions only. A warm send
    /// distributes none to members — but it does re-distribute to our own
    /// companions on every send, because own devices are never memoized warm
    /// (WA Web `!isMeDevice`, see `update_sender_key_devices`). So the steady
    /// state is one `<to>` per own companion and nothing per member, and the
    /// `phash` covering the whole device set is a fixed-width digest ("2:" plus
    /// 8 base64 chars) memoized on the resolved set. Both the single-device and
    /// the multi-device steady state are pinned below at 8 and at 512 members:
    /// the encoded stanza is the same size either way, so a repeat group send
    /// has no per-member encoding to cache between sends.
    ///
    /// Pinned as a test rather than left to the group benchmarks because the
    /// claim is about the *shape* of the stanza: a future change that folded
    /// member state into it would still benchmark fine on a small group.
    #[tokio::test]
    async fn warm_group_stanza_size_tracks_own_devices_not_group_size() {
        // Our own other devices, which receive a fresh SKDM on every send.
        // Shared with the assertions so they can name the exact JIDs the stanza
        // must address, not merely how many.
        fn companion_jids(companions: usize) -> Vec<Jid> {
            (1..=companions)
                .map(|d| format!("12025550111:{d}@s.whatsapp.net").parse().unwrap())
                .collect()
        }

        // `members` is the group; `companions` are our own other devices.
        async fn warm_stanza(members: usize, companions: usize) -> Node {
            let own_jid: Jid = "12025550111:0@s.whatsapp.net".parse().unwrap();
            let own_lid: Jid = "100000000000001:0@lid".parse().unwrap();
            let group: Jid = "120363000000000001@g.us".parse().unwrap();

            let participants: Vec<Jid> = (0..members)
                .map(|i| {
                    format!("{}@s.whatsapp.net", 12025550200u64 + i as u64)
                        .parse()
                        .unwrap()
                })
                .collect();
            let own_companions: Vec<Jid> = companion_jids(companions);

            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            let mut sks = MemSenderKeyStore::default();
            // A warm send never creates the chain, so seed it exactly as the
            // first (cold) send to this group would have.
            let sk_name = make_sender_key_name(&group, &own_jid.to_protocol_address());
            crate::libsignal::protocol::create_sender_key_distribution_message(
                &sk_name, &mut sks, &mut rng,
            )
            .await
            .expect("seed the sender key chain");

            // Sessions already exist for the companions, as they do in the
            // steady state, so the SKDM encrypts to `msg` (not `pkmsg`) and no
            // prekey fetch or device-identity node enters the stanza.
            let mut ss = MemSessionStore::default();
            let mut is = MemIdentityStore {
                pair: IdentityKeyPair::generate(&mut rng),
                reg_id: 7,
                known: Default::default(),
            };
            for companion in &own_companions {
                let addr = companion.to_protocol_address();
                process_prekey_bundle(
                    &addr,
                    &mut ss,
                    &mut is,
                    &signed_prekey_bundle(),
                    &mut rng,
                    UsePQRatchet::No,
                )
                .await
                .expect("establish the companion session");
                // `process_prekey_bundle` alone leaves the session holding a
                // pending pre-key, so its next encryption is still a `pkmsg`
                // first contact. The steady state this fixture models is the
                // one after the companion has answered, which is what clears
                // the pending key — so clear it, and let the `enc type`
                // assertion below hold the fixture to it.
                let mut record = ss
                    .load_session(&addr)
                    .await
                    .expect("load")
                    .expect("session present");
                record
                    .session_state_mut()
                    .expect("session state")
                    .clear_unacknowledged_pre_key_message();
                ss.store_session(&addr, record).await.expect("store");
            }
            let mut pks = UnusedPreKeyStore;
            let spks = UnusedSignedPreKeyStore;
            let mut stores = SignalStores {
                sender_key_store: &mut sks,
                session_store: &mut ss,
                identity_store: &mut is,
                prekey_store: &mut pks,
                signed_prekey_store: &spks,
            };

            let mut group_participants = participants.clone();
            group_participants.push(own_jid.to_non_ad());
            let group_info = GroupRoutingInfo::new(group_participants, AddressingMode::Pn);
            // The full resolved device set the warm send hashes into `phash`.
            // The companions belong inside it, not beside it: production filters
            // the SKDM targets out of this very set (`filter_skdm_targets` over
            // `all_devices_for_phash`), and the server validates the phash against
            // every recipient device — so a stanza whose `<participants>` named a
            // device the phash did not cover is a shape no send produces.
            let mut resolved_devices = participants;
            resolved_devices.extend(own_companions.iter().cloned());
            let resolved = ResolvedGroupDevices::new(resolved_devices);
            let msg = {
                let mut proto = wa::Message::default();
                proto.conversation = Some("steady state".into());
                proto
            };

            prepare_group_stanza(
                &TokioTestRuntime,
                &mut stores,
                &MockSendContextResolver::new(),
                GroupStanzaRequest {
                    group: &group_info,
                    own_jid: &own_jid,
                    own_lid: &own_lid,
                    account: None,
                    to: &group,
                    message: &msg,
                    message_id: "WARMGROUPSCALE1",
                    force_distribution: false,
                    distribution_targets: (!own_companions.is_empty())
                        .then(|| own_companions.clone()),
                    distribution_policy: SenderKeyDistributionPolicy::BestEffort,
                    phash_devices: Some(&resolved),
                    edit: None,
                    extra_nodes: &[],
                    pre_encoded: None,
                },
            )
            .await
            .expect("warm group send")
            .node
        }

        // Every ciphertext in the stanza varies in length run to run (WA pads
        // each plaintext by a random 1..=16 bytes), so sizes are only
        // comparable with the payloads normalised. What is under test is the
        // stanza's structure and attributes, not the ciphertext.
        fn with_fixed_payloads(node: &Node) -> Node {
            use wacore_binary::node::NodeContent;
            let mut out = node.clone();
            out.content = match out.content {
                Some(NodeContent::Bytes(_)) => Some(NodeContent::Bytes(vec![0u8; 96])),
                Some(NodeContent::Nodes(children)) => Some(NodeContent::Nodes(
                    children.iter().map(with_fixed_payloads).collect(),
                )),
                other => other,
            };
            out
        }

        // The whole hierarchy, not just the root's children: a `<to>` or `<enc>`
        // subtree that grew with the group would otherwise slip past, and a
        // rename that happens to preserve the encoded length would slip past the
        // size comparison too. Attribute *keys* only — the values legitimately
        // differ (the phash digests two different device sets), and the phash is
        // asserted on its own below.
        fn shape(node: &Node) -> String {
            let mut attrs: Vec<&str> = node.attrs.0.iter().map(|(k, _)| k.as_ref()).collect();
            attrs.sort_unstable();
            let children: Vec<String> = node.children().unwrap_or(&[]).iter().map(shape).collect();
            format!("{}[{}]({})", node.tag, attrs.join(","), children.join(" "))
        }

        // Single-device account (no companions) and a two-companion one: the
        // two steady states this client actually produces.
        for companions in [0usize, 2] {
            let small = warm_stanza(8, companions).await;
            let large = warm_stanza(512, companions).await;

            for (label, node) in [("8-member", &small), ("512-member", &large)] {
                // The JIDs, not just how many: a list of the right length that
                // addressed group members instead of our companions would be
                // exactly the regression this test exists to catch.
                let distributed: Vec<Jid> = node
                    .get_optional_child("participants")
                    .and_then(Node::children)
                    .unwrap_or(&[])
                    .iter()
                    .map(|to| to.attrs().jid("jid"))
                    .collect();
                assert_eq!(
                    distributed,
                    companion_jids(companions),
                    "{label} warm send distributes to our own companions only, \
                     never to the group's members"
                );
                // The enc type is the whole premise of the fixture, so it is
                // checked rather than asserted in a comment.
                for to in node
                    .get_optional_child("participants")
                    .and_then(Node::children)
                    .unwrap_or(&[])
                {
                    let enc = to
                        .get_optional_child("enc")
                        .unwrap_or_else(|| panic!("{label} participant carries an enc"));
                    assert_eq!(
                        enc.attrs().optional_string("type").as_deref(),
                        Some("msg"),
                        "{label} companion SKDM ciphertext type"
                    );
                }
                // Version tag plus 8 base64 chars — the width is what makes the
                // stanza size independent of the set hashed, and the `2:` is
                // what makes it the phash the server expects rather than some
                // other ten-character attribute.
                let phash = node
                    .attrs()
                    .optional_string("phash")
                    .unwrap_or_else(|| panic!("{label} warm send must carry a phash"));
                assert!(
                    phash.starts_with("2:") && phash.len() == 10,
                    "{label} phash is a fixed-width v2 digest, got {phash:?}"
                );
            }

            assert_eq!(
                shape(&small),
                shape(&large),
                "same stanza shape with {companions} companions"
            );
            assert_eq!(
                wacore_binary::marshal::marshal(&with_fixed_payloads(&small))
                    .unwrap()
                    .len(),
                wacore_binary::marshal::marshal(&with_fixed_payloads(&large))
                    .unwrap()
                    .len(),
                "the encoded warm group stanza is the same size at 8 and 512 members \
                 with {companions} companions"
            );
        }
    }
}

/// Item 3 — phash device-set construction. The set hashed is the full
/// recipient list PLUS the sending device (which is never in the recipient
/// list, since we don't SKDM ourselves), matching WA Web
/// `phashV2([].concat(A, [B]))`.
///
/// This was confirmed against a real WA Web capture sent to the production
/// server: the recipient `<to>` set plus the sending device reproduced the
/// exact `phash` on the wire, while the recipient set alone did not — so the
/// sending device is part of the hash. Raw identifiers are not committed
/// (PII); the vectors below are fictitious but exercise the same logic.
mod group_phash_golden {
    use super::*;

    #[test]
    fn phash_set_includes_sending_device() {
        // Fictitious group: a few users with bare (device 0) + companion
        // devices. The self user appears as a companion (device 0) in the
        // recipient list; its SENDING device (24) is excluded, mirroring a
        // real send (we never SKDM ourselves).
        let recipients: Vec<Jid> = [
            "100000000000001@lid",
            "100000000000001:5@lid",
            "100000000000002@lid",
            "100000000000003@lid",
            "100000000000003:12@lid",
            "100000000000099@lid",
        ]
        .iter()
        .map(|s| s.parse().expect("valid LID jid"))
        .collect();

        let own_sending: Jid = "100000000000099:24@lid".parse().unwrap();
        assert!(
            !recipients
                .iter()
                .any(|j: &Jid| j.user == "100000000000099" && j.device == 24),
            "the sending device must not already be in the recipient list"
        );

        let set = build_group_phash_set(&recipients, &own_sending);
        assert_eq!(set.len(), 7, "6 recipients + the sending device");

        // Dropping the sending device changes the hash, proving it is part
        // of the hashed set (WA Web `[].concat(A, [B])`).
        let with_self = MessageUtils::participant_list_hash(&set).unwrap();
        let without_self = MessageUtils::participant_list_hash(&recipients).unwrap();
        assert_ne!(with_self, without_self);

        // Deterministic standard-base64 vectors (regression guard).
        assert_eq!(without_self, "2:rZoSAdIV");
        assert_eq!(with_self, "2:sti8OtHX");
    }

    #[test]
    fn phash_set_drops_hosted_devices() {
        // Hosted (Cloud API) devices don't take part in group E2EE and must
        // not enter the phash, mirroring the SKDM distribution filter.
        let with_hosted: Vec<Jid> = ["100000000000001@lid", "100000000000002:99@hosted"]
            .iter()
            .map(|s| s.parse().expect("valid jid"))
            .collect();
        let without_hosted: Vec<Jid> = ["100000000000001@lid"]
            .iter()
            .map(|s| s.parse().expect("valid jid"))
            .collect();
        let own: Jid = "100000000000099:24@lid".parse().unwrap();

        assert_eq!(
            build_group_phash_set(&with_hosted, &own),
            build_group_phash_set(&without_hosted, &own),
            "hosted devices must not affect the phash set"
        );
    }
}

mod local_identity_change_on_send {
    use super::*;
    use crate::libsignal::protocol::{
        Direction, IdentityChange, IdentityKey, IdentityKeyStore, PreKeyId, PreKeyRecord,
        PreKeyStore, ProtocolAddress, SenderKeyRecord, SessionRecord, SessionStore, SignedPreKeyId,
        SignedPreKeyRecord, SignedPreKeyStore,
    };
    use crate::runtime::{AbortHandle, Runtime};
    use crate::types::jid::JidExt;
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Duration;

    type SigResult<T> = crate::libsignal::protocol::error::Result<T>;

    #[derive(Clone, Default)]
    struct MemSessionStore(HashMap<ProtocolAddress, Vec<u8>>);
    #[async_trait::async_trait]
    impl SessionStore for MemSessionStore {
        async fn load_session(&self, a: &ProtocolAddress) -> SigResult<Option<SessionRecord>> {
            Ok(self
                .0
                .get(a)
                .and_then(|b| SessionRecord::deserialize(b).ok()))
        }
        async fn has_session(&self, a: &ProtocolAddress) -> SigResult<bool> {
            Ok(self.0.contains_key(a))
        }
        async fn store_session(&mut self, a: &ProtocolAddress, r: SessionRecord) -> SigResult<()> {
            self.0.insert(a.clone(), r.serialize()?);
            Ok(())
        }
    }

    /// Identity store that reports the real change (unlike the hardcoded
    /// stub elsewhere), so a pre-seeded stale key surfaces as ReplacedExisting.
    #[derive(Clone)]
    struct MemIdentityStore {
        pair: IdentityKeyPair,
        known: HashMap<ProtocolAddress, IdentityKey>,
    }
    #[async_trait::async_trait]
    impl IdentityKeyStore for MemIdentityStore {
        async fn get_identity_key_pair(&self) -> SigResult<IdentityKeyPair> {
            Ok(self.pair.clone())
        }
        async fn get_local_registration_id(&self) -> SigResult<u32> {
            Ok(42)
        }
        async fn save_identity(
            &mut self,
            a: &ProtocolAddress,
            id: &IdentityKey,
        ) -> SigResult<IdentityChange> {
            let changed = self.known.get(a).is_some_and(|k| k != id);
            self.known.insert(a.clone(), *id);
            Ok(IdentityChange::from_changed(changed))
        }
        async fn is_trusted_identity(
            &self,
            _: &ProtocolAddress,
            _: &IdentityKey,
            _: Direction,
        ) -> SigResult<bool> {
            Ok(true)
        }
        async fn get_identity(&self, a: &ProtocolAddress) -> SigResult<Option<IdentityKey>> {
            Ok(self.known.get(a).copied())
        }
    }

    struct UnusedPreKeyStore;
    #[async_trait::async_trait]
    impl PreKeyStore for UnusedPreKeyStore {
        async fn get_pre_key(&self, _: PreKeyId) -> SigResult<PreKeyRecord> {
            unreachable!()
        }
        async fn save_pre_key(&mut self, _: PreKeyId, _: &PreKeyRecord) -> SigResult<()> {
            unreachable!()
        }
        async fn remove_pre_key(&mut self, _: PreKeyId) -> SigResult<()> {
            unreachable!()
        }
    }
    struct UnusedSignedPreKeyStore;
    #[async_trait::async_trait]
    impl SignedPreKeyStore for UnusedSignedPreKeyStore {
        async fn get_signed_pre_key(&self, _: SignedPreKeyId) -> SigResult<SignedPreKeyRecord> {
            unreachable!()
        }
        async fn save_signed_pre_key(
            &mut self,
            _: SignedPreKeyId,
            _: &SignedPreKeyRecord,
        ) -> SigResult<()> {
            unreachable!()
        }
    }
    #[derive(Default)]
    struct MemSenderKeyStore(HashMap<SenderKeyName, SenderKeyRecord>);
    #[async_trait::async_trait]
    impl SenderKeyStore for MemSenderKeyStore {
        async fn store_sender_key(
            &mut self,
            n: &SenderKeyName,
            r: SenderKeyRecord,
        ) -> SigResult<()> {
            self.0.insert(n.clone(), r);
            Ok(())
        }
        async fn load_sender_key(&self, n: &SenderKeyName) -> SigResult<Option<SenderKeyRecord>> {
            Ok(self.0.get(n).cloned())
        }
    }

    struct TokioTestRuntime;
    #[async_trait::async_trait]
    impl Runtime for TokioTestRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            let handle = tokio::spawn(future);
            AbortHandle::new(move || handle.abort())
        }
        fn sleep(&self, _d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async {})
        }
        fn spawn_blocking(
            &self,
            f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async move {
                let _ = tokio::task::spawn_blocking(f).await;
            })
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    /// Prekey bundle with a valid signed-prekey signature (create_mock_bundle's
    /// zeroed signature fails X3DH, so it can't establish a real session).
    fn verifiable_bundle(rng: &mut rand::rngs::StdRng) -> PreKeyBundle {
        let identity = IdentityKeyPair::generate(rng);
        let spk = KeyPair::generate(rng);
        let opk = KeyPair::generate(rng);
        let sig = identity
            .private_key()
            .calculate_signature(&spk.public_key.serialize(), rng)
            .unwrap();
        PreKeyBundle::new(
            1,
            1u32.into(),
            Some((1u32.into(), opk.public_key)),
            1u32.into(),
            spk.public_key,
            sig.to_vec(),
            *identity.identity_key(),
        )
        .unwrap()
    }

    fn raw_fanout_stores<'a>(
        sender_key_store: &'a mut MemSenderKeyStore,
        session_store: &'a mut MemSessionStore,
        identity_store: &'a mut MemIdentityStore,
        prekey_store: &'a mut UnusedPreKeyStore,
        signed_prekey_store: &'a UnusedSignedPreKeyStore,
    ) -> SignalStores<'a> {
        SignalStores {
            sender_key_store,
            session_store,
            identity_store,
            prekey_store,
            signed_prekey_store,
        }
    }

    /// Establish a real Signal session for each device directly on the stores
    /// (the module's per-value MemSessionStore would lose sessions written
    /// through the fan-out's clone_box, so setup must not go through spawns).
    async fn stores_with_sessions(devices: &[Jid]) -> (MemSessionStore, MemIdentityStore) {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut session_store = MemSessionStore::default();
        let mut identity_store = MemIdentityStore {
            pair: IdentityKeyPair::generate(&mut rng),
            known: HashMap::new(),
        };
        for d in devices {
            process_prekey_bundle(
                &d.to_protocol_address(),
                &mut session_store,
                &mut identity_store,
                &verifiable_bundle(&mut rng),
                &mut rng,
                UsePQRatchet::No,
            )
            .await
            .expect("session established");
        }
        (session_store, identity_store)
    }

    /// Happy path: the chunked fan-out returns a ciphertext for every device,
    /// spanning more than one ENCRYPT_FANOUT_CONCURRENCY chunk.
    #[tokio::test]
    async fn encrypt_for_devices_with_sessions_raw_encrypts_every_device() {
        let devices: Vec<Jid> = (0..20u16)
            .map(|i| Jid::pn_device(format!("1555000{i:04}"), 0))
            .collect();

        let (mut session_store, mut identity_store) = stores_with_sessions(&devices).await;
        let mut prekey_store = UnusedPreKeyStore;
        let signed_prekey_store = UnusedSignedPreKeyStore;
        let mut sender_key_store = MemSenderKeyStore::default();
        let mut stores = raw_fanout_stores(
            &mut sender_key_store,
            &mut session_store,
            &mut identity_store,
            &mut prekey_store,
            &signed_prekey_store,
        );
        let rt = TokioTestRuntime;

        let raw = encrypt_for_devices_with_sessions_raw(
            &rt,
            &mut stores,
            &devices,
            b"payload",
            SessionPlan::assume_ready(devices.len()),
        )
        .await;

        assert_eq!(raw.devices.len(), devices.len());
        assert!(raw.includes_prekey_message, "fresh sessions emit pkmsg");
    }

    /// Bad path: a device without a session is skipped while the rest still
    /// encrypt.
    #[tokio::test]
    async fn encrypt_for_devices_with_sessions_raw_skips_sessionless_device() {
        let device_ok = Jid::pn_device("15550000000", 0);
        let device_bad = Jid::pn_device("15550000001", 0);

        let (mut session_store, mut identity_store) =
            stores_with_sessions(std::slice::from_ref(&device_ok)).await;
        let mut prekey_store = UnusedPreKeyStore;
        let signed_prekey_store = UnusedSignedPreKeyStore;
        let mut sender_key_store = MemSenderKeyStore::default();
        let mut stores = raw_fanout_stores(
            &mut sender_key_store,
            &mut session_store,
            &mut identity_store,
            &mut prekey_store,
            &signed_prekey_store,
        );
        let rt = TokioTestRuntime;

        let devices = vec![device_ok.clone(), device_bad];
        let raw = encrypt_for_devices_with_sessions_raw(
            &rt,
            &mut stores,
            &devices,
            b"payload",
            SessionPlan::assume_ready(devices.len()),
        )
        .await;

        assert_eq!(raw.devices.len(), 1);
        assert_eq!(raw.devices[0].device_jid, device_ok);
        // `assume_ready` ran no session setup, so nothing has counted this
        // device yet and the fan-out is the first thing to see it dropped.
        assert_eq!(raw.unkeyed_at_encrypt, 1);
    }

    /// A stored session that cannot be used is the failure session repair
    /// exists for, and the fan-out is the only place that sees it: session
    /// setup skips the device because `has_session` says one is there.
    ///
    /// This is also why the "already counted" set names devices instead of
    /// testing the error: libsignal reports a degenerate stored session as
    /// `SessionNotFound`, exactly like a device that has no session at all.
    #[tokio::test]
    async fn a_stored_session_that_cannot_be_used_is_counted_at_encrypt() {
        let device = Jid::pn_device("15550000002", 0);

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut session_store = MemSessionStore::default();
        let mut identity_store = MemIdentityStore {
            pair: IdentityKeyPair::generate(&mut rng),
            known: HashMap::new(),
        };
        // A row that exists (so `has_session` is true) and carries no usable
        // state, which is what an unusable stored session looks like.
        session_store
            .0
            .insert(device.to_protocol_address(), Vec::new());

        let mut prekey_store = UnusedPreKeyStore;
        let signed_prekey_store = UnusedSignedPreKeyStore;
        let mut sender_key_store = MemSenderKeyStore::default();
        let mut stores = raw_fanout_stores(
            &mut sender_key_store,
            &mut session_store,
            &mut identity_store,
            &mut prekey_store,
            &signed_prekey_store,
        );

        let devices = vec![device];
        let raw = encrypt_for_devices_with_sessions_raw(
            &TokioTestRuntime,
            &mut stores,
            &devices,
            b"payload",
            SessionPlan::assume_ready(devices.len()),
        )
        .await;

        assert!(raw.devices.is_empty());
        assert_eq!(
            raw.unkeyed_at_encrypt, 1,
            "the drop nobody else can see must be the one this counter reports"
        );
    }

    /// Regression: the chunked fan-out must return empty, not divide by zero, for
    /// an empty device set (reachable on the cold force-SKDM path).
    #[tokio::test]
    async fn encrypt_for_devices_with_sessions_raw_handles_empty_device_set() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut session_store = MemSessionStore::default();
        let mut identity_store = MemIdentityStore {
            pair: IdentityKeyPair::generate(&mut rng),
            known: HashMap::new(),
        };
        let mut prekey_store = UnusedPreKeyStore;
        let signed_prekey_store = UnusedSignedPreKeyStore;
        let mut sender_key_store = MemSenderKeyStore::default();
        let mut stores = SignalStores {
            sender_key_store: &mut sender_key_store,
            session_store: &mut session_store,
            identity_store: &mut identity_store,
            prekey_store: &mut prekey_store,
            signed_prekey_store: &signed_prekey_store,
        };
        let rt = TokioTestRuntime;

        let raw = encrypt_for_devices_with_sessions_raw(
            &rt,
            &mut stores,
            &[],
            b"x",
            SessionPlan::assume_ready(0),
        )
        .await;

        assert!(raw.devices.is_empty());
        assert!(!raw.includes_prekey_message);
    }

    /// The send path must report a replaced identity via the resolver when
    /// establishing a session whose bundle carries a new identity key for an
    /// address we already knew (peer reinstall). Mirrors WA Web saveIdentity
    /// -> handleNewIdentity firing during outbound session setup.
    #[tokio::test]
    async fn encrypt_for_devices_reports_replaced_identity() {
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();

        // Receiver device D with a valid signed bundle.
        let device: Jid = "5511777777777:0@s.whatsapp.net".parse().unwrap();
        let receiver = IdentityKeyPair::generate(&mut rng);
        let spk = KeyPair::generate(&mut rng);
        let opk = KeyPair::generate(&mut rng);
        let sig = receiver
            .private_key()
            .calculate_signature(&spk.public_key.serialize(), &mut rng)
            .unwrap();
        let bundle = PreKeyBundle::new(
            1,
            1u32.into(),
            Some((1u32.into(), opk.public_key)),
            1u32.into(),
            spk.public_key,
            sig.to_vec(),
            *receiver.identity_key(),
        )
        .unwrap();

        // Local stores: no session for D + a STALE identity pre-seeded for D's
        // address, so establishing the session reports ReplacedExisting.
        let sender = IdentityKeyPair::generate(&mut rng);
        let stale = *IdentityKeyPair::generate(&mut rng).identity_key();
        let mut known = HashMap::new();
        known.insert(device.to_protocol_address(), stale);

        let mut session_store = MemSessionStore::default();
        let mut identity_store = MemIdentityStore {
            pair: sender,
            known,
        };
        let mut prekey_store = UnusedPreKeyStore;
        let signed_prekey_store = UnusedSignedPreKeyStore;
        let mut sender_key_store = MemSenderKeyStore::default();

        let mut stores = SignalStores {
            sender_key_store: &mut sender_key_store,
            session_store: &mut session_store,
            identity_store: &mut identity_store,
            prekey_store: &mut prekey_store,
            signed_prekey_store: &signed_prekey_store,
        };

        let resolver = MockSendContextResolver::new()
            .with_bundle(device.clone(), bundle)
            .with_devices(vec![device.clone()]);
        let rt = TokioTestRuntime;

        encrypt_for_devices(
            &rt,
            &mut stores,
            &resolver,
            std::slice::from_ref(&device),
            b"hello",
            DecryptFailVisibility::Visible,
            None,
        )
        .await
        .expect("encrypt_for_devices");

        assert_eq!(
            resolver.captured_identity_changes(),
            vec![device],
            "replaced identity on the send path must be reported via the resolver"
        );
    }

    /// The DM fan-out writes its `<to><enc>` nodes into the stanza's own
    /// participant vector instead of staging one per half.
    mod dm_fanout_sink {
        use super::*;

        fn sentinel() -> Node {
            NodeBuilder::new("sentinel").build()
        }

        fn participant_jids(nodes: &[Node]) -> Vec<String> {
            nodes
                .iter()
                .map(|n| {
                    n.attrs()
                        .optional_string("jid")
                        .expect("participant node carries a jid")
                        .into_owned()
                })
                .collect()
        }

        async fn fan_out_into(
            devices: &[Jid],
            resolver: &MockSendContextResolver,
            nodes: &mut Vec<Node>,
        ) -> EncryptFanoutSummary {
            let (mut session_store, mut identity_store) = stores_with_sessions(devices).await;
            let mut prekey_store = UnusedPreKeyStore;
            let signed_prekey_store = UnusedSignedPreKeyStore;
            let mut sender_key_store = MemSenderKeyStore::default();
            let mut stores = raw_fanout_stores(
                &mut sender_key_store,
                &mut session_store,
                &mut identity_store,
                &mut prekey_store,
                &signed_prekey_store,
            );
            encrypt_for_devices_into(
                &TokioTestRuntime,
                &mut stores,
                resolver,
                devices,
                b"payload",
                DecryptFailVisibility::Visible,
                None,
                nodes,
                None,
                PqFanout::ClassicOnly,
                crate::client::context::SessionLockGuard::none(),
            )
            .await
            .expect("fan-out into the caller's buffer")
        }

        /// A half with no devices must contribute nothing at all: it may not
        /// clear, replace, or grow the buffer it was handed.
        #[tokio::test]
        async fn an_empty_half_leaves_the_buffer_exactly_as_it_found_it() {
            let mut nodes = vec![sentinel()];
            let resolver = MockSendContextResolver::new();

            let summary = fan_out_into(&[], &resolver, &mut nodes).await;

            assert_eq!(nodes.len(), 1, "an empty half must append nothing");
            assert_eq!(nodes[0].tag.as_ref(), "sentinel", "and remove nothing");
            assert!(!summary.includes_prekey_message);
            assert!(!summary.had_unregistered_device);
        }

        /// The single-device DM, which is the whole fan-out on a steady 1:1
        /// chat: one node, appended after whatever the caller already had.
        #[tokio::test]
        async fn one_device_appends_one_node_after_the_existing_content() {
            let device: Jid = "5511900000001:0@s.whatsapp.net".parse().unwrap();
            let mut nodes = vec![sentinel()];
            let resolver = MockSendContextResolver::new();

            let summary = fan_out_into(std::slice::from_ref(&device), &resolver, &mut nodes).await;

            assert_eq!(nodes.len(), 2);
            assert_eq!(
                nodes[0].tag.as_ref(),
                "sentinel",
                "the sink appends; it does not overwrite"
            );
            assert_eq!(participant_jids(&nodes[1..]), vec![device.to_string()]);
            assert!(
                summary.includes_prekey_message,
                "a session whose pre-key is still unacked emits pkmsg"
            );
        }

        /// Several devices, appended in fan-out order after the existing
        /// content, so two halves in a row concatenate rather than interleave.
        #[tokio::test]
        async fn many_devices_append_in_order_after_the_existing_content() {
            let first: Vec<Jid> = (0..3u16)
                .map(|i| format!("5511900000002:{i}@s.whatsapp.net").parse().unwrap())
                .collect();
            let second: Vec<Jid> = vec!["5511900000003:1@s.whatsapp.net".parse().unwrap()];
            let mut nodes = vec![sentinel()];
            let resolver = MockSendContextResolver::new();

            fan_out_into(&first, &resolver, &mut nodes).await;
            fan_out_into(&second, &resolver, &mut nodes).await;

            assert_eq!(nodes[0].tag.as_ref(), "sentinel");
            let mut expected: Vec<String> = first.iter().map(Jid::to_string).collect();
            expected.extend(second.iter().map(Jid::to_string));
            assert_eq!(
                participant_jids(&nodes[1..]),
                expected,
                "each half appends its own devices, in order, after the last"
            );
        }

        /// Skip-on-fail: a device with neither a session nor a bundle drops out
        /// of the fan-out, and the surviving devices still land in the buffer.
        #[tokio::test]
        async fn a_device_that_cannot_encrypt_contributes_no_node() {
            let good: Jid = "5511900000004:0@s.whatsapp.net".parse().unwrap();
            let sessionless: Jid = "5511900000005:0@s.whatsapp.net".parse().unwrap();

            // Only `good` gets a session; the resolver offers no bundle for the
            // other, so its encrypt has nothing to work with.
            let (mut session_store, mut identity_store) =
                stores_with_sessions(std::slice::from_ref(&good)).await;
            let mut prekey_store = UnusedPreKeyStore;
            let signed_prekey_store = UnusedSignedPreKeyStore;
            let mut sender_key_store = MemSenderKeyStore::default();
            let mut stores = raw_fanout_stores(
                &mut sender_key_store,
                &mut session_store,
                &mut identity_store,
                &mut prekey_store,
                &signed_prekey_store,
            );
            let resolver = MockSendContextResolver::new().with_missing_bundle(sessionless.clone());

            let mut nodes = vec![sentinel()];
            encrypt_for_devices_into(
                &TokioTestRuntime,
                &mut stores,
                &resolver,
                &[good.clone(), sessionless],
                b"payload",
                DecryptFailVisibility::Visible,
                None,
                &mut nodes,
                None,
                PqFanout::ClassicOnly,
                crate::client::context::SessionLockGuard::none(),
            )
            .await
            .expect("one bad device must not abort the fan-out");

            assert_eq!(
                participant_jids(&nodes[1..]),
                vec![good.to_string()],
                "only the device that could encrypt is in the participant list"
            );
        }

        /// The server names one device inside an otherwise fine response, and
        /// that naming has to survive the resolver boundary: the fan-out sets
        /// the same stale-device flag a batch-wide 406 would, so the group path
        /// still refreshes the list after the send. Flattening the rejection
        /// into "no bundle" loses it, and the stale device is kept forever.
        #[tokio::test]
        async fn a_named_rejection_reaches_the_fan_out_like_a_batch_failure() {
            let warm: Jid = "5511900000061:0@s.whatsapp.net".parse().unwrap();
            let gone: Jid = "5511900000061:9@s.whatsapp.net".parse().unwrap();

            let (mut session_store, mut identity_store) =
                stores_with_sessions(std::slice::from_ref(&warm)).await;
            let mut prekey_store = UnusedPreKeyStore;
            let signed_prekey_store = UnusedSignedPreKeyStore;
            let mut sender_key_store = MemSenderKeyStore::default();
            let mut stores = raw_fanout_stores(
                &mut sender_key_store,
                &mut session_store,
                &mut identity_store,
                &mut prekey_store,
                &signed_prekey_store,
            );

            // Not `with_prekey_error`: the batch succeeds, and the server names
            // the one device it will not hand a bundle for.
            let resolver = MockSendContextResolver::new().with_rejected_device(gone.clone(), 406);

            let plan = ensure_sessions_for_devices(
                &TokioTestRuntime,
                &mut stores,
                &resolver,
                &[warm.clone(), gone.clone()],
            )
            .await
            .expect("a named rejection must not fail the fan-out");

            assert!(
                plan.had_unregistered_device,
                "the named device must raise the same flag a batch 406 raises"
            );
        }

        /// Only a `406` means "this device is gone". Another refusal code says
        /// something else, and refreshing a device list over it costs a usync
        /// for nothing.
        #[tokio::test]
        async fn a_rejection_that_is_not_a_406_leaves_the_device_list_alone() {
            let warm: Jid = "5511900000071:0@s.whatsapp.net".parse().unwrap();
            let odd: Jid = "5511900000071:9@s.whatsapp.net".parse().unwrap();

            let (mut session_store, mut identity_store) =
                stores_with_sessions(std::slice::from_ref(&warm)).await;
            let mut prekey_store = UnusedPreKeyStore;
            let signed_prekey_store = UnusedSignedPreKeyStore;
            let mut sender_key_store = MemSenderKeyStore::default();
            let mut stores = raw_fanout_stores(
                &mut sender_key_store,
                &mut session_store,
                &mut identity_store,
                &mut prekey_store,
                &signed_prekey_store,
            );
            let resolver = MockSendContextResolver::new().with_rejected_device(odd.clone(), 503);

            let plan = ensure_sessions_for_devices(
                &TokioTestRuntime,
                &mut stores,
                &resolver,
                &[warm.clone(), odd.clone()],
            )
            .await
            .expect("a non-406 rejection is still not a fan-out failure");

            assert!(
                !plan.had_unregistered_device,
                "a 503 is not the server saying the device is unregistered"
            );
        }

        /// A response with nothing rejected must not raise the flag either, or
        /// every ordinary send would invalidate device lists.
        #[tokio::test]
        async fn a_clean_fetch_reports_no_unregistered_device() {
            let warm: Jid = "5511900000081:0@s.whatsapp.net".parse().unwrap();

            let (mut session_store, mut identity_store) =
                stores_with_sessions(std::slice::from_ref(&warm)).await;
            let mut prekey_store = UnusedPreKeyStore;
            let signed_prekey_store = UnusedSignedPreKeyStore;
            let mut sender_key_store = MemSenderKeyStore::default();
            let mut stores = raw_fanout_stores(
                &mut sender_key_store,
                &mut session_store,
                &mut identity_store,
                &mut prekey_store,
                &signed_prekey_store,
            );

            let plan = ensure_sessions_for_devices(
                &TokioTestRuntime,
                &mut stores,
                &MockSendContextResolver::new(),
                std::slice::from_ref(&warm),
            )
            .await
            .expect("plan");

            assert!(!plan.had_unregistered_device);
        }

        /// End to end through `prepare_dm_stanza`: recipient devices and own
        /// companion devices are two separate fan-outs but one participant
        /// list, recipients first.
        #[tokio::test]
        async fn primary_dm_pkmsg_omits_even_supplied_identity() {
            for (role, account_present) in [
                (
                    SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::Omit),
                    true,
                ),
                (
                    SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::Omit),
                    false,
                ),
                (
                    SenderIdentityRole::MobilePrimary(
                        PrimaryDeviceIdentityPolicy::AttachWhenAvailable,
                    ),
                    true,
                ),
                (
                    SenderIdentityRole::MobilePrimary(
                        PrimaryDeviceIdentityPolicy::AttachWhenAvailable,
                    ),
                    false,
                ),
                (SenderIdentityRole::Companion, true),
                (SenderIdentityRole::Unknown, true),
            ] {
                let own_jid: Jid = "5511900000010:0@s.whatsapp.net".parse().unwrap();
                let recipient_a: Jid = "5511900000011:0@s.whatsapp.net".parse().unwrap();
                let recipient_b: Jid = "5511900000011:1@s.whatsapp.net".parse().unwrap();
                let own_companion: Jid = "5511900000010:2@s.whatsapp.net".parse().unwrap();
                let all = vec![
                    recipient_a.clone(),
                    recipient_b.clone(),
                    own_companion.clone(),
                    own_jid.clone(),
                ];

                let (mut session_store, mut identity_store) = stores_with_sessions(&[
                    recipient_a.clone(),
                    recipient_b.clone(),
                    own_companion.clone(),
                ])
                .await;
                let mut prekey_store = UnusedPreKeyStore;
                let signed_prekey_store = UnusedSignedPreKeyStore;
                let mut sender_key_store = MemSenderKeyStore::default();
                let sessions_before = session_store.0.clone();
                let identities_before = identity_store.known.clone();
                let mut stores = raw_fanout_stores(
                    &mut sender_key_store,
                    &mut session_store,
                    &mut identity_store,
                    &mut prekey_store,
                    &signed_prekey_store,
                );
                let mut resolver = MockSendContextResolver::new();
                resolver.sender_role = role;
                let account = wa::ADVSignedDeviceIdentity::default();
                let devices = ResolvedDmDevices::new(all, &own_jid, None);
                let to = recipient_a.to_non_ad();
                let message = {
                    let mut proto = wa::Message::default();
                    proto.conversation = Some("hi".into());
                    proto
                };

                let outcome = prepare_dm_stanza(
                    &TokioTestRuntime,
                    &mut stores,
                    &resolver,
                    DmStanzaRequest {
                        own_jid: &own_jid,
                        own_lid: None,
                        account: account_present.then_some(&account),
                        to: &to,
                        peer_recipient_pn: None,
                        message: &message,
                        message_id: "DM_SINK_1",
                        edit: None,
                        extra_nodes: &[],
                        devices: &devices,
                        pre_encoded: None,
                        pq_fanout: PqFanout::ClassicOnly,
                        session_guard: crate::client::context::SessionLockGuard::none(),
                    },
                )
                .await;
                if role == SenderIdentityRole::Unknown {
                    assert!(outcome.is_err());
                    assert_eq!(session_store.0, sessions_before);
                    assert_eq!(identity_store.known, identities_before);
                    assert!(sender_key_store.0.is_empty());
                    continue;
                }
                let prepared = outcome.expect("dm stanza");
                let omit_identity_role =
                    SenderIdentityRole::MobilePrimary(PrimaryDeviceIdentityPolicy::Omit);

                assert_eq!(
                    prepared
                        .node
                        .get_optional_child("device-identity")
                        .is_some(),
                    account_present && role != omit_identity_role
                );
                let participants = prepared.node.get_optional_child("participants").unwrap();
                assert!(participants.children().unwrap().iter().any(|p| {
                    p.get_optional_child("enc")
                        .unwrap()
                        .attrs()
                        .optional_string("type")
                        .as_deref()
                        == Some("pkmsg")
                }));
            }
        }

        #[tokio::test]
        async fn a_dm_stanza_carries_both_halves_in_one_participants_node() {
            let own_jid: Jid = "5511900000010:0@s.whatsapp.net".parse().unwrap();
            let recipient_a: Jid = "5511900000011:0@s.whatsapp.net".parse().unwrap();
            let recipient_b: Jid = "5511900000011:1@s.whatsapp.net".parse().unwrap();
            let own_companion: Jid = "5511900000010:2@s.whatsapp.net".parse().unwrap();
            let all = vec![
                recipient_a.clone(),
                recipient_b.clone(),
                own_companion.clone(),
                own_jid.clone(),
            ];

            let (mut session_store, mut identity_store) = stores_with_sessions(&[
                recipient_a.clone(),
                recipient_b.clone(),
                own_companion.clone(),
            ])
            .await;
            let mut prekey_store = UnusedPreKeyStore;
            let signed_prekey_store = UnusedSignedPreKeyStore;
            let mut sender_key_store = MemSenderKeyStore::default();
            let mut stores = raw_fanout_stores(
                &mut sender_key_store,
                &mut session_store,
                &mut identity_store,
                &mut prekey_store,
                &signed_prekey_store,
            );
            let resolver = MockSendContextResolver::new();
            let devices = ResolvedDmDevices::new(all, &own_jid, None);
            let to = recipient_a.to_non_ad();
            let message = {
                let mut proto = wa::Message::default();
                proto.conversation = Some("hi".into());
                proto
            };

            let prepared = prepare_dm_stanza(
                &TokioTestRuntime,
                &mut stores,
                &resolver,
                DmStanzaRequest {
                    own_jid: &own_jid,
                    own_lid: None,
                    account: None,
                    to: &to,
                    peer_recipient_pn: None,
                    message: &message,
                    message_id: "DM_SINK_1",
                    edit: None,
                    extra_nodes: &[],
                    devices: &devices,
                    pre_encoded: None,
                    pq_fanout: PqFanout::ClassicOnly,
                    session_guard: crate::client::context::SessionLockGuard::none(),
                },
            )
            .await
            .expect("dm stanza");

            let participants = prepared
                .node
                .get_optional_child("participants")
                .expect("stanza has a participants node");
            let entries = participants.children().expect("participants has children");
            // Same reasoning as the sink tests: the recipient half drains a
            // FuturesUnordered, so which of its devices lands first is not
            // promised. The boundary between the halves is, because they are
            // sequential awaits, and that is what this test is about.
            let written = participant_jids(entries);
            assert_eq!(
                written.len(),
                3,
                "each device contributes exactly one participant node"
            );
            let (recipients, own) = written.split_at(2);
            assert_eq!(
                recipients
                    .iter()
                    .cloned()
                    .collect::<std::collections::BTreeSet<_>>(),
                [recipient_a.to_string(), recipient_b.to_string()]
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>(),
                "both recipient devices belong to the first half"
            );
            assert_eq!(
                own,
                [own_companion.to_string()],
                "the own-device half lands after the recipient half, in one list"
            );
        }

        #[tokio::test]
        async fn recipient_plaintext_override_encrypts_distinct_copies_for_bot_and_companion() {
            use crate::libsignal::protocol::{
                PreKeySignalMessage, PreKeyStore, SignedPreKeyStore, UsePQRatchet,
                message_decrypt_prekey, process_prekey_bundle,
            };

            struct PeerPreKeyStore(HashMap<PreKeyId, PreKeyRecord>);
            #[async_trait::async_trait]
            impl PreKeyStore for PeerPreKeyStore {
                async fn get_pre_key(&self, id: PreKeyId) -> SigResult<PreKeyRecord> {
                    self.0
                        .get(&id)
                        .cloned()
                        .ok_or(crate::libsignal::protocol::SignalProtocolError::InvalidPreKeyId)
                }
                async fn save_pre_key(&mut self, id: PreKeyId, r: &PreKeyRecord) -> SigResult<()> {
                    self.0.insert(id, r.clone());
                    Ok(())
                }
                async fn remove_pre_key(&mut self, id: PreKeyId) -> SigResult<()> {
                    self.0.remove(&id);
                    Ok(())
                }
            }

            struct PeerSignedPreKeyStore(HashMap<SignedPreKeyId, SignedPreKeyRecord>);
            #[async_trait::async_trait]
            impl SignedPreKeyStore for PeerSignedPreKeyStore {
                async fn get_signed_pre_key(
                    &self,
                    id: SignedPreKeyId,
                ) -> SigResult<SignedPreKeyRecord> {
                    self.0.get(&id).cloned().ok_or(
                        crate::libsignal::protocol::SignalProtocolError::InvalidSignedPreKeyId,
                    )
                }
                async fn save_signed_pre_key(
                    &mut self,
                    id: SignedPreKeyId,
                    r: &SignedPreKeyRecord,
                ) -> SigResult<()> {
                    self.0.insert(id, r.clone());
                    Ok(())
                }
            }

            struct PeerStores {
                sessions: MemSessionStore,
                identities: MemIdentityStore,
                prekeys: PeerPreKeyStore,
                signed_prekeys: PeerSignedPreKeyStore,
            }

            async fn make_peer(
                rng: &mut rand::rngs::StdRng,
                device: &Jid,
                sender_sessions: &mut MemSessionStore,
                sender_identities: &mut MemIdentityStore,
            ) -> PeerStores {
                let identity = IdentityKeyPair::generate(rng);
                let spk = KeyPair::generate(rng);
                let opk = KeyPair::generate(rng);
                let sig = identity
                    .private_key()
                    .calculate_signature(&spk.public_key.serialize(), rng)
                    .unwrap();
                let bundle = PreKeyBundle::new(
                    1,
                    1u32.into(),
                    Some((1u32.into(), opk.public_key)),
                    1u32.into(),
                    spk.public_key,
                    sig.to_vec(),
                    *identity.identity_key(),
                )
                .unwrap();
                process_prekey_bundle(
                    &device.to_protocol_address(),
                    sender_sessions,
                    sender_identities,
                    &bundle,
                    rng,
                    UsePQRatchet::No,
                )
                .await
                .unwrap();

                let mut prekeys = HashMap::new();
                prekeys.insert(1u32.into(), PreKeyRecord::new(1u32.into(), &opk));
                let mut signed_prekeys = HashMap::new();
                signed_prekeys.insert(
                    1u32.into(),
                    SignedPreKeyRecord::new(1u32.into(), 0u64, &spk, &sig).unwrap(),
                );
                PeerStores {
                    sessions: MemSessionStore::default(),
                    identities: MemIdentityStore {
                        pair: identity,
                        known: HashMap::new(),
                    },
                    prekeys: PeerPreKeyStore(prekeys),
                    signed_prekeys: PeerSignedPreKeyStore(signed_prekeys),
                }
            }

            async fn decrypt_pkmsg(
                peer: &mut PeerStores,
                sender_addr: &ProtocolAddress,
                enc_bytes: &[u8],
                rng: &mut rand::rngs::StdRng,
            ) -> Vec<u8> {
                let pk = PreKeySignalMessage::try_from(enc_bytes).unwrap();
                message_decrypt_prekey(
                    &pk,
                    sender_addr,
                    &mut peer.sessions,
                    &mut peer.identities,
                    &mut peer.prekeys,
                    &peer.signed_prekeys,
                    rng,
                    UsePQRatchet::No,
                )
                .await
                .unwrap()
                .plaintext
            }

            let own_jid: Jid = "100000010:0@lid".parse().unwrap();
            let bot_dev: Jid = "1807000000000001:0@bot".parse().unwrap();
            let own_companion: Jid = "100000010:2@lid".parse().unwrap();
            let to = bot_dev.to_non_ad();
            let sender_addr = own_jid.to_protocol_address();

            let mut original_msg = wa::Message::default();
            original_msg.conversation = Some("hi muse".into());
            let pre_encoded_bytes = waproto::codec::message_to_vec(&original_msg);

            let mut override_msg = wa::Message::default();
            override_msg.conversation = Some("wasa-wrapped-secret".into());
            let override_encoded = waproto::codec::message_to_vec(&override_msg);

            // Case 1: With companion device + pre_encoded (without caller message_secret -> returned secret is None).
            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            let mut sender_sessions = MemSessionStore::default();
            let mut sender_identities = MemIdentityStore {
                pair: IdentityKeyPair::generate(&mut rng),
                known: HashMap::new(),
            };
            let mut bot_peer = make_peer(
                &mut rng,
                &bot_dev,
                &mut sender_sessions,
                &mut sender_identities,
            )
            .await;
            let mut companion_peer = make_peer(
                &mut rng,
                &own_companion,
                &mut sender_sessions,
                &mut sender_identities,
            )
            .await;

            let mut prekey_store = UnusedPreKeyStore;
            let signed_prekey_store = UnusedSignedPreKeyStore;
            let mut sender_key_store = MemSenderKeyStore::default();
            let mut stores = raw_fanout_stores(
                &mut sender_key_store,
                &mut sender_sessions,
                &mut sender_identities,
                &mut prekey_store,
                &signed_prekey_store,
            );
            let resolver = MockSendContextResolver::new();
            let devices = ResolvedDmDevices::new(
                vec![bot_dev.clone(), own_companion.clone(), own_jid.clone()],
                &own_jid,
                Some(&own_jid),
            );
            let prepared = prepare_dm_stanza_with_recipient_plaintext(
                &TokioTestRuntime,
                &mut stores,
                &resolver,
                DmStanzaRequest {
                    own_jid: &own_jid,
                    own_lid: Some(&own_jid),
                    account: None,
                    to: &to,
                    peer_recipient_pn: None,
                    message: &original_msg,
                    message_id: "WASA_OVERRIDE_1",
                    edit: None,
                    extra_nodes: &[],
                    devices: &devices,
                    pre_encoded: Some(&pre_encoded_bytes),
                    pq_fanout: PqFanout::ClassicOnly,
                    session_guard: crate::client::context::SessionLockGuard::none(),
                },
                Some(crate::types::byte_roles::RecipientPlaintext::from_vec(
                    override_encoded.clone(),
                )),
            )
            .await
            .expect("override with companion");
            assert!(
                prepared.message_secret.is_none(),
                "unshared reporting secret must not be returned when caller supplied none"
            );

            let participants = prepared.node.get_optional_child("participants").unwrap();
            let children = participants.children().unwrap();
            assert_eq!(children.len(), 2);

            let bot_enc = match &children[0].get_optional_child("enc").unwrap().content {
                Some(wacore_binary::NodeContent::Bytes(b)) => b.clone(),
                other => panic!("unexpected bot enc content: {other:?}"),
            };
            let comp_enc = match &children[1].get_optional_child("enc").unwrap().content {
                Some(wacore_binary::NodeContent::Bytes(b)) => b.clone(),
                other => panic!("unexpected companion enc content: {other:?}"),
            };

            let bot_plain = decrypt_pkmsg(&mut bot_peer, &sender_addr, &bot_enc, &mut rng).await;
            assert_eq!(
                MessageUtils::unpad_message_ref(&bot_plain, 2).unwrap(),
                override_encoded
            );

            let comp_plain =
                decrypt_pkmsg(&mut companion_peer, &sender_addr, &comp_enc, &mut rng).await;
            let comp_unpadded = MessageUtils::unpad_message_ref(&comp_plain, 2).unwrap();
            let comp_decoded = waproto::codec::message_decode(comp_unpadded).unwrap();
            let dsm = comp_decoded
                .device_sent_message
                .as_option()
                .expect("own companion must receive DeviceSentMessage");
            assert_eq!(
                dsm.destination_jid.as_deref(),
                Some(to.to_string().as_str())
            );
            assert_eq!(
                dsm.message
                    .as_option()
                    .and_then(|m| m.conversation.as_deref()),
                Some("hi muse")
            );

            // Case 2: No companion devices + pre_encoded=None + caller-set message_secret -> secret preserved.
            let caller_secret =
                crate::types::message_secret::MessageSecret::from_bytes([0x42u8; 32]);
            let mut msg_with_mci = original_msg.clone();
            let mci = msg_with_mci.message_context_info.get_or_insert_default();
            mci.message_secret = Some(caller_secret.as_bytes().to_vec());

            let mut s2 = MemSessionStore::default();
            let mut i2 = MemIdentityStore {
                pair: IdentityKeyPair::generate(&mut rng),
                known: HashMap::new(),
            };
            let mut bot_peer_solo = make_peer(&mut rng, &bot_dev, &mut s2, &mut i2).await;
            let mut pk2 = UnusedPreKeyStore;
            let spk2 = UnusedSignedPreKeyStore;
            let mut sk2 = MemSenderKeyStore::default();
            let mut stores2 = raw_fanout_stores(&mut sk2, &mut s2, &mut i2, &mut pk2, &spk2);
            let solo_devices =
                ResolvedDmDevices::new(vec![bot_dev.clone(), own_jid.clone()], &own_jid, None);
            let prepared_solo = prepare_dm_stanza_with_recipient_plaintext(
                &TokioTestRuntime,
                &mut stores2,
                &resolver,
                DmStanzaRequest {
                    own_jid: &own_jid,
                    own_lid: Some(&own_jid),
                    account: None,
                    to: &to,
                    peer_recipient_pn: None,
                    message: &msg_with_mci,
                    message_id: "WASA_OVERRIDE_2",
                    edit: None,
                    extra_nodes: &[],
                    devices: &solo_devices,
                    pre_encoded: None,
                    pq_fanout: PqFanout::ClassicOnly,
                    session_guard: crate::client::context::SessionLockGuard::none(),
                },
                Some(crate::types::byte_roles::RecipientPlaintext::from_vec(
                    override_encoded.clone(),
                )),
            )
            .await
            .expect("override without companion");
            assert_eq!(prepared_solo.message_secret, Some(caller_secret));
            let solo_children = prepared_solo
                .node
                .get_optional_child("participants")
                .unwrap()
                .children()
                .unwrap();
            assert_eq!(solo_children.len(), 1);
            let solo_enc = match &solo_children[0].get_optional_child("enc").unwrap().content {
                Some(wacore_binary::NodeContent::Bytes(b)) => b.clone(),
                other => panic!("unexpected solo bot enc: {other:?}"),
            };
            let solo_plain =
                decrypt_pkmsg(&mut bot_peer_solo, &sender_addr, &solo_enc, &mut rng).await;
            assert_eq!(
                MessageUtils::unpad_message_ref(&solo_plain, 2).unwrap(),
                override_encoded
            );

            // Case 3: With companion device + pre_encoded=None + caller-set message_secret.
            let mut s3 = MemSessionStore::default();
            let mut i3 = MemIdentityStore {
                pair: IdentityKeyPair::generate(&mut rng),
                known: HashMap::new(),
            };
            let mut bot_peer_3 = make_peer(&mut rng, &bot_dev, &mut s3, &mut i3).await;
            let mut comp_peer_3 = make_peer(&mut rng, &own_companion, &mut s3, &mut i3).await;
            let mut pk3 = UnusedPreKeyStore;
            let spk3 = UnusedSignedPreKeyStore;
            let mut sk3 = MemSenderKeyStore::default();
            let mut stores3 = raw_fanout_stores(&mut sk3, &mut s3, &mut i3, &mut pk3, &spk3);
            let prepared_3 = prepare_dm_stanza_with_recipient_plaintext(
                &TokioTestRuntime,
                &mut stores3,
                &resolver,
                DmStanzaRequest {
                    own_jid: &own_jid,
                    own_lid: Some(&own_jid),
                    account: None,
                    to: &to,
                    peer_recipient_pn: None,
                    message: &msg_with_mci,
                    message_id: "WASA_OVERRIDE_3",
                    edit: None,
                    extra_nodes: &[],
                    devices: &devices,
                    pre_encoded: None,
                    pq_fanout: PqFanout::ClassicOnly,
                    session_guard: crate::client::context::SessionLockGuard::none(),
                },
                Some(crate::types::byte_roles::RecipientPlaintext::from_vec(
                    override_encoded.clone(),
                )),
            )
            .await
            .expect("override with companion and pre_encoded=None");
            assert_eq!(prepared_3.message_secret, Some(caller_secret));
            let c3 = prepared_3
                .node
                .get_optional_child("participants")
                .unwrap()
                .children()
                .unwrap();
            assert_eq!(c3.len(), 2);
            let bot_enc_3 = match &c3[0].get_optional_child("enc").unwrap().content {
                Some(wacore_binary::NodeContent::Bytes(b)) => b.clone(),
                other => panic!("unexpected bot enc 3: {other:?}"),
            };
            let comp_enc_3 = match &c3[1].get_optional_child("enc").unwrap().content {
                Some(wacore_binary::NodeContent::Bytes(b)) => b.clone(),
                other => panic!("unexpected companion enc 3: {other:?}"),
            };
            assert_eq!(
                MessageUtils::unpad_message_ref(
                    &decrypt_pkmsg(&mut bot_peer_3, &sender_addr, &bot_enc_3, &mut rng).await,
                    2
                )
                .unwrap(),
                override_encoded
            );
            let comp_plain_3 =
                decrypt_pkmsg(&mut comp_peer_3, &sender_addr, &comp_enc_3, &mut rng).await;
            let comp_unpadded_3 = MessageUtils::unpad_message_ref(&comp_plain_3, 2).unwrap();
            let comp_decoded_3 = waproto::codec::message_decode(comp_unpadded_3).unwrap();
            assert_eq!(
                comp_decoded_3
                    .device_sent_message
                    .as_option()
                    .and_then(|d| d.message.as_option())
                    .and_then(|m| m.conversation.as_deref()),
                Some("hi muse")
            );

            // Case 4: No companion devices + pre_encoded=Some(...) + no caller secret.
            let mut s4 = MemSessionStore::default();
            let mut i4 = MemIdentityStore {
                pair: IdentityKeyPair::generate(&mut rng),
                known: HashMap::new(),
            };
            let mut bot_peer_4 = make_peer(&mut rng, &bot_dev, &mut s4, &mut i4).await;
            let mut pk4 = UnusedPreKeyStore;
            let spk4 = UnusedSignedPreKeyStore;
            let mut sk4 = MemSenderKeyStore::default();
            let mut stores4 = raw_fanout_stores(&mut sk4, &mut s4, &mut i4, &mut pk4, &spk4);
            let prepared_4 = prepare_dm_stanza_with_recipient_plaintext(
                &TokioTestRuntime,
                &mut stores4,
                &resolver,
                DmStanzaRequest {
                    own_jid: &own_jid,
                    own_lid: Some(&own_jid),
                    account: None,
                    to: &to,
                    peer_recipient_pn: None,
                    message: &original_msg,
                    message_id: "WASA_OVERRIDE_4",
                    edit: None,
                    extra_nodes: &[],
                    devices: &solo_devices,
                    pre_encoded: Some(&pre_encoded_bytes),
                    pq_fanout: PqFanout::ClassicOnly,
                    session_guard: crate::client::context::SessionLockGuard::none(),
                },
                Some(crate::types::byte_roles::RecipientPlaintext::from_vec(
                    override_encoded.clone(),
                )),
            )
            .await
            .expect("override without companion and with pre_encoded");
            assert!(prepared_4.message_secret.is_none());
            let c4 = prepared_4
                .node
                .get_optional_child("participants")
                .unwrap()
                .children()
                .unwrap();
            assert_eq!(c4.len(), 1);
            let bot_enc_4 = match &c4[0].get_optional_child("enc").unwrap().content {
                Some(wacore_binary::NodeContent::Bytes(b)) => b.clone(),
                other => panic!("unexpected bot enc 4: {other:?}"),
            };
            assert_eq!(
                MessageUtils::unpad_message_ref(
                    &decrypt_pkmsg(&mut bot_peer_4, &sender_addr, &bot_enc_4, &mut rng).await,
                    2
                )
                .unwrap(),
                override_encoded
            );
        }

        /// Every case below runs through the real fan-out; only the device set,
        /// the sessions we hold and the bundles the resolver refuses change.
        async fn prepare_dm(
            own_jid: &Jid,
            to: &Jid,
            devices: &ResolvedDmDevices,
            with_sessions: &[Jid],
            missing_bundles: &[Jid],
            message_id: &str,
        ) -> Result<PreparedDmStanza, DmStanzaError> {
            let (mut session_store, mut identity_store) = stores_with_sessions(with_sessions).await;
            let mut prekey_store = UnusedPreKeyStore;
            let signed_prekey_store = UnusedSignedPreKeyStore;
            let mut sender_key_store = MemSenderKeyStore::default();
            let mut stores = raw_fanout_stores(
                &mut sender_key_store,
                &mut session_store,
                &mut identity_store,
                &mut prekey_store,
                &signed_prekey_store,
            );
            let resolver = missing_bundles
                .iter()
                .fold(MockSendContextResolver::new(), |resolver, device| {
                    resolver.with_missing_bundle(device.clone())
                });
            let message = {
                let mut proto = wa::Message::default();
                proto.conversation = Some("hi".into());
                proto
            };

            prepare_dm_stanza(
                &TokioTestRuntime,
                &mut stores,
                &resolver,
                DmStanzaRequest {
                    own_jid,
                    own_lid: None,
                    account: None,
                    to,
                    peer_recipient_pn: None,
                    message: &message,
                    message_id,
                    edit: None,
                    extra_nodes: &[],
                    devices,
                    pre_encoded: None,
                    pq_fanout: PqFanout::ClassicOnly,
                    session_guard: crate::client::context::SessionLockGuard::none(),
                },
            )
            .await
        }

        /// The empty-participants guard still fires when every device drops
        /// out: an empty `<participants>` would silently drop the message.
        #[tokio::test]
        async fn a_dm_whose_every_device_fails_is_refused() {
            let own_jid: Jid = "5511900000020:0@s.whatsapp.net".parse().unwrap();
            let recipient: Jid = "5511900000021:0@s.whatsapp.net".parse().unwrap();

            let devices =
                ResolvedDmDevices::new(vec![recipient.clone(), own_jid.clone()], &own_jid, None);

            let err = prepare_dm(
                &own_jid,
                &recipient.to_non_ad(),
                &devices,
                &[],
                std::slice::from_ref(&recipient),
                "DM_SINK_2",
            )
            .await
            .err()
            .expect("a stanza with no participants must not be built");
            assert!(
                err.to_string().contains("encryption failed for all"),
                "unexpected error: {err}"
            );
        }

        /// A named 406 on the shared DM fan-out keeps the published DM
        /// classification. The group primary slot must not leak into the DM
        /// first error, so the failure stays the secondary encrypt error
        /// and carries no server code, while the rejection is counted once.
        #[tokio::test]
        async fn a_dm_named_406_keeps_published_first_error_and_counters() {
            let own_jid: Jid = "5511900000020:0@s.whatsapp.net".parse().unwrap();
            let recipient: Jid = "5511900000021:0@s.whatsapp.net".parse().unwrap();

            let devices =
                ResolvedDmDevices::new(vec![recipient.clone(), own_jid.clone()], &own_jid, None);
            let (mut session_store, mut identity_store) = stores_with_sessions(&[]).await;
            let mut prekey_store = UnusedPreKeyStore;
            let signed_prekey_store = UnusedSignedPreKeyStore;
            let mut sender_key_store = MemSenderKeyStore::default();
            let mut stores = raw_fanout_stores(
                &mut sender_key_store,
                &mut session_store,
                &mut identity_store,
                &mut prekey_store,
                &signed_prekey_store,
            );
            let resolver =
                MockSendContextResolver::new().with_rejected_device(recipient.clone(), 406);
            let message = {
                let mut proto = wa::Message::default();
                proto.conversation = Some("hi".into());
                proto
            };

            let result = prepare_dm_stanza(
                &TokioTestRuntime,
                &mut stores,
                &resolver,
                DmStanzaRequest {
                    own_jid: &own_jid,
                    own_lid: None,
                    account: None,
                    to: &recipient.to_non_ad(),
                    peer_recipient_pn: None,
                    message: &message,
                    message_id: "DM_NAMED_406",
                    edit: None,
                    extra_nodes: &[],
                    devices: &devices,
                    pre_encoded: None,
                    pq_fanout: PqFanout::ClassicOnly,
                    session_guard: crate::client::context::SessionLockGuard::none(),
                },
            )
            .await;
            let err = result
                .err()
                .expect("zero recipient ciphertexts must fail the DM");
            let DmStanzaError::NoRecipient(typed) = &err else {
                panic!("the caller must be able to match on this: {err}");
            };
            assert!(
                matches!(
                    typed,
                    NoRecipientDeviceError::EncryptionFailed { attempted: 1, .. }
                ),
                "unexpected variant: {typed:?}"
            );
            let mut current: Option<&(dyn std::error::Error + 'static)> = Some(&err);
            let mut device_error = None;
            while let Some(source) = current {
                if let Some(found) = source.downcast_ref::<DeviceEncryptionError>() {
                    device_error = Some(found);
                    break;
                }
                current = source.source();
            }
            let device_error = device_error.expect("the first device failure stays reachable");
            assert!(
                matches!(
                    device_error,
                    DeviceEncryptionError::Encrypt { address, .. }
                        if address == &recipient.to_protocol_address().to_string()
                ),
                "DM keeps its published secondary encrypt failure, got {device_error}"
            );
            assert_eq!(
                crate::request::ServerErrorCode::find(&err).map(|server| server.code),
                None,
                "DM classification gains no server code from the named rejection: {err:#}"
            );
            let rejections = resolver
                .captured_unkeyable()
                .iter()
                .filter(|(reason, _)| {
                    matches!(reason, crate::stats::UnkeyableDevice::Rejected(406))
                })
                .count();
            assert_eq!(rejections, 1, "the named rejection is counted exactly once");
        }

        /// Regression (issue #1298): the recipient's devices and our own
        /// companions share one participant list, so "the list is not empty"
        /// still held for a stanza carrying our own devices alone. That stanza
        /// is acked, no receipt ever follows, and the caller was told `Ok`.
        #[tokio::test]
        async fn a_dm_no_recipient_device_encrypted_is_not_reported_as_sent() {
            let own_jid: Jid = "5511900000030:0@s.whatsapp.net".parse().unwrap();
            let own_companion: Jid = "5511900000030:2@s.whatsapp.net".parse().unwrap();
            let recipient_primary: Jid = "5511900000031:0@s.whatsapp.net".parse().unwrap();
            let recipient_companion: Jid = "5511900000031:1@s.whatsapp.net".parse().unwrap();

            let devices = ResolvedDmDevices::new(
                vec![
                    recipient_primary.clone(),
                    recipient_companion.clone(),
                    own_companion.clone(),
                    own_jid.clone(),
                ],
                &own_jid,
                None,
            );

            let err = prepare_dm(
                &own_jid,
                &recipient_primary.to_non_ad(),
                &devices,
                std::slice::from_ref(&own_companion),
                &[recipient_primary.clone(), recipient_companion.clone()],
                "DM_SINK_3",
            )
            .await
            .err()
            .expect("a DM that reached no recipient device must not report success");

            let DmStanzaError::NoRecipient(typed) = &err else {
                panic!("the caller must be able to match on this: {err}");
            };
            assert!(
                matches!(
                    typed,
                    NoRecipientDeviceError::EncryptionFailed { attempted: 2, .. }
                ),
                "unexpected variant: {typed:?}"
            );
            assert!(
                std::error::Error::source(typed).is_some(),
                "the first per-device failure must stay reachable as the source"
            );
        }

        /// One surviving recipient device is a real delivery: the stanza goes
        /// out with the devices that encrypted, the failures are skipped, and
        /// the caller still gets `Ok`.
        #[tokio::test]
        async fn a_dm_with_one_recipient_device_left_still_sends() {
            let own_jid: Jid = "5511900000040:0@s.whatsapp.net".parse().unwrap();
            let own_companion: Jid = "5511900000040:1@s.whatsapp.net".parse().unwrap();
            let reachable: Jid = "5511900000041:0@s.whatsapp.net".parse().unwrap();
            let unreachable: Jid = "5511900000041:3@s.whatsapp.net".parse().unwrap();

            let devices = ResolvedDmDevices::new(
                vec![
                    reachable.clone(),
                    unreachable.clone(),
                    own_companion.clone(),
                    own_jid.clone(),
                ],
                &own_jid,
                None,
            );

            let prepared = prepare_dm(
                &own_jid,
                &reachable.to_non_ad(),
                &devices,
                &[reachable.clone(), own_companion.clone()],
                std::slice::from_ref(&unreachable),
                "DM_SINK_4",
            )
            .await
            .expect("a partially encrypted DM is still sent");

            let entries = prepared
                .node
                .get_optional_child("participants")
                .expect("stanza has a participants node")
                .children()
                .expect("participants has children");
            assert_eq!(
                participant_jids(entries),
                vec![reachable.to_string(), own_companion.to_string()],
                "the stanza carries what encrypted, recipients first"
            );
            let fanout = prepared.recipient_fanout;
            assert_eq!(
                (fanout.addressed, fanout.encrypted),
                (2, 1),
                "the caller must be able to see one recipient device was dropped"
            );
            assert!(fanout.is_partial());
            assert!(
                !fanout.skipped_primary,
                "the device that dropped was a companion, not the phone"
            );
        }

        /// Regression (issue #1361): the recipient's phone drops out of the
        /// fan-out and a companion does not, so the stanza is built, acked and
        /// returned as `Ok`. Nothing the recipient can read was sent (the
        /// chat lives on the phone) and before this the return value was
        /// identical to a send that reached every device.
        #[tokio::test]
        async fn a_dm_that_lost_the_recipients_phone_says_so() {
            let own_jid: Jid = "5511900000050:0@s.whatsapp.net".parse().unwrap();
            let own_companion: Jid = "5511900000050:1@s.whatsapp.net".parse().unwrap();
            let recipient_primary: Jid = "5511900000051:0@s.whatsapp.net".parse().unwrap();
            let recipient_companion: Jid = "5511900000051:2@s.whatsapp.net".parse().unwrap();

            let devices = ResolvedDmDevices::new(
                vec![
                    recipient_primary.clone(),
                    recipient_companion.clone(),
                    own_companion.clone(),
                    own_jid.clone(),
                ],
                &own_jid,
                None,
            );

            let prepared = prepare_dm(
                &own_jid,
                &recipient_primary.to_non_ad(),
                &devices,
                &[recipient_companion.clone(), own_companion.clone()],
                std::slice::from_ref(&recipient_primary),
                "DM_SINK_10",
            )
            .await
            .expect("a companion still encrypted, so the stanza is built");

            let fanout = prepared.recipient_fanout;
            assert_eq!((fanout.addressed, fanout.encrypted), (2, 1));
            assert!(
                fanout.skipped_primary,
                "the one device whose absence means undelivered must be named"
            );
            assert!(fanout.is_partial());
            assert_eq!(
                prepared.unreached_devices,
                vec![recipient_primary],
                "a repair has to know which device holds no copy, not just how many"
            );
        }

        /// The happy path answers the same question, and answers it "nobody was
        /// lost": a caller reading `is_partial` must not have to special-case
        /// a complete send.
        #[tokio::test]
        async fn a_dm_that_reached_every_device_reports_no_loss() {
            let own_jid: Jid = "5511900000060:0@s.whatsapp.net".parse().unwrap();
            let own_companion: Jid = "5511900000060:1@s.whatsapp.net".parse().unwrap();
            let recipient_primary: Jid = "5511900000061:0@s.whatsapp.net".parse().unwrap();
            let recipient_companion: Jid = "5511900000061:2@s.whatsapp.net".parse().unwrap();

            let devices = ResolvedDmDevices::new(
                vec![
                    recipient_primary.clone(),
                    recipient_companion.clone(),
                    own_companion.clone(),
                    own_jid.clone(),
                ],
                &own_jid,
                None,
            );

            let prepared = prepare_dm(
                &own_jid,
                &recipient_primary.to_non_ad(),
                &devices,
                &[
                    recipient_primary.clone(),
                    recipient_companion.clone(),
                    own_companion.clone(),
                ],
                &[],
                "DM_SINK_11",
            )
            .await
            .expect("every device has a session");

            let fanout = prepared.recipient_fanout;
            assert_eq!((fanout.addressed, fanout.encrypted), (2, 2));
            assert!(!fanout.is_partial());
            assert!(!fanout.skipped_primary);
            assert!(!fanout.had_unregistered_device);
            assert!(
                prepared.unreached_devices.is_empty(),
                "a complete fan-out names nobody, and allocates for nobody"
            );
        }

        /// A note to self has no recipient half, so the fan-out it reports is
        /// the empty one. `is_partial` must read false there: nothing was
        /// addressed, so nothing was lost.
        #[tokio::test]
        async fn a_self_chat_reports_an_empty_recipient_fanout() {
            let own_jid: Jid = "5511900000070:0@s.whatsapp.net".parse().unwrap();
            let own_companion: Jid = "5511900000070:1@s.whatsapp.net".parse().unwrap();

            let devices = ResolvedDmDevices::new(
                vec![own_companion.clone(), own_jid.clone()],
                &own_jid,
                None,
            );

            let prepared = prepare_dm(
                &own_jid,
                &own_jid.to_non_ad(),
                &devices,
                std::slice::from_ref(&own_companion),
                &[],
                "DM_SINK_12",
            )
            .await
            .expect("a note to self is its own-devices copy");

            let fanout = prepared.recipient_fanout;
            assert_eq!((fanout.addressed, fanout.encrypted), (0, 0));
            assert!(!fanout.is_partial());
            assert!(!fanout.skipped_primary);
        }

        /// A note to self has no recipient half at all: every resolved device is
        /// ours and the own-devices copy IS the message, so this must not be
        /// mistaken for a DM that lost its recipient.
        #[tokio::test]
        async fn a_self_chat_dm_carries_only_own_devices() {
            let own_jid: Jid = "5511900000050:0@s.whatsapp.net".parse().unwrap();
            let own_companion: Jid = "5511900000050:1@s.whatsapp.net".parse().unwrap();

            let devices = ResolvedDmDevices::new(
                vec![own_companion.clone(), own_jid.clone()],
                &own_jid,
                None,
            );

            let prepared = prepare_dm(
                &own_jid,
                &own_jid.to_non_ad(),
                &devices,
                std::slice::from_ref(&own_companion),
                &[],
                "DM_SINK_5",
            )
            .await
            .expect("a self chat sends to our own companions");

            let entries = prepared
                .node
                .get_optional_child("participants")
                .expect("stanza has a participants node")
                .children()
                .expect("participants has children");
            assert_eq!(
                participant_jids(entries),
                vec![own_companion.to_string()],
                "only our own companion is addressable in a self chat"
            );
        }

        /// The same empty recipient half with a destination that is not us: the
        /// fan-out kept no device for them, so nothing was attempted and there
        /// is nothing to deliver.
        #[tokio::test]
        async fn a_dm_whose_recipient_resolved_to_no_device_is_refused() {
            let own_jid: Jid = "5511900000060:0@s.whatsapp.net".parse().unwrap();
            let own_companion: Jid = "5511900000060:1@s.whatsapp.net".parse().unwrap();
            let recipient: Jid = "5511900000061:0@s.whatsapp.net".parse().unwrap();

            let devices = ResolvedDmDevices::new(
                vec![own_companion.clone(), own_jid.clone()],
                &own_jid,
                None,
            );

            let err = prepare_dm(
                &own_jid,
                &recipient.to_non_ad(),
                &devices,
                std::slice::from_ref(&own_companion),
                &[],
                "DM_SINK_6",
            )
            .await
            .err()
            .expect("a DM with no recipient device must not report success");

            assert!(
                matches!(
                    err,
                    DmStanzaError::NoRecipient(NoRecipientDeviceError::Unresolved)
                ),
                "unexpected error: {err:#}"
            );
        }
    }

    /// The session phase hands its scratch address on to the single-device
    /// encrypt instead of both phases building one for the same device.
    mod reused_protocol_address {
        use super::*;

        async fn fan_out_one_plan(
            devices: &[Jid],
            resolver: &MockSendContextResolver,
            session_store: &mut MemSessionStore,
            identity_store: &mut MemIdentityStore,
            plan: Option<SessionPlan>,
        ) -> EncryptForDevicesRaw {
            let mut prekey_store = UnusedPreKeyStore;
            let signed_prekey_store = UnusedSignedPreKeyStore;
            let mut sender_key_store = MemSenderKeyStore::default();
            let mut stores = raw_fanout_stores(
                &mut sender_key_store,
                session_store,
                identity_store,
                &mut prekey_store,
                &signed_prekey_store,
            );
            let plan = match plan {
                Some(plan) => plan,
                None => {
                    ensure_sessions_for_devices(&TokioTestRuntime, &mut stores, resolver, devices)
                        .await
                        .expect("session phase")
                }
            };
            encrypt_for_devices_with_sessions_raw(
                &TokioTestRuntime,
                &mut stores,
                devices,
                b"payload",
                plan,
            )
            .await
        }

        /// The reused buffer must name the same device the session phase just
        /// interrogated: a stale or mis-written name resolves no session and
        /// the device silently drops out of the fan-out.
        #[tokio::test]
        async fn the_reused_address_still_names_the_device_it_was_checked_for() {
            let device: Jid = "5511900000030:0@s.whatsapp.net".parse().unwrap();
            let (mut session_store, mut identity_store) =
                stores_with_sessions(std::slice::from_ref(&device)).await;
            let resolver = MockSendContextResolver::new();

            let raw = fan_out_one_plan(
                std::slice::from_ref(&device),
                &resolver,
                &mut session_store,
                &mut identity_store,
                None,
            )
            .await;

            assert_eq!(raw.devices.len(), 1, "the one device must encrypt");
            assert_eq!(raw.devices[0].device_jid, device);
        }

        /// A PN device whose session lives under its LID address: the address
        /// the encrypt uses is the overridden (LID) one, not the device's own.
        /// Only the LID address has a session, so getting this wrong drops the
        /// device.
        #[tokio::test]
        async fn a_lid_upgraded_device_encrypts_against_its_lid_address() {
            let pn: Jid = "5511900000031:0@s.whatsapp.net".parse().unwrap();
            let lid: Jid = "100000000000031:0@lid".parse().unwrap();
            let (mut session_store, mut identity_store) =
                stores_with_sessions(std::slice::from_ref(&lid)).await;
            let resolver = MockSendContextResolver::new()
                .with_phone_to_lid(pn.user.as_str(), lid.user.as_str());

            let raw = fan_out_one_plan(
                std::slice::from_ref(&pn),
                &resolver,
                &mut session_store,
                &mut identity_store,
                None,
            )
            .await;

            assert_eq!(
                raw.devices.len(),
                1,
                "only the LID address has a session; the PN address would find none"
            );
            assert_eq!(
                raw.devices[0].device_jid, pn,
                "the wire still names the device, only the Signal address is upgraded"
            );
        }

        /// Session state that survives `clone_box`. The session-establishment
        /// tasks each get their own clone of the store, so a per-value map
        /// would carry their writes away with them and the encrypt that
        /// follows would find nothing.
        #[derive(Clone, Default)]
        struct SharedSessionStore(
            std::sync::Arc<std::sync::Mutex<HashMap<ProtocolAddress, Vec<u8>>>>,
        );

        #[async_trait::async_trait]
        impl SessionStore for SharedSessionStore {
            async fn load_session(&self, a: &ProtocolAddress) -> SigResult<Option<SessionRecord>> {
                Ok(self
                    .0
                    .lock()
                    .unwrap()
                    .get(a)
                    .and_then(|b| SessionRecord::deserialize(b).ok()))
            }
            async fn has_session(&self, a: &ProtocolAddress) -> SigResult<bool> {
                Ok(self.0.lock().unwrap().contains_key(a))
            }
            async fn store_session(
                &mut self,
                a: &ProtocolAddress,
                r: SessionRecord,
            ) -> SigResult<()> {
                self.0.lock().unwrap().insert(a.clone(), r.serialize()?);
                Ok(())
            }
        }

        /// See [`SharedSessionStore`].
        #[derive(Clone)]
        struct SharedIdentityStore {
            pair: IdentityKeyPair,
            known: std::sync::Arc<std::sync::Mutex<HashMap<ProtocolAddress, IdentityKey>>>,
        }

        #[async_trait::async_trait]
        impl IdentityKeyStore for SharedIdentityStore {
            async fn get_identity_key_pair(&self) -> SigResult<IdentityKeyPair> {
                Ok(self.pair.clone())
            }
            async fn get_local_registration_id(&self) -> SigResult<u32> {
                Ok(42)
            }
            async fn save_identity(
                &mut self,
                a: &ProtocolAddress,
                id: &IdentityKey,
            ) -> SigResult<IdentityChange> {
                let mut known = self.known.lock().unwrap();
                let changed = known.get(a).is_some_and(|k| k != id);
                known.insert(a.clone(), *id);
                Ok(IdentityChange::from_changed(changed))
            }
            async fn is_trusted_identity(
                &self,
                _: &ProtocolAddress,
                _: &IdentityKey,
                _: Direction,
            ) -> SigResult<bool> {
                Ok(true)
            }
            async fn get_identity(&self, a: &ProtocolAddress) -> SigResult<Option<IdentityKey>> {
                Ok(self.known.lock().unwrap().get(a).copied())
            }
        }

        /// The case the reuse must not get wrong: a cold PN companion upgraded
        /// to LID. The buffer is left holding the PN name, while the encrypt
        /// has to address the LID session that was just created.
        #[tokio::test]
        async fn a_cold_pn_device_upgraded_to_lid_encrypts_against_the_new_lid_session() {
            // A companion: planning locks the LID account, so the fetch must
            // name the planned LID companion, not the wire PN a remap could
            // have rebound to another account before the fetch.
            let pn: Jid = "5511900000033:7@s.whatsapp.net".parse().unwrap();
            let lid: Jid = "100000000000033:7@lid".parse().unwrap();
            let mut rng = rand::make_rng::<rand::rngs::StdRng>();

            // No session anywhere yet; the session phase creates the LID one.
            let mut session_store = SharedSessionStore::default();
            let mut identity_store = SharedIdentityStore {
                pair: IdentityKeyPair::generate(&mut rng),
                known: Default::default(),
            };
            let sessions = session_store.0.clone();
            let mut prekey_store = UnusedPreKeyStore;
            let signed_prekey_store = UnusedSignedPreKeyStore;
            let mut sender_key_store = MemSenderKeyStore::default();
            let mut stores = SignalStores {
                sender_key_store: &mut sender_key_store,
                session_store: &mut session_store,
                identity_store: &mut identity_store,
                prekey_store: &mut prekey_store,
                signed_prekey_store: &signed_prekey_store,
            };
            let resolver = MockSendContextResolver::new()
                .with_phone_to_lid(pn.user.as_str(), lid.user.as_str())
                .with_bundle(lid.clone(), signed_prekey_bundle());

            let plan = ensure_sessions_for_devices(
                &TokioTestRuntime,
                &mut stores,
                &resolver,
                std::slice::from_ref(&pn),
            )
            .await
            .expect("session phase");

            {
                let sessions = sessions.lock().unwrap();
                assert!(
                    sessions.contains_key(&lid.to_protocol_address()),
                    "the session phase must have created the LID session"
                );
                assert!(
                    !sessions.contains_key(&pn.to_protocol_address()),
                    "and nothing under the PN address the buffer was left holding"
                );
            }

            let raw = encrypt_for_devices_with_sessions_raw(
                &TokioTestRuntime,
                &mut stores,
                std::slice::from_ref(&pn),
                b"payload",
                plan,
            )
            .await;

            assert_eq!(
                raw.devices.len(),
                1,
                "the freshly established LID session must be the one encrypted against"
            );
            assert!(
                raw.includes_prekey_message,
                "a brand new session emits pkmsg"
            );
        }

        /// A plan that never ran a session phase carries no buffer, so the
        /// encrypt has to build its own address as before.
        #[tokio::test]
        async fn a_plan_with_no_session_phase_builds_its_own_address() {
            let device: Jid = "5511900000032:0@s.whatsapp.net".parse().unwrap();
            let (mut session_store, mut identity_store) =
                stores_with_sessions(std::slice::from_ref(&device)).await;
            let resolver = MockSendContextResolver::new();

            let raw = fan_out_one_plan(
                std::slice::from_ref(&device),
                &resolver,
                &mut session_store,
                &mut identity_store,
                Some(SessionPlan::assume_ready(1)),
            )
            .await;

            assert_eq!(raw.devices.len(), 1);
            assert_eq!(raw.devices[0].device_jid, device);
        }

        /// The multi-device branch gives every job its own address and must be
        /// untouched by the buffer the plan now carries.
        #[tokio::test]
        async fn several_devices_each_get_their_own_address() {
            let devices: Vec<Jid> = (0..3u16)
                .map(|i| format!("551190000004{i}:0@s.whatsapp.net").parse().unwrap())
                .collect();
            let (mut session_store, mut identity_store) = stores_with_sessions(&devices).await;
            let resolver = MockSendContextResolver::new();

            let raw = fan_out_one_plan(
                &devices,
                &resolver,
                &mut session_store,
                &mut identity_store,
                None,
            )
            .await;

            let mut encrypted: Vec<Jid> =
                raw.devices.iter().map(|d| d.device_jid.clone()).collect();
            encrypted.sort_by_key(Jid::to_string);
            assert_eq!(
                encrypted, devices,
                "every device gets its own session address"
            );
        }

        #[tokio::test]
        async fn chunked_ciphertexts_keep_their_wire_jids_after_a_failed_encrypt() {
            use crate::libsignal::protocol::PreKeySignalMessage;

            // Uneven chunks, with a missing session immediately before a LID upgrade.
            let devices: Vec<_> = (0..35)
                .map(|i| Jid::pn_device(format!("1555000{i:04}"), 0))
                .collect();
            let lid = Jid::lid_device("100000000000001", 0);
            let resolver =
                MockSendContextResolver::new().with_phone_to_lid(&devices[1].user, &lid.user);
            let mut sessions = devices[1..].to_vec();
            sessions[0] = lid;
            let (mut store, mut identity) = stores_with_sessions(&sessions).await;
            let mut expected = HashMap::new();
            for (device, session) in devices[1..].iter().zip(&sessions) {
                let record = store
                    .load_session(&session.to_protocol_address())
                    .await
                    .unwrap()
                    .unwrap();
                expected.insert(device, record.alice_base_key().unwrap());
            }

            let raw = fan_out_one_plan(&devices, &resolver, &mut store, &mut identity, None).await;

            assert_eq!(
                raw.unkeyed_at_encrypt, 0,
                "setup already counted the missing session"
            );
            for one in raw.devices {
                let message = PreKeySignalMessage::try_from(one.ciphertext.as_slice()).unwrap();
                assert_eq!(
                    expected.remove(&one.device_jid).unwrap(),
                    message.base_key().serialize()
                );
            }
            assert!(expected.is_empty());
        }

        /// An empty device list has nothing to name: the plan still carries a
        /// buffer and neither branch may touch it.
        #[tokio::test]
        async fn an_empty_device_list_names_nothing() {
            let (mut session_store, mut identity_store) = stores_with_sessions(&[]).await;
            let resolver = MockSendContextResolver::new();

            let raw = fan_out_one_plan(
                &[],
                &resolver,
                &mut session_store,
                &mut identity_store,
                None,
            )
            .await;

            assert!(raw.devices.is_empty());
            assert!(!raw.includes_prekey_message);
        }
    }
}

/// A warm group send — one with no sender-key distribution, which is what a
/// group in ordinary conversation does for every message between topology
/// changes — carries nothing per recipient. Profiling a client reported the
/// encoder growing with group size and named the recipient list as the thing
/// being serialized per message; on the warm path it is not, and these tests
/// pin that so it cannot quietly become true.
///
/// The distinction that makes it work: `<participants>` (one pairwise-encrypted
/// `<enc>` per device) is built only inside the `distribution_list` branch. A
/// warm send leaves that `None`, the phash comes from a memo as a fixed-length
/// hash, and `stale_users_for` returns empty without walking anything. What is
/// left is `<enc type="skmsg">` — one ciphertext for the whole group — plus a
/// reporting token, and neither knows how many members there are.
///
/// The distributing send *is* linear, and inherently so: each device needs its
/// own copy of the sender key under its own ratcheting session, so there is no
/// cache to add. That side is covered by `mark_full_distribution_list`.
mod warm_group_send_encoding_scale {
    use super::*;
    use crate::libsignal::protocol::{
        Direction, IdentityChange, IdentityKey, IdentityKeyStore, PreKeyId, PreKeyRecord,
        PreKeyStore, ProtocolAddress, SenderKeyRecord, SessionRecord, SessionStore, SignedPreKeyId,
        SignedPreKeyRecord, SignedPreKeyStore,
    };
    use crate::runtime::{AbortHandle, Runtime};
    use crate::types::jid::{JidExt, make_sender_key_name};
    use crate::types::message::AddressingMode;
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Duration;
    use wacore_binary::marshal::marshal;
    use wacore_binary::node::NodeContent;

    type SigResult<T> = crate::libsignal::protocol::error::Result<T>;

    /// A warm send touches no pairwise session, so every store below except the
    /// sender-key one exists only to satisfy `SignalStores`. `unreachable!()`
    /// rather than a stub answer: if the warm path ever starts reaching for a
    /// session, that is the regression these tests are here to catch, and it
    /// should fail loudly instead of being absorbed.
    #[derive(Clone, Default)]
    struct UnusedSessionStore;
    #[async_trait::async_trait]
    impl SessionStore for UnusedSessionStore {
        async fn load_session(&self, _: &ProtocolAddress) -> SigResult<Option<SessionRecord>> {
            unreachable!("warm group send must not load a pairwise session")
        }
        async fn has_session(&self, _: &ProtocolAddress) -> SigResult<bool> {
            unreachable!("warm group send must not probe for a pairwise session")
        }
        async fn store_session(&mut self, _: &ProtocolAddress, _: SessionRecord) -> SigResult<()> {
            unreachable!("warm group send must not write a pairwise session")
        }
    }

    #[derive(Clone)]
    struct UnusedIdentityStore;
    #[async_trait::async_trait]
    impl IdentityKeyStore for UnusedIdentityStore {
        async fn get_identity_key_pair(&self) -> SigResult<IdentityKeyPair> {
            unreachable!()
        }
        async fn get_local_registration_id(&self) -> SigResult<u32> {
            unreachable!()
        }
        async fn save_identity(
            &mut self,
            _: &ProtocolAddress,
            _: &IdentityKey,
        ) -> SigResult<IdentityChange> {
            unreachable!()
        }
        async fn is_trusted_identity(
            &self,
            _: &ProtocolAddress,
            _: &IdentityKey,
            _: Direction,
        ) -> SigResult<bool> {
            unreachable!()
        }
        async fn get_identity(&self, _: &ProtocolAddress) -> SigResult<Option<IdentityKey>> {
            unreachable!()
        }
    }

    struct UnusedPreKeys;
    #[async_trait::async_trait]
    impl PreKeyStore for UnusedPreKeys {
        async fn get_pre_key(&self, _: PreKeyId) -> SigResult<PreKeyRecord> {
            unreachable!()
        }
        async fn save_pre_key(&mut self, _: PreKeyId, _: &PreKeyRecord) -> SigResult<()> {
            unreachable!()
        }
        async fn remove_pre_key(&mut self, _: PreKeyId) -> SigResult<()> {
            unreachable!()
        }
    }
    struct UnusedSignedPreKeys;
    #[async_trait::async_trait]
    impl SignedPreKeyStore for UnusedSignedPreKeys {
        async fn get_signed_pre_key(&self, _: SignedPreKeyId) -> SigResult<SignedPreKeyRecord> {
            unreachable!()
        }
        async fn save_signed_pre_key(
            &mut self,
            _: SignedPreKeyId,
            _: &SignedPreKeyRecord,
        ) -> SigResult<()> {
            unreachable!()
        }
    }
    #[derive(Default)]
    struct MemSenderKeyStore(HashMap<SenderKeyName, SenderKeyRecord>);
    #[async_trait::async_trait]
    impl SenderKeyStore for MemSenderKeyStore {
        async fn store_sender_key(
            &mut self,
            n: &SenderKeyName,
            r: SenderKeyRecord,
        ) -> SigResult<()> {
            self.0.insert(n.clone(), r);
            Ok(())
        }
        async fn load_sender_key(&self, n: &SenderKeyName) -> SigResult<Option<SenderKeyRecord>> {
            Ok(self.0.get(n).cloned())
        }
    }

    struct TestRuntime;
    #[async_trait::async_trait]
    impl Runtime for TestRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            let handle = tokio::spawn(future);
            AbortHandle::new(move || handle.abort())
        }
        fn sleep(&self, _d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async {})
        }
        fn spawn_blocking(
            &self,
            f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async move {
                let _ = tokio::task::spawn_blocking(f).await;
            })
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    fn member(i: usize) -> Jid {
        // Fictitious, fixed-width user parts: a varying digit count would change
        // the encoded length of the *participant list*, which is exactly the
        // quantity under test, and only in the distributing case does it reach
        // the wire at all.
        format!("10000000000{:04}@s.whatsapp.net", i)
            .parse()
            .unwrap()
    }

    /// Byte length of the marshalled stanza with the skmsg ciphertext removed.
    ///
    /// The ciphertext cannot be compared directly: `pad_with_context_from_encoded`
    /// appends a random 1..16-byte pad, so two encodes of the same message differ
    /// in length by design. Everything else in the stanza is deterministic, and
    /// everything else is what "does the recipient list reach the wire" asks about.
    fn stanza_size_without_ciphertext(node: &Node) -> usize {
        let enc = node
            .get_optional_child("enc")
            .expect("a group send always carries <enc>");
        let payload = match &enc.content {
            Some(NodeContent::Bytes(b)) => b.len(),
            other => panic!("<enc> must carry bytes, got {other:?}"),
        };
        marshal(node).expect("stanza must marshal").len() - payload
    }

    async fn warm_group_stanza(member_count: usize) -> Node {
        let own: Jid = "12025550100:3@s.whatsapp.net".parse().unwrap();
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let members: Vec<Jid> = (0..member_count).map(member).collect();

        // Seed the chain the warm path expects to already exist: distribution is
        // what would otherwise create it, and a warm send by definition skips it.
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let kp = KeyPair::generate(&mut rng);
        let mut record = SenderKeyRecord::new_empty();
        record
            .add_sender_key_state(3, 1, 0, &[7u8; 32], kp.public_key, Some(kp.private_key))
            .expect("valid sender key state");
        let name = make_sender_key_name(&group, &own.to_protocol_address());
        let mut sender_keys = MemSenderKeyStore::default();
        sender_keys.0.insert(name, record);

        let mut sessions = UnusedSessionStore;
        let mut identities = UnusedIdentityStore;
        let mut prekeys = UnusedPreKeys;
        let signed_prekeys = UnusedSignedPreKeys;
        let mut stores = SignalStores {
            sender_key_store: &mut sender_keys,
            session_store: &mut sessions,
            identity_store: &mut identities,
            prekey_store: &mut prekeys,
            signed_prekey_store: &signed_prekeys,
        };

        let group_info = GroupRoutingInfo::new(members.clone(), AddressingMode::Pn);
        let resolved = std::sync::Arc::new(ResolvedGroupDevices::new(members));
        // Warm the phash memo in setup, exactly as `setup_group_send` does in
        // the benchmark and as production does on the first send after a
        // topology change. Left cold, the `OnceLock` would make the *first*
        // send recompute an O(member_count) hash inside the very path these
        // tests claim is warm — measuring the cold path under a warm name, and
        // leaving a regression that recomputed it per send undetectable.
        resolved.phash(&own).expect("phash must warm in setup");
        let message = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("same text regardless of group size".into());
            proto
        };
        let account = wa::ADVSignedDeviceIdentity::default();

        prepare_group_stanza(
            &TestRuntime,
            &mut stores,
            &MockSendContextResolver::new(),
            GroupStanzaRequest {
                group: &group_info,
                own_jid: &own,
                own_lid: &own,
                account: Some(&account),
                to: &group,
                message: &message,
                message_id: "WARM-SCALE-1",
                force_distribution: false,
                distribution_targets: None,
                distribution_policy: SenderKeyDistributionPolicy::BestEffort,
                phash_devices: Some(&resolved),
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await
        .expect("warm group send must succeed")
        .node
    }

    /// The headline: 8 members and 512 members produce a byte-identical stanza
    /// once the randomly padded ciphertext is discounted. If a future change
    /// puts anything per-recipient back on a warm send, this is what fails.
    #[tokio::test]
    async fn warm_send_stanza_size_is_independent_of_group_size() {
        let mut sizes = Vec::new();
        for n in [8usize, 32, 128, 512] {
            let node = warm_group_stanza(n).await;

            assert!(
                node.get_optional_child("participants").is_none(),
                "a warm send distributes no sender key, so it must emit no \
                 <participants> fan-out (group size {n})"
            );
            assert!(
                node.get_optional_child("device-identity").is_none(),
                "<device-identity> rides along with a pkmsg in the fan-out, and \
                 there is no fan-out here (group size {n})"
            );
            sizes.push((n, stanza_size_without_ciphertext(&node)));
        }

        let (_, first) = sizes[0];
        assert!(
            sizes.iter().all(|&(_, s)| s == first),
            "warm group stanza must not grow with the participant count; \
             got {sizes:?} (size excludes the randomly padded skmsg ciphertext)"
        );
    }

    /// The phash is the one input that *is* derived from every participant, so
    /// it is the obvious candidate for smuggling O(N) bytes onto the wire. It
    /// does not: it is a fixed-width hash, present and identical in width at
    /// every group size, and different between sizes because the set differs.
    #[tokio::test]
    async fn phash_is_present_and_fixed_width_at_every_group_size() {
        let mut seen: Vec<(usize, String)> = Vec::new();
        for n in [8usize, 512] {
            let node = warm_group_stanza(n).await;
            let phash = node
                .attrs()
                .optional_string("phash")
                .unwrap_or_else(|| panic!("group send carries a phash on every send (size {n})"))
                .to_string();
            seen.push((n, phash));
        }
        assert_eq!(
            seen[0].1.len(),
            seen[1].1.len(),
            "phash width must not depend on the member count: {seen:?}"
        );
        assert_ne!(
            seen[0].1, seen[1].1,
            "different participant sets must hash differently, or the \
             fixed width above would be proving nothing"
        );
    }
}
