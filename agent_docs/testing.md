# Verify a change

Use stable Rust 1.100.0, pinned in `rust-toolchain.toml`. The workflows and Rust
`cargo xt` tasks are the authoritative command definitions.

```sh
cargo fmt --all
cargo nextest run -p <touched-crate> --lib
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p <touched-crate> --doc
```

CI uses nextest's `ci` profile. Nextest does not run doctests; examples need the
separate rustdoc step. Feature-sensitive changes also need the relevant minimal
feature profile, MSRV and WASM checks. `cargo xt ci test-features PACKAGE` prints
the shareable native feature set. Keep external consumers outside the root
dev-dependency graph so feature unification cannot hide missing requirements.

For storage adapters, reuse the app-state/token helpers in `wacore/tests/support`
and their SQLite runners. Builder probes do not certify backend correctness;
add backend-specific cancellation and crash tests.

The published MSRV remains Rust 1.95. Miri retains `nightly-2026-06-16`
because its interpreter and sysroot are nightly-only. The isolated
`wacore/binary/fuzz` workspace also requires nightly for libFuzzer and sanitizer
instrumentation. Keep both safety checks; neither is replaced by native tests.
Normal builds and the Docker image use stable without `-Zshare-generics` or
`-Zbuild-std`. The image uses rustup's prebuilt musl standard library.

## Runtime and E2E tests

`tests/e2e/src/lib.rs` supplies `TestClient`. Start the digest-pinned mock server
specified in `.github/workflows/e2e.yml`, including `CHATSTATE_TTL_SECS=3`, then
run `cargo nextest run --profile e2e -p e2e-tests`. Each client uses an isolated
backend and `unique_push_name`; sharing an account must be explicit.

Wait for events or bounded state transitions, never fixed sleeps. A reconnect
returns before background teardown; use `wait_for_disconnected`, not a suppressed
`Disconnected` event. Disconnect every client and assert offline state if the
next step depends on it. Use narrow fault hooks to reproduce races deterministically.
Offline receive processing and commit drains share one permit in production;
fixtures must reproduce that exclusion before asserting hook deduplication.
Hooks remain at-least-once across failures and require consumer idempotence.

Native call fixtures are documented in `src/test_support.rs`. The bench-only
receive layout audit is `audit_receive_future_and_struct_layouts`; run it with
`--features bench-harness -- --ignored --nocapture`. Use `client_receive` and
`examples/receive_footprint.rs` for CPU and requested-heap measurements.
`benches/connected_idle.md` describes connected retention measurement.

## Checking hot paths

Start with the caller that pays the cost. Record the base commit and run the same
fixture on both revisions with the same toolchain, target, features, profile,
allocator settings and input sizes. Check that both runs finish the same work,
including delivered messages, recipient coverage and durable writes.

- **CPU.** Compare individual CodSpeed rows in the same instrument. Simulation
  excludes syscall time. For I/O or scheduling changes, alternate native runs on
  the same host and compare medians and spread. Run benchmarks separately from
  builds and other profilers. Use `appstate_prefetch` for native prefetch timing.
- **Allocations.** Check allocation count, total bytes allocated and peak live
  bytes per operation. Removing a box can enlarge the enclosing future on every
  call. Measure both the inner and outer futures and their first-poll allocations.
  Scope temporary buffers and contexts to their last use before an `.await`.
  Random padding can shift ciphertext buffers by a whole block per device.
  Repeat the run and compare allocation sizes at the same fan-out and wire length.
  Keep the download admission, retained-buffer and cancellation tests.
