//! Wire-tag invariant tests for enums that derive `WireEnum`.
//!
//! The derive owns `Serialize`/`Deserialize`, which delegate to `as_str()` /
//! `TryFrom<&str>` — so the JSON representation MUST be exactly what the
//! `#[wire = "..."]` attribute declares. No PascalCase discriminator, no
//! serde `rename_all`, no hand-written impls.
//!
//! Cases cover unit-string mode (with and without `#[wire_fallback]`),
//! int mode (see `TempBanReason` / `ConnectFailureReason` serialization as
//! i32), and the sanity check on `EditAttribute` whose wire strings diverge
//! from variant names. Tagged mode is pinned here field-by-field, and covered
//! end-to-end inside `stanza::groups::tests`.

use serde_json::json;
use wacore::iq::usync::{
    UsyncAddressingMode, UsyncContactResult, UsyncDevicesResult, UsyncFeature, UsyncOutcome,
    UsyncProtocol, UsyncProtocolResult,
};
use wacore::stanza::business::BusinessNotificationType;
use wacore::stanza::devices::DeviceNotificationType;
use wacore::stanza::groups::{GroupNotificationAction, MembershipRequestMethod};
use wacore::types::call::{CallAction, CallActionTag, VideoState};
use wacore::types::events::{
    BusinessUpdateType, ConnectFailureReason, DecryptFailMode, DeviceListUpdateType, TempBanReason,
    UnavailableType,
};
use wacore::types::group_call::{
    CallLinkMedia, GroupCallEncRekey, GroupCallUpdate, ScreenShare, ScreenShareState, WaitingRoom,
};
use wacore::types::lid_pn::LearningSource;
use wacore::types::message::{AddressingMode, EditAttribute, MessageCategory};
use wacore_binary::builder::NodeBuilder;
use wacore_binary::jid::Jid;

mod tag_contract {
    #[derive(wacore::WireEnum)]
    #[wire(tag = "type")]
    enum Closed {
        #[wire = "known"]
        #[wire_alias = "legacy"]
        Known,
    }

    #[derive(wacore::WireEnum)]
    #[wire(tag = "type")]
    #[non_exhaustive]
    pub(crate) enum Open {
        #[wire = "known"]
        #[wire_alias = "legacy"]
        Known,
        #[wire_fallback]
        Unknown { tag: String },
    }

    #[test]
    fn tag_contract_does_not_change_wire_aliases_fallback_or_serde() {
        let closed = ClosedTag::try_from("legacy").unwrap();
        // Intentionally exhaustive: closed source enums keep closed tags.
        let canonical = match closed {
            ClosedTag::Known => "known",
        };
        assert_eq!(Closed::Known.wire_tag(), canonical);
        assert_eq!(Closed::Known.tag_name(), canonical);
        assert_eq!(serde_json::to_value(closed).unwrap(), "known");
        assert!(ClosedTag::try_from("future").is_err());
        assert_eq!(OpenTag::from("legacy"), OpenTag::Known);
        assert_eq!(Open::Known.wire_tag(), canonical);
        assert_eq!(Open::Known.tag_name(), canonical);

        let unknown = OpenTag::from("future");
        assert_eq!(unknown, OpenTag::Unknown("future".into()));
        assert_eq!(serde_json::to_value(&unknown).unwrap(), "future");
        assert_eq!(
            serde_json::from_str::<OpenTag>("\"future\"").unwrap(),
            unknown
        );
        let action = Open::Unknown {
            tag: "future".into(),
        };
        assert_eq!(action.wire_tag(), "future");
        assert_eq!(action.tag_name(), "future");
        assert_eq!(
            serde_json::to_value(action).unwrap(),
            serde_json::json!({"type": "future"})
        );
    }
}

#[test]
fn closed_wire_enum_reports_the_unknown_value() {
    let error = DeviceNotificationType::try_from("future").unwrap_err();
    assert_eq!(error.enum_name, "DeviceNotificationType");
    assert_eq!(error.value, "future");
    assert_eq!(error.to_string(), "unknown DeviceNotificationType: future");
}

fn assert_roundtrip<T>(values: &[T])
where
    T: serde::Serialize + for<'de> serde::Deserialize<'de> + PartialEq + std::fmt::Debug + Clone,
{
    for v in values {
        let json = serde_json::to_value(v).expect("serialize");
        let back: T = serde_json::from_value(json.clone()).expect("deserialize");
        assert_eq!(&back, v, "round-trip mismatch for JSON {json}");
    }
}

