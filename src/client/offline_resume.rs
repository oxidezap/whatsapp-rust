//! Pull-based offline backlog request loop.
//!
//! `WAWebOfflineHandler.processOfflinePreviewIb` handles the backlog preview.
//! The server announces it via `<ib><offline_preview count="N"/>`,
//! delivers a primer (~5 stanzas), and then waits for
//! `<ib><offline_batch count="200"/>` requests before sending more. Without
//! those requests the backlog is silently dropped after the primer.
//!
//! Uses the default batch size from `WAWebOfflineHandler`. The state machine
//! tracks its previous-batch-in-flight flag: the first arrival of the batch
//! schedules one continuation and the debounce coalesces staggered arrivals.
//!
//! Like `WAPullMode`, this waits for processing before pulling more. One
//! `outstanding` count covers requested stanzas through chat work and deferred
//! transport ACK delivery. Booking only when at most one batch is outstanding
//! gives both queues room for the next batch.

use portable_atomic::AtomicU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::FutureExt;
use log::{debug, warn};
use wacore_binary::Node;
use wacore_binary::builder::NodeBuilder;

use crate::client::Client;

/// Mirrors `WAWebOfflineHandler.DEFAULT_MAX_BATCH_SIZE`.
pub(crate) const BATCH_SIZE: u32 = 200;
pub(crate) const MAX_PULL_WINDOW: usize = 2 * BATCH_SIZE as usize;

// Two pulled batches must fit one chat's lane; see `CHAT_QUEUE_ITEMS`.
const _: () = assert!(crate::inbound_queue::CHAT_QUEUE_ITEMS >= MAX_PULL_WINDOW);

/// Mirrors `WAWebOfflineHandler`'s continuation debounce.
const REQUEST_DEBOUNCE: Duration = Duration::from_millis(100);

/// Mirrors `WAWebOfflineResumeConst.OFFLINE_STANZA_TIMEOUT_MS = 60000`: the
/// blocking resume manager arms a `ShiftTimer` on the first preview, shifts it
/// on every offline stanza, and on expiry completes the session itself.
const STANZA_INACTIVITY_TIMEOUT: Duration = Duration::from_secs(60);

/// One booked pull request's send budget: the first attempt plus retries at
/// doubling backoff from `SEND_RETRY_BACKOFF`. A transport failure poisons
/// the socket's encoder, so retrying forever on it cannot succeed; when the
/// budget is spent the pull is recorded as failed and a later preview or
/// watchdog window resends it, by which time a live socket may stand behind
/// the same generation. The booking is never remade: a resend asks for the
/// batch already counted in `outstanding`.
const SEND_ATTEMPTS: u32 = 4;
const SEND_RETRY_BACKOFF: Duration = Duration::from_millis(100);

/// What one preview did to the announcement of its generation.
/// `schedule_continuation` marks that this repeat revived an exhausted
/// drain and already marked one continuation pending for the caller to spawn.
/// `retry_failed_pull` marks that this repeat claimed one recorded failed
/// pull for the caller to resend; claiming it in the same transition is what
/// keeps two repeats from resending the same booked request twice.
pub(crate) enum PreviewNote {
    Started {
        announced: usize,
    },
    Accumulated {
        announced: usize,
        schedule_continuation: bool,
        retry_failed_pull: bool,
    },
    Stale,
}

#[derive(Default)]
pub(crate) struct OfflineBatchCoordinator {
    armed: AtomicBool,
    /// Pacing owned by the armed generation. `arm` swaps a fresh object in and
    /// `reset` takes it out, so a guard or arrival retired by a reconnect can
    /// only ever reach the object it was minted with.
    pacing: std::sync::Mutex<Option<Arc<Pacing>>>,
}

