//! Pure, synchronous patch and snapshot processing logic for app state.
//!
//! This module provides runtime-agnostic processing of app state patches and snapshots.
//! All functions are synchronous and take callbacks for key lookup, making them
//! suitable for use in both async and sync contexts.

use subtle::ConstantTimeEq;

use crate::decode::{BatchRecordDecoder, Mutation, RecordParts};
use crate::hash::{FoldReport, HashState, generate_patch_mac, value_mac_tail};
use crate::keys::ExpandedAppStateKeys;
use crate::{AppStateError, WAPATCH_INTEGRITY};
use log::{Level, debug, log_enabled, trace, warn};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use waproto::whatsapp as wa;

/// `command` is the mutation's verb (`index[0]`): `archive`, `pin`,
/// `contact`, ... Untrusted wire text — only declared verbs (see
/// `is_known_app_state_command`) render; anything else aggregates as
/// `<unknown-command>`, which also keeps a multi-MB hostile verb out of
/// the `HashMap` key. `operation` is syncd `SET`/`REMOVE`. No payload, no
/// index tail, no `SyncActionValue`: a line a consumer can paste into an
/// issue without leaking key material, salts, names or message text.
///
/// Crate-private: the only consumer is the `Decoded …` aggregate logged a few
/// functions below, and the PR body promises no public-API change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CommandSummary<'a> {
    Known(&'a str),
    Unknown,
    Empty,
}

impl<'a> CommandSummary<'a> {
    fn of(raw: &'a str) -> Self {
        if raw.is_empty() {
            Self::Empty
        } else if is_known_app_state_command(raw) {
            Self::Known(raw)
        } else {
            Self::Unknown
        }
    }
}

/// Declared protocol verbs: every `is_known_wire_name` entry, unlisted
/// `label_message`, legacy `pin`/`mark_chat_as_read` aliases.
#[doc(hidden)]
pub fn is_known_app_state_command(command: &str) -> bool {
    command == crate::schemas_unlisted::LABEL_MESSAGE.name
        || matches!(command, "pin" | "mark_chat_as_read")
        || crate::schemas::is_known_wire_name(command)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct MutationSummary<'a> {
    operation: &'static str,
    command: CommandSummary<'a>,
}

impl<'a> MutationSummary<'a> {
    fn of(m: &'a Mutation) -> Self {
        Self {
            operation: match m.operation {
                wa::syncd_mutation::SyncdOperation::SET => "SET",
                wa::syncd_mutation::SyncdOperation::REMOVE => "REMOVE",
                _ => "UNKNOWN",
            },
            command: CommandSummary::of(m.index.first().map(String::as_str).unwrap_or("")),
        }
    }
}

// Exclude terminal controls, line separators and bidirectional overrides
// from both the client log and the per-batch summary.
fn is_log_unsafe(c: char) -> bool {
    matches!(
        c,
        '\u{0}'..='\u{1F}'
            | '\u{7F}'..='\u{9F}'
            | '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{206F}'
    )
}

#[doc(hidden)]
pub fn sanitize_command(command: &str) -> String {
    const MAX_COMMAND_CHARS: usize = 48;
    // Stop after one lookahead character even for a multi-megabyte command.
    let mut out = String::new();
    let mut chars = command.chars();
    for _ in 0..MAX_COMMAND_CHARS {
        let Some(c) = chars.next() else {
            return out;
        };
        out.push(if is_log_unsafe(c) { '\u{FFFD}' } else { c });
    }
    if chars.next().is_some() {
        out.push('\u{2026}');
    }
    out
}

impl std::fmt::Display for MutationSummary<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.command {
            CommandSummary::Empty => write!(f, "{} <no-command>", self.operation),
            CommandSummary::Unknown => write!(f, "{} <unknown-command>", self.operation),
            CommandSummary::Known(command) => {
                write!(f, "{} {}", self.operation, sanitize_command(command))
            }
        }
    }
}

/// How many distinct `(operation, command)` entries the aggregate line keeps
/// before folding the long tail into `… +N more`. A full sync can interleave
/// hundreds of commands (`contact, archive, contact, archive, …`), where
/// adjacent-run compression shows every entry and the line grows without
/// bound; global aggregation keeps it one line no matter the order.
const MUTATION_SUMMARY_ENTRY_CAP: usize = 12;

/// Render a decoded mutation batch as a compact semantic summary.
///
/// The integrity line above answers "did the hash hold"; this answers the
/// question consumers actually ask — "which app state commands did the server
/// send" — without dumping the IQ payload `node_io` deliberately hides.
/// Counts aggregate globally per `(operation, command)` (`contact×721`), so
/// interleaved batches compress as well as adjacent runs do; an empty index,
/// which no handler can dispatch, shows as `<no-command>` rather than
/// vanishing. Pure; callers must still gate on `log_enabled!(Debug)`.
/// Crate-private, like [`MutationSummary`]: called only from this module.
fn mutation_summary(mutations: &[Mutation]) -> String {
    use std::fmt::Write;

    // Counted in a `HashMap` so `n` distinct verbs cost O(n), not the
    // O(n²) of a linear scan per mutation. Snapshots can carry
    // hundreds/thousands of mutations and this whole pass exists only
    // for observability, so the aggregation must not dominate the
    // decode it describes. The value is `(count, first_position)`: the
    // selection below orders most frequent first with first appearance as
    // the deterministic tiebreak.
    let mut counts: HashMap<MutationSummary<'_>, (usize, usize)> =
        HashMap::with_capacity(mutations.len().min(64));
    for (position, m) in mutations.iter().enumerate() {
        let summary = MutationSummary::of(m);
        let entry = counts.entry(summary).or_insert((0, position));
        entry.0 += 1;
    }
    // Only the best twelve entries are rendered. Keep that bounded prefix
    // ordered instead of sorting every distinct command. First positions are
    // unique, so the ordering stays independent of HashMap iteration order.
    let mut selected = [(
        MutationSummary {
            operation: "",
            command: CommandSummary::Empty,
        },
        (0, 0),
    ); MUTATION_SUMMARY_ENTRY_CAP];
    let mut selected_len = 0;
    let mut hidden = 0;
    for (summary, (count, first)) in counts {
        let position = selected[..selected_len]
            .iter()
            .position(|(_, (other_count, other_first))| {
                count > *other_count || (count == *other_count && first < *other_first)
            })
            .unwrap_or(selected_len);
        if position < MUTATION_SUMMARY_ENTRY_CAP {
            if selected_len == MUTATION_SUMMARY_ENTRY_CAP {
                hidden += selected[MUTATION_SUMMARY_ENTRY_CAP - 1].1.0;
            } else {
                selected_len += 1;
            }
            selected.copy_within(position..selected_len - 1, position + 1);
            selected[position] = (summary, (count, first));
        } else {
            hidden += count;
        }
    }

    let mut out = String::new();
    for (i, (summary, (count, _))) in selected[..selected_len].iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{summary}");
        if *count > 1 {
            let _ = write!(out, "×{count}");
        }
    }
    if hidden > 0 {
        if !out.is_empty() {
            out.push_str(", ");
        }
        let _ = write!(out, "… +{hidden} more");
    }
    out
}

/// Resolve a mutation's operation to the closed Rust enum. Absent defaults
/// to SET (proto2 enum default); an unknown wire value is a typed error so
/// standalone callers stay safe even without process_patch's up-front guard.
fn known_op(
    op: Option<waproto::protobuf::EnumValue<wa::syncd_mutation::SyncdOperation>>,
) -> Result<wa::syncd_mutation::SyncdOperation, AppStateError> {
    match op {
        None => Ok(wa::syncd_mutation::SyncdOperation::SET),
        Some(v) => match v.as_known() {
            Some(
                op @ (wa::syncd_mutation::SyncdOperation::SET
                | wa::syncd_mutation::SyncdOperation::REMOVE),
            ) => Ok(op),
            _ => Err(AppStateError::UnsupportedSyncdOperation(v.to_i32())),
        },
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppStateMutationMAC {
    pub index_mac: Vec<u8>,
    pub value_mac: Vec<u8>,
}

/// Result of processing a snapshot.
#[derive(Debug, Clone)]
pub struct ProcessedSnapshot {
    /// The updated hash state after processing.
    pub state: HashState,
    /// The decoded mutations from the snapshot.
    pub mutations: Vec<Mutation>,
    /// The mutation MACs to store (for later patch processing).
    pub mutation_macs: Vec<AppStateMutationMAC>,
}

/// Result of processing a single patch.
#[derive(Debug, Clone)]
pub struct PatchProcessingResult {
    /// The updated hash state after processing.
    pub state: HashState,
    /// The decoded mutations from the patch.
    pub mutations: Vec<Mutation>,
    /// The mutation MACs that were added.
    pub added_macs: Vec<AppStateMutationMAC>,
    /// The index MACs that were removed.
    pub removed_index_macs: Vec<Vec<u8>>,
}

/// Process a snapshot and decode all its records.
///
/// This is a pure, synchronous function that processes a snapshot without
/// any async operations. Key lookup is done via a callback.
///
/// # Arguments
/// * `snapshot` - The snapshot to process
/// * `initial_state` - The initial hash state (will be mutated in place)
/// * `get_keys` - Callback to get expanded keys for a key ID
/// * `validate_macs` - Whether to validate MACs during processing
/// * `collection_name` - The collection name (for MAC validation)
///
/// # Returns
/// A `ProcessedSnapshot` containing the new state and decoded mutations.
pub fn process_snapshot<F>(
    snapshot: &wa::SyncdSnapshot,
    initial_state: &mut HashState,
    get_keys: F,
    validate_macs: bool,
    collection_name: &str,
) -> Result<ProcessedSnapshot, AppStateError>
where
    F: FnMut(&[u8]) -> Result<Arc<ExpandedAppStateKeys>, AppStateError>,
{
    process_snapshot_parts(
        SnapshotHeader {
            version: snapshot.version.version.unwrap_or(0),
            mac: snapshot.mac.as_deref(),
            key_id: snapshot.key_id.id.as_deref(),
        },
        &snapshot.records,
        initial_state,
        get_keys,
        validate_macs,
        collection_name,
    )
}

pub fn process_snapshot_view<F>(
    snapshot: &wa::SyncdSnapshotView<'_>,
    initial_state: &mut HashState,
    get_keys: F,
    validate_macs: bool,
    collection_name: &str,
) -> Result<ProcessedSnapshot, AppStateError>
where
    F: FnMut(&[u8]) -> Result<Arc<ExpandedAppStateKeys>, AppStateError>,
{
    process_snapshot_parts(
        SnapshotHeader {
            version: snapshot.version.version.unwrap_or(0),
            mac: snapshot.mac,
            key_id: snapshot.key_id.id,
        },
        &snapshot.records,
        initial_state,
        get_keys,
        validate_macs,
        collection_name,
    )
}

trait SnapshotRecord: Sized {
    fn parts(&self) -> RecordParts<'_>;
    fn sort_keys(records: &[Self]) -> SnapshotSortKeys<'_>;
}

impl SnapshotRecord for wa::SyncdRecord {
    fn parts(&self) -> RecordParts<'_> {
        self.into()
    }

    fn sort_keys(records: &[Self]) -> SnapshotSortKeys<'_> {
        SnapshotSortKeys::Owned(records)
    }
}

impl SnapshotRecord for wa::SyncdRecordView<'_> {
    fn parts(&self) -> RecordParts<'_> {
        self.into()
    }

    fn sort_keys<'a>(records: &'a [Self]) -> SnapshotSortKeys<'a> {
        SnapshotSortKeys::Borrowed(records)
    }
}

enum SnapshotSortKeys<'a> {
    Owned(&'a [wa::SyncdRecord]),
    Borrowed(&'a [wa::SyncdRecordView<'a>]),
}

impl SnapshotSortKeys<'_> {
    fn compare(&self, a: usize, b: usize) -> std::cmp::Ordering {
        match self {
            Self::Owned(records) => records[a]
                .index
                .blob
                .as_deref()
                .unwrap_or_default()
                .cmp(records[b].index.blob.as_deref().unwrap_or_default()),
            Self::Borrowed(records) => records[a]
                .index
                .blob
                .unwrap_or_default()
                .cmp(records[b].index.blob.unwrap_or_default()),
        }
    }
}

#[inline(never)]
fn sort_snapshot_positions(
    positions: &mut Vec<usize>,
    keys: SnapshotSortKeys<'_>,
    record_count: usize,
) {
    // Within an index, put the last record first for deduplication.
    positions.sort_unstable_by(|&a, &b| keys.compare(a, b).then_with(|| b.cmp(&a)));
    positions.dedup_by(|a, b| keys.compare(*a, *b).is_eq());
    restore_snapshot_order(positions, record_count);
}

fn restore_snapshot_order(positions: &mut Vec<usize>, record_count: usize) {
    let winners = positions.len();
    if winners < record_count.div_ceil(4) {
        positions.sort_unstable();
        return;
    }

    // The buffer already has a slot per input record. The high bit can mark a
    // winner without overwriting the index we still need to read from that slot.
    const WINNER: usize = 1 << (usize::BITS - 1);
    debug_assert!(record_count < WINNER && positions.capacity() >= record_count);
    positions.resize(record_count, 0);
    for offset in 0..winners {
        let index = positions[offset] & !WINNER;
        positions[index] |= WINNER;
    }
    let mut index = 0;
    positions.retain_mut(|position| {
        let keep = *position & WINNER != 0;
        *position = index;
        index += 1;
        keep
    });
}