- **Retention.** A small per-chat or per-device cache can dominate a busy client.
  Measure after activity and again at idle with matching concurrency and cache
  occupancy. Use the [retention probe](#session-replay-and-connected-retention)
  and distinguish heap from [process memory](observability.md).
- **Binary size.** Check the [linked demo](#layout-and-binary-budgets) after
  changing generated code, generic helpers or inlining. Report both stripped
  bytes and `.text`. A smaller function can move code into its callers.

For shared code, include a workload that could pay for the optimization.
For example, pair sparse text with media, nested messages and packed lists in
`protobuf_benchmark`. Check the client impact in `client_dm_send` and
`client_group_send`. Measure warm sends separately from key redistribution.
If a case slows down repeatedly, isolate the cause before accepting the change.
Put the before/after numbers, units, commands and measurement limits in the PR.

## Layout and binary budgets

Exact size assertions protect representation contracts. Other layout tests use
upper bounds or compositional comparisons, with pointer-width gates where needed.
On failure, run the focused test, identify which field/compiler/dependency moved,
check the compositional property, and explain any changed bound beside the test.
Do not raise a limit merely to pass CI. Run feature-sensitive client layouts in
default, plugins/lifecycle and the native feature set printed by xtask. Run the
32-bit sender-key layout tests on a supported 32-bit target after changing them.

`.github/workflows/binary-size.yml` measures the linked default-feature demo,
not rlibs. Local measurement uses `cargo xt ci measure-binary-size --out-dir DIR`;
comparison uses `cargo xt ci binary-size-report --head DIR --base DIR --out-dir DIR`.
A PR targeting `main` requires a validated artifact for its exact base SHA.
For a stacked PR, the job measures the event's base commit before building the
head with that frozen base. Both paths validate the base SHA and compiler
recorded in the measurements and fail if the comparison is incomplete.
The gate reports stripped bytes, text, allocated sections and dependencies.
Explain accepted costs in the PR; use the existing label policy only for a
reviewed increase. A toolchain change needs a matching baseline dispatch on main.

For plugin cost, build `plugins/wam`'s `size_probe_without_wam` and
`size_probe_with_wam` in release with `CARGO_PROFILE_RELEASE_STRIP=false`
and the same lock, toolchain and flags. Keep
symbols in the original binaries, compare `.text` with `size`, then run
`strip --strip-all` on copies and compare their byte lengths. The first probe
already enables the host; the delta measures installing WAM. This comparison
supplements the shipping demo gate and does not measure runtime memory.

## Unsafe and capture-backed checks

Changes to `Yokeable`/`StableDeref` or zlib `set_len` require the Miri gate.
Locally use `cargo +nightly-2026-06-16 miri test -p wacore-binary --lib`; large fixtures need a small
Miri twin rather than removing coverage.

Use `cargo xt oracle conformance`, adding `--slow` for serialized signaling.
Restore exact captures with `cargo xt oracle fetch`; `wasm.lock.json` and
`mlow.lock.json` pin inputs/outputs. Run host execution in release. See
`tools/oracle-core/AGENTS.md` and its README for selectors, ABI and commands.
Missing captures may skip locally; a skip establishes no conformance.

JS IQ schemas, wasm signaling, MLOW bytes, media callbacks, packetization and
crypto round trips have different owners. A schema check is not execution of
all IQs. MediaWatch/compare-media infrastructure does not establish callback ABI
coverage, and ignored full-call scenarios do not prove end-to-end parity.
Provenance lives beside `wacore/src/voip/mlow/testdata` and the capture locks.

For binary debugging, use the parser and examples in `wacore/binary`. Use fictitious identities
in fixtures and retain hashes when deriving vectors from captured artifacts.

## Session replay and connected retention

Exercise lifecycle races through the core simulator with explicit events,
clock advancement and persistence completions. Exercise SDK clock wiring at
its receive, upload and cache entry points as well. The boundary guards reject
I/O in the extracted kernels and direct ambient SDK clock reads outside the
legacy and native adapter boundaries.

`cargo xt ci session-retention --help` describes the matched-executable probe.
Build the base and head with the same compiler, features and allocator settings
before running it. Its PR job uses three repeats for both storage backends and
activity modes, with fresh processes and real connected idle time. Workload
metadata, including lane counts, must match. The gate compares live requested
Rust heap relative to each process's runtime baseline; peak heap and Linux RSS
remain separate diagnostics. CPU and allocation work stays in CodSpeed, and
shared-host walltime changes require matched native controls.
