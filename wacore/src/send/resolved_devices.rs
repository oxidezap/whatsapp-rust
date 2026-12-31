//! Resolved device sets (group fan-out and DM fan-out) with their lazily
//! memoized phash.

use crate::messages::MessageUtils;
use std::sync::OnceLock;
use wacore_binary::CompactString;
use wacore_binary::jid::Jid;

/// The full resolved device set of a group, bundled with a memo of the
/// `phash` derived from it.
///
/// The phash is a pure function of `(devices, sending jid)`, and the holder
/// of this struct is the per-group device-list memo: any topology change
/// produces a NEW memo entry (and so a new, cold instance), which means the
/// phash inherits the device memo's invalidation rules with zero extra
/// bookkeeping. The memo cell sits behind the entry's `Arc`, so every
/// per-send clone of the entry shares one warm value.
///
/// A phash is 10 bytes ("2:" + 8 base64 chars), inline in `CompactString`:
/// serving a warm send costs a pointer-free copy, no allocation.
pub struct ResolvedGroupDevices {
    /// Frozen at construction: the set never changes afterwards (a topology
    /// change produces a new memo entry, not a mutation), so the boxed slice
    /// hands back the growth capacity the fan-out build over-reserved instead
    /// of parking it for the life of the group.
    devices: Box<[Jid]>,
    /// Sparse `(wire device, frozen Signal address)` overrides for the
    /// devices whose verified encryption address differs from the wire
    /// device, sorted by the canonical device key of the wire device.
    /// Only a device normalized from the roster namespace carries one (a
    /// LID roster member verified against its phone number in a PN-mode
    /// group keeps that LID here), so session planning encrypts under the
    /// account the roster named even if the mapping is remapped before
    /// planning runs. Empty is the common case and costs one empty slice.
    /// Pairs are atomic: a wire device and its frozen address travel
    /// together and can never be misaligned by index.
    frozen_signal_addresses: Box<[(Jid, Jid)]>,
    /// `(sending jid, phash)`. The jid pins the only other input, so a
    /// change of sending identity (PN/LID mode flip, re-pair) can never be
    /// served a stale hash; it recomputes without overwriting.
    phash: OnceLock<(Jid, CompactString)>,
}

impl crate::stats::HeapSize for ResolvedGroupDevices {
    fn heap_bytes(&self) -> usize {
        self.devices.len() * size_of::<Jid>()
            + self.devices.iter().map(|j| j.heap_bytes()).sum::<usize>()
            + self.frozen_signal_addresses.len() * size_of::<(Jid, Jid)>()
            + self
                .frozen_signal_addresses
                .iter()
                .map(|(wire, signal)| wire.heap_bytes() + signal.heap_bytes())
                .sum::<usize>()
            + self
                .phash
                .get()
                .map_or(0, |(jid, p)| jid.heap_bytes() + p.heap_bytes())
    }
}

impl ResolvedGroupDevices {
    pub fn new(devices: Vec<Jid>) -> Self {
        Self {
            devices: devices.into_boxed_slice(),
            frozen_signal_addresses: Box::new([]),
            phash: OnceLock::new(),
        }
    }

    /// As [`Self::new`], carrying frozen Signal addresses for the wire
    /// devices that have one. `devices` is sorted and deduplicated under
    /// the canonical device key, and `frozen` is normalized to match: the
    /// pairs are sorted by the same key, deduplicated by wire device, and
    /// pruned to pairs whose wire device survived in `devices` and whose
    /// frozen address differs from it. A pair names its wire device, so
    /// there is no parallel slice to misalign; a pair for an absent wire
    /// device is simply never consulted.
    pub fn with_frozen_signal_addresses(devices: Vec<Jid>, mut frozen: Vec<(Jid, Jid)>) -> Self {
        let mut devices = devices;
        crate::types::jid::sort_dedup_by_device(&mut devices);
        frozen.sort_unstable_by(|a, b| {
            crate::types::jid::device_order_key(&a.0)
                .cmp(&crate::types::jid::device_order_key(&b.0))
        });
        frozen.dedup_by(|a, b| {
            crate::types::jid::device_order_key(&a.0) == crate::types::jid::device_order_key(&b.0)
        });
        frozen.retain(|(wire, signal)| {
            signal != wire && {
                let key = crate::types::jid::device_order_key(wire);
                devices
                    .binary_search_by(|probe| crate::types::jid::device_order_key(probe).cmp(&key))
                    .is_ok()
            }
        });
        Self {
            devices: devices.into_boxed_slice(),
            frozen_signal_addresses: frozen.into_boxed_slice(),
            phash: OnceLock::new(),
        }
    }

