//! Durable-pair adoption for cached DM hits.

use super::*;

impl Client {
    /// Precedence verdict and scoped adoption for one cached DM
    /// hit, boxed by the caller so its state stays out of the send
    /// branch future frame. Returns whether the caller must
    /// re-resolve from the server instead of using the cached pair.
    #[inline(never)]
    pub(super) async fn adopt_superseded_durable_pair(
        &self,
        to: &Jid,
        lid: &str,
        _persisted: bool,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<bool, SendError> {
        use futures::FutureExt as _;
        // Every cached hit, persisted or not, gets the
        // precedence verdict; adoption is scoped like the
        // resume above.
        let verdict = self.pair_verdict(&to.user, lid).fuse();
        futures::pin_mut!(verdict);
        let verdict = futures::select_biased! {
            error = self.wait_cold_lid_scope_retired(scope).fuse() => {
                return Err(error);
            }
            verdict = verdict.as_mut() => verdict,
        };
        self.ensure_cold_lid_scope_ref_current(scope)?;
        let newer = match verdict {
            crate::client::PairVerdict::Current => return Ok(false),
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
        let verdict = self.pair_verdict(&to.user, &newer).fuse();
        futures::pin_mut!(verdict);
        let verdict = futures::select_biased! {
            error = self.wait_cold_lid_scope_retired(scope).fuse() => {
                return Err(error);
            }
            verdict = verdict.as_mut() => verdict,
        };
        self.ensure_cold_lid_scope_ref_current(scope)?;
        // A durable-only `Current` does not prove adoption
        // landed: a declined worker leaves the old pair cached
        // while the durable row alone reads current, and the
        // wire would keep the retired LID. Require the cache
        // itself to name the replacement both ways. A host
        // cache store can stall either read on external I/O, so
        // race the complete confirmation against retirement
        // like every other wait here.
        let newer = newer.clone();
        let cache_adopted = async move {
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