impl OfflineBatchCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&self) {
        // Disarm and retire under the slot lock. A claim either lands wholly
        // before this and is cleared, or finds nothing after it. Minted
        // guards keep their own `Arc` and settle the retired object.
        let mut slot = self.pacing.lock().unwrap_or_else(|p| p.into_inner());
        self.armed.store(false, Ordering::Release);
        *slot = None;
    }

    /// Disarm and report whether this call is the one that did it. The
    /// teardown paths use it as a once-guard for the interrupted-resume
    /// event, so a second teardown (or a `connect()` that follows one) stays
    /// silent.
    pub(crate) fn take_armed(&self) -> bool {
        self.armed.swap(false, Ordering::AcqRel)
    }

    #[cfg(test)]
    pub(crate) fn is_armed(&self) -> bool {
        self.armed.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn stanza_activity(&self) -> u64 {
        self.test_pacing().map_or(0, |p| p.stanza_activity())
    }

    #[cfg(test)]
    pub(crate) fn note_stanza_activity(&self) {
        if let Some(pacing) = self.test_pacing() {
            pacing.note_stanza_activity();
        }
    }

    #[cfg(test)]
    fn try_claim_inactive(&self, seen: u64) -> bool {
        self.test_pacing()
            .is_some_and(|p| p.try_claim_inactive(seen))
    }

    /// Arm the resume for `generation` and hand back the channel its parked
    /// requests are released on, for the one task that sends them. Test
    /// fixtures only: production previews go through `note_preview` and
    /// `claim_first_batch`.
    #[cfg(test)]
    fn arm(&self, generation: u64, total: usize) -> async_channel::Receiver<()> {
        let pacing = Arc::new(Pacing::new(generation, total));
        // The first request is booked with the arm: the primer that follows is
        // part of the batch it announces.
        pacing.book_first();
        // Set inner state first; `armed` is published last so readers that
        // observe armed=true also see the matching generation, pacing and
        // inflight.
        {
            let mut slot = self.pacing.lock().unwrap_or_else(|p| p.into_inner());
            *slot = Some(pacing.clone());
            self.armed.store(true, Ordering::Release);
        }
        pacing
            .take_receiver()
            .expect("arm hands out the release channel exactly once")
    }

    /// Record one preview against its generation announcement. The first
    /// preview creates pacing unbooked and unarmed. A repeat of the same
    /// generation always adds its count, however late it lands: the server
    /// announcing more backlog is the only signal that backlog exists, and
    /// dropping it would strand those stanzas until a reconnect. A repeat
    /// that revives an exhausted drain marks one continuation pending, and
    /// one that finds a recorded failed pull claims its resend. Either
    /// repeat shifts the inactivity window. Older generations are stale.
    pub(crate) fn note_preview(&self, generation: u64, total: usize) -> PreviewNote {
        let mut slot = self.pacing.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(pacing) = slot.as_ref() {
            if pacing.generation > generation {
                return PreviewNote::Stale;
            }
            if pacing.generation == generation {
                let pacing = Arc::clone(pacing);
                let note = {
                    let mut state = pacing.state();
                    if state.completing {
                        return PreviewNote::Stale;
                    }
                    // Revive an exhausted drain in the transition that adds
                    // the count. Restore the spent election slot and mark
                    // one continuation pending, unless a debounce is already
                    // pending to book the addition. A watchdog inactive
                    // claim is revoked here, in the same transition, so the
                    // watchdog's completion confirmation fails and the
                    // admitted backlog stays requestable.
                    let revives = (state.unbooked == 0 || state.inactive_claimed)
                        && state.first_booked
                        && total > 0;
                    state.inactive_claimed = false;
                    state.announced_total = state.announced_total.saturating_add(total);
                    state.unbooked = state.unbooked.saturating_add(total);
                    let mut schedule_continuation = false;
                    if revives {
                        let _ = pacing.prev_batch_inflight.compare_exchange(
                            false,
                            true,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                        if !state.continuation_pending {
                            state.continuation_pending = true;
                            schedule_continuation = true;
                        }
                    }
                    let retry_failed_pull = state.failed_pulls > 0;
                    if retry_failed_pull {
                        state.failed_pulls -= 1;
                    }
                    PreviewNote::Accumulated {
                        announced: state.announced_total,
                        schedule_continuation,
                        retry_failed_pull,
                    }
                };
                pacing.note_stanza_activity();
                return note;
            }
        }
        // A newer generation than the pacing in place, or none at all. Disarm
        // before replacing the slot so no reader can see the new pacing
        // through the old generation's armed flag.
        self.armed.store(false, Ordering::Release);
        let pacing = Arc::new(Pacing::new(generation, total));
        *slot = Some(pacing);
        PreviewNote::Started { announced: total }
    }

    /// Shift the inactivity window for a preview that adds no count, and
    /// report whether this generation has pacing to shift. A zero preview on
    /// a generation with none is the server announcing an empty backlog.
    pub(crate) fn note_preview_activity(&self, generation: u64) -> bool {
        let pacing = {
            let slot = self.pacing.lock().unwrap_or_else(|p| p.into_inner());
            slot.as_ref()
                .filter(|pacing| pacing.generation == generation)
                .cloned()
        };
        match pacing {
            Some(pacing) => {
                pacing.note_stanza_activity();
                true
            }
            None => false,
        }
    }

    /// Book the first batch of an already-noted `generation`, or `None` when
    /// nothing was noted for it, a newer generation owns the slot, a reset
    /// retired it, or it is already booked. Never creates pacing. The armed
    /// flag is published under the slot lock.
    fn claim_first_batch(&self, generation: u64) -> Option<async_channel::Receiver<()>> {
        let slot = self.pacing.lock().unwrap_or_else(|p| p.into_inner());
        let pacing = slot
            .as_ref()
            .filter(|pacing| pacing.generation == generation)?
            .clone();
        {
            let mut state = pacing.state();
            if state.first_booked {
                return None;
            }
            state.book();
            state.first_booked = true;
        }
        self.armed.store(true, Ordering::Release);
        drop(slot);
        pacing.take_receiver()
    }

    fn is_armed_for(&self, generation: u64) -> bool {
        self.current_pacing(generation).is_some()
    }

    /// The pacing of the connection this caller belongs to, or `None` when that
    /// connection is not the armed one. Handing out the `Arc` is what makes a
    /// stale caller harmless: it can only reach the generation it was minted
    /// for.
    fn current_pacing(&self, generation: u64) -> Option<Arc<Pacing>> {
        if !self.armed.load(Ordering::Acquire) {
            return None;
        }
        self.pacing
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .filter(|pacing| pacing.generation == generation)
            .cloned()
    }

    /// What a whole window without an offline stanza means, for the watchdog.
    pub(crate) fn settle_silent_drain(&self, generation: u64) -> SilentDrain {
        match self.current_pacing(generation) {
            Some(pacing) => pacing.settle_silent(),
            None => SilentDrain::Idle,
        }
    }

    #[cfg(test)]
    fn try_claim_first_arrival(&self) -> bool {
        self.test_pacing()
            .is_some_and(|p| p.try_claim_first_arrival())
    }

    #[cfg(test)]
    fn mark_batch_inflight(&self) {
        if let Some(pacing) = self.test_pacing() {
            pacing.mark_batch_inflight();
        }
    }

    /// Count one offline stanza the message handler is about to queue in a
    /// chat lane and return the guard that finishes it. `None` for anything the
    /// resume does not pace: an unarmed connection, or a live stanza.
    ///
    /// Every stanza the message handler receives is bound for a lane (messages,
    /// status broadcasts and durable group notifications alike), so the tag is
    /// not checked here; the receive path decides which stanzas come here.
    pub(crate) fn admit(
        &self,
        generation: u64,
        node: &wacore_binary::OwnedNodeRef,
    ) -> Option<OfflinePendingGuard> {
        node.get().get_attr("offline")?;
        Some(self.current_pacing(generation)?.track(Work::Booked))
    }

    /// A newsletter message can need a transport ACK and still enter a chat lane.
    pub(crate) fn track_extra_ack(
        &self,
        generation: u64,
        node: &wacore_binary::NodeRef<'_>,
    ) -> Option<OfflinePendingGuard> {
        node.get_attr("offline")?;
        Some(self.current_pacing(generation)?.track(Work::Additional))
    }

    #[cfg(test)]
    fn test_pacing(&self) -> Option<Arc<Pacing>> {
        if !self.armed.load(Ordering::Acquire) {
            return None;
        }
        self.pacing.lock().unwrap().as_ref().cloned()
    }

    #[cfg(test)]
    pub(crate) fn outstanding(&self) -> usize {
        self.test_pacing()
            .map_or(0, |pacing| pacing.state().outstanding)
    }

    #[cfg(test)]
    pub(crate) fn admitted(&self) -> usize {
        self.test_pacing()
            .map_or(0, |pacing| pacing.state().admitted)
    }

    #[cfg(test)]
    pub(crate) fn deferred(&self) -> bool {
        self.test_pacing()
            .is_some_and(|pacing| pacing.state().deferred)
    }

    #[cfg(test)]
    pub(crate) fn unbooked(&self) -> usize {
        self.test_pacing()
            .map_or(0, |pacing| pacing.state().unbooked)
    }

    #[cfg(test)]
    pub(crate) fn announced_total(&self) -> usize {
        self.test_pacing()
            .map_or(0, |pacing| pacing.state().announced_total)
    }

    #[cfg(test)]
    pub(crate) fn failed_pulls(&self) -> usize {
        self.test_pacing()
            .map_or(0, |pacing| pacing.state().failed_pulls)
    }

    #[cfg(test)]
    pub(crate) fn mark_failed_pull(&self) {
        if let Some(pacing) = self.test_pacing() {
            pacing.mark_failed_pull();
        }
    }

    #[cfg(test)]
    pub(crate) fn continuation_pending(&self) -> bool {
        self.test_pacing()
            .is_some_and(|pacing| pacing.state().continuation_pending)
    }
}

/// Backlog pacing for one connection generation (S2-S4).
///
/// One object per generation, one short `Mutex` and never held across an
/// `.await`: every decision that must not interleave with another — booking a
/// request, settling a finish, parking a continuation, releasing one, deciding
/// what a silent drain means — is a single transition. That is what makes the
/// cumulative bound exact and the deferred wakeup impossible to lose, in place
/// of separate counters that could be read and written a window apart.
pub(crate) struct Pacing {
    generation: u64,
    /// WA Web `$4`: true between sending a batch and observing the first
    /// stanza of that batch's response. CAS-gated so concurrent arrivals
    /// deterministically elect a single "first arrival" winner per cycle.
    prev_batch_inflight: AtomicBool,
    /// Stanza progress and newly booked requests shift the inactivity window.
    /// Comparing across a sleep avoids a clock read per stanza and lets the
    /// timeout fire within [timeout, 2 * timeout) after the last activity.
    stanza_activity: AtomicU64,
    state: std::sync::Mutex<PacingState>,
    /// The release channel's receiver, held here from creation until the
    /// first-batch claim hands it to the sender task. Creating the pacing in
    /// `note_preview`, before that claim, must not drop it: a closed channel
    /// would lose every parked release.
    start_receiver: std::sync::Mutex<Option<async_channel::Receiver<()>>>,
    /// One message per released request, for the generation's sender task.
    /// A channel rather than a client handle: whoever settles a finish (a lane
    /// worker, a queue being torn down) only signals, and a queued message
    /// carries nothing that ties it to the client, which a lane must not do
    /// where the client is not `Send`.
    released: async_channel::Sender<()>,
}

#[derive(Default)]
struct PacingState {
    /// Requested stanzas that have yet to finish, plus any transport ACKs
    /// tracked separately from their stanza's chat work.
    outstanding: usize,
    /// Preview stanzas no request has booked yet. Booking moves one batch from
    /// here to `outstanding`, so no request asks for more than was announced.
    unbooked: usize,
    /// Everything every accepted preview announced, booked or not. Booking
    /// moves stanzas out of `unbooked` and finishing settles them out of
    /// `outstanding`, so neither of those still holds the announcement once
    /// work has moved.
    announced_total: usize,
    /// Booked pull requests whose send budget was spent without the request
    /// leaving. Each one is still counted in `outstanding`; a resend claimed
    /// by a repeat preview or a watchdog window asks for that same batch
    /// again and books nothing new. Counted, not flagged, so two failed
    /// requests are owed two resends.
    failed_pulls: usize,
    /// The first batch has been booked. Set in the same transition that books
    /// it, so no second claim can book, or send, another.
    first_booked: bool,
    /// Offline work admitted locally, as opposed to silence from the server.
    admitted: usize,
    /// A continuation the gate had to park, owed to the finish that brings
    /// `outstanding` back to one batch.
    deferred: bool,
    /// A debounced continuation task is already scheduled and has not yet
    /// taken its reserve decision. Marked in the same transition that elects
    /// the task, cleared in the transition that reserves, so an arrival and
    /// a reviving preview cannot each spawn a competing debounce.
    continuation_pending: bool,
    /// The watchdog claimed a silent drain as inactive. A late preview
    /// revokes the claim in the same transition that admits its backlog,
    /// so accepted stanzas always remain requestable.
    inactive_claimed: bool,
    /// The watchdog confirmed completion after its inactive claim. Preview
    /// admission and this transition share the state lock: whichever lands
    /// first decides, and a preview after it is stale, never accepted into
    /// a drain that is already completing.
    completing: bool,
}

enum Work {
    Booked,
    Additional,
}

/// One continuation decision, taken as a single reservation.
enum Reservation {
    /// Booked; the caller sends the request.
    Request,
    /// Parked until processing catches up.
    Deferred,
    /// The preview has nothing left to ask for.
    Exhausted,
}

/// What a whole window of silence means for the drain.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SilentDrain {
    /// A booked pull never left: resend it instead of completing. The claim
    /// is taken in the same transition that decides it, so one failed pull
    /// is resent once per window, never by two windows at once.
    RetryPull,
    /// The drain is still owed work — stanzas in a lane, or announced
    /// backlog no request has booked yet: wait instead of completing.
    /// Completing here would suppress the continuation that backlog is
    /// waiting for and strand it until a reconnect.
    Waiting,
    /// Nothing is in a lane and nothing is left unbooked: the server
    /// stopped, and the resume completes.
    Idle,
}

impl Pacing {
    fn stanza_activity(&self) -> u64 {
        self.stanza_activity.load(Ordering::Acquire)
    }

    fn note_stanza_activity(&self) {
        self.stanza_activity.fetch_add(1, Ordering::AcqRel);
    }

    /// Claim a drain as inactive, but only if no stanza has arrived since
    /// `seen`. The claim lives in the pacing state, under the same lock
    /// preview admission takes: a late preview revokes it while admitting
    /// its backlog, and [`Self::confirm_inactive_completion`] then fails
    /// instead of completing over accepted stanzas.
    fn try_claim_inactive(&self, seen: u64) -> bool {
        if self.stanza_activity() != seen {
            return false;
        }
        let mut state = self.state();
        if self.stanza_activity() != seen || state.inactive_claimed || state.completing {
            return false;
        }
        state.inactive_claimed = true;
        true
    }