#[test]
fn call_actions_keep_exact_wire_tags_and_string_discriminators() {
    let creator = Jid::new("111111111111111", wacore_binary::jid::Server::Lid);
    let id = "TEST-CALL-ID".to_owned();
    let actions = [
        (
            CallAction::Offer {
                call_id: id.clone(),
                call_creator: creator.clone(),
                caller_pn: None,
                caller_country_code: None,
                device_class: None,
                joinable: false,
                is_video: false,
                audio: vec![],
                group_jid: None,
            },
            "offer",
            CallActionTag::Offer,
        ),
        (
            CallAction::OfferNotice {
                call_id: id.clone(),
                call_creator: creator.clone(),
                is_video: false,
                is_group: true,
            },
            "offer_notice",
            CallActionTag::OfferNotice,
        ),
        (
            CallAction::PreAccept {
                call_id: id.clone(),
                call_creator: creator.clone(),
                audio: vec![],
            },
            "preaccept",
            CallActionTag::PreAccept,
        ),
        (
            CallAction::Accept {
                call_id: id.clone(),
                call_creator: creator.clone(),
                audio: vec![],
            },
            "accept",
            CallActionTag::Accept,
        ),
        (
            CallAction::Reject {
                call_id: id.clone(),
                call_creator: creator.clone(),
                reason: None,
            },
            "reject",
            CallActionTag::Reject,
        ),
        (
            CallAction::Terminate {
                call_id: id.clone(),
                call_creator: creator.clone(),
                reason: None,
                duration: None,
                audio_duration: None,
            },
            "terminate",
            CallActionTag::Terminate,
        ),
        (
            CallAction::Transport {
                call_id: id.clone(),
                call_creator: creator.clone(),
                p2p_cand_round: None,
                transport_message_type: None,
            },
            "transport",
            CallActionTag::Transport,
        ),
        (
            CallAction::RelayLatency {
                call_id: id.clone(),
                call_creator: creator.clone(),
            },
            "relaylatency",
            CallActionTag::RelayLatency,
        ),
        (
            CallAction::VideoState {
                call_id: id.clone(),
                call_creator: creator.clone(),
                state: VideoState::Stopped,
                orientation: None,
                dec: None,
            },
            "video",
            CallActionTag::VideoState,
        ),
        (
            CallAction::GroupUpdate {
                update: Box::new(
                    GroupCallUpdate::builder()
                        .call_id(id.clone())
                        .call_creator(creator.clone())
                        .transaction_id(1)
                        .media("audio".to_owned())
                        .connected_limit(8)
                        .joinable(true)
                        .av_upgradable(false)
                        .rekey_requested(false)
                        .participants(vec![])
                        .build(),
                ),
            },
            "group_update",
            CallActionTag::GroupUpdate,
        ),
        (
            CallAction::EncRekey {
                rekey: Box::new(
                    GroupCallEncRekey::builder()
                        .call_id(id.clone())
                        .call_creator(creator.clone())
                        .transaction_id(1)
                        .key_generation(2)
                        .encryption_type("pkmsg".to_owned())
                        .encryption_version(2)
                        .ciphertext(vec![1, 2])
                        .build(),
                ),
            },
            "enc_rekey",
            CallActionTag::EncRekey,
        ),
        (
            CallAction::WaitingRoomUpdate {
                room: Box::new(
                    WaitingRoom::builder()
                        .call_id(id.clone())
                        .call_creator(creator.clone())
                        .link_token("TEST-TOKEN".to_owned())
                        .media(CallLinkMedia::Audio)
                        .enabled(true)
                        .is_admin(false)
                        .users(vec![])
                        .build(),
                ),
            },
            "waiting_room_update",
            CallActionTag::WaitingRoomUpdate,
        ),
        (
            CallAction::RaiseHand {
                call_id: id.clone(),
                call_creator: creator.clone(),
                raised: true,
            },
            "user_action",
            CallActionTag::RaiseHand,
        ),
        (
            CallAction::ScreenShare {
                call_id: id,
                call_creator: creator,
                screen_share: ScreenShare::new(ScreenShareState::Started, Some(7)),
            },
            "screen_share",
            CallActionTag::ScreenShare,
        ),
    ];
    for (action, wire, tag) in actions {
        assert_eq!(action.wire_tag(), wire);
        assert_eq!(tag.as_str(), wire);
        assert_eq!(CallActionTag::try_from(wire).unwrap(), tag);
        assert_eq!(serde_json::to_value(&action).unwrap()["type"], wire);
    }
    assert!(CallActionTag::try_from("PreAccept").is_err());
    assert!(CallActionTag::try_from("future_call_action").is_err());
}