struct SnapshotHeader<'a> {
    version: u64,
    mac: Option<&'a [u8]>,
    key_id: Option<&'a [u8]>,
}

struct FoldedSnapshot<'a, 'iter> {
    report: FoldReport,
    count: usize,
    record_for_key: &'iter dyn Fn(&[u8]) -> Option<RecordParts<'a>>,
    winners: &'iter mut dyn ExactSizeIterator<Item = RecordParts<'a>>,
}

type SnapshotKeyLookup<'a> =
    dyn FnMut(&[u8]) -> Result<Arc<ExpandedAppStateKeys>, AppStateError> + 'a;

fn process_snapshot_parts<F>(
    header: SnapshotHeader<'_>,
    records: &[impl SnapshotRecord],
    initial_state: &mut HashState,
    mut get_keys: F,
    validate_macs: bool,
    collection_name: &str,
) -> Result<ProcessedSnapshot, AppStateError>
where
    F: FnMut(&[u8]) -> Result<Arc<ExpandedAppStateKeys>, AppStateError>,
{
    initial_state.version = header.version;
    let winners = last_record_per_index(records);
    let report = fold_snapshot_winners(initial_state, records, &winners);
    process_folded_snapshot(
        header,
        FoldedSnapshot {
            report,
            count: records.len(),
            record_for_key: &|key_id| {
                records
                    .iter()
                    .map(SnapshotRecord::parts)
                    .find(|record| record.key_id == Some(key_id))
            },
            winners: &mut winners.into_iter().map(SnapshotRecord::parts),
        },
        initial_state,
        &mut get_keys,
        validate_macs,
        collection_name,
    )
}

#[inline(never)]
fn process_folded_snapshot(
    header: SnapshotHeader<'_>,
    snapshot: FoldedSnapshot<'_, '_>,
    initial_state: &mut HashState,
    get_keys: &mut SnapshotKeyLookup<'_>,
    validate_macs: bool,
    collection_name: &str,
) -> Result<ProcessedSnapshot, AppStateError> {
    let SnapshotHeader {
        version,
        mac,
        key_id: snapshot_key_id,
    } = header;
    let FoldedSnapshot {
        report: fold,
        count,
        record_for_key,
        winners,
    } = snapshot;

    // A record with no value blob is one nobody can agree about: WA Web reads
    // `.byteLength` off the absent buffer and the whole fold throws. Refused
    // here rather than folded around, because the fold and the decode both have
    // to leave it out to stay in step -- and two passes quietly agreeing to
    // ignore a record is how a malformed snapshot would validate and be stored
    // as though it were whole. Rejecting keeps the old answer
    // (`decode_record`'s `MissingValueBlob`) for input that never changed.
    if fold.valueless > 0 {
        warn!(
            target: "AppState",
            "Snapshot {} v{} carries {} record(s) with no value blob; refusing it",
            collection_name,
            version,
            fold.valueless,
        );
        return Err(AppStateError::MissingValueBlob);
    }

    debug!(
        target: "AppState",
        "Snapshot {} v{}: {} records, ltHash ends with ...{}",
        collection_name,
        version,
        count,
        hex::encode(&initial_state.hash[120..])
    );

    // Validate snapshot MAC if requested. A snapshot that omits `mac`/`key_id` is
    // treated as a validation FAILURE, not skipped: WA Web's anti-tampering
    // compares against the (possibly undefined) mac and fires the recovery path on
    // mismatch, so a missing mac must not silently accept unverified records. It
    // answers its own variant, though: the two failures need different fixes and
    // reaching the log as one string cost a production investigation.
    if validate_macs {
        let (Some(mac_expected), Some(key_id)) = (mac, snapshot_key_id) else {
            warn!(
                target: "AppState",
                "Snapshot {} v{} carries no {}; refusing it rather than accepting unverified records",
                collection_name,
                version,
                if mac.is_none() { "MAC" } else { "key id" }
            );
            return Err(AppStateError::SnapshotMACMissing);
        };
        let keys = get_keys(key_id)?;
        let computed = initial_state.generate_snapshot_mac(collection_name, &keys.snapshot_mac);
        if !bool::from(computed.as_slice().ct_eq(mac_expected)) {
            // Two things can produce this, and they need opposite fixes: the key
            // we derived is wrong, or the ltHash we folded is. They are
            // indistinguishable from the MACs alone, and the MAC is checked
            // before any record is decoded -- so nothing downstream ever gets to
            // disagree. Decoding one record answers it: the value MAC inside it
            // is derived from the same expanded key, so a record that decodes
            // proves the key is right and points at the fold.
            // Only when someone is reading: decoding a record costs an AES pass, a
            // MAC and a protobuf parse, and this arm is reached on every page of
            // a collection that is failing.
            let key_probe = if log_enabled!(target: "AppState", Level::Debug) {
                // The question is whether *this* key is right, and `computed` was
                // made with the snapshot's. A record keyed with some other id
                // answers about that other key: decoding it proves nothing here,
                // and failing to decode it accuses a key the snapshot never
                // claimed. Across an app-state key rotation a snapshot may carry
                // both, so the record has to be chosen, not taken.
                match record_for_key(key_id) {
                    None => "inconclusive: no record is keyed with the snapshot's own key id"
                        .to_string(),
                    Some(rec) => match BatchRecordDecoder::default().decode_parts(
                        wa::syncd_mutation::SyncdOperation::SET,
                        rec,
                        &keys,
                        key_id,
                        true,
                    ) {
                        // Says what it proved and no more. The key validating one
                        // record does not make the fold the culprit: a stale or
                        // truncated expected MAC produces this same mismatch with
                        // a fold that is perfectly correct.
                        Ok(_) => "the snapshot's key decodes its own record".to_string(),
                        // The class, not just the fact: `decode_record` refuses
                        // for a bad content MAC, a failed decryption, a malformed
                        // value and a missing index MAC, and only some of those
                        // are about the key.
                        Err(e) => format!("the snapshot's key failed on its own record: {e}"),
                    },
                }
            } else {
                "not probed".to_string()
            };

            // The identifying line stays at warn, because a collection that
            // strands itself has to be visible without turning logging up. The
            // MACs and the ltHash do not: a snapshot MAC is HMAC output under
            // the account's app-state key and the ltHash is an aggregate of the
            // collection's contents, and this failure repeats deterministically
            // -- at warn it would be a loop pouring key-derived material into a
            // log people paste into issues.
            warn!(
                target: "AppState",
                "Snapshot {} v{} MAC mismatch over {} records",
                collection_name,
                version,
                count
            );
            debug!(
                target: "AppState",
                "Snapshot {} v{} MAC mismatch: computed={}, expected={}, ltHash={}, \
                 the fold folded {} of {} records ({} carrying no index), \
                 key probe says {}",
                collection_name,
                version,
                hex::encode(&computed),
                hex::encode(mac_expected),
                hex::encode(&initial_state.hash[120..]),
                fold.folded,
                count,
                fold.unkeyed,
                key_probe
            );
            // The block list stays strict: rebuilding it from a record set
            // nobody can vouch for as a whole means talking to somebody who
            // was blocked.
            if collection_name == "critical_block" {
                return Err(AppStateError::SnapshotMACMismatch);
            }
            // Every other collection is accepted as diverged rather than
            // stranded. The server serves the same bytes on every retry, and
            // the snapshotMac it carries is the one the last writer computed
            // over its own ltHash: once a writer diverged, no fold of these
            // records can match it, and the peer recovery this would escalate
            // to is not answered for a collection larger than the primary sends
            // back. Refused, the collection stays at version 0 and every
            // mutation written to it (delete for me, star, mute) fails for good.
            //
            // What is still verified is what a server cannot forge: every
            // record below must pass its own index and value MACs under the
            // account's key, or the whole snapshot is refused. The latch is the
            // one a patch whose snapshotMac diverged already sets
            // (`isCollectionInMacMismatchFatal`): later patches skip the
            // comparison, and the next patch written from here carries a
            // snapshotMac over these authenticated records.
            warn!(
                target: "AppState",
                "Snapshot {} v{} accepted as diverged: its records authenticate, its aggregate MAC does not",
                collection_name,
                version
            );
            initial_state.mac_mismatch_fatal = true;
        } else {
            trace!(
                target: "AppState",
                "Snapshot {} v{} MAC validated",
                collection_name,
                version
            );
        }
    }

    // Decode the records and collect MACs in a single pass, over the same keyed
    // set the ltHash folded. A snapshot that repeats an index has one winner --
    // the last record for it -- and decoding the losers too would dispatch a
    // stale mutation beside the winning one. Event delivery is concurrent by
    // default, so the consumer can apply them in either order and end up with a
    // contact, mute or label that the snapshot we just authenticated does not
    // describe.
    let mut mutations = Vec::with_capacity(winners.len());
    let mut mutation_macs = Vec::with_capacity(winners.len());
    let mut decoder = BatchRecordDecoder::default();

    for parts in winners {
        let key_id = parts.key_id.ok_or(AppStateError::MissingKeyId)?;
        let keys = get_keys(key_id)?;

        let (mutation, macs) = decoder.decode_parts(
            wa::syncd_mutation::SyncdOperation::SET,
            parts,
            &keys,
            key_id,
            validate_macs,
        )?;

        mutation_macs.push(AppStateMutationMAC {
            index_mac: macs.index_mac,
            value_mac: macs.value_mac.to_vec(),
        });

        mutations.push(mutation);
    }

    // A snapshot can carry thousands of mutations, so the per-mutation lines
    // stay at TRACE (see `log_mutation_dispatched`); DEBUG gets only the
    // aggregate below.
    if log_enabled!(target: "AppState", Level::Debug) {
        debug!(
            target: "AppState",
            "Decoded {} v{} snapshot: {} mutations [{}]",
            collection_name,
            version,
            mutations.len(),
            mutation_summary(&mutations)
        );
    }

    Ok(ProcessedSnapshot {
        state: initial_state.clone(),
        mutations,
        mutation_macs,
    })
}