    pub fn devices(&self) -> &[Jid] {
        &self.devices
    }

    /// The sparse `(wire device, frozen Signal address)` overrides, sorted
    /// by the canonical device key of the wire device. Empty when no device
    /// carries a verified address different from its wire form.
    pub fn frozen_signal_addresses(&self) -> &[(Jid, Jid)] {
        &self.frozen_signal_addresses
    }

    /// The frozen Signal address for `device`, when the resolved set froze
    /// one for it. Devices without an entry keep the caller's per-device
    /// mapping lookup; an absent entry never discards another device's.
    pub fn frozen_signal_for(&self, device: &Jid) -> Option<&Jid> {
        frozen_signal_for_pairs(&self.frozen_signal_addresses, device)
    }

    /// The group phash for a send from `own_sending_jid`: memo hit is an
    /// inline copy; first use (or a different sender identity) computes it
    /// over the hosted-filtered device set plus the sending device.
    pub fn phash(&self, own_sending_jid: &Jid) -> Option<CompactString> {
        if let Some((jid, hash)) = self.phash.get() {
            if jid == own_sending_jid {
                return Some(hash.clone());
            }
            return Self::compute(&self.devices, own_sending_jid);
        }
        let hash = Self::compute(&self.devices, own_sending_jid)?;
        // Benign race: whichever first wins the cell. Every caller returns
        // the value computed for its OWN jid; a racer with a different jid
        // that loses the set is served by the bypass branch above afterwards.
        let _ = self.phash.set((own_sending_jid.clone(), hash.clone()));
        Some(hash)
    }

    fn compute(devices: &[Jid], own_sending_jid: &Jid) -> Option<CompactString> {
        let set = super::group::build_group_phash_set(devices, own_sending_jid);
        match MessageUtils::participant_list_hash(&set) {
            Ok(phash) => Some(phash),
            Err(e) => {
                log::warn!("Failed to compute group phash: {e:?}");
                None
            }
        }
    }
}

/// Look up `device` in a sparse frozen-address slice sorted by the
/// canonical device key of each pair's wire device, as
/// [`ResolvedGroupDevices::with_frozen_signal_addresses`] stores them.
pub(crate) fn frozen_signal_for_pairs<'a>(
    pairs: &'a [(Jid, Jid)],
    device: &Jid,
) -> Option<&'a Jid> {
    let key = crate::types::jid::device_order_key(device);
    pairs
        .binary_search_by(|(wire, _)| crate::types::jid::device_order_key(wire).cmp(&key))
        .ok()
        .map(|index| &pairs[index].1)
}

/// The resolved DM fan-out: the recipient's devices plus our own companion
/// devices, already partitioned for encryption, bundled with a memo of the
/// `phash` derived from them.
///
/// Unlike [`ResolvedGroupDevices`] the phash needs no key: the sending
/// identity is the only other input to both the partition and the hash, and
/// the per-recipient memo entry that owns this struct pins it (a re-pair or a
/// newly known own LID produces a new entry, and so a new cold instance). The
/// stored set is already sender-excluded, so the hash is a pure function of
/// the stored devices.
pub struct ResolvedDmDevices {
    partitioned: super::dm::PartitionedDmDevices,
    phash: OnceLock<CompactString>,
    /// Resolved once per memo entry, like the phash, and under the same
    /// contract: a PN→LID mapping learned for any member of this fan-out
    /// bumps the topology generation the entry is stamped with, so the entry
    /// (and this cell with it) is rebuilt rather than served stale.
    signal: OnceLock<DmSignalAddressing>,
}

