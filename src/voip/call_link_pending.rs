//! Call-link admission state that can race the join request's ACK.
//!
//! Lives on [`DirectCallState`] rather than the native client so any call host, including one
//! whose socket is owned elsewhere, buffers and replays the same transitions.

use std::mem::size_of;
use std::sync::Arc;

use wacore::stanza::group_call::parse_call_link_join_call_id;
use wacore::types::group_call::{CallLinkMedia, GroupCallRelay, GroupCallUpdate, WaitingRoom};
use wacore::voip_control::CallSession;
use wacore_binary::Jid;
use zeroize::Zeroizing;

use super::direct::DirectCallState;

pub(crate) const MAX_PENDING_CALL_LINK_TRANSITIONS: usize = 32;
pub(crate) const MAX_PENDING_CALL_LINK_TRANSITION_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_PENDING_CALL_LINK_SATURATION_FINGERPRINTS: usize = 32;

enum PendingCallLinkTransition {
    Group(Box<GroupCallUpdate>),
    WaitingRoom(WaitingRoom),
    RawEpoch {
        call_creator: Jid,
        sender: Jid,
        transaction_id: u32,
        raw_epoch: Zeroizing<Vec<u8>>,
    },
    Terminated {
        call_creator: Jid,
        sender: Jid,
    },
    Saturated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingCallLinkBuffer {
    NotPending,
    Buffered,
    Saturated,
}

impl PendingCallLinkBuffer {
    pub(crate) fn suppresses_dispatch(self) -> bool {
        self != Self::NotPending
    }
}

impl PendingCallLinkTransition {
    fn group_heap_bytes(update: &GroupCallUpdate) -> usize {
        use wacore::stats::HeapSize;

        size_of::<GroupCallUpdate>() + update.heap_bytes()
    }

    fn waiting_room_heap_bytes(room: &WaitingRoom) -> usize {
        use wacore::stats::HeapSize;

        room.heap_bytes()
    }

    fn heap_bytes(&self) -> usize {
        use wacore::stats::HeapSize;

        match self {
            Self::Group(update) => Self::group_heap_bytes(update),
            Self::WaitingRoom(room) => Self::waiting_room_heap_bytes(room),
            Self::RawEpoch {
                call_creator,
                sender,
                raw_epoch,
                ..
            } => call_creator
                .heap_bytes()
                .saturating_add(sender.heap_bytes())
                .saturating_add(raw_epoch.capacity()),
            Self::Terminated {
                call_creator,
                sender,
            } => call_creator
                .heap_bytes()
                .saturating_add(sender.heap_bytes()),
            Self::Saturated => 0,
        }
    }
}

#[derive(Default)]
pub(crate) struct PendingCallLinkJoins {
    active: usize,
    bound_call_id: Option<String>,
    /// The media mode the pending join asked for. Registration replays only rosters of that
    /// stream, so another stream's rosters are not staged at all: they would only spend the
    /// bounded budget the joined stream's admission roster needs.
    media: Option<CallLinkMedia>,
    /// The id of the pending join's latest `link_join` request. An ACK observed for any other id
    /// (a cancelled join's, say) must not bind this join's buffer.
    expected_ack_id: Option<String>,
    transitions: std::collections::HashMap<String, Vec<PendingCallLinkTransition>>,
    saturation_fingerprints: Vec<u64>,
    saturation_hash_builder: std::collections::hash_map::RandomState,
    untracked_saturation: bool,
}

impl PendingCallLinkJoins {
    fn accepts(&self, call_id: &str) -> bool {
        self.bound_call_id
            .as_deref()
            .is_none_or(|bound| bound == call_id)
    }

    fn can_buffer_transition(&self, call_id: &str, payload_bytes: usize) -> bool {
        use wacore::stats::HeapSize;

        let entries = self.transitions.values().map(Vec::len).sum::<usize>();
        if entries >= MAX_PENDING_CALL_LINK_TRANSITIONS {
            return false;
        }
        let new_key_bytes = if self.transitions.contains_key(call_id) {
            0
        } else {
            size_of::<String>() + call_id.heap_bytes()
        };
        let structural_reserve = MAX_PENDING_CALL_LINK_TRANSITIONS
            .saturating_mul(size_of::<PendingCallLinkTransition>());
        self.memory_stats()
            .bytes
            .saturating_add(payload_bytes.try_into().unwrap_or(u64::MAX))
            .saturating_add(new_key_bytes.try_into().unwrap_or(u64::MAX))
            .saturating_add(structural_reserve.try_into().unwrap_or(u64::MAX))
            <= MAX_PENDING_CALL_LINK_TRANSITION_BYTES as u64
    }

