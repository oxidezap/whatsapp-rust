use super::*;

impl LidPnCache {
    pub(super) async fn remember_device_hash(&self, key: u32, lid: &Arc<str>) {
        self.remember_device_route(key, DeviceRoute::Lid(Arc::clone(lid)))
            .await;
    }

    pub(in super::super) async fn remember_hydrated_phone(&self, mapping: &Arc<CachedMapping>) {
        self.remember_device_route(
            mapping.phone_hash_key(),
            DeviceRoute::Phone(Arc::clone(mapping)),
        )
        .await;
    }

    async fn remember_device_route(&self, key: u32, route: DeviceRoute) {
        if let Some(ContactHashEntry::Picture(details)) = self.contact_hash_to_lid.get(&key).await {
            let mut details = Arc::unwrap_or_clone(details);
            details.device = Some(route);
            self.store_picture_details(key, details).await;
        } else {
            self.contact_hash_to_lid
                .insert(key, ContactHashEntry::Device(route))
                .await;
        }
    }

    pub(super) async fn remember_device_phone(&self, mapping: &Arc<CachedMapping>) {
        let key = mapping.phone_hash_key();
        let route = DeviceRoute::Phone(Arc::clone(mapping));
        let entry = match self.contact_hash_to_lid.get(&key).await {
            Some(ContactHashEntry::Picture(details)) => {
                let mut details = Arc::unwrap_or_clone(details);
                details.remove_bindings(|binding| {
                    binding.lid != mapping.lid
                        && binding.phone() == Some(mapping.phone_number.as_ref())
                });
                details.device = Some(route);
                ContactHashEntry::Picture(Arc::new(details))
            }
            _ => ContactHashEntry::Device(route),
        };
        self.contact_hash_to_lid.insert(key, entry).await;
    }

    pub(in super::super) async fn restore_warm_hashes(
        &self,
        durable: &LidPnEntry,
        previous_lid: Option<Arc<CachedMapping>>,
        previous_pn: Option<Arc<CachedMapping>>,
    ) {
        if let Some(existing) = previous_lid {
            self.remember_device_hash(existing.lid_hash_key(), &existing.lid)
                .await;
            if let Some(owner) = self.pn_to_entry.get(&*existing.phone_number).await {
                self.remember_device_phone(&owner).await;
            } else if self
                .contact_hash_to_lid
                .get(&existing.phone_hash_key())
                .await
                .as_ref()
                .and_then(ContactHashEntry::device)
                .is_none_or(|route| !route.names_phone(&existing.phone_number))
            {
                self.remember_hydrated_phone(&existing).await;
            }
        }
        if let Some(existing) = previous_pn {
            if self.has_custom_store()
                && existing.lid != durable.lid
                && self
                    .lid_to_entry
                    .get(&*existing.lid)
                    .await
                    .is_some_and(|reverse| reverse.phone_number == existing.phone_number)
            {
                self.remember_lid_hash(&existing).await;
                self.remember_phone_hash(&existing).await;
            } else {
                self.remember_device_hash(existing.lid_hash_key(), &existing.lid)
                    .await;
                self.remember_device_phone(&existing).await;
            }
        }
    }

    pub(super) async fn indexed_phone_hint(&self, phone: &str) -> Option<PictureHashCandidate> {
        let ContactHashEntry::Picture(details) = self
            .contact_hash_to_lid
            .get(&contact_hash_key(phone))
            .await?
        else {
            return None;
        };
        details
            .first
            .iter()
            .chain(details.others.iter().flat_map(|others| others.iter()))
            .find_map(|binding| {
                let witness = binding.phone_witness()?;
                (witness.is_current() && witness.phone.as_ref() == phone).then(|| {
                    PictureHashCandidate {
                        lid: Arc::clone(&binding.lid),
                        phone: Some(Arc::clone(witness)),
                        has_lid: false,
                    }
                })
            })
    }

    pub(crate) async fn retained_phone_owner_conflicts(&self, lid: &str, phone: &str) -> bool {
        if self.has_custom_store() {
            return false;
        }
        let Some(hint) = self
            .indexed_phone_hint(phone)
            .await
            .filter(|hint| hint.lid.as_ref() != lid)
        else {
            return false;
        };
        self.picture_state_if_initialized().is_some_and(|state| {
            hint.phone
                .as_deref()
                .and_then(|witness| state.witnesses.correction_time(witness))
                .is_some()
        })
    }

    pub(crate) async fn picture_aliases_agree(
        &self,
        hash: [u8; 3],
        lid: &str,
        phone: Option<&str>,
    ) -> bool {
        let Some(ContactHashEntry::Picture(details)) =
            self.contact_hash_to_lid.get(&pack_contact_hash(hash)).await
        else {
            return false;
        };
        details
            .first
            .iter()
            .chain(details.others.iter().flat_map(|other| other.iter()))
            .filter(|binding| {
                binding
                    .phone_witness()
                    .is_none_or(|witness| witness.is_current())
            })
            .all(|binding| match binding.phone() {
                Some(alias) => Some(alias) == phone,
                None => binding.lid.as_ref() == lid,
            })
    }
}