/// The Signal addresses of one DM fan-out.
///
/// A device is encrypted to under its LID whenever the mapping is known (WA
/// Web's `SignalAddress.toString()`), and a warm send resolved that mapping
/// three times per device on its way to the wire: once for the session
/// pre-check, once for the lock keys, once in the encrypt fan-out. Each was a
/// cache lookup plus a `Jid` clone. Resolving once and memoizing beside the
/// device set removes the repeats and the per-send sort of the lock keys.
pub struct DmSignalAddressing {
    /// Parallel to [`ResolvedDmDevices::devices`]: the address device `i`
    /// encrypts under, which is the device itself when no upgrade applies.
    encryption: Box<[Jid]>,
    /// [`Self::encryption`] sorted and deduplicated in lock order, the one
    /// order every session-lock acquisition must use.
    lock_keys: Box<[Jid]>,
    /// Account-to-alias bindings companion lock keys were expanded with.
    /// Empty unless built through [`Self::with_lock_anchors`].
    anchors: Box<[(Jid, Option<Jid>)]>,
    /// Caller-supplied mapping generation the lock keys and anchors were
    /// expanded under. `u64::MAX` (odd) marks "never reusable": consumers
    /// that fast-path on an unchanged even generation fall back to live
    /// expansion instead.
    lock_generation: u64,
    /// Caller-supplied published pairing revision (own PN/LID identity) at
    /// expansion time. Identity changes do not advance the mapping
    /// generation, so anchor reuse must validate this too.
    /// `u64::MAX` marks "never reusable", as with `lock_generation`.
    pairing_revision: u64,
}

impl DmSignalAddressing {
    /// `encryption` must be parallel to the device set this is memoized on;
    /// [`ResolvedDmDevices::signal_addressing_or_init`] refuses any other
    /// length, and a consumer treats one as "not memoized".
    pub fn new(encryption: Vec<Jid>, lock_keys: Vec<Jid>) -> Self {
        Self {
            encryption: encryption.into_boxed_slice(),
            lock_keys: lock_keys.into_boxed_slice(),
            anchors: Box::new([]),
            lock_generation: u64::MAX,
            pairing_revision: u64::MAX,
        }
    }

    /// Like [`Self::new`], carrying the anchor bindings, mapping
    /// generation, and pairing revision the lock expansion ran under, so a
    /// consumer can reuse them while both are unchanged.
    pub fn with_lock_anchors(
        encryption: Vec<Jid>,
        lock_keys: Vec<Jid>,
        anchors: Vec<(Jid, Option<Jid>)>,
        lock_generation: u64,
        pairing_revision: u64,
    ) -> Self {
        Self {
            encryption: encryption.into_boxed_slice(),
            lock_keys: lock_keys.into_boxed_slice(),
            anchors: anchors.into_boxed_slice(),
            lock_generation,
            pairing_revision,
        }
    }

    pub fn encryption(&self) -> &[Jid] {
        &self.encryption
    }

    pub fn lock_keys(&self) -> &[Jid] {
        &self.lock_keys
    }

    /// Account-to-alias bindings the lock keys were expanded with.
    pub fn anchors(&self) -> &[(Jid, Option<Jid>)] {
        &self.anchors
    }

    /// Mapping generation the lock keys and anchors were expanded under.
    pub fn lock_generation(&self) -> u64 {
        self.lock_generation
    }

    /// Published pairing revision at expansion time.
    pub fn pairing_revision(&self) -> u64 {
        self.pairing_revision
    }
}

impl crate::stats::HeapSize for DmSignalAddressing {
    fn heap_bytes(&self) -> usize {
        (self.encryption.len() + self.lock_keys.len()) * size_of::<Jid>()
            + self.anchors.len() * size_of::<(Jid, Option<Jid>)>()
            + self
                .encryption
                .iter()
                .chain(self.lock_keys.iter())
                .map(|j| j.heap_bytes())
                .sum::<usize>()
            + self
                .anchors
                .iter()
                .map(|(account, alias)| {
                    account.heap_bytes() + alias.as_ref().map_or(0, |a| a.heap_bytes())
                })
                .sum::<usize>()
    }
}