    fn bind_call_id(&mut self, call_id: &str) {
        let fingerprint = self.call_id_fingerprint(call_id);
        self.bound_call_id = Some(call_id.to_string());
        self.transitions.retain(|retained, _| retained == call_id);
        self.saturation_fingerprints
            .retain(|retained| *retained == fingerprint);
    }

    fn prepare_bound_retry(&mut self, call_id: &str) -> bool {
        if !self.untracked_saturation || self.bound_call_id.as_deref() != Some(call_id) {
            return false;
        }
        // The first ACK gives the provisional buffer an exact identity. When unrelated traffic
        // exhausted even the overflow fingerprints, retry the join from that bound state instead
        // of either failing the valid call or silently ignoring a possibly dropped transition.
        // The refreshed ACK is the new authoritative floor; controls racing the retry are retained
        // only for this call id and replayed after it.
        self.transitions.clear();
        self.saturation_fingerprints.clear();
        self.untracked_saturation = false;
        true
    }

    fn is_saturated(&self, call_id: &str) -> bool {
        self.untracked_saturation
            || self
                .saturation_fingerprints
                .contains(&self.call_id_fingerprint(call_id))
            || self.transitions.get(call_id).is_some_and(|transitions| {
                transitions
                    .iter()
                    .any(|transition| matches!(transition, PendingCallLinkTransition::Saturated))
            })
    }

    fn call_id_fingerprint(&self, call_id: &str) -> u64 {
        use std::hash::BuildHasher;

        self.saturation_hash_builder.hash_one(call_id)
    }

    fn mark_saturated(&mut self, call_id: &str) {
        // Saturation belongs to the call whose transition could not be retained. An unrelated
        // creator-authenticated control must not poison the one unknown call-link join that owns
        // this bounded buffer.
        self.transitions.remove(call_id);
        if self.can_buffer_transition(call_id, 0) {
            self.transitions.insert(
                call_id.to_string(),
                vec![PendingCallLinkTransition::Saturated],
            );
            return;
        }
        let fingerprint = self.call_id_fingerprint(call_id);
        if self.saturation_fingerprints.contains(&fingerprint) {
            return;
        }
        if self.saturation_fingerprints.len() < MAX_PENDING_CALL_LINK_SATURATION_FINGERPRINTS {
            // Keep the failure identity in fixed-size metadata even when unrelated payloads have
            // consumed every transition slot. Binding the ACK can then fail exactly the join whose
            // admission state was dropped without letting unrelated saturation poison it.
            self.saturation_fingerprints.push(fingerprint);
        } else {
            // If even the bounded fingerprint reserve is exhausted, remember that exact
            // membership is ambiguous. Once the ACK binds a call id, the join path refreshes its
            // authoritative state before registration instead of guessing or failing another id.
            self.untracked_saturation = true;
        }
    }

