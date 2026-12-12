//! Generate the protobuf model from the committed descriptor.

use sha2::{Digest as _, Sha256};
use std::io::{self, Read as _};

#[cfg(test)]
#[path = "build_support/api_guard.rs"]
mod api_guard;
#[path = "codegen/descriptor.rs"]
mod descriptor;
#[path = "codegen/emit_owned.rs"]
#[allow(dead_code)]
mod emit_owned;
#[path = "codegen/features.rs"]
mod features;
#[path = "codegen/media_retry_schema.rs"]
mod media_retry_schema;
#[path = "codegen/names.rs"]
#[allow(dead_code)]
mod names;
#[path = "codegen/policy.rs"]
#[allow(dead_code)]
mod policy;
#[path = "codegen/project.rs"]
#[allow(dead_code)]
mod project;
#[path = "codegen/raw.rs"]
mod raw;
#[cfg(feature = "protobuf-reference")]
#[path = "build/reference.rs"]
#[allow(dead_code)]
mod reference;
#[path = "codegen/retained.rs"]
mod retained;
#[path = "codegen/schema.rs"]
#[allow(dead_code)]
mod schema;
#[path = "build_support/signal_storage.rs"]
mod signal_storage;
#[path = "codegen/wallpaper.rs"]
mod wallpaper;
#[path = "codegen/whatsapp.rs"]
mod whatsapp;

fn matches_hash(path: &str, expected: &str) -> io::Result<bool> {
    let mut input = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 16384];
    loop {
        let length = input.read(&mut buffer)?;
        if length == 0 {
            break;
        }
        digest.update(&buffer[..length]);
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let actual = digest.finalize();
    let (digits, remainder) = expected.as_bytes().as_chunks::<2>();
    Ok(remainder.is_empty()
        && digits.len() == actual.len()
        && actual.iter().zip(digits).all(|(&byte, &digits)| {
            digits == [HEX[usize::from(byte >> 4)], HEX[usize::from(byte & 15)]]
        }))
}

fn verify(manifest: &str, entries: &[(&str, &str)]) -> io::Result<()> {
    println!("cargo:rerun-if-changed={manifest}");
    let expected = std::fs::read_to_string(manifest)?;
    for &(kind, path) in entries {
        println!("cargo:rerun-if-changed={path}");
        let mut hashes = expected
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter_map(|(name, hash)| (name == kind).then_some(hash.trim()));
        let valid = match (hashes.next(), hashes.next()) {
            (Some(expected), None) => matches_hash(path, expected)?,
            _ => false,
        };
        if !valid {
            return Err(io::Error::other(format!(
                "{path} does not match {manifest}. Run `cargo xt proto-desc` to regenerate the descriptor."
            )));
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    verify(
        "src/whatsapp.desc.sha256",
        &[
            ("proto", "src/whatsapp.proto"),
            ("desc", "src/whatsapp.desc"),
        ],
    )?;
    println!("cargo:rerun-if-changed=build_support/signal_storage.rs");
    println!("cargo:rerun-if-changed=signal-storage.snapshot");
    let (descriptors, schema) = {
        let descriptor = std::fs::read("src/whatsapp.desc")?;
        whatsapp::prepare(&descriptor)?
    };
    let out = std::path::PathBuf::from(
        std::env::var_os("OUT_DIR").ok_or_else(|| io::Error::other("OUT_DIR is not set"))?,
    );
    let tags = retained::tags(&descriptors);
    drop(descriptors);
    let unoptimized = std::env::var("OPT_LEVEL").as_deref() == Ok("0");
    println!("cargo:rustc-check-cfg=cfg(waproto_unoptimized)");
    if unoptimized {
        println!("cargo:rustc-cfg=waproto_unoptimized");
    }
    raw::write_whatsapp(
        &schema,
        "crate::protobuf::generated::whatsapp",
        &out.join("generated-whatsapp.rs"),
        unoptimized,
    )?;
    std::fs::write(out.join("generated-tags.rs"), tags)?;
    #[cfg(feature = "protobuf-reference")]
    reference::generate_reference(unoptimized)?;
    Ok(())
}
