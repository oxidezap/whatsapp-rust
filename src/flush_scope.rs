//! Tracks spawned tasks so a shutdown point can wait for them to complete.
//!
//! Used for outbound stanzas (delivery receipts, etc.) that must land before
//! the transport is torn down (issue #571). The decrement runs via a Drop
//! guard so the counter can't leak if the task future is cancelled mid-await.

use portable_atomic::{AtomicU64, Ordering};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use futures::FutureExt;
use wacore::runtime::{Runtime, Spawnable};

/// What a bounded drain observed at its decision point.
/// Completion of tracked work includes cancellation, not successful delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DrainOutcome {
    Completed,
    /// The producer reported non-durable state; work may remain for redelivery.
    Failed,
    /// The deadline won, even if work finished just after that decision.
    TimedOut,
    /// No result was received from the worker performing the drain.
    Unobserved,
}

/// Bit 0 of [`FlushScope::state`]: the scope is closed to new work.
const CLOSED: u64 = 1;
/// Bit 1: a drain rendered its `TimedOut` verdict. Children of tracked
/// parents are admitted only while the drain they belong to is still
/// undecided; once the deadline wins, admission after the verdict would
/// queue work the teardown has already reported as not drained — and may
/// land it on a socket the caller is about to close, or the next
/// connection after `reopen`. Sealing in the same word makes the verdict
/// and the refusal one decision point.
const SEALED: u64 = 2;
/// One tracked unit of work, i.e. one live [`FlushGuard`]; the count lives
/// in bits 2..32 of the same word, the connection generation in bits
/// 32... Packing flags, counter and generation together is what makes
/// every admission decision a single read-modify-write: "refuse if
/// closed, otherwise increment" upholds the promise `close` makes, and a
/// `TimedOut` seal lands only in the generation whose drain rendered it,
/// so a flush outlived by `reopen` cannot seal the replacement
/// connection's scope. Split across atomics there would be a window
/// between the operations, and that window is the whole bug.
const ONE_TRACKED: u64 = 4;
const COUNT_MASK: u64 = ((1 << 30) - 1) << 2;
const GENERATION_SHIFT: u32 = 32;

fn generation(state: u64) -> u64 {
    state >> GENERATION_SHIFT
}

fn tracked_count(state: u64) -> u64 {
    (state & COUNT_MASK) >> 2
}

