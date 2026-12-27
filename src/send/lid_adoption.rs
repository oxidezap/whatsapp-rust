//! Durable-pair adoption for cached DM hits.

use super::*;

impl Client {
    #[inline(never)]
    pub(super) async fn scoped_pair_verdict(
        &self,
        phone: &str,
        lid: &str,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<crate::client::PairVerdict, SendError> {
        use futures::FutureExt as _;

        let read = self.pair_verdict(phone, lid).fuse();
        futures::pin_mut!(read);
        let verdict = futures::select_biased! {
            error = self.wait_cold_lid_scope_retired(scope).fuse() => return Err(error),
            verdict = read.as_mut() => verdict,
        };
        self.ensure_cold_lid_scope_ref_current(scope)?;
        Ok(verdict)
    }

    #[inline(never)]
    pub(super) async fn confirm_dm_phone_route(
        &self,
        to: &Jid,
        wire: &Jid,
        outcome: Option<&ColdLidOutcome>,
        devices: &[Jid],
        encryption: &[Jid],
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<Option<Jid>, SendError> {
        use crate::client::PairVerdict;
        use futures::FutureExt as _;

        let read = self.lid_pn_cache.get_current_lid(&to.user).fuse();
        futures::pin_mut!(read);
        let forward = futures::select_biased! {
            error = self.wait_cold_lid_scope_retired(scope).fuse() => return Err(error),
            forward = read.as_mut() => forward,
        };
        self.ensure_cold_lid_scope_ref_current(scope)?;

        let conflict = SendInternalError::DmRecipientIdentityConflict;
        let expected = match outcome {
            Some(ColdLidOutcome::Resolved(lid)) if forward.as_deref() != Some(lid.as_str()) => {
                return Err(conflict.into());
            }
            _ if wire.server.is_lid_family() && forward.as_deref() != Some(wire.user.as_str()) => {
                return Err(conflict.into());
            }
            _ => forward,
        };
        let Some(lid) = expected else {
            return Ok(None);
        };

        // The roster can refresh the pair, and a memo hit can retain an old
        // Signal address. Compare the address that will actually be encrypted.
        if devices.iter().zip(encryption).any(|(device, signal)| {
            device.user == wire.user
                && (device.server.is_lid_family() == wire.server.is_lid_family())
                && (!signal.server.is_lid_family() || signal.user != lid)
        }) {
            return Err(conflict.into());
        }
        match self.scoped_pair_verdict(&to.user, &lid, scope).await? {
            PairVerdict::Current => Ok(wire.server.is_lid_family().then(|| Jid::pn(&to.user))),
            PairVerdict::RetiredPhone { current } if wire.server.is_lid_family() => {
                Ok(Some(Jid::pn(&current)))
            }
            _ => Err(conflict.into()),
        }
    }

    /// Precedence verdict and scoped adoption for one cached DM
    /// hit, boxed by the caller so its state stays out of the send
    /// branch future frame. Returns whether the caller must
    /// re-resolve from the server instead of using the cached pair.
    #[inline(never)]
    pub(super) async fn adopt_superseded_durable_pair(
        &self,
        to: &Jid,
        lid: &str,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<bool, SendError> {
        use futures::FutureExt as _;
        let verdict = self.scoped_pair_verdict(&to.user, lid, scope).await?;
        let newer = match verdict {
            crate::client::PairVerdict::Current
            | crate::client::PairVerdict::RetiredPhone { .. } => return Ok(false),
            crate::client::PairVerdict::Superseded { lid } => lid,
            // Conflict, Absent, and Unknown all leave the cached
            // pair rejected or unproven: re-resolve from the
            // server instead of falling through to it on the wire.
            crate::client::PairVerdict::Conflict
            | crate::client::PairVerdict::Absent
            | crate::client::PairVerdict::Unknown => return Ok(true),
        };
        let learn = self
            .adopt_durable_lid_pn_mapping_scoped(&newer, &to.user, scope.to_owned())
            .fuse();
        futures::pin_mut!(learn);
        let outcome = futures::select_biased! {
            error = self.wait_cold_lid_scope_retired(scope).fuse() => {
                return Err(error);
            }
            outcome = learn.as_mut() => outcome,
        };
        match outcome {
            Ok(()) => {}
            Err(crate::client::ScopedLearnError::Stale) => {
                return Err(ClientError::StaleConnectionGeneration.into());
            }
            Err(crate::client::ScopedLearnError::Learn(e)) => {
                log::warn!(
                    "Failed to adopt durable LID mapping for {}: {e:?}",
                    to.observe()
                );
            }
        }
        self.ensure_cold_lid_scope_ref_current(scope)?;
        // Adoption declined under the guard (a newer
        // learn landed, or a reread failed): the wire
        // must not keep the retired LID, so re-resolve
        // from the server instead.
        let verdict = self.scoped_pair_verdict(&to.user, &newer, scope).await?;
        // A durable-only `Current` does not prove adoption
        // landed: a declined worker leaves the old pair cached
        // while the durable row alone reads current, and the
        // wire would keep the retired LID. Require the cache
        // itself to name the replacement both ways. A host
        // cache store can stall either read on external I/O, so
        // race the complete confirmation against retirement
        // like every other wait here.
        let cache_adopted = async {
            self.lid_pn_cache
                .get_current_lid(&to.user)
                .await
                .is_some_and(|current| current == newer)
                && self
                    .lid_pn_cache
                    .get_phone_number(&newer)
                    .await
                    .is_some_and(|owner| owner == to.user)
        }
        .fuse();
        futures::pin_mut!(cache_adopted);
        let cache_adopted = futures::select_biased! {
            error = self.wait_cold_lid_scope_retired(scope).fuse() => {
                return Err(error);
            }
            cache_adopted = cache_adopted.as_mut() => cache_adopted,
        };
        self.ensure_cold_lid_scope_ref_current(scope)?;
        Ok(verdict != crate::client::PairVerdict::Current || !cache_adopted)
    }
}
