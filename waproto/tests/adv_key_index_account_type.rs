//! Codec semantics for `ADVKeyIndexList.accountType` (field 5).
//!
//! WhatsApp Web's `decodeProtobuf` starts from the spec defaults
//! (`internalDefaults.accountType = E2EE`) and discards enum assignments
//! whose value fails the enum cast, so absent and unknown wire values
//! both surface as E2EE there. This codec instead keeps absent as
//! `None` and drops unknown values to `None`; callers that need the
//! Web-effective value must map `None` to E2EE explicitly. Pin both
//! halves so the conflation is a decision, not an accident.

use waproto::protobuf::{Enumeration, MessageView};
use waproto::whatsapp::{ADVEncryptionType, ADVKeyIndexList, ADVKeyIndexListView};

fn base(account_type: Option<ADVEncryptionType>) -> ADVKeyIndexList {
    let mut list = ADVKeyIndexList::default();
    list.raw_id = Some(7);
    list.timestamp = Some(42);
    list.current_index = Some(1);
    list.valid_indexes = vec![1];
    list.account_type = account_type;
    list
}

#[test]
fn absent_explicit_and_known_account_types_round_trip_distinctly() {
    for value in [
        None,
        Some(ADVEncryptionType::E2EE),
        Some(ADVEncryptionType::HOSTED),
        Some(ADVEncryptionType::NON_E2EE),
    ] {
        let bytes = waproto::codec::adv_key_index_list_to_vec(&base(value));
        let owned = waproto::codec::adv_key_index_list_decode(&bytes).unwrap();
        assert_eq!(owned.account_type, value, "owned decode for {value:?}");
        let view = ADVKeyIndexListView::decode_view(&bytes).unwrap();
        assert_eq!(view.account_type, value, "view decode for {value:?}");
        assert_eq!(
            waproto::codec::adv_key_index_list_to_vec(&owned),
            bytes,
            "re-encode for {value:?}"
        );
    }
    // Absent and explicit E2EE are different wire shapes.
    assert_ne!(
        waproto::codec::adv_key_index_list_to_vec(&base(None)),
        waproto::codec::adv_key_index_list_to_vec(&base(Some(ADVEncryptionType::E2EE)))
    );
}

#[test]
fn unknown_account_type_values_decode_to_none_and_reencode_without_the_field() {
    // Field 3 is currentIndex (tag 0x18) and value 1 keeps those bytes
    // identical in the re-encoded form below.
    let unknown_99 = [0x08, 7, 0x10, 42, 0x18, 1, 0x22, 1, 1, 0x28, 99];
    let owned = waproto::codec::adv_key_index_list_decode(&unknown_99).unwrap();
    assert_eq!(owned.account_type, None);
    assert_eq!(owned.raw_id, Some(7));
    assert_eq!(
        waproto::codec::adv_key_index_list_to_vec(&owned),
        unknown_99[..9]
    );

    let mut unknown_neg = vec![0x08, 7, 0x10, 42, 0x28];
    unknown_neg.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]);
    let owned_neg = waproto::codec::adv_key_index_list_decode(&unknown_neg).unwrap();
    assert_eq!(owned_neg.account_type, None);
    assert_eq!(
        ADVKeyIndexListView::decode_view(&unknown_neg)
            .unwrap()
            .account_type,
        None
    );

    assert_eq!(ADVEncryptionType::from_i32(99), None);
    assert_eq!(ADVEncryptionType::from_i32(-1), None);
    assert_eq!(ADVEncryptionType::HOSTED.to_i32(), 1);
    assert_eq!(ADVEncryptionType::NON_E2EE.to_i32(), 2);
}