/// Process a single patch and decode its mutations.
///
/// This is a pure, synchronous function that processes a patch without
/// any async operations. Key and previous value lookup are done via callbacks.
///
/// # Arguments
/// * `patch` - The patch to process
/// * `state` - The current hash state (will be mutated in place)
/// * `get_keys` - Callback to get expanded keys for a key ID
/// * `get_prev_value_mac` - Callback to get previous value MAC for an index MAC
/// * `validate_macs` - Whether to validate MACs during processing
/// * `collection_name` - The collection name (for MAC validation)
///
/// # Returns
/// A `PatchProcessingResult` containing the new state and decoded mutations.
pub fn process_patch<F, G>(
    patch: &wa::SyncdPatch,
    state: &mut HashState,
    mut get_keys: F,
    mut get_prev_value_mac: G,
    validate_macs: bool,
    collection_name: &str,
) -> Result<PatchProcessingResult, AppStateError>
where
    F: FnMut(&[u8]) -> Result<Arc<ExpandedAppStateKeys>, AppStateError>,
    G: FnMut(&[u8]) -> Result<Option<Vec<u8>>, AppStateError>,
{
    // Capture original state before modification - needed for MAC validation logic
    // If original state was empty (version=0, hash all zeros), we cannot validate
    // snapshotMac because we don't have the baseline state the patch was built against.
    // This matches WhatsApp Web behavior which throws a retryable error in this case.
    let original_version = state.version;
    let original_hash_is_empty = state.hash == [0u8; 128];
    let had_no_prior_state = original_version == 0 && original_hash_is_empty;

    let patch_version = patch.version.version.unwrap_or(0);

    // WA Web: validatePatchVersion — strict monotonic version check.
    // Patch version must be exactly local_version + 1.  If not, WA Web throws
    // "syncd-version-check-error-local-version-{greater|less}-than-expected".
    // Skip this check when we have no prior state (version=0, empty hash),
    // since we don't have a baseline to validate against.
    let expected_version = original_version.saturating_add(1);
    if !had_no_prior_state && patch_version != expected_version {
        return Err(AppStateError::PatchVersionMismatch {
            expected: expected_version,
            got: patch_version,
        });
    }

    // SyncdOperation is an open enum: reject unknown operations up front,
    // before any state is mutated — the LTHash math below can only add
    // (SET) or subtract (REMOVE), so guessing at an unknown op corrupts the
    // hash in a way that only surfaces later as MismatchingLTHash.
    for m in &patch.mutations {
        known_op(m.operation)?;
    }

    // Reject missing authentication material before changing the caller's state.
    if validate_macs {
        patch
            .key_id
            .id
            .as_ref()
            .filter(|id| !id.is_empty())
            .ok_or(AppStateError::MissingKeyId)?;
        patch
            .patch_mac
            .as_ref()
            .ok_or(AppStateError::PatchMACMismatch)?;
        patch
            .snapshot_mac
            .as_ref()
            .ok_or(AppStateError::PatchSnapshotMACMismatch)?;
    }

    state.version = patch_version;

    // index_mac -> most-recent in-patch value MAC tail, filled as we iterate. Replaces a
    // reverse scan over patch.mutations[..idx] (O(n^2) total) with an O(1) lookup, mirroring
    // WA Web's WAWebSyncdAntiTampering Map. Recording the current value only after the lookup
    // keeps the old strictly-prior semantics: a mutation never matches itself, and a SET that
    // overwrites the same index earlier in the patch takes precedence over the DB value.
    let mut in_patch: HashMap<&[u8], &[u8]> = HashMap::with_capacity(patch.mutations.len());
    let (hash_update_result, result) = state.update_hash(&patch.mutations, |index_mac, idx| {
        // WA Web resolves every previous value against the store map fetched before
        // the loop; the in-patch overlay only models SET-overwrite collapse and must
        // never feed a REMOVE (a REMOVE preceded by a SET on the same index would
        // otherwise subtract the in-patch value instead of the store's).
        let is_remove = patch.mutations[idx]
            .operation
            .is_some_and(|op| op == wa::syncd_mutation::SyncdOperation::REMOVE);
        let prev = if !is_remove && let Some(value_mac) = in_patch.get(index_mac) {
            Some(value_mac.to_vec())
        } else {
            get_prev_value_mac(index_mac)?
        };
        // The operand `update_hash` just added for this SET, by the same rule it
        // used -- so the next SET on this index subtracts what the first one
        // contributed rather than the store's pre-patch value. A short blob is
        // folded there, so recording it only when it is 32 bytes long leaves the
        // first SET's operand added and never cancelled.
        //
        // Only a SET, because only a SET adds one. A REMOVE subtracts, and after
        // it the index holds nothing -- so recording its tail here would have a
        // later SET on that index subtract a value the patch had already taken
        // out. `update_hash` suppresses that lookup entirely, but only when
        // every mutation carries an index; one that does not drops the whole
        // patch to the legacy path, where this map is what answers.
        if !is_remove
            && let Some(rec) = patch.mutations[idx].record.as_option()
            && let Some(index) = rec.index.as_option().and_then(|i| i.blob.as_deref())
            && let Some(value) = rec.value.as_option().and_then(|v| v.blob.as_deref())
        {
            in_patch.insert(index, value_mac_tail(value));
        }
        Ok(prev)
    });
    result.map_err(|_| AppStateError::MismatchingLTHash)?;

    debug!(
        target: "AppState",
        "Patch {} v{}: {} mutations, ltHash ends with ...{}, hasMissingRemove={}",
        collection_name,
        state.version,
        patch.mutations.len(),
        hex::encode(&state.hash[120..]),
        hash_update_result.has_missing_remove
    );

    // Validate MACs if requested
    if validate_macs && let Some(key_id) = patch.key_id.id.as_ref() {
        let keys = get_keys(key_id)?;
        let verdict = validate_patch_macs(
            patch,
            state,
            &keys,
            collection_name,
            had_no_prior_state,
            hash_update_result.has_missing_remove,
        )?;
        if verdict.snapshot_mac_diverged && !state.mac_mismatch_fatal {
            log::warn!(
                target: "AppState",
                "Collection {collection_name} ltHash diverged at v{}: the patch is authentic \
                 (patchMac valid) but its snapshotMac cannot match again. Applying it and \
                 skipping the aggregate comparison from here, as WA Web does.",
                state.version
            );
            state.mac_mismatch_fatal = true;
        }
    }

    // Anti-tampering parity: a repeated index within the same operation of one patch
    // is fatal in WA Web (validateNoSameIndexForMultipleMutations -> SyncdFatalError),
    // and the cryptographic patch/snapshot MACs above don't catch it (a duplicate-index
    // patch still MACs correctly). Runs only on the validated inbound path.
    if validate_macs {
        detect_duplicate_index_in_patch(&patch.mutations)?;
    }

    // Decode all mutations and collect MACs in a single pass
    // SET and REMOVE are disjoint, and a patch is almost always all one or the
    // other, so sizing both lists to the full count wasted one allocation.
    let sets = patch
        .mutations
        .iter()
        .filter(|m| {
            matches!(
                known_op(m.operation),
                Ok(wa::syncd_mutation::SyncdOperation::SET)
            )
        })
        .count();
    let mut mutations = Vec::with_capacity(patch.mutations.len());
    let mut added_macs = Vec::with_capacity(sets);
    let mut removed_index_macs = Vec::with_capacity(patch.mutations.len() - sets);
    let mut decoder = BatchRecordDecoder::default();

    for m in &patch.mutations {
        if m.record.is_set() {
            let op = known_op(m.operation)?;

            let key_id = m
                .record
                .key_id
                .id
                .as_ref()
                .ok_or(AppStateError::MissingKeyId)?;
            let keys = get_keys(key_id)?;

            let (mutation, macs) = decoder.decode(op, &m.record, &keys, key_id, validate_macs)?;

            match op {
                wa::syncd_mutation::SyncdOperation::SET => {
                    added_macs.push(AppStateMutationMAC {
                        index_mac: macs.index_mac,
                        value_mac: macs.value_mac.to_vec(),
                    });
                }
                wa::syncd_mutation::SyncdOperation::REMOVE => {
                    removed_index_macs.push(macs.index_mac);
                }
                _ => return Err(AppStateError::UnsupportedSyncdOperation(op as i32)),
            }

            mutations.push(mutation);
        }
    }

    // Semantic summary of what the patch carried: the command is index[0],
    // already decoded above, so no extra crypto or parsing. Gated so a quiet
    // logger pays for nothing — particularly on full-sync snapshots, where
    // this would otherwise format thousands of entries per patch.
    if log_enabled!(target: "AppState", Level::Debug) {
        debug!(
            target: "AppState",
            "Decoded {} v{}: {} mutations [{}]",
            collection_name,
            state.version,
            mutations.len(),
            mutation_summary(&mutations)
        );
    }

    Ok(PatchProcessingResult {
        state: state.clone(),
        mutations,
        added_macs,
        removed_index_macs,
    })
}

/// Reject a patch that repeats an index within the same operation.
///
/// Mirrors WA Web `WAWebSyncdValidateMutations.validateNoSameIndexForMultipleMutations`,
/// which keeps one Set per operation (SET, REMOVE) and throws a fatal
/// `SAME_INDEX_FOR_MULTIPLE_MUTATIONS_IN_PATCH` when an index reappears in the same one.
/// WA Web keys on the decrypted index; the raw index_mac blob is a deterministic
/// function of that index, so keying on it is equivalent for detection.
fn detect_duplicate_index_in_patch(mutations: &[wa::SyncdMutation]) -> Result<(), AppStateError> {
    // index_macs are HMAC outputs (uniformly random), so a HashSet only buys
    // SipHash setup plus an allocation for no distribution benefit. A linear scan
    // wins at the patch sizes seen in practice — the same trade-off measured for
    // collect_unique_index_macs (#856). Set and Remove are deduped independently:
    // a Set and a Remove may legitimately carry the same index within one patch.
    let mut seen_set: Vec<&[u8]> = Vec::new();
    let mut seen_remove: Vec<&[u8]> = Vec::new();
    for m in mutations {
        let Some(rec) = m.record.as_option() else {
            continue;
        };
        let Some(index_mac) = rec.index.as_option().and_then(|i| i.blob.as_deref()) else {
            continue;
        };
        let op = known_op(m.operation)?;
        let seen = match op {
            wa::syncd_mutation::SyncdOperation::SET => &mut seen_set,
            wa::syncd_mutation::SyncdOperation::REMOVE => &mut seen_remove,
            _ => return Err(AppStateError::UnsupportedSyncdOperation(op as i32)),
        };
        if seen.contains(&index_mac) {
            return Err(AppStateError::DuplicateIndexInPatch);
        }
        seen.push(index_mac);
    }
    Ok(())
}

/// Outcome of validating a patch's two aggregate MACs.
///
/// Only `patchMac` failures are errors. A `snapshotMac` failure is reported here
/// instead, because it is not a statement about the patch — see
/// [`validate_patch_macs`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PatchMacVerdict {
    /// The patch's `snapshotMac` disagreed with the ltHash this client computed,
    /// so the local aggregate state has diverged from the sender's.
    pub snapshot_mac_diverged: bool,
}

/// Validate the patch and snapshot MACs for a patch.
///
/// This is a pure function that validates the MACs without any I/O.
///
/// The two MACs answer different questions, so they fail differently:
///
/// * `patchMac` is an HMAC over the patch's own bytes under the app-state key,
///   which the server does not hold. It is the only proof of authorship, and a
///   mismatch is fatal. WA Web checks it first (`WAWebSyncdAntiTampering`, `K`).
/// * `snapshotMac` is an HMAC over the *sender's* post-patch ltHash. It agrees
///   only while the receiver's aggregate state is byte-identical to the
///   sender's, so once a collection diverges it can never match again — for any
///   patch, from any device, forever. Rejecting on it would freeze the
///   collection on the base already proven unusable, so WA Web reports it and
///   keeps going (`z`: "skip fatal after snapshot mac mismatch"), which is what
///   [`PatchMacVerdict::snapshot_mac_diverged`] carries back to the caller.
///   Because `patchMac` covers `snapshotMac`, a valid `patchMac` also proves the
///   `snapshotMac` is the one the legitimate sender wrote — a server cannot
///   forge a divergence.
///
/// # Arguments
/// * `patch` - The patch to validate
/// * `state` - The hash state AFTER applying the patch mutations. Its
///   [`HashState::mac_mismatch_fatal`] flag suppresses the `snapshotMac`
///   comparison entirely, mirroring WA Web's `if (E && k) return null`.
/// * `keys` - The expanded app state keys for MAC computation
/// * `collection_name` - The collection name
/// * `had_no_prior_state` - True for the genesis patch (version 1) seeding an empty
///   collection. Its ltHash is the known empty baseline, so the aggregate MACs are
///   still computable and a genesis patch that *omits* either one is treated as
///   tampering: that is the curated-baseline attack, where a server serves a
///   record set with the aggregate MACs stripped. The empty + non-genesis case
///   (a patch that can't anchor the ltHash) is rejected upstream in
///   `process_patch_list` as a retryable resync.
/// * `has_missing_remove` - If true, a REMOVE mutation was missing its previous value.
///   WhatsApp Web reports this as MAC-failure telemetry, but it does not make
///   aggregate MAC mismatches acceptable.
pub fn validate_patch_macs(
    patch: &wa::SyncdPatch,
    state: &HashState,
    keys: &ExpandedAppStateKeys,
    collection_name: &str,
    _had_no_prior_state: bool,
    has_missing_remove: bool,
) -> Result<PatchMacVerdict, AppStateError> {
    match patch.patch_mac.as_ref() {
        Some(patch_mac) => {
            let version = patch.version.version.unwrap_or(0);
            let computed_patch =
                generate_patch_mac(patch, collection_name, &keys.patch_mac, version);
            if !bool::from(computed_patch.as_slice().ct_eq(patch_mac)) {
                debug!(
                    target: "AppState",
                    "Patch {} v{} patchMAC MISMATCH, hasMissingRemove={}",
                    collection_name,
                    state.version,
                    has_missing_remove
                );
                return Err(AppStateError::PatchMACMismatch);
            }
        }
        None => return Err(AppStateError::PatchMACMismatch),
    }

    if patch.snapshot_mac.is_none() {
        return Err(AppStateError::PatchSnapshotMACMismatch);
    }

    // Already known to be diverged: WA Web short-circuits before recomputing.
    if state.mac_mismatch_fatal {
        return Ok(PatchMacVerdict {
            snapshot_mac_diverged: false,
        });
    }

    if let Some(snap_mac) = patch.snapshot_mac.as_ref() {
        let computed_snap = state.generate_snapshot_mac(collection_name, &keys.snapshot_mac);
        trace!(
            target: "AppState",
            "Patch {} v{} snapshotMAC: computed={}, expected={}",
            collection_name,
            state.version,
            hex::encode(&computed_snap),
            hex::encode(snap_mac)
        );
        if !bool::from(computed_snap.as_slice().ct_eq(snap_mac)) {
            debug!(
                target: "AppState",
                "Patch {} v{} snapshotMAC MISMATCH! ltHash=...{}, hasMissingRemove={}",
                collection_name,
                state.version,
                hex::encode(&state.hash[120..]),
                has_missing_remove
            );
            return Ok(PatchMacVerdict {
                snapshot_mac_diverged: true,
            });
        }
    } else {
        // Omission is not aggregate divergence; no patch may skip authentication.
        return Err(AppStateError::PatchSnapshotMACMismatch);
    }

    Ok(PatchMacVerdict::default())
}

