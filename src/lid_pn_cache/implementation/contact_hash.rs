use super::{
    CachedMapping, LearningSource, LidPnCache, LidPnEntry, LidPnMutationGuard, MappingWrite,
};
use portable_atomic::AtomicU64;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use wacore::store::cache::CacheResult;
use wacore::store::traits::LidPnMappingEntry;
mod device_recovery;
#[cfg(test)]
mod notification_tests;
mod owner;
mod phone_witness;
mod publication;
pub(super) use phone_witness::PhoneWitnesses;
use phone_witness::{LivePhoneObservation, PhoneWitness};

#[inline]
pub(super) fn pack_contact_hash(hash: [u8; 3]) -> u32 {
    u32::from_be_bytes([0, hash[0], hash[1], hash[2]])
}

#[inline]
pub(super) fn contact_hash_key(user: &str) -> u32 {
    pack_contact_hash(wacore::crypto::contact_notification_hash(user))
}

#[derive(Clone)]
struct ContactHashBinding {
    lid: Arc<str>,
    alias: ContactAlias,
}

#[derive(Clone)]
enum ContactAlias {
    Lid(Option<Arc<PhoneWitness>>),
    Phone(Arc<PhoneWitness>),
}

impl ContactHashBinding {
    fn phone_witness(&self) -> Option<&Arc<PhoneWitness>> {
        match &self.alias {
            ContactAlias::Lid(_) => None,
            ContactAlias::Phone(witness) => Some(witness),
        }
    }

    fn phone(&self) -> Option<&str> {
        self.phone_witness().map(|witness| witness.phone.as_ref())
    }

    fn same_alias(&self, other: &Self) -> bool {
        self.phone() == other.phone() && (self.phone_witness().is_some() || self.lid == other.lid)
    }

    fn same_observation(&self, other: &Self) -> bool {
        self.lid == other.lid
            && match (&self.alias, &other.alias) {
                (ContactAlias::Phone(this), ContactAlias::Phone(other))
                | (ContactAlias::Lid(Some(this)), ContactAlias::Lid(Some(other))) => {
                    Arc::ptr_eq(this, other)
                }
                (ContactAlias::Lid(Some(this)), ContactAlias::Lid(None)) => this.is_current(),
                (ContactAlias::Lid(None), ContactAlias::Lid(None)) => true,
                _ => false,
            }
    }

    fn identifier_bytes(&self) -> usize {
        self.lid.len() + self.phone().map_or(0, str::len)
    }
}

#[derive(Clone)]
pub(super) enum ContactHashEntry {
    Device(DeviceRoute),
    Picture(Arc<ContactHashDetails>),
}

#[derive(Clone)]
pub(super) enum DeviceRoute {
    Lid(Arc<str>),
    Phone(Arc<CachedMapping>),
    Retired(Arc<CachedMapping>, i64),
}

impl DeviceRoute {
    fn lid(&self) -> &Arc<str> {
        match self {
            Self::Lid(lid) => lid,
            Self::Phone(mapping) | Self::Retired(mapping, _) => &mapping.lid,
        }
    }

    fn names_phone(&self, phone: &str) -> bool {
        matches!(self, Self::Phone(mapping) | Self::Retired(mapping, _) if mapping.phone_number.as_ref() == phone)
    }

