use super::*;

#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub enum GuaranteedDispatch {
    Accepted,
    Retained(u64),
    Full,
}

// A subscriber can reenter dispatch or panic. Reserve under the capture
// lock and release outside the callback, including during unwinding.
struct Reservation<'a>(&'a CoreEventBusInner);

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut guard = self.0.lock_capture();
        if let Some(capture) = guard.as_mut() {
            capture.reserved -= 1;
        }
    }
}

/// Exclusive background drain for events whose producers stopped waiting.
#[must_use]
pub struct DetachedDrain(Option<CoreEventBus>);

impl DetachedDrain {
    /// Check for more work and release the claim atomically with the empty check.
    pub fn has_work(&mut self) -> bool {
        let Some(bus) = self.0.as_ref() else {
            return false;
        };
        let mut guard = bus.inner.lock_capture();
        if let Some(capture) = guard.as_mut() {
            if !capture.queue.is_empty() {
                return true;
            }
            capture.detached = false;
        }
        CoreEventBusInner::release_capture_if_idle(&mut guard);
        drop(guard);
        self.0 = None;
        false
    }
}

impl Drop for DetachedDrain {
    fn drop(&mut self) {
        if let Some(bus) = &self.0 {
            let mut guard = bus.inner.lock_capture();
            if let Some(capture) = guard.as_mut() {
                capture.detached = false;
            }
            CoreEventBusInner::release_capture_if_idle(&mut guard);
        }
    }
}

impl CoreEventBus {
    pub fn claim_retained_drain(&self) -> Option<DetachedDrain> {
        let mut guard = self.inner.lock_capture();
        let capture = guard.as_mut()?;
        if capture.detached || capture.queue.is_empty() {
            return None;
        }
        capture.detached = true;
        Some(DetachedDrain(Some(self.clone())))
    }

    /// Reserve a refusal slot before contacting any subscriber. A caller
    /// may replay a full dispatch and must drain a retained one exactly once.
    pub fn try_dispatch_guaranteed(&self, event: Event) -> GuaranteedDispatch {
        let kind = event.kind();
        if !self.has_handler_for(kind) {
            return GuaranteedDispatch::Accepted;
        }
        let _section = self.begin_guaranteed_section();
        let permit = {
            let mut guard = self.inner.lock_capture();
            let capture = CoreEventBusInner::capture_state(&mut guard);
            if capture.queue.len() + usize::from(capture.reserved) >= MAX_CAPTURED_EVENTS {
                return GuaranteedDispatch::Full;
            }
            capture.reserved += 1;
            Reservation(&self.inner)
        };
        match self.dispatch_inner(event, Some(&permit)) {
            Some(seq) => GuaranteedDispatch::Retained(seq),
            None => GuaranteedDispatch::Accepted,
        }
    }

    /// Dispatch, returning the capture sequence when a guaranteed event
    /// was refused and retained (or overflow-dropped).
    pub fn dispatch_captured_seq(&self, event: Event) -> Option<u64> {
        self.dispatch_inner(event, None)
    }

