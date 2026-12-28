use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GroupOfferFinish {
    Pending,
    Released,
    Settled,
}

impl CallRegistry {
    /// Register an active-group invitation without marking it answered.
    ///
    /// Roster and epoch updates can land while the user decides, while the separate ringing set
    /// still classifies a remote timeout as a missed call.
    pub fn insert_ringing_group(&self, session: CallSession) -> u64 {
        self.insert_inner(session, false, true, false)
    }

    /// Register an incoming group offer unless this call id already belongs to an active call.
    ///
    /// The ringing marker and entry replacement are committed under the same lock pair so a
    /// redelivered offer cannot race an acceptance and supersede the accepted generation.
    pub fn insert_ringing_group_if_inactive(
        &self,
        session: CallSession,
    ) -> Result<Option<u64>, GroupStateApply> {
        self.insert_ringing_group_inner(session, false, false)
            .map(|admitted| admitted.map(|admitted| admitted.generation))
    }

    /// [`insert_ringing_group_if_inactive`](Self::insert_ringing_group_if_inactive) for one
    /// delivery of an incoming group offer, counting it as an attempt on the generation it rang
    /// in the same registry claim. Each `Ok(Some(_))` must be paired with exactly one
    /// [`finish_ringing_group_offer`](Self::finish_ringing_group_offer).
    pub fn admit_ringing_group_offer(
        &self,
        session: CallSession,
    ) -> Result<Option<GroupOfferAdmission>, GroupStateApply> {
        self.insert_ringing_group_inner(session, true, false)
    }

    /// Mark one delivery of `generation` as replaying controls buffered ahead of it. Returns
    /// false when the generation is no longer this call id's ringing group entry.
    pub fn begin_ringing_group_offer_replay(&self, call_id: &str, generation: u64) -> bool {
        let mut map = self.active_calls();
        let Some(entry) = map.get_mut(call_id).filter(|entry| {
            entry.generation == generation && entry.session.phase() == CallPhase::Ringing
        }) else {
            return false;
        };
        entry.offer_replays_pending = entry.offer_replays_pending.saturating_add(1);
        true
    }

    /// End a replay begun with
    /// [`begin_ringing_group_offer_replay`](Self::begin_ringing_group_offer_replay).
    pub fn end_ringing_group_offer_replay(&self, call_id: &str, generation: u64) {
        if let Some(entry) = self
            .active_calls()
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        {
            entry.offer_replays_pending = entry.offer_replays_pending.saturating_sub(1);
        }
    }

    /// Whether a delivery of `generation` may present the offer now: the generation still rings
    /// for this creator and no delivery is replaying controls buffered ahead of it.
    pub fn ringing_group_offer_presentable(
        &self,
        call_id: &str,
        call_creator: &Jid,
        generation: u64,
    ) -> bool {
        self.active_calls().get(call_id).is_some_and(|entry| {
            entry.generation == generation
                && entry.is_group_call
                && entry.session.phase() == CallPhase::Ringing
                && entry.session.call_creator == *call_creator
                && entry.offer_replays_pending == 0
        })
    }

    /// Finish one delivery admitted by [`admit_ringing_group_offer`](Self::admit_ringing_group_offer).
    /// When the last delivery of a generation an offer created, and that no delivery presented,
    /// finishes while the generation still rings, the entry and its ringing marker are released:
    /// nothing reached the app, so nothing else would end it. Returns whether that release happened.
    pub fn finish_ringing_group_offer(
        &self,
        call_id: &str,
        generation: u64,
        presented: bool,
    ) -> bool {
        self.finish_group_delivery(call_id, generation, presented) == GroupOfferFinish::Released
    }

    /// A pending delivery can still present this generation or abandon it.
    pub fn finish_group_delivery(
        &self,
        call_id: &str,
        generation: u64,
        presented: bool,
    ) -> GroupOfferFinish {
        let removed = {
            let mut ringing = self.ringing_calls();
            let mut map = self.active_calls();
            let Some(entry) = map
                .get_mut(call_id)
                .filter(|entry| entry.generation == generation)
            else {
                // The generation already ended (a buffered rekey whose fan-out failed tears it
                // down, say) without consuming its marker: release that marker too, so a later
                // terminate does not report a missed call nobody was shown.
                if !map.contains_key(call_id)
                    && matches!(
                        ringing.get(call_id),
                        Some(RingingOfferState::Ringing(existing) | RingingOfferState::LobbyJoining(existing)) if *existing == generation
                    )
                {
                    ringing.remove(call_id);
                }
                return GroupOfferFinish::Settled;
            };
            entry.offer_attempts = entry.offer_attempts.saturating_sub(1);
            entry.offer_unpresented &= !presented;
            if !entry.offer_unpresented
                || entry.session.phase() != CallPhase::Ringing
                || !matches!(
                    ringing.get(call_id),
                    Some(RingingOfferState::Ringing(existing) | RingingOfferState::LobbyJoining(existing)) if *existing == generation
                )
            {
                return GroupOfferFinish::Settled;
            }
            if entry.offer_attempts != 0 {
                return GroupOfferFinish::Pending;
            }
            ringing.remove(call_id);
            map.remove(call_id)
        };
        // Dropped off-lock, like every other removal.
        drop(removed);
        GroupOfferFinish::Released
    }