/// `serde_json` discards the field count handed to `serialize_struct`, so a
/// wrong count survives every JSON assertion in this file and only surfaces in
/// a length-prefixed format. This serializer checks the count instead of the
/// bytes.
mod field_count {
    use serde::ser::{Impossible, Serialize, SerializeStruct, Serializer};
    use std::fmt;

    #[derive(Debug, PartialEq, Eq)]
    pub struct Error(pub String);

    impl fmt::Display for Error {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for Error {}

    impl serde::ser::Error for Error {
        fn custom<T: fmt::Display>(message: T) -> Self {
            Self(message.to_string())
        }
    }

    pub struct Counter {
        declared: usize,
        written: usize,
    }

    impl SerializeStruct for Counter {
        type Ok = ();
        type Error = Error;

        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _key: &'static str,
            _value: &T,
        ) -> Result<(), Error> {
            self.written += 1;
            Ok(())
        }

        fn end(self) -> Result<(), Error> {
            if self.declared == self.written {
                Ok(())
            } else {
                Err(Error(format!(
                    "declared {} fields, wrote {}",
                    self.declared, self.written
                )))
            }
        }
    }

    pub struct CheckFieldCount;

    macro_rules! reject {
        ($($method:ident($($arg:ty),*);)*) => {
            $(fn $method(self $(, _: $arg)*) -> Result<(), Error> {
                Err(Error(concat!(stringify!($method), " is not a tagged struct").into()))
            })*
        };
    }

    impl Serializer for CheckFieldCount {
        type Ok = ();
        type Error = Error;
        type SerializeSeq = Impossible<(), Error>;
        type SerializeTuple = Impossible<(), Error>;
        type SerializeTupleStruct = Impossible<(), Error>;
        type SerializeTupleVariant = Impossible<(), Error>;
        type SerializeMap = Impossible<(), Error>;
        type SerializeStruct = Counter;
        type SerializeStructVariant = Impossible<(), Error>;

        fn serialize_struct(self, _name: &'static str, len: usize) -> Result<Counter, Error> {
            Ok(Counter {
                declared: len,
                written: 0,
            })
        }

        reject! {
            serialize_bool(bool);
            serialize_i8(i8);
            serialize_i16(i16);
            serialize_i32(i32);
            serialize_i64(i64);
            serialize_u8(u8);
            serialize_u16(u16);
            serialize_u32(u32);
            serialize_u64(u64);
            serialize_f32(f32);
            serialize_f64(f64);
            serialize_char(char);
            serialize_str(&str);
            serialize_bytes(&[u8]);
            serialize_none();
            serialize_unit();
            serialize_unit_struct(&'static str);
            serialize_unit_variant(&'static str, u32, &'static str);
        }

        fn serialize_some<T: ?Sized + Serialize>(self, _value: &T) -> Result<(), Error> {
            Err(Error("some is not a tagged struct".into()))
        }

        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _name: &'static str,
            _value: &T,
        ) -> Result<(), Error> {
            Err(Error("newtype struct is not a tagged struct".into()))
        }

        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _name: &'static str,
            _index: u32,
            _variant: &'static str,
            _value: &T,
        ) -> Result<(), Error> {
            Err(Error("newtype variant is not a tagged struct".into()))
        }

        fn serialize_seq(self, _len: Option<usize>) -> Result<Self::SerializeSeq, Error> {
            Err(Error("seq is not a tagged struct".into()))
        }

        fn serialize_tuple(self, _len: usize) -> Result<Self::SerializeTuple, Error> {
            Err(Error("tuple is not a tagged struct".into()))
        }

        fn serialize_tuple_struct(
            self,
            _name: &'static str,
            _len: usize,
        ) -> Result<Self::SerializeTupleStruct, Error> {
            Err(Error("tuple struct is not a tagged struct".into()))
        }

        fn serialize_tuple_variant(
            self,
            _name: &'static str,
            _index: u32,
            _variant: &'static str,
            _len: usize,
        ) -> Result<Self::SerializeTupleVariant, Error> {
            Err(Error("tuple variant is not a tagged struct".into()))
        }

        fn serialize_map(self, _len: Option<usize>) -> Result<Self::SerializeMap, Error> {
            Err(Error("map is not a tagged struct".into()))
        }

        fn serialize_struct_variant(
            self,
            _name: &'static str,
            _index: u32,
            _variant: &'static str,
            _len: usize,
        ) -> Result<Self::SerializeStructVariant, Error> {
            Err(Error("struct variant is not a tagged struct".into()))
        }
    }
}

