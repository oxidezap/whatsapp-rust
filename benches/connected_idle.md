# Connected retention benchmark

## What is connected, and what is synthetic?

`bench_support::connected_idle::Session` performs production Noise XX,
`Client::connect`, encrypted `<success>` login, active IQ and offline completion.
The production read loop, dispatcher, chat-lane workers, durability buffer,
Signal flushes and logged-in keepalive run throughout idle. The local server
answers keepalive pings. No connected flag or lane timeout is changed by the
fixture; it never clears/closes lanes to manufacture reclamation.

The transport is adapted from the existing `test_support::call` synthetic server:
no TCP, credentials, production captures or WhatsApp network access. Certificate
verification is bypassed **only on this client**, using the existing test policy.
Other initialization IQs get explicit 503 replies, not realistic service data.
Signal sessions/device lists/sender keys are established in fixture setup.
Workload sender-key/signature RNG uses seed `0x434f4e4e45435431`; stanza IDs,
chat IDs and repeated `x` payloads are fixed. Client identity/session and Noise
handshake keys are freshly randomized by existing library helpers; the seed
is not a claim that the entire handshake byte trace is identical. Synthetic
registration IDs have fixed five-byte varint widths and message v2 padding is
fixed at a valid 16 bytes: otherwise session serialization and retained AES
scratch differ by 1 and 16 bytes respectively despite the same text payload.
This is a representative *bounded receive/history workload*, not a fully synced
account with all service responses or a production workload distribution.

Each activity session receives **256 encrypted group text messages, 4,096 ASCII
bytes each, across 32 chats** (8 messages/chat). They enter through Noise frames
and the real reader. The first wave contains one message per chat. The fixture waits until those 32
messages are buffered, sends the offline marker, and waits for that one commit
before sending the remaining 224 live messages. This fixes the retained
publication topology at 225 commit batches while exercising both the real
pending-inbound persistence/commit arena and the offline-to-live transition.
Sending the marker after merely writing all frames allowed it to overtake
queued decryption and produced a variable number of publication tokens. The external
consumer hook just counts; it does not retain messages or implement another DB.
The event consumer counts individual delivered messages, not batches, and retains
no event payloads. A failure to decrypt/commit/dispatch fails the run.

One inline history task contains **256 historical messages of 4,096 bytes across
the same 32 chats**, with fictitious message secrets. It runs the real history
parse/secret-seeding/event path using zlib-compressed protobuf input. As in the
existing inline history tests it enters at `process_history_sync_task_tracked`, **not**
as an encrypted own-device history notification; no media download is measured.
Input ciphertext and the synthetic peer are dropped before idle. SQLite means a
fresh file-backed `SqliteStore`, with its normal WAL/pool settings, never SQLite
`:memory:`. Its files are private under `target/connected-idle/` and removed
following shutdown.

## Fast CodSpeed/native Divan surfaces

```sh
CARGO_BUILD_JOBS=1 cargo bench -p whatsapp-rust --no-default-features \
  --features bench-harness,sqlite-storage-bundled --bench connected_idle -- --test
CARGO_BUILD_JOBS=1 cargo codspeed build -m simulation -m memory \
  -p whatsapp-rust --features bench-harness
cargo codspeed run -p whatsapp-rust
```

The existing client shard discovers the new target; no workflow/service is added.
Boolean arguments mean `false = InMemoryBackend`, `true = file-backed SQLite`.

* `activity_peak`: setup builds/connects the client, establishes keys and prepares
  ciphertext/history **outside** the measured region. The timed region receives
  the prepared workload, finishes offline drain and flushes library work.
  Completion includes delivery receipts for every distinct workload ID reaching
  the synthetic transport. Hook/event publication happens before conditional
  pending-row deletion, so publication and an empty outbound scope alone cannot
  fence the activity. Individual and aggregate receipts share this barrier;
  duplicate IDs cannot cover a missing receipt. Cleanup remains measured here.
