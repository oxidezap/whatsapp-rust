use crate::protocol::retry::should_drop_unknown_device_retry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetransmissionRoute {
    Direct,
    Group,
    Status,
    BroadcastList,
}

impl RetransmissionRoute {
    pub const fn uses_sender_key(self) -> bool {
        matches!(self, Self::Group | Self::Status)
    }

    pub fn device_checked(self, known: bool, keys_present: bool) -> Option<RetryAdmission> {
        (!should_drop_unknown_device_retry(keys_present, known)).then_some(RetryAdmission(self))
    }
}

/// Stage order for one retry receipt, enforced by construction:
/// admission → message lookup → aggregate rate cap → session repair
/// (key install, sender-key mark, rotation, reconcile, delete) → resend.
///
/// The rate cap sits before every repair step, so a throttled receipt
/// leaves the session and the sender-key tracking exactly as it found
/// them; the lookup sits before the cap, so a receipt for a missing
/// message spends no budget. Install precedes the fresh-SKDM mark: the
/// mark publishes the device cold under the distribution guard, and a
/// send holding that guard must never see a cold device whose session
/// cannot carry the SKDM yet. A missing message keeps install-then-mark
/// without the cap, because no resend follows and the bundle is the only
/// repair available.
#[must_use]
pub struct RetryAdmission(RetransmissionRoute);
#[must_use]
pub struct RetryLookup(RetransmissionRoute);
#[must_use]
pub struct RetryRateAdmission {
    route: RetransmissionRoute,
    history_bundle: bool,
}
#[must_use]
pub struct RetrySessionRepair {
    route: RetransmissionRoute,
    history_bundle: bool,
}
#[must_use]
pub struct RetryPublication(RetransmissionRoute);

impl RetryAdmission {
    pub fn operator_policy_applies(&self, own_device: bool) -> bool {
        self.0.uses_sender_key() && !own_device
    }

    pub fn admitted(self) -> RetryLookup {
        RetryLookup(self.0)
    }
}

impl RetryLookup {
    pub fn repair_missing_sender_key(&self, known_history_bundle: bool) -> bool {
        self.0.uses_sender_key() && !known_history_bundle
    }

    /// Whether a cache miss still installs the retry key bundle. Direct
    /// receipts never did: their lookup can re-address the chat, and a miss
    /// has no settled session to repair.
    pub fn install_missing_keys(&self) -> bool {
        self.0 != RetransmissionRoute::Direct
    }

    pub fn found(self, history_bundle: bool) -> RetryRateAdmission {
        RetryRateAdmission {
            route: self.0,
            history_bundle,
        }
    }
}

impl RetryRateAdmission {
    pub fn admitted(self) -> RetrySessionRepair {
        RetrySessionRepair {
            route: self.route,
            history_bundle: self.history_bundle,
        }
    }
}

impl RetrySessionRepair {
    pub fn refresh_sender_key(&self) -> bool {
        self.route.uses_sender_key() && !self.history_bundle
    }

    pub fn rotate_sender_key(&self, requester_is_lid: bool, participant_known: bool) -> bool {
        self.route == RetransmissionRoute::Group
            && !self.history_bundle
            && !requester_is_lid
            && !participant_known
    }

    pub fn reconciled(self) -> RetryPublication {
        RetryPublication(self.route)
    }
}

impl RetryPublication {
    pub fn route(self) -> RetransmissionRoute {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTES: [RetransmissionRoute; 4] = [
        RetransmissionRoute::Direct,
        RetransmissionRoute::Group,
        RetransmissionRoute::Status,
        RetransmissionRoute::BroadcastList,
    ];

    #[test]
    fn unknown_devices_are_rejected_for_every_route() {
        for route in ROUTES {
            assert!(route.device_checked(false, false).is_none());
            assert!(route.device_checked(false, true).is_none());
            assert!(route.device_checked(true, false).is_some());
        }
    }

    fn lookup(route: RetransmissionRoute) -> RetryLookup {
        route.device_checked(true, false).unwrap().admitted()
    }

    #[test]
    fn missing_message_installs_keys_except_on_direct() {
        for route in ROUTES {
            assert_eq!(
                lookup(route).install_missing_keys(),
                route != RetransmissionRoute::Direct,
                "{route:?}"
            );
        }
    }

    #[test]
    fn history_bundles_never_trigger_sender_key_repairs() {
        for route in [RetransmissionRoute::Group, RetransmissionRoute::Status] {
            assert!(!lookup(route).repair_missing_sender_key(true));
            let session = lookup(route).found(true).admitted();
            assert!(!session.refresh_sender_key());
            assert!(!session.rotate_sender_key(false, false));
            assert!(lookup(route).found(false).admitted().refresh_sender_key());
        }
    }

    #[test]
    fn rotation_is_group_only_after_rate_admission() {
        for route in ROUTES {
            let session = lookup(route).found(false).admitted();
            assert_eq!(
                session.rotate_sender_key(false, false),
                route == RetransmissionRoute::Group
            );
            assert!(!session.rotate_sender_key(true, false));
            assert!(!session.rotate_sender_key(false, true));
            assert_eq!(session.reconciled().route(), route);
        }
    }

    #[test]
    fn own_devices_and_direct_messages_bypass_operator_throttling() {
        for route in ROUTES {
            let admission = route.device_checked(true, false).unwrap();
            assert!(!admission.operator_policy_applies(true));
            assert_eq!(
                admission.operator_policy_applies(false),
                route.uses_sender_key()
            );
        }
    }
}
