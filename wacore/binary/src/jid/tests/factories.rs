use super::*;

#[test]
fn test_jid_pn_factory() {
    let jid = Jid::pn("1234567890");
    assert_eq!(jid.user, "1234567890");
    assert_eq!(jid.server, DEFAULT_USER_SERVER);
    assert_eq!(jid.device, 0);
    assert!(jid.is_pn());
}

#[test]
fn test_jid_lid_factory() {
    let jid = Jid::lid("100000012345678");
    assert_eq!(jid.user, "100000012345678");
    assert_eq!(jid.server, HIDDEN_USER_SERVER);
    assert_eq!(jid.device, 0);
    assert!(jid.is_lid());
}

#[test]
fn test_jid_group_factory() {
    let jid = Jid::group("123456789-1234567890");
    assert_eq!(jid.user, "123456789-1234567890");
    assert_eq!(jid.server, GROUP_SERVER);
    assert!(jid.is_group());
}

#[test]
fn test_jid_pn_device_factory() {
    let jid = Jid::pn_device("1234567890", 5);
    assert_eq!(jid.user, "1234567890");
    assert_eq!(jid.server, DEFAULT_USER_SERVER);
    assert_eq!(jid.device, 5);
    assert!(jid.is_pn());
    assert!(jid.is_ad());
}

#[test]
fn test_jid_lid_device_factory() {
    let jid = Jid::lid_device("100000012345678", 33);
    assert_eq!(jid.user, "100000012345678");
    assert_eq!(jid.server, HIDDEN_USER_SERVER);
    assert_eq!(jid.device, 33);
    assert!(jid.is_lid());
    assert!(jid.is_ad());
}
