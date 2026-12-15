# Adding metrics and inspecting cost

Keep `wacore::stats` platform-neutral. Use portable atomics and the pluggable
clock/runtime hooks; do not add Tokio, allocator or tracing dependencies there.
Counters on hot paths must avoid allocations and unbounded labels. Reports run
on demand. Snapshots contain numbers, never JIDs, message IDs or phone numbers.

With the `metrics` feature, `wa_live_admission_refused_total` counts live
processing attempts stopped before decrypt with an inbound durability hook.
Its closed `reason` label is `capacity`, `receipts` or `retained_write`.
The last includes failure to recover retained plaintext or a durable predecessor,
including hook failure and a failed pressure-triggered batch flush. Count only
the final capacity refusal after any successful batch flush retry. A later redelivery may count again; this measures refused attempts,
not unique messages or server redelivery latency. It is separate from
`wa_recv_total`, whose outcomes describe decrypt processing. With metrics disabled,
emission is an inline no-op. The counter has no per-session or message labels.

## Diagnostic telemetry for #2265 and #2312

The existing `metrics` feature also enables the `wa_diag_*` counters and
histograms below. It changes no protocol decision and adds no dependency
beyond `metrics` itself. With `metrics` off, every diagnostic call site,
clock read, field, label type and piece of state is compiled out, including
in `wacore`. Install a recorder as in `examples/metrics.rs` and call
`whatsapp_rust::telemetry::describe()` once at startup. All labels are closed
sets. No JID, message id or key material is ever a label or leaves the process.

To collect a report, build the application once with `metrics` on, run the
same workload for a stated period, and scrape the recorder endpoint. Share
only the `wa_diag_*` lines, plus the build SHA, the period, the process and
account counts, and whether any private session policy was enabled.

```sh
curl -s http://localhost:9000/metrics | grep '^wa_diag_'
```

For #2265, `wa_diag_prepare_total` and `wa_diag_prepare_seconds` cover every
device-list identity preparation, fast ones included. Labels are `mode`
(`group` or `strict`), a closed `size_bucket` for the account count, and on
the counter an `outcome` of `ok`, `error`, or `cancelled` when the
preparation future was dropped. Stage histograms in
`wa_diag_prepare_stage_seconds` split out `buffered_queue`, `identity_read`
and `bootstrap` per account, plus `prefetch` and `parked_persist` as wall
time for the whole refresh. `wa_diag_device_guard_stage_seconds` splits guard
acquisition into `guard_alias`, `guard_session` and `guard_mapping`, emitted
by the preparation caller after the guards are released. Per-account stage
histograms are summed by the recorder, so their sums are not wall time.
Active-work stages overlap only up to the preparation concurrency. Group
refreshes run 8 accounts at a time and strict refreshes run 1, so summed
`identity_read`, `bootstrap` and guard-stage durations stay within 8 times
wall time in group mode and within wall time in strict mode.
`buffered_queue` does not follow that bound. Every account measures from the
one phase start shared by the whole refresh, including accounts waiting
outside the active slots. Eighty accounts in ten one-second waves sum to
about 360 seconds of queue delay over ten seconds of wall time. Read
`buffered_queue` against the guard stages to tell waiting for an active slot
while earlier accounts execute from waiting on a guard. It is not a lock
wait. Read `identity_read` and `bootstrap` means against the guard stages to
tell cached reads and cold bootstrap from lock waits. Averages cannot explain
one slow refresh, so a preparation whose wall time reaches 1 second also
emits one `wa_diag_prepare_slow_total` increment. Its labels are the mode,
the size bucket, the outcome, and a closed duration bucket (`lt10ms`,
`10-100ms`, `100ms-1s`, `1-5s`, `gt5s`) holding the per-refresh maximum of
`guard_session`, `guard_mapping`, `identity_read`, `bootstrap` and
`buffered_queue`, so the maxima on one series all come from that same
refresh. The outcome label matches `wa_diag_prepare_total`. Only
`outcome="ok"` summaries hold maxima over every account. On error a failing
member stops the refresh and interrupts accounts still in flight, and on
cancellation the preparation future is dropped mid-work, so error and
cancelled summaries hold partial maxima. A stage interrupted mid-await never
published its duration, so read those buckets as lower bounds rather than
measured fast waits. A completed slow refresh whose maxima are all small is
spending its time outside these stages.