    fn heap_bytes(&self) -> usize {
        use wacore::stats::HeapSize;
        match self {
            Self::Lid(lid) => lid.len(),
            Self::Phone(mapping) | Self::Retired(mapping, _) => mapping.heap_bytes(),
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct ContactHashDetails {
    device: Option<DeviceRoute>,
    first: Option<ContactHashBinding>,
    others: Option<Arc<Vec<ContactHashBinding>>>,
    checked: Option<((u64, u64), Arc<str>)>,
}

impl ContactHashEntry {
    fn into_details(self) -> ContactHashDetails {
        match self {
            Self::Device(route) => ContactHashDetails {
                device: Some(route),
                ..Default::default()
            },
            Self::Picture(details) => Arc::unwrap_or_clone(details),
        }
    }

    fn device(&self) -> Option<&DeviceRoute> {
        match self {
            Self::Device(route) => Some(route),
            Self::Picture(details) => details.device.as_ref(),
        }
    }
}

impl ContactHashDetails {
    fn add(&mut self, binding: ContactHashBinding) {
        if let Some(first) = &mut self.first {
            if first.same_alias(&binding) {
                if !first.same_observation(&binding) {
                    *first = binding;
                    self.checked = None;
                }
                return;
            }
        } else {
            self.first = Some(binding);
            self.checked = None;
            return;
        }
        let others = Arc::make_mut(self.others.get_or_insert_with(Arc::default));
        if let Some(existing) = others.iter_mut().find(|entry| entry.same_alias(&binding)) {
            if !existing.same_observation(&binding) {
                *existing = binding;
                self.checked = None;
            }
        } else {
            self.checked = None;
            others.push(binding);
        }
    }

    fn remove_phone(&mut self, lid: &str, phone: &str) {
        // The device notification still needs to refresh this LID when its
        // former phone appears on the wire.
        self.remove_bindings(|binding| {
            binding.lid.as_ref() == lid && binding.phone() == Some(phone)
        });
    }

    fn remove_picture_phone(&mut self, phone: &str) {
        self.remove_bindings(|binding| binding.phone() == Some(phone));
    }

    fn remove_bindings(&mut self, retired: impl Fn(&ContactHashBinding) -> bool) {
        if let Some(others) = &mut self.others {
            Arc::make_mut(others).retain(|binding| !retired(binding));
        }
        if self.first.as_ref().is_some_and(&retired) {
            self.first = self
                .others
                .as_mut()
                .and_then(|others| Arc::make_mut(others).pop());
        }
        if self.others.as_ref().is_some_and(|others| others.is_empty()) {
            self.others = None;
        }
        self.checked = None;
    }

    fn unique_binding(&self) -> Result<Option<&ContactHashBinding>, ()> {
        let mut live = self
            .first
            .iter()
            .chain(self.others.iter().flat_map(|others| others.iter()))
            .filter(|binding| {
                binding
                    .phone_witness()
                    .is_none_or(|witness| witness.is_current())
            });
        let Some(first) = live.next() else {
            return Ok(None);
        };
        let mut candidate = first;
        for binding in live {
            if binding.lid != first.lid {
                return Err(());
            }
            if binding.phone_witness().is_some() {
                candidate = binding;
            }
        }
        Ok(Some(candidate))
    }

    fn picture_match(&self, generations: impl FnOnce() -> (u64, u64)) -> PictureHashMatch {
        if let Some((checked_at, lid)) = &self.checked
            && *checked_at == generations()
        {
            return PictureHashMatch::Verified(Arc::clone(lid));
        }
        match self.unique_binding() {
            Ok(Some(binding)) => PictureHashMatch::Candidate(PictureHashCandidate {
                lid: Arc::clone(&binding.lid),
                phone: binding.phone_witness().cloned(),
                has_lid: self
                    .first
                    .iter()
                    .chain(self.others.iter().flat_map(|others| others.iter()))
                    .any(|entry| entry.phone_witness().is_none()),
            }),
            Ok(None) => PictureHashMatch::Missing,
            Err(()) => PictureHashMatch::Ambiguous,
        }
    }

    fn heap_bytes(&self, include_identifiers: bool) -> usize {
        let others = size_of::<Self>()
            + self.others.as_ref().map_or(0, |others| {
                size_of::<Vec<ContactHashBinding>>()
                    + others.capacity() * size_of::<ContactHashBinding>()
            });
        if include_identifiers {
            let bindings = self
                .first
                .iter()
                .chain(self.others.iter().flat_map(|other| other.iter()));
            others
                + self.device.as_ref().map_or(0, DeviceRoute::heap_bytes)
                + bindings
                    .map(ContactHashBinding::identifier_bytes)
                    .sum::<usize>()
        } else {
            others
        }
    }
}

pub(crate) enum PictureHashMatch {
    Missing,
    Candidate(PictureHashCandidate),
    Verified(Arc<str>),
    Ambiguous,
}

pub(crate) enum PicturePhoneOwner {
    Durable,
    Cached {
        lid: Arc<str>,
        observed_at: i64,
        source: LearningSource,
    },
    Contradicted(Arc<str>),
    Unsettled,
}

pub(crate) struct PictureHashCandidate {
    pub(crate) lid: Arc<str>,
    phone: Option<Arc<PhoneWitness>>,
    pub(crate) has_lid: bool,
}

impl PictureHashCandidate {
    pub(crate) fn phone(&self) -> Option<&str> {
        self.phone.as_ref().map(|witness| witness.phone.as_ref())
    }
}

#[derive(Default)]
pub(super) struct PictureMappingState {
    generation: AtomicU64,
    settled: event_listener::Event,
    pub(super) witnesses: PhoneWitnesses,
}

pub(crate) struct DurableMappingWrite<'a>(
    Arc<PictureMappingState>,
    std::marker::PhantomData<&'a ()>,
);

impl Drop for DurableMappingWrite<'_> {
    fn drop(&mut self) {
        self.0.generation.fetch_add(1, Ordering::AcqRel);
        self.0.settled.notify(usize::MAX);
    }
}

impl CachedMapping {
    pub(super) fn picture_correction_time(&self) -> Option<i64> {
        self.live_phone_observation()
            .map(|observation| observation.at)
    }