#[test]
fn device_notification_type_uses_wire_strings() {
    for (value, expected) in [
        (DeviceNotificationType::Add, "add"),
        (DeviceNotificationType::Remove, "remove"),
        (DeviceNotificationType::Update, "update"),
    ] {
        assert_eq!(serde_json::to_value(value).unwrap(), expected);
    }
    assert_roundtrip(&[
        DeviceNotificationType::Add,
        DeviceNotificationType::Remove,
        DeviceNotificationType::Update,
    ]);
}

#[test]
fn device_list_update_type_uses_wire_strings() {
    for (value, expected) in [
        (DeviceListUpdateType::Add, "add"),
        (DeviceListUpdateType::Remove, "remove"),
        (DeviceListUpdateType::Update, "update"),
    ] {
        assert_eq!(serde_json::to_value(value).unwrap(), expected);
    }
}

#[test]
fn business_notification_type_uses_wire_strings() {
    let expected = [
        (BusinessNotificationType::RemoveJid, "remove_jid"),
        (BusinessNotificationType::RemoveHash, "remove_hash"),
        (
            BusinessNotificationType::VerifiedNameJid,
            "verified_name_jid",
        ),
        (
            BusinessNotificationType::VerifiedNameHash,
            "verified_name_hash",
        ),
        (BusinessNotificationType::Profile, "profile"),
        (BusinessNotificationType::ProfileHash, "profile_hash"),
        (BusinessNotificationType::Product, "product"),
        (BusinessNotificationType::Collection, "collection"),
        (BusinessNotificationType::Subscriptions, "subscriptions"),
        (BusinessNotificationType::Unknown, "unknown"),
    ];
    for (value, expected) in expected {
        assert_eq!(serde_json::to_value(value).unwrap(), expected);
    }
}

#[test]
fn business_update_type_is_snake_case() {
    assert_eq!(
        serde_json::to_value(BusinessUpdateType::RemovedAsBusiness).unwrap(),
        "removed_as_business"
    );
    assert_eq!(
        serde_json::to_value(BusinessUpdateType::VerifiedNameChanged).unwrap(),
        "verified_name_changed"
    );
    assert_eq!(
        serde_json::to_value(BusinessUpdateType::Unknown).unwrap(),
        "unknown"
    );
}

#[test]
fn decrypt_fail_mode_is_lowercase() {
    assert_eq!(serde_json::to_value(DecryptFailMode::Show).unwrap(), "show");
    assert_eq!(serde_json::to_value(DecryptFailMode::Hide).unwrap(), "hide");
}

#[test]
fn unavailable_type_is_snake_case() {
    assert_eq!(
        serde_json::to_value(UnavailableType::Unknown).unwrap(),
        "unknown"
    );
    assert_eq!(
        serde_json::to_value(UnavailableType::ViewOnce).unwrap(),
        "view_once"
    );
}

#[test]
fn addressing_mode_matches_wire() {
    assert_eq!(serde_json::to_value(AddressingMode::Pn).unwrap(), "pn");
    assert_eq!(serde_json::to_value(AddressingMode::Lid).unwrap(), "lid");
    assert_roundtrip(&[AddressingMode::Pn, AddressingMode::Lid]);
}

#[test]
fn learning_source_matches_wire() {
    assert_eq!(
        serde_json::to_value(LearningSource::Usync).unwrap(),
        "usync"
    );
    assert_eq!(
        serde_json::to_value(LearningSource::BlocklistActive).unwrap(),
        "blocklist_active"
    );
    assert_eq!(
        serde_json::to_value(LearningSource::DeviceNotification).unwrap(),
        "device_notification"
    );
}

#[test]
fn edit_attribute_uses_wire_strings_not_variant_names() {
    // Regression: variants like `MessageEdit` used to serialize as
    // `"MessageEdit"` because the enum derived `Serialize` without
    // `rename_all`, even though its wire string was `"1"`.
    assert_eq!(
        serde_json::to_value(EditAttribute::MessageEdit).unwrap(),
        "1"
    );
    assert_eq!(
        serde_json::to_value(EditAttribute::SenderRevoke).unwrap(),
        "7"
    );
    assert_eq!(serde_json::to_value(EditAttribute::Empty).unwrap(), "");
}

#[test]
fn message_category_fallback_serializes_literal() {
    assert_eq!(serde_json::to_value(MessageCategory::Peer).unwrap(), "peer");
    assert_eq!(serde_json::to_value(MessageCategory::Empty).unwrap(), "");
    assert_eq!(
        serde_json::to_value(MessageCategory::Other("custom".into())).unwrap(),
        "custom"
    );
}