/// The records a keyed snapshot actually describes: one per index, the last of
/// any run.
///
/// Mirrors the `Map` WA Web builds in `WAWebSyncdAntiTampering`, and must stay in
/// step with [`HashState::update_hash_from_records`] -- the ltHash is folded over
/// this same set, and a snapshot whose MAC we accepted has to be the snapshot we
/// then decode.
///
/// Which is why a record carrying no index is keyed here too, on the empty
/// slice, exactly as the fold keys it. Letting every such record through as its
/// own winner read as "they cannot collide" and was the same mistake the fold
/// made: WA Web keys on `hex(index.blob)`, `hex` of an absent buffer is the
/// empty string, and they all collide there. Keeping the two in step matters
/// more than either answer on its own -- the fold decides which MAC we accept
/// and this decides what we then decrypt, so a disagreement means accepting a
/// snapshot on one set of records and storing another.
fn last_record_per_index<R: SnapshotRecord>(records: &[R]) -> Vec<&R> {
    if records.len() > crate::hash::MAC_DEDUP_SCAN_LIMIT {
        let mut positions = Vec::with_capacity(records.len());
        positions.extend(records.iter().enumerate().filter_map(|(position, record)| {
            record.parts().value_blob.is_some().then_some(position)
        }));
        sort_snapshot_positions(&mut positions, R::sort_keys(records), records.len());
        return positions
            .into_iter()
            .map(|position| &records[position])
            .collect();
    }

    let mut winners = Vec::with_capacity(records.len());
    let mut seen: Vec<&[u8]> = Vec::new();
    // Backwards, so the first hit for an index is its last record.
    for rec in records.iter().rev() {
        // Skipped for the same reason the fold skips it: a record with no value
        // blob contributes no value MAC, so it is not part of what the accepted
        // MAC describes. Letting it win an index anyway is worse than letting it
        // through -- it displaces the record that *was* folded, so the two
        // passes disagree about a snapshot that is otherwise perfectly ordinary.
        if rec.parts().value_blob.is_none() {
            continue;
        }
        let index_mac = snapshot_index_mac(rec);
        if !seen.contains(&index_mac) {
            seen.push(index_mac);
            winners.push(rec);
        }
    }
    winners.reverse();
    winners
}

fn snapshot_index_mac(record: &impl SnapshotRecord) -> &[u8] {
    record.parts().index_mac.unwrap_or_default()
}

fn fold_snapshot_winners<R: SnapshotRecord>(
    state: &mut HashState,
    records: &[R],
    winners: &[&R],
) -> FoldReport {
    let mut valueless = 0;
    let mut unkeyed = 0;
    for record in records {
        if record.parts().value_blob.is_none() {
            valueless += 1;
        } else if snapshot_index_mac(record).is_empty() {
            unkeyed += 1;
        }
    }
    let operands = winners
        .iter()
        .filter_map(|record| record.parts().value_blob.map(value_mac_tail));
    let folded = WAPATCH_INTEGRITY.add_from_iter(&mut state.hash, operands);
    FoldReport {
        folded,
        unkeyed,
        valueless,
    }
}