    fn live_phone_observation(&self) -> Option<LivePhoneObservation> {
        // A peer message or historical observation can seed an empty cache.
        // Only sources that can correct a current pair can displace storage.
        (self.flags.load(Ordering::Acquire)
            & (super::FLAG_LIVE_PHONE_OBSERVATION | super::FLAG_RETIRED_PHONE_OBSERVATION)
            == super::FLAG_LIVE_PHONE_OBSERVATION
            && crate::lid_pn_cache::is_live_phone_authority(self.learning_source))
        .then_some(LivePhoneObservation {
            at: self.created_at,
            source: self.learning_source,
        })
    }
}

impl LidPnCache {
    /// Add or update a mapping: LID direction always, PN direction only
    /// for newer-or-equal `created_at` (WA Web behavior), under the guard.
    #[cfg(any(test, feature = "bench-harness", feature = "test-support"))]
    pub async fn add(&self, entry: &LidPnEntry) {
        let guard = self.lock_mutation().await;
        self.add_guarded(entry, &guard).await;
    }

    pub(crate) async fn add_guarded(&self, entry: &LidPnEntry, guard: &LidPnMutationGuard<'_>) {
        self.add_guarded_impl(entry, guard, MappingWrite::Live)
            .await;
    }

    pub(crate) async fn restore_guarded(&self, entry: &LidPnEntry, guard: &LidPnMutationGuard<'_>) {
        self.add_guarded_impl(entry, guard, MappingWrite::RestoreOwner)
            .await;
    }

    pub(crate) async fn restore_observation_guarded(
        &self,
        entry: &LidPnEntry,
        guard: &LidPnMutationGuard<'_>,
    ) {
        self.add_guarded_impl(entry, guard, MappingWrite::RestoreObservation)
            .await;
    }

    pub(crate) async fn restore_reverse_guarded(
        &self,
        entry: &LidPnEntry,
        guard: &LidPnMutationGuard<'_>,
    ) {
        self.add_guarded_impl(entry, guard, MappingWrite::RestoreReverse)
            .await;
    }

    pub(crate) async fn rewarm_guarded(&self, entry: &LidPnEntry, guard: &LidPnMutationGuard<'_>) {
        self.add_guarded_impl(entry, guard, MappingWrite::Replay)
            .await;
    }

    pub(super) fn take_startup_writes(&self) -> Option<super::StartupWrites> {
        self.startup_and_generation.fetch_or(1, Ordering::AcqRel);
        let mut slot = self
            .mapping_aux
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let aux = slot.as_mut()?;
        let startup = aux.startup.take();
        if aux.picture.is_none() && aux.unresolved_device_phones.is_none() {
            *slot = None;
        }
        startup.map(|writes| *writes)
    }

    pub(super) fn track_startup_write(&self, record: impl FnOnce(&mut super::StartupWrites)) {
        let mut slot = self
            .mapping_aux
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // A writer can reach the lock after warm-up released its provenance.
        if !self.startup_finished() {
            record(slot.get_or_insert_default().startup.get_or_insert_default());
        }
    }

    pub(super) fn picture_state_if_initialized(&self) -> Option<Arc<PictureMappingState>> {
        self.mapping_aux
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .and_then(|aux| aux.picture.clone())
    }

    fn picture_state(&self) -> Arc<PictureMappingState> {
        Arc::clone(
            self.mapping_aux
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get_or_insert_default()
                .picture
                .get_or_insert_with(Arc::default),
        )
    }