#[test]
fn temp_ban_reason_serializes_as_int_and_roundtrips() {
    for (value, expected) in [
        (TempBanReason::SentToTooManyPeople, 101),
        (TempBanReason::BlockedByUsers, 102),
        (TempBanReason::CreatedTooManyGroups, 103),
        (TempBanReason::SentTooManySameMessage, 104),
        (TempBanReason::BroadcastList, 106),
        (TempBanReason::Unknown(999), 999),
    ] {
        let json = serde_json::to_value(&value).unwrap();
        assert_eq!(json, expected);
        let back: TempBanReason = serde_json::from_value(json).unwrap();
        assert_eq!(back, value);
    }
}

/// Tagged variants serialize through the struct path, so the constant field
/// names stay constant. These pin the exact JSON so a serializer swap or a
/// derive refactor cannot silently reshape the payload.
#[test]
fn group_notification_action_serializes_every_field_present() {
    assert_eq!(
        serde_json::to_value(
            GroupNotificationAction::subject()
                .subject("Team".into())
                .subject_owner("271060335329480@lid".parse::<Jid>().unwrap())
                .subject_owner_pn("12025550111@s.whatsapp.net".parse::<Jid>().unwrap())
                .subject_owner_username("team-admin".into())
                .subject_time(1_704_067_200)
                .build()
        )
        .unwrap(),
        json!({
            "type": "subject",
            "subject": "Team",
            "subject_owner": {
                "user": "271060335329480",
                "server": "lid",
                "agent": 0,
                "device": 0,
                "integrator": 0,
            },
            "subject_owner_pn": {
                "user": "12025550111",
                "server": "s.whatsapp.net",
                "agent": 0,
                "device": 0,
                "integrator": 0,
            },
            "subject_owner_username": "team-admin",
            "subject_time": 1_704_067_200,
        })
    );

    assert_eq!(
        serde_json::to_value(
            GroupNotificationAction::ephemeral()
                .expiration(86_400)
                .trigger(2)
                .build()
        )
        .unwrap(),
        json!({ "type": "ephemeral", "expiration": 86_400, "trigger": 2 })
    );

    assert_eq!(
        serde_json::to_value(
            GroupNotificationAction::created_membership_requests()
                .request_method(MembershipRequestMethod::NonAdminAdd)
                .parent_group_jid("555000222@g.us".parse::<Jid>().unwrap())
                .requests(vec![])
                .build()
        )
        .unwrap(),
        json!({
            "type": "created_membership_requests",
            "request_method": "non_admin_add",
            "parent_group_jid": {
                "user": "555000222",
                "server": "g.us",
                "agent": 0,
                "device": 0,
                "integrator": 0,
            },
            "requests": [],
        })
    );
}

#[test]
fn group_notification_action_omits_none_fields() {
    assert_eq!(
        serde_json::to_value(
            GroupNotificationAction::subject()
                .subject("Team".into())
                .build()
        )
        .unwrap(),
        json!({ "type": "subject", "subject": "Team" })
    );

    // Every field optional: only the discriminator survives.
    assert_eq!(
        serde_json::to_value(GroupNotificationAction::locked().build()).unwrap(),
        json!({ "type": "locked" })
    );
    assert_eq!(
        serde_json::to_value(
            GroupNotificationAction::locked()
                .threshold("admin".into())
                .build()
        )
        .unwrap(),
        json!({ "type": "locked", "threshold": "admin" })
    );

    assert_eq!(
        serde_json::to_value(GroupNotificationAction::ephemeral().expiration(0).build()).unwrap(),
        json!({ "type": "ephemeral", "expiration": 0 })
    );
}

#[test]
fn group_notification_action_skips_unit_and_skipped_fields() {
    assert_eq!(
        serde_json::to_value(GroupNotificationAction::Unlocked).unwrap(),
        json!({ "type": "unlocked" })
    );

    let raw = NodeBuilder::new("link").attr("link_type", "sub").build();
    assert_eq!(
        serde_json::to_value(
            GroupNotificationAction::link()
                .link_type("sub".into())
                .raw(raw.clone())
                .build()
        )
        .unwrap(),
        json!({ "type": "link", "link_type": "sub" })
    );
    assert_eq!(
        serde_json::to_value(
            GroupNotificationAction::unlink()
                .unlink_type("sub".into())
                .raw(raw)
                .build()
        )
        .unwrap(),
        json!({ "type": "unlink", "unlink_type": "sub" })
    );

    // Fallback: the captured tag IS the discriminator, never an extra field.
    assert_eq!(
        serde_json::to_value(
            GroupNotificationAction::unknown()
                .tag("future_tag".into())
                .build()
        )
        .unwrap(),
        json!({ "type": "future_tag" })
    );
}