    pub(crate) fn memory_stats(&self) -> wacore::stats::CollectionStats {
        use wacore::stats::HeapSize;

        let transition_bytes = self
            .transitions
            .iter()
            .map(|(call_id, transitions)| {
                size_of::<String>()
                    + call_id.heap_bytes()
                    + transitions.capacity() * size_of::<PendingCallLinkTransition>()
                    + transitions
                        .iter()
                        .map(PendingCallLinkTransition::heap_bytes)
                        .sum::<usize>()
            })
            .sum::<usize>();
        let bytes = transition_bytes
            .saturating_add(self.saturation_fingerprints.capacity() * size_of::<u64>());
        wacore::stats::CollectionStats::new(
            self.transitions
                .values()
                .map(Vec::len)
                .sum::<usize>()
                .saturating_add(self.saturation_fingerprints.len())
                .saturating_add(usize::from(self.untracked_saturation))
                .try_into()
                .unwrap_or(u64::MAX),
            bytes.try_into().unwrap_or(u64::MAX),
        )
    }
}

pub(crate) struct PendingCallLinkJoinGuard {
    state: Arc<std::sync::Mutex<PendingCallLinkJoins>>,
}

impl Drop for PendingCallLinkJoinGuard {
    fn drop(&mut self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active = state.active.saturating_sub(1);
        if state.active == 0 {
            state.bound_call_id = None;
            state.media = None;
            state.expected_ack_id = None;
            state.transitions.clear();
            state.saturation_fingerprints.clear();
            state.untracked_saturation = false;
        }
    }
}

impl DirectCallState {
    #[cfg(test)]
    pub(crate) fn begin_call_link_join(&self) -> PendingCallLinkJoinGuard {
        self.begin_call_link_join_inner(None)
    }

    /// Start staging admission state for a join that asked for `media`.
    pub(crate) fn begin_call_link_join_for(
        &self,
        media: CallLinkMedia,
    ) -> PendingCallLinkJoinGuard {
        self.begin_call_link_join_inner(Some(media))
    }

    fn begin_call_link_join_inner(&self, media: Option<CallLinkMedia>) -> PendingCallLinkJoinGuard {
        let mut state = self
            .pending_call_link_joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.active == 0 {
            state.bound_call_id = None;
            state.media = media;
            state.expected_ack_id = None;
            state.transitions.clear();
            state.saturation_fingerprints.clear();
            state.untracked_saturation = false;
        }
        state.active = state.active.saturating_add(1);
        drop(state);
        PendingCallLinkJoinGuard {
            state: self.pending_call_link_joins.clone(),
        }
    }

    pub(crate) fn pending_call_link_control_candidate(
        &self,
        call_id: &str,
        call_creator: &Jid,
        sender: &Jid,
    ) -> bool {
        let state = self
            .pending_call_link_joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active != 0
            && !call_id.is_empty()
            && state.accepts(call_id)
            && sender.to_non_ad() == call_creator.to_non_ad()
            && self.call_registry.generation_of(call_id).is_none()
    }

    /// Bind the one serialized pending link join to the ACK's exact call id before the read loop
    /// wakes the request task. Controls for unrelated unknown calls can no longer consume its
    /// retained-entry or byte budget during the ACK/registration race.
    pub(crate) fn bind_pending_call_link_join_ack(&self, response: &wacore_binary::NodeRef<'_>) {
        let Ok(call_id) = parse_call_link_join_call_id(response) else {
            return;
        };
        let response_id = response.attrs().optional_string("id");
        let mut state = self
            .pending_call_link_joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Exactly the pending join's own request: before its id is recorded, no ACK (a cancelled
        // join's late one included) may bind the buffer.
        if state.active == 0
            || state.expected_ack_id.is_none()
            || state.expected_ack_id.as_deref() != response_id.as_deref()
        {
            return;
        }
        state.bind_call_id(&call_id);
    }

    /// Record the id of the pending join's `link_join` request (the first or a refresh) before
    /// it is sent, so only that request's ACK binds the join's buffer.
    pub(crate) fn expect_call_link_join_ack(&self, request_id: &str) {
        let mut state = self
            .pending_call_link_joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.active != 0 {
            state.expected_ack_id = Some(request_id.to_owned());
        }
    }

    pub(crate) fn prepare_pending_call_link_join_retry(&self, call_id: &str) -> bool {
        let mut state = self
            .pending_call_link_joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.prepare_bound_retry(call_id)
    }

