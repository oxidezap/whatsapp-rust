//! Carrier-preserving journal used by the existing inbound batch pipeline.

use bytes::Bytes;
use smallvec::{SmallVec, smallvec};
use wacore::types::events::InboundMessage;

#[derive(thiserror::Error)]
pub(super) enum RawPendingError {
    #[error("pending journal exceeds bound")]
    ExceedsBound,
    #[error("unsupported pending journal version")]
    UnsupportedVersion,
    #[error("invalid pending occurrence count")]
    InvalidOccurrenceCount,
    #[error("pending journal backing and metadata exceed admission")]
    ExceedsAdmission,
    #[error("invalid pending producer identity")]
    InvalidProducerIdentity,
    #[error("invalid pending index")]
    InvalidIndex,
    #[error("invalid pending edit origin")]
    InvalidEditOrigin,
    #[error("trailing pending journal bytes")]
    TrailingBytes,
    #[error("empty pending journal")]
    EmptyJournal,
    #[error("unordered pending producer occurrences")]
    UnorderedOccurrences,
    #[error("mixed indexed and legacy producer occurrences")]
    MixedProducerOccurrences,
    #[error("pending occurrence identity conflict")]
    IdentityConflict,
    #[error("legacy producer requires replay")]
    LegacyProducerRequiresReplay,
    #[error("mixed pending producer indices")]
    MixedProducerIndices,
    #[error("pending journal size overflow")]
    SizeOverflow,
    #[error("truncated pending journal")]
    Truncated,
    #[error("invalid pending journal integer")]
    InvalidInt(#[from] std::num::TryFromIntError),
    #[error("invalid pending journal slice")]
    InvalidSlice(#[from] std::array::TryFromSliceError),
    #[error("invalid pending message payload: {0}")]
    Decode(#[from] waproto::protobuf::DecodeError),
}

impl std::fmt::Debug for RawPendingError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

// \x05 adds the established edit-origin byte per occurrence; \x04/\x03/\x01
// rows predate it and decode with no recorded origin.
const MAGIC: &[u8; 6] = b"\0WRPD\x05";
const COMPACT_MAGIC: &[u8; 6] = b"\0WRPD\x04";
const GROUPED_MAGIC: &[u8; 6] = b"\0WRPD\x03";
const LEGACY_MAGIC: &[u8; 6] = b"\0WRPD\x01";
/// Per-occurrence wire metadata in the current format: producer flag and
/// identity, index flag and value, edit-origin byte, two blob lengths.
const OCCURRENCE_OVERHEAD: usize = 31;
pub(super) const MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;

/// Producer-local identity, never a ciphertext authentication claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct StanzaOrigin([u8; 16]);
impl StanzaOrigin {
    pub fn new() -> Self {
        Self(rand::random())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DeliveryOrigin {
    pub stanza: StanzaOrigin,
    pub position: usize,
}
pub(super) struct PendingDelivery {
    pub item: InboundMessage,
    pub carrier: Option<(Option<u32>, Bytes)>,
    pub origin: Option<DeliveryOrigin>,
    pub retention: Option<std::sync::Arc<super::live_retention::Charge>>,
    pub receipt: Option<std::sync::Arc<super::live_retention::ReceiptScope>>,
    // The physical CAS key can differ from the arrival's sender spelling.
    // Keep MessageInfo intact: its Arc identifies the whole-stanza receipt scope.
    pub storage_sender: Option<std::sync::Arc<str>>,
    pub consumer_claimed: bool,
    // This delivery holds one pending count on its receipt scope, taken in
    // `prepare_delivery` and released when its commit lands; the scope's
    // ack must wait for every counted sibling.
    pub receipt_pending: bool,
    // True when this delivery reached the commit path through journal or
    // retained replay rather than genuine first intake. History slot
    // completion keys on it, so a replayed carrier never completes a
    // fresh ask made after the first answer freed its slot.
    pub history_replay: bool,
}
impl Clone for PendingDelivery {
    // Replay and cleanup share the same ownership copy rather than embedding
    // its Arc/Bytes bookkeeping in each asynchronous transition.
    #[inline(never)]
    fn clone(&self) -> Self {
        Self {
            item: self.item.clone(),
            carrier: self.carrier.clone(),
            origin: self.origin,
            retention: self.retention.clone(),
            receipt: self.receipt.clone(),
            storage_sender: self.storage_sender.clone(),
            consumer_claimed: self.consumer_claimed,
            receipt_pending: self.receipt_pending,
            history_replay: self.history_replay,
        }
    }
}
impl From<InboundMessage> for PendingDelivery {
    fn from(item: InboundMessage) -> Self {
        Self {
            item,
            carrier: None,
            origin: None,
            retention: None,
            receipt: None,
            storage_sender: None,
            consumer_claimed: false,
            receipt_pending: false,
            history_replay: false,
        }
    }
}
impl std::ops::Deref for PendingDelivery {
    type Target = InboundMessage;
    fn deref(&self) -> &Self::Target {
        &self.item
    }
}
impl PendingDelivery {
    // Keep journal materialization out of each async replay frame. Callers
    // retain their own position, receipt and byte-exact sharing policies.
    #[inline(never)]
    pub(super) fn from_occurrence(
        entry: Occurrence,
        position: usize,
        info: &std::sync::Arc<wacore::types::message::MessageInfo>,
        shared_message: Option<std::sync::Arc<waproto::whatsapp::Message>>,
        receipt: Option<std::sync::Arc<super::live_retention::ReceiptScope>>,
    ) -> Result<Self, RawPendingError> {
        let message = match shared_message {
            Some(message) => message,
            None => std::sync::Arc::new(waproto::codec::message_decode(&entry.projection)?),
        };
        // The marker established at prepare time rides with the
        // occurrence; replay never re-derives it from the carrier, whose
        // envelope type cannot prove the secret actually validated, nor
        // from the projection's protocol kind: a row written before the
        // marker existed may hold an edit saved before the envelope
        // gate, so its origin stays unknown instead of claiming the
        // legacy authorization that gate performs.
        let edit_origin = entry.edit_origin;
        Ok(Self {
            item: InboundMessage::builder()
                .message(message)
                .info(std::sync::Arc::clone(info))
                .maybe_edit_origin(edit_origin)
                .build(),
            carrier: Some((entry.index, entry.original)),
            origin: entry
                .producer
                .map(|stanza| DeliveryOrigin { stanza, position }),
            retention: None,
            receipt,
            storage_sender: None,
            consumer_claimed: false,
            receipt_pending: false,
            history_replay: true,
        })
    }
    pub fn retained_wire_bytes(&self) -> usize {
        self.wire_bytes_with_message_size(waproto::codec::message_encoded_len(&self.message))
    }

    pub(super) fn wire_bytes_with_message_size(&self, message_size: usize) -> usize {
        message_size.saturating_add(self.carrier.as_ref().map_or(0, |(_, bytes)| bytes.len()))
    }
}

#[derive(Clone)]
pub(super) struct Occurrence {
    pub producer: Option<StanzaOrigin>,

    pub index: Option<u32>,
    pub edit_origin: Option<wacore::types::message::MessageEditOrigin>,
    pub original: Bytes,
    pub projection: Bytes,
}
pub(super) struct PendingJournal {
    generation: [u8; 16],
    pub occurrences: SmallVec<[Occurrence; 1]>,
    backing: Option<Bytes>,
}
impl Default for PendingJournal {
    fn default() -> Self {
        Self {
            generation: rand::random(),
            occurrences: SmallVec::new(),
            backing: None,
        }
    }
}
impl PendingJournal {
    pub fn decode(bytes: Bytes) -> Result<Self, RawPendingError> {
        if bytes.len() > MAX_PENDING_BYTES {
            return Err(RawPendingError::ExceedsBound);
        }
        if bytes.first() != Some(&0) {
            // Preserve a legacy row verbatim. It has no authenticated slot
            // index and must not be merged into an indexed occurrence group.
            let message = waproto::codec::message_decode(&bytes)?;
            return Ok(Self {
                generation: rand::random(),
                occurrences: smallvec![Occurrence {
                    producer: None,

                    index: None,
                    edit_origin: None,
                    original: bytes,
                    projection: waproto::codec::message_to_vec(&message).into(),
                }],
                backing: None,
            });
        }
        let current = bytes.starts_with(MAGIC);
        let compact = current || bytes.starts_with(COMPACT_MAGIC);
        let grouped = compact || bytes.starts_with(GROUPED_MAGIC);
        if !grouped && !bytes.starts_with(LEGACY_MAGIC) {
            return Err(RawPendingError::UnsupportedVersion);
        }
        let mut cursor = Cursor {
            bytes,
            offset: MAGIC.len(),
        };
        let generation: [u8; 16] = cursor.take(16)?.as_ref().try_into()?;
        let count = cursor.number()?;
        if count == 0 || count > cursor.remaining() / if grouped { 30 } else { 13 } {
            return Err(RawPendingError::InvalidOccurrenceCount);
        }
        if !count
            .checked_mul(size_of::<Occurrence>())
            .and_then(|metadata| metadata.checked_add(cursor.bytes.len()))
            .is_some_and(|retained| retained <= MAX_PENDING_BYTES)
        {
            return Err(RawPendingError::ExceedsAdmission);
        }
        let mut occurrences = SmallVec::with_capacity(count);
        for _ in 0..count {
            let producer = if grouped {
                let present = cursor.take(1)?[0];
                let id: [u8; 16] = cursor.take(16)?.as_ref().try_into()?;
                match present {
                    0 if id == [0; 16] => None,
                    1 => Some(StanzaOrigin(id)),
                    _ => return Err(RawPendingError::InvalidProducerIdentity),
                }
            } else {
                None
            };
            let indexed = cursor.take(1)?[0];
            let index = cursor.number()?;
            let index = match indexed {
                0 if index == 0 => None,
                1 => Some(u32::try_from(index)?),
                _ => return Err(RawPendingError::InvalidIndex),
            };
            let edit_origin = if current {
                match cursor.take(1)?[0] {
                    0 => None,
                    1 => Some(wacore::types::message::MessageEditOrigin::Legacy),
                    2 => Some(wacore::types::message::MessageEditOrigin::SecretValidated),
                    _ => return Err(RawPendingError::InvalidEditOrigin),
                }
            } else {
                None
            };
            let original = cursor.blob()?;
            let projection = cursor.projection(&original, compact)?;
            occurrences.push(Occurrence {
                producer,

                index,
                edit_origin,
                original,
                projection,
            });
        }
        if cursor.remaining() != 0 {
            return Err(RawPendingError::TrailingBytes);
        }
        let journal = Self {
            generation,
            occurrences,
            backing: grouped.then(|| cursor.bytes.clone()),
        };
        journal.validate()?;
        // Admission uses the row's own format overhead, so a pre-marker
        // row admitted at the bound still decodes after the upgrade.
        if compact
            && !journal
                .retained_size_with(if current {
                    OCCURRENCE_OVERHEAD
                } else {
                    OCCURRENCE_OVERHEAD - 1
                })
                .is_some_and(|size| size <= MAX_PENDING_BYTES)
        {
            return Err(RawPendingError::ExceedsAdmission);
        }
        Ok(journal)
    }

    fn validate(&self) -> Result<(), RawPendingError> {
        if self.occurrences.is_empty() {
            return Err(RawPendingError::EmptyJournal);
        }
        for (position, entry) in self.occurrences.iter().enumerate() {
            if let Some(index) = entry.index {
                if !self.occurrences[..position]
                    .iter()
                    .filter(|old| old.producer == entry.producer)
                    .all(|old| old.index.is_some_and(|prior| prior < index))
                {
                    return Err(RawPendingError::UnorderedOccurrences);
                }
            } else if !self
                .occurrences
                .iter()
                .filter(|old| old.producer == entry.producer)
                .all(|old| old.index.is_none())
            {
                return Err(RawPendingError::MixedProducerOccurrences);
            }
        }
        Ok(())
    }

    #[inline(never)]
    pub fn merge(&mut self, occurrence: Occurrence) -> Result<(), RawPendingError> {
        // Slot identity is local to a producer group. An independent retry can
        // reuse its index while retaining a different SKDM carrier verbatim.
        let same_group = |old: &&Occurrence| old.producer == occurrence.producer;
        if let Some(index) = occurrence.index {
            if let Some(existing) = self
                .occurrences
                .iter_mut()
                .filter(|old| old.producer == occurrence.producer)
                .find(|old| old.index == Some(index))
            {
                if existing.original != occurrence.original
                    || existing.projection != occurrence.projection
                {
                    return Err(RawPendingError::IdentityConflict);
                }
                // An unrecorded occurrence adopts only a marker the
                // covering delivery established at prepare time, so a
                // live redelivery can complete a pre-marker row without
                // the row's own replay (which carries no marker)
                // acquiring a claim. A recorded marker never moves:
                // neither direction may rewrite what prepare proved.
                existing.edit_origin = existing.edit_origin.or(occurrence.edit_origin);
                return Ok(());
            }
            if !self
                .occurrences
                .iter()
                .filter(same_group)
                .all(|old| old.index.is_some())
            {
                return Err(RawPendingError::LegacyProducerRequiresReplay);
            }
        } else {
            if !self
                .occurrences
                .iter()
                .filter(same_group)
                .all(|old| old.index.is_none())
            {
                return Err(RawPendingError::MixedProducerIndices);
            }
            if let Some(existing) = self
                .occurrences
                .iter_mut()
                .filter(|old| old.producer == occurrence.producer)
                .find(|old| {
                    old.original == occurrence.original && old.projection == occurrence.projection
                })
            {
                existing.edit_origin = existing.edit_origin.or(occurrence.edit_origin);
                return Ok(());
            }
        }
        // Insertion keeps group arrival order and sorts only slots of that
        // producer; no content equality transfers ownership across groups.
        let position = self
            .occurrences
            .iter()
            .position(|old| old.producer == occurrence.producer && old.index > occurrence.index)
            .or_else(|| {
                self.occurrences
                    .iter()
                    .rposition(|old| old.producer == occurrence.producer)
                    .map(|last| last + 1)
            })
            .unwrap_or(self.occurrences.len());
        self.occurrences.insert(position, occurrence);
        Ok(())
    }

    fn retained_size(&self) -> Option<usize> {
        self.retained_size_with(OCCURRENCE_OVERHEAD)
    }

    fn retained_size_with(&self, overhead: usize) -> Option<usize> {
        self.occurrences
            .iter()
            .try_fold(MAGIC.len() + 16 + 4, |size, entry| {
                size.checked_add(overhead + size_of::<Occurrence>())
                    .and_then(|size| size.checked_add(entry.original.len()))
                    .and_then(|size| size.checked_add(entry.projection.len()))
            })
    }

    pub fn fits_additional(&self, original: usize, projection: usize) -> bool {
        self.retained_size()
            .and_then(|size| size.checked_add(OCCURRENCE_OVERHEAD + size_of::<Occurrence>()))
            .and_then(|size| size.checked_add(original))
            .and_then(|size| size.checked_add(projection))
            .is_some_and(|size| size <= MAX_PENDING_BYTES)
    }

    #[inline(never)]
    fn matches_backing(&self, bytes: &Bytes) -> Result<bool, RawPendingError> {
        // A pre-marker row still backs an unchanged journal verbatim, but
        // only while no occurrence has a marker it cannot represent.
        let current = bytes.starts_with(MAGIC);
        let compact = current || bytes.starts_with(COMPACT_MAGIC);
        if !compact && !bytes.starts_with(GROUPED_MAGIC) {
            return Ok(false);
        }
        let mut cursor = Cursor {
            bytes: bytes.clone(),
            offset: MAGIC.len(),
        };
        if cursor.take(16)?.as_ref() != self.generation
            || cursor.number()? != self.occurrences.len()
        {
            return Ok(false);
        }
        for entry in &self.occurrences {
            if cursor.take(1)?[0] != u8::from(entry.producer.is_some())
                || cursor.take(16)?.as_ref() != entry.producer.map_or([0; 16], |id| id.0)
                || cursor.take(1)?[0] != u8::from(entry.index.is_some())
                || cursor.number()? != usize::try_from(entry.index.unwrap_or(0))?
            {
                return Ok(false);
            }
            if current {
                if cursor.take(1)?[0] != edit_origin_byte(entry.edit_origin) {
                    return Ok(false);
                }
            } else if entry.edit_origin.is_some() {
                return Ok(false);
            }
            let original = cursor.blob()?;
            let projection = cursor.projection(&original, compact)?;
            for (saved, live) in [
                (&original, &entry.original),
                (&projection, &entry.projection),
            ] {
                if saved.len() != live.len() || (saved.as_ptr() != live.as_ptr() && saved != live) {
                    return Ok(false);
                }
            }
        }
        Ok(cursor.remaining() == 0)
    }

    #[inline(never)]
    pub fn encode(&self) -> Result<Bytes, RawPendingError> {
        self.validate()?;
        // A retry of the same physical occurrences needs the existing bytes,
        // not another row-sized allocation. Compare metadata and every slice
        // so even an edited occurrence cannot reuse stale backing.
        if let Some(backing) = &self.backing
            && self.matches_backing(backing)?
        {
            return Ok(backing.clone());
        }
        // Do the complete wire-bound check before allocating the replacement.
        let mut length = MAGIC.len() + 16 + 4;
        for occurrence in &self.occurrences {
            u32::try_from(occurrence.original.len())?;
            u32::try_from(occurrence.projection.len())?;
            length = length
                .checked_add(OCCURRENCE_OVERHEAD)
                .and_then(|n| n.checked_add(occurrence.original.len()))
                .and_then(|n| n.checked_add(occurrence.projection.len()))
                .ok_or(RawPendingError::SizeOverflow)?;
        }
        if !self
            .retained_size()
            .is_some_and(|retained| retained <= MAX_PENDING_BYTES)
        {
            return Err(RawPendingError::ExceedsAdmission);
        }
        // Equal carrier/projection bytes share one stored slice. Admission
        // still uses the conservative unshared size, preserving its limit.
        let saved: usize = self
            .occurrences
            .iter()
            .filter(|entry| entry.original == entry.projection)
            .map(|entry| entry.projection.len())
            .sum();
        let mut out = Vec::with_capacity(length - saved);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.generation);
        out.extend_from_slice(&u32::try_from(self.occurrences.len())?.to_le_bytes());
        for occurrence in &self.occurrences {
            out.push(u8::from(occurrence.producer.is_some()));
            out.extend_from_slice(&occurrence.producer.map_or([0; 16], |id| id.0));
            out.push(u8::from(occurrence.index.is_some()));
            out.extend_from_slice(&occurrence.index.unwrap_or(0).to_le_bytes());
            out.push(edit_origin_byte(occurrence.edit_origin));
            out.extend_from_slice(&u32::try_from(occurrence.original.len())?.to_le_bytes());
            out.extend_from_slice(&occurrence.original);
            if occurrence.original == occurrence.projection {
                out.extend_from_slice(&u32::MAX.to_le_bytes());
            } else {
                out.extend_from_slice(&u32::try_from(occurrence.projection.len())?.to_le_bytes());
                out.extend_from_slice(&occurrence.projection);
            }
        }
        Ok(out.into())
    }
}

fn edit_origin_byte(origin: Option<wacore::types::message::MessageEditOrigin>) -> u8 {
    match origin {
        None => 0,
        Some(wacore::types::message::MessageEditOrigin::Legacy) => 1,
        Some(wacore::types::message::MessageEditOrigin::SecretValidated) => 2,
        // MessageEditOrigin is non-exhaustive; an unknown future origin
        // records as unrecorded, so replay preserves it as unknown.
        Some(_) => 0,
    }
}
struct Cursor {
    bytes: Bytes,
    offset: usize,
}
impl Cursor {
    fn remaining(&self) -> usize {
        self.bytes.len() - self.offset
    }
    #[inline(never)]
    fn end(&self, count: usize) -> Result<usize, RawPendingError> {
        self.offset
            .checked_add(count)
            .filter(|end| *end <= self.bytes.len())
            .ok_or(RawPendingError::Truncated)
    }
    #[inline(never)]
    fn take(&mut self, count: usize) -> Result<Bytes, RawPendingError> {
        let end = self.end(count)?;
        let bytes = self.bytes.slice(self.offset..end);
        self.offset = end;
        Ok(bytes)
    }
    #[inline(never)]
    fn number(&mut self) -> Result<usize, RawPendingError> {
        let end = self.end(4)?;
        // Fixed-width metadata needs no owned Bytes slice or refcount bump.
        let number = u32::from_le_bytes(self.bytes[self.offset..end].try_into()?);
        self.offset = end;
        Ok(usize::try_from(number)?)
    }
    fn blob(&mut self) -> Result<Bytes, RawPendingError> {
        let length = self.number()?;
        self.take(length)
    }
    fn projection(&mut self, original: &Bytes, compact: bool) -> Result<Bytes, RawPendingError> {
        let length = self.number()?;
        if compact && length == u32::MAX as usize {
            Ok(original.clone())
        } else {
            self.take(length)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn occurrence(index: u32, value: &'static [u8]) -> Occurrence {
        Occurrence {
            producer: None,

            index: Some(index),
            edit_origin: None,
            original: Bytes::from_static(value),
            projection: Bytes::from_static(value),
        }
    }

    #[test]
    fn raw_pending_compaction_keeps_unshared_admission_bound() {
        let mut journal = PendingJournal::default();
        let mut entry = occurrence(0, b"");
        entry.original = vec![7; MAX_PENDING_BYTES / 2].into();
        entry.projection = entry.original.clone();
        journal.occurrences.push(entry);
        assert!(
            journal.encode().is_err(),
            "sharing must not raise the logical limit"
        );
        let mut wire = Vec::new();
        wire.extend_from_slice(MAGIC);
        wire.extend_from_slice(&[7; 16]);
        wire.extend_from_slice(&1u32.to_le_bytes());
        wire.extend_from_slice(&[0; 17]);
        wire.push(1);
        wire.extend_from_slice(&0u32.to_le_bytes());
        wire.push(0);
        wire.extend_from_slice(&u32::try_from(MAX_PENDING_BYTES / 2).unwrap().to_le_bytes());
        wire.extend_from_slice(&journal.occurrences[0].original);
        wire.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(wire.len() < MAX_PENDING_BYTES);
        assert!(PendingJournal::decode(wire.into()).is_err());
    }

    #[test]
    fn raw_pending_compaction_preserves_payloads_and_legacy_grouped_rows() {
        let mut journal = PendingJournal::default();
        journal.merge(occurrence(0, b"equal plaintext")).unwrap();
        let compact = journal.encode().unwrap();
        let restored = PendingJournal::decode(compact.clone()).unwrap();
        assert_eq!(
            restored.occurrences[0].original,
            restored.occurrences[0].projection
        );
        assert_eq!(
            restored.occurrences[0].original.as_ptr(),
            restored.occurrences[0].projection.as_ptr()
        );
        assert_eq!(restored.encode().unwrap(), compact);
        // Rebuild the pre-marker \x03 row: drop the compact projection
        // sentinel and the edit-origin byte, spell the projection out.
        let mut old = compact[..compact.len() - 4].to_vec();
        old.remove(MAGIC.len() + 16 + 4 + 17 + 1 + 4);
        old[5] = 3;
        old.extend_from_slice(&15u32.to_le_bytes());
        old.extend_from_slice(b"equal plaintext");
        let mut restored = PendingJournal::decode(old.clone().into()).unwrap();
        assert_eq!(restored.encode().unwrap().as_ref(), old);
        restored
            .merge(Occurrence {
                producer: None,
                index: Some(1),
                edit_origin: None,
                original: Bytes::from_static(b"carrier"),
                projection: Bytes::new(),
            })
            .unwrap();
        let upgraded = restored.encode().unwrap();
        assert!(upgraded.starts_with(MAGIC));
        let restored = PendingJournal::decode(upgraded).unwrap();
        assert_eq!(restored.occurrences[1].original.as_ref(), b"carrier");
        assert!(restored.occurrences[1].projection.is_empty());
    }

    #[test]
    fn raw_pending_journal_keeps_equal_occurrences_and_rejects_slot_conflict() {
        let mut journal = PendingJournal::default();
        journal.merge(occurrence(2, b"B")).unwrap();
        journal.merge(occurrence(0, b"A")).unwrap();
        journal.merge(occurrence(1, b"A")).unwrap();
        journal.merge(occurrence(1, b"A")).unwrap();
        assert!(journal.merge(occurrence(1, b"other")).is_err());
        let restored = PendingJournal::decode(journal.encode().unwrap()).unwrap();
        assert_eq!(restored.occurrences.len(), 3);
        assert_eq!(
            restored
                .occurrences
                .iter()
                .map(|entry| entry.original.as_ref())
                .collect::<Vec<_>>(),
            [b"A".as_slice(), b"A".as_slice(), b"B".as_slice()]
        );
    }

    #[test]
    fn raw_pending_retry_groups_keep_distinct_skdm_carriers_at_the_same_slot() {
        let first = StanzaOrigin::new();
        let retry = StanzaOrigin::new();
        let mut journal = PendingJournal::default();
        let entry = |producer, raw: &'static [u8]| Occurrence {
            producer: Some(producer),

            index: Some(0),
            edit_origin: None,
            original: Bytes::from_static(raw),
            projection: Bytes::from_static(b"same consumer"),
        };
        journal.merge(entry(first, b"original SKDM")).unwrap();
        journal.merge(entry(retry, b"rotated SKDM")).unwrap();
        journal.merge(entry(first, b"original SKDM")).unwrap();
        assert!(journal.merge(entry(first, b"conflicting slot")).is_err());
        let restored = PendingJournal::decode(journal.encode().unwrap()).unwrap();
        assert_eq!(restored.occurrences.len(), 2);
        assert_eq!(restored.occurrences[0].original.as_ref(), b"original SKDM");
        assert_eq!(restored.occurrences[1].original.as_ref(), b"rotated SKDM");
        assert_eq!(restored.occurrences[0].producer, Some(first));
        assert_eq!(restored.occurrences[1].producer, Some(retry));
    }

    #[test]
    fn raw_pending_new_generation_cannot_reuse_predecessor_revision() {
        let mut first = PendingJournal::default();
        first.merge(occurrence(0, b"A")).unwrap();
        let bytes = first.encode().unwrap();
        let same_owner = PendingJournal::decode(bytes.clone()).unwrap();
        assert_eq!(same_owner.encode().unwrap(), bytes);
        let mut successor = PendingJournal::default();
        successor.merge(occurrence(0, b"A")).unwrap();
        assert_ne!(
            wacore::store::traits::PendingInboundRevision::for_bytes(&bytes),
            wacore::store::traits::PendingInboundRevision::for_bytes(&successor.encode().unwrap())
        );
    }

    #[test]
    fn raw_pending_parser_budget_includes_backing_and_occurrence_metadata() {
        let count = MAX_PENDING_BYTES / 40;
        let mut wire = Vec::with_capacity(MAGIC.len() + 20 + count * OCCURRENCE_OVERHEAD);
        wire.extend_from_slice(MAGIC);
        wire.extend_from_slice(&[7; 16]);
        wire.extend_from_slice(&u32::try_from(count).unwrap().to_le_bytes());
        for index in 0..count {
            wire.extend_from_slice(&[0; 17]);
            wire.push(1);
            wire.extend_from_slice(&u32::try_from(index).unwrap().to_le_bytes());
            wire.push(0);
            wire.extend_from_slice(&[0; 8]);
        }
        assert!(
            wire.len() < MAX_PENDING_BYTES,
            "wire limit alone admits the frame"
        );
        assert!(count * size_of::<Occurrence>() + wire.len() > MAX_PENDING_BYTES);
        assert!(
            PendingJournal::decode(wire.into()).is_err(),
            "refuse before allocating the oversized metadata vector"
        );
    }

    #[test]
    fn raw_pending_encoder_and_decoder_share_backing_metadata_bound() {
        let metadata = size_of::<Occurrence>();
        let fixed = MAGIC.len() + 16 + 4 + OCCURRENCE_OVERHEAD;
        let mut journal = PendingJournal::default();
        let mut entry = occurrence(0, b"");
        entry.original = vec![7; MAX_PENDING_BYTES - fixed - metadata].into();
        journal.merge(entry).unwrap();
        let admitted = journal.encode().unwrap();
        assert_eq!(admitted.len() + metadata, MAX_PENDING_BYTES);
        assert_eq!(
            PendingJournal::decode(admitted).unwrap().occurrences.len(),
            1
        );
        journal.occurrences[0].original = vec![7; MAX_PENDING_BYTES - fixed - metadata + 1].into();
        assert!(
            journal.encode().is_err(),
            "refuse a frame the decoder cannot retain"
        );
    }

    #[test]
    fn raw_pending_journal_rejects_truncation_future_version_and_oversize() {
        let mut journal = PendingJournal::default();
        journal.merge(occurrence(0, b"A")).unwrap();
        let bytes = journal.encode().unwrap();
        for end in 1..bytes.len() {
            assert!(PendingJournal::decode(bytes.slice(..end)).is_err());
        }
        let mut future = bytes.to_vec();
        future[5] = 6;
        assert!(PendingJournal::decode(future.into()).is_err());
        journal.occurrences[0].original = vec![0; MAX_PENDING_BYTES].into();
        assert!(journal.encode().is_err());
    }
    #[test]
    fn raw_pending_integral_retained_heap_sample() {
        use crate::test_alloc::{current_heap_sample, heap_sample};
        use std::sync::Arc;
        use wacore::store::traits::{PendingInboundLease, PendingInboundRecord};
        for payload in [128, 1800 * 1024] {
            let (baseline, baseline_held) = heap_sample(|| {
                let mut stages = [crate::test_alloc::HeapSample::default(); 6];
                let mut message = waproto::whatsapp::Message::default();
                message.conversation = Some("x".repeat(payload));
                stages[0] = current_heap_sample();
                let projection: Bytes = waproto::codec::message_to_vec(&message).into();
                let mut journal = PendingJournal::default();
                journal
                    .merge(Occurrence {
                        producer: Some(StanzaOrigin::new()),
                        index: Some(0),
                        edit_origin: None,
                        original: projection.clone(),
                        projection,
                    })
                    .unwrap();
                stages[1] = current_heap_sample();
                let row = journal.encode().unwrap();
                stages[2] = current_heap_sample();
                let copied = Bytes::copy_from_slice(&row);
                let decoded = PendingJournal::decode(copied).unwrap();
                stages[3] = current_heap_sample();
                let graphs: Vec<_> = decoded
                    .occurrences
                    .iter()
                    .map(|entry| waproto::codec::message_decode(&entry.projection).unwrap())
                    .collect();
                stages[4] = current_heap_sample();
                // Reference the old copying handoff, including its newly
                // allocated replacement even when the row was unchanged.
                let replacement = Bytes::copy_from_slice(&decoded.encode().unwrap());
                stages[5] = current_heap_sample();
                (message, journal, row, decoded, graphs, replacement, stages)
            });
            eprintln!(
                "copying reference payload={payload}: {baseline:?}, stages={:?}",
                baseline_held.6
            );
            drop(baseline_held);
            for (append, cold) in [(false, false), (true, false), (false, true), (true, true)] {
                let (optimized, held) = heap_sample(|| {
                    let mut stages = [crate::test_alloc::HeapSample::default(); 6];
                    let mut message = waproto::whatsapp::Message::default();
                    message.conversation = Some("x".repeat(payload));
                    let message = Arc::new(message);
                    stages[0] = current_heap_sample();
                    let projection: Bytes = waproto::codec::message_to_vec(&message).into();
                    let mut journal = PendingJournal::default();
                    journal
                        .merge(Occurrence {
                            producer: Some(StanzaOrigin::new()),
                            index: Some(0),
                            edit_origin: None,
                            original: projection.clone(),
                            projection: projection.clone(),
                        })
                        .unwrap();
                    stages[1] = current_heap_sample();
                    let row = journal.encode().unwrap();
                    let row_ptr = row.as_ptr();
                    let owned_row = Vec::from(row);
                    assert_eq!(
                        owned_row.as_ptr(),
                        row_ptr,
                        "unique row transfers without copying"
                    );
                    let record = PendingInboundRecord::new(
                        owned_row,
                        PendingInboundLease::new(Arc::new(())),
                    );
                    drop(journal);
                    stages[2] = current_heap_sample();
                    let (backing, lease) = record.into_bytes();
                    let mut decoded = PendingJournal::decode(backing).unwrap();
                    stages[3] = current_heap_sample();
                    assert_eq!(decoded.occurrences[0].projection, projection);
                    // A cold client has only the stored row. Release fixture
                    // setup objects before decoding; the peak still includes
                    // their earlier transient coexistence during preparation.
                    let (message, projection, replay_graph) = if cold {
                        drop(message);
                        drop(projection);
                        let graph = Arc::new(
                            waproto::codec::message_decode(&decoded.occurrences[0].projection)
                                .unwrap(),
                        );
                        (None, None, graph)
                    } else {
                        let graph = Arc::clone(&message);
                        (Some(message), Some(projection), graph)
                    };
                    stages[4] = current_heap_sample();
                    if append {
                        decoded
                            .merge(Occurrence {
                                producer: Some(StanzaOrigin::new()),
                                index: Some(1),
                                edit_origin: None,
                                original: Bytes::from_static(b"\x0a\x83\x00new"),
                                projection: Bytes::from_static(b"\x0a\x03new"),
                            })
                            .unwrap();
                    }
                    let replacement = decoded.encode().unwrap();
                    stages[5] = current_heap_sample();
                    (
                        message,
                        projection,
                        decoded,
                        replay_graph,
                        replacement,
                        lease,
                        stages,
                    )
                });
                eprintln!(
                    "shared ownership payload={payload}, append={append}, cold={cold}: {optimized:?}, stages={:?}",
                    held.6
                );
                // This flat conversation fixture accounts for current graph,
                // projection, prior row and replacement. Three admission-sized
                // buffers plus 64 KiB cover their transient bookkeeping. This
                // is not a global heap limit for arbitrary protobuf graphs,
                // concurrent receives or SQLite's own internal allocations.
                let scenario_budget = 3 * MAX_PENDING_BYTES + 64 * 1024;
                assert!(optimized.peak <= scenario_budget as i64);
                assert!(optimized.retained <= optimized.peak);
                // Only unchanged warm retry has the same work as the
                // copying reference. Cold decode and append are separate
                // peak scenarios, not equivalent allocation comparisons.
                if !append && !cold {
                    assert!(optimized.allocations < baseline.allocations);
                }
                if payload > 1024 && !append && !cold {
                    assert!(
                        optimized.peak * 4 <= baseline.peak * 3,
                        "large payload must eliminate copies, not only raise a limit"
                    );
                }
                drop(held);
            }
        }
    }

    #[test]
    fn raw_pending_dense_graph_heap_sample() {
        use crate::test_alloc::{current_heap_sample, heap_sample};
        let (sample, held) = heap_sample(|| {
            let mut message = waproto::whatsapp::Message::default();
            let mut text = waproto::whatsapp::message::ExtendedTextMessage::default();
            let mut context = waproto::whatsapp::ContextInfo::default();
            context.mentioned_jid = vec![String::new(); 8192];
            text.context_info = waproto::protobuf::MessageField::some(context);
            message.extended_text_message = waproto::protobuf::MessageField::some(text);
            let graph = current_heap_sample();
            let projection: Bytes = waproto::codec::message_to_vec(&message).into();
            let mut journal = PendingJournal::default();
            journal
                .merge(Occurrence {
                    producer: Some(StanzaOrigin::new()),
                    index: Some(0),
                    edit_origin: None,
                    original: projection.clone(),
                    projection: projection.clone(),
                })
                .unwrap();
            let row = journal.encode().unwrap();
            let decoded = waproto::codec::message_decode(&projection).unwrap();
            (message, projection, journal, row, decoded, graph)
        });
        eprintln!(
            "dense graph: {sample:?}, graph={:?}, projection={}, row={}",
            held.5,
            held.1.len(),
            held.3.len()
        );
        assert!(held.3.len() < MAX_PENDING_BYTES);
        // Empty repeated strings still allocate a Vec of String headers.
        // Wire admission alone therefore cannot bound the decoded graph.
        assert!(held.5.retained > held.1.len() as i64);
        assert_eq!(
            held.4
                .extended_text_message
                .as_option()
                .unwrap()
                .context_info
                .as_option()
                .unwrap()
                .mentioned_jid
                .len(),
            8192
        );
        drop(held);
    }

    #[test]
    fn raw_pending_backing_reuse_checks_direct_edits() {
        let mut initial = PendingJournal::default();
        initial.merge(occurrence(0, b"old")).unwrap();
        let bytes = initial.encode().unwrap();
        for edit in 0..4 {
            let mut edited = PendingJournal::decode(bytes.clone()).unwrap();
            match edit {
                0 => edited.generation[0] ^= 1,
                1 => edited.occurrences[0].producer = Some(StanzaOrigin::new()),
                2 => edited.occurrences[0].index = Some(1),
                _ => edited.occurrences[0].projection = Bytes::from_static(b"new projection"),
            }
            let replacement = edited.encode().unwrap();
            assert_ne!(replacement.as_ptr(), bytes.as_ptr());
            let restored = PendingJournal::decode(replacement).unwrap();
            assert_eq!(restored.generation, edited.generation);
            assert_eq!(
                restored.occurrences[0].producer,
                edited.occurrences[0].producer
            );
            assert_eq!(restored.occurrences[0].index, edited.occurrences[0].index);
            assert_eq!(
                restored.occurrences[0].projection,
                edited.occurrences[0].projection
            );
        }
        let mut decoded = PendingJournal::decode(bytes.clone()).unwrap();
        assert_eq!(decoded.encode().unwrap().as_ptr(), bytes.as_ptr());
        decoded.occurrences[0].original = Bytes::from_static(b"edited");
        let replacement = decoded.encode().unwrap();
        assert_ne!(replacement.as_ptr(), bytes.as_ptr());
        let restored = PendingJournal::decode(replacement).unwrap();
        assert_eq!(restored.occurrences[0].original.as_ref(), b"edited");
    }

    #[test]
    fn raw_pending_replay_preserves_the_established_edit_origin() {
        use std::sync::Arc;
        use wacore::types::message::MessageEditOrigin;
        let info = Arc::new(wacore::types::message::MessageInfo::default());
        let mut content = waproto::whatsapp::Message::default();
        content.conversation = Some("edited".into());
        let edit = crate::send::build_edit_message(
            &"5511000000009@s.whatsapp.net".parse().unwrap(),
            "PARENT".into(),
            None,
            Box::new(content),
            1_700_000_000_000,
        );
        let projection: Bytes = waproto::codec::message_to_vec(&edit).into();
        let secret_envelope = {
            let mut envelope = waproto::whatsapp::message::SecretEncryptedMessage::default();
            envelope.secret_enc_type = Some(
                waproto::whatsapp::message::secret_encrypted_message::SecretEncType::MessageEdit,
            );
            envelope
        };
        let secret_carrier: Bytes = {
            let mut msg = waproto::whatsapp::Message::default();
            msg.secret_encrypted_message =
                waproto::protobuf::MessageField::some(secret_envelope.clone());
            waproto::codec::message_to_vec(&msg).into()
        };
        // The forgery shape: a legacy edit that dispatched as Legacy
        // beside a malformed secret envelope, both under the device-sent
        // wrapper. The carrier's envelope type must not upgrade the
        // marker on replay.
        let mixed_carrier: Bytes = {
            let mut inner = edit;
            inner.secret_encrypted_message = waproto::protobuf::MessageField::some(secret_envelope);
            let mut dsm = waproto::whatsapp::message::DeviceSentMessage::default();
            dsm.message = waproto::protobuf::MessageField::some(inner);
            let mut msg = waproto::whatsapp::Message::default();
            msg.device_sent_message = waproto::protobuf::MessageField::some(dsm);
            waproto::codec::message_to_vec(&msg).into()
        };
        let cases = [
            (
                projection.clone(),
                Some(MessageEditOrigin::Legacy),
                Some(MessageEditOrigin::Legacy),
            ),
            (
                secret_carrier,
                Some(MessageEditOrigin::SecretValidated),
                Some(MessageEditOrigin::SecretValidated),
            ),
            (
                mixed_carrier.clone(),
                Some(MessageEditOrigin::Legacy),
                Some(MessageEditOrigin::Legacy),
            ),
            // No recorded origin (a row written before the marker
            // existed): the origin stays unknown — neither Legacy nor
            // SecretValidated — whatever the carrier or projection say.
            (mixed_carrier, None, None),
        ];
        for (original, recorded, expected) in cases {
            // Two journal generations: the marker established at prepare
            // time survives the row being rewritten, not just first read.
            let mut entry = Occurrence {
                producer: Some(StanzaOrigin::new()),
                index: Some(0),
                edit_origin: recorded,
                original,
                projection: projection.clone(),
            };
            for _ in 0..2 {
                let delivery =
                    PendingDelivery::from_occurrence(entry.clone(), 0, &info, None, None).unwrap();
                assert_eq!(delivery.item.edit_origin, expected);
                let mut journal = PendingJournal::default();
                journal.merge(entry).unwrap();
                entry = PendingJournal::decode(journal.encode().unwrap())
                    .unwrap()
                    .occurrences
                    .into_iter()
                    .next()
                    .unwrap();
                assert_eq!(entry.edit_origin, recorded);
            }
        }
        // A pre-marker \x04 row decodes with no recorded origin, replays
        // with that origin still unknown, and still backs an unchanged
        // journal verbatim.
        let mut journal = PendingJournal::default();
        journal
            .merge(Occurrence {
                producer: Some(StanzaOrigin::new()),
                index: Some(0),
                edit_origin: None,
                original: projection.clone(),
                projection: projection.clone(),
            })
            .unwrap();
        let mut old_row = journal.encode().unwrap().to_vec();
        old_row.remove(MAGIC.len() + 16 + 4 + 17 + 1 + 4);
        old_row[5] = 4;
        let decoded = PendingJournal::decode(old_row.clone().into()).unwrap();
        assert_eq!(decoded.occurrences[0].edit_origin, None);
        let delivery =
            PendingDelivery::from_occurrence(decoded.occurrences[0].clone(), 0, &info, None, None)
                .unwrap();
        assert_eq!(delivery.item.edit_origin, None);
        assert_eq!(decoded.encode().unwrap().as_ref(), old_row);
        // Merge adoption: an unrecorded occurrence takes a marker a
        // covering delivery established, but a recorded marker is
        // never rewritten by an unrecorded or differently-marked one.
        let producer = decoded.occurrences[0].producer;
        for (recorded, covering, expected) in [
            (
                None,
                Some(MessageEditOrigin::Legacy),
                Some(MessageEditOrigin::Legacy),
            ),
            (
                Some(MessageEditOrigin::Legacy),
                None,
                Some(MessageEditOrigin::Legacy),
            ),
            (
                Some(MessageEditOrigin::SecretValidated),
                Some(MessageEditOrigin::Legacy),
                Some(MessageEditOrigin::SecretValidated),
            ),
            (None, None, None),
        ] {
            let occurrence = |edit_origin| Occurrence {
                producer,
                index: Some(0),
                edit_origin,
                original: projection.clone(),
                projection: projection.clone(),
            };
            let mut journal = PendingJournal::default();
            journal.merge(occurrence(recorded)).unwrap();
            journal.merge(occurrence(covering)).unwrap();
            assert_eq!(journal.occurrences[0].edit_origin, expected);
        }
        // A non-edit projection with no recorded marker stays unmarked.
        let mut text = waproto::whatsapp::Message::default();
        text.conversation = Some("hi".into());
        let text: Bytes = waproto::codec::message_to_vec(&text).into();
        let delivery = PendingDelivery::from_occurrence(
            Occurrence {
                producer: None,
                index: Some(0),
                edit_origin: None,
                original: text.clone(),
                projection: text,
            },
            0,
            &info,
            None,
            None,
        )
        .unwrap();
        assert_eq!(delivery.item.edit_origin, None);
    }
}