    pub(super) fn notify_mapping_visible(&self) {
        if let Some(state) = self.picture_state_if_initialized() {
            state.settled.notify(usize::MAX);
        }
    }

    pub(crate) fn retained_phone_conflicts(&self, lid: &str, phone: &str) -> bool {
        !self.has_custom_store()
            && self
                .picture_state_if_initialized()
                .is_some_and(|state| state.witnesses.supersedes(lid, phone, i64::MIN))
    }

    pub(crate) async fn reciprocal_retained_mapping(&self, lid: &str) -> Option<LidPnEntry> {
        let phone = self.picture_state_if_initialized()?.witnesses.phone(lid)?;
        let forward = self.pn_to_entry.get(phone.as_ref()).await?;
        (forward.lid.as_ref() == lid).then(|| forward.to_entry())
    }

    fn cached_correction_time(&self, entry: &CachedMapping) -> Option<i64> {
        entry.picture_correction_time().or_else(|| {
            self.picture_state_if_initialized()?
                .witnesses
                .correction_time_for(&entry.lid, &entry.phone_number)
        })
    }

    pub(crate) async fn contact_mapping_conflicts(
        &self,
        lid: &str,
        phone: &str,
    ) -> CacheResult<bool> {
        let (by_lid, by_phone) = futures::try_join!(
            self.lid_to_entry.get_checked(lid),
            self.pn_to_entry.get_checked(phone),
        )?;
        Ok(
            by_lid.is_some_and(|entry| entry.phone_number.as_ref() != phone)
                || by_phone.is_some_and(|entry| {
                    entry.lid.as_ref() != lid && !entry.is_retired_phone_observation()
                })
                || self.retained_phone_conflicts(lid, phone)
                || self.retained_phone_owner_conflicts(lid, phone),
        )
    }

    /// Keep a phone observation alive with its hash entry, independently of
    /// eviction of either mapping direction.
    pub(crate) async fn revalidate_picture_phone_hint(
        &self,
        hint: &PictureHashCandidate,
        phone: &str,
    ) -> CacheResult<bool> {
        let lid = hint.lid.as_ref();
        let forward = self.pn_to_entry.get_checked(phone).await?;
        let reverse = self.lid_to_entry.get_checked(lid).await?;
        Ok(match (forward.as_deref(), reverse.as_deref()) {
            (Some(entry), _) if entry.is_retired_phone_observation() => false,
            (Some(other), _) if other.lid.as_ref() != lid => false,
            (_, Some(other)) if other.phone_number.as_ref() != phone => false,
            (Some(_), Some(_)) => true,
            _ => {
                !self.has_custom_store()
                    && hint
                        .phone
                        .as_ref()
                        .is_some_and(|witness| witness.is_current())
            }
        })
    }