    /// Buffer a creator-authenticated admission snapshot while its link-join ACK is being
    /// registered. The pending-state lock is shared with registration, closing both orderings of
    /// the ACK/update race without accepting arbitrary unknown calls.
    pub(crate) fn buffer_pending_call_link_update(
        &self,
        update: &GroupCallUpdate,
        sender: &Jid,
    ) -> PendingCallLinkBuffer {
        let mut state = self
            .pending_call_link_joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.active == 0
            || update.call_id.is_empty()
            || !state.accepts(&update.call_id)
            || sender.to_non_ad() != update.call_creator.to_non_ad()
            || self.call_registry.generation_of(&update.call_id).is_some()
        {
            return PendingCallLinkBuffer::NotPending;
        }
        if state.is_saturated(&update.call_id) {
            return PendingCallLinkBuffer::Saturated;
        }
        if state
            .media
            .as_ref()
            .is_some_and(|media| update.media != media.as_str())
        {
            // Another stream's roster for the joined call: registration would discard it, so it
            // is neither staged nor surfaced as a control for a call this client does not know.
            return PendingCallLinkBuffer::Buffered;
        }
        // Registration replays only rosters from the link's creator in the joined media, so a
        // newer roster of another stream must not stand in for this one.
        let retained: Vec<&GroupCallUpdate> = state
            .transitions
            .get(&update.call_id)
            .into_iter()
            .flatten()
            .filter_map(|transition| match transition {
                PendingCallLinkTransition::Group(retained)
                    if retained.call_creator == update.call_creator
                        && retained.media == update.media =>
                {
                    Some(&**retained)
                }
                PendingCallLinkTransition::Group(_)
                | PendingCallLinkTransition::WaitingRoom(_)
                | PendingCallLinkTransition::RawEpoch { .. }
                | PendingCallLinkTransition::Terminated { .. }
                | PendingCallLinkTransition::Saturated => None,
            })
            .collect();
        // Suppress a roster that advances nothing replay would keep: an older roster can still
        // bring the first or a newer relay allocation, and a same-transaction one can complete
        // PIDs, both of which the registry accepts. Only an exact repeat of the same transaction
        // is redundant.
        // The allocation replay would end up holding, by the registry's own rule: the first
        // relay, then only a strictly newer one.
        let advances = |held: Option<&GroupCallRelay>, incoming: &GroupCallRelay| {
            held.is_none_or(|held| {
                incoming
                    .transaction_id
                    .is_some_and(|next| held.transaction_id.is_none_or(|previous| next > previous))
            })
        };
        let held_relay =
            retained
                .iter()
                .fold(None, |held, retained| match retained.relay.as_ref() {
                    Some(relay) if advances(held, relay) => Some(relay),
                    _ => held,
                });
        let advances_relay = update
            .relay
            .as_ref()
            .is_some_and(|incoming| advances(held_relay, incoming));
        let redundant = retained.iter().any(|retained| {
            retained.transaction_id > update.transaction_id
                || (retained.transaction_id == update.transaction_id && *retained == update)
        });
        if redundant && !advances_relay {
            return PendingCallLinkBuffer::Buffered;
        }
        if !state.can_buffer_transition(
            &update.call_id,
            PendingCallLinkTransition::group_heap_bytes(update),
        ) {
            state.mark_saturated(&update.call_id);
            return PendingCallLinkBuffer::Saturated;
        }
        state
            .transitions
            .entry(update.call_id.clone())
            .or_default()
            .push(PendingCallLinkTransition::Group(Box::new(update.clone())));
        PendingCallLinkBuffer::Buffered
    }

    /// Retain a creator-authenticated epoch that overtook publication of the call-link generation.
    #[cfg(test)]
    pub(crate) fn buffer_pending_call_link_epoch(
        &self,
        call_id: &str,
        call_creator: &Jid,
        sender: &Jid,
        transaction_id: u32,
        raw_epoch: &[u8],
    ) -> PendingCallLinkBuffer {
        self.buffer_pending_call_link_epoch_in_epoch(
            call_id,
            call_creator,
            sender,
            transaction_id,
            raw_epoch,
            None,
        )
        .unwrap_or(PendingCallLinkBuffer::NotPending)
    }

    /// [`Self::buffer_pending_call_link_epoch`] for a rekey read on connection `epoch`. `None`
    /// when that connection is gone: checked under the staging lock, which
    /// [`super::direct::disconnect`] also holds while it moves the epoch on, so a stale rekey can
    /// never land in a later connection's join.
    pub(crate) fn buffer_pending_call_link_epoch_in_epoch(
        &self,
        call_id: &str,
        call_creator: &Jid,
        sender: &Jid,
        transaction_id: u32,
        raw_epoch: &[u8],
        epoch: Option<u64>,
    ) -> Option<PendingCallLinkBuffer> {
        let mut state = self
            .pending_call_link_joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if epoch.is_some_and(|epoch| self.ensure_epoch(epoch).is_err()) {
            return None;
        }
        Some(self.buffer_pending_call_link_epoch_locked(
            &mut state,
            call_id,
            call_creator,
            sender,
            transaction_id,
            raw_epoch,
        ))
    }