/// Validate a snapshot MAC.
///
/// This is a pure function that validates the snapshot MAC without any I/O.
pub fn validate_snapshot_mac(
    snapshot: &wa::SyncdSnapshot,
    state: &HashState,
    keys: &ExpandedAppStateKeys,
    collection_name: &str,
) -> Result<(), AppStateError> {
    // A missing snapshot mac is a validation failure, not a skip (matches WA Web
    // and process_snapshot's enforced gate).
    let Some(mac_expected) = snapshot.mac.as_ref() else {
        return Err(AppStateError::SnapshotMACMissing);
    };
    let computed = state.generate_snapshot_mac(collection_name, &keys.snapshot_mac);
    if !bool::from(computed.as_slice().ct_eq(mac_expected)) {
        return Err(AppStateError::SnapshotMACMismatch);
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::hash::{generate_content_mac, generate_index_mac};
    use crate::keys::expand_app_state_keys;
    use crate::lthash::WAPATCH_INTEGRITY;
    use wacore_libsignal::crypto::aes_256_cbc_encrypt_into;
    use waproto::protobuf::Message;

    #[test]
    fn snapshot_winners_recover_input_order_in_the_existing_buffer() {
        for (record_count, indices) in [
            (8, &[][..]),
            (12, &[10, 2][..]),
            (8, &[7, 1, 5, 3, 0, 4][..]),
            (4, &[3, 2, 1, 0][..]),
        ] {
            let mut positions = Vec::with_capacity(record_count);
            positions.extend_from_slice(indices);
            let pointer = positions.as_ptr();
            restore_snapshot_order(&mut positions, record_count);
            let mut expected = indices.to_vec();
            expected.sort_unstable();
            assert_eq!(positions, expected);
            assert_eq!(positions.as_ptr(), pointer);
        }
    }

    /// Sign a genesis (v1) patch's aggregate MACs the way a legitimate server does,
    /// so it passes the validation `validate_patch_macs` now enforces for genesis.
    /// A validate-off probe run reproduces the resulting ltHash to MAC over.
    fn sign_genesis_patch(
        patch: &mut wa::SyncdPatch,
        keys: &ExpandedAppStateKeys,
        collection: &str,
    ) {
        let mut probe = HashState::default();
        let gk = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let gp = |_: &[u8]| Ok(None);
        process_patch(patch, &mut probe, gk, gp, false, collection).expect("probe apply");
        patch.snapshot_mac = Some(probe.generate_snapshot_mac(collection, &keys.snapshot_mac));
        let version = patch.version.version.unwrap_or(0);
        patch.patch_mac = Some(generate_patch_mac(
            patch,
            collection,
            &keys.patch_mac,
            version,
        ));
    }

    fn create_encrypted_record(
        op: wa::syncd_mutation::SyncdOperation,
        index_mac: &[u8],
        keys: &ExpandedAppStateKeys,
        key_id: &[u8],
        timestamp: i64,
    ) -> wa::SyncdRecord {
        // The `index_mac` arg is the index identity bytes; the stored index blob is
        // their HMAC, so the record stays valid under unconditional index-MAC checks.
        let action_data = {
            let mut proto = wa::SyncActionData::default();
            proto.index = Some(index_mac.to_vec());
            proto.value = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncActionValue::default();
                proto.timestamp = Some(timestamp);
                proto
            });
            proto
        };
        let plaintext = action_data.encode_to_vec();

        let iv = vec![0u8; 16];
        let mut ciphertext = Vec::new();
        aes_256_cbc_encrypt_into(&plaintext, &keys.value_encryption, &iv, &mut ciphertext)
            .expect("test data should be valid");

        let mut value_with_iv = iv;
        value_with_iv.extend_from_slice(&ciphertext);
        let value_mac = generate_content_mac(op, &value_with_iv, key_id, &keys.value_mac);
        let mut value_blob = value_with_iv;
        value_blob.extend_from_slice(&value_mac);

        {
            let mut proto = wa::SyncdRecord::default();
            proto.index = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdIndex::default();
                proto.blob = Some(generate_index_mac(index_mac, &keys.index));
                proto
            });
            proto.value = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdValue::default();
                proto.blob = Some(value_blob);
                proto
            });
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.to_vec());
                proto
            });
            proto
        }
    }

    /// A run of one index and three records with no index describe two things,
    /// and both passes have to say two -- the last of the run and the last of
    /// the unkeyed.
    #[test]
    fn the_decode_set_is_the_set_the_fold_folded() {
        fn record(index: Option<&[u8]>, value_mac: u8) -> wa::SyncdRecord {
            let mut blob = vec![0u8; 16];
            blob.extend_from_slice(&[value_mac; 32]);
            {
                let mut proto = wa::SyncdRecord::default();
                proto.index = waproto::protobuf::MessageField::some({
                    let mut proto = wa::SyncdIndex::default();
                    proto.blob = index.map(<[u8]>::to_vec);
                    proto
                });
                proto.value = waproto::protobuf::MessageField::some({
                    let mut proto = wa::SyncdValue::default();
                    proto.blob = Some(blob);
                    proto
                });
                proto
            }
        }

        // One ordinary index carrying a run of two, and three records with no
        // index at all: five records describing two things.
        let records = [
            record(Some(&[0x01; 32]), 0x11),
            record(None, 0x22),
            record(Some(&[0x01; 32]), 0x33),
            record(None, 0x44),
            record(None, 0x55),
        ];

        for copies in [1, 20] {
            let records: Vec<_> = records
                .iter()
                .cloned()
                .cycle()
                .take(records.len() * copies)
                .collect();
            let mut state = HashState::default();
            let fold = state.update_hash_from_records(&records);
            let winners = last_record_per_index(&records);
            let mut reused = HashState::default();
            assert_eq!(fold_snapshot_winners(&mut reused, &records, &winners), fold);
            assert_eq!(reused.hash, state.hash);

            assert_eq!(fold.folded, 2);
            assert_eq!(winners.len(), fold.folded);
            assert_eq!(fold.unkeyed, 3 * copies);
            let winner_macs: Vec<_> = winners
                .iter()
                .map(|record| record.value.blob.as_ref().unwrap()[16])
                .collect();
            assert_eq!(winner_macs, [0x33, 0x55]);

            let mut snapshot = wa::SyncdSnapshot::default();
            snapshot.records = records;
            let view = wa::SyncdSnapshotOwnedView::from_owned(&snapshot).unwrap();
            let records = view.records();
            let winners = last_record_per_index(records);
            let mut viewed_state = HashState::default();
            assert_eq!(
                fold_snapshot_winners(&mut viewed_state, records, &winners),
                fold
            );
            assert_eq!(viewed_state.hash, state.hash);
            let viewed_macs: Vec<_> = winners
                .iter()
                .map(|record| record.value.blob.unwrap()[16])
                .collect();
            assert_eq!(viewed_macs, winner_macs);
        }
    }

    /// The regression the invariant above did not catch on its own: a record
    /// with no value blob is skipped by the fold, so it must not be allowed to
    /// win an index from the record that *was* folded. Every record here is
    /// perfectly ordinary except the last, and the snapshot is one the server
    /// could send.
    #[test]
    fn a_record_with_no_value_cannot_displace_the_one_that_folded() {
        let mut blob = vec![0u8; 16];
        blob.extend_from_slice(&[0x11; 32]);
        let records = vec![
            {
                let mut proto = wa::SyncdRecord::default();
                proto.index = waproto::protobuf::MessageField::some({
                    let mut proto = wa::SyncdIndex::default();
                    proto.blob = Some(vec![0x01; 32]);
                    proto
                });
                proto.value = waproto::protobuf::MessageField::some({
                    let mut proto = wa::SyncdValue::default();
                    proto.blob = Some(blob);
                    proto
                });
                proto
            },
            // Same index, no value: later in the run, and so the winner under a
            // dedup that only looks at indices.
            {
                let mut proto = wa::SyncdRecord::default();
                proto.index = waproto::protobuf::MessageField::some({
                    let mut proto = wa::SyncdIndex::default();
                    proto.blob = Some(vec![0x01; 32]);
                    proto
                });
                proto.value = waproto::protobuf::MessageField::some({
                    let mut proto = wa::SyncdValue::default();
                    proto.blob = None;
                    proto
                });
                proto
            },
        ];

        let mut state = HashState::default();
        let fold = state.update_hash_from_records(&records);
        let winners = last_record_per_index(&records);

        assert_eq!(fold.folded, 1, "only the record carrying a value folded");
        assert_eq!(winners.len(), 1, "and only that record is decoded");
        assert!(
            winners[0].value.blob.is_some(),
            "the winner is the folded record, not the valueless one that followed it"
        );
    }

    /// A snapshot carrying a record with no value blob is refused, not quietly
    /// folded around. Both passes leave such a record out to stay in step, so
    /// without this the two would agree to ignore it and a malformed snapshot
    /// would validate and be stored as though it were whole -- where before it
    /// was rejected at the decode.
    #[test]
    fn a_snapshot_with_a_valueless_record_is_refused() {
        let mut blob = vec![0u8; 16];
        blob.extend_from_slice(&[0x11; 32]);
        let snapshot = {
            let mut proto = wa::SyncdSnapshot::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(7);
                proto
            });
            proto.records = vec![
                {
                    let mut proto = wa::SyncdRecord::default();
                    proto.index = waproto::protobuf::MessageField::some({
                        let mut proto = wa::SyncdIndex::default();
                        proto.blob = Some(vec![0x01; 32]);
                        proto
                    });
                    proto.value = waproto::protobuf::MessageField::some({
                        let mut proto = wa::SyncdValue::default();
                        proto.blob = Some(blob);
                        proto
                    });
                    proto
                },
                {
                    let mut proto = wa::SyncdRecord::default();
                    proto.index = waproto::protobuf::MessageField::some({
                        let mut proto = wa::SyncdIndex::default();
                        proto.blob = Some(vec![0x02; 32]);
                        proto
                    });
                    proto.value = waproto::protobuf::MessageField::some({
                        let mut proto = wa::SyncdValue::default();
                        proto.blob = None;
                        proto
                    });
                    proto
                },
            ];
            proto
        };

        let mut state = HashState::default();
        // Refused before the MAC is even reached, so it needs no key and no mac.
        let err = process_snapshot(
            &snapshot,
            &mut state,
            |_| panic!("a valueless record is refused before any key is looked up"),
            true,
            "regular_low",
        )
        .expect_err("a snapshot with a valueless record must be refused");
        assert!(matches!(err, AppStateError::MissingValueBlob), "{err:?}");
    }

    #[test]
    fn test_process_snapshot_basic() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let index_mac = vec![1; 32];

        let record = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &index_mac,
            &keys,
            &key_id,
            1234567890,
        );

        let snapshot = {
            let mut proto = wa::SyncdSnapshot::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto.records = vec![record];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));

        let mut state = HashState::default();
        let result = process_snapshot(&snapshot, &mut state, get_keys, false, "regular")
            .expect("test data should be valid");

        assert_eq!(result.state.version, 1);
        assert_eq!(result.mutations.len(), 1);
        assert_eq!(result.mutation_macs.len(), 1);
        // Exact MAC bytes (not just counts): catches empty/swapped MACs.
        assert_eq!(
            result.mutation_macs[0].index_mac,
            generate_index_mac(&index_mac, &keys.index)
        );
        assert!(!result.mutation_macs[0].value_mac.is_empty());
        assert_ne!(
            result.mutation_macs[0].index_mac,
            result.mutation_macs[0].value_mac
        );
        assert_eq!(
            result.mutations[0]
                .action_value
                .as_ref()
                .and_then(|v| v.timestamp),
            Some(1234567890)
        );

        let view = wa::SyncdSnapshotOwnedView::from_owned(&snapshot).unwrap();
        let mut view_state = HashState::default();
        let viewed =
            process_snapshot_view(view.view(), &mut view_state, get_keys, false, "regular")
                .expect("view and owned snapshots decode the same records");
        assert_eq!(view_state.hash, state.hash);
        assert_eq!(viewed.state.version, result.state.version);
        assert_eq!(
            viewed.mutations[0].action_value,
            result.mutations[0].action_value
        );
        assert_eq!(
            viewed.mutation_macs[0].index_mac,
            result.mutation_macs[0].index_mac
        );
        assert_eq!(
            viewed.mutation_macs[0].value_mac,
            result.mutation_macs[0].value_mac
        );
    }

    /// A snapshot whose records authenticate under `keys`, signed with a
    /// snapshotMac over `signed_hash` instead of the ltHash of those records.
    fn snapshot_signed_over(
        records: Vec<wa::SyncdRecord>,
        keys: &ExpandedAppStateKeys,
        key_id: &[u8],
        collection: &str,
        signed_hash: Option<[u8; 128]>,
    ) -> wa::SyncdSnapshot {
        let version = 9;
        let mut folded = HashState {
            version,
            ..Default::default()
        };
        let records_hash = {
            let mut state = folded.clone();
            state.update_hash_from_records(&records);
            state.hash
        };
        folded.hash = signed_hash.unwrap_or(records_hash);
        let mut proto = wa::SyncdSnapshot::default();
        proto.version = waproto::protobuf::MessageField::some({
            let mut proto = wa::SyncdVersion::default();
            proto.version = Some(version);
            proto
        });
        proto.records = records;
        proto.mac = Some(folded.generate_snapshot_mac(collection, &keys.snapshot_mac));
        proto.key_id = waproto::protobuf::MessageField::some({
            let mut proto = wa::KeyId::default();
            proto.id = Some(key_id.to_vec());
            proto
        });
        proto
    }

    fn two_authentic_records(keys: &ExpandedAppStateKeys, key_id: &[u8]) -> Vec<wa::SyncdRecord> {
        [(&[1u8; 32], 1_700_000_000), (&[2u8; 32], 1_700_000_001)]
            .into_iter()
            .map(|(index, timestamp)| {
                create_encrypted_record(
                    wa::syncd_mutation::SyncdOperation::SET,
                    index,
                    keys,
                    key_id,
                    timestamp,
                )
            })
            .collect()
    }

    /// The server keeps serving a snapshot whose snapshotMac was computed over
    /// an ltHash no fold of its records produces. Refusing it strands the
    /// collection at version 0 for good, so it is applied with the divergence
    /// latched, and its ltHash is the fold of the records it carries.
    #[test]
    fn a_diverged_snapshot_with_authentic_records_applies_latched() {
        let keys = expand_app_state_keys(&[7u8; 32]);
        let key_id = b"diverged-snapshot-key".to_vec();
        let records = two_authentic_records(&keys, &key_id);
        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));

        let valid = snapshot_signed_over(records.clone(), &keys, &key_id, "regular_high", None);
        let mut valid_state = HashState::default();
        let accepted = process_snapshot(&valid, &mut valid_state, get_keys, true, "regular_high")
            .expect("a snapshot whose MAC matches applies");
        assert!(
            !accepted.state.mac_mismatch_fatal,
            "a matching MAC latches nothing"
        );

        let diverged =
            snapshot_signed_over(records, &keys, &key_id, "regular_high", Some([0x5a; 128]));
        let mut state = HashState::default();
        let result = process_snapshot(&diverged, &mut state, get_keys, true, "regular_high")
            .expect(
                "authentic records under a diverged snapshotMac must not strand the collection",
            );

        assert!(result.state.mac_mismatch_fatal, "the divergence is latched");
        assert_eq!(result.state.version, 9);
        assert_eq!(result.mutations.len(), 2, "every record is applied");
        assert_eq!(result.mutation_macs.len(), 2);
        assert_eq!(
            result.state.hash, accepted.state.hash,
            "the ltHash is the fold of the records, not the one the MAC was signed over"
        );
    }

    /// Accepting a diverged snapshot rests on every record authenticating on
    /// its own; one that does not still refuses the whole snapshot.
    #[test]
    fn a_diverged_snapshot_with_a_forged_record_is_refused() {
        let keys = expand_app_state_keys(&[7u8; 32]);
        let key_id = b"diverged-snapshot-key".to_vec();
        let mut records = two_authentic_records(&keys, &key_id);
        let blob = records[1]
            .value
            .as_option_mut()
            .and_then(|value| value.blob.as_mut())
            .expect("value blob");
        let last = blob.len() - 1;
        blob[last] ^= 0xff;
        let diverged =
            snapshot_signed_over(records, &keys, &key_id, "regular_high", Some([0x5a; 128]));
        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));

        let mut state = HashState::default();
        let err = process_snapshot(&diverged, &mut state, get_keys, true, "regular_high")
            .expect_err("a record failing its own MAC must refuse the snapshot");
        assert!(
            matches!(err, AppStateError::MismatchingContentMAC),
            "expected the record's content MAC failure, got {err:?}"
        );
    }

    /// The block list is never rebuilt from a record set whose aggregate MAC
    /// does not match.
    #[test]
    fn a_diverged_block_list_snapshot_is_still_refused() {
        let keys = expand_app_state_keys(&[7u8; 32]);
        let key_id = b"diverged-snapshot-key".to_vec();
        let diverged = snapshot_signed_over(
            two_authentic_records(&keys, &key_id),
            &keys,
            &key_id,
            "critical_block",
            Some([0x5a; 128]),
        );
        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));

        let mut state = HashState::default();
        let err = process_snapshot(&diverged, &mut state, get_keys, true, "critical_block")
            .expect_err("the block list keeps refusing a diverged snapshot");
        assert!(
            matches!(err, AppStateError::SnapshotMACMismatch),
            "got {err:?}"
        );
    }

    #[test]
    fn process_snapshot_rejects_missing_mac_when_validating() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let record = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &[1u8; 32],
            &keys,
            &key_id,
            1234567890,
        );
        // Snapshot WITHOUT a `mac` field — must fail validation, not be accepted.
        let snapshot = {
            let mut proto = wa::SyncdSnapshot::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto.records = vec![record];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };
        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let mut state = HashState::default();
        let err = process_snapshot(&snapshot, &mut state, get_keys, true, "regular")
            .expect_err("missing snapshot mac must fail when validating");
        assert!(
            matches!(err, AppStateError::SnapshotMACMissing),
            "a snapshot with no MAC must be distinguishable from one whose MAC differs, got {err:?}"
        );
    }

    #[test]
    fn process_snapshot_rejects_missing_key_id_when_validating() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let record = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &[1u8; 32],
            &keys,
            &key_id,
            1234567890,
        );
        // mac present but top-level key_id absent — the other branch of the gate.
        let snapshot = {
            let mut proto = wa::SyncdSnapshot::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto.records = vec![record];
            proto.mac = Some(vec![9u8; 32]);
            proto.key_id = waproto::protobuf::MessageField::none();
            proto
        };
        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let mut state = HashState::default();
        let err = process_snapshot(&snapshot, &mut state, get_keys, true, "regular")
            .expect_err("missing snapshot key_id must fail when validating");
        assert!(
            matches!(err, AppStateError::SnapshotMACMissing),
            "no key id means nothing to compare against, not a differing MAC, got {err:?}"
        );
    }

    /// Deterministic reproduction of the fresh-pairing race that PR #972 works
    /// around. The critical `critical_unblock_low` snapshot (the account's saved
    /// contacts + push name) can arrive before the encrypted app-state key-share
    /// has been processed, when a heavy history sync saturates the stream at
    /// pairing time. The SAME snapshot fails to decode with `KeyNotFound` while
    /// the key is still in flight, and decodes cleanly the instant the key lands
    /// — proving the failure is purely a key-ORDERING race, not a bad snapshot.
    ///
    /// Mirrors the field symptom: `critical_unblock_low v3: N records` failing
    /// with "didn't find app state key" (`AppStateProcessor::get_app_state_key`
    /// -> `backend.get_sync_key` returning `None` -> this `get_keys` closure
    /// returning `KeyNotFound`).
    #[test]
    fn critical_snapshot_fails_key_not_found_until_key_share_lands() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"appstate-sync-key-1".to_vec();

        // A critical_unblock_low-style snapshot carrying a contact record.
        let record = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &[1u8; 32],
            &keys,
            &key_id,
            1_700_000_000,
        );
        let snapshot = {
            let mut proto = wa::SyncdSnapshot::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(3);
                proto
            });
            proto.records = vec![record];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };

        // Leg 1 — key-share NOT yet processed: the decode fails with KeyNotFound,
        // exactly the "didn't find app state key" the paired companion hits.
        let key_missing = |_: &[u8]| -> Result<Arc<ExpandedAppStateKeys>, AppStateError> {
            Err(AppStateError::KeyNotFound)
        };
        let mut state = HashState::default();
        let err = process_snapshot(
            &snapshot,
            &mut state,
            key_missing,
            false,
            "critical_unblock_low",
        )
        .expect_err("must fail while the key-share is still in flight");
        assert!(
            matches!(err, AppStateError::KeyNotFound),
            "expected KeyNotFound (the 'didn't find app state key' failure), got {err:?}"
        );

        // Leg 2 — key-share lands: the SAME snapshot decodes cleanly. The failure
        // was ordering, not the snapshot — so the fix is about ensuring the key is
        // present (event-driven), never about the snapshot or a longer fixed wait.
        let key_present = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let mut state2 = HashState::default();
        let result = process_snapshot(
            &snapshot,
            &mut state2,
            key_present,
            false,
            "critical_unblock_low",
        )
        .expect("the same snapshot must decode once the key is present");
        assert_eq!(result.state.version, 3);
        assert_eq!(result.mutations.len(), 1, "the contact record must apply");
    }

    #[test]
    fn test_process_patch_basic() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let index_mac = vec![1; 32];

        let record = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &index_mac,
            &keys,
            &key_id,
            1234567890,
        );

        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(2);
                proto
            });
            proto.mutations = vec![{
                let mut proto = wa::SyncdMutation::default();
                proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
                proto.record = waproto::protobuf::MessageField::some(record);
                proto
            }];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let get_prev = |_: &[u8]| Ok(None);

        let mut state = HashState::default();
        let result = process_patch(&patch, &mut state, get_keys, get_prev, false, "regular")
            .expect("test data should be valid");

        assert_eq!(result.state.version, 2);
        assert_eq!(result.mutations.len(), 1);
        assert_eq!(result.added_macs.len(), 1);
        // Exact MAC bytes (not just counts): catches empty/swapped MACs.
        assert_eq!(
            result.added_macs[0].index_mac,
            generate_index_mac(&index_mac, &keys.index)
        );
        assert!(!result.added_macs[0].value_mac.is_empty());
        assert_ne!(
            result.added_macs[0].index_mac,
            result.added_macs[0].value_mac
        );
        assert!(result.removed_index_macs.is_empty());
    }

    /// SyncdOperation is open: a wire value beyond SET/REMOVE must fail the
    /// patch with a typed error before any hash math, not be folded into SET
    /// (the closed-enum behavior) and corrupt the LTHash.
    #[test]
    fn test_process_patch_rejects_unknown_operation() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let index_mac = vec![1; 32];

        let record = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &index_mac,
            &keys,
            &key_id,
            1234567890,
        );

        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(2);
                proto
            });
            proto.mutations = vec![{
                let mut proto = wa::SyncdMutation::default();
                proto.operation = Some(waproto::protobuf::EnumValue::Unknown(7));
                proto.record = waproto::protobuf::MessageField::some(record);
                proto
            }];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let get_prev = |_: &[u8]| Ok(None);

        let mut state = HashState::default();
        let before = state.hash;
        let err = process_patch(&patch, &mut state, get_keys, get_prev, false, "regular")
            .expect_err("unknown operation must be rejected");

        assert!(matches!(err, AppStateError::UnsupportedSyncdOperation(7)));
        assert_eq!(state.hash, before, "hash must be untouched on rejection");
        assert_eq!(state.version, 0, "version must be untouched on rejection");
    }

    fn state_at(version: u64, hash: u8) -> HashState {
        HashState {
            version,
            hash: [hash; 128],
            index_value_map: HashMap::new(),
            mac_mismatch_fatal: false,
            bootstrapped: false,
        }
    }

    /// A snapshotMAC mismatch is divergence, not tampering: it is reported so
    /// the caller can latch the collection, never raised as an error. Only the
    /// patchMAC proves authorship, and it is checked first.
    #[test]
    fn validate_patch_macs_reports_snapshot_divergence_instead_of_failing() {
        let keys = expand_app_state_keys(&[7u8; 32]);
        let mut patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(2);
                proto
            });
            proto.snapshot_mac = Some(vec![0u8; 32]);
            proto
        };
        patch.patch_mac = Some(generate_patch_mac(&patch, "regular", &keys.patch_mac, 2));
        let state = state_at(2, 3);

        let verdict = validate_patch_macs(&patch, &state, &keys, "regular", false, true)
            .expect("an authentic patch must not fail on the aggregate ltHash");

        assert!(verdict.snapshot_mac_diverged);
    }

    /// Once the collection is latched, the comparison is skipped entirely —
    /// WA Web's `if (E && k) return null`.
    #[test]
    fn validate_patch_macs_skips_snapshot_comparison_once_latched() {
        let keys = expand_app_state_keys(&[7u8; 32]);
        let mut patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(3);
                proto
            });
            proto.snapshot_mac = Some(vec![0u8; 32]);
            proto
        };
        patch.patch_mac = Some(generate_patch_mac(&patch, "regular", &keys.patch_mac, 3));
        let mut state = state_at(3, 3);
        state.mac_mismatch_fatal = true;

        let verdict = validate_patch_macs(&patch, &state, &keys, "regular", false, false)
            .expect("a latched collection must not re-raise the mismatch");

        assert!(
            !verdict.snapshot_mac_diverged,
            "a latched collection must not re-report divergence it already acted on"
        );
    }

    /// Latching never weakens the patchMAC: it is the only proof the server
    /// cannot forge, so it stays fatal even for a diverged collection.
    #[test]
    fn validate_patch_macs_rejects_patch_mismatch_even_when_latched() {
        let keys = expand_app_state_keys(&[7u8; 32]);
        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(2);
                proto
            });
            proto.patch_mac = Some(vec![0u8; 32]);
            proto
        };
        let mut state = state_at(2, 5);
        state.mac_mismatch_fatal = true;

        let err = validate_patch_macs(&patch, &state, &keys, "regular", false, true)
            .expect_err("neither latching nor hasMissingRemove is a patchMAC bypass");

        assert!(matches!(err, AppStateError::PatchMACMismatch));
    }

    // F2: WA Web validates the aggregate MACs on every patch, genesis included.
    // A genesis patch that OMITS one is the curated-baseline attack and stays
    // fatal — omission is not divergence.

    #[test]
    fn validate_patch_macs_rejects_genesis_tampered_patch_mac() {
        let keys = expand_app_state_keys(&[7u8; 32]);
        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto.patch_mac = Some(vec![0u8; 32]);
            proto
        };
        let err = validate_patch_macs(&patch, &state_at(1, 5), &keys, "regular", true, false)
            .expect_err("genesis patchMAC must be validated, not skipped");
        assert!(matches!(err, AppStateError::PatchMACMismatch));
    }

    #[test]
    fn validate_patch_macs_rejects_genesis_missing_patch_mac() {
        let keys = expand_app_state_keys(&[7u8; 32]);
        // No snapshot_mac and no patch_mac: a curated baseline with the aggregate
        // MAC stripped. The server can't forge it (no app-state key), so a genesis
        // patch that omits it must be rejected rather than silently accepted.
        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto
        };
        let err = validate_patch_macs(&patch, &state_at(1, 5), &keys, "regular", true, false)
            .expect_err("genesis patch without patchMAC must be rejected");
        assert!(matches!(err, AppStateError::PatchMACMismatch));
    }

    #[test]
    fn validate_patch_macs_rejects_genesis_missing_snapshot_mac() {
        let keys = expand_app_state_keys(&[7u8; 32]);
        // Valid patchMac but snapshotMac stripped: there is no aggregate to
        // anchor the fresh baseline to, so this is rejected rather than latched.
        let mut patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto
        };
        patch.patch_mac = Some(generate_patch_mac(&patch, "regular", &keys.patch_mac, 1));
        let err = validate_patch_macs(&patch, &state_at(1, 3), &keys, "regular", true, false)
            .expect_err("genesis patch without snapshotMAC must be rejected");
        assert!(matches!(err, AppStateError::PatchSnapshotMACMismatch));
    }

    #[test]
    fn non_genesis_patch_requires_authentication_before_state_changes() {
        let keys = expand_app_state_keys(&[7u8; 32]);
        for missing in ["key", "patch", "snapshot"] {
            let mut patch = wa::SyncdPatch::default();
            patch.version = waproto::protobuf::MessageField::some({
                let mut v = wa::SyncdVersion::default();
                v.version = Some(2);
                v
            });
            patch.key_id = waproto::protobuf::MessageField::some({
                let mut v = wa::KeyId::default();
                v.id = Some(vec![1]);
                v
            });
            patch.patch_mac = Some(vec![0; 32]);
            patch.snapshot_mac = Some(vec![0; 32]);
            match missing {
                "key" => patch.key_id = Default::default(),
                "patch" => patch.patch_mac = None,
                _ => patch.snapshot_mac = None,
            }
            let mut state = state_at(1, 3);
            let hash = state.hash;
            let result = process_patch(
                &patch,
                &mut state,
                |_| Ok(Arc::new(keys.clone())),
                |_| Ok(None),
                true,
                "regular",
            );
            assert!(result.is_err(), "missing {missing} must fail");
            assert_eq!(state.version, 1);
            assert_eq!(state.hash, hash);
        }
    }

    #[test]
    fn latched_non_genesis_patch_still_requires_macs() {
        let keys = expand_app_state_keys(&[7u8; 32]);
        let mut state = state_at(2, 3);
        state.mac_mismatch_fatal = true;
        let mut patch = wa::SyncdPatch::default();
        patch.version = waproto::protobuf::MessageField::some({
            let mut v = wa::SyncdVersion::default();
            v.version = Some(2);
            v
        });
        assert!(matches!(
            validate_patch_macs(&patch, &state, &keys, "regular", false, false),
            Err(AppStateError::PatchMACMismatch)
        ));
        patch.patch_mac = Some(generate_patch_mac(&patch, "regular", &keys.patch_mac, 2));
        assert!(matches!(
            validate_patch_macs(&patch, &state, &keys, "regular", false, false),
            Err(AppStateError::PatchSnapshotMACMismatch)
        ));
    }

    #[test]
    fn validate_patch_macs_accepts_genesis_valid_macs() {
        // Regression guard: a legitimate genesis patch, whose MACs are computed over
        // the empty-seeded ltHash exactly as WA Web does, must still be accepted.
        let keys = expand_app_state_keys(&[7u8; 32]);
        let state = state_at(1, 3);
        let mut patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto
        };
        patch.snapshot_mac = Some(state.generate_snapshot_mac("regular", &keys.snapshot_mac));
        patch.patch_mac = Some(generate_patch_mac(&patch, "regular", &keys.patch_mac, 1));
        let verdict = validate_patch_macs(&patch, &state, &keys, "regular", true, false)
            .expect("legitimate genesis patch with correct MACs must be accepted");
        assert!(!verdict.snapshot_mac_diverged);
    }

    /// The `process_patch` half of the contract: a diverged-but-authentic patch
    /// applies, and it latches the state so the next one skips the comparison.
    #[test]
    fn process_patch_latches_divergence_and_keeps_applying() {
        let keys = expand_app_state_keys(&[7u8; 32]);
        let key_id = b"test_key_id".to_vec();
        let mut patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(6);
                proto
            });
            proto.mutations = vec![{
                let mut proto = wa::SyncdMutation::default();
                proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
                proto.record = waproto::protobuf::MessageField::some(create_encrypted_record(
                    wa::syncd_mutation::SyncdOperation::SET,
                    &[1u8; 32],
                    &keys,
                    &key_id,
                    1,
                ));
                proto
            }];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            }); // Signed over an ltHash this client does not share.

            proto.snapshot_mac =
                Some(state_at(6, 0xEE).generate_snapshot_mac("regular", &keys.snapshot_mac));
            proto
        };
        patch.patch_mac = Some(generate_patch_mac(&patch, "regular", &keys.patch_mac, 6));

        let gk = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let gp = |_: &[u8]| Ok(None);
        let mut state = state_at(5, 0x11);
        let result = process_patch(&patch, &mut state, gk, gp, true, "regular")
            .expect("an authentic patch must apply over a diverged base");

        assert_eq!(result.mutations.len(), 1);
        assert_eq!(result.state.version, 6);
        assert!(
            result.state.mac_mismatch_fatal,
            "the divergence must be latched so it is not re-detected every patch"
        );
    }

    #[test]
    fn process_patch_rejects_duplicate_set_index() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let index_mac = vec![1u8; 32];

        // Two SET mutations colliding on the same index within one patch.
        let mk = |ts| {
            let mut proto = wa::SyncdMutation::default();
            proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
            proto.record = waproto::protobuf::MessageField::some(create_encrypted_record(
                wa::syncd_mutation::SyncdOperation::SET,
                &index_mac,
                &keys,
                &key_id,
                ts,
            ));
            proto
        };
        let mut patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto.mutations = vec![mk(1), mk(2)];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };
        sign_genesis_patch(&mut patch, &keys, "regular");

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let get_prev = |_: &[u8]| Ok(None);
        let mut state = HashState::default();
        let err = process_patch(&patch, &mut state, get_keys, get_prev, true, "regular")
            .expect_err("duplicate SET index must be rejected when validating");
        assert!(matches!(err, AppStateError::DuplicateIndexInPatch));
    }

    #[test]
    fn process_patch_allows_same_index_across_set_and_remove() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let index_mac = vec![2u8; 32];

        // SET and REMOVE share an index legitimately: WA Web tracks the two
        // operations in separate sets, so this is not tampering.
        let set = {
            let mut proto = wa::SyncdMutation::default();
            proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
            proto.record = waproto::protobuf::MessageField::some(create_encrypted_record(
                wa::syncd_mutation::SyncdOperation::SET,
                &index_mac,
                &keys,
                &key_id,
                1,
            ));
            proto
        };
        let remove = {
            let mut proto = wa::SyncdMutation::default();
            proto.operation = Some(wa::syncd_mutation::SyncdOperation::REMOVE.into());
            proto.record = waproto::protobuf::MessageField::some(create_encrypted_record(
                wa::syncd_mutation::SyncdOperation::REMOVE,
                &index_mac,
                &keys,
                &key_id,
                2,
            ));
            proto
        };
        let mut patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto.mutations = vec![set, remove];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };
        sign_genesis_patch(&mut patch, &keys, "regular");

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let get_prev = |_: &[u8]| Ok(None);
        let mut state = HashState::default();
        let result = process_patch(&patch, &mut state, get_keys, get_prev, true, "regular");
        assert!(
            result.is_ok(),
            "SET+REMOVE on the same index must be allowed: {result:?}"
        );
    }

    #[test]
    fn process_patch_allows_distinct_indices_when_validating() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();

        let mk = |index: &[u8], ts| {
            let mut proto = wa::SyncdMutation::default();
            proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
            proto.record = waproto::protobuf::MessageField::some(create_encrypted_record(
                wa::syncd_mutation::SyncdOperation::SET,
                index,
                &keys,
                &key_id,
                ts,
            ));
            proto
        };
        let mut patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto.mutations = vec![mk(&[3u8; 32], 1), mk(&[4u8; 32], 2)];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };
        sign_genesis_patch(&mut patch, &keys, "regular");

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let get_prev = |_: &[u8]| Ok(None);
        let mut state = HashState::default();
        let result = process_patch(&patch, &mut state, get_keys, get_prev, true, "regular");
        assert!(result.is_ok(), "distinct indices must pass: {result:?}");
    }

    #[test]
    fn test_process_patch_with_overwrite() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let index_mac = vec![1; 32];

        // Create initial record
        let initial_record = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &index_mac,
            &keys,
            &key_id,
            1000,
        );
        let initial_value_blob = initial_record
            .value
            .blob
            .as_ref()
            .expect("test data should be valid");
        let initial_value_mac = initial_value_blob[initial_value_blob.len() - 32..].to_vec();

        // Process initial snapshot to get starting state
        let snapshot = {
            let mut proto = wa::SyncdSnapshot::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto.records = vec![initial_record];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let mut snapshot_state = HashState::default();
        let snapshot_result =
            process_snapshot(&snapshot, &mut snapshot_state, get_keys, false, "regular")
                .expect("test data should be valid");

        // Create overwrite record
        let overwrite_record = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &index_mac,
            &keys,
            &key_id,
            2000,
        );

        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(2);
                proto
            });
            proto.mutations = vec![{
                let mut proto = wa::SyncdMutation::default();
                proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
                proto.record = waproto::protobuf::MessageField::some(overwrite_record.clone());
                proto
            }];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        // process_patch looks up by the stored index MAC (HMAC of the index bytes).
        let stored_index_mac = generate_index_mac(&index_mac, &keys.index);
        let get_prev = |idx: &[u8]| {
            if idx == stored_index_mac.as_slice() {
                Ok(Some(initial_value_mac.clone()))
            } else {
                Ok(None)
            }
        };

        let mut patch_state = snapshot_result.state.clone();
        let result = process_patch(
            &patch,
            &mut patch_state,
            get_keys,
            get_prev,
            false,
            "regular",
        )
        .expect("test data should be valid");

        assert_eq!(result.state.version, 2);
        assert_eq!(result.mutations.len(), 1);
        assert_eq!(
            result.mutations[0]
                .action_value
                .as_ref()
                .and_then(|v| v.timestamp),
            Some(2000)
        );

        // Verify the hash was updated correctly (old value removed, new added)
        let new_value_blob = overwrite_record
            .value
            .into_option()
            .expect("test data should be valid")
            .blob
            .expect("test data should be valid");
        let new_value_mac = new_value_blob[new_value_blob.len() - 32..].to_vec();

        let expected_hash = WAPATCH_INTEGRITY.subtract_then_add(
            &snapshot_result.state.hash,
            &[initial_value_mac],
            &[new_value_mac],
        );

        assert_eq!(result.state.hash.as_slice(), expected_hash.as_slice());
    }

    /// Two SETs of the SAME index in one patch: the second must use the first SET's value
    /// as its "previous value" (in-patch last-write-wins), NOT the DB. Locks the O(1) map
    /// against a regression to a global last-write map (which would remove the wrong value
    /// at position 0) or to no in-patch lookup at all (which would leave both values in the
    /// ltHash). DB returns None here, so a correct run must still cancel the first value.
    #[test]
    fn test_process_patch_in_patch_overwrite_last_write_wins() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let index_mac = vec![1; 32];

        let first = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &index_mac,
            &keys,
            &key_id,
            1000,
        );
        let second = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &index_mac,
            &keys,
            &key_id,
            2000,
        );

        let tail = |rec: &wa::SyncdRecord| {
            let blob = rec.value.as_option().unwrap().blob.as_ref().unwrap();
            blob[blob.len() - 32..].to_vec()
        };
        let first_tail = tail(&first);
        let second_tail = tail(&second);
        assert_ne!(
            first_tail, second_tail,
            "distinct timestamps must yield distinct value MACs"
        );

        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto.mutations = vec![
                {
                    let mut proto = wa::SyncdMutation::default();
                    proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
                    proto.record = waproto::protobuf::MessageField::some(first);
                    proto
                },
                {
                    let mut proto = wa::SyncdMutation::default();
                    proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
                    proto.record = waproto::protobuf::MessageField::some(second);
                    proto
                },
            ];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let get_prev = |_: &[u8]| Ok(None);

        // Fresh state -> had_no_prior_state skips version/MAC checks.
        let mut state = HashState::default();
        let result = process_patch(&patch, &mut state, get_keys, get_prev, false, "regular")
            .expect("two in-patch SETs should process");

        assert_eq!(result.mutations.len(), 2);
        assert_eq!(result.added_macs.len(), 2);

        // Net: first value added then removed by the overwrite -> only the second remains.
        const EMPTY: &[Vec<u8>] = &[];
        let expected = WAPATCH_INTEGRITY.subtract_then_add(
            &[0u8; 128],
            EMPTY,
            std::slice::from_ref(&second_tail),
        );
        assert_eq!(
            result.state.hash.as_slice(),
            expected.as_slice(),
            "in-patch overwrite must leave only the second SET's value in the ltHash"
        );

        // Guard the exact regression: if both values stayed (no in-patch lookup), this differs.
        let both_kept =
            WAPATCH_INTEGRITY.subtract_then_add(&[0u8; 128], EMPTY, &[first_tail, second_tail]);
        assert_ne!(
            result.state.hash.as_slice(),
            both_kept.as_slice(),
            "both SET values must not remain: in-patch overwrite regressed"
        );
    }

    /// A REMOVE leaves nothing behind for a later SET to subtract.
    ///
    /// `update_hash` suppresses that subtraction outright, but only when every
    /// mutation carries an index MAC; the unindexed third mutation here is what
    /// drops the patch to the legacy path, where the overwrite map is the only
    /// thing answering. A REMOVE recorded there would have the SET subtract a
    /// value the REMOVE had already taken out.
    #[test]
    fn a_remove_leaves_nothing_for_a_later_set_to_subtract() {
        let index_mac = vec![9u8; 32];
        let removed: Vec<u8> = (0..48u8).collect();
        let set: Vec<u8> = (100..148u8).collect();
        let unindexed: Vec<u8> = (200..248u8).collect();
        let tail = |b: &[u8]| b[b.len() - 32..].to_vec();

        let mutation =
            |op: wa::syncd_mutation::SyncdOperation, index: Option<&[u8]>, blob: &[u8]| {
                let mut proto = wa::SyncdMutation::default();
                proto.operation = Some(op.into());
                proto.record = waproto::protobuf::MessageField::some({
                    let mut proto = wa::SyncdRecord::default();
                    proto.index = waproto::protobuf::MessageField::some({
                        let mut proto = wa::SyncdIndex::default();
                        proto.blob = index.map(<[u8]>::to_vec);
                        proto
                    });
                    proto.value = waproto::protobuf::MessageField::some({
                        let mut proto = wa::SyncdValue::default();
                        proto.blob = Some(blob.to_vec());
                        proto
                    });
                    proto.key_id = waproto::protobuf::MessageField::some({
                        let mut proto = wa::KeyId::default();
                        proto.id = Some(b"test_key_id".to_vec());
                        proto
                    });
                    proto
                });
                proto
            };

        use wa::syncd_mutation::SyncdOperation::{REMOVE, SET};
        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto.mutations = vec![
                mutation(REMOVE, Some(&index_mac), &removed),
                mutation(SET, Some(&index_mac), &set),
                // No index: this is what makes it the legacy path.
                mutation(SET, None, &unindexed),
            ];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(b"test_key_id".to_vec());
                proto
            });
            proto
        };

        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let mut state = HashState::default();
        let _ = process_patch(
            &patch,
            &mut state,
            |_: &[u8]| Ok(Arc::new(keys.clone())),
            |_: &[u8]| Ok(None),
            false,
            "regular",
        );

        const EMPTY: &[Vec<u8>] = &[];
        let expected = WAPATCH_INTEGRITY.subtract_then_add(
            &[0u8; 128],
            EMPTY,
            &[tail(&set), tail(&unindexed)],
        );
        assert_eq!(
            state.hash.as_slice(),
            expected.as_slice(),
            "the store held nothing, so the two SETs are all there is to fold"
        );

        // The exact regression: the SET subtracting the REMOVE's own tail.
        let subtracted_the_remove = WAPATCH_INTEGRITY.subtract_then_add(
            &[0u8; 128],
            &[tail(&removed)],
            &[tail(&set), tail(&unindexed)],
        );
        assert_ne!(
            state.hash.as_slice(),
            subtracted_the_remove.as_slice(),
            "a REMOVE must not leave an operand for the SET after it to cancel"
        );
    }

    /// A first SET whose value blob is short must still be cancelled by the
    /// second SET on the same index.
    ///
    /// Read off the state rather than the return value: a 16-byte blob is not
    /// decryptable, so this patch fails after the hash has already been updated,
    /// and the ltHash it left behind is the thing under test.
    #[test]
    fn a_short_first_set_is_cancelled_by_the_second() {
        let index_mac = vec![9u8; 32];
        let short = vec![0xABu8; 16];
        let second: Vec<u8> = (0..48u8).collect();

        let mutation = |blob: &[u8]| {
            let mut proto = wa::SyncdMutation::default();
            proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
            proto.record = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdRecord::default();
                proto.index = waproto::protobuf::MessageField::some({
                    let mut proto = wa::SyncdIndex::default();
                    proto.blob = Some(index_mac.clone());
                    proto
                });
                proto.value = waproto::protobuf::MessageField::some({
                    let mut proto = wa::SyncdValue::default();
                    proto.blob = Some(blob.to_vec());
                    proto
                });
                proto.key_id = waproto::protobuf::MessageField::some({
                    let mut proto = wa::KeyId::default();
                    proto.id = Some(b"test_key_id".to_vec());
                    proto
                });
                proto
            });
            proto
        };

        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto.mutations = vec![mutation(&short), mutation(&second)];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(b"test_key_id".to_vec());
                proto
            });
            proto
        };

        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let mut state = HashState::default();
        let _ = process_patch(
            &patch,
            &mut state,
            |_: &[u8]| Ok(Arc::new(keys.clone())),
            |_: &[u8]| Ok(None),
            false,
            "regular",
        );

        const EMPTY: &[Vec<u8>] = &[];
        let only_second = WAPATCH_INTEGRITY.subtract_then_add(
            &[0u8; 128],
            EMPTY,
            &[second[second.len() - 32..].to_vec()],
        );
        assert_eq!(
            state.hash.as_slice(),
            only_second.as_slice(),
            "the short first SET must be cancelled by the second, not left in the ltHash"
        );

        // The exact regression: the short operand added and never subtracted.
        let both_kept = WAPATCH_INTEGRITY.subtract_then_add(
            &[0u8; 128],
            EMPTY,
            &[short.clone(), second[second.len() - 32..].to_vec()],
        );
        assert_ne!(
            state.hash.as_slice(),
            both_kept.as_slice(),
            "the overwrite map forgot the short operand the fold added"
        );
    }

    /// SET+REMOVE on the same index in one patch: WA Web index-mode pre-collects the
    /// REMOVEd indices and suppresses the SET's subtraction (the REMOVE owns it, and
    /// it subtracts the STORE value, never the in-patch one). Net must be
    /// base + set_tail - store_prev, which also agrees with the persisted MAC store
    /// (delete removed_index_macs then put added_macs leaves the index present with
    /// the SET's value).
    #[test]
    fn test_process_patch_set_plus_remove_same_index_wa_web_index_mode() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let index_mac = vec![3; 32];
        let store_prev = vec![9u8; 32];

        let set = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &index_mac,
            &keys,
            &key_id,
            2000,
        );
        let remove = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::REMOVE,
            &index_mac,
            &keys,
            &key_id,
            1000,
        );

        let tail = |rec: &wa::SyncdRecord| {
            let blob = rec.value.as_option().unwrap().blob.as_ref().unwrap();
            blob[blob.len() - 32..].to_vec()
        };
        let set_tail = tail(&set);

        let build_patch = |mutations: Vec<wa::SyncdMutation>| {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(1);
                proto
            });
            proto.mutations = mutations;
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };
        let set_mutation = {
            let mut proto = wa::SyncdMutation::default();
            proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
            proto.record = waproto::protobuf::MessageField::some(set);
            proto
        };
        let remove_mutation = {
            let mut proto = wa::SyncdMutation::default();
            proto.operation = Some(wa::syncd_mutation::SyncdOperation::REMOVE.into());
            proto.record = waproto::protobuf::MessageField::some(remove);
            proto
        };

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let get_prev = |_: &[u8]| Ok(Some(store_prev.clone()));

        let expected = WAPATCH_INTEGRITY.subtract_then_add(
            &[0u8; 128],
            std::slice::from_ref(&store_prev),
            std::slice::from_ref(&set_tail),
        );

        // Both orderings must yield the same hash: the math is per-index, not
        // per-position (WA Web accumulates adds/subtracts in maps).
        for (label, mutations) in [
            (
                "set-then-remove",
                vec![set_mutation.clone(), remove_mutation.clone()],
            ),
            ("remove-then-set", vec![remove_mutation, set_mutation]),
        ] {
            let patch = build_patch(mutations);
            let mut state = HashState::default();
            let result = process_patch(&patch, &mut state, get_keys, get_prev, false, "regular")
                .unwrap_or_else(|e| panic!("{label} should process: {e:?}"));

            assert_eq!(
                result.state.hash.as_slice(),
                expected.as_slice(),
                "{label}: net must be base + set_tail - store_prev (WA Web index-mode)"
            );

            // The MAC store ends with the index present (delete-then-put), so the
            // hash above is the only self-consistent answer. The wire blob is the
            // HMAC of the index identity, recomputed by decode_record.
            let wire_index_mac = generate_index_mac(&index_mac, &keys.index);
            assert_eq!(result.added_macs.len(), 1, "{label}");
            assert_eq!(result.added_macs[0].index_mac, wire_index_mac, "{label}");
            assert_eq!(result.added_macs[0].value_mac, set_tail, "{label}");
            assert_eq!(
                result.removed_index_macs,
                vec![wire_index_mac.clone()],
                "{label}"
            );
        }
    }

    /// WA Web: validatePatchVersion checks `localVersion !== patchVersion - 1`.
    /// If the patch version is not exactly local_version + 1, it rejects with
    /// "syncd-version-check-error-local-version-{greater|less}-than-expected".
    #[test]
    fn test_patch_version_rollback_rejected() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let index_mac = vec![99; 32];

        let record = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &index_mac,
            &keys,
            &key_id,
            5000,
        );

        // Current state is at version 5
        let mut state = HashState {
            version: 5,
            ..Default::default()
        };

        // Patch claims version 3 (rollback: 3 < 5 + 1)
        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(3);
                proto
            });
            proto.mutations = vec![{
                let mut proto = wa::SyncdMutation::default();
                proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
                proto.record = waproto::protobuf::MessageField::some(record);
                proto
            }];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let get_prev = |_: &[u8]| -> Result<Option<Vec<u8>>, AppStateError> { Ok(None) };

        let err = process_patch(&patch, &mut state, get_keys, get_prev, false, "regular")
            .expect_err("rollback patch should be rejected");

        assert!(
            matches!(
                err,
                AppStateError::PatchVersionMismatch {
                    expected: 6,
                    got: 3
                }
            ),
            "expected PatchVersionMismatch {{ expected: 6, got: 3 }}, got: {err:?}"
        );
    }

    /// WA Web: version gap (e.g., local=5, patch=8) also triggers
    /// "syncd-version-check-error-local-version-less-than-expected".
    #[test]
    fn test_patch_version_gap_rejected() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let index_mac = vec![99; 32];

        let record = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &index_mac,
            &keys,
            &key_id,
            6000,
        );

        // Current state is at version 5
        let mut state = HashState {
            version: 5,
            ..Default::default()
        };

        // Patch claims version 8 (gap: 8 != 5 + 1)
        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(8);
                proto
            });
            proto.mutations = vec![{
                let mut proto = wa::SyncdMutation::default();
                proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
                proto.record = waproto::protobuf::MessageField::some(record);
                proto
            }];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let get_prev = |_: &[u8]| -> Result<Option<Vec<u8>>, AppStateError> { Ok(None) };

        let err = process_patch(&patch, &mut state, get_keys, get_prev, false, "regular")
            .expect_err("version gap should be rejected");

        assert!(
            matches!(
                err,
                AppStateError::PatchVersionMismatch {
                    expected: 6,
                    got: 8
                }
            ),
            "expected PatchVersionMismatch {{ expected: 6, got: 8 }}, got: {err:?}"
        );
    }

    /// Consecutive patch (local=5, patch=6) should succeed.
    #[test]
    fn test_patch_version_consecutive_accepted() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let index_mac = vec![99; 32];

        let record = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &index_mac,
            &keys,
            &key_id,
            7000,
        );

        // Current state at version 5
        let mut state = HashState {
            version: 5,
            ..Default::default()
        };

        // Patch version 6 (exactly local + 1)
        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(6);
                proto
            });
            proto.mutations = vec![{
                let mut proto = wa::SyncdMutation::default();
                proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
                proto.record = waproto::protobuf::MessageField::some(record);
                proto
            }];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let get_prev = |_: &[u8]| -> Result<Option<Vec<u8>>, AppStateError> { Ok(None) };

        let result = process_patch(&patch, &mut state, get_keys, get_prev, false, "regular")
            .expect("consecutive version should be accepted");
        assert_eq!(result.state.version, 6);
    }

    /// When local version is 0 (no prior state), any patch version should be
    /// accepted — we can't validate version continuity without a baseline.
    /// WA Web: "empty lthash" is retryable, but the patch still applies.
    #[test]
    fn test_patch_version_check_skipped_when_no_prior_state() {
        let master_key = [7u8; 32];
        let keys = expand_app_state_keys(&master_key);
        let key_id = b"test_key_id".to_vec();
        let index_mac = vec![99; 32];

        let record = create_encrypted_record(
            wa::syncd_mutation::SyncdOperation::SET,
            &index_mac,
            &keys,
            &key_id,
            8000,
        );

        // Fresh state — version 0, empty hash
        let mut state = HashState::default();

        // Patch version 42 — should be accepted since no prior state
        let patch = {
            let mut proto = wa::SyncdPatch::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut proto = wa::SyncdVersion::default();
                proto.version = Some(42);
                proto
            });
            proto.mutations = vec![{
                let mut proto = wa::SyncdMutation::default();
                proto.operation = Some(wa::syncd_mutation::SyncdOperation::SET.into());
                proto.record = waproto::protobuf::MessageField::some(record);
                proto
            }];
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut proto = wa::KeyId::default();
                proto.id = Some(key_id.clone());
                proto
            });
            proto
        };

        let get_keys = |_: &[u8]| Ok(Arc::new(keys.clone()));
        let get_prev = |_: &[u8]| -> Result<Option<Vec<u8>>, AppStateError> { Ok(None) };

        let result = process_patch(&patch, &mut state, get_keys, get_prev, false, "regular")
            .expect("no-prior-state should skip version check");
        assert_eq!(result.state.version, 42);
    }

    fn summary_mutation(command: Option<&str>, op: wa::syncd_mutation::SyncdOperation) -> Mutation {
        Mutation {
            action_value: None,
            index: command.map(|c| vec![c.to_string()]).unwrap_or_default(),
            operation: op,
        }
    }

    /// The complaint that motivated this: a patch decodes 4 mutations and the
    /// log names none of them. The summary names every command with its
    /// operation, most frequent first.
    #[test]
    fn mutation_summary_names_each_command_with_its_operation() {
        use wa::syncd_mutation::SyncdOperation::{REMOVE, SET};
        let mutations = vec![
            summary_mutation(Some("archive"), SET),
            summary_mutation(Some("mark_chat_as_read"), SET),
            summary_mutation(Some("pin"), SET),
            summary_mutation(Some("contact"), SET),
            summary_mutation(Some("contact"), REMOVE),
        ];
        assert_eq!(
            mutation_summary(&mutations),
            "SET archive, SET mark_chat_as_read, SET pin, SET contact, REMOVE contact"
        );
    }

    /// Repeats collapse so a 12-mutation patch still fits on one line —
    /// including interleaved ones, which adjacent-run compression would miss.
    #[test]
    fn mutation_summary_aggregates_repeats_globally() {
        use wa::syncd_mutation::SyncdOperation::SET;
        let mutations = vec![
            summary_mutation(Some("contact"), SET),
            summary_mutation(Some("archive"), SET),
            summary_mutation(Some("contact"), SET),
            summary_mutation(Some("archive"), SET),
            summary_mutation(Some("pin"), SET),
        ];
        assert_eq!(
            mutation_summary(&mutations),
            "SET contact×2, SET archive×2, SET pin"
        );
    }

    #[test]
    fn bounded_mutation_summary_matches_full_sort() {
        use std::fmt::Write;
        use wa::syncd_mutation::SyncdOperation::{REMOVE, SET};

        // Keep the former complete-sort algorithm as an independent ordering
        // oracle, including the sum of every count beyond the visible prefix.
        fn full_sort(mutations: &[Mutation]) -> String {
            let mut counts: HashMap<MutationSummary<'_>, (usize, usize)> = HashMap::new();
            for (position, mutation) in mutations.iter().enumerate() {
                let entry = counts
                    .entry(MutationSummary::of(mutation))
                    .or_insert((0, position));
                entry.0 += 1;
            }
            let mut counts: Vec<_> = counts.into_iter().collect();
            counts.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.1.1.cmp(&b.1.1)));
            let shown = counts.len().min(MUTATION_SUMMARY_ENTRY_CAP);
            let mut out = String::new();
            for (i, (summary, (count, _))) in counts[..shown].iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{summary}");
                if *count > 1 {
                    let _ = write!(out, "×{count}");
                }
            }
            let hidden: usize = counts[shown..].iter().map(|(_, (count, _))| count).sum();
            if hidden > 0 {
                if !out.is_empty() {
                    out.push_str(", ");
                }
                let _ = write!(out, "… +{hidden} more");
            }
            out
        }

        let commands = [
            Some("archive"),
            Some("pin_v1"),
            Some("mute"),
            Some("contact"),
            Some("star"),
            Some("call_log"),
            Some("label_edit"),
            Some("quick_reply"),
            Some("clearChat"),
            Some("deleteChat"),
            Some("lock"),
            Some("markChatAsRead"),
            Some("deleteMessageForMe"),
            Some("nct_salt_sync"),
            Some("userStatusMute"),
            Some("synthetic_unknown\ncommand"),
            Some(""),
            None,
        ];
        let keys: Vec<_> = commands
            .iter()
            .flat_map(|command| [(*command, SET), (*command, REMOVE)])
            .collect();
        assert_eq!(mutation_summary(&[]), full_sort(&[]));
        for profile in 0..3 {
            for rotation in 0..8 {
                let mut mutations = Vec::new();
                // Interleave commands so first appearance and frequency rank
                // disagree, including ties on both sides of the twelfth item.
                for round in 0..7 {
                    for offset in 0..keys.len() {
                        let index = (offset + rotation) % keys.len();
                        let repeats = match profile {
                            0 => 1,
                            1 => index % 7 + 1,
                            _ => 7 - index % 7,
                        };
                        if round < repeats {
                            let (command, operation) = keys[index];
                            mutations.push(summary_mutation(command, operation));
                        }
                    }
                }
                for _ in 0..2 {
                    assert_eq!(mutation_summary(&mutations), full_sort(&mutations));
                    mutations.reverse();
                }
            }
        }
    }

    /// Past the entry cap the tail folds into `… +N more`.
    #[test]
    fn mutation_summary_caps_entries_and_counts_the_tail() {
        use wa::syncd_mutation::SyncdOperation::SET;
        let known = [
            "archive",
            "pin_v1",
            "mute",
            "contact",
            "star",
            "call_log",
            "label_edit",
            "quick_reply",
            "clearChat",
            "deleteChat",
            "lock",
            "markChatAsRead",
            "deleteMessageForMe",
            "nct_salt_sync",
            "userStatusMute",
        ];
        debug_assert!(known.iter().all(|c| crate::schemas::is_known_wire_name(c)));
        let mutations: Vec<Mutation> = known
            .iter()
            .map(|c| summary_mutation(Some(c), SET))
            .collect();
        let summary = mutation_summary(&mutations);
        assert!(summary.contains("… +3 more"), "tail folded: {summary}");
        assert_eq!(summary.matches("SET ").count(), MUTATION_SUMMARY_ENTRY_CAP);
    }

    /// Thousands of distinct unknown verbs collapse into one bucket.
    #[test]
    fn mutation_summary_scales_to_thousands_of_distinct_commands() {
        use wa::syncd_mutation::SyncdOperation::SET;
        let verbs: Vec<String> = (0..2_000).map(|i| format!("cmd{i:04}")).collect();
        let mutations: Vec<Mutation> = verbs
            .iter()
            .map(|v| summary_mutation(Some(v), SET))
            .collect();
        let summary = mutation_summary(&mutations);
        assert_eq!(summary, "SET <unknown-command>×2000");
    }

    /// Unknown verbs aggregate without printing.
    #[test]
    fn mutation_summary_never_renders_unknown_verbs() {
        use wa::syncd_mutation::SyncdOperation::SET;
        let summary = mutation_summary(&[
            summary_mutation(Some("5511999999999@s.whatsapp.net"), SET),
            summary_mutation(Some("CUSTOMER_SECRET_MESSAGE_ID"), SET),
            summary_mutation(Some("archive"), SET),
        ]);
        assert!(!summary.contains("5511999999999"), "{summary}");
        assert!(!summary.contains("CUSTOMER_SECRET"), "{summary}");
        assert!(summary.contains("SET <unknown-command>×2"), "{summary}");
        assert!(summary.contains("SET archive"), "{summary}");
    }

    /// An empty index has no command to name; it must still appear (no handler
    /// can dispatch it, so vanishing would hide exactly the mutation worth
    /// noticing), and an empty batch renders as an empty string.
    #[test]
    fn mutation_summary_marks_empty_index_and_empty_batch() {
        use wa::syncd_mutation::SyncdOperation::SET;
        assert_eq!(
            mutation_summary(&[summary_mutation(None, SET)]),
            "SET <no-command>"
        );
        assert_eq!(mutation_summary(&[]), "");
    }

    /// Unknown verbs aggregate as `<unknown-command>`, never verbatim.
    #[test]
    fn mutation_summary_sanitizes_hostile_commands() {
        use wa::syncd_mutation::SyncdOperation::SET;
        assert_eq!(
            mutation_summary(&[summary_mutation(Some("archive"), SET)]),
            "SET archive"
        );
        for hostile in [
            "archive\nFORGED: yes\u{1B}[2J".to_string(),
            "a".repeat(200),
            "a".repeat(20_000),
            "5511999999999@s.whatsapp.net".to_string(),
        ] {
            let summary = mutation_summary(&[summary_mutation(Some(&hostile), SET)]);
            assert_eq!(summary, "SET <unknown-command>", "{hostile:?}");
        }
        for c in [
            '\u{85}', '\u{9B}', '\u{2028}', '\u{2029}', '\u{202E}', '\u{061C}', '\u{200E}',
            '\u{200F}', '\u{2067}', '\u{206A}',
        ] {
            let verb = format!("archive{c}FORGED");
            let summary = mutation_summary(&[summary_mutation(Some(&verb), SET)]);
            assert!(!summary.contains(c), "verb must not carry {c:?}");
            assert_eq!(summary, "SET <unknown-command>");
        }
    }

    /// `sanitize_command` replaces the unsafe set and bounds in one pass.
    #[test]
    fn sanitize_command_replaces_unsafe_set_and_bounds() {
        for c in [
            '\n', '\u{1B}', '\u{85}', '\u{9B}', '\u{2028}', '\u{2029}', '\u{202E}', '\u{061C}',
            '\u{200E}', '\u{200F}', '\u{2067}', '\u{206A}',
        ] {
            let rendered = sanitize_command(&format!("archive{c}FORGED"));
            assert!(!rendered.contains(c), "must not carry {c:?}");
            assert!(rendered.contains('\u{FFFD}'));
        }
        let bounded = sanitize_command(&"a".repeat(20_000));
        assert!(bounded.chars().count() <= 48 + 1);
    }
}