Version 0.19.0 of `metrics-exporter-prometheus` renders histograms as
summaries by default, so `wa_diag_prepare_seconds` has no `_bucket` series
until buckets are set. Configure buckets for this metric on the builder
before `install_recorder`.

```rust
let handle = metrics_exporter_prometheus::PrometheusBuilder::new()
    .set_buckets_for_metric(
        metrics_exporter_prometheus::Matcher::Full("wa_diag_prepare_seconds".to_owned()),
        &[0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0],
    )
    .expect("non-empty buckets")
    .install_recorder()
    .expect("install prometheus recorder");
```

The p90 query below reads the resulting `wa_diag_prepare_seconds_bucket`
series. Without this step the query returns no data. Two PromQL shapes cover
most questions.

```promql
sum by (mode, size_bucket) (wa_diag_prepare_total{outcome="error"})
histogram_quantile(0.9, sum by (le, size_bucket) (rate(wa_diag_prepare_seconds_bucket{mode="group"}[1h])))
sum by (stage) (rate(wa_diag_prepare_stage_seconds_sum[1h])) / sum by (stage) (rate(wa_diag_prepare_stage_seconds_count[1h]))
```

For #2312, `wa_diag_pairwise_badmac_total` counts a pairwise `msg` or `pkmsg`
BadMac once per delivered enc, at the point the failure is final. A message
recovered by the PN to LID migration decrypt is not counted, and one failed
decrypt trial against several session states counts once. The
`enc_count_bucket` label is the declared count on that enc, kept apart from
the production `u8` count. Values are `absent`, `malformed`, `0`, `1`, `2`,
`3`, `4` and `ge5` for a declared count at or above the retry cap of 5. Absent
is not zero, and a present value with no digits is malformed rather than 0.

`wa_diag_badmac_retry_total` carries the same `enc_kind` and `enc_count_bucket`
labels plus an `outcome` counted from the actual retry receipt path. `sent_keys`
and `sent_no_keys` come from the `Sent { included_keys }` result of the stanza
that was really built and sent, counted before any PDO request waits. The
other outcomes are `suppressed`, `limit_reached`, `blocked_identity`,
`send_error` and `not_connected`. Each outcome is counted under the context
captured when that retry was scheduled from its failure, so a later failure
of the same message or a successful decrypt cannot relabel or drop it, and
retries scheduled for other reasons emit nothing here. Summing outcomes
inside one bucket should match the BadMac count for that bucket.

`wa_diag_badmac_recovery_total` attributes later pairwise successes through a
bounded per-client tracker. It holds at most 256 recently failing sender
devices and 1024 recently failing messages, keyed by fingerprints under the
tracker's own keyed hasher over the sender device, chat and message id. The
fingerprints never leave the process. The tracker is built lazily by the
first recorded failure, so a client that never sees a BadMac hashes and locks
nothing on the success path. Each mark expires 30 minutes after its last
failure. Outcomes are `original_recovered` for the same message decrypting
later, `distinct_success` for the first later success from a device that is
no longer marked failing, and `expired_device` or `expired_message` when a
mark was examined after expiry with no success observed. Expiry is lazy.
A success check looks only at its own two keys, every 16th failure
sweeps expired marks, and inserting past capacity drops expired marks before
evicting the oldest. A mark that is never examined again is never counted.
A distinct success consumes the device mark once, while the original message
marks of that device survive it. Marks lost to capacity are `evicted_device`
or `evicted_message` and should be read as unknown, not as failures. A sender
whose account moves between the PN and LID namespaces keys differently on
each side, so no attribution crosses that move. In a `metrics` build the
tracker hashes each pairwise success after its first failure and each
BadMac, and the preparation timers read the runtime monotonic clock, so keep
`metrics` to investigation builds when that cost matters.