    fn buffer_pending_call_link_epoch_locked(
        &self,
        state: &mut PendingCallLinkJoins,
        call_id: &str,
        call_creator: &Jid,
        sender: &Jid,
        transaction_id: u32,
        raw_epoch: &[u8],
    ) -> PendingCallLinkBuffer {
        if state.active == 0
            || call_id.is_empty()
            || !state.accepts(call_id)
            || sender.to_non_ad() != call_creator.to_non_ad()
            || self.call_registry.generation_of(call_id).is_some()
        {
            return PendingCallLinkBuffer::NotPending;
        }
        if state.is_saturated(call_id) {
            return PendingCallLinkBuffer::Saturated;
        }
        if state
            .transitions
            .get(call_id)
            .into_iter()
            .flatten()
            .rev()
            .find_map(|transition| match transition {
                PendingCallLinkTransition::RawEpoch {
                    call_creator: retained_creator,
                    sender: retained_sender,
                    transaction_id,
                    ..
                } if retained_creator == call_creator && retained_sender == sender => {
                    Some(*transaction_id)
                }
                _ => None,
            })
            .is_some_and(|retained| retained >= transaction_id)
        {
            return PendingCallLinkBuffer::Buffered;
        }
        if !state.can_buffer_transition(call_id, raw_epoch.len()) {
            state.mark_saturated(call_id);
            return PendingCallLinkBuffer::Saturated;
        }
        state
            .transitions
            .entry(call_id.to_string())
            .or_default()
            .push(PendingCallLinkTransition::RawEpoch {
                call_creator: call_creator.clone(),
                sender: sender.clone(),
                transaction_id,
                raw_epoch: Zeroizing::new(raw_epoch.to_vec()),
            });
        PendingCallLinkBuffer::Buffered
    }

    /// Mark a creator-authenticated call-link generation as ended before its ACK is registered.
    pub(crate) fn buffer_pending_call_link_terminate(
        &self,
        call_id: &str,
        call_creator: &Jid,
        sender: &Jid,
    ) -> PendingCallLinkBuffer {
        let mut state = self
            .pending_call_link_joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.active == 0
            || call_id.is_empty()
            || !state.accepts(call_id)
            || sender.to_non_ad() != call_creator.to_non_ad()
            || self.call_registry.generation_of(call_id).is_some()
        {
            return PendingCallLinkBuffer::NotPending;
        }
        if state.is_saturated(call_id) {
            return PendingCallLinkBuffer::Saturated;
        }
        if state
            .transitions
            .get(call_id)
            .into_iter()
            .flatten()
            .any(|transition| {
                matches!(
                    transition,
                    PendingCallLinkTransition::Terminated {
                        call_creator: retained_creator,
                        sender: retained_sender,
                    } if retained_creator == call_creator && retained_sender == sender
                )
            })
        {
            return PendingCallLinkBuffer::Buffered;
        }
        if !state.can_buffer_transition(call_id, 0) {
            state.mark_saturated(call_id);
            return PendingCallLinkBuffer::Saturated;
        }
        state
            .transitions
            .entry(call_id.to_string())
            .or_default()
            .push(PendingCallLinkTransition::Terminated {
                call_creator: call_creator.clone(),
                sender: sender.clone(),
            });
        PendingCallLinkBuffer::Buffered
    }

