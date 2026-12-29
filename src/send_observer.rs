//! The closed set of send observers this SDK installs on its own frames.
//!
//! Every observer is internal and finite, so internal plumbing carries this
//! enum instead of `Box<dyn SendObserver>`: dispatch is a match, and the only
//! trait-object coercion left is at the `wacore` socket boundary, where the
//! socket job must own an observer whose type the core cannot name. Adding
//! an observer means adding a variant here, which makes every dispatch site
//! exhaustive by construction.

use crate::features::link_preview::SentMarkingObserver;
use crate::features::scheduled::ScheduledWriteObserver;
use crate::pdo::{OnDemandHistoryGuard, PdoAttemptGuard};
use crate::retry::HistoryRetryObserver;
use crate::send::HistoryDeadlineObserver;
use crate::send::group_repair::RepairPublication;
use wacore::socket::noise_socket::SendObserver;

pub(crate) enum InternalSendObserver {
    LinkPreview(SentMarkingObserver),
    Scheduled(ScheduledWriteObserver),
    OnDemandHistory(OnDemandHistoryGuard),
    PdoAttempt(PdoAttemptGuard),
    // Boxed: the cache handle and pending write make this variant several
    // times larger than the rest, and every queued observer pays the enum's
    // full allocation in the socket job.
    HistoryRetry(Box<HistoryRetryObserver>),
    Repair(RepairPublication),
    HistoryDeadline(HistoryDeadlineObserver),
    #[cfg(feature = "voip-control")]
    GroupLeave(crate::voip::LeaveObserver),
    Group {
        routing: crate::features::SendRouting,
        inner: Option<Box<Self>>,
    },
    NativePhone {
        route: crate::send::NativePhonePublication,
        inner: Option<Box<Self>>,
    },
}

macro_rules! dispatch {
    ($self:ident, $method:ident) => {
        match $self {
            Self::LinkPreview(observer) => observer.$method(),
            Self::Scheduled(observer) => observer.$method(),
            Self::OnDemandHistory(observer) => observer.$method(),
            Self::PdoAttempt(observer) => observer.$method(),
            Self::HistoryRetry(observer) => observer.$method(),
            Self::Repair(observer) => observer.$method(),
            Self::HistoryDeadline(observer) => observer.$method(),
            #[cfg(feature = "voip-control")]
            Self::GroupLeave(observer) => observer.$method(),
            Self::Group { inner, .. } | Self::NativePhone { inner, .. } => inner
                .as_ref()
                .map(|observer| observer.$method())
                .unwrap_or_default(),
        }
    };
}

impl SendObserver for InternalSendObserver {
    fn requires_single_write(&self) -> bool {
        match self {
            Self::Group { .. } | Self::NativePhone { .. } => true,
            Self::HistoryDeadline(deadline) => deadline
                .inner
                .as_ref()
                .is_some_and(|o| o.requires_single_write()),
            _ => false,
        }
    }

    fn permits_write(&self) -> bool {
        match self {
            Self::Group { routing, inner } => {
                routing.roster_is_current() && inner.as_ref().is_none_or(|o| o.permits_write())
            }
            Self::NativePhone { route, inner } => {
                route.is_current() && inner.as_ref().is_none_or(|o| o.permits_write())
            }
            Self::HistoryDeadline(deadline) => {
                deadline.inner.as_ref().is_none_or(|o| o.permits_write())
            }
            _ => true,
        }
    }

    fn should_discard(&self) -> bool {
        match self {
            Self::Group { routing, .. } if !routing.roster_is_current() => return true,
            Self::NativePhone { route, .. } if !route.is_current() => return true,
            _ => {}
        }
        dispatch!(self, should_discard)
    }

    fn flush_after(&self) -> bool {
        dispatch!(self, flush_after)
    }

    fn queued(&self) {
        dispatch!(self, queued)
    }

    fn sending(&self) {
        dispatch!(self, sending)
    }

    fn sent(&self) {
        dispatch!(self, sent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn repair_variant_discards_only_after_abort() {
        let (handle, registration) = futures::future::AbortHandle::new_pair();
        let observer = InternalSendObserver::Repair(RepairPublication(Arc::new(handle.clone())));
        assert!(!observer.should_discard());
        handle.abort();
        assert!(observer.should_discard());
        drop(registration);
    }

    #[cfg(all(feature = "tokio-runtime", not(target_arch = "wasm32")))]
    #[test]
    fn deadline_variant_rejects_after_deadline_and_delegates_discard() {
        let runtime: Arc<dyn wacore::runtime::Runtime> = Arc::new(crate::TokioRuntime);
        let now = runtime.wall_time_secs_u64();
        let (handle, _registration) = futures::future::AbortHandle::new_pair();
        let observer = InternalSendObserver::HistoryDeadline(HistoryDeadlineObserver {
            runtime,
            deadline: now.saturating_add(60),
            inner: Some(Box::new(InternalSendObserver::Repair(RepairPublication(
                Arc::new(handle.clone()),
            )))),
        });
        assert!(!observer.should_discard());
        handle.abort();
        assert!(observer.should_discard());
    }
}
