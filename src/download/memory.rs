use std::io::{self, Cursor, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

use super::{DownloadPolicyError, DownloadWriter};

#[derive(Clone)]
pub(crate) struct MemoryBudget(Arc<BudgetState>);

struct BudgetState {
    limit: usize,
    used: Mutex<usize>,
}

impl MemoryBudget {
    pub(crate) fn new(limit: usize) -> Self {
        Self(Arc::new(BudgetState {
            limit,
            used: Mutex::new(0),
        }))
    }

    #[cfg(test)]
    pub(crate) fn used(&self) -> usize {
        *self.0.used.lock().unwrap()
    }

    fn limit(&self) -> usize {
        self.0.limit
    }
}

pub(super) struct MemoryReservation {
    budget: MemoryBudget,
    bytes: usize,
}

impl MemoryReservation {
    fn resize(&mut self, required: usize, preferred: usize) -> Result<usize, DownloadPolicyError> {
        // These bytes already belong to this lease, regardless of other reservations.
        if required <= self.bytes && preferred == self.bytes {
            return Ok(self.bytes);
        }
        let mut used = self
            .budget
            .0
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let available = self.budget.0.limit - (*used - self.bytes);
        // Waiting can deadlock against completed blobs retained by this batch.
        if required > available {
            return Err(DownloadPolicyError::MemoryBudgetExceeded {
                limit: self.budget.0.limit,
            });
        }
        let capacity = preferred.min(available).max(required);
        *used = *used - self.bytes + capacity;
        self.bytes = capacity;
        Ok(capacity)
    }
}

impl Drop for MemoryReservation {
    fn drop(&mut self) {
        let mut used = self
            .budget
            .0
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *used -= self.bytes;
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(super) struct MemoryPolicyCause(#[source] pub(super) DownloadPolicyError);

fn policy_io(error: DownloadPolicyError) -> io::Error {
    io::Error::other(MemoryPolicyCause(error))
}

/// Repack a finished buffer only for a tiny body beside material slack:
/// at most 64 KiB of body with at least 256 KiB of slack. Balanced buffers
/// and buffers at a full budget keep their allocation.
const COMPACT_MIN_SLACK_BYTES: usize = 256 * 1024;
const COMPACT_MAX_COPY_BYTES: usize = 64 * 1024;

fn compact_finished_buffer(body: Vec<u8>, reservation: &mut Option<MemoryReservation>) -> Vec<u8> {
    let len = body.len();
    let slack = body.capacity().saturating_sub(len);
    if slack < COMPACT_MIN_SLACK_BYTES || len > COMPACT_MAX_COPY_BYTES {
        return body;
    }
    // The transient copy is charged before it allocates. When the charge or
    // the allocation fails, the verified buffer is kept unchanged; the caller
    // reconciles the reservation to the returned buffer on every path, so a
    // refused compaction neither uncharges live bytes nor fails the download.
    if let Some(reservation) = reservation.as_mut() {
        let Some(charged) = reservation.bytes.checked_add(len) else {
            return body;
        };
        if reservation.resize(charged, charged).is_err() {
            return body;
        }
    }
    let mut compacted = Vec::new();
    // The allocator may hand back more than the prepaid len. Only a copy
    // whose actual capacity fits the prepaid charge replaces the original.
    if compacted.try_reserve_exact(len).is_err() || compacted.capacity() > len {
        return body;
    }
    compacted.extend_from_slice(&body);
    compacted
}

/// Starts without a payload allocation. Small budgets stay lazy; large admitted
/// buffers may preallocate on the caller. Reservations follow the allocation
/// into the prefetch map, including while other jobs run.
pub(crate) struct MemoryWriter {
    cursor: Cursor<Vec<u8>>,
    initial_capacity: usize,
    reservation: Option<MemoryReservation>,
}

impl MemoryWriter {
    pub(super) fn new(initial_capacity: usize, budget: Option<MemoryBudget>) -> Self {
        Self {
            cursor: Cursor::new(Vec::new()),
            initial_capacity,
            reservation: budget.map(|budget| MemoryReservation { budget, bytes: 0 }),
        }
    }

    pub(crate) fn bounded(
        declared: u64,
        budget: MemoryBudget,
    ) -> Result<Self, DownloadPolicyError> {
        let size =
            usize::try_from(declared).map_err(|_| DownloadPolicyError::MemoryBudgetExceeded {
                limit: budget.limit(),
            })?;
        let mut writer = Self::new(0, Some(budget));
        if let Some(reservation) = &mut writer.reservation {
            reservation.resize(size, size)?;
        }
        Ok(writer)
    }

    pub(crate) fn into_bytes(self) -> bytes::Bytes {
        // Bytes clones and slices must retain the lease with the allocation.
        let (buffer, reservation) = self.into_parts();
        bytes::Bytes::from_owner(MemoryBody {
            buffer,
            _reservation: reservation,
        })
    }

    pub(super) fn into_parts(mut self) -> (Vec<u8>, Option<MemoryReservation>) {
        let buffer = compact_finished_buffer(self.cursor.into_inner(), &mut self.reservation);
        if let Some(reservation) = &mut self.reservation {
            let actual = buffer.capacity();
            assert!(actual <= reservation.bytes);
            if actual < reservation.bytes {
                let mut used = reservation
                    .budget
                    .0
                    .used
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *used -= reservation.bytes - actual;
                reservation.bytes = actual;
            }
        }
        (buffer, self.reservation)
    }

    // Large admitted blobs can allocate on the async caller, where the
    // retained bytes will also be published/dropped. Small embedded budgets
    // remain lazy so network/foreground admission can release transient RAM.
    pub(crate) fn preallocate_large(&mut self) -> Result<(), DownloadPolicyError> {
        if let Some(reservation) = &self.reservation
            && reservation.bytes >= 64 * 1024
        {
            self.reserve(reservation.bytes)?;
        }
        Ok(())
    }

    pub(super) fn adopt_buffered_body(
        &mut self,
        body: Vec<u8>,
        wire_len: usize,
    ) -> Result<(), DownloadPolicyError> {
        if body.is_empty() {
            return Ok(());
        }
        // Allow encryption overhead and capacity already reserved for this blob.
        // Adapter over-allocation beyond that stays transient.
        let capacity = body.capacity();
        if let Some(reservation) = &mut self.reservation
            && capacity <= wire_len.max(reservation.bytes)
            && reservation.resize(capacity, capacity).is_ok()
        {
            self.cursor = Cursor::new(body);
        } else {
            self.reserve(body.len())?;
            self.cursor.get_mut().extend_from_slice(&body);
        }
        Ok(())
    }

    fn reserve(&mut self, required: usize) -> Result<(), DownloadPolicyError> {
        let current = self.cursor.get_ref().capacity();
        if required <= current {
            return Ok(());
        }
        let preferred = if let Some(reservation) = &self.reservation {
            required
                .max(current.saturating_mul(2))
                .max(reservation.bytes)
        } else {
            required
                .max(current.saturating_mul(2))
                .max(self.initial_capacity)
        };
        let target = if let Some(reservation) = &mut self.reservation {
            reservation.resize(required, preferred)?
        } else {
            preferred
        };
        let buffer = self.cursor.get_mut();
        if buffer.try_reserve_exact(target - buffer.len()).is_err() {
            if let Some(reservation) = &mut self.reservation {
                reservation.resize(current, current)?;
            }
            return Err(DownloadPolicyError::AllocationFailed);
        }
        if let Some(reservation) = &mut self.reservation {
            let actual = buffer.capacity().max(reservation.bytes);
            if let Err(error) = reservation.resize(actual, actual) {
                // An allocator may supply excess capacity. Never publish an
                // allocation that cannot be charged to the shared budget.
                *buffer = Vec::new();
                reservation.resize(0, 0)?;
                return Err(error);
            }
        }
        Ok(())
    }
}

struct MemoryBody {
    buffer: Vec<u8>,
    _reservation: Option<MemoryReservation>,
}

impl AsRef<[u8]> for MemoryBody {
    fn as_ref(&self) -> &[u8] {
        &self.buffer
    }
}

impl Write for MemoryWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let position = usize::try_from(self.cursor.position())
            .map_err(|_| policy_io(DownloadPolicyError::AllocationFailed))?;
        let required = position
            .checked_add(bytes.len())
            .ok_or_else(|| policy_io(DownloadPolicyError::AllocationFailed))?;
        self.reserve(required).map_err(policy_io)?;
        self.cursor.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for MemoryWriter {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}

impl DownloadWriter for MemoryWriter {
    fn truncate(&mut self, len: u64) -> io::Result<()> {
        let len =
            usize::try_from(len).map_err(|_| policy_io(DownloadPolicyError::AllocationFailed))?;
        if len > self.cursor.get_ref().len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot extend media buffer by truncating",
            ));
        }
        self.cursor.get_mut().truncate(len);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used(budget: &MemoryBudget) -> usize {
        *budget.0.used.lock().unwrap()
    }

    #[test]
    fn eager_large_buffers_stay_empty_and_keep_clone_lifetime_accounting() {
        for declared in [8192, 65536] {
            let budget = MemoryBudget::new(declared);
            let mut writer = MemoryWriter::bounded(declared as u64, budget.clone()).unwrap();
            writer.preallocate_large().unwrap();
            assert!(writer.cursor.get_ref().is_empty());
            assert_eq!(
                writer.cursor.get_ref().capacity(),
                if declared == 8192 { 0 } else { declared }
            );
            writer.write_all(b"verified payload").unwrap();
            let bytes = writer.into_bytes();
            assert_eq!(bytes.as_ref(), b"verified payload");
            let clone = bytes.clone();
            drop(bytes);
            assert_eq!(used(&budget), declared);
            assert!(MemoryWriter::bounded(1, budget.clone()).is_err());
            drop(clone);
            assert_eq!(used(&budget), 0);
        }
    }

    #[test]
    fn eager_allocation_overflow_is_fallible_and_releases_the_reservation() {
        let budget = MemoryBudget::new(usize::MAX);
        let mut writer = MemoryWriter::bounded(usize::MAX as u64, budget.clone()).unwrap();
        assert_eq!(
            writer.preallocate_large(),
            Err(DownloadPolicyError::AllocationFailed)
        );
        assert_eq!(writer.cursor.get_ref().capacity(), 0);
        assert_eq!(used(&budget), 0);
        drop(writer);
        assert_eq!(used(&budget), 0);
    }

    #[test]
    fn bytes_clones_and_slices_keep_the_allocation_charged() {
        let budget = MemoryBudget::new(32);
        let mut writer = MemoryWriter::bounded(32, budget.clone()).unwrap();
        writer.write_all(&[7; 32]).unwrap();
        let bytes = writer.into_bytes();
        let clone = bytes.clone();
        let slice = clone.slice(1..3);
        drop((bytes, clone));
        assert_eq!(slice.as_ref(), &[7; 2]);
        assert_eq!(used(&budget), 32);
        assert!(MemoryWriter::bounded(1, budget.clone()).is_err());
        drop(slice);
        assert_eq!(used(&budget), 0);
    }

    #[test]
    fn huge_declared_slack_is_compacted_before_the_buffer_is_published() {
        let budget = MemoryBudget::new(2 * 1024 * 1024);
        let mut writer = MemoryWriter::bounded(1024 * 1024, budget.clone()).unwrap();
        writer.write_all(&[7; 16]).unwrap();
        let bytes = writer.into_bytes();
        assert_eq!(bytes.as_ref(), &[7; 16]);
        let slice = bytes.slice(1..3);
        drop(bytes);
        assert_eq!(slice.as_ref(), &[7; 2]);
        let charged = used(&budget);
        assert!(
            (16..64 * 1024).contains(&charged),
            "live bytes stay charged and declared slack is reclaimed, charged={charged}"
        );
        let reusable = MemoryWriter::bounded(1536 * 1024, budget.clone())
            .expect("reclaimed capacity must be usable while the tiny slice survives");
        drop(reusable);
        assert_eq!(slice.as_ref(), &[7; 2]);
        drop(slice);
        assert_eq!(used(&budget), 0);
    }

    #[test]
    fn full_budget_keeps_the_original_buffer_when_the_copy_cannot_be_charged() {
        let budget = MemoryBudget::new(1024 * 1024);
        let mut writer = MemoryWriter::bounded(1024 * 1024, budget.clone()).unwrap();
        writer.write_all(&[7; 16]).unwrap();
        let before_ptr = writer.cursor.get_ref().as_ptr();
        let before_capacity = writer.cursor.get_ref().capacity();
        let (bytes, reservation) = writer.into_parts();
        assert_eq!(bytes.as_slice(), &[7; 16]);
        assert_eq!(bytes.as_ptr(), before_ptr);
        assert_eq!(bytes.capacity(), before_capacity);
        assert_eq!(
            used(&budget),
            bytes.capacity(),
            "the charge follows the actual retained allocation"
        );
        assert!(
            bytes.capacity() >= 512 * 1024,
            "with no headroom the original allocation is retained"
        );
        drop((bytes, reservation));
        assert_eq!(used(&budget), 0);
    }

    #[test]
    fn large_balanced_buffer_keeps_its_allocation() {
        let mut writer = MemoryWriter::new(0, None);
        writer.write_all(&vec![9; 1024 * 1024]).unwrap();
        let before_ptr = writer.cursor.get_ref().as_ptr();
        let before_capacity = writer.cursor.get_ref().capacity();
        let (bytes, _) = writer.into_parts();
        assert_eq!(bytes.len(), 1024 * 1024);
        assert_eq!(bytes.as_ptr(), before_ptr);
        assert_eq!(bytes.capacity(), before_capacity);
    }

    #[test]
    fn balanced_buffer_keeps_its_allocation() {
        let mut writer = MemoryWriter::new(0, None);
        writer.write_all(&[9; 32]).unwrap();
        let before_ptr = writer.cursor.get_ref().as_ptr();
        let before_capacity = writer.cursor.get_ref().capacity();
        let (bytes, _) = writer.into_parts();
        assert_eq!(bytes.as_ptr(), before_ptr);
        assert_eq!(bytes.capacity(), before_capacity);
    }

    #[test]
    fn oversized_body_keeps_its_allocation_even_with_large_slack() {
        let mut writer = MemoryWriter::new(4 * 1024 * 1024, None);
        writer.write_all(&vec![9; 128 * 1024]).unwrap();
        let before_ptr = writer.cursor.get_ref().as_ptr();
        let before_capacity = writer.cursor.get_ref().capacity();
        assert!(before_capacity - 128 * 1024 >= 256 * 1024);
        let (bytes, _) = writer.into_parts();
        assert_eq!(bytes.len(), 128 * 1024);
        assert_eq!(bytes.as_ptr(), before_ptr);
        assert_eq!(bytes.capacity(), before_capacity);
    }

    #[test]
    fn declared_sizes_are_admitted_without_allocating_bodies() {
        let budget = MemoryBudget::new(64);
        let first = MemoryWriter::bounded(32, budget.clone()).unwrap();
        let second = MemoryWriter::bounded(32, budget.clone()).unwrap();
        assert_eq!(first.cursor.get_ref().capacity(), 0);
        assert_eq!(second.cursor.get_ref().capacity(), 0);
        assert_eq!(used(&budget), 64);
        assert!(matches!(
            MemoryWriter::bounded(1, budget.clone()),
            Err(DownloadPolicyError::MemoryBudgetExceeded { limit: 64 })
        ));
        drop(first);
        let third = MemoryWriter::bounded(32, budget.clone()).unwrap();
        drop((second, third));
        assert_eq!(used(&budget), 0);
    }

    #[test]
    fn lazy_reservation_follows_completed_buffer_until_drop() {
        let budget = MemoryBudget::new(64);
        let mut writer = MemoryWriter::new(usize::MAX, Some(budget.clone()));
        assert_eq!(used(&budget), 0);
        writer.write_all(&[1; 32]).unwrap();
        let (bytes, reservation) = writer.into_parts();
        assert_eq!(bytes.len(), 32);
        assert_eq!(used(&budget), bytes.capacity());
        let mut next = MemoryWriter::new(0, Some(budget.clone()));
        next.write_all(&[2; 32]).unwrap();
        assert!(next.write_all(&[3]).is_err());
        assert_eq!(used(&budget), 64);
        drop((bytes, reservation));
        next.write_all(&[3; 32]).unwrap();
        assert_eq!(used(&budget), 64);
        drop(next);
        assert_eq!(used(&budget), 0);
    }

    #[test]
    fn oversized_and_overflow_allocations_fail_without_charging() {
        let budget = MemoryBudget::new(16);
        let mut writer = MemoryWriter::new(0, Some(budget.clone()));
        assert!(writer.write_all(&[0; 17]).is_err());
        assert_eq!(used(&budget), 0);
        assert_eq!(writer.cursor.get_ref().capacity(), 0);
        let mut writer = MemoryWriter::new(usize::MAX, None);
        let error = writer.write_all(b"x").unwrap_err();
        assert!(matches!(
            error.get_ref().unwrap().downcast_ref::<MemoryPolicyCause>(),
            Some(MemoryPolicyCause(DownloadPolicyError::AllocationFailed))
        ));
        assert_eq!(writer.cursor.get_ref().capacity(), 0);
    }

    #[test]
    fn concurrent_reservations_never_overcommit_or_wait() {
        let budget = MemoryBudget::new(64);
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let budget = budget.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let mut writer = MemoryWriter::new(0, Some(budget.clone()));
                    let success = writer.write_all(&[0; 32]).is_ok();
                    barrier.wait();
                    assert_eq!(used(&budget), 64);
                    barrier.wait();
                    success
                })
            })
            .collect();
        let successes = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter(|success| *success)
            .count();
        assert_eq!(successes, 2);
        assert_eq!(used(&budget), 0);
    }

    #[test]
    fn writing_within_a_lease_does_not_wait_for_shared_accounting() {
        let budget = MemoryBudget::new(32);
        let mut writer = MemoryWriter::bounded(32, budget.clone()).unwrap();
        let held = budget.0.used.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            writer.write_all(b"test").unwrap();
            tx.send(writer.into_bytes()).unwrap();
        });
        let completed = rx.recv_timeout(std::time::Duration::from_secs(1));
        drop(held);
        worker.join().unwrap();
        let bytes = completed.unwrap();
        assert_eq!(bytes.as_ref(), b"test");
        assert_eq!(used(&budget), 32);
        assert!(MemoryWriter::bounded(1, budget.clone()).is_err());
        drop(bytes);
        assert_eq!(used(&budget), 0);
    }
}