    fn dispatch_inner(&self, event: Event, permit: Option<&Reservation<'_>>) -> Option<u64> {
        let kind = event.kind();
        if !self.has_handler_for(kind) {
            return None;
        }
        let snapshot = self.snapshot();
        let event = Arc::new(event);
        let guaranteed = permit.is_some() || !kind.is_lossy();
        // A handler with a retained event pending must not receive a newer
        // guaranteed event first: within one producer the retained entry is
        // already queued when the next dispatch runs, so queue behind it
        // instead of trying the mailbox.
        let mut blocked: Vec<usize> = Vec::new();
        if guaranteed && self.inner.next_seq.load(Ordering::Acquire) & CAPTURE_NONEMPTY != 0 {
            let capture = self.inner.lock_capture();
            if let Some(capture) = capture.as_deref() {
                for entry in &capture.queue {
                    for handler in &entry.pending {
                        blocked.push(Arc::as_ptr(handler) as *const () as usize);
                    }
                }
            }
        }
        // Allocated only when a bounded handler actually refuses; the warm
        // path stays one refcount bump per interested handler.
        let mut refused: Option<Vec<Arc<dyn EventHandler>>> = None;
        for entry in &snapshot.handlers {
            if !entry.interest.wants(kind) {
                continue;
            }
            let queued_behind =
                blocked.contains(&(Arc::as_ptr(&entry.handler) as *const () as usize));
            if queued_behind || !entry.handler.try_handle_event(Arc::clone(&event)) {
                refused
                    .get_or_insert_with(Vec::new)
                    .push(Arc::clone(&entry.handler));
            }
        }
        let pending = refused?;
        // A guaranteed refusal inside a section — or behind an already
        // retained event, whose ordering this event now shares — is
        // retained for the drain instead of dropped. The section owner
        // opened the section before dispatching, so its own events always
        // observe its start under the capture lock; a concurrent
        // producer's guaranteed event may be retained too, which only
        // ever upgrades it to the same guarantee. Refusals are the cold
        // path, so this takes the lock instead of mirroring the section
        // count in an atomic the idle bus would retain.
        if guaranteed {
            let mut guard = self.inner.lock_capture();
            let in_section = guard.as_ref().is_some_and(|capture| {
                !capture.active_starts.is_empty() || !capture.queue.is_empty()
            });
            if in_section {
                let seq = self.inner.next_seq.load(Ordering::Acquire) & CAPTURE_SEQ_MASK;
                let capture = CoreEventBusInner::capture_state(&mut guard);
                if permit.is_some()
                    || capture.queue.len() + usize::from(capture.reserved) < MAX_CAPTURED_EVENTS
                {
                    capture.queue.push_back(CapturedEvent {
                        seq,
                        event,
                        pending,
                    });
                    self.inner
                        .next_seq
                        .store((seq + 1) | CAPTURE_NONEMPTY, Ordering::Release);
                    return Some(seq);
                }
                self.inner.next_seq.store(
                    (seq + 1) | (self.inner.next_seq.load(Ordering::Acquire) & CAPTURE_NONEMPTY),
                    Ordering::Release,
                );
                capture.record_overflow(seq);
                drop(guard);
                for handler in pending {
                    handler.on_event_dropped();
                }
                return Some(seq);
            }
        }
        for handler in pending {
            handler.on_event_dropped();
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event() -> Event {
        Event::Connected(Connected::builder().build())
    }

    #[test]
    fn detached_drains_are_exclusive_and_reusable_after_cancellation() {
        let bus = CoreEventBus::new();
        let (handler, receiver) = ChannelEventHandler::with_capacity(1);
        let _subscription = bus.subscribe_handler(handler);
        for _ in 0..2 {
            bus.dispatch(event());
            assert!(matches!(
                bus.try_dispatch_guaranteed(event()),
                GuaranteedDispatch::Retained(_)
            ));
            let first = bus.claim_retained_drain().unwrap();
            assert!(bus.claim_retained_drain().is_none());
            drop(first);
            let mut next = bus.claim_retained_drain().unwrap();
            assert!(next.has_work());
            receiver.try_recv().unwrap();
            let mut section = bus.begin_retained_drain_section();
            assert_eq!(
                futures::executor::block_on(section.drain()),
                SectionDrain::Accepted
            );
            assert!(!next.has_work());
            receiver.try_recv().unwrap();
            assert!(bus.claim_retained_drain().is_none());
        }
    }

    #[test]
    fn reentrant_overflow_cannot_steal_a_reserved_slot() {
        struct Reenter(CoreEventBus);
        impl EventHandler for Reenter {
            fn handle_event(&self, _: Arc<Event>) {
                assert_eq!(
                    self.0.try_dispatch_guaranteed(event()),
                    GuaranteedDispatch::Full
                );
            }
        }
        let bus = CoreEventBus::new();
        let (slow, receiver) = ChannelEventHandler::with_capacity(1);
        let _slow = bus.subscribe_handler(slow.clone());
        let mut section = bus.begin_guaranteed_section();
        for _ in 0..MAX_CAPTURED_EVENTS {
            bus.dispatch(event());
        }
        let reentrant = bus.subscribe_handler(Arc::new(Reenter(bus.clone())));
        let GuaranteedDispatch::Retained(seq) = bus.try_dispatch_guaranteed(event()) else {
            panic!("the original delivery owns the last slot");
        };
        assert!(bus.captured_contains(seq));
        assert_eq!(bus.captured_pending(), MAX_CAPTURED_EVENTS);
        assert_eq!(slow.stats().dropped_full, 0);
        drop((reentrant, receiver));
        assert_eq!(
            futures::executor::block_on(section.drain()),
            SectionDrain::Accepted
        );
        assert!(!bus.captured_contains(seq));
        assert_eq!(
            bus.try_dispatch_guaranteed(event()),
            GuaranteedDispatch::Accepted
        );
    }
}
