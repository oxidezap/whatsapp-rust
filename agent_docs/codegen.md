# Generated code and build choices

Run `cargo run -p whatspec-codegen -- --check` to verify committed output.
Regenerate all whatspec-derived files together with `cargo run -p whatspec-codegen`.
The pin and emitters live under `tools/whatspec-codegen`; inspect the current
manifest and emitter selection instead of copying catalog counts into guides.
Never hand-edit generated Rust, token dictionaries, protobufs or descriptors.

The private IQ pilots consume only SetSubject and AcceptGroupAdd requests and
ordered success payloads. The consumer emitter derives wire names, argument
bindings and unique-child gates from IR and rejects unsupported request shapes,
new success payloads or changed envelope guards. Public specs supply named,
borrowed inputs so an argument rename requires an adapter update, and map the
private outcomes. Keep legacy group/community result
extensions in the handwritten adapter.

Community creation consumes a separate named-subject, parent-only projection of
the whatspec Create contract. Wire tags, attributes, literals, child ordering
and presence argument bindings come from the IR. The adapter maps `closed` to
an optional unit value because upstream `optionalMerge` tests nullability,
including false as present. Ordinary group creation retains its existing builder.
Description configuration and public partial-success errors stay in the adapter.

Contextual IQ contracts use a separate immutable emitter/input projection pin in
`tools/whatspec-codegen/iq-contextual.lock.json`. This avoids repinning unrelated
catalogs while an IQ extraction change is under review. Refresh the selected
projection from that revision, update its full-source and projection digests,
and keep both tooling dependencies on the same revision. Verify against its
checkout with `--verify-iq-contextual PATH/TO/generated` during normal codegen.
The generator still regenerates every committed artifact together.

`IqSpec::uses_contextual_response` opts into the actual sent stanza after final
ID assignment. `handles_iq_errors` independently opts into protocol error nodes.
`Client::execute` keeps request IDs, destinations, target and child references
from the request, including direct-encoded bytes, and passes an immutable node.
Generated static `parse_sent_response` entry points let public adapters retain
their inputs and result/error APIs without reconstructing a generated request.
Legacy response-only parsers remain available; streaming contextual contracts
fail explicitly until a context-aware streaming interface exists. Timeout,
disconnect and cancellation handling remains in the runtime.

Selection is bounded to the modules listed in the contextual emitter. Admission
refuses unresolved request inputs and unsupported guards/outcomes; it is not a
claim that every recovered stanza or every field has independent qualification.
Request repetition and disjunctions stay outside this checked emitter until a
fallible builder can enforce them. No JavaScript runtime is linked into core.

Locally persisted protobuf fields belong in `LOCAL_FIELDS` in `waproto/codegen/retained.rs`;
retained whole messages belong in the proto emitter's `LOCAL_BLOCKS`. Unlisted
app-state schemas and stale props use their hand-written sibling files. Select
wire enums by the owning module, not just an identical variant set. IQ targets
are generated only where the namespace does not already imply the target.
Incoming wire tags include notification, server-request and stanza domains.
Focused `*-snapshot-retention.json` fixtures preserve removed public MEX and
WAM contracts. Historical WAM members stay outside current call-site evidence;
`retained-abprops.json` constants stay outside the current registries' `ALL`
slices. Reclaimed names or wire IDs stop generation for review.

Reclaimed Labyrinth declarations have incompatible field types, requiredness or
result wrappers. The proto emitter keeps the historical declarations and emits
the reviewed current family with a `Web` prefix, rewriting current references
together. `fixtures/reclaimed-proto.json` pins each original declaration's bytes;
review those contracts before changing the hashes. Identical independent inputs
can return to upstream ownership. Do not update `waproto/api.snapshot` to hide a
compatibility failure.

The reviewed wallpaper migration is the exceptional same-number, different-wire
case: `codegen/wallpaper.rs` retains historical string fields alongside the
upstream fixed32 ARGB fields. Its descriptor and generated-code guards require the reviewed
shape, and both owned and view decoders dispatch on number and wire type. Keep
the frozen API snapshot unchanged; do not generalize this exception to unrelated
field collisions.

`waproto` generates its model and codecs in `OUT_DIR` from the committed
descriptor. MLow and SQLite compile committed static codecs. The
`protobuf-codegen` binary in `whatspec-codegen` shares the WhatsApp generator
with `waproto` and generates the private codecs. Use `cargo xt proto-desc`,
`tables-desc` and `wire-desc` for descriptors and private codecs.
`cargo xt proto-codecs --check` checks the generated WhatsApp declarations and
wire identities against `waproto/generated-api.snapshot` and verifies the
private codecs without updating files. The snapshot combines inherent-member
signatures with their impl bounds and omits impl entries already represented by
associated items; the check still compares the full generated inventory.
Review any intentional
breaking change before regenerating that snapshot with
`cargo run --locked -p whatspec-codegen --bin protobuf-codegen -- waproto/src/whatsapp.desc crate::protobuf::generated::whatsapp crate::protobuf - --whatsapp --update-api`.
MLow and SQLite omit borrowed views and Serde because
their private callers do not use them. The `protobuf-reference` feature generates
the locked Buffa reference for integration tests. Buffa is a build and test
dependency for this feature and is not linked into the library. `cargo xt --help`
lists tooling.
Host tooling must not become a published runtime dependency. Task implementations
belong in Rust, not new Bash/Python scripts.

Feature changes must preserve core-only and no-default consumer graphs, native
MSRV and WASM. Keep Tokio/SQLite dependencies target-gated where required.
`signal` enables OS signal handling, not the Signal protocol.