    /// Claim a lobby join only if no invitation or other call already owns the id.
    /// Paired with `finish_ringing_group_offer` even when the join is cancelled.
    pub fn admit_lobby_join(
        &self,
        session: CallSession,
    ) -> Result<Option<GroupOfferAdmission>, GroupStateApply> {
        self.insert_ringing_group_inner(session, true, true)
    }

    fn insert_ringing_group_inner(
        &self,
        mut session: CallSession,
        count_attempt: bool,
        lobby_join: bool,
    ) -> Result<Option<GroupOfferAdmission>, GroupStateApply> {
        let Some(initial_update) = session.group.as_ref() else {
            return Err(GroupStateApply::InvalidSnapshot);
        };
        if crate::voip_control::group::validate_group_relay_update(initial_update).is_err() {
            return Err(GroupStateApply::InvalidSnapshot);
        }
        let mut initial_state =
            GroupCallState::new(session.call_id.clone(), session.call_creator.clone());
        let initial_apply = initial_state.apply_update(initial_update.clone());
        if initial_apply != GroupStateApply::Applied {
            return Err(initial_apply);
        }
        let call_id = session.call_id.clone();
        let generation = {
            let mut ringing = self.ringing_calls();
            let mut map = self.active_calls();
            if lobby_join && (ringing.contains_key(&call_id) || map.contains_key(&call_id)) {
                return Ok(None);
            }
            if let Some(entry) = map.get(&call_id) {
                if entry.session.phase() != CallPhase::Ringing {
                    return Ok(None);
                }
                if entry.session.call_creator != session.call_creator {
                    return Err(GroupStateApply::IdentityMismatch);
                }
                let preview = if let Some(update) = session.group.take() {
                    let mut preview = entry.group.clone().unwrap_or_else(|| {
                        GroupCallState::new(
                            entry.session.call_id.clone(),
                            entry.session.call_creator.clone(),
                        )
                    });
                    match preview.apply_update(update) {
                        GroupStateApply::Applied => {
                            let mut preview_session = entry.session.clone();
                            preview_session.group = preview.snapshot().cloned();
                            if !Self::ringing_group_update_fits(
                                &ringing,
                                &map,
                                &call_id,
                                entry,
                                &preview,
                                &preview_session,
                            ) {
                                return Err(GroupStateApply::InvalidSnapshot);
                            }
                            Some((preview, preview_session.group))
                        }
                        GroupStateApply::Stale => None,
                        reason => return Err(reason),
                    }
                } else {
                    None
                };
                let entry = map.get_mut(&call_id).expect("entry presence checked");
                if let Some((preview, preview_group)) = preview {
                    entry.session.group = preview_group;
                    entry.group = Some(preview);
                }
                session.group = entry
                    .group
                    .as_ref()
                    .and_then(GroupCallState::snapshot)
                    .cloned();
                entry.video = VideoNegotiation::new(session.media);
                entry.adopt_session(session);
                let joined_in_flight = entry.offer_attempts != 0;
                if count_attempt {
                    entry.offer_attempts = entry.offer_attempts.saturating_add(1);
                }
                ringing.insert(call_id, RingingOfferState::Ringing(entry.generation));
                GroupOfferAdmission {
                    generation: entry.generation,
                    joined_in_flight,
                }
            } else {
                if !Self::ringing_admits(&ringing, &call_id) {
                    return Err(GroupStateApply::InvalidSnapshot);
                }
                // Only a brand-new registration is charged against the aggregate, so the walk over
                // every ringing group call belongs here rather than ahead of the update branch.
                let (ringing_group_entries, ringing_group_bytes) = map
                    .iter()
                    .filter(|(call_id, entry)| {
                        ringing.contains_key(*call_id)
                            && entry.is_group_call
                            && entry.session.phase() == CallPhase::Ringing
                    })
                    .fold((0usize, 0usize), |(entries, bytes), (call_id, entry)| {
                        (
                            entries.saturating_add(1),
                            bytes.saturating_add(entry.retained_bytes(call_id)),
                        )
                    });
                let generation = self.next_gen.fetch_add(1, Ordering::Relaxed);
                let mut entry = Self::new_entry(&self.backend(), session, generation, true, false);
                entry.offer_attempts = u32::from(count_attempt);
                entry.offer_unpresented = count_attempt;
                if ringing_group_entries >= MAX_RINGING_GROUP_CALLS
                    || ringing_group_bytes.saturating_add(entry.retained_bytes(&call_id))
                        > MAX_RINGING_GROUP_CALL_BYTES
                {
                    return Err(GroupStateApply::InvalidSnapshot);
                }
                // Charge lobby setup to the same capacity, without creating a missed-call token.
                let slot = if lobby_join {
                    RingingOfferState::LobbyJoining(generation)
                } else {
                    RingingOfferState::Ringing(generation)
                };
                ringing.insert(call_id.clone(), slot);
                map.insert(call_id, entry);
                GroupOfferAdmission {
                    generation,
                    joined_in_flight: false,
                }
            }
        };
        self.registration_event.notify(usize::MAX);
        Ok(Some(generation))
    }
}