thread_local! {
    /// Scope whose already-tracked parent may spawn child work during a
    /// synchronous section, even after `close`: the parent guard keeps
    /// `flush` waiting, so children tracked before it drops are inside
    /// the drain window the close was meant to bound.
    static CHILD_SCOPE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Synchronous section where tracked child work may spawn after close.
pub struct ChildScope(usize);

impl Drop for ChildScope {
    fn drop(&mut self) {
        CHILD_SCOPE.set(self.0);
    }
}

pub struct FlushScope {
    state: AtomicU64,
    idle: event_listener::Event,
    #[cfg(test)]
    track_rejections: AtomicUsize,
}

impl Default for FlushScope {
    fn default() -> Self {
        Self::new()
    }
}

impl FlushScope {
    pub fn new() -> Self {
        Self {
            state: AtomicU64::new(0),
            idle: event_listener::Event::new(),
            #[cfg(test)]
            track_rejections: AtomicUsize::new(0),
        }
    }

    // Relaxed on both flag writes: they publish no data, and the exclusion
    // `try_track` relies on comes from every writer being a read-modify-write
    // on one location, which the per-location modification order already
    // totally orders regardless of the ordering argument.
    pub fn close(&self) {
        self.state.fetch_or(CLOSED, Ordering::Relaxed);
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.state.load(Ordering::Relaxed) & CLOSED != 0
    }

    pub fn reopen(&self) {
        // A fresh generation: seals and verdicts from before the reopen
        // name the old connection and must not land in this scope.
        let _ = self
            .state
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |state| {
                Some(
                    ((generation(state).wrapping_add(1) & 0xffff_ffff) << GENERATION_SHIFT)
                        | (state & COUNT_MASK),
                )
            });
    }

    /// Track a unit of outbound work without spawning a task (e.g. an item
    /// handed to a persistent worker). Returns `None` when the scope is
    /// closed — the work must be dropped, mirroring `spawn`. Dropping the
    /// guard marks the work as finished for `flush`.
    pub fn try_track(self: &Arc<Self>) -> Option<FlushGuard> {
        // Saturation refuses rather than carrying into the generation
        // field. It cannot be reached — the count only rises while a guard
        // is alive, and 2^30 live guards is more Arcs than the address
        // space holds — so refusing is a formality, handled the same way
        // as a closed scope.
        if self
            .state
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |state| {
                if state & CLOSED != 0
                    && (state & SEALED != 0
                        || CHILD_SCOPE.get() != std::ptr::from_ref(self.as_ref()) as usize)
                {
                    return None;
                }
                if state & COUNT_MASK == COUNT_MASK {
                    return None;
                }
                Some(state + ONE_TRACKED)
            })
            .is_err()
        {
            #[cfg(test)]
            self.track_rejections
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return None;
        }
        Some(FlushGuard {
            scope: Arc::clone(self),
        })
    }

    /// Allow child tracking from an already-tracked parent for a
    /// synchronous section. The caller must hold a live guard.
    pub fn allow_children(self: &Arc<Self>) -> ChildScope {
        ChildScope(CHILD_SCOPE.replace(std::ptr::from_ref(self.as_ref()) as usize))
    }

    /// Spawn a tracked task. The counter decrements on completion OR if the
    /// future is dropped (e.g. aborted, or dropped before its first poll), so
    /// `flush` can never deadlock waiting on a cancelled task. Returns
    /// whether the task was tracked; `false` means the scope was already
    /// closed and the future was dropped unpolled.
    // `Spawnable` (not a hardcoded `Send`) so this compiles on wasm, where the
    // single-threaded runtime accepts !Send futures (see `wacore::runtime`).
    pub fn spawn<F>(self: &Arc<Self>, rt: &dyn Runtime, fut: F) -> bool
    where
        F: Future<Output = ()> + Spawnable,
    {
        let Some(guard) = self.try_track() else {
            return false;
        };
        // Map owns the guard before the first poll and stores the future once.
        // An async move wrapper reserves space for both the capture and the await.
        rt.spawn(Box::pin(fut.map(move |()| drop(guard)))).detach();
        true
    }

    /// Wait until every tracked task has finished or the timeout elapses.
    /// Emits a warn log on timeout with the number of leaked tasks.
    pub async fn flush(&self, rt: &dyn Runtime, timeout: Duration) -> DrainOutcome {
        let drain_generation = generation(self.state.load(Ordering::Relaxed));
        let deadline = rt.monotonic_time() + timeout;
        loop {
            let listener = self.idle.listen();
            if self.tracked() == 0 {
                return DrainOutcome::Completed;
            }

            let remaining = deadline.saturating_duration_since(rt.monotonic_time());
            if remaining.is_zero()
                || wacore::runtime::timeout(rt, remaining, listener)
                    .await
                    .is_err()
            {
                // The verdict seals child admission before it is reported:
                // work a tracked parent tries to queue from here on belongs
                // to a drain that already lost, so it is withheld for
                // redelivery instead of escaping the reported outcome. The
                // seal is fenced to this drain's generation and to a scope
                // still closed: a reopen that outlived this flush owns the
                // scope now, and its children must not be refused early.
                let _ = self
                    .state
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |state| {
                        (generation(state) == drain_generation && state & CLOSED != 0)
                            .then_some(state | SEALED)
                    });
                log::warn!(
                    "FlushScope timed out with {} pending task(s)",
                    self.tracked()
                );
                return DrainOutcome::TimedOut;
            }
        }
    }

    /// Live guards. Acquire pairs with the guards' release decrements, so a
    /// caller that tears the transport down once this reads zero has observed
    /// everything the tracked work did.
    fn tracked(&self) -> usize {
        tracked_count(self.state.load(Ordering::Acquire)) as usize
    }

    #[cfg(test)]
    pub fn pending(&self) -> usize {
        self.tracked()
    }

    /// Number of tasks parked inside [`Self::flush`]. `flush` registers its
    /// listener before checking the counter, so a listener here means a flusher
    /// really is waiting — what tests poll instead of sleeping.
    #[cfg(test)]
    pub fn flush_waiters(&self) -> usize {
        self.idle.total_listeners()
    }

    #[cfg(test)]
    pub fn track_rejections(&self) -> usize {
        self.track_rejections
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// RAII guard for one tracked unit of outbound work. Obtained via
/// [`FlushScope::try_track`]; `spawn` embeds one in the task it creates.
pub struct FlushGuard {
    scope: Arc<FlushScope>,
}

impl Drop for FlushGuard {
    fn drop(&mut self) {
        // Release so the finished work is visible to whoever reads the counter
        // down to zero; the flusher's acquire load closes the pair.
        if tracked_count(self.scope.state.fetch_sub(ONE_TRACKED, Ordering::Release)) == 1 {
            self.scope.idle.notify(usize::MAX);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use wacore::time::Instant;

    fn rt() -> Arc<dyn Runtime> {
        Arc::new(crate::runtime_impl::TokioRuntime)
    }

    #[tokio::test]
    async fn flush_returns_after_tasks_complete() {
        let scope = Arc::new(FlushScope::new());
        let runtime = rt();
        for _ in 0..5 {
            let r = Arc::clone(&runtime);
            scope.spawn(&*runtime, async move {
                r.sleep(Duration::from_millis(20)).await;
            });
        }
        assert_eq!(scope.pending(), 5);

        let start = Instant::now();
        assert_eq!(
            scope.flush(&*runtime, Duration::from_secs(1)).await,
            DrainOutcome::Completed
        );
        assert!(start.elapsed() < Duration::from_millis(500));
        assert_eq!(scope.pending(), 0);
    }

    #[tokio::test]
    async fn flush_returns_immediately_when_idle() {
        let scope = Arc::new(FlushScope::new());
        let runtime = rt();

        let start = Instant::now();
        scope.flush(&*runtime, Duration::from_secs(5)).await;
        assert!(start.elapsed() < Duration::from_millis(10));
    }

    #[tokio::test]
    async fn close_rejects_new_tasks_until_reopened() {
        let scope = Arc::new(FlushScope::new());
        let runtime = rt();
        let ran = Arc::new(AtomicBool::new(false));

        scope.close();
        let ran_closed = Arc::clone(&ran);
        scope.spawn(&*runtime, async move {
            ran_closed.store(true, Ordering::Relaxed);
        });
        scope.flush(&*runtime, Duration::from_secs(1)).await;
        assert!(!ran.load(Ordering::Relaxed));

        scope.reopen();
        let ran_open = Arc::clone(&ran);
        scope.spawn(&*runtime, async move {
            ran_open.store(true, Ordering::Relaxed);
        });
        scope.flush(&*runtime, Duration::from_secs(1)).await;
        assert!(ran.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn flush_honors_timeout_and_logs() {
        let scope = Arc::new(FlushScope::new());
        let runtime = rt();
        let r = Arc::clone(&runtime);
        scope.spawn(&*runtime, async move {
            r.sleep(Duration::from_secs(10)).await;
        });

        let start = Instant::now();
        assert_eq!(
            scope.flush(&*runtime, Duration::from_millis(50)).await,
            DrainOutcome::TimedOut
        );
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(50));
        assert!(elapsed < Duration::from_millis(500));
        assert_eq!(scope.pending(), 1);
    }

    #[derive(Default)]
    struct CaptureRuntime(std::sync::Mutex<Option<wacore::runtime::BoxFuture<'static, ()>>>);

    impl CaptureRuntime {
        fn take(&self) -> wacore::runtime::BoxFuture<'static, ()> {
            self.0.lock().unwrap().take().unwrap()
        }
    }

    impl Runtime for CaptureRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(
            &self,
            future: wacore::runtime::BoxFuture<'static, ()>,
        ) -> wacore::runtime::AbortHandle {
            *self.0.lock().unwrap() = Some(future);
            wacore::runtime::AbortHandle::noop()
        }
        fn sleep(&self, duration: Duration) -> wacore::runtime::BoxFuture<'static, ()> {
            Box::pin(tokio::time::sleep(duration))
        }
        fn spawn_blocking(
            &self,
            f: Box<dyn FnOnce() + Send + 'static>,
        ) -> wacore::runtime::BoxFuture<'static, ()> {
            Box::pin(async move { f() })
        }
        fn yield_now(&self) -> Option<wacore::runtime::BoxFuture<'static, ()>> {
            None
        }
    }

    #[tokio::test]
    async fn cancelled_spawn_releases_guard_before_or_after_first_poll() {
        let scope = Arc::new(FlushScope::new());
        let runtime = CaptureRuntime::default();
        for poll in [false, true] {
            scope.spawn(&runtime, futures::future::pending());
            let mut task = runtime.take();
            if poll {
                assert!(futures::poll!(task.as_mut()).is_pending());
            }
            assert_eq!(scope.pending(), 1);
            drop(task);
            assert_eq!(scope.pending(), 0);
            assert_eq!(
                scope.flush(&runtime, Duration::ZERO).await,
                DrainOutcome::Completed
            );
        }
    }

    #[test]
    fn spawn_reserves_one_copy_of_the_inner_future() {
        let scope = Arc::new(FlushScope::new());
        let runtime = CaptureRuntime::default();
        let bytes = [42u8; 3008];
        let work = async move {
            futures::future::pending::<()>().await;
            std::hint::black_box(bytes);
        };
        let inner = size_of_val(&work);
        scope.spawn(&runtime, work);
        let task = runtime.take();
        let wrapped = size_of_val(task.as_ref().get_ref());
        assert!(
            wrapped <= inner + 64,
            "inner {inner} bytes, wrapped {wrapped} bytes"
        );
    }

    #[tokio::test]
    async fn deadline_verdict_survives_later_completion() {
        let scope = Arc::new(FlushScope::new());
        let guard = scope.try_track().unwrap();
        let verdict = scope.flush(&*rt(), Duration::ZERO).await;
        drop(guard);
        assert_eq!(scope.pending(), 0);
        assert_eq!(verdict, DrainOutcome::TimedOut);
    }

    /// Children belong to the drain only while it is undecided: admitted
    /// after `close` before the verdict, refused after `TimedOut` even
    /// under `allow_children`, and admitted again only once `reopen`
    /// starts a fresh connection's scope.
    #[tokio::test]
    async fn timed_out_verdict_seals_child_admission_until_reopen() {
        let scope = Arc::new(FlushScope::new());
        let parent = scope.try_track().unwrap();
        scope.close();
        {
            let _children = scope.allow_children();
            assert!(
                scope.try_track().is_some(),
                "child inside the undecided drain must track"
            );
        }
        assert_eq!(
            scope.flush(&*rt(), Duration::ZERO).await,
            DrainOutcome::TimedOut
        );
        {
            let _children = scope.allow_children();
            assert!(
                scope.try_track().is_none(),
                "child after the TimedOut verdict must be withheld"
            );
        }
        // A repeated drain keeps the seal; it does not reopen the window.
        assert_eq!(
            scope.flush(&*rt(), Duration::ZERO).await,
            DrainOutcome::TimedOut
        );
        {
            let _children = scope.allow_children();
            assert!(scope.try_track().is_none());
        }
        drop(parent);
        scope.reopen();
        assert!(
            scope.try_track().is_some(),
            "reopen starts a fresh scope for the next connection"
        );
    }

    /// A drain outlived by `reopen` must not seal the replacement
    /// connection's scope: its verdict names the old generation, even if
    /// the replacement has already closed for its own teardown.
    #[tokio::test]
    async fn stale_drain_verdict_cannot_seal_replacement_scope() {
        let scope = Arc::new(FlushScope::new());
        let runtime = rt();
        let _parent = scope.try_track().unwrap();
        scope.close();
        let flush_scope = Arc::clone(&scope);
        let flush_runtime = Arc::clone(&runtime);
        let drain = tokio::spawn(async move {
            flush_scope
                .flush(&*flush_runtime, Duration::from_millis(50))
                .await
        });
        crate::test_utils::poll_until("the old drain to park", || scope.flush_waiters() >= 1).await;
        // Replacement connection installs and later closes for its own
        // teardown, all before the old drain renders its verdict.
        scope.reopen();
        scope.close();
        assert_eq!(drain.await.unwrap(), DrainOutcome::TimedOut);
        let _children = scope.allow_children();
        assert!(
            scope.try_track().is_some(),
            "stale verdict must not refuse the replacement's children early"
        );
    }

    #[tokio::test]
    async fn try_track_guard_blocks_flush_until_dropped() {
        let scope = Arc::new(FlushScope::new());
        let runtime = rt();

        let guard = scope.try_track().expect("open scope must track");
        assert_eq!(scope.pending(), 1);

        let flush_scope = Arc::clone(&scope);
        let flush_runtime = Arc::clone(&runtime);
        let flush_task = tokio::spawn(async move {
            flush_scope
                .flush(&*flush_runtime, Duration::from_secs(5))
                .await;
        });
        crate::test_utils::poll_until("the flusher to park on the scope", || {
            scope.flush_waiters() >= 1
        })
        .await;
        assert!(
            !flush_task.is_finished(),
            "flush must wait while a tracked guard is alive"
        );

        drop(guard);
        tokio::time::timeout(Duration::from_secs(1), flush_task)
            .await
            .expect("flush should finish once the guard drops")
            .expect("flush task should not panic");
        assert_eq!(scope.pending(), 0);
    }

    #[tokio::test]
    async fn try_track_rejected_when_closed() {
        let scope = Arc::new(FlushScope::new());
        scope.close();
        assert!(scope.try_track().is_none(), "closed scope must not track");
        assert_eq!(scope.pending(), 0);

        scope.reopen();
        let guard = scope.try_track();
        assert!(guard.is_some(), "reopened scope must track again");
        assert_eq!(scope.pending(), 1);
    }

    /// The guarantee that decides the packed layout: once `close()` has
    /// returned, no further guard is handed out. Exercised under a real race,
    /// because the failure mode is a check-then-increment window that a serial
    /// test cannot open.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn close_wins_against_concurrent_try_track() {
        for _ in 0..64 {
            let scope = Arc::new(FlushScope::new());
            let start = Arc::new(std::sync::Barrier::new(5));
            // Published by the closer the instant `close()` returns. Read
            // BEFORE each attempt: seeing it set means close already returned,
            // so a grant that then succeeds is a violation on its own, with no
            // shared count to launder it.
            let closed = Arc::new(AtomicBool::new(false));

            let trackers: Vec<_> = (0..4)
                .map(|_| {
                    let scope = Arc::clone(&scope);
                    let start = Arc::clone(&start);
                    let closed = Arc::clone(&closed);
                    std::thread::spawn(move || {
                        start.wait();
                        let mut late = 0usize;
                        // The guards are handed back rather than dropped here,
                        // so the count the closer sampled stays comparable.
                        let guards: Vec<_> = std::iter::from_fn(|| {
                            let seen_closed = closed.load(Ordering::SeqCst);
                            let guard = scope.try_track()?;
                            if seen_closed {
                                late += 1;
                            }
                            Some(guard)
                        })
                        .take(256)
                        .collect();
                        (guards, late)
                    })
                })
                .collect();

            start.wait();
            scope.close();
            // Sampled before the flag is published, so the two nets abut: a
            // grant later than this sample is caught by the count, an earlier
            // one by a racer that already saw the flag. Only a grant between
            // close() returning and this single load escapes both.
            let after_close = scope.pending();
            closed.store(true, Ordering::SeqCst);

            let results: Vec<_> = trackers
                .into_iter()
                .map(|t| t.join().expect("tracker thread"))
                .collect();
            let granted: usize = results.iter().map(|(guards, _)| guards.len()).sum();
            let late: usize = results.iter().map(|(_, late)| late).sum();
            assert_eq!(late, 0, "try_track granted a guard after close() returned");
            assert_eq!(
                granted, after_close,
                "try_track granted a guard after close() returned"
            );
        }
    }

    /// A saturated counter must refuse rather than carry into the
    /// generation field.
    #[tokio::test]
    async fn try_track_refuses_when_the_counter_would_overflow() {
        let scope = Arc::new(FlushScope::new());
        scope.state.store(COUNT_MASK, Ordering::Relaxed);

        assert!(scope.try_track().is_none(), "saturated scope must refuse");
        assert_eq!(
            scope.state.load(Ordering::Relaxed),
            COUNT_MASK,
            "a refused track must not corrupt flags or generation"
        );

        // Room for exactly one more still tracks, so the refusal is the
        // saturation point and not an off-by-one earlier.
        scope
            .state
            .store(COUNT_MASK - ONE_TRACKED, Ordering::Relaxed);
        assert!(
            scope.try_track().is_some(),
            "one slot left must still track"
        );
    }

    #[tokio::test]
    async fn ran_bodies_observe_completion() {
        let scope = Arc::new(FlushScope::new());
        let runtime = rt();
        let done = Arc::new(AtomicBool::new(false));
        let done_clone = Arc::clone(&done);
        scope.spawn(&*runtime, async move {
            done_clone.store(true, Ordering::Relaxed);
        });
        scope.flush(&*runtime, Duration::from_secs(1)).await;
        assert!(done.load(Ordering::Relaxed));
    }
}
