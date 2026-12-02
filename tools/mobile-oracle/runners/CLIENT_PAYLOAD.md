# Original Android ClientPayload codec

The Rust `client-payload` scenario runs the original APK's protobuf codec in
the isolated [Android ART runtime](ANDROID.md). Its configuration requires the
pinned APK path/hash, `client_payload_class` in JNI form and
`client_payload_dex`, the archive member containing that class. Review the
original class, `parseFrom(ByteBuffer)`, initializer and reachable dependencies
for each snapshot. Names and archive members are explicit selectors; the runner
does not discover or substitute them after drift.

The scenario parses four independently constructed synthetic messages through
the original `parseFrom` method and calls its original `toByteArray`. The corpus
covers absent fields, explicit zero/false fields, nonzero values, Unicode,
`sfixed32` session/connection fields and the three presence states of `paaLink`.
It also requires a truncated varint to throw. The driver links no Rust protocol
codec and records the input/output bytes and hashes, class selector and DEX hash.
Normal runner metadata records the Android image fingerprint and lack of stubs.

Compare the report with SDK mobile payloads using the opt-in test:

```console
MOBILE_PAYLOAD_PROBE_REPORT=/private/report.json MOBILE_PAYLOAD_EXPECTED_APK_SHA256=<reviewed-apk-hash> MOBILE_PAYLOAD_EXPECTED_DEX_SHA256=<reviewed-dex-hash> MOBILE_PAYLOAD_EXPECTED_FINGERPRINT=<reviewed-image-fingerprint> MOBILE_PAYLOAD_EXPECTED_CLASS=<reviewed-jni-class> cargo test --locked -p mobile-oracle --test client_payload_probe -- --ignored
```

Obtain the expected DEX hash independently from the locked APK and verify its
signature and manifest as described in the [evidence guide](../../../agent_docs/mobile_oracle.md).
Retain the runner, bootstrap, configuration, APK and image hashes privately.
An input/output report cannot authenticate its own capture process.

A pass qualifies field encoding for these synthetic messages. It does not run
the official login factory, select current installation defaults, execute the
application lifecycle, perform a handshake, register a number or establish
acceptance by a server. No account, SMS, attestation or application JNI runs.