    /// Serialize a terminal control with publication of the call-link generation it targets.
    pub(crate) async fn retain_or_apply_pending_call_link_terminate(
        &self,
        call_id: &str,
        call_creator: &Jid,
        sender: &Jid,
        epoch: u64,
    ) -> bool {
        let _answer_transition = self.transition(call_id).lock_arc().await;
        // The lane can be busy across a reconnect; a terminate read on the old connection must
        // neither retain a control for nor remove a generation of the new one.
        if self.ensure_epoch(epoch).is_err() {
            return false;
        }
        let buffered = self.buffer_pending_call_link_terminate(call_id, call_creator, sender);
        if buffered.suppresses_dispatch() {
            return true;
        }
        let Some(generation) = self.call_registry.generation_of(call_id) else {
            return false;
        };
        // Only a call-link join's generation is this deferred terminate's to claim: a same-id
        // direct call registered while it waited answers to the ordinary terminate path.
        if !self
            .call_registry
            .is_call_link_if_current(call_id, generation)
            || !self.call_registry.group_creator_authorized_if_current(
                call_id,
                generation,
                call_creator,
                sender,
            )
        {
            return false;
        }
        self.call_registry.remove_if_current(call_id, generation)
    }

    /// Buffer a creator-authenticated waiting-room snapshot in the same ordered call-link
    /// transition stream as admission rosters.
    pub(crate) fn buffer_pending_call_link_waiting_room(
        &self,
        room: &WaitingRoom,
        sender: &Jid,
    ) -> PendingCallLinkBuffer {
        let mut state = self
            .pending_call_link_joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.call_registry.generation_of(&room.call_id).is_some()
            || state.active == 0
            || room.call_id.is_empty()
            || !state.accepts(&room.call_id)
            || room.link_token.is_empty()
            || sender.to_non_ad() != room.call_creator.to_non_ad()
        {
            return PendingCallLinkBuffer::NotPending;
        }
        if state.is_saturated(&room.call_id) {
            return PendingCallLinkBuffer::Saturated;
        }
        if state
            .media
            .as_ref()
            .is_some_and(|media| *media != room.media)
        {
            // Another stream's waiting room for the joined call: registration discards it, so
            // it must not spend the budget the joined stream's admission still needs.
            return PendingCallLinkBuffer::Buffered;
        }
        // Replay drops a snapshot no newer than one already applied, so retaining a duplicate or
        // an older one only spends the bounded buffer that a real admission may still need.
        if let Some(transaction_id) = room.transaction_id
            && state
                .transitions
                .get(&room.call_id)
                .into_iter()
                .flatten()
                .rev()
                .find_map(|transition| match transition {
                    PendingCallLinkTransition::WaitingRoom(retained)
                        if retained.call_creator == room.call_creator
                            && retained.media == room.media
                            && retained.link_token == room.link_token =>
                    {
                        retained.transaction_id
                    }
                    _ => None,
                })
                .is_some_and(|retained| retained >= transaction_id)
        {
            return PendingCallLinkBuffer::Buffered;
        }
        if !state.can_buffer_transition(
            &room.call_id,
            PendingCallLinkTransition::waiting_room_heap_bytes(room),
        ) {
            state.mark_saturated(&room.call_id);
            return PendingCallLinkBuffer::Saturated;
        }
        state
            .transitions
            .entry(room.call_id.clone())
            .or_default()
            .push(PendingCallLinkTransition::WaitingRoom(room.clone()));
        PendingCallLinkBuffer::Buffered
    }

    #[cfg(test)]
    pub(crate) async fn register_call_link_session(
        &self,
        session: CallSession,
        waiting_room: Option<WaitingRoom>,
        expected_media: CallLinkMedia,
        expected_token: &str,
    ) -> Result<u64, wacore::voip_control::group::GroupStateApply> {
        self.register_call_link_session_in_epoch(
            session,
            waiting_room,
            expected_media,
            expected_token,
            None,
        )
        .await
    }

