use super::*;

pub enum GroupLeaveAdmission {
    Reserved(u64),
    Superseded,
    Wait(event_listener::EventListener),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GroupOfferFinish {
    Pending,
    Released,
    Settled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GroupOfferPresentation {
    Ready,
    Retry,
    Ended,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Admission {
    Register,
    Invite,
    Lobby,
}

fn replay_pending(entry: &CallEntry, pending: &VecDeque<PendingInitialGroupControl>) -> bool {
    entry.offer_replays_pending != 0
        || pending.iter().any(|queued| {
            pending_initial_group_control_matches(
                &queued.call,
                &entry.session.call_id,
                &entry.session.call_creator,
            )
        })
}

impl CallRegistry {
    /// Record an incoming offer as ringing (not yet answered) so a later `<terminate>` for it can be
    /// surfaced as a missed call. Idempotent; the flag is consumed by [`take_ringing`](Self::take_ringing)
    /// on answer or terminate. Do not call for an offline-queued offer: that one is already surfaced
    /// as missed-offline and must not double-fire. This compatibility helper is bounded best-effort:
    /// a new marker is ignored at 256 retained calls or 64 KiB of call IDs. Production dispatchers
    /// use [`admit_incoming_offer`](Self::admit_incoming_offer) and refuse an unadmitted offer.
    pub fn mark_incoming_ringing(&self, call_id: &str) {
        self.try_mark_incoming_ringing(call_id);
    }

    /// Admit an offer marker without allowing unsolicited call IDs to retain unbounded memory.
    /// Duplicates remain admitted at capacity; a new ID never evicts an existing ringing call.
    pub fn try_mark_incoming_ringing(&self, call_id: &str) -> bool {
        self.admit_ringing_inner(call_id, false, false).is_some()
    }

    /// Admit one offer attempt and return a token that an asynchronous handler can fence against.
    /// A same-ID redelivery supersedes the previous attempt without consuming another slot.
    pub fn admit_incoming_offer(&self, call_id: &str) -> Option<u64> {
        self.admit_ringing_inner(call_id, true, false)
    }

    /// Admit one offer attempt only while no call with this ID is registered active
    /// and no terminal send for it is in flight.
    /// The check and the marker insertion happen under the same registry locks, so a
    /// registration landing first makes this refuse instead of ringing the call again.
    /// Supersession of a still-unanswered attempt behaves as in
    /// [`admit_incoming_offer`](Self::admit_incoming_offer).
    pub fn admit_incoming_offer_if_inactive(&self, call_id: &str) -> Option<u64> {
        self.admit_ringing_inner(call_id, true, true)
    }

    fn admit_ringing_inner(
        &self,
        call_id: &str,
        replace: bool,
        refuse_if_active: bool,
    ) -> Option<u64> {
        let mut ringing = self.ringing_calls();
        match ringing.get(call_id) {
            Some(RingingOfferState::Ringing(token)) if !replace => return Some(*token),
            Some(RingingOfferState::Ringing(_)) | None => {}
            Some(_) => return None,
        }
        let active = refuse_if_active.then(|| self.active_calls());
        if active
            .as_ref()
            .is_some_and(|active| active.contains_key(call_id))
        {
            return None;
        }
        if !Self::ringing_admits(&ringing, call_id) {
            return None;
        }
        // Compatibility callers can mark before or after installing a ringing group.
        // A new delivery still needs its own independent token.
        let token = if !replace
            && let Some(entry) = self.active_calls().get(call_id)
            && entry.is_group_call
            && entry.session.phase() == CallPhase::Ringing
        {
            entry.generation
        } else {
            self.next_gen.fetch_add(1, Ordering::Relaxed)
        };
        ringing.insert(call_id.to_owned(), RingingOfferState::Ringing(token));
        Some(token)
    }

    pub(super) fn ringing_admits(
        ringing: &HashMap<String, RingingOfferState>,
        call_id: &str,
    ) -> bool {
        ringing.contains_key(call_id) || Self::has_offer_capacity(ringing, call_id, false)
    }

    /// Accept exactly the ringing generation observed before the signaling await.
    pub fn accept_ringing_if_current(&self, call_id: &str, generation: u64) -> bool {
        let mut ringing = self.ringing_calls();
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        if !entry.session.transition_to(CallPhase::Connecting) {
            return false;
        }
        ringing.remove(call_id);
        if entry.offer_unpresented {
            let changed = entry.group_update_event.clone();
            drop(map);
            drop(ringing);
            changed.notify(usize::MAX);
        }
        true
    }

    /// Remove exactly the ringing generation carried by a dispatched offer.
    pub fn reject_ringing_if_current(&self, call_id: &str, generation: u64) -> bool {
        self.remove_generation(call_id, generation, Removal::Reject)
            .is_some()
    }

    /// Claim a local group teardown and its own ringing marker before terminal hooks run.
    pub fn remove_for_group_leave(&self, call_id: &str, generation: u64) -> Option<CallPhase> {
        self.remove_generation(call_id, generation, Removal::Leave)
    }

    pub(super) fn remove_generation(
        &self,
        call_id: &str,
        generation: u64,
        removal: Removal,
    ) -> Option<CallPhase> {
        let removed = {
            let mut ringing = self.ringing_calls();
            let mut map = self.active_calls();
            let entry = map
                .get(call_id)
                .filter(|entry| entry.generation == generation)?;
            if removal == Removal::Reject && entry.session.phase() != CallPhase::Ringing {
                return None;
            }
            // Remote termination still needs the marker for missed-call accounting.
            // A replacement may already have its own offer under the same ID.
            let owned = match ringing.get(call_id) {
                Some(RingingOfferState::LobbyJoining(token)) => *token == generation,
                Some(RingingOfferState::Ringing(token)) => {
                    *token == generation && removal != Removal::End
                }
                _ => false,
            };
            if owned {
                ringing.remove(call_id);
            }
            map.remove(call_id)
        };
        removed.map(|entry| entry.session.phase())
    }

    /// Register a group call only after validating any initial authoritative snapshot.
    ///
    /// Waiting-room call links may not have a roster yet, so an absent snapshot remains valid.
    pub fn insert_group_checked(&self, session: CallSession) -> Result<u64, GroupStateApply> {
        self.insert_group_checked_inner(session, Registration::Group)
    }

    /// Register a call-link generation after validating any immediately admitted group snapshot.
    pub fn insert_call_link_checked(&self, session: CallSession) -> Result<u64, GroupStateApply> {
        self.insert_group_checked_inner(session, Registration::CallLink)
    }

    fn insert_group_checked_inner(
        &self,
        session: CallSession,
        kind: Registration,
    ) -> Result<u64, GroupStateApply> {
        if let Some(initial_update) = session.group.as_ref() {
            if crate::voip_control::group::validate_group_relay_update(initial_update).is_err() {
                return Err(GroupStateApply::InvalidSnapshot);
            }
            let mut initial_state =
                GroupCallState::new(session.call_id.clone(), session.call_creator.clone());
            let applied = initial_state.apply_update(initial_update.clone());
            if applied != GroupStateApply::Applied {
                return Err(applied);
            }
            if kind == Registration::CallLink {
                let committed = initial_state
                    .snapshot()
                    .expect("an applied initial state owns a snapshot")
                    .clone();
                if !GroupControlQueue::accepts_with_capacity(
                    &GroupControl::Update(Box::new(committed)),
                    DEFAULT_CALL_EVENT_QUEUE_CAPACITY,
                ) {
                    return Err(GroupStateApply::InvalidSnapshot);
                }
            }
        }
        self.try_insert_inner(session, kind)
            .ok_or(GroupStateApply::UnknownCall)
    }

    pub(super) fn promote_group(
        &self,
        mut session: CallSession,
        generation: Option<u64>,
    ) -> Option<u64> {
        // Cancellation returns controls under the queue lock before releasing its replay claim.
        let pending = self.pending_controls();
        let mut ringing = self.ringing_calls();
        let mut calls = self.active_calls();
        let entry = calls.get_mut(&session.call_id)?;
        if generation.is_some_and(|expected| expected != entry.generation)
            || !matches!(
                entry.session.phase(),
                CallPhase::Ringing | CallPhase::Connecting
            )
            || entry.session.call_creator != session.call_creator
            || replay_pending(entry, &pending)
        {
            return None;
        }
        if let Some(latest) = entry.group.as_ref()?.snapshot() {
            // An audio-only answer to a video offer is valid. The roster must still
            // match the offered media that setup checked before taking these locks.
            if session
                .group
                .as_ref()
                .is_some_and(|offer| offer.media != latest.media)
            {
                return None;
            }
            session.group = Some(latest.clone());
        }
        ringing.remove(&session.call_id);
        entry.video = VideoNegotiation::new(session.media);
        entry.adopt_session(session);
        let generation = entry.generation;
        let changed = entry
            .offer_unpresented
            .then(|| entry.group_update_event.clone());
        drop(calls);
        drop(ringing);
        drop(pending);
        if let Some(changed) = changed {
            changed.notify(usize::MAX);
        }
        Some(generation)
    }

    /// Register an active-group invitation without marking it answered.
    ///
    /// Roster and epoch updates can land while the user decides, while the separate ringing set
    /// still classifies a remote timeout as a missed call.
    pub fn insert_ringing_group(&self, session: CallSession) -> u64 {
        self.insert_inner(session, Registration::RingingGroup)
    }

    /// Register an incoming group offer unless this call id already belongs to an active call.
    ///
    /// The ringing marker and entry replacement are committed under the same lock pair so a
    /// redelivered offer cannot race an acceptance and supersede the accepted generation.
    pub fn insert_ringing_group_if_inactive(
        &self,
        session: CallSession,
    ) -> Result<Option<u64>, GroupStateApply> {
        self.insert_ringing_group_inner(session, Admission::Register)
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
        self.insert_ringing_group_inner(session, Admission::Invite)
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
        self.group_offer_presentation(call_id, call_creator, generation)
            == GroupOfferPresentation::Ready
    }

    pub fn group_offer_presentation(
        &self,
        call_id: &str,
        call_creator: &Jid,
        generation: u64,
    ) -> GroupOfferPresentation {
        let pending = self.pending_controls();
        let calls = self.active_calls();
        let Some(entry) = calls.get(call_id).filter(|entry| {
            entry.generation == generation
                && entry.is_group_call
                && entry.session.phase() == CallPhase::Ringing
                && entry.session.call_creator == *call_creator
        }) else {
            return GroupOfferPresentation::Ended;
        };
        if replay_pending(entry, &pending) {
            GroupOfferPresentation::Retry
        } else {
            GroupOfferPresentation::Ready
        }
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
            let was_pending = entry.offer_unpresented;
            entry.offer_unpresented &= !presented;
            if !entry.offer_unpresented
                || entry.session.phase() != CallPhase::Ringing
                || !matches!(
                    ringing.get(call_id),
                    Some(RingingOfferState::Ringing(existing) | RingingOfferState::LobbyJoining(existing)) if *existing == generation
                )
            {
                if was_pending {
                    let changed = entry.group_update_event.clone();
                    drop(map);
                    drop(ringing);
                    changed.notify(usize::MAX);
                }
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
        self.insert_ringing_group_inner(session, Admission::Lobby)
    }

    // A pending leave excludes its own call ID, but competes only with other leaves.
    pub(super) fn has_offer_capacity(
        slots: &HashMap<String, RingingOfferState>,
        id: &str,
        leaving: bool,
    ) -> bool {
        let mut bytes = id.len();
        let mut count = 0;
        for (key, slot) in slots {
            if matches!(slot, RingingOfferState::GroupLeaving { .. }) == leaving {
                bytes = bytes.saturating_add(key.len());
                count += 1;
            }
        }
        count < MAX_RINGING_CALLS && bytes <= MAX_RINGING_CALL_ID_BYTES
    }

    /// Release only the original terminal token. A failed write may already
    /// have reached the peer, so the ringing offer stays consumed.
    pub fn settle_terminal_ringing_offer(&self, call_id: &str, token: u64) -> bool {
        let mut ringing = self.ringing_calls();
        let leave = match ringing.get(call_id) {
            Some(RingingOfferState::TerminalPending(existing)) if *existing == token => false,
            Some(RingingOfferState::GroupLeaving {
                token: existing, ..
            }) if *existing == token => true,
            _ => return false,
        };
        ringing.remove(call_id);
        drop(ringing);
        if leave {
            self.leave_space.notify(usize::MAX);
        }
        true
    }

    pub fn group_leave_pending(&self, call_id: &str) -> bool {
        matches!(
            self.ringing_calls().get(call_id),
            Some(RingingOfferState::GroupLeaving { .. })
        )
    }

    /// Coalesce admissions that arrived after a prior leave was reserved.
    /// The writer may still discard that frame, so wait before claiming a new one.
    pub async fn wait_for_prior_group_leave(&self, call_id: &str) -> bool {
        let mut prior = None;
        loop {
            let settled = {
                let mut ringing = self.ringing_calls();
                let Some(RingingOfferState::GroupLeaving { token, readmitted }) =
                    ringing.get_mut(call_id)
                else {
                    return true;
                };
                match prior {
                    None if !*readmitted => {
                        *readmitted = true;
                        prior = Some(*token);
                    }
                    Some(expected) if *token == expected => {}
                    _ => return false,
                }
                self.leave_space.listen()
            };
            settled.await;
        }
    }

    pub fn reserve_group_leave(&self, call_id: &str) -> Option<u64> {
        match self.claim_group_leave(call_id, None) {
            GroupLeaveAdmission::Reserved(token) => Some(token),
            _ => None,
        }
    }

    /// Transfer ownership to the writer only after capacity is available. Register
    /// the waiter under the same lock so a concurrent release cannot be missed.
    pub fn claim_group_leave(&self, call_id: &str, generation: Option<u64>) -> GroupLeaveAdmission {
        let mut ringing = self.ringing_calls();
        let mut calls = self.active_calls();
        // A delivery waiting on its receipt can still disappear without presenting
        // the invitation. Only a committed replacement supersedes a lobby leave.
        if generation.is_none()
            && let Some(entry) = calls.get(call_id)
            && entry.offer_unpresented
            && entry.offer_attempts != 0
            && entry.session.phase() == CallPhase::Ringing
        {
            // The entry also wakes this listener if teardown wins before
            // the outstanding delivery can report its outcome.
            return GroupLeaveAdmission::Wait(entry.group_update_event.listen());
        }
        if ringing.contains_key(call_id)
            || calls.get(call_id).map(|entry| entry.generation) != generation
            || call_id.len() > MAX_RINGING_CALL_ID_BYTES
        {
            return GroupLeaveAdmission::Superseded;
        }
        if !Self::has_offer_capacity(&ringing, call_id, true) {
            return GroupLeaveAdmission::Wait(self.leave_space.listen());
        }
        let token = self.next_gen.fetch_add(1, Ordering::Relaxed);
        ringing.insert(
            call_id.to_owned(),
            RingingOfferState::GroupLeaving {
                token,
                readmitted: false,
            },
        );
        let removed = calls.remove(call_id);
        drop(calls);
        drop(ringing);
        drop(removed);
        GroupLeaveAdmission::Reserved(token)
    }

    fn insert_ringing_group_inner(
        &self,
        mut session: CallSession,
        admission: Admission,
    ) -> Result<Option<GroupOfferAdmission>, GroupStateApply> {
        let count_attempt = admission != Admission::Register;
        let lobby_join = admission == Admission::Lobby;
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
        let mut presented = None;
        let generation = {
            let mut ringing = self.ringing_calls();
            let mut map = self.active_calls();
            if matches!(
                ringing.get(&call_id),
                Some(
                    RingingOfferState::TerminalPending(_) | RingingOfferState::GroupLeaving { .. }
                )
            ) {
                return Err(GroupStateApply::UnknownCall);
            }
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
                } else if entry.offer_unpresented {
                    entry.offer_unpresented = false;
                    presented = Some(entry.group_update_event.clone());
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
                let mut entry = Self::new_entry(
                    &self.backend(),
                    session,
                    generation,
                    true,
                    false,
                    Some(initial_state),
                );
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
        if let Some(changed) = presented {
            changed.notify(usize::MAX);
        }
        self.registration_event.notify(usize::MAX);
        // A new invitation can supersede a lobby leave that is still waiting
        // for capacity. Wake it to recheck ownership and release the call lane.
        self.leave_space.notify(usize::MAX);
        Ok(Some(generation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejecting_a_compatibility_invite_consumes_its_marker_in_either_order() {
        let registry = CallRegistry::new();
        let id = "COMPAT";
        let incoming = || {
            CallSession::new_incoming(id, Jid::lid("100000000000101"), Jid::lid("100000000000101"))
        };
        for mark_first in [false, true] {
            if mark_first {
                registry.mark_incoming_ringing(id);
            }
            let stale = registry.insert_ringing_group(incoming());
            let current = registry.insert_ringing_group(incoming());
            registry.mark_incoming_ringing(id);
            assert!(!registry.reject_ringing_if_current(id, stale));
            assert!(registry.is_ringing(id));
            assert!(registry.reject_ringing_if_current(id, current));
            assert!(!registry.take_ringing(id));
        }
    }

    #[test]
    fn leaves_do_not_consume_or_require_ringing_capacity() {
        for first in [false, true] {
            let registry = CallRegistry::new();
            let leave = || {
                registry
                    .reserve_group_leave("LEAVE")
                    .expect("independent leave slot")
            };
            let early = first.then(leave);
            for i in 0..MAX_RINGING_CALLS {
                assert!(registry.try_mark_incoming_ringing(&format!("RING-{i}")));
            }
            let token = early.unwrap_or_else(leave);
            assert!(!registry.try_mark_incoming_ringing("OVER"));
            assert_eq!(
                registry.memory_stats().entries,
                MAX_RINGING_CALLS as u64 + 1
            );
            assert!(registry.settle_terminal_ringing_offer("LEAVE", token));
        }
    }
}
