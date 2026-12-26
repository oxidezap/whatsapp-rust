use crate::client::Client;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use wacore::client::context::{GroupRoutingInfo, SendContextError, SendContextResolver};
use wacore::iq::prekeys::PreKeyFetchReason;
use wacore::libsignal::protocol::PreKeyBundle;
use wacore_binary::Jid;

fn resolver_error<E: std::error::Error + Send + Sync + 'static>(error: E) -> SendContextError {
    SendContextError::host(error)
}

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl SendContextResolver for Client {
    /// Recheck the retained certificate anchor under the fanout's account lock.
    async fn validate_prekey_account_identity(
        &self,
        jid: &Jid,
        bundle: &PreKeyBundle,
        guard: &wacore::client::context::SessionLockGuard,
    ) -> Result<(), SendContextError> {
        // A primary bundle never reads the companion anchor; resolving
        // one would read mapping state under its session lock for nothing.
        let account = wacore::types::jid::adv_account_jid(jid);
        // A bound alias anchors only while the pair still resolves back
        // locally; a mapping that moved during the fetch retires it.
        let bound_moved = match guard.anchor_alias(&account) {
            Some(Some(alias)) => {
                let (lid, phone) = if account.server.is_lid_family() {
                    (&account.user, &alias.user)
                } else {
                    (&alias.user, &account.user)
                };
                self.lid_pn_cache.pair_moved_local(lid, phone).await
            }
            _ => false,
        };
        let anchor = if jid.device == 0 {
            Ok(None)
        } else if bound_moved {
            // Only the alias fallback retires; a canonical LID own-slot
            // key still anchors under its held lock. A moved PN account's
            // own slot is the stale one, so it anchors nothing.
            if account.server.is_lid_family() {
                self.companion_anchor_identity(jid, None).await
            } else {
                Ok(None)
            }
        } else {
            match guard.anchor_alias(&account) {
                Some(alias) => self.companion_anchor_identity(jid, alias).await,
                // Planning drifted to an account the held locks do not
                // fence; it anchors nothing this round.
                None if guard.is_bound() => Ok(None),
                None => self.companion_account_identity(jid).await,
            }
        };
        self.check_prekey_account_identity(jid, bundle, anchor)
            .await
            .map_err(SendContextError::host)
    }

    fn sender_identity_role(&self) -> wacore::send::SenderIdentityRole {
        self.sending_identity_role()
    }

    async fn resolve_devices(&self, jids: &[Jid]) -> Result<Vec<Jid>, SendContextError> {
        // Only group sends resolve through here.
        self.get_group_user_devices_owned(jids.to_vec())
            .await
            .map(|(devices, _)| devices)
            .map_err(resolver_error)
    }

    async fn fetch_prekeys(
        &self,
        jids: &[Jid],
    ) -> Result<HashMap<Jid, PreKeyBundle>, SendContextError> {
        // The fan-out has its own batch-level handling; it wants the bundles only.
        self.fetch_pre_keys(jids, None)
            .await
            .map(|o| o.bundles)
            .map_err(resolver_error)
    }

    async fn fetch_prekeys_for_identity_check(
        &self,
        jids: &[Jid],
    ) -> Result<wacore::prekeys::PreKeyFetchOutcome, SendContextError> {
        self.fetch_prekeys_for_identity_check_guarded(
            jids,
            &wacore::client::context::SessionLockGuard::none(),
        )
        .await
    }

    async fn fetch_prekeys_for_identity_check_guarded(
        &self,
        jids: &[Jid],
        guard: &wacore::client::context::SessionLockGuard,
    ) -> Result<wacore::prekeys::PreKeyFetchOutcome, SendContextError> {
        self.fetch_pre_keys_guarded(jids, Some(PreKeyFetchReason::Identity), guard)
            .await
            .map_err(|e| {
                // Re-wrap server errors as wacore::ServerErrorCode so
                // encrypt_for_devices can downcast across crate boundaries
                if let Some(code) = crate::error::ErrorChainExt::server_rejection(&e) {
                    return SendContextError::Server(wacore::request::ServerErrorCode {
                        code: code.code,
                        text: code.text.to_string(),
                        error_type: code.error_type.map(str::to_string),
                        backoff: code.backoff,
                    });
                }
                resolver_error(e)
            })
    }

    async fn resolve_group_routing_info(
        &self,
        jid: &Jid,
    ) -> Result<Arc<GroupRoutingInfo>, SendContextError> {
        self.groups()
            .routing_info(jid)
            .await
            .map_err(SendContextError::host)
    }

    async fn get_lid_for_phone(&self, phone_user: &str) -> Option<wacore_binary::CompactString> {
        self.lid_pn_cache.reciprocal_lid(phone_user).await
    }

    fn on_local_identity_change(&self, jid: &Jid) {
        self.react_to_local_identity_change(
            jid,
            wacore::libsignal::protocol::IdentityChange::ReplacedExisting,
        );
    }

    fn on_local_identity_change_with_keys(
        &self,
        jid: &Jid,
        change: wacore::libsignal::protocol::IdentityChange,
    ) {
        self.react_to_local_identity_change(jid, change);
    }

    fn on_unkeyable_devices(&self, reason: wacore::stats::UnkeyableDevice, count: u64) {
        self.stats.record_unkeyable_devices(reason, count);
    }

    async fn lock_device_sessions(
        &self,
        device_jids: &[Jid],
    ) -> wacore::client::context::SessionLockGuard {
        use wacore::client::context::SessionLockGuard;
        if device_jids.is_empty() {
            return SessionLockGuard::none();
        }
        // Reuse the DM path's helpers so both lock the identical per-device
        // mutexes, with the anchor bindings validation reads back.
        let (guards, bound) = self.lock_device_session_guards(device_jids).await;
        bound.holding(Box::new(guards))
    }
}