impl crate::stats::HeapSize for ResolvedDmDevices {
    fn heap_bytes(&self) -> usize {
        self.partitioned.heap_bytes()
            + self.phash.get().map_or(0, |p| p.heap_bytes())
            + self.signal.get().map_or(0, |s| s.heap_bytes())
    }
}

impl ResolvedDmDevices {
    /// Partition `all_devices` into recipient devices and own companions,
    /// dropping the sending device itself. `all_devices` must already be the
    /// deduplicated fan-out set (including hosted devices for 1:1 coexistence).
    pub fn new(all_devices: Vec<Jid>, own_jid: &Jid, own_lid: Option<&Jid>) -> Self {
        Self {
            partitioned: super::dm::partition_dm_devices(all_devices, own_jid, own_lid),
            phash: OnceLock::new(),
            signal: OnceLock::new(),
        }
    }

    /// The memoized Signal addressing, if a send has resolved it.
    pub fn signal_addressing(&self) -> Option<&DmSignalAddressing> {
        self.signal.get()
    }

    /// Memoize `addressing`, or return what an earlier send memoized. The
    /// caller resolved it from this same immutable device set, so whichever
    /// racer wins the cell holds the same answer.
    ///
    /// Refused, and handed back, when `addressing` does not carry one address
    /// per device: such a list cannot be indexed by device, and a memo entry
    /// lives across sends, so a malformed one must never be installed. The
    /// caller may still use the returned value for its own send.
    pub fn signal_addressing_or_init(
        &self,
        addressing: DmSignalAddressing,
    ) -> Result<&DmSignalAddressing, DmSignalAddressing> {
        if addressing.encryption().len() != self.devices().len() {
            return Err(addressing);
        }
        Ok(self.signal.get_or_init(|| addressing))
    }

    /// Every device the stanza encrypts for, in partition order.
    pub fn devices(&self) -> &[Jid] {
        self.partitioned.valid_devices()
    }

    /// The recipient partition, preceding own companions in [`Self::devices`].
    pub fn recipient_devices(&self) -> &[Jid] {
        self.partitioned.recipient_devices()
    }

    /// Our PN/LID companions, excluding the sending device itself.
    pub fn own_other_devices(&self) -> &[Jid] {
        self.partitioned.own_other_devices()
    }

    /// The DM phash over the sent device set: a memo hit is an inline copy.
    pub fn phash(&self) -> Option<CompactString> {
        if let Some(hash) = self.phash.get() {
            return Some(hash.clone());
        }
        let hash = match MessageUtils::participant_list_hash(self.devices()) {
            Ok(phash) => phash,
            Err(e) => {
                log::warn!("Failed to compute DM phash: {e:?}");
                return None;
            }
        };
        // Benign race: both racers computed the same value from the same
        // immutable set, so whichever wins the cell is the right one.
        let _ = self.phash.set(hash.clone());
        Some(hash)
    }
}

impl std::fmt::Debug for ResolvedDmDevices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedDmDevices")
            .field("devices", &self.devices().len())
            .field("recipients", &self.recipient_devices().len())
            .field("phash_warm", &self.phash.get().is_some())
            .finish()
    }
}