Session wire I/O is recorded at the Noise socket send observers and read-loop
transport boundary, after the handshake. Count successful transport writes there,
not at every caller. VoIP relay traffic is a separate scope. Activity deadlines
use monotonic time; wall-clock timestamps in reports are derived when sampled.

Use the existing `Client::stats`, `memory_report` and `resource_report` methods
and their types for field definitions. Each retained collection needs reporting
or a reason in `tests/report_coverage.rs`. Inspect nested owners too. Distinguish
logical entries, capacity and estimated heap bytes. Include outer buffers and
queued protobuf payloads; do not count shared allocations twice.

Unkeyable-device counters count attempts, including aborted sends and retries,
not distinct devices or successful deliveries. Keep reasons disjoint and labels
closed. Per-message `RecipientFanout` explains what one send addressed.
Task CPU hooks report polled work, not wall time spent sleeping or blocked.

For memory measurements, separate live Rust heap, SQLite native allocations,
allocator-retained pages, RSS and file-backed residency. DHAT does not observe
SQLite's allocator, and end-of-run retained bytes describe teardown. A report's
estimate cannot prove total process RSS. Do not add an always-on residency probe
just to preserve one investigation; use ignored measurements and executable
benchmarks. Record measurements and machine details in PR evidence.

`plugins/wam` reports application telemetry through the existing lifecycle hooks.
Its catalog comes from `plugins/wam-catalog`; regenerated schema and call-site
files must share the whatspec pin. Report only observed application behavior;
a catalog entry alone does not justify inventing client facts. Exporter labels
must follow `wacore::telemetry`'s privacy/cardinality rules.

Use `.github/workflows/codspeed.yml` for CPU/allocation regressions and
`benches/connected_idle.md` for connected retention. A numerical result belongs
to the measured commit, flags and workload; do not turn it into a permanent
claim about current memory or performance.

CodSpeed compares benchmark URIs and instruments against the main baseline.
Keep source paths, names and argument labels stable, and register the same
workloads on PRs and main. Do not upload generated base/head copies or repeated
samples as separate benchmark identities. The `classic_benchmark` target uses
the current Signal public adapter and shares its fixture with functional tests;
its name does not mean it runs a retired engine. Keep its legacy import cases
enabled through the proto-signal shard's features.

Logs must never include linking codes, QR payloads or cryptographic key bytes,
including public identity/ratchet keys and short fingerprints. Use `Jid::observe()`
for JIDs and borrowed `ObservedJid::from(&text)` for string identifiers; `tracing-pii` deliberately
opts into raw identifiers, never secrets. Signal addresses use borrowed `ProtocolAddress::observe()` and process-keyed
tokens, including identity retries, group failures and key repair. Message/stanza
IDs use `ObservedId` correlation; group strings use `ObservedJid` so legacy
creator-phone prefixes are redacted while modern group IDs stay public.
Stanza logs use `StanzaSummary` at every level because
unrecognized attributes and nested content can carry secrets. The common borrowed
`wacore_binary::diagnostics::NodeSummary` preserves known protocol tags, numeric
codes, known reason/status atoms and bounded child/body shape; opaque stanza IDs
get per-process correlation tokens. Unknown free-form text is represented only by
length, never a content fingerprint. It visits at most 32 nodes, three levels and
16 attributes per node, and never converts or clones a node. Safe views borrow
without hashing or allocating at construction; formatting performs the work only
when the backend consumes it. Global log filtering skips argument evaluation,
while a backend target filter may still construct the borrowed view.

IQ/disconnect error formatting follows the same policy. Backend/source errors
with arbitrary application text use known typed classifications and I/O kind/OS
code; typed source data remains accessible for programmatic handling. Full payloads
remain available through the existing application events and return values.