impl Client {
    /// Derive omission permission from the current validated persisted binding,
    /// never from a device-number heuristic or a missing account certificate.
    pub(crate) fn sending_identity_role(&self) -> wacore::send::SenderIdentityRole {
        use wacore::send::SenderIdentityRole;
        let snapshot = self.persistence_manager.get_device_snapshot();
        #[cfg(feature = "mobile-core")]
        if let Some(session) = self.primary_mobile_session() {
            return if session.validate_device(&snapshot).is_ok() {
                session
                    .primary_identity_policy()
                    .map(SenderIdentityRole::MobilePrimary)
                    .unwrap_or(SenderIdentityRole::Unknown)
            } else {
                SenderIdentityRole::Unknown
            };
        }
        #[cfg(feature = "mobile-core")]
        if let Some(session) = self.mobile_companion_session() {
            return if session.validate_device(&snapshot).is_ok() {
                SenderIdentityRole::Companion
            } else {
                SenderIdentityRole::Unknown
            };
        }
        if snapshot.mobile_session.is_some() {
            SenderIdentityRole::Unknown
        } else {
            SenderIdentityRole::Companion
        }
    }
}

#[cfg(test)]
mod resolver_error_tests {
    use super::resolver_error;
    use crate::ErrorChainExt;

    #[test]
    fn preserves_iq_timeout_and_server_rejection() {
        let iq_timeout = crate::request::IqError::Timeout;
        assert!(resolver_error(iq_timeout).is_timeout());

        let wrapped_timeout = crate::usync::DeviceSyncError::from(crate::request::IqError::Timeout);
        assert!(resolver_error(wrapped_timeout).is_timeout());

        for rejection in [
            resolver_error(crate::test_utils::server_error_iq(
                429,
                "rate-overlimit",
                Some("wait"),
                Some(7),
            )),
            resolver_error(crate::usync::DeviceSyncError::from(
                crate::test_utils::server_error_iq(429, "rate-overlimit", Some("wait"), Some(7)),
            )),
        ] {
            let server = rejection.server_rejection().expect("typed rejection");
            assert_eq!(server.code, 429);
            assert_eq!(server.error_type, Some("wait"));
            assert_eq!(server.backoff, Some(7));
        }
    }
}