    /// Confirm an inactive claim into completion, as one transition with
    /// preview admission. `false` means a late preview revoked the claim
    /// (or backlog appeared) and the drain stays open.
    fn confirm_inactive_completion(&self) -> bool {
        let mut state = self.state();
        if !state.inactive_claimed {
            return false;
        }
        state.inactive_claimed = false;
        if state.unbooked > 0 || state.admitted > 0 || state.failed_pulls > 0 {
            return false;
        }
        state.completing = true;
        true
    }

    /// Try to claim the "first arrival of just-sent batch" slot. Atomically
    /// transitions prev_batch_inflight true → false. Only one concurrent
    /// caller per batch cycle succeeds.
    fn try_claim_first_arrival(&self) -> bool {
        self.prev_batch_inflight
            .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Republish "batch in flight" so the next stanza arrival can win the
    /// `try_claim_first_arrival` CAS.
    fn mark_batch_inflight(&self) {
        self.prev_batch_inflight.store(true, Ordering::Release);
    }

    fn new(generation: u64, total: usize) -> Self {
        // Unbounded: every release books its own request, so two releases
        // must never coalesce into one send.
        let (released, receiver) = async_channel::unbounded();
        Self {
            generation,
            stanza_activity: AtomicU64::new(0),
            prev_batch_inflight: AtomicBool::new(true),
            state: std::sync::Mutex::new(PacingState {
                unbooked: total,
                announced_total: total,
                ..PacingState::default()
            }),
            start_receiver: std::sync::Mutex::new(Some(receiver)),
            released,
        }
    }

    /// Hand the release channel to its one sender task. `None` once handed
    /// out, which is also what stops a second claim from spawning a second
    /// sender for the same generation.
    fn take_receiver(&self) -> Option<async_channel::Receiver<()>> {
        self.start_receiver
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// Hand a request a finish released to the sender task. A closed channel
    /// means the generation's task is gone, and so is the request's purpose.
    fn notify(&self, released: bool) -> bool {
        if released {
            let _ = self.released.try_send(());
        }
        released
    }

    /// The one lock every transition takes. A poisoned mutex still holds a
    /// consistent state, so recovery is the right answer here.
    fn state(&self) -> std::sync::MutexGuard<'_, PacingState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The first request of a drain, booked with the arm.
    #[cfg(test)]
    fn book_first(&self) {
        let mut state = self.state();
        if !state.first_booked {
            state.first_booked = true;
            state.book();
        }
    }

    /// Decide one continuation: check the gate and book the request as one
    /// transition, so a request is never sent unreserved. Test fixtures use
    /// it directly. Production debounced tasks take `reserve_after_debounce`.
    #[cfg(test)]
    fn reserve(&self) -> Reservation {
        let mut state = self.state();
        self.reserve_locked(&mut state)
    }

    /// The reserve decision a debounced continuation takes when it wakes.
    /// Clearing the pending mark and reserving are one transition, so a
    /// preview revival either lands before it and is booked by this task, or
    /// after it and marks the next task itself.
    fn reserve_after_debounce(&self) -> Reservation {
        let mut state = self.state();
        state.continuation_pending = false;
        self.reserve_locked(&mut state)
    }

    fn reserve_locked(&self, state: &mut PacingState) -> Reservation {
        if state.unbooked == 0 {
            return Reservation::Exhausted;
        }
        if state.outstanding > BATCH_SIZE as usize {
            state.deferred = true;
            return Reservation::Deferred;
        }
        state.book();
        self.note_stanza_activity();
        Reservation::Request
    }

    /// Mark one debounced continuation scheduled, or report that one already
    /// is. The marker and the election that spawns the task are one
    /// transition under the state lock.
    fn try_mark_continuation_pending(&self) -> bool {
        let mut state = self.state();
        if state.continuation_pending {
            return false;
        }
        state.continuation_pending = true;
        true
    }

    fn clear_continuation_pending(&self) {
        self.state().continuation_pending = false;
    }

    fn track(self: Arc<Self>, work: Work) -> OfflinePendingGuard {
        self.admit_work(work);
        OfflinePendingGuard { pacing: self }
    }

    fn admit_work(&self, work: Work) {
        let mut state = self.state();
        state.admitted += 1;
        state.outstanding += usize::from(matches!(work, Work::Additional));
    }

    /// Release a parked continuation if this completion opened the gate.
    fn finish_admitted(&self) -> bool {
        let released = {
            let mut state = self.state();
            state.settle_one();
            state.admitted = state.admitted.saturating_sub(1);
            self.release_deferred(&mut state)
        };
        self.notify(released)
    }

    fn release_deferred(&self, state: &mut PacingState) -> bool {
        let released = state.release_deferred();
        // Publish under the decision lock, before the final guard empties the
        // lane and before the release sender is even polled.
        if released {
            self.note_stanza_activity();
        }
        released
    }

    /// Record one booked pull request that never left, for a repeat preview
    /// or a watchdog window to resend.
    fn mark_failed_pull(&self) {
        let mut state = self.state();
        state.failed_pulls = state.failed_pulls.saturating_add(1);
    }

    /// Decide what a window without a single offline stanza means.
    ///
    /// Silence never settles what the server still owes: a late response is
    /// not an absent one, and booking another batch on top of it is exactly
    /// how a lane would be handed a third. While announced backlog is still
    /// unbooked the drain is not done either, however quiet the wire is —
    /// completing would suppress its continuation. A pull that never left
    /// is resent. Only with nothing admitted, nothing unbooked and no
    /// failed pull does the resume complete as it did before pacing.
    fn settle_silent(&self) -> SilentDrain {
        let mut state = self.state();
        if state.failed_pulls > 0 {
            state.failed_pulls -= 1;
            SilentDrain::RetryPull
        } else if state.admitted > 0 || state.unbooked > 0 {
            SilentDrain::Waiting
        } else {
            SilentDrain::Idle
        }
    }
}

impl PacingState {
    fn settle_one(&mut self) {
        self.outstanding = self.outstanding.saturating_sub(1);
    }

    /// Take one request's worth out of the preview — never more than is left.
    fn book(&mut self) {
        let booking = (BATCH_SIZE as usize).min(self.unbooked);
        self.unbooked -= booking;
        self.outstanding += booking;
    }

    /// Release a parked continuation if this finish brought the lane back
    /// within one batch. Decided under the same lock that parked it, so the
    /// finish that opens the gate can never miss it.
    fn release_deferred(&mut self) -> bool {
        if !self.deferred || self.outstanding > BATCH_SIZE as usize {
            return false;
        }
        self.deferred = false;
        if self.unbooked == 0 {
            // Everything announced is booked; the end marker ends the drain.
            return false;
        }
        self.book();
        true
    }
}

/// One offline stanza's claim on its generation's pacing (S3).
///
/// Follows the stanza through dispatch, a chat lane or transport ACK delivery.
/// Completion and cancellation both settle the guard.
pub(crate) struct OfflinePendingGuard {
    /// The generation's pacing object, not a counter: a guard retired by a
    /// reconnect can only ever settle what it was minted with.
    pacing: Arc<Pacing>,
}

impl Drop for OfflinePendingGuard {
    fn drop(&mut self) {
        // A release is sent by the generation's own task: a lane worker
        // finishing a message never waits on the socket for it.
        self.pacing.finish_admitted();
    }
}

/// Mirrors `WASmaxOutOfflineBatchRequest.makeBatchRequest`.
pub(crate) fn build_offline_batch_request(count: u32) -> Node {
    NodeBuilder::new("ib")
        .children([NodeBuilder::new("offline_batch")
            .attr("count", count.to_string())
            .build()])
        .build()
}

/// Claim the first batch and, only for the winning claim, start the release
/// sender and watchdog. Synchronous, so the send decision settles where the
/// preview was handled.
fn arm_preview(client: &Arc<Client>, generation: u64, total: usize) -> bool {
    let Some(released) = client.offline_batch.claim_first_batch(generation) else {
        return false;
    };
    spawn_release_sender(Arc::clone(client), generation, released);
    log::info!(
        target: "Client/OfflineResume",
        "Resume armed: total={}, requesting first batch of {}",
        total,
        BATCH_SIZE,
    );
    spawn_inactivity_watchdog(Arc::clone(client), generation, STANZA_INACTIVITY_TIMEOUT);
    true
}

/// Whether a first batch claimed for `generation` may still leave. Checked
/// when the detached send task runs, so a task delayed past a reconnect, a
/// reset, or the offline end marker sends nothing on the connection that
/// replaced its own.
fn first_batch_allowed(client: &Client, generation: u64) -> bool {
    client.connection_generation.load(Ordering::Acquire) == generation
        && client.offline_batch.is_armed_for(generation)
        && !completion_started(client, generation)
}

/// Whether completion of `generation` has started, published or still in
/// its finisher. The finish stamp holds `generation + 1` from the moment the
/// finisher is claimed, well before `offline_sync_completed` flips after
/// the tail commit, so checking only the flag would admit a preview into a
/// drain that is already ending.
pub(crate) fn completion_started(client: &Client, generation: u64) -> bool {
    client.offline_sync_completed.load(Ordering::Acquire)
        || client.offline_sync_finish_started.load(Ordering::Acquire) > generation
}

/// Called from `IbHandler` on `<ib><offline_preview count="N"/>` with N > 0.
/// Claims already-noted pacing synchronously and spawns only the send. The
/// second preview finds the batch booked and claims nothing.
pub(crate) fn spawn_first_batch(client: Arc<Client>, generation: u64, total: usize) {
    if completion_started(&client, generation) {
        return;
    }
    if !arm_preview(&client, generation, total) {
        return;
    }
    let runtime = client.runtime.clone();
    // Subscribed at the spawn, as the watchdog does, for this connection.
    let shutdown = client.connection_shutdown_signal();
    runtime
        .spawn(Box::pin(async move {
            send_pull_retrying(&client, generation, &shutdown, first_batch_allowed).await;
        }))
        .detach();
}

/// The same claim as `spawn_first_batch`, awaited inline. Test fixtures use
/// it to put a client in the armed state without a socket round trip.
#[cfg(test)]
pub(crate) async fn send_first_batch(client: Arc<Client>, total: usize) {
    let generation = client.connection_generation.load(Ordering::Acquire);
    // Fixtures reach the claim without the read loop tracker, so note first.
    let _ = client.offline_batch.note_preview(generation, total);
    if !arm_preview(&client, generation, total) {
        return;
    }
    // The claim already published prev_batch_inflight=true. Do NOT republish
    // after the await: an arrival (primer) processed concurrently with this
    // send may have legitimately won the CAS already, and republishing would
    // let a second arrival win again and schedule a duplicate continuation.
    // One attempt, no retry budget and no failed-pull record: fixtures arm
    // drains on clients with no socket, and the arming is what they are
    // after. Production first batches go through `spawn_first_batch`.
    let _ = send_batch(&client, generation, BATCH_SIZE).await;
}

/// WA Web's `ShiftTimer` (`WAWebBlockingOfflineResumeManager.$12`/`$13`): a
/// drain the server stops feeding is completed by the client rather than left
/// open, so consumers of the completion signal are never stranded on a stall.
/// Bounded by the connection generation, since a drain that ends with the
/// connection is reported as interrupted instead.
pub(crate) fn spawn_inactivity_watchdog(client: Arc<Client>, generation: u64, timeout: Duration) {
    let Some(pacing) = client.offline_batch.current_pacing(generation) else {
        return;
    };
    let runtime = client.runtime.clone();
    // Subscribed at the spawn, for the connection whose generation this
    // watchdog was armed with — subscribing inside the task would pick up
    // whatever notifier a teardown had already installed.
    let shutdown = client.connection_shutdown_signal();
    runtime
        .spawn(Box::pin(async move {
            let mut seen = pacing.stanza_activity();
            loop {
                // Raced rather than merely re-checked after waking: the window
                // is a minute long, so on a teardown this task otherwise stays
                // scheduled — holding the whole client graph alive through its
                // `Arc` — for up to that long after the connection it belongs
                // to is gone, once per connection. The checks below are
                // unchanged and still decide everything; this only stops the
                // waiting early.
                futures::select! {
                    _ = client.runtime.sleep(timeout).fuse() => {}
                    _ = wacore::runtime::wait_for_shutdown(&shutdown).fuse() => return,
                }
                if !client.offline_batch.is_armed_for(generation)
                    || client.connection_generation.load(Ordering::Acquire) != generation
                    || client.offline_sync_completed.load(Ordering::Acquire)
                {
                    return;
                }
                let current = pacing.stanza_activity();
                if current != seen {
                    seen = current;
                    continue;
                }
                // Silence alone does not mean the server gave up: the drain may
                // be waiting on local work that will release a parked request,
                // or on announced backlog no request has booked yet.
                // Completing it now would prevent that request from going out.
                // A pull that never left is resent instead. Decided before
                // the claim, so a drain that stays open is never left parked
                // on the inactive sentinel.
                match client.offline_batch.settle_silent_drain(generation) {
                    SilentDrain::RetryPull => {
                        resend_failed_pull(&client, generation).await;
                        seen = pacing.stanza_activity();
                        continue;
                    }
                    SilentDrain::Waiting => continue,
                    SilentDrain::Idle => {}
                }
                if !pacing.try_claim_inactive(seen) {
                    // A stanza arrived while this was deciding; the drain is
                    // alive after all, so give it another window.
                    seen = pacing.stanza_activity();
                    continue;
                }
                if !pacing.confirm_inactive_completion() {
                    // A late preview revoked the claim while admitting its
                    // backlog; that backlog remains requestable and the
                    // drain stays open for it.
                    seen = pacing.stanza_activity();
                    continue;
                }
                let processed = client
                    .offline_sync_metrics
                    .processed_messages
                    .load(Ordering::Acquire);
                log::warn!(
                    target: "Client/OfflineResume",
                    "No offline stanza for {:?}; completing the resume by timeout at {} item(s)",
                    timeout,
                    processed,
                );
                client
                    .complete_offline_sync_for_generation(
                        i32::try_from(processed).unwrap_or(i32::MAX),
                        generation,
                    )
                    .await;
                return;
            }
        }))
        .detach();
}

/// Called from `process_node` after the per-stanza `processed_messages` bump.
/// Drives the pull loop: the first stanza of every just-sent batch elects
/// itself via CAS and schedules the next batch (debounced 100ms).
pub(crate) fn on_offline_stanza_arrived(
    client: &Arc<Client>,
    generation: u64,
    pending: usize,
    lane_bound: bool,
) -> Option<OfflinePendingGuard> {
    let pacing = client.offline_batch.current_pacing(generation)?;
    pacing.note_stanza_activity();
    if pending != 0 && pacing.try_claim_first_arrival() {
        schedule_continuation(Arc::clone(client), generation);
    }
    // The lane mints its own guard when the message handler takes ownership.
    (!lane_bound).then(|| pacing.track(Work::Booked))
}

async fn send_batch(client: &Client, generation: u64, count: u32) -> Result<(), ()> {
    let node = build_offline_batch_request(count);
    // Bind the pull to this generation's socket: capture it first, then
    // verify the generation, so a reconnect swapping the socket cannot
    // place a booked pull on the replacement connection.
    let socket = client.get_noise_socket().map_err(|_| ())?;
    if client.connection_generation.load(Ordering::Acquire) != generation {
        return Err(());
    }
    if let Err(e) = client
        .send_node_on_socket_observed(node, None, socket)
        .await
    {
        warn!(
            target: "Client/OfflineResume",
            "Failed to send <ib><offline_batch count={}>: {:?}",
            count, e,
        );
        return Err(());
    }
    Ok(())
}

/// Send one already-booked pull request, retrying a failed send inside the
/// task that owns the booking. Exactly one task owns each booking — the
/// first-batch claim, a reservation, a deferred release — so retries here
/// can never double-send a booking a duplicate preview also claimed. Every
/// attempt rechecks that the request may still leave and shifts the
/// watchdog window, so a drain whose pull is being retried is not completed
/// behind the retry's back. When the budget is spent the pull is recorded
/// as failed for a repeat preview or a watchdog window to resend; the
/// booking itself is never remade.
async fn send_pull_retrying(
    client: &Client,
    generation: u64,
    shutdown: &wacore::runtime::ShutdownSignal,
    allowed: fn(&Client, u64) -> bool,
) {
    let mut backoff = SEND_RETRY_BACKOFF;
    for attempt in 1..=SEND_ATTEMPTS {
        if !allowed(client, generation) {
            return;
        }
        if let Some(pacing) = client.offline_batch.current_pacing(generation) {
            pacing.note_stanza_activity();
        }
        if send_batch(client, generation, BATCH_SIZE).await.is_ok() {
            return;
        }
        if attempt == SEND_ATTEMPTS {
            break;
        }
        futures::select! {
            _ = client.runtime.sleep(backoff).fuse() => {}
            _ = wacore::runtime::wait_for_shutdown(shutdown).fuse() => return,
        }
        backoff *= 2;
    }
    if let Some(pacing) = client.offline_batch.current_pacing(generation) {
        pacing.mark_failed_pull();
    }
}

/// Resend one recorded failed pull the caller already claimed, booking
/// nothing new. A resend that may not leave, or that fails again, is
/// recorded again for the next claim; a generation whose pacing is gone
/// has nothing left to record on.
async fn resend_failed_pull(client: &Client, generation: u64) {
    let Some(pacing) = client.offline_batch.current_pacing(generation) else {
        return;
    };
    if !continuation_allowed(client, generation) {
        pacing.mark_failed_pull();
        return;
    }
    // The resend's first arrival elects the next continuation, as any
    // batch request's does.
    pacing.note_stanza_activity();
    pacing.mark_batch_inflight();
    if send_batch(client, generation, BATCH_SIZE).await.is_err() {
        pacing.mark_failed_pull();
    }
}

/// Spawn the resend of one failed pull a repeat preview claimed in
/// `note_preview`. The tracker calls this only for that claimed transition.
pub(crate) fn spawn_failed_pull_retry(client: Arc<Client>, generation: u64) {
    let runtime = client.runtime.clone();
    runtime
        .spawn(Box::pin(async move {
            resend_failed_pull(&client, generation).await;
        }))
        .detach();
}

fn schedule_continuation(client: Arc<Client>, generation: u64) {
    let Some(pacing) = client.offline_batch.current_pacing(generation) else {
        return;
    };
    // One debounced task per generation. Arrivals and reviving previews
    // mark the same pending flag, so the loser spawns nothing.
    if !pacing.try_mark_continuation_pending() {
        return;
    }
    spawn_debounce(client, generation);
}

/// Spawn the debounced continuation task whose pending mark `note_preview`
/// already set when a preview revived an exhausted drain. The tracker calls
/// this only for that marked transition.
pub(crate) fn spawn_scheduled_continuation(client: Arc<Client>, generation: u64) {
    spawn_debounce(client, generation);
}

fn spawn_debounce(client: Arc<Client>, generation: u64) {
    let runtime = client.runtime.clone();
    // Subscribed at the spawn, as the watchdog does, for this connection.
    let shutdown = client.connection_shutdown_signal();
    runtime
        .spawn(Box::pin(async move {
            client.runtime.sleep(REQUEST_DEBOUNCE).await;
            let Some(pacing) = client.offline_batch.current_pacing(generation) else {
                return;
            };
            if !continuation_allowed(&client, generation) {
                pacing.clear_continuation_pending();
                return;
            }
            match pacing.reserve_after_debounce() {
                Reservation::Request => {
                    debug!(
                        target: "Client/OfflineResume",
                        "Continuation batch (count={})",
                        BATCH_SIZE,
                    );
                    send_continuation(&client, generation, &shutdown).await;
                }
                // Parked under the lock that settles finishes, so the finish
                // that opens the gate always sees it. Nothing here waits.
                Reservation::Deferred => debug!(
                    target: "Client/OfflineResume",
                    "Continuation batch (count={}) deferred until inbound work catches up",
                    BATCH_SIZE,
                ),
                // Everything the preview announced is already booked; only the
                // end marker (or the watchdog) has anything left to do.
                Reservation::Exhausted => {}
            }
        }))
        .detach();
}

/// What every continuation send starts with: the resume must still be this
/// connection's, and that connection must still be draining. Completion
/// counts from its finish stamp, not only from publication, so neither the
/// debounce wake nor a deferred release sends while the finisher runs.
fn continuation_allowed(client: &Client, generation: u64) -> bool {
    client.offline_batch.is_armed_for(generation)
        && client.connection_generation.load(Ordering::Acquire) == generation
        && !completion_started(client, generation)
        && !client
            .inbound_queues
            .get()
            .is_some_and(|queues| queues.draining.load(Ordering::Acquire))
}

async fn send_continuation(
    client: &Client,
    generation: u64,
    shutdown: &wacore::runtime::ShutdownSignal,
) {
    let Some(pacing) = client.offline_batch.current_pacing(generation) else {
        return;
    };
    // A request waiting on the socket needs its response window already open.
    // Touch only its generation, and publish inflight before the await so an
    // arrival during the send cannot be overwritten by its completion.
    pacing.note_stanza_activity();
    pacing.mark_batch_inflight();
    send_pull_retrying(client, generation, shutdown, continuation_allowed).await;
}

/// The generation's one sender of parked requests: each message on `released`
/// is a request a finish already booked when it opened the gate. Ends with the
/// connection, or once the generation's pacing is gone and nothing can release
/// another.
fn spawn_release_sender(
    client: Arc<Client>,
    generation: u64,
    released: async_channel::Receiver<()>,
) {
    let runtime = client.runtime.clone();
    // Subscribed at the spawn, as the watchdog does, for this connection.
    let shutdown = client.connection_shutdown_signal();
    runtime
        .spawn(Box::pin(async move {
            loop {
                futures::select! {
                    message = released.recv().fuse() => if message.is_err() {
                        return;
                    },
                    _ = wacore::runtime::wait_for_shutdown(&shutdown).fuse() => return,
                }
                if !continuation_allowed(&client, generation) {
                    return;
                }
                debug!(
                    target: "Client/OfflineResume",
                    "Deferred continuation batch (count={}) after inbound work caught up",
                    BATCH_SIZE,
                );
                send_continuation(&client, generation, &shutdown).await;
            }
        }))
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    async fn gated_client() -> (
        Arc<Client>,
        async_channel::Receiver<()>,
        async_channel::Sender<()>,
    ) {
        struct GatedTransport {
            started: async_channel::Sender<()>,
            release: async_channel::Receiver<()>,
        }
        #[async_trait::async_trait]
        impl crate::transport::Transport for GatedTransport {
            async fn send(&self, _: bytes::Bytes) -> Result<(), crate::transport::TransportError> {
                self.started.send(()).await?;
                self.release.recv().await?;
                Ok(())
            }
            async fn disconnect(&self) {}
        }
        let (client, _) = crate::test_utils::create_iq_test_client().await;
        let (started_tx, started) = async_channel::bounded(1);
        let (release, release_rx) = async_channel::bounded(1);
        let transport = Arc::new(GatedTransport {
            started: started_tx,
            release: release_rx,
        });
        *client.noise_socket.lock().unwrap() = Some(Arc::new(crate::socket::NoiseSocket::new(
            client.runtime.clone(),
            transport,
            wacore::handshake::NoiseCipher::new(&[0; 32]).unwrap(),
            wacore::handshake::NoiseCipher::new(&[0; 32]).unwrap(),
        )));
        (client, started, release)
    }

    #[tokio::test]
    async fn offline_ack_remains_outstanding_while_the_transport_write_is_pending() {
        let (client, started, release) = gated_client().await;
        let generation = client.connection_generation.load(Ordering::Acquire);
        let _requests = client.offline_batch.arm(generation, 1);
        let metrics = &client.offline_sync_metrics;
        metrics.total_messages.store(1, Ordering::Release);
        metrics.active.store(true, Ordering::Release);
        let receipt = NodeBuilder::new("receipt")
            .attr("from", "120363000000042@g.us")
            .attr("id", "pending-offline-ack")
            .attr("offline", "1")
            .build();
        client
            .process_node(crate::test_utils::node_to_owned_ref(&receipt))
            .await;

        started.recv().await.unwrap();
        assert_eq!(client.offline_batch.outstanding(), 1);
        release.send(()).await.unwrap();
        client
            .outbound_flush
            .flush(&*client.runtime, Duration::from_secs(5))
            .await;
        assert_eq!(client.offline_batch.outstanding(), 0);
    }

    #[tokio::test]
    async fn offline_newsletter_pacing_holds_until_its_ack_write_completes() {
        let (client, started, release) = gated_client().await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "15550000001@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        let generation = client.connection_generation.load(Ordering::Acquire);
        let _requests = client.offline_batch.arm(generation, 1);
        let metrics = &client.offline_sync_metrics;
        metrics.total_messages.store(1, Ordering::Release);
        metrics.active.store(true, Ordering::Release);

        let mut message = waproto::whatsapp::Message::default();
        message.conversation = Some("offline newsletter".to_string());
        let node = crate::test_utils::node_to_owned_ref(
            &NodeBuilder::new("message")
                .attr("from", "120363000000042@newsletter")
                .attr("id", "NL-OFFLINE-1")
                .attr("t", "1700000000")
                .attr("offline", "1")
                .children([NodeBuilder::new("plaintext")
                    .bytes(waproto::codec::message_to_vec(&message))
                    .build()])
                .build(),
        );
        client.process_node(node).await;

        // The gated write starting proves the lane enqueued its ack. The
        // booked stanza settles in the lane, but its ack guard stays
        // outstanding until the write returns.
        tokio::time::timeout(Duration::from_secs(5), started.recv())
            .await
            .expect("newsletter ack write must start")
            .unwrap();
        crate::test_utils::poll_until("lane admission settles behind the gated ack", || {
            client.offline_batch.outstanding() == 1 && client.offline_batch.admitted() == 1
        })
        .await;
        release.send(()).await.unwrap();
        assert_eq!(
            client
                .outbound_flush
                .flush(&*client.runtime, Duration::from_secs(5))
                .await,
            crate::flush_scope::DrainOutcome::Completed
        );
        assert_eq!(client.offline_batch.outstanding(), 0);
        assert_eq!(client.offline_batch.admitted(), 0);
    }

    #[tokio::test]
    async fn a_continuation_waiting_on_the_socket_keeps_its_watchdog_window() {
        let (client, started, release) = gated_client().await;
        let generation = client.connection_generation.load(Ordering::Acquire);
        client.offline_batch.arm(generation, 1_000);
        assert!(client.offline_batch.try_claim_first_arrival());
        let seen = client.offline_batch.stanza_activity();
        let send_client = client.clone();
        let shutdown = client.connection_shutdown_signal();
        let sender =
            tokio::spawn(
                async move { send_continuation(&send_client, generation, &shutdown).await },
            );
        started.recv().await.unwrap();
        let activity = client.offline_batch.stanza_activity();
        assert!(
            client.offline_batch.try_claim_first_arrival(),
            "the response may arrive before the send finishes"
        );
        release.send(()).await.unwrap();
        sender.await.unwrap();
        assert_ne!(
            activity, seen,
            "the watchdog must see the request before the socket answers"
        );
        assert!(
            !client.offline_batch.try_claim_first_arrival(),
            "send completion must not republish an arrival already claimed"
        );
    }

    #[tokio::test]
    async fn an_old_send_cannot_shift_the_replacement_resumes_watchdog() {
        let (client, started, release) = gated_client().await;
        let generation = client.connection_generation.load(Ordering::Acquire);
        client.offline_batch.arm(generation, 1_000);
        let send_client = client.clone();
        let shutdown = client.connection_shutdown_signal();
        let sender =
            tokio::spawn(
                async move { send_continuation(&send_client, generation, &shutdown).await },
            );
        started.recv().await.unwrap();
        client.offline_batch.reset();
        client.set_generation_for_test(generation + 1, Ordering::Release);
        client.offline_batch.arm(generation + 1, 1_000);
        let seen = client.offline_batch.stanza_activity();
        release.send(()).await.unwrap();
        sender.await.unwrap();
        assert_eq!(
            client.offline_batch.stanza_activity(),
            seen,
            "the retired send must leave the new timer alone"
        );
    }

    #[test]
    fn a_deferred_release_shifts_activity_before_its_sender_is_polled() {
        let coord = OfflineBatchCoordinator::new();
        let released = coord.arm(7, 1_000);
        let pacing = coord.current_pacing(7).unwrap();
        assert!(matches!(pacing.reserve(), Reservation::Request));
        assert!(matches!(pacing.reserve(), Reservation::Deferred));
        for _ in 0..400 {
            pacing.admit_work(Work::Booked);
        }
        let seen = coord.stanza_activity();
        for _ in 0..400 {
            pacing.finish_admitted();
        }
        assert!(
            released.try_recv().is_ok(),
            "the third request is ready, but no sender has polled it"
        );
        assert_eq!(
            coord.outstanding(),
            200,
            "silence must not forgive the booked response"
        );
        assert!(
            !coord.try_claim_inactive(seen),
            "booking the release must invalidate the watchdog's stale observation"
        );
    }

    #[test]
    fn batch_request_stanza_shape() {
        let node = build_offline_batch_request(200);
        assert_eq!(node.tag.as_ref(), "ib");
        let children = node.children().expect("ib must have children");
        assert_eq!(children.len(), 1);
        let inner = &children[0];
        assert_eq!(inner.tag.as_ref(), "offline_batch");
        let count = inner
            .attrs
            .get("count")
            .map(|v| v.as_str().into_owned())
            .expect("count attr present");
        assert_eq!(count, "200");
    }

    #[test]
    fn first_arrival_cas_is_exclusive() {
        let c = OfflineBatchCoordinator::new();
        c.arm(7, 1_000);
        c.mark_batch_inflight();
        assert!(c.try_claim_first_arrival(), "first caller wins");
        assert!(
            !c.try_claim_first_arrival(),
            "subsequent callers in same cycle fail"
        );
        c.mark_batch_inflight();
        assert!(
            c.try_claim_first_arrival(),
            "new cycle: another first arrival wins"
        );
    }

    #[test]
    fn arm_publishes_first_batch_inflight() {
        let c = OfflineBatchCoordinator::new();
        assert!(!c.is_armed_for(42));
        c.arm(42, 1_000);
        assert!(c.is_armed_for(42));
        assert!(!c.is_armed_for(43), "stale generation must not be armed");
        assert!(
            c.try_claim_first_arrival(),
            "first stanza after arm wins CAS"
        );
        assert!(
            !c.try_claim_first_arrival(),
            "duplicate arrival in same cycle loses"
        );
    }

    /// A repeat preview adds to the announcement however late it lands:
    /// there is no accumulation window to fall out of, and no repeat can
    /// claim another first batch.
    #[test]
    fn repeated_previews_always_accumulate() {
        let coord = OfflineBatchCoordinator::new();
        assert!(matches!(
            coord.note_preview(7, 1_000),
            PreviewNote::Started { announced: 1_000 }
        ));
        let _released = coord
            .claim_first_batch(7)
            .expect("the first preview claims the first batch");
        assert_eq!(coord.outstanding(), 200);
        assert_eq!(coord.unbooked(), 800);

        assert!(matches!(
            coord.note_preview(7, 400),
            PreviewNote::Accumulated {
                announced: 1_400,
                schedule_continuation: false,
                retry_failed_pull: false
            }
        ));
        assert_eq!(coord.announced_total(), 1_400);
        assert_eq!(
            coord.unbooked(),
            1_200,
            "the added count joins the unbooked remainder"
        );
        assert_eq!(coord.outstanding(), 200, "nothing is rebooked");

        let activity = coord.stanza_activity();
        assert!(matches!(
            coord.note_preview(7, 400),
            PreviewNote::Accumulated {
                announced: 1_800,
                schedule_continuation: false,
                retry_failed_pull: false
            }
        ));
        assert_eq!(coord.announced_total(), 1_800);
        assert_eq!(coord.unbooked(), 1_600);
        assert_eq!(coord.outstanding(), 200, "still nothing rebooked");
        assert!(
            coord.stanza_activity() > activity,
            "a repeat shifts the inactivity window"
        );
        assert!(
            coord.claim_first_batch(7).is_none(),
            "no repeat preview claims a second first batch"
        );
    }

    /// An exhausted initial booking spends the first-arrival election. A
    /// repeat preview that adds the first unbooked backlog since then must
    /// restore eligibility and mark exactly one continuation, without
    /// claiming a second first batch or rebooking settled work.
    #[test]
    fn an_exhausted_drain_revives_when_a_preview_adds_backlog() {
        let coord = OfflineBatchCoordinator::new();
        assert!(matches!(
            coord.note_preview(7, 2),
            PreviewNote::Started { announced: 2 }
        ));
        assert!(coord.claim_first_batch(7).is_some());
        assert_eq!(coord.outstanding(), 2);
        let pacing = coord.current_pacing(7).expect("armed");

        // The first arrival elects the continuation and its debounce finds
        // nothing unbooked. The election is spent.
        assert!(pacing.try_claim_first_arrival());
        assert!(pacing.try_mark_continuation_pending());
        assert!(matches!(
            pacing.reserve_after_debounce(),
            Reservation::Exhausted
        ));
        assert!(!pacing.try_claim_first_arrival(), "the election is spent");

        assert!(matches!(
            coord.note_preview(7, 400),
            PreviewNote::Accumulated {
                announced: 402,
                schedule_continuation: true,
                retry_failed_pull: false
            }
        ));
        assert!(
            coord.claim_first_batch(7).is_none(),
            "revival is a continuation, not a second first batch"
        );
        assert_eq!(coord.announced_total(), 402);
        assert_eq!(coord.unbooked(), 400);
        assert_eq!(
            coord.outstanding(),
            2,
            "the added backlog is not booked until the continuation decides"
        );

        // Eligibility is restored, so the next arrival can elect again.
        assert!(pacing.try_claim_first_arrival());
        assert!(matches!(
            coord.note_preview(7, 10),
            PreviewNote::Accumulated {
                announced: 412,
                schedule_continuation: false,
                retry_failed_pull: false
            }
        ));
        assert!(matches!(
            pacing.reserve_after_debounce(),
            Reservation::Request
        ));
        assert_eq!(coord.outstanding(), 202);
        assert_eq!(coord.unbooked(), 210);
    }

    /// The same revival arriving while the original debounce is still
    /// pending marks no second task. That pending task books the added
    /// backlog when it wakes.
    #[test]
    fn a_preview_added_while_a_debounce_is_pending_books_once() {
        let coord = OfflineBatchCoordinator::new();
        assert!(matches!(
            coord.note_preview(7, 2),
            PreviewNote::Started { announced: 2 }
        ));
        assert!(coord.claim_first_batch(7).is_some());
        let pacing = coord.current_pacing(7).expect("armed");
        assert!(pacing.try_claim_first_arrival());
        assert!(pacing.try_mark_continuation_pending());

        assert!(matches!(
            coord.note_preview(7, 400),
            PreviewNote::Accumulated {
                announced: 402,
                schedule_continuation: false,
                retry_failed_pull: false
            }
        ));
        assert!(matches!(
            pacing.reserve_after_debounce(),
            Reservation::Request
        ));
        assert_eq!(coord.outstanding(), 202);
        assert_eq!(coord.unbooked(), 200);
    }

    /// Two previews handled at once still claim exactly one first batch, and
    /// the announcement holds both counts whichever order they land in.
    #[test]
    fn concurrent_previews_claim_exactly_one_first_batch() {
        let coord = Arc::new(OfflineBatchCoordinator::new());
        let line_up = Arc::new(Barrier::new(2));
        let claims = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..2 {
                let coord = Arc::clone(&coord);
                let line_up = Arc::clone(&line_up);
                handles.push(scope.spawn(move || {
                    line_up.wait();
                    let _ = coord.note_preview(7, 500);
                    coord.claim_first_batch(7).is_some()
                }));
            }
            handles
                .into_iter()
                .map(|handle| usize::from(handle.join().expect("preview thread")))
                .sum::<usize>()
        });
        assert_eq!(claims, 1, "exactly one caller sends the first batch");
        assert_eq!(coord.announced_total(), 1_000);
        assert_eq!(coord.outstanding(), 200);
        assert_eq!(coord.unbooked(), 800);
    }