#[test]
fn group_notification_action_declares_exact_field_count() {
    use serde::Serialize;

    let raw = NodeBuilder::new("link").attr("link_type", "sub").build();
    let samples = vec![
        // Mixed constant + optional, both present and absent.
        GroupNotificationAction::subject()
            .subject("Team".into())
            .subject_owner("271060335329480@lid".parse::<Jid>().unwrap())
            .subject_owner_pn("12025550111@s.whatsapp.net".parse::<Jid>().unwrap())
            .subject_owner_username("team-admin".into())
            .subject_time(1_704_067_200)
            .build(),
        GroupNotificationAction::subject()
            .subject("Team".into())
            .subject_time(1_704_067_200)
            .build(),
        GroupNotificationAction::subject()
            .subject("Team".into())
            .build(),
        // Only-optional, only-skipped, unit and fallback variants.
        GroupNotificationAction::locked()
            .threshold("admin".into())
            .build(),
        GroupNotificationAction::locked().build(),
        GroupNotificationAction::create().raw(raw.clone()).build(),
        GroupNotificationAction::unlink()
            .unlink_type("sub".into())
            .raw(raw)
            .build(),
        GroupNotificationAction::Unlocked,
        GroupNotificationAction::unknown()
            .tag("future_tag".into())
            .build(),
    ];

    for action in &samples {
        action
            .serialize(field_count::CheckFieldCount)
            .unwrap_or_else(|error| panic!("{action:?}: {error}"));
    }
}

#[test]
fn field_count_checker_rejects_a_wrong_count() {
    use serde::Serialize;
    use serde::ser::SerializeStruct;

    // Guards the guard: without this, a checker that accepted anything would
    // make the test above pass silently.
    struct OverCounted;

    impl Serialize for OverCounted {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut state = serializer.serialize_struct("OverCounted", 2)?;
            state.serialize_field("only", &1u8)?;
            state.end()
        }
    }

    let error = OverCounted
        .serialize(field_count::CheckFieldCount)
        .expect_err("a 2-field header with 1 field written must be rejected");
    assert_eq!(error.0, "declared 2 fields, wrote 1");
}

#[test]
fn usync_protocol_serializes_adjacently_and_roundtrips() {
    let contact = UsyncProtocol::Contact {
        addressing_mode: UsyncAddressingMode::Lid,
    };
    assert_eq!(
        serde_json::to_value(&contact).unwrap(),
        json!({ "type": "contact", "data": { "addressing_mode": "lid" } })
    );

    assert_eq!(
        serde_json::to_value(UsyncProtocol::Status).unwrap(),
        json!({ "type": "status" })
    );

    let features = UsyncProtocol::Features(vec![UsyncFeature::Document]);
    assert_eq!(
        serde_json::to_value(&features).unwrap(),
        json!({ "type": "feature", "data": ["document"] })
    );

    assert_roundtrip(&[contact, UsyncProtocol::Status, features]);
}

#[test]
fn usync_protocol_result_serializes_adjacently_and_roundtrips() {
    // `#[non_exhaustive]` payloads are built from the wire form they parse from.
    let full: UsyncContactResult =
        serde_json::from_value(json!({ "contact_type": "in", "username": "ada", "content": "1" }))
            .unwrap();
    let full = UsyncProtocolResult::Contact(UsyncOutcome::Value(full));
    assert_eq!(
        serde_json::to_value(&full).unwrap(),
        json!({
            "type": "contact",
            "data": {
                "type": "value",
                "data": { "contact_type": "in", "username": "ada", "content": "1" },
            },
        })
    );

    let sparse: UsyncContactResult =
        serde_json::from_value(json!({ "contact_type": "in" })).unwrap();
    let sparse = UsyncProtocolResult::Contact(UsyncOutcome::Value(sparse));
    assert_eq!(
        serde_json::to_value(&sparse).unwrap(),
        json!({
            "type": "contact",
            "data": { "type": "value", "data": { "contact_type": "in" } },
        })
    );

    let empty: UsyncDevicesResult = serde_json::from_value(json!({})).unwrap();
    let empty = UsyncProtocolResult::Devices(UsyncOutcome::Value(empty));
    assert_eq!(
        serde_json::to_value(&empty).unwrap(),
        json!({ "type": "devices", "data": { "type": "value", "data": {} } })
    );

    assert_roundtrip(&[full, sparse, empty]);
}