    /// [`register_call_link_session`](Self::register_call_link_session), refusing (with
    /// `UnknownCall`, before touching the registry) when the connection changed since `epoch`: a
    /// join whose ACK arrived on the old connection must not replace an entry of the new one.
    pub(crate) async fn register_call_link_session_in_epoch(
        &self,
        session: CallSession,
        waiting_room: Option<WaitingRoom>,
        expected_media: CallLinkMedia,
        expected_token: &str,
        epoch: Option<u64>,
    ) -> Result<u64, wacore::voip_control::group::GroupStateApply> {
        let call_id = session.call_id.clone();
        let call_creator = session.call_creator.clone();
        let mut rekey_pending = session
            .group
            .as_ref()
            .is_some_and(|update| update.rekey_requested);
        // Share the stable call-id lane with every competing call registration. Once this join
        // inserts its generation, no re-offer can replace it until all staged admission state has
        // either committed to that generation or caused registration to fail.
        let _answer_transition = self.transition(&call_id).lock_arc().await;
        if epoch.is_some_and(|epoch| self.ensure_epoch(epoch).is_err()) {
            return Err(wacore::voip_control::group::GroupStateApply::UnknownCall);
        }
        let mut state = self
            .pending_call_link_joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.bind_call_id(&call_id);
        let saturated = state.is_saturated(&call_id);
        let staged = state.transitions.remove(&call_id).unwrap_or_default();
        if saturated {
            return Err(wacore::voip_control::group::GroupStateApply::InvalidSnapshot);
        }
        let generation = self.call_registry.insert_call_link_checked(session)?;
        if let Some(room) = waiting_room {
            let applied = self
                .call_registry
                .apply_waiting_room_if_current(room, generation);
            if applied != wacore::voip_control::group::GroupStateApply::Applied {
                self.call_registry.remove_if_current(&call_id, generation);
                return Err(applied);
            }
        }
        for transition in staged {
            match transition {
                PendingCallLinkTransition::Group(update)
                    if update.call_creator == call_creator
                        && update.media == expected_media.as_str() =>
                {
                    let mut update = *update;
                    update.rekey_requested |= rekey_pending;
                    let staged_rekey = update.rekey_requested;
                    match self.apply_pending_call_link_update(update, generation) {
                        wacore::voip_control::group::GroupStateApply::Applied => {
                            rekey_pending = staged_rekey;
                        }
                        wacore::voip_control::group::GroupStateApply::Stale => {}
                        rejected => {
                            self.call_registry.remove_if_current(&call_id, generation);
                            return Err(rejected);
                        }
                    }
                }
                PendingCallLinkTransition::WaitingRoom(room)
                    if room.call_creator == call_creator
                        && room.media == expected_media
                        && room.link_token == expected_token =>
                {
                    let applied = self
                        .call_registry
                        .apply_waiting_room_if_current(room, generation);
                    if !matches!(
                        applied,
                        wacore::voip_control::group::GroupStateApply::Applied
                            | wacore::voip_control::group::GroupStateApply::Stale
                    ) {
                        self.call_registry.remove_if_current(&call_id, generation);
                        return Err(applied);
                    }
                }
                PendingCallLinkTransition::RawEpoch {
                    call_creator: staged_creator,
                    sender,
                    transaction_id,
                    raw_epoch,
                } => {
                    if !self.call_registry.group_sender_authorized_if_current(
                        &call_id,
                        generation,
                        &staged_creator,
                        &sender,
                    ) {
                        continue;
                    }
                    if !self.call_registry.send_group_epoch_if_current(
                        &call_id,
                        generation,
                        transaction_id,
                        raw_epoch.to_vec(),
                    ) {
                        self.call_registry.remove_if_current(&call_id, generation);
                        return Err(wacore::voip_control::group::GroupStateApply::UnknownCall);
                    }
                }
                PendingCallLinkTransition::Terminated {
                    call_creator: staged_creator,
                    sender,
                } => {
                    if !self.call_registry.group_creator_authorized_if_current(
                        &call_id,
                        generation,
                        &staged_creator,
                        &sender,
                    ) {
                        continue;
                    }
                    self.call_registry.remove_if_current(&call_id, generation);
                    return Err(wacore::voip_control::group::GroupStateApply::InvalidSnapshot);
                }
                PendingCallLinkTransition::Saturated => {
                    self.call_registry.remove_if_current(&call_id, generation);
                    return Err(wacore::voip_control::group::GroupStateApply::InvalidSnapshot);
                }
                _ => {}
            }
        }
        Ok(generation)
    }

    fn apply_pending_call_link_update(
        &self,
        update: GroupCallUpdate,
        generation: u64,
    ) -> wacore::voip_control::group::GroupStateApply {
        self.call_registry
            .apply_group_update_if_current(update, generation)
    }
}