* `cache_maintenance_after_activity`: connection **and activity** are setup;
  setup also joins finite construction/post-login tasks and their finite children.
  Registration happens before spawn under `bench-harness`, with RAII completion
  on return or cancellation. Empty IQ waiters alone cannot establish this barrier:
  initialization may be unpolled or awaiting SQLite before its next query.
  Setup also runs one checked maintenance pass, so the lazy per-lock allocations
  of the first sweep are not timed. Only 256 back-to-back production cache sweeps
  are timed: a single sweep was mostly simulated cold-cache misses, which follow
  the runner CPU. Settling and the check that rejects pending/new initialization
  (including the synthetic wire's initialization IQ count) run when the input is
  dropped; nothing waits for startup inside this timed region. Periodic keepalive
  and other session-long workers are deliberately not part of the startup barrier.
* Both use fresh fixtures; graceful shutdown/database cleanup is outside timing.
  Shutdown/database cleanup errors fail the fixture. `AllocProfiler` supplies
  native Divan allocation columns and CodSpeed uses its
  supported simulation/memory instruments. These rows are CPU/allocation-peak
  measurements, **not retained heap, elapsed idle or RSS**. They never sleep for
  a minute or advance virtual time inside a simulated CPU region.

The SQLite `activity_peak[true]` Memory peak varies across runner CPUs for
identical source, while total allocated varies by at most 0.46% in the runs
below. At one SHA (`b05534f`), the main-push run measured 1,835,459 B on an
AMD EPYC 9V74 with four allocating workers, and two dispatched runs each
measured the modal 2,002,577 B on an Intel Xeon 6975P-C with two allocating
workers ([main vs dispatch 1](https://app.codspeed.io/oxidezap/whatsapp-rust/runs/compare/6b2709aa5521b49e7f20c19e..6b27109409c9c9403d1a57d0),
[main vs dispatch 2](https://app.codspeed.io/oxidezap/whatsapp-rust/runs/compare/6b2709aa5521b49e7f20c19e..6b27176809c9c9403d1a586b)).
Totals were 18.60 to 18.69 MB and about 37,920 calls in all three runs.
Earlier main runs mostly measured the same modal peak, with occasional lower
peaks down to 1,835,459 B. The `[false]` control peak is exact at
1,995,779 B on the Intel Xeon 6973P-C, the Intel Xeon 6975P-C and the AMD
EPYC 9V74. Historical Memory flamegraphs are cumulative by allocation stack,
not a peak timeline: they show pending-inbound SQLite inserts on Tokio
blocking threads with similar totals, while the same-SHA runs above record
different allocating-thread counts. [CodSpeed documents](https://codspeed.io/docs/instruments/memory)
concurrent allocation order across threads as a variance source for this
instrument. Treat cross-hardware peak flips as environment noise: compare
this peak in a paired environment (same CPU model is necessary, not
sufficient) and corroborate with repetition plus the `[false]`, total and
count controls. Which phase overlaps at the peak instant is a hypothesis,
not established by the cumulative profiles. This note documents the variance
without changing the measured workload and does not establish a causal
effect of CPU family or any verdict on an individual pull request
measurement.

## Deterministic lifecycle tests

```sh
CARGO_BUILD_JOBS=1 cargo test -p whatsapp-rust --no-default-features \
  --features bench-harness,sqlite-storage-bundled --test connected_idle_lifecycle
CARGO_BUILD_JOBS=1 cargo test -p whatsapp-rust --no-default-features \
  --features bench-harness,sqlite-storage-bundled --example connected_idle
```

In-memory tests use paused Tokio time. SQLite initialization/activity uses real
time, then pauses time **only for the idle lifecycle** (blocking SQLite I/O is
not virtual time). Tests assert real login/delivery, worker exit after the
61-second timeout boundary and connected state after maintenance. The control
explicitly probes the real keepalive IQ path; the native run also requires a
pong from the production periodic keepalive during real idle. No memory/RSS
claims come from virtual-time tests. Cache TTL clocks use their own time sources; these tests do not assert TTL eviction from a
Tokio clock advance, nor pin the number of closed lanes main retains.

## Native retained heap and Linux RssAnon

The native probe fixes its blocking executor to one worker with a five-minute
keepalive, exceeding the measured idle period. This holds executor metadata
constant; it does not measure storage throughput. Both revisions use these
same settings and the same fixture source, included in the harness hash.
Before idle, both native scenarios complete a burst of 16 concurrent small IQs.
The fixture verifies all 16 registrations overlap, at least eight frames share
a transport write, and every waiter is removed normally. This gives the pending
request table and reusable sender batch vector a fixed exercised high-water
state; their allocations remain included in the measurement. No table is reset
or shrunk. This preparation is outside the CPU benchmark surfaces.
After verifying a periodic production keepalive during at least 61 seconds of
real idle, the probe waits for an 11-second receive gap and completes one normal
ping with a fixed ID. The production decoder uses a ten-second gap to start a
fresh receive burst; without this fence, a probe immediately after a random
periodic pong could instead grow the previous accumulator by a 1 KiB chunk.
The reader therefore retains the same final input and burst state in each
sample. No second probe is sent after maintenance; an overlapping pong rejects
the sample. The `after_61s` label means at least 61 seconds, with actual elapsed
time recorded per checkpoint. This does not clear caches, close lanes, drop
claims or bypass pending-row cleanup.

Build first, then invoke the executable (not Cargo/nextest/Divan) from the repo
root. The small parent launches **one fresh child process per backend, mode and
repeat**, sequentially; no build/test harness or sibling session shares its
address space. Default: three repeats, roughly 12 minutes total. One repeat is
an explicitly labelled ~4-minute smoke check, not a noise estimate.

```sh
CARGO_BUILD_JOBS=1 cargo build -p whatsapp-rust --no-default-features \
  --features bench-harness,sqlite-storage-bundled --release --example connected_idle
MALLOC_ARENA_MAX=1 MALLOC_MMAP_THRESHOLD_=131072 \
MALLOC_TRIM_THRESHOLD_=131072 MALLOC_TOP_PAD_=131072 \
  target/release/examples/connected_idle --repeats 3 \
  > target/connected-idle-baseline.jsonl 2> target/connected-idle-baseline-summary.txt
```

A custom `CARGO_TARGET_DIR` changes both the executable and fixture database
paths; preserve that environment variable when invoking the executable.
Match build profile, allocator environment and activity volume across branches. The fixture uses
Rust's System allocator with allocation-free live/peak counters. No forced
`malloc_trim`, GC, cache clear or SQLite checkpoint is applied.

Every child emits JSON checkpoints:

1. `runtime_baseline`: initialized current-thread runtime, before backend/client.
2. `connected_before_activity`: genuine login/active IQ, before offline marker.
3. `after_activity`: history plus message drain/commit/flush, or empty offline
   completion for the **connected no-activity control**.
4. `after_61s`: **at least 61 real elapsed seconds after checkpoint 3**, beyond
   the production 60s worker idle timeout, still connected, workers stopped.
5. `after_maintenance`: one explicitly awaited production cache-maintenance
   sweep immediately after checkpoint 4, plus settlement. This is not a claim
   that every default cache TTL has elapsed; most TTLs exceed 61s. A sweep may
   legitimately release nothing on main.
6. `after_shutdown`: graceful reader/client shutdown and backend guard dropped,
   with the runtime still alive (same reference state as `runtime_baseline`).
7. `after_runtime_drop`: runtime and all its remaining tasks/threads dropped;
   report/result buffers and process-global state may remain. Negative
   baseline-relative deltas are valid.

The parent prints raw child JSONL plus min/median/max *baseline-relative* Rust
live-byte and RssAnon-KiB deltas for checkpoints 3–7. Compare the activity/control
medians for the same backend; also subtract checkpoint 3 from 4/5 within each
child to inspect releases. Keep the range/raw repeats: RSS is page-quantized,
`/proc` accounting and task scheduling introduce noise. There is no hard RSS
threshold masquerading as a deterministic CI guard.

* `rust_live_bytes`: requested Rust allocations not yet freed. Not an estimate
  from `memory_report`, and not all process heap: SQLite's C malloc, allocator
  metadata/size-class slack and thread stacks are excluded. The local transport,
  runtime, fixture counters and backend are included; controls expose fixed cost.
* `rust_peak_bytes`: cumulative process Rust-live high water since the runtime
  baseline. Unlike the CodSpeed activity peak, this **includes connection and
  synthetic preparation**. Small checkpoint-label and `/proc` read transients
  can also contribute to later cumulative peaks.
* `rss_anon_kib`: Linux `/proc/self/status` **RssAnon**, not VmRSS (which includes
  file-backed executable pages). It includes C heap, stacks and anonymous pages
  the allocator still owns. Other platforms report `null` and an unsupported
  warning, never invented zeroes. Linux read/parse errors fail the run.

**Freed Rust heap need not reduce RssAnon immediately.** System/glibc may keep
pages/arenas for reuse. A lower peak alone does not prove lower retention, and a
flat RSS alone does not prove that Rust objects stayed live. Report all three
readings and the control/noise range; never upload RssAnon as a CodSpeed metric.

## Comparison in pull requests

The CodSpeed workflow builds the PR base and head libraries with the same release
features and measurement source on one host. It overlays the current probe and
its native-only `parking_lot` development dependency onto the base checkout.
The artifact preserves that patch and all probe sources; library implementation
files and dependency versions remain at their respective revisions.
`cargo xt ci session-retention` runs three process-isolated
repeats of each backend and mode, alternating base/head order in four streams.
It compares median live requested Rust heap relative to each process runtime
baseline at 61 seconds and after maintenance. Any positive delta fails the gate.
Raw samples and errors remain in the `connected-retention` artifact.

Peak requested heap and Linux RSS remain separate diagnostics. CPU and activity
allocation comparisons run through the existing CodSpeed benchmarks. The native
idle gate does not establish CPU equivalence or WhatsApp network behavior.

Before the runtime baseline, the probe enrolls 32 concurrent lock waiters in
order, then joins them. The locked `parking_lot_core` retains its grown global
hash tables even after all runtime threads exit. Cold startup can select
different table chains and add 2,080 retained bytes without a client change.
Warming this shared process metadata makes the gate measure a steady process
with 128 lock buckets; it does not measure cold-start process overhead.

For local comparisons, build and preserve both release executables first.
Run `cargo xt ci session-retention` with `--base-executable`, `--head-executable`,
`--base-revision` and `--head-revision`. Use full source SHAs. The command does not
build, switch checkouts, or change Cargo target directories.

The comparison report records medians as byte-valued rational numbers with a
numerator and denominator. This preserves exact half-byte medians for even
repeat counts without rounding the regression decision through floating point.
Schema version 3 also records and checks the shared probe's SHA-256. The digest
covers the driver, allocation counter and lock warmup; mismatched sources fail.

## Cold startup, first DM and SQLite flush

The CodSpeed `cold_startup_to_ready` case starts from fresh memory storage.
It includes synthetic device provisioning, Noise XX, login, initial offline
completion and the join of finite startup tasks. It uses a synthetic peer
without real network latency.

The `first_inbound_dm` case prepares a connected receiver and an encrypted prekey
message before measurement. The receiver enters with no session for that sender.
The measured path includes the Noise read loop, Signal session establishment,
durability hook, plaintext dispatch and the delivery receipt observed on the wire.
It uses a signed prekey without a one-time key. Both cases use paused Tokio time.

```sh
cargo bench -p whatsapp-rust --features bench-harness --bench connected_idle -- cold_startup_to_ready
cargo bench -p whatsapp-rust --features bench-harness --bench connected_idle -- first_inbound_dm
```

The standalone SQLite probe reports wall-clock microseconds for first DM receive,
explicit Signal flush, and reopening and reading back the written session. It
requires the peer session to be absent on disk before the explicit flush, then
compares the saved record byte for byte after closing the client and reopening
the database. The probe opens a private file with `synchronous=FULL`. The flush
time includes scheduling and transaction work alongside the filesystem sync.
Crash-restart recovery is covered separately by `tests/signal_durability_sqlite.rs`.

```sh
cargo run --release -p whatsapp-rust --features bench-harness --example sqlite_first_dm
```

On Linux, collect raw sync syscall timings from a separate trace. Use the
`first DM Signal flush started` and `first DM Signal flush completed` messages
to locate calls in that phase. Use the untraced run for elapsed timings.

```sh
RUST_LOG=whatsapp_rust::bench_support::connected_idle=debug \
  strace -f -yy -T -s 256 -e trace=write,fsync,fdatasync target/release/examples/sqlite_first_dm
```

## Server-paced offline replay

`connected_idle::offline_replay` runs 1,527 encrypted 256-byte group texts in
32 chats with the real reader, durability hook and receipt paths. The fixture
waits for each client pull request before sending seven full pages and one
partial terminal page. It checks publication order
per chat, the three full durable snapshots and the 327-message terminal
snapshot, and one delivery receipt per message. Memory uses the in-memory
backend. SQLite uses a fresh file with the standard settings.

The native timing example reports the interval between the first and last
pull requests, first and last durable publication, and arrival of the final
receipt. Publication and receipt timestamps start at the preview. The
request interval includes the seven production 100 ms continuations. Use the
separate CodSpeed Simulation result for CPU work. The replay releases the
post-login startup tasks at the end of the backlog, so the simulation also
includes that ready transition and its initialization work. Divide its total by eight
for the mean work per requested page, including the partial page.

```sh
cargo run --release --example offline_replay_timing \
  --features bench-harness,sqlite-storage-bundled -- sqlite
cargo codspeed build -m simulation -p whatsapp-rust \
  --features bench-harness,sqlite-storage-bundled --bench connected_idle
cargo codspeed run -p whatsapp-rust --bench connected_idle -- offline_replay
```
