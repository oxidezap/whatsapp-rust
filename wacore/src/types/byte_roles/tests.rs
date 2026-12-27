use super::*;

#[test]
fn fixed_role_serde_matches_raw_array() {
    let key = AdvSecretKey::from_bytes([7; 32]);
    assert_eq!(
        serde_json::to_string(&key).expect("serialize"),
        serde_json::to_string(&[7u8; 32]).expect("serialize raw")
    );
    let legacy: AdvSecretKey =
        serde_json::from_str(&serde_json::to_string(&[7u8; 32]).expect("raw"))
            .expect("legacy array decodes");
    assert_eq!(legacy, key);

    let sig = SignedPreKeySignature::from_bytes([9; 64]);
    let legacy_json = format!("[{}]", ["9"; 64].join(","));
    assert_eq!(serde_json::to_string(&sig).expect("serialize"), legacy_json);
    let legacy: SignedPreKeySignature =
        serde_json::from_str(&legacy_json).expect("legacy 64-byte array decodes");
    assert_eq!(legacy, sig);
}

#[test]
fn vec_role_serde_matches_raw_vec() {
    let token = TcToken::from_vec(vec![1, 2, 3]);
    assert_eq!(
        serde_json::to_string(&token).expect("serialize"),
        serde_json::to_string(&vec![1u8, 2, 3]).expect("serialize raw")
    );
    let legacy: TcToken = serde_json::from_str("[1,2,3]").expect("legacy vec decodes");
    assert_eq!(legacy, token);
}

#[test]
fn secret_debug_is_redacted() {
    assert_eq!(
        format!("{:?}", AdvSecretKey::from_bytes([7; 32])),
        "AdvSecretKey([redacted])"
    );
    assert_eq!(
        format!("{:?}", TcToken::from_vec(vec![1, 2, 3])),
        "TcToken([redacted; 3 bytes])"
    );
}