    /// A preview carrying an older generation than the one armed cannot add
    /// to its announcement or claim its first batch. A newer generation
    /// starts over cleanly.
    #[test]
    fn a_stale_generation_preview_leaves_the_live_announcement_alone() {
        let coord = OfflineBatchCoordinator::new();
        assert!(matches!(
            coord.note_preview(9, 1_000),
            PreviewNote::Started { announced: 1_000 }
        ));
        assert!(coord.claim_first_batch(9).is_some());

        assert!(matches!(coord.note_preview(7, 500), PreviewNote::Stale));
        assert!(coord.claim_first_batch(7).is_none());
        assert_eq!(coord.announced_total(), 1_000);
        assert_eq!(coord.outstanding(), 200);

        assert!(matches!(
            coord.note_preview(10, 400),
            PreviewNote::Started { announced: 400 }
        ));
        assert!(coord.claim_first_batch(10).is_some());
        assert_eq!(coord.announced_total(), 400);
        assert_eq!(coord.outstanding(), 200);
    }

    /// A first send that fails keeps its booking and retries inside its own
    /// task's budget; a duplicate preview during that budget claims no
    /// parallel resend. Once the budget is spent the pull is recorded as
    /// failed, and the next repeat preview claims exactly one resend of the
    /// same booking. A delayed preview from the retired generation sends
    /// nothing on the new one, which claims its own first batch.
    #[tokio::test]
    async fn a_failed_first_send_retries_then_resends_on_a_repeat_preview() {
        struct FlakyTransport {
            sends: Arc<std::sync::atomic::AtomicUsize>,
            failing: Arc<AtomicBool>,
        }
        #[async_trait::async_trait]
        impl crate::transport::Transport for FlakyTransport {
            async fn send(&self, _: bytes::Bytes) -> Result<(), crate::transport::TransportError> {
                self.sends.fetch_add(1, Ordering::AcqRel);
                if self.failing.load(Ordering::Acquire) {
                    Err(std::io::Error::other("synthetic send failure").into())
                } else {
                    Ok(())
                }
            }
            async fn disconnect(&self) {}
        }
        let (client, _) = crate::test_utils::create_iq_test_client().await;
        client.enter_drain_mode_for_tests();
        let sends = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let failing = Arc::new(AtomicBool::new(true));
        // A failed send poisons the installed socket's encoder, so a resend
        // that can succeed installs a fresh socket over the same transport.
        let install = || {
            *client.noise_socket.lock().unwrap() = Some(Arc::new(crate::socket::NoiseSocket::new(
                client.runtime.clone(),
                Arc::new(FlakyTransport {
                    sends: Arc::clone(&sends),
                    failing: Arc::clone(&failing),
                }),
                wacore::handshake::NoiseCipher::new(&[0; 32]).unwrap(),
                wacore::handshake::NoiseCipher::new(&[0; 32]).unwrap(),
            )));
            client.set_connected_for_test(true);
        };
        install();
        let generation = client.connection_generation.load(Ordering::Acquire);

        // The tracker notes the preview before the handler claims it. These
        // fixtures drive the claim directly, so note first.
        let _ = client.offline_batch.note_preview(generation, 1_000);
        spawn_first_batch(Arc::clone(&client), generation, 1_000);
        crate::test_utils::poll_until("the first batch send to be attempted", || {
            sends.load(Ordering::Acquire) == 1
        })
        .await;
        assert_eq!(
            client.offline_batch.outstanding(),
            200,
            "the failed send keeps its booking"
        );

        // A duplicate preview while the retry budget is still running adds
        // its count but claims no resend of its own: the booking's one task
        // is already retrying it.
        let note = client.offline_batch.note_preview(generation, 400);
        assert!(matches!(
            note,
            PreviewNote::Accumulated {
                announced: 1_400,
                retry_failed_pull: false,
                ..
            }
        ));
        spawn_first_batch(Arc::clone(&client), generation, 400);
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            sends.load(Ordering::Acquire),
            1,
            "a duplicate preview does not resend the first batch in parallel"
        );
        assert_eq!(client.offline_batch.outstanding(), 200);

