#![cfg(not(target_family = "wasm"))]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const INPUTS: [(&str, &str, &str); 5] = [
    ("wire.proto", r#"syntax = "proto3";"#, "do not match"),
    ("wire.desc", "test descriptor", "do not match"),
    (
        "wire.desc.sha256",
        "proto bf7901a1fd23ec4cee4e5e86db1e2586f5c6c623526319eb2ff68b74d15edad3\n\
         desc c4adc952c38851edf91caef3df9eb7defcb7324f7853501c74c409a8bb9f883f\n",
        "do not match",
    ),
    (
        "src/wire.rs",
        "pub struct Sample;",
        "stale generated protobuf code",
    ),
    (
        "src/wire.rs.sha256",
        "descriptor c4adc952c38851edf91caef3df9eb7defcb7324f7853501c74c409a8bb9f883f\n\
         rust 11f8c22cecb606ddd2245b04554a5859a9f3f8db2b2b032a4ecb19032a9e8259\n",
        "stale generated protobuf code",
    ),
];

#[test]
fn protobuf_freshness_tracks_all_inputs() {
    let scratch = Path::new(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(scratch).unwrap();
    let project = tempfile::tempdir_in(scratch).unwrap();
    let project = project.path();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"));
    fs::create_dir(project.join("src")).unwrap();
    fs::write(
        project.join("Cargo.toml"),
        format!(
            r#"[package]
name = "protobuf-freshness-fixture"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
wacore-derive = {{ path = {:?}, features = ["verify-protobuf"] }}
"#,
            source.to_str().unwrap()
        ),
    )
    .unwrap();
    if let Some(lock) = source
        .ancestors()
        .map(|dir| dir.join("Cargo.lock"))
        .find(|lock| lock.is_file())
    {
        fs::copy(lock, project.join("Cargo.lock")).unwrap();
    }
    fs::write(
        project.join("src/lib.rs"),
        r#"wacore_derive::verify_generated_protobuf!(
    "wire.proto", "wire.desc", "src/wire.rs", "regenerate-fixture",
);"#,
    )
    .unwrap();
    for (file, contents, _) in INPUTS {
        fs::write(project.join(file), contents).unwrap();
    }

    let check = || {
        Command::new("cargo")
            .current_dir(source)
            .args(["check", "--offline", "--manifest-path"])
            .arg(project.join("Cargo.toml"))
            .output()
            .unwrap()
    };

    assert_success(check());
    for (file, contents, expected_error) in INPUTS {
        let file_path = project.join(file);
        let mut changed = contents.as_bytes().to_vec();
        changed[0] ^= 1;
        fs::write(&file_path, changed).unwrap();
        let result = check();
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            !result.status.success() && error.contains(expected_error),
            "stale {file} was not rejected as expected: {error}"
        );
        fs::write(file_path, contents).unwrap();
        assert_success(check());
    }
}

fn assert_success(result: Output) {
    assert!(
        result.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}
