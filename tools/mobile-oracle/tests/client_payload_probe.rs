//! Opt-in comparison with the original ClientPayload codec in Android ART.
use sha2::{Digest as _, Sha256};
use std::{env, fs, io::Read};
use wacore::mobile::{
    MobileAppVersion, MobileDevice, MobileLoginOptions, MobileLoginProfile, MobilePlatform,
};
use waproto::whatsapp::client_payload as cp;

#[test]
#[ignore = "requires an original-DEX Android ART client-payload report with explicit pins"]
fn original_android_client_payload_preserves_mobile_field_presence() {
    let path = env::var("MOBILE_PAYLOAD_PROBE_REPORT").expect("MOBILE_PAYLOAD_PROBE_REPORT");
    let expected_dex =
        env::var("MOBILE_PAYLOAD_EXPECTED_DEX_SHA256").expect("MOBILE_PAYLOAD_EXPECTED_DEX_SHA256");
    let expected_apk =
        env::var("MOBILE_PAYLOAD_EXPECTED_APK_SHA256").expect("MOBILE_PAYLOAD_EXPECTED_APK_SHA256");
    let expected_image = env::var("MOBILE_PAYLOAD_EXPECTED_FINGERPRINT")
        .expect("MOBILE_PAYLOAD_EXPECTED_FINGERPRINT");
    let expected_class =
        env::var("MOBILE_PAYLOAD_EXPECTED_CLASS").expect("MOBILE_PAYLOAD_EXPECTED_CLASS");
    assert_eq!(expected_dex.len(), 64);
    assert_eq!(expected_apk.len(), 64);
    assert!(!expected_image.is_empty());
    assert!(!expected_class.is_empty());
    let mut bytes = Vec::new();
    fs::File::open(path)
        .unwrap()
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    assert!(bytes.len() <= 64 * 1024);
    let report: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["driver"], "rust_jni");
    assert_eq!(report["execution"], "android_art_original_dex");
    assert_eq!(report["class_initialization"], "original");
    assert_eq!(report["stubs"], serde_json::json!([]));
    assert_eq!(report["application_lifecycle"], "not_run");
    assert_eq!(report["registration"], "not_run");
    assert_eq!(report["dex_sha256"], expected_dex);
    assert_eq!(report["apk_sha256"], expected_apk);
    assert_eq!(report["build_fingerprint"], expected_image);
    assert_eq!(report["client_payload_class"], expected_class);
    assert_eq!(
        report["truncated_varint"],
        "com.google.protobuf.InvalidProtocolBufferException"
    );
    let profile = MobileLoginProfile::new(
        MobilePlatform::Android,
        MobileAppVersion::parse("2.26.1.7").unwrap(),
        MobileDevice::builder()
            .manufacturer("Synthetic".into())
            .device("Fixture".into())
            .os_version("15".into())
            .os_build_number("fixture-build".into())
            .phone_id("synthetic-installation".into())
            .locale_language("en".into())
            .locale_country("ZZ".into())
            .build(),
    )
    .unwrap();
    let cases = report["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 4);
    for (case, id, options) in [
        (&cases[0], "absent", MobileLoginOptions::default()),
        (
            &cases[1],
            "explicit-defaults",
            MobileLoginOptions::builder()
                .passive(false)
                .session_id(0)
                .short_connect(false)
                .connect_type(cp::ConnectType::CELLULAR_UNKNOWN)
                .connect_reason(cp::ConnectReason::PUSH)
                .connect_attempt_count(0)
                .device(0)
                .product(cp::Product::WHATSAPP)
                .oc(false)
                .login_counter(0)
                .pull(false)
                .year_class(0)
                .mem_class(0)
                .traffic_anonymization(cp::TrafficAnonymization::OFF)
                .lid_db_migrated(false)
                .connection_sequence_info(0)
                .paa_link(false)
                .build(),
        ),
        (
            &cases[2],
            "explicit-values",
            MobileLoginOptions::builder()
                .passive(false)
                .push_name("Synthetic Ω".into())
                .session_id(i32::MAX)
                .short_connect(true)
                .connect_type(cp::ConnectType::WIFI_UNKNOWN)
                .connect_reason(cp::ConnectReason::ERROR_RECONNECT)
                .connect_attempt_count(3)
                .device(0)
                .product(cp::Product::WHATSAPP)
                .oc(false)
                .login_counter(7)
                .pull(true)
                .year_class(2030)
                .mem_class(256)
                .traffic_anonymization(cp::TrafficAnonymization::STANDARD)
                .lid_db_migrated(false)
                .connection_sequence_info(5)
                .paa_link(false)
                .build(),
        ),
        (
            &cases[3],
            "paa-link-true",
            MobileLoginOptions::builder().paa_link(true).build(),
        ),
    ] {
        assert_eq!(case["id"], id);
        let encoded = profile.encode_payload(99_910_000_000, &options).unwrap();
        let expected = hex::encode(&encoded);
        let hash = hex::encode(Sha256::digest(&encoded));
        assert_eq!(case["input_hex"], expected);
        assert_eq!(case["input_sha256"], hash);
        assert_eq!(case["output_hex"], expected);
        assert_eq!(case["output_sha256"], hash);
    }
}
