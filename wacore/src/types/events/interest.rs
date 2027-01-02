use super::EventKind;

/// A set of [`EventKind`]s a handler wants delivered. Producers can query the
/// aggregate interest before building expensive payloads, and dispatch avoids
/// allocating an `Arc<Event>` when no handler wants the kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventInterest(pub(super) u128);

impl EventInterest {
    /// Every kind. Default for handlers that don't narrow their interest.
    pub const ALL: EventInterest = EventInterest(u128::MAX);

    /// No kinds.
    pub const fn none() -> Self {
        EventInterest(0)
    }

    /// Interest in exactly the given kinds.
    pub fn of(kinds: &[EventKind]) -> Self {
        let mut bits = 0u128;
        let mut i = 0;
        while i < kinds.len() {
            bits |= 1u128 << (kinds[i] as u8);
            i += 1;
        }
        EventInterest(bits)
    }

    /// Add a kind to the set.
    pub const fn with(self, kind: EventKind) -> Self {
        EventInterest(self.0 | (1u128 << (kind as u8)))
    }

    /// Whether `kind` is in the set.
    #[inline]
    pub const fn wants(self, kind: EventKind) -> bool {
        self.0 & (1u128 << (kind as u8)) != 0
    }

    /// Set union, for aggregating the interests of several handlers behind one
    /// bus registration.
    pub const fn union(self, other: Self) -> Self {
        EventInterest(self.0 | other.0)
    }

    pub(super) const fn words(self) -> (u64, u64) {
        (self.0 as u64, (self.0 >> 64) as u64)
    }
}