#[test]
fn connect_failure_reason_serializes_as_int_and_roundtrips() {
    for (value, expected) in [
        (ConnectFailureReason::Generic, 400),
        (ConnectFailureReason::LoggedOut, 401),
        (ConnectFailureReason::TempBanned, 402),
        (ConnectFailureReason::ServiceUnavailable, 503),
        (ConnectFailureReason::Unknown(999), 999),
    ] {
        let json = serde_json::to_value(value).unwrap();
        assert_eq!(json, expected);
        let back: ConnectFailureReason = serde_json::from_value(json).unwrap();
        assert_eq!(back, value);
    }
}

#[test]
fn derived_protocol_node_reports_typed_parse_failures() {
    use wacore::protocol::{ProtocolNode, ProtocolNodeError};

    #[derive(Debug, wacore::ProtocolNode)]
    #[protocol(tag = "fixture")]
    struct Fixture {
        #[attr(name = "id", u32)]
        id: u32,
        #[attr(name = "kind", string_enum)]
        kind: DeviceNotificationType,
    }

    let wrong = NodeBuilder::new("other").build();
    assert!(matches!(
        Fixture::try_from_node_ref(&wrong.as_node_ref()),
        Err(ProtocolNodeError::UnexpectedTag {
            expected: "fixture",
            ..
        })
    ));
    let missing = NodeBuilder::new("fixture").build();
    assert!(matches!(
        Fixture::try_from_node_ref(&missing.as_node_ref()),
        Err(ProtocolNodeError::MissingAttribute { name: "id" })
    ));
    let overflow = NodeBuilder::new("fixture").attr("id", "4294967296").build();
    assert!(matches!(
        Fixture::try_from_node_ref(&overflow.as_node_ref()),
        Err(ProtocolNodeError::AttributeOverflow {
            name: "id",
            value: 4_294_967_296,
            maximum: 4_294_967_295,
        })
    ));
    let unknown = NodeBuilder::new("fixture")
        .attr("id", "1")
        .attr("kind", "future")
        .build();
    assert!(matches!(
        Fixture::try_from_node_ref(&unknown.as_node_ref()),
        Err(ProtocolNodeError::UnknownWireValue(error)) if error.value == "future"
    ));
}

#[test]
fn derived_protocol_node_children_and_custom_errors() {
    use wacore::protocol::{ProtocolNode, ProtocolNodeError, ProtocolNodeErrorFactory};
    use wacore_binary::NodeContent;

    #[derive(Debug)]
    #[non_exhaustive]
    enum CustomError {
        Missing {
            tag: &'static str,
            attribute: &'static str,
        },
        WrongTag {
            actual: String,
        },
        Node(ProtocolNodeError),
    }

    impl std::fmt::Display for CustomError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Missing { tag, attribute } => {
                    write!(f, "missing {attribute} on <{tag}>")
                }
                Self::WrongTag { actual } => write!(f, "wrong tag <{actual}>"),
                Self::Node(error) => write!(f, "{error}"),
            }
        }
    }

    impl std::error::Error for CustomError {}

    impl From<ProtocolNodeError> for CustomError {
        fn from(error: ProtocolNodeError) -> Self {
            Self::Node(error)
        }
    }

    impl ProtocolNodeErrorFactory for CustomError {
        fn from_node_error(tag: &'static str, error: ProtocolNodeError) -> Self {
            match error {
                ProtocolNodeError::MissingAttribute { name } => Self::Missing {
                    tag,
                    attribute: name,
                },
                ProtocolNodeError::UnexpectedTag { actual, .. } => Self::WrongTag { actual },
                other => Self::Node(other),
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, wacore::ProtocolNode)]
    #[protocol(tag = "leaf")]
    struct Leaf {
        #[attr(name = "id")]
        id: String,
    }

    #[derive(Debug, Clone, PartialEq, wacore::ProtocolNode)]
    #[protocol(tag = "item")]
    struct Item {
        #[attr(name = "id")]
        id: String,
    }

    #[derive(Debug, Clone, PartialEq, wacore::ProtocolNode)]
    #[protocol(tag = "root", error = "CustomError")]
    struct Root {
        #[attr(name = "name")]
        name: String,
        #[child(name = "leaf")]
        leaf: Option<Leaf>,
        #[child(name = "item")]
        leaves: Vec<Item>,
        #[child(name = "note", text)]
        note: Option<String>,
    }

    #[derive(Debug, PartialEq, wacore::ProtocolNode)]
    #[protocol(tag = "marker", error = "CustomError", empty_children)]
    struct Marker;

    let node = NodeBuilder::new("root")
        .attr("name", "r")
        .children([
            NodeBuilder::new("leaf").attr("id", "one").build(),
            NodeBuilder::new("item").attr("id", "two").build(),
            NodeBuilder::new("item").attr("id", "three").build(),
            NodeBuilder::new("note").string_content("hello").build(),
        ])
        .build();
    let root = Root::try_from_node(&node).expect("root parses");
    // OptionalSingle takes the first matching child; Many takes every match.
    assert_eq!(root.leaf.as_ref().map(|leaf| leaf.id.as_str()), Some("one"));
    assert_eq!(root.leaves.len(), 2);
    assert_eq!(root.note.as_deref(), Some("hello"));
    assert_eq!(root.clone().into_node(), node);

    let missing = NodeBuilder::new("root").build();
    assert!(matches!(
        Root::try_from_node_ref(&missing.as_node_ref()),
        Err(CustomError::Missing {
            tag: "root",
            attribute: "name"
        })
    ));

    let wrong_marker = NodeBuilder::new("other").build();
    assert!(matches!(
        Marker::try_from_node_ref(&wrong_marker.as_node_ref()),
        Err(CustomError::WrongTag { actual }) if actual == "other"
    ));
    assert_eq!(
        Marker.into_node().content,
        Some(NodeContent::Nodes(Vec::new()))
    );
}