impl std::fmt::Debug for ResolvedGroupDevices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedGroupDevices")
            .field("devices", &self.devices.len())
            .field(
                "frozen_signal_addresses",
                &self.frozen_signal_addresses.len(),
            )
            .field("phash_warm", &self.phash.get().is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jid(user: &str, device: u16) -> Jid {
        let mut j = Jid::lid(user);
        j.device = device;
        j
    }

    /// A plain addressing carries no reusable lock expansion: empty anchors
    /// and the odd `u64::MAX` generation that fast-path consumers refuse.
    /// The anchored constructor round-trips both.
    #[test]
    fn addressing_lock_expansion_defaults_to_unreusable() {
        let plain = DmSignalAddressing::new(vec![jid("100000000000001", 0)], vec![]);
        assert!(plain.anchors().is_empty());
        assert_eq!(plain.lock_generation(), u64::MAX);
        assert!(!plain.lock_generation().is_multiple_of(2));
        assert_eq!(plain.pairing_revision(), u64::MAX);

        let account = jid("100000000000001", 0);
        let alias = jid("5511888880000", 0);
        let anchored = DmSignalAddressing::with_lock_anchors(
            vec![jid("100000000000001", 2)],
            vec![account.clone(), jid("100000000000001", 2)],
            vec![(account.clone(), Some(alias.clone()))],
            42,
            7,
        );
        assert_eq!(anchored.lock_generation(), 42);
        assert_eq!(anchored.pairing_revision(), 7);
        assert_eq!(anchored.anchors(), [(account, Some(alias))].as_slice());
        use crate::stats::HeapSize;
        assert!(anchored.heap_bytes() > plain.heap_bytes());
    }

    /// The memo must serve exactly what a direct computation produces, stay
    /// warm across calls, and bypass (without poisoning) on a different
    /// sending identity.
    #[test]
    fn phash_memo_matches_direct_compute_and_pins_sender() {
        let devices = vec![jid("100000000000001", 0), jid("100000000000002", 3)];
        let own = jid("100000000000009", 0);
        let other = jid("100000000000008", 0);

        let resolved = ResolvedGroupDevices::new(devices.clone());
        let direct = {
            let set = crate::send::group::build_group_phash_set(&devices, &own);
            MessageUtils::participant_list_hash(&set).unwrap()
        };

        let first = resolved.phash(&own).expect("phash");
        assert_eq!(first.as_str(), direct);
        assert!(resolved.phash.get().is_some(), "memo warmed on first use");
        assert_eq!(resolved.phash(&own).expect("hit"), first);

        // Different sender: correct value, memo not overwritten.
        let other_direct = {
            let set = crate::send::group::build_group_phash_set(&devices, &other);
            MessageUtils::participant_list_hash(&set).unwrap()
        };
        assert_eq!(
            resolved.phash(&other).expect("bypass").as_str(),
            other_direct
        );
        assert_eq!(
            resolved.phash.get().expect("still pinned").0,
            own,
            "memo stays pinned to the first sender"
        );
        assert_ne!(
            first.as_str(),
            other_direct,
            "senders must differ for this test"
        );
    }

    fn pn(user: &str, device: u16) -> Jid {
        let mut j = Jid::pn(user);
        j.device = device;
        j
    }

    /// Frozen pairs are atomic and sparse: the constructor sorts devices
    /// canonically, deduplicates and prunes pairs to surviving wire devices
    /// with a different frozen address, and the phash stays a function of
    /// the wire devices alone.
    #[test]
    fn frozen_pairs_are_pruned_sorted_and_keep_phash_on_wire_devices() {
        let wire = pn("15550000001", 0);
        let plain = jid("100000000000007", 2);
        let frozen_lid = jid("100000000000001", 0);
        let absent = pn("15550000099", 0);
        let own = pn("15550000009", 0);

        let resolved = ResolvedGroupDevices::with_frozen_signal_addresses(
            vec![wire.clone(), plain.clone(), wire.clone()],
            vec![
                (wire.clone(), frozen_lid.clone()),
                (wire.clone(), frozen_lid.clone()),
                (absent.clone(), jid("100000000000099", 0)),
                (plain.clone(), plain.clone()),
            ],
        );

        assert_eq!(
            resolved.devices(),
            [plain.clone(), wire.clone()].as_slice(),
            "devices sort and deduplicate by the canonical device key"
        );
        assert_eq!(
            resolved.frozen_signal_addresses(),
            [(wire.clone(), frozen_lid.clone())].as_slice(),
            "only the surviving differing pair is retained"
        );
        assert_eq!(resolved.frozen_signal_for(&wire), Some(&frozen_lid));
        assert_eq!(resolved.frozen_signal_for(&plain), None);
        assert_eq!(resolved.frozen_signal_for(&absent), None);

        let without_frozen = ResolvedGroupDevices::new(vec![plain.clone(), wire.clone()]);
        assert_eq!(
            resolved.phash(&own).expect("phash").as_str(),
            without_frozen.phash(&own).expect("phash").as_str(),
            "a frozen Signal address must not change the wire phash"
        );
    }
}
