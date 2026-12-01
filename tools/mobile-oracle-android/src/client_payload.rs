use super::*;

fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 128 {
        out.push(value as u8 | 128);
        value >>= 7;
    }
    out.push(value as u8);
}

fn scalar(out: &mut Vec<u8>, field: u32, value: u64) {
    varint(out, u64::from(field) << 3);
    varint(out, value);
}

fn bytes(out: &mut Vec<u8>, field: u32, value: &[u8]) {
    varint(out, u64::from(field) << 3 | 2);
    varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

fn fixed(out: &mut Vec<u8>, field: u32, value: i32) {
    varint(out, u64::from(field) << 3 | 5);
    out.extend_from_slice(&value.to_le_bytes());
}

// Field numbers come from the reviewed original ClientPayload and UserAgent
// schemas. This writer deliberately does not link the codecs under test.
fn input(present: bool, values: bool, paa_link: Option<bool>) -> Vec<u8> {
    let mut agent = vec![8, 0];
    bytes(&mut agent, 2, &[8, 2, 16, 26, 24, 1, 32, 7]);
    for (field, value) in [
        (5, "15"),
        (6, "Synthetic"),
        (7, "Fixture"),
        (8, "fixture-build"),
        (9, "synthetic-installation"),
        (11, "en"),
        (12, "ZZ"),
    ] {
        bytes(&mut agent, field, value.as_bytes());
    }
    let mut out = Vec::new();
    scalar(&mut out, 1, 99_910_000_000);
    if present {
        scalar(&mut out, 3, 0);
    }
    bytes(&mut out, 5, &agent);
    if present {
        if values {
            bytes(&mut out, 7, "Synthetic Ω".as_bytes());
        }
        fixed(&mut out, 9, if values { i32::MAX } else { 0 });
        scalar(&mut out, 10, u64::from(values));
        scalar(&mut out, 12, u64::from(values));
        scalar(&mut out, 13, if values { 3 } else { 0 });
        scalar(&mut out, 16, if values { 3 } else { 0 });
        scalar(&mut out, 18, 0);
        scalar(&mut out, 20, 0);
        scalar(&mut out, 23, 0);
        scalar(&mut out, 24, if values { 7 } else { 0 });
        scalar(&mut out, 33, u64::from(values));
        scalar(&mut out, 36, if values { 2030 } else { 0 });
        scalar(&mut out, 37, if values { 256 } else { 0 });
        scalar(&mut out, 40, u64::from(values));
        scalar(&mut out, 41, 0);
        fixed(&mut out, 43, if values { 5 } else { 0 });
    }
    if let Some(value) = paa_link {
        scalar(&mut out, 44, u64::from(value));
    }
    out
}

pub(super) fn run(c: &mut Calls<'_, '_>, config: &Value, apk: &Path) -> Result<Value> {
    let class = required(config, "client_payload_class")?;
    ensure!(
        class.len() <= 128
            && !class.is_empty()
            && class
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_$".contains(&b)),
        "invalid ClientPayload selector"
    );
    let signature = format!("(Ljava/nio/ByteBuffer;)L{class};");
    let mut cases = Vec::new();
    for (id, present, values, paa_link) in [
        ("absent", false, false, None),
        ("explicit-defaults", true, false, Some(false)),
        ("explicit-values", true, true, Some(false)),
        ("paa-link-true", false, false, Some(true)),
    ] {
        let input = input(present, values, paa_link);
        let bytes = c.bytes(&input)?;
        let buffer = c
            .stat(
                "java/nio/ByteBuffer",
                "wrap",
                "([B)Ljava/nio/ByteBuffer;",
                &[JValue::Object(&bytes)],
            )?
            .l()?;
        let parsed = c
            .stat(class, "parseFrom", &signature, &[JValue::Object(&buffer)])?
            .l()?;
        let output = c.call(&parsed, "toByteArray", "()[B", &[])?.l()?;
        let output = c.output(output)?;
        cases.push(json!({"id":id, "input_hex":hex::encode(&input), "input_sha256":digest(&input), "output_hex":hex::encode(&output), "output_sha256":digest(&output)}));
    }
    let invalid = c.bytes(&[8, 128])?;
    let buffer = c
        .stat(
            "java/nio/ByteBuffer",
            "wrap",
            "([B)Ljava/nio/ByteBuffer;",
            &[JValue::Object(&invalid)],
        )?
        .l()?;
    ensure!(
        c.stat(class, "parseFrom", &signature, &[JValue::Object(&buffer)])
            .is_err(),
        "truncated varint accepted"
    );
    let malformed = c.exception()?;
    let member = required(config, "client_payload_dex")?;
    let mut zip = zip::ZipArchive::new(File::open(apk)?)?;
    let dex = zip.by_name(member)?;
    ensure!(dex.size() <= 64 * 1024 * 1024, "DEX size budget");
    let dex_sha256 = hash_reader(dex, 64 * 1024 * 1024)?;
    Ok(
        json!({"execution":"android_art_original_dex", "class_initialization":"original", "whatsapp_jni":"not_run", "client_payload_class":class, "dex_member":member, "dex_sha256":dex_sha256, "cases":cases, "truncated_varint":malformed}),
    )
}
