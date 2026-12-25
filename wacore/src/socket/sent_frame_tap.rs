//! Concrete sent-frame publisher held by [`SendObservers`](super::SendObservers).
//!
//! This was a `FrameTap` trait with exactly one implementation, in the
//! whatsapp-rust crate, erased to `Arc<dyn FrameTap>` only because the
//! implementation lived above wacore. Both of its dependencies
//! ([`CoreEventBus`] and [`Event::SentFrame`]) are wacore types, so the
//! concrete type lives here instead and the sender task reads the gate and
//! publishes without a vtable — the same arrangement as
//! [`SessionStats`](crate::stats::SessionStats). `dyn` stays on the
//! host/plugin boundary, not on this internal seam.

use crate::types::events::{CoreEventBus, Event};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Publishes the plaintext frames that reached the transport as
/// [`Event::SentFrame`].
///
/// The client owns it and hands the noise sender a clone of the `Arc`: the
/// gate has to be readable from the one point every send crosses, and that
/// task cannot hold the client without keeping it alive.
pub struct SentFrameTap {
    /// Number of consumers currently requesting the event.
    forwarding: AtomicUsize,
    bus: CoreEventBus,
    /// Proves the no-lease path builds nothing, rather than only that it
    /// dispatches nothing.
    #[cfg(any(test, feature = "test-util"))]
    published: AtomicUsize,
}

impl SentFrameTap {
    pub fn new(bus: CoreEventBus) -> Self {
        Self {
            forwarding: AtomicUsize::new(0),
            bus,
            #[cfg(any(test, feature = "test-util"))]
            published: AtomicUsize::new(0),
        }
    }

    /// Enable forwarding for one consumer. The public door is the client's
    /// `acquire_sent_frame_forwarding`, which pairs this with a lease that
    /// releases it on drop; a caller here owns that pairing itself.
    pub fn acquire(&self) {
        let incremented = self
            .forwarding
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                count.checked_add(1)
            })
            .is_ok();
        assert!(incremented, "sent-frame forwarding lease counter overflow");
    }

    pub fn release(&self) {
        // Checked like `acquire`: this is public now, so a caller that
        // breaks the pairing must fail here instead of wrapping the gate
        // open in release builds.
        let decremented = self
            .forwarding
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                count.checked_sub(1)
            })
            .is_ok();
        assert!(decremented, "sent-frame forwarding lease underflow");
    }

    #[inline]
    pub fn enabled(&self) -> bool {
        self.forwarding.load(Ordering::Relaxed) != 0
    }

    /// Hand one frame to the observers.
    ///
    /// The dispatch is caught: a consumer that only watches must not be able to
    /// take the send pipeline down with it, and this runs on the noise sender
    /// task, whose death would end every send on the connection. Containment is
    /// per dispatch, not per handler, so a panicking observer costs this frame
    /// for the observers behind it — the bus offers no per-handler isolation for
    /// any kind, and plugins already wrap their own handlers. A handler that
    /// *blocks* still stalls sends, the contract every handler has on the read
    /// loop.
    pub fn publish(&self, plaintext: bytes::Bytes) {
        #[cfg(any(test, feature = "test-util"))]
        self.published.fetch_add(1, Ordering::Relaxed);
        let dispatch = std::panic::AssertUnwindSafe(|| {
            self.bus.dispatch(Event::SentFrame(
                crate::types::events::SentFrame::builder()
                    .plaintext(plaintext)
                    .build(),
            ));
        });
        if std::panic::catch_unwind(dispatch).is_err() {
            log::warn!("A sent-frame observer panicked; the send pipeline is unaffected.");
        }
    }

    #[cfg(any(test, feature = "test-util"))]
    pub fn published(&self) -> usize {
        self.published.load(Ordering::Relaxed)
    }
}
