use super::*;

impl LidPnCache {
    pub(crate) async fn picture_phone_owner(
        &self,
        durable: &LidPnMappingEntry,
    ) -> CacheResult<PicturePhoneOwner> {
        let phone = durable.phone_number.as_str();
        let cached = self.pn_to_entry.get_checked(phone).await?;
        let published = self
            .picture_state_if_initialized()
            .and_then(|state| state.witnesses.phone_owner(phone, durable.updated_at));
        let forward = cached.as_ref().and_then(|entry| {
            entry
                .picture_correction_time()
                .map(|at| (Arc::clone(&entry.lid), at))
        });
        let published = published.filter(|(lid, _)| {
            !self.has_custom_store() || cached.as_ref().is_some_and(|entry| entry.lid == *lid)
        });
        let Some((replacement, correction_at)) = published
            .into_iter()
            .chain(forward)
            .filter(|(_, at)| *at >= durable.updated_at)
            .max_by_key(|(_, at)| *at)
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
                                .supersedes(&replacement, phone, correction_at)
                        })
                    },
                    |entry| {
                        self.cached_correction_time(entry)
                            .is_some_and(|at| at >= correction_at)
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
                observed_at: correction_at,
            },
            None => PicturePhoneOwner::Unsettled,
        })
    }
}