        // The budget spends itself against the poisoned socket and the pull
        // is recorded as failed, still booked exactly once.
        crate::test_utils::poll_until("the failed pull to be recorded", || {
            client.offline_batch.failed_pulls() == 1
        })
        .await;
        assert_eq!(client.offline_batch.outstanding(), 200);

        // A live socket stands behind the generation again. The next repeat
        // preview claims the recorded pull and resends the same booking.
        failing.store(false, Ordering::Release);
        install();
        let note = client.offline_batch.note_preview(generation, 10);
        assert!(matches!(
            note,
            PreviewNote::Accumulated {
                retry_failed_pull: true,
                ..
            }
        ));
        spawn_failed_pull_retry(Arc::clone(&client), generation);
        crate::test_utils::poll_until("the claimed resend to leave", || {
            sends.load(Ordering::Acquire) == 2
        })
        .await;
        assert_eq!(
            client.offline_batch.outstanding(),
            200,
            "the resend books nothing new"
        );
        assert_eq!(client.offline_batch.failed_pulls(), 0);
        let note = client.offline_batch.note_preview(generation, 10);
        assert!(
            matches!(
                note,
                PreviewNote::Accumulated {
                    retry_failed_pull: false,
                    ..
                }
            ),
            "the claimed pull is not resent twice"
        );

