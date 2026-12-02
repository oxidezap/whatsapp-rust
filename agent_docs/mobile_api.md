# Mobile API development

Application setup and migration belong in the
[consumer guide](https://github.com/oxidezap/whatsapp-rust-docs/blob/main/guides/mobile-sessions.mdx).
Keep implementation constraints here and hosting invariants in
[mobile_primary.md](mobile_primary.md).

`mobile-core` enables `wacore/mobile` and instance clocks. Keep protocol decisions
in wacore without Tokio, sockets, HTTP, filesystem access, ambient entropy or time.
Native TCP is a separate `mobile-transport-native` adapter. See
[support.md](support.md) for maintained target profiles.

## Host configuration

Web and native companions preserve the primary phone. A registered mobile primary
hosts companions. Share ClientBuilder validation, pairing handlers, IQ execution,
Signal and persistence across these roles. QR login must not register a phone,
replace another role's credentials or load a mobile namespace as Web, including
when mobile support is disabled.
Mobile bot construction restores existing credentials without creating a default
row. Validate the stored role before applying startup metadata. Provisioning must
validate the complete static registration payload before committing supplied keys.

Native profiles bind explicit environment trust, endpoints, application metadata,
Noise prologue, key provider and installation IDs. Never infer a primary identity
policy, transport, media route or Web version. Code display metadata must be
validated before storage initialization. Runtime and persistence share one clock;
invalid or missing time is rejected before handshake bytes.

Retain strict ADV and certificate checks. The explicit account-signature-only
profile verifies the trusted account signature and rejects an invalid present
device signature. Legacy `IfPresent` permits absent expiry only; it cannot relax
present expiry, root, signature or static-key validation. Restore native
companions with both ADV signatures and their assigned nonzero device slot.

Pairing arms its bootstrap gate under the device lock before publishing the new
identity. Persist native credentials before `pair-device-sign`, retain the original
socket for replies and settle initiated saves before reconnecting. Cancellation
does not roll back an initiated save. Bootstrap intent survives a process restart;
completion may only checkpoint the same account publication and generation.

Media HTTP, registration HTTP and connection transport remain separate. Require
an explicit media profile for media operations and an explicit app-state policy
for primary sync. A fresh primary needs a supplied or validated stored app-state
key before connection. Media must not inherit Web User-Agent/Origin or invent a
mobile version.

`SnapshotCompatible` retains shared snapshot/bootstrap behavior.
`AuthoritativeZapo` uses namespace `3`, incremental sync and mutation upload from
a missing local collection, setting outgoing `deviceIndex` to zero after MAC
generation. It ignores server snapshots and rejects destructive rebuilds without
clearing the local baseline. Preserve shared post-send resync and durability;
neither profile adds ACK or local-commit guarantees. A primary cannot ask device
zero for its own state through a companion-only recovery request.

Pinned profile references are Zapo
`bceb268c846763a2cd0b494da830a54aacdc3818`,
`src/appstate/sync/WaAppStateSyncClient.ts`, methods
`buildCollectionSyncRequest`, `buildSyncIqNode` and `processCollectionRound`; Cobalt
`cb9fbf172507626948fbc3611d0a6fb00bb3a0f1`,
`sync/exchange/MutationRequestBuilder.java`; and whalibmob
`8f50db4c586534dc0af4d13b26bdd09ef42660c0`, `lib/Client.js`.
The historical Web guard reference is `WAWebSyncdRequestBuilderBuild` in
WhatsApp `2.3000.1052559453`, bundle
`4ab82076eb3225f2b47d11a8321e3b821057b8c2fff2944bb3262436ebb15da4`,
bytes `952672..961443`, from whatspec
`ae3880925bacd23863cc30ec480c9f82bfd869f1`. Its archive SHA-256 is
`2958d99a3d84141fa8479f1f991e06246e68c063ca8f618a8d5d361287387f62`;
all 676 locked bundles were verified. These are explicit profiles, not inferred
Android/iOS defaults or evidence of mobile service acceptance.

## Registration and imported accounts

Keep registration material, installation identifiers and environment/key bindings
stable across retries and restore. Only `request_code` requests an OTP.
Account checks, retry hints, transport failures and `await_external_code` must
not request one implicitly. Expose registered accounts only after identity and
workflow state are durable, and release the registration driver before another
writer takes ownership.

An explicit consent requirement remains pending across restart and blocks OTP
resubmission. The application reads it from the registration result or
`pending_consent()`. Its typed request accepts only the corresponding answer,
and the submission stays bound to that prompt and run. Publish `Registered`
only after a consent response confirms a canonical login and the account
identity is durable. Keep unsupported requirements visible for the host.
Never persist the user's consent answer.

Android APK `2.26.47.78` traces `dob` and `app_store_age` to a separate
`/v2/consent` request. The relevant call paths are `X/4of.A01` and `X/59N`
through `KotlinRegistrationBridge.A06` and the `X/MC9` route table. The
application supplies the user's birth date or data from its Android app store
integration. Parental and unrecognized requests need their own integration.
Keep the answer in the encrypted body. APK inspection and synthetic tests
establish the request shape, not service acceptance of a submitted answer.

The registered-account factory validates shared platform, version, OS, locale
and any supplied Android manufacturer. Registration model IDs and login marketing
names require explicit mapping. FDID-uppercase and independent host phone IDs are
different choices; retain independently supplied login metadata on restore.

## Attempts and cancellation

Generate a fresh ephemeral key for each XX attempt. Reserve the per-client
options-provider counter immediately before XX, so failed handshakes count and pre-dial failures
do not. Validate provider output with the same static option rules. Preserve
absent, false and true protobuf fields; static options add no session or reconnect
counters. Preserve `paa_link` presence too; codec compatibility does not establish
official login-factory defaults.

Bound the whole XX exchange, including writes, and reject oversized frame prefixes
before allocating their bodies. Retain uncertain registration exchanges and saves;
replacement requests must wait for recovery. A restart cannot recover a lost HTTP
response and must not resend it automatically.

## Companion hosting

Use the contracts in [mobile_primary.md](mobile_primary.md). Keep mobile
provisioning behind the SQLite `mobile` feature, but role-binding reads and writes
available without it so feature-off builds still reject mobile state as Web.

## Checks

Use [mobile_testing.md](mobile_testing.md) for synthetic, host and target checks
and [mobile_oracle.md](mobile_oracle.md) for pinned APK tooling. Keep host tools
out of runtime dependencies. Primitive tests, codec oracles and synthetic
lifecycles do not establish authenticated acceptance by a production service.