#[test]
fn derived_protocol_node_validate_hook_and_numeric_defaults() {
    use wacore::protocol::{ProtocolNode, ProtocolNodeError};

    #[derive(Debug, PartialEq, wacore::ProtocolNode)]
    #[protocol(tag = "bounded", validate = "check_bounds")]
    struct Bounded {
        #[attr(name = "count", u64, default = "7")]
        count: u64,
        #[attr(name = "level", u32, default = "3")]
        level: u32,
    }

    impl Bounded {
        fn check_bounds(&self) -> Result<(), ProtocolNodeError> {
            if self.count > 10 {
                return Err(ProtocolNodeError::AttributeOverflow {
                    name: "count",
                    value: self.count,
                    maximum: 10,
                });
            }
            Ok(())
        }
    }

    // Missing and unparsable numeric attributes read the declared default.
    let missing = NodeBuilder::new("bounded").build();
    assert_eq!(
        Bounded::try_from_node(&missing).expect("defaults apply"),
        Bounded { count: 7, level: 3 }
    );
    let bad = NodeBuilder::new("bounded")
        .attr("count", "bogus")
        .attr("level", "bogus")
        .build();
    assert_eq!(
        Bounded::try_from_node(&bad).expect("defaults apply"),
        Bounded { count: 7, level: 3 }
    );
    assert_eq!(
        Bounded::default(),
        Bounded { count: 7, level: 3 },
        "the generated Default uses the same defaults"
    );

    // Present values win over the default, and validation runs after parsing.
    let present = NodeBuilder::new("bounded").attr("count", "10").build();
    assert_eq!(
        Bounded::try_from_node(&present).expect("in bounds"),
        Bounded {
            count: 10,
            level: 3
        }
    );
    let out_of_bounds = NodeBuilder::new("bounded").attr("count", "11").build();
    assert!(matches!(
        Bounded::try_from_node_ref(&out_of_bounds.as_node_ref()),
        Err(ProtocolNodeError::AttributeOverflow {
            name: "count",
            value: 11,
            maximum: 10,
        })
    ));

    // Validation is a parse rule. Building a node from a value the rule would
    // reject still works, so a caller can round-trip through the wire type.
    let built = Bounded {
        count: 11,
        level: 3,
    }
    .into_node();
    assert!(built.attrs.get("count").is_some_and(|v| v == "11"));

    #[derive(Debug, wacore::ProtocolNode)]
    #[protocol(tag = "sealed", validate = "check")]
    struct Sealed;

    impl Sealed {
        fn check(&self) -> Result<(), ProtocolNodeError> {
            Err(ProtocolNodeError::MissingAttribute { name: "sealed" })
        }
    }

    let sealed = NodeBuilder::new("sealed").build();
    assert!(matches!(
        Sealed::try_from_node_ref(&sealed.as_node_ref()),
        Err(ProtocolNodeError::MissingAttribute { name: "sealed" })
    ));
    assert_eq!(Sealed.into_node().tag.as_ref(), "sealed");
}
