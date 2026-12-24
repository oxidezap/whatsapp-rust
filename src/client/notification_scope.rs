//! Admission and cancellation for group-notification effects.

use super::Client;
use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};
use wacore::runtime::{ShutdownSignal, wait_for_shutdown};

#[derive(Clone, Copy)]
pub(crate) struct NotificationScope<'a> {
    generation: u64,
    shutdown: &'a ShutdownSignal,
}

impl<'a> NotificationScope<'a> {
    pub(crate) fn new(generation: u64, shutdown: &'a ShutdownSignal) -> Self {
        Self {
            generation,
            shutdown,
        }
    }

    pub(crate) fn shutdown(self) -> ShutdownSignal {
        self.shutdown.clone()
    }

    pub(crate) fn is_current(self, client: &Client) -> bool {
        !self.shutdown.is_fired()
            && client.connection_generation.load(Ordering::Acquire) == self.generation
    }

    // Share listener setup and polling across all the futures passed to run.
    #[inline(never)]
    fn listener(self) -> impl Future<Output = ()> + use<> {
        wait_for_shutdown(self.shutdown)
    }

    #[inline(never)]
    fn cancelled(
        self,
        client: &Client,
        shutdown: Pin<&mut impl Future<Output = ()>>,
        cx: &mut Context<'_>,
    ) -> bool {
        !self.is_current(client) || shutdown.poll(cx).is_ready()
    }

    /// Cancel admission waits, reads and host capture on connection retirement.
    /// Already-started mutations must finish their storage/cache commit without
    /// this wrapper; dropping them can leave routing inconsistent with storage.
    pub(crate) async fn run<F: Future>(self, client: &Client, future: F) -> Option<F::Output> {
        let mut future = pin!(future);
        let mut shutdown = pin!(self.listener());
        poll_fn(|cx| {
            if self.cancelled(client, shutdown.as_mut(), cx) {
                Poll::Ready(None)
            } else {
                future.as_mut().poll(cx).map(Some)
            }
        })
        .await
    }
}