`.cargo/config.toml` applies only to this checkout; downstream applications do
not inherit it. Do not make CPU-specific flags a library default. Compare linked
binaries under identical compiler/profile/allocator choices and verify portable
fallbacks. A deployment-specific `target-feature` recommendation belongs in the
consumer docs and requires a declared hardware floor. Changing profile overrides
must retain optimization on per-message crypto/protocol code and pass the linked
size gate. See `Cargo.toml` and `.github/workflows/binary-size.yml`.

App-state protobuf validation uses a separate reviewed pin in
`tools/whatspec-codegen/fixtures/appstate-validation/lock.json`. This keeps the
other domains on their existing commit while the new upstream format is reviewed.
Regenerate with `cargo run -p whatspec-codegen --bin appstate-validation`; add
`--check` to verify the vendored IR hashes and all three generated Rust files.
Update this pin and its immutable JSON inputs together, after the upstream PR.
The normal all-domain generator continues to own the existing action registry.

The generated boundary covers six protobuf methods and the decoded SET method.
The batch recipe preserves separate SET/REMOVE identities and exposes diagnostic
hooks for Patch/Snapshot/Local. Its conformance fixtures qualify the ordered
methods against the official Web snapshot; protobuf decoding is stubbed in that
oracle and native adapter tests exercise the real protobuf decoder separately.
`wacore::appstate_sync` validates wire protobufs before downloading or mutating
collection state. Crypto, persistence, recovery, and the existing processor's
post-decryption batch integration remain handwritten. The public batch/SET APIs
consume the original decrypted index string and binary payload; the existing
`Mutation` API does not retain those inputs and is preserved.

Runtime collection ingestion moves owned inputs through `prepare_patch_list` on
blocking workers. Query keys through the prepared list, then pass that token to
`process_prepared_patch_list` or `process_one_prepared_patch_list`; this preserves
validation across the key wait without repeating snapshot scans. Runtime CDN
prefetch also checks metadata before admitting jobs or reserving download budget.
Missing snapshot MAC/key guards retain `SnapshotMACMissing` as recovery context
while preserving the generated validation error for downcasting.

The borrowed `missing_key_ids_after_inline` compatibility probe validates original
metadata before inlining, so conflicting sources cannot disappear. It retains
synchronous validation/decoding; owned runtime callers use the prepared API above.

Group normalization consumes separately pinned whatspec envelope, LINK and UNLINK
contracts, with checked digests. The normal generator checks them against the
main IR pin and emits static Rust guards, ordered projections and decision tables.
These projections and their original-source captures retain their qualified
`2.3000.1052559453` version while upstream carries them forward byte for byte.
Their generated files retain that source stamp independently of the main catalog
version. A changed projection still stops regeneration for review.
Independent original-JS oracle fixtures qualify the handwritten owned CREATE and
other action parsers as well. Update fixtures, digests, revisions and oracles
together; regenerate and run the group conformance tests.

For the qualified 2.3000.1052559453 capture, ordinary unknown LINK/UNLINK types
produce a null result and ordered warning operations. The additive
`*_with_warnings` parser APIs accept a `GroupWarningSink`; the existing pure
parser entry points discard warnings. LINK returns before payload reads, while
UNLINK validates its payload before warning. The complete notification parser
omits null actions. Keep only current inputs used by the generator or tests.
Historical API behavior belongs in focused compatibility regressions; do not copy
complete previous snapshots into a versioned fixture directory. Immutable source
revisions and digests preserve provenance; task reports belong in the PR.

The normalization capture adapter stores all original cases with shared observed
outcomes. Run `cargo run -p web-oracle -- group PATH/TO/whatspec --check
tools/whatspec-codegen/fixtures/group_normalization_oracle.json` against the pinned
external checkout to reproduce it. The Rust adapter observes the unchanged upstream
harness through Node's local inspector; it injects no JavaScript. See
[the Web oracle guide](../tools/web-oracle/README.md) for all three Rust drivers.
The normal generator and tests remain offline-capable. The emitter verifies the
expanded oracle's canonical digest and emits a table with one shared test runner,
not one copy of the runner per case. Review any capture or digest change against
the preserved original bundles, and keep assertion coverage when sharing data.

Runtime adoption requires the nondefault `generated-group-notifications` feature
and a `GroupNotificationFactsProvider` installed on the client. The provider
supplies effective flags and country lookup; device identities come from the
cached device snapshot. Without a provider the existing adapter remains active.
Normalized parsers own typed data; the compatibility adapter preserves the public
event API. Cache, rotation, ACK and storage effects remain in their existing
handlers. The tests use explicit account/Wid/telemetry mocks, with no authenticated
session. Numeric values outside the supported safe-integer or legacy field range
are rejected explicitly. See the pinned whatspec conformance evidence for the
exact preserved bundle snapshot and source spans.

## Smaller local development builds

When disk space limits a local build, keep full debug info for workspace
members and only line tables for their external dependencies. Run this
from the workspace whose artifacts you want to reduce.

```sh
cargo build --locked --config 'profile.dev.package."*".debug="line-tables-only"'
```

Cargo's `"*"` override excludes workspace members. In a separate test app
it covers the SDK too. Backtraces keep file and line information, but a
debugger loses type and variable details in those dependencies. Omit the
override when stepping through them. Switching settings can leave both
builds in `target`, so use the same setting across local builds.

For comparisons, count the distinct files in Cargo's `compiler-artifact`
messages for each build (`--message-format=json`). Check the final executable
separately. Report cache hits and measure a no-op build and an app-only edit
separately from the first build.
