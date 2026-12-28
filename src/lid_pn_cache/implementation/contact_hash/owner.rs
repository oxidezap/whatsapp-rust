use super::*;

impl LidPnCache {
    async fn confirmed_phone_observation(
        &self,
        phone: &str,
        bound: i64,
    ) -> CacheResult<Option<(Arc<str>, LivePhoneObservation)>> {
        let cached = self.pn_to_entry.get_checked(phone).await?;
        let published = self
            .picture_state_if_initialized()
            .and_then(|state| state.witnesses.phone_owner(phone, bound));
        let forward = cached.as_ref().and_then(|entry| {
            entry
                .live_phone_observation()
                .map(|observation| (Arc::clone(&entry.lid), observation))
        });
        let published = published.filter(|(lid, _)| {
            !self.has_custom_store() || cached.as_ref().is_some_and(|entry| entry.lid == *lid)
        });
        Ok(published
            .into_iter()
            .chain(forward)
            .filter(|(_, observation)| observation.at >= bound)
            .max_by_key(|(_, observation)| observation.at))
    }

    pub(crate) async fn confirmed_phone_entry(&self, lid: &str, phone: &str) -> Option<LidPnEntry> {
        let (owner, observation) = self
            .confirmed_phone_observation(phone, i64::MIN)
            .await
            .ok()??;
        (owner.as_ref() == lid)
            .then(|| LidPnEntry::with_timestamp(owner, phone, observation.at, observation.source))
    }

    pub(crate) async fn picture_phone_owner(
        &self,
        durable: &LidPnMappingEntry,
    ) -> CacheResult<PicturePhoneOwner> {
        let phone = durable.phone_number.as_str();
        let Some((replacement, observation)) = self
            .confirmed_phone_observation(phone, durable.updated_at)
            .await?
            .filter(|(lid, _)| lid.as_ref() != durable.lid.as_str())
        else {
            return Ok(PicturePhoneOwner::Durable);
        };
        let reverse = self.lid_to_entry.get_checked(replacement.as_ref()).await?;
        let reverse_phone = reverse
            .as_ref()
            .map(|entry| Arc::clone(&entry.phone_number))
            .or_else(|| {
                if self.has_custom_store() {
                    None
                } else {
                    self.picture_state_if_initialized()
                        .and_then(|state| state.witnesses.phone(&replacement))
                }
            });
        Ok(match reverse_phone.as_deref() {
            Some(reverse_phone) if reverse_phone != phone => {
                let corrected = reverse.as_ref().map_or_else(
                    || {
                        self.picture_state_if_initialized().is_some_and(|state| {
                            state
                                .witnesses
                                .supersedes(&replacement, phone, observation.at)
                        })
                    },
                    |entry| {
                        self.cached_correction_time(entry)
                            .is_some_and(|at| at >= observation.at)
                    },
                );
                if corrected {
                    PicturePhoneOwner::Durable
                } else {
                    PicturePhoneOwner::Contradicted(replacement)
                }
            }
            Some(_) => PicturePhoneOwner::Cached {
                lid: replacement,
                observed_at: observation.at,
                source: observation.source,
            },
            None => PicturePhoneOwner::Unsettled,
        })
    }
}
