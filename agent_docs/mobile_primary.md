# Mobile primary companion hosting

`Client::mobile_primary()` composes `wacore::mobile::primary` crypto and IQ
contracts with shared persistence, Signal and transport. Keep application examples
in the [consumer guide](https://github.com/oxidezap/whatsapp-rust-docs/blob/main/guides/mobile-sessions.mdx#host-linked-companions)
and session constraints in [mobile_api.md](mobile_api.md).

## Approval flow

Initialization must not replace an existing account epoch or protobuf
field-presence profile. Serialize it, cancellation and QR/code approval through
the manager's operation lock. Settle retained saves before journal recovery or
wire work. Capture the connection before waiting for the lock, and revalidate
under publication locks and after awaits; an old operation must not write through
a replacement socket.

QR and authenticated code invitations use one preparation/approval path. Code
notifications have a bounded connection-scoped inbox, deduplicate references
without extending expiry and install their finish receiver before primary hello.
Retain admitted-reference hashes for the connection. Bound that history and reject
new admissions when full; evicting old hashes would reopen their expiry or budget.
Events expose request IDs and display metadata, never references, keys or code text.
Validate connection ownership under the inbox lock before expiry or claim.
Malformed codes and unsent cancellation consume no attempts. Handoff to the
sender may be ambiguous and consumes one. Retired claims cannot prune or clear
successors. PBKDF2 belongs in the runtime's blocking port. Staged APIs must reuse
the same reference/account binding and finish authentication.

An authenticated code exchange returns a protected invitation capability with
every later preparation or approval error. Preserve the typed source, zeroize
its secret on drop and never serialize or log it. QR callers retain their own
invitation. An interrupted code exchange or a dropped future without a returned
capability requires explicit recovery, not an invented replacement secret.

Model acknowledgements, timestamp corrections, method changes and challenges
separately. A continuation cannot authorize a linked device. Bound exchanges,
correct time at most once without changing the clock, and require real host
capabilities for challenges. Durable completion markers must prevent the same
confirmation from running again across calls. Unknown write outcomes retain
`UploadAttempted`; only proven unsent attempts may return to `Prepared`.

An ACK assigns a JID without confirming its identity. Confirmation requires the
original reference, issued identity, both signatures and a fresh signed
device/index observation. Use the existing prekey IQ for server proofs; missing
prekeys leave the ACK retryable without weakening verification or resubmitting it.

## Device indexes and approval recovery

Keep allocation high-water marks durable and monotonic. Cancelled or abandoned
indexes stay spent. `current_index` can exceed entries in `valid_indexes`; the
fields are not interchangeable. Preserve other devices' signed indexes and reject
timestamp regression or topology drift. If a correction observes a higher
allocation mark than its reserved index, retain the higher mark and stop.
There is no server-side compare-and-swap guarantee.

Owned PN/LID aliases must agree on key index. Use aliases to validate the slot,
but preserve the acknowledged JID as proof and dispatch target. Without an ACK,
the independently authenticated recovery target is authoritative. Revocation must
exclude the owned index from all signed-list sources and remove its local records
without rewriting another device's proof address.

Only unsent preparations and known continuations can be cancelled directly.
Ambiguous uploads require observation and bounded public recovery tombstones.
Distinguish an advertised device, an advertised index without a device and an
index absent from the queried snapshots; none proves a delayed result impossible.
Late recovery retains the original reference, peer, proof and fresh topology.
Discard UI continuation and completion data when archiving an approval, including
friction coordinates. Keep the recovery stage valid and preserve signed material.
Revocation may remove authenticated owned devices without local proof confirmation,
including hosted devices. Reconciliation cannot invent proof or rewind allocation.

Retain maintenance intent and re-sign against fresh topology before retrying a
changed index publication. Never discard unresolved records to evade capacity.

## Bootstrap and history ownership

Initial bootstrap requires chunk order zero and progress 100, validated before
reserving intent. Keep buffered history bounded. External history
requires a protected prepared descriptor bound to the compressed payload hash and
length. Reuse the shared streaming uploader for larger exports and retain the
actual history type, chunk order and progress. Do not re-upload or change paths
under an existing ambiguous notification.

Assign durable message IDs and exact payload bindings before peer sends. Recovery
settles pending persistence and reuses those IDs; legacy ambiguous records missing
required IDs fail explicitly. Stable IDs alone promise no remote deduplication.

`bootstrap_dispatch_complete()` describes returned send paths and checkpointed
local progress, not peer application or complete account history. Cancel only
unbound intents. Partial dispatch recovery must preserve its original target,
peer identity, index, IDs, hashes and progress. It must not restart implicitly
under an alias or with fresh IDs. Keep explicit revocation available.

## Encryption contract

Use the shared send pipeline. Under the per-address session lock immediately
before encryption, verify the proof-confirmed peer against both the Signal cache
and session remote key. Preflight checks cannot replace this guard. Read identities
through the same cache/backend context; a disk read or forced flush cannot stand
in for an identity that exists only in write-behind cache.

Use [mobile_testing.md](mobile_testing.md) and
[mobile_oracle.md](mobile_oracle.md) to qualify changes against pinned evidence.
