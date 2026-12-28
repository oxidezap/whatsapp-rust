use super::*;

impl LidPnCache {
    pub(crate) async fn picture_phone_owner(
        &self,
        durable: &LidPnMappingEntry,
        hint: Option<&PictureHashCandidate>,
    ) -> CacheResult<PicturePhoneOwner> {
        let phone = durable.phone_number.as_str();
        let cached = self.pn_to_entry.get_checked(phone).await?;
        let hint = hint.filter(|hint| hint.phone() == Some(phone));
        // A multi-alias hash cannot offer a unique hint, but its exact phone
        // binding can still prove that the durable phone owner changed.
        let indexed_phone = if hint.is_none() && !self.has_custom_store() {
            self.indexed_phone_hint(phone).await
        } else {
            None
        };
        let indexed = hint
            .or(indexed_phone.as_ref())
            .filter(|_| !self.has_custom_store())
            .and_then(|hint| {
                let witness = hint
                    .phone
                    .as_deref()
                    .filter(|witness| witness.phone.as_ref() == phone)?;
                self.picture_state_if_initialized()?
                    .witnesses
                    .correction_time(witness)
                    .map(|at| (&hint.lid, at))
            });
        let forward = cached.as_ref().and_then(|entry| {
            self.cached_correction_time(entry)
                .map(|at| (&entry.lid, at))
        });
        let mut replacement = indexed
            .into_iter()
            .chain(forward)
            .filter(|(_, at)| *at >= durable.updated_at)
            .max_by_key(|(_, at)| *at)
            .map(|(lid, at)| (Arc::clone(lid), at));
        if replacement
            .as_ref()
            .is_none_or(|(lid, _)| lid.as_ref() == durable.lid.as_str())
            && !self.has_custom_store()
            && let Some(state) = self.picture_state_if_initialized()
        {
            match state.witnesses.phone_owner(phone, durable.updated_at) {
                Ok(Some((lid, at)))
                    if replacement
                        .as_ref()
                        .is_none_or(|(_, current_at)| at > *current_at) =>
                {
                    replacement = Some((lid, at));
                }
                Ok(_) => {}
                Err(()) => return Ok(PicturePhoneOwner::Unsettled),
            }
        }
        let Some((replacement, correction_at)) =
            replacement.filter(|(lid, _)| lid.as_ref() != durable.lid.as_str())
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