        client.offline_batch.reset();
        client.set_generation_for_test(generation + 1, Ordering::Release);
        let _ = client.offline_batch.note_preview(generation, 1_000);
        spawn_first_batch(Arc::clone(&client), generation, 1_000);
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            sends.load(Ordering::Acquire),
            2,
            "a delayed old-generation preview sends nothing"
        );
        install();
        let _ = client.offline_batch.note_preview(generation + 1, 1_000);
        spawn_first_batch(Arc::clone(&client), generation + 1, 1_000);
        crate::test_utils::poll_until("the new generation's first batch send", || {
            sends.load(Ordering::Acquire) == 3
        })
        .await;
    }

    /// The detached send task rechecks its generation when it runs. Retiring
    /// the generation between the claim and the task's first poll, with no
    /// await in between for the task to run on, leaves the socket untouched.
    #[tokio::test]
    async fn a_first_batch_task_delayed_past_reconnect_sends_nothing() {
        let (client, started, release) = gated_client().await;
        client.enter_drain_mode_for_tests();
        let generation = client.connection_generation.load(Ordering::Acquire);
        let _ = client.offline_batch.note_preview(generation, 1_000);
        spawn_first_batch(Arc::clone(&client), generation, 1_000);

        client.offline_batch.reset();
        client.set_generation_for_test(generation + 1, Ordering::Release);
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            started.len(),
            0,
            "the retired generation's send never reached the socket"
        );

        let _ = client.offline_batch.note_preview(generation + 1, 1_000);
        spawn_first_batch(Arc::clone(&client), generation + 1, 1_000);
        tokio::time::timeout(Duration::from_secs(5), started.recv())
            .await
            .expect("the new generation's first batch is sent")
            .unwrap();
        release.send(()).await.unwrap();
    }

    #[test]
    fn reset_disarms_and_clears_inflight() {
        let c = OfflineBatchCoordinator::new();
        c.arm(7, 1_000);
        c.reset();
        assert!(!c.is_armed_for(7));
        assert!(
            !c.try_claim_first_arrival(),
            "reset must leave prev_batch_inflight=false"
        );
        assert!(
            c.current_pacing(7).is_none(),
            "reset must retire the pacing object"
        );
    }

    async fn armed_client(generation: u64, total: usize) -> Arc<Client> {
        let client = crate::test_utils::create_test_client().await;
        client.offline_batch.arm(generation, total);
        client
    }

    fn offline_message_node() -> Arc<wacore_binary::OwnedNodeRef> {
        crate::test_utils::node_to_owned_ref(
            &NodeBuilder::new("message")
                .attr("from", "120363000000000042@g.us")
                .attr("id", "OFFLINE-1")
                .attr("offline", "1")
                .build(),
        )
    }

    /// S2: the gate opens exactly while what the last requests still owe fits
    /// one batch, and the check books the new request in the same transition.
    #[tokio::test]
    async fn the_gate_books_one_request_while_the_last_ones_fit_a_batch() {
        let client = armed_client(7, 1_000).await;
        let coord = &client.offline_batch;
        assert_eq!(
            coord.outstanding(),
            BATCH_SIZE as usize,
            "the first request is booked with the arm"
        );
        let pacing = coord.current_pacing(7).expect("armed");

        assert!(
            matches!(pacing.reserve(), Reservation::Request),
            "one batch outstanding still fits another"
        );
        assert_eq!(coord.outstanding(), 2 * BATCH_SIZE as usize);
        assert!(
            matches!(pacing.reserve(), Reservation::Deferred),
            "two batches is where a request has to wait"
        );
        assert_eq!(
            coord.outstanding(),
            2 * BATCH_SIZE as usize,
            "a parked request books nothing"
        );
    }

    /// The preview clamps every booking, so a request never asks for more than
    /// the server announced and nothing is left parked once it is all booked.
    #[tokio::test]
    async fn a_request_never_books_more_than_the_preview_announced() {
        let client = armed_client(7, 3).await;
        let coord = &client.offline_batch;
        assert_eq!(coord.outstanding(), 3, "three items, not a whole batch");
        let pacing = coord.current_pacing(7).expect("armed");
        assert!(matches!(pacing.reserve(), Reservation::Exhausted));
        assert_eq!(coord.outstanding(), 3);
    }

    /// S3, blocker (3) as a named regression: a guard is bound to the pacing
    /// object it was minted with, so a reconnect cannot make it settle the
    /// live generation's counters.
    #[tokio::test]
    async fn a_stale_admission_guard_leaves_the_new_generations_pacing_alone() {
        let client = armed_client(7, 1_000).await;
        let node = offline_message_node();
        let stale = client
            .offline_batch
            .admit(7, &node)
            .expect("armed for generation 7");
        assert_eq!(client.offline_batch.admitted(), 1);

        client.offline_batch.reset();
        client.offline_batch.arm(9, 1_000);
        let live = client
            .offline_batch
            .admit(9, &node)
            .expect("armed for generation 9");
        let (outstanding, admitted) = (
            client.offline_batch.outstanding(),
            client.offline_batch.admitted(),
        );

        drop(stale);
        assert_eq!(
            (
                client.offline_batch.outstanding(),
                client.offline_batch.admitted()
            ),
            (outstanding, admitted),
            "the retired connection's guard must not settle the new generation"
        );
        drop(live);
        assert_eq!(
            client.offline_batch.admitted(),
            0,
            "the live guard still settles its own generation"
        );
        assert_eq!(client.offline_batch.outstanding(), outstanding - 1);
    }

    /// S4: the finish that brings the lane back within one batch is the one
    /// that releases the parked request. Parked and released are the same
    /// object and the same lock, so there is no window to lose it in.
    #[tokio::test]
    async fn the_finish_that_opens_the_gate_releases_the_parked_request() {
        let client = armed_client(7, 1_000).await;
        let batch = BATCH_SIZE as usize;
        let pacing = client.offline_batch.current_pacing(7).expect("armed");
        assert!(
            matches!(pacing.reserve(), Reservation::Request),
            "the second request is booked while the first still fits"
        );
        for _ in 0..2 * batch {
            pacing.admit_work(Work::Booked);
        }
        assert_eq!(client.offline_batch.outstanding(), 2 * batch);
        assert!(matches!(pacing.reserve(), Reservation::Deferred));
        assert!(client.offline_batch.deferred());

        // Every finish but the last one lands on a lane that is still over the
        // gate, so none of them may claim the request.
        let mut released = 0;
        for _ in 0..batch - 1 {
            released += usize::from(pacing.finish_admitted());
        }
        assert_eq!(released, 0);
        assert!(
            client.offline_batch.deferred(),
            "still over the gate, still parked"
        );

        assert!(
            pacing.finish_admitted(),
            "the finish that reaches one batch releases it, exactly once"
        );
        assert!(!client.offline_batch.deferred());
        assert_eq!(
            client.offline_batch.outstanding(),
            2 * batch,
            "the released request is booked as it is released"
        );
    }

    /// S4, blocker (2) as a named regression: in every interleaving of "the
    /// debounce decides" and "the last messages finish", exactly one of the two
    /// books the next request — there is no ordering in which both miss it.
    #[test]
    fn finishing_the_lane_while_a_request_is_being_deferred_always_releases_it() {
        let total = 1_000;
        let batch = BATCH_SIZE as usize;
        for _ in 0..200 {
            let pacing = Arc::new(Pacing::new(7, total));
            // Two requests out, and the whole of both in one lane.
            pacing.book_first();
            assert!(matches!(pacing.reserve(), Reservation::Request));
            for _ in 0..2 * batch {
                pacing.admit_work(Work::Booked);
            }

            let line_up = Arc::new(Barrier::new(2));
            let bookings = std::thread::scope(|scope| {
                let debounce = {
                    let pacing = Arc::clone(&pacing);
                    let line_up = Arc::clone(&line_up);
                    scope.spawn(move || {
                        line_up.wait();
                        usize::from(matches!(pacing.reserve(), Reservation::Request))
                    })
                };
                let finishes = {
                    let pacing = Arc::clone(&pacing);
                    let line_up = Arc::clone(&line_up);
                    scope.spawn(move || {
                        line_up.wait();
                        (0..2 * batch).filter(|_| pacing.finish_admitted()).count()
                    })
                };
                debounce.join().expect("debounce") + finishes.join().expect("finishes")
            });

            assert_eq!(
                bookings, 1,
                "exactly one caller may book the request after the lane drains"
            );
            let state = pacing.state();
            assert!(!state.deferred, "the release always clears the park");
            assert_eq!(
                state.unbooked,
                total - 3 * batch,
                "exactly one request more was asked for"
            );
            assert_eq!(
                state.outstanding, batch,
                "its stanzas are owed, and the two arrived batches are settled"
            );
        }
    }

    /// A late preview landing after the watchdog claimed inactivity
    /// revokes the claim while admitting its backlog: completion cannot
    /// confirm over accepted stanzas, and they remain requestable. Once
    /// completion does confirm, a later preview is stale instead of being
    /// accepted into a completing drain.
    #[test]
    fn late_preview_revokes_inactive_claim_and_stays_requestable() {
        let coord = OfflineBatchCoordinator::new();
        let _released = coord.arm(7, 200);
        assert_eq!(coord.unbooked(), 0);
        let pacing = coord.current_pacing(7).expect("armed");
        let seen = coord.stanza_activity();
        assert!(pacing.try_claim_inactive(seen));
        match coord.note_preview(7, 400) {
            PreviewNote::Accumulated {
                announced,
                schedule_continuation,
                ..
            } => {
                assert_eq!(announced, 600);
                assert!(
                    schedule_continuation,
                    "revived backlog books a continuation"
                );
            }
            _ => panic!("late preview must accumulate"),
        }
        assert!(
            !pacing.confirm_inactive_completion(),
            "completion must not confirm over the accepted backlog"
        );
        assert_eq!(coord.unbooked(), 400);

        let coord = OfflineBatchCoordinator::new();
        let _released = coord.arm(7, 200);
        let pacing = coord.current_pacing(7).expect("armed");
        assert!(pacing.try_claim_inactive(coord.stanza_activity()));
        assert!(pacing.confirm_inactive_completion());
        assert!(matches!(coord.note_preview(7, 400), PreviewNote::Stale));
        assert_eq!(coord.unbooked(), 0);
    }

    /// S4: a window of silence while we hold the drain open is our own
    /// backpressure, not the server giving up. Announced backlog that is
    /// still unbooked holds the drain open the same way, however empty the
    /// lanes are: completing would suppress its continuation. Silence never
    /// forgives what the server still owes either: the parked request stays
    /// parked and nothing more is booked.
    #[tokio::test]
    async fn silence_we_cause_is_not_reported_as_a_stalled_drain() {
        let client = armed_client(7, 1_000).await;
        let coord = &client.offline_batch;
        let node = offline_message_node();
        let guard = coord.admit(7, &node).expect("armed");

        assert_eq!(
            coord.settle_silent_drain(7),
            SilentDrain::Waiting,
            "a lane we are still feeding is not a stalled drain"
        );

        let pacing = coord.current_pacing(7).expect("armed");
        drop(guard);
        assert!(matches!(pacing.reserve(), Reservation::Request));
        assert!(matches!(pacing.reserve(), Reservation::Deferred));
        let owed = coord.outstanding();
        assert!(coord.unbooked() > 0, "backlog is still unbooked");
        assert_eq!(
            coord.settle_silent_drain(7),
            SilentDrain::Waiting,
            "unbooked backlog holds the drain open with nothing in a lane"
        );
        assert_eq!(
            coord.outstanding(),
            owed,
            "silence must not settle what the server still owes"
        );
        assert!(
            coord.deferred(),
            "and must not book the parked request on top of it"
        );
    }

    /// Silence completes only a drain with nothing admitted, nothing
    /// unbooked and no failed pull. A recorded failed pull is claimed for
    /// resend by the silent window instead, once per window, even when
    /// everything announced is already booked.
    #[tokio::test]
    async fn silence_resends_a_failed_pull_and_completes_only_when_nothing_is_owed() {
        let client = armed_client(7, 200).await;
        let coord = &client.offline_batch;
        assert_eq!(coord.unbooked(), 0, "the first batch booked everything");
        assert_eq!(coord.settle_silent_drain(7), SilentDrain::Idle);

        coord.mark_failed_pull();
        coord.mark_failed_pull();
        assert_eq!(
            coord.settle_silent_drain(7),
            SilentDrain::RetryPull,
            "a pull that never left is resent, not completed over"
        );
        assert_eq!(coord.failed_pulls(), 1, "one claim per silent window");
        assert_eq!(coord.settle_silent_drain(7), SilentDrain::RetryPull);
        assert_eq!(coord.failed_pulls(), 0);
        assert_eq!(
            coord.settle_silent_drain(7),
            SilentDrain::Idle,
            "with every failed pull claimed, silence may complete again"
        );
    }

    /// S4: a parked request is released by the lane draining below one batch,
    /// through the guard path production uses, not by anything the reader does.
    #[tokio::test]
    async fn the_lane_draining_below_one_batch_releases_the_parked_request() {
        let client = armed_client(7, 1_000).await;
        let coord = &client.offline_batch;
        let batch = BATCH_SIZE as usize;
        let node = offline_message_node();
        let guards: Vec<_> = (0..2 * batch)
            .map(|_| coord.admit(7, &node).expect("armed"))
            .collect();
        let pacing = coord.current_pacing(7).expect("armed");
        assert!(matches!(pacing.reserve(), Reservation::Request));
        assert!(matches!(pacing.reserve(), Reservation::Deferred));
        assert!(coord.deferred());

        drop(guards);
        assert!(
            !coord.deferred(),
            "the drops that brought the lane back under one batch released it"
        );
        assert_eq!(
            coord.outstanding(),
            batch,
            "and the released request is what is now owed"
        );
    }
}