    pub(super) fn mutation_guard<'a>(
        &'a self,
        guard: async_lock::MutexGuard<'a, ()>,
    ) -> LidPnMutationGuard<'a> {
        LidPnMutationGuard::new(guard, &self.startup_and_generation, self)
    }

    pub(crate) fn begin_durable_mapping_write<'a>(
        &'a self,
        _admission: &'a LidPnMutationGuard<'_>,
    ) -> DurableMappingWrite<'a> {
        let fence = self.picture_state();
        fence.generation.fetch_add(1, Ordering::AcqRel);
        DurableMappingWrite(fence, std::marker::PhantomData)
    }

    pub(crate) fn durable_mapping_generation(&self) -> u64 {
        self.picture_state_if_initialized()
            .map_or(0, |state| state.generation.load(Ordering::Acquire))
    }

    pub(crate) async fn await_picture_mapping_snapshot(&self) -> (u64, u64) {
        // The mapping lock also covers registry operations. Cold hash reads
        // only need to join publications that can change their durable view.
        loop {
            let durable = self.durable_mapping_generation();
            let resident = self.mutation_generation();
            if (durable | resident) & 1 == 0 {
                return (resident, durable);
            }
            let state = self.picture_state();
            let listener = state.settled.listen();
            if self.durable_mapping_generation() == durable
                && self.mutation_generation() == resident
            {
                listener.await;
            }
        }
    }

    pub(super) async fn contact_hash_stats(&self) -> wacore::stats::CollectionStats {
        let include_identifiers = !self.is_unbounded_local();
        let mut stats = self
            .contact_hash_to_lid
            .memory_stats(|_, entry| match entry {
                ContactHashEntry::Device(route) if include_identifiers => route.heap_bytes(),
                ContactHashEntry::Device(_) => 0,
                ContactHashEntry::Picture(details) => details.heap_bytes(include_identifiers),
            })
            .await;
        let picture = self.picture_state_if_initialized();
        let unresolved = self.unresolved_device_phones();
        if picture.is_some() || unresolved.is_some() {
            stats.bytes += size_of::<super::MappingAux>() as u64;
        }
        if let Some(state) = picture {
            stats.bytes += (size_of::<PictureMappingState>() + state.witnesses.heap_bytes()) as u64;
        }
        if let Some(phones) = unresolved {
            let pending = phones.memory_stats(|_, phone| phone.len()).await;
            stats.entries += pending.entries;
            stats.bytes += pending.bytes + size_of::<super::Cache<u32, Arc<str>>>() as u64;
        }
        stats
    }

    pub(super) async fn publish_contact_hash(
        &self,
        entry: &Arc<CachedMapping>,
        is_lid: bool,
        picture_alias: bool,
    ) {
        match (is_lid, picture_alias) {
            (true, true) => self.remember_lid_hash(entry).await,
            (false, true) => self.remember_phone_hash(entry).await,
            (true, false) => {
                self.remember_device_hash(entry.lid_hash_key(), &entry.lid)
                    .await
            }
            (false, false) => self.remember_device_phone(entry).await,
        }
    }

    async fn remember_phone_hash(&self, entry: &Arc<CachedMapping>) {
        self.remember_binding(
            entry.phone_hash_key(),
            DeviceRoute::Phone(Arc::clone(entry)),
            Some((&entry.phone_number, entry.live_phone_observation())),
        )
        .await;
    }

    #[cfg(test)]
    async fn remember_contact_hash(
        &self,
        key: u32,
        lid: &Arc<str>,
        phone: Option<(&Arc<str>, Option<i64>)>,
    ) {
        let phone = phone.map(|(phone, at)| {
            (
                phone,
                at.map(|at| LivePhoneObservation {
                    at,
                    source: LearningSource::Usync,
                }),
            )
        });
        self.remember_binding(key, DeviceRoute::Lid(Arc::clone(lid)), phone)
            .await;
    }

    async fn remember_binding(
        &self,
        key: u32,
        route: DeviceRoute,
        phone: Option<(&Arc<str>, Option<LivePhoneObservation>)>,
    ) {
        let lid = route.lid();
        let mut entry = self.contact_hash_details(key).await;
        let alias = match phone {
            Some((phone, observation)) => {
                let state = self.picture_state();
                match state.witnesses.observe(lid, phone, observation) {
                    Some(witness) => {
                        if let Some(observation) = observation {
                            state.witnesses.confirm_forward(&witness, observation);
                        }
                        ContactAlias::Phone(witness)
                    }
                    None => {
                        entry.remove_picture_phone(phone);
                        entry.device = Some(route);
                        self.store_picture_details(key, entry).await;
                        return;
                    }
                }
            }
            None => ContactAlias::Lid(None),
        };
        entry.add(ContactHashBinding {
            lid: Arc::clone(lid),
            alias,
        });
        entry.device = Some(route);
        self.store_picture_details(key, entry).await;
    }

    async fn remember_lid_hash(&self, mapping: &CachedMapping) {
        let key = mapping.lid_hash_key();
        let mut entry = self.contact_hash_details(key).await;
        let witness = mapping.live_phone_observation().and_then(|observation| {
            self.picture_state().witnesses.observe(
                &mapping.lid,
                &mapping.phone_number,
                Some(observation),
            )
        });
        entry.add(ContactHashBinding {
            lid: Arc::clone(&mapping.lid),
            alias: ContactAlias::Lid(witness),
        });
        entry.device = Some(DeviceRoute::Lid(Arc::clone(&mapping.lid)));
        self.store_picture_details(key, entry).await;
    }

    async fn contact_hash_details(&self, key: u32) -> ContactHashDetails {
        self.contact_hash_to_lid
            .get(&key)
            .await
            .map(ContactHashEntry::into_details)
            .unwrap_or_default()
    }

    async fn store_picture_details(&self, key: u32, details: ContactHashDetails) {
        self.contact_hash_to_lid
            .insert(key, ContactHashEntry::Picture(Arc::new(details)))
            .await;
    }

    pub(super) async fn retire_contact_phone_hash(
        &self,
        current: &CachedMapping,
        previous_lid: Option<&CachedMapping>,
    ) {
        let previous_phone = previous_lid.map(|entry| entry.phone_number.as_ref());
        if let Some(previous_phone) =
            previous_phone.filter(|phone| *phone != current.phone_number.as_ref())
        {
            self.retire_forward_confirmation(current, previous_phone)
                .await;
        }
        if let Some(previous) = self.picture_state_if_initialized().and_then(|state| {
            state.witnesses.retire_different(
                &current.lid,
                &current.phone_number,
                current.created_at,
            )
        }) {
            if Some(previous.as_ref()) != previous_phone {
                self.retire_forward_confirmation(current, &previous).await;
            }
            let key = contact_hash_key(&previous);
            if let Some(ContactHashEntry::Picture(entry)) = self.contact_hash_to_lid.get(&key).await
            {
                let mut entry = Arc::unwrap_or_clone(entry);
                entry.remove_phone(&current.lid, &previous);
                self.store_picture_details(key, entry).await;
            }
        }
    }

    pub(crate) async fn lid_for_contact_hash(&self, hash: [u8; 3]) -> Option<Arc<str>> {
        self.contact_hash_to_lid
            .get(&pack_contact_hash(hash))
            .await
            .and_then(|entry| entry.device().map(|route| Arc::clone(route.lid())))
    }

    #[cfg(test)]
    pub(crate) async fn evict_contact_hash_for_tests(&self, user: &str) {
        let _guard = self.lock_mutation().await;
        self.contact_hash_to_lid
            .invalidate(&contact_hash_key(user))
            .await;
    }

    pub(crate) async fn picture_hash_match(&self, hash: [u8; 3]) -> PictureHashMatch {
        self.contact_hash_to_lid
            .get(&pack_contact_hash(hash))
            .await
            .map_or(PictureHashMatch::Missing, |entry| match entry {
                ContactHashEntry::Device(_) => PictureHashMatch::Missing,
                ContactHashEntry::Picture(details) => details.picture_match(|| {
                    (
                        self.mutation_generation(),
                        self.durable_mapping_generation(),
                    )
                }),
            })
    }

    pub(crate) async fn picture_lid_hash_match(
        &self,
        hash: [u8; 3],
        rejected_phones: &[String],
    ) -> Option<Arc<str>> {
        let ContactHashEntry::Picture(details) = self
            .contact_hash_to_lid
            .get(&pack_contact_hash(hash))
            .await?
        else {
            return None;
        };
        let mut eligible = details
            .first
            .iter()
            .chain(details.others.iter().flat_map(|bindings| bindings.iter()))
            .filter(|binding| {
                binding.phone_witness().is_none_or(|witness| {
                    witness.is_current()
                        && !rejected_phones
                            .iter()
                            .any(|phone| phone.as_str() == witness.phone.as_ref())
                })
            });
        let first = eligible
            .clone()
            .find(|binding| binding.phone_witness().is_none())?;
        eligible
            .all(|binding| binding.lid == first.lid)
            .then(|| Arc::clone(&first.lid))
    }

    pub(crate) async fn mark_picture_hash_checked(
        &self,
        hash: [u8; 3],
        lid: &str,
        generation: u64,
        durable_generation: u64,
    ) {
        if self.has_custom_store() {
            return;
        }
        let Some(_admission) = self.try_lock_mutation() else {
            return;
        };
        if generation != self.mutation_generation()
            || durable_generation != self.durable_mapping_generation()
        {
            return;
        }
        let key = pack_contact_hash(hash);
        let Some(mut entry) = self
            .contact_hash_to_lid
            .get(&key)
            .await
            .map(ContactHashEntry::into_details)
        else {
            return;
        };
        let generations = (generation, durable_generation);
        let owner = match entry.picture_match(|| generations) {
            PictureHashMatch::Missing => Arc::from(lid),
            PictureHashMatch::Candidate(binding) if binding.lid.as_ref() == lid => binding.lid,
            _ => return,
        };
        entry.checked = Some((generations, owner));
        self.store_picture_details(key, entry).await;
    }
}
#[cfg(test)]
mod index_tests;
