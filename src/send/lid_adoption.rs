//! Durable-pair adoption for cached DM hits.

use super::*;

enum NativePhonePrecedence {
    Stable,
    Current(wacore_binary::CompactString),
    Adopt(String),
}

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

        let conflict = SendInternalError::DmRecipientIdentityConflict;
        let mut recipient_signals =
            devices
                .iter()
                .zip(encryption)
                .filter_map(|(device, signal)| {
                    let self_device = crate::retry::is_own_account_jid(
                        device,
                        scope.account_pn,
                        scope.account_lid,
                    );
                    let belongs_to_chat = device.user == wire.user
                        && device.server.is_lid_family() == wire.server.is_lid_family();
                    (belongs_to_chat || !self_device).then_some(signal)
                });
        if matches!(outcome, Some(ColdLidOutcome::NativePhone(_))) {
            self.ensure_cold_lid_scope_ref_current(scope)?;
            if !wire.server.is_pn_family()
                || wire.user != to.user
                || recipient_signals
                    .any(|signal| !signal.server.is_pn_family() || signal.user != to.user)
            {
                return Err(conflict.into());
            }
            return Ok(None);
        }

        let forward = match self.scoped_dm_forward_lid(to, scope).await? {
            Ok(forward) => forward,
            Err(_) => {
                // An empty lookup can authorize existing PN sessions if the
                // durable phone index and the actual fan-out agree.
                if matches!(outcome, Some(ColdLidOutcome::AnsweredNoLid))
                    && wire.server.is_pn_family()
                    && wire.user == to.user
                    && recipient_signals
                        .all(|signal| signal.server.is_pn_family() && signal.user == to.user)
                    && self.scoped_dm_durable_lid(to, scope).await?.is_none()
                {
                    return Ok(None);
                }
                return Err(conflict.into());
            }
        };

        let proved_lid = match outcome {
            Some(ColdLidOutcome::Resolved(lid) | ColdLidOutcome::RetiredAlias(lid)) => {
                Some(lid.as_str())
            }
            _ => None,
        };
        let wire_lid = wire.server.is_lid_family().then_some(wire.user.as_str());
        let observed_lid = recipient_signals
            .clone()
            .find(|jid| jid.server.is_lid_family());
        let expected = proved_lid
            .or(wire_lid)
            .or(forward.as_deref())
            .or_else(|| observed_lid.map(|jid| jid.user.as_str()));
        let Some(lid) = expected else {
            return Ok(None);
        };
        if wire_lid.is_some_and(|wire| wire != lid)
            || forward.as_deref().is_some_and(|forward| forward != lid)
            || recipient_signals
                .any(|signal| !signal.server.is_lid_family() || signal.user.as_str() != lid)
        {
            return Err(conflict.into());
        }
        match self.scoped_pair_verdict(&to.user, lid, scope).await? {
            PairVerdict::Current => Ok(wire
                .server
                .is_lid_family()
                .then(|| Jid::pn(to.user.as_str()))),
            PairVerdict::RetiredPhone { current } if wire.server.is_lid_family() => {
                Ok(Some(Jid::pn(&current)))
            }
            _ => Err(conflict.into()),
        }
    }

    #[inline(never)]
    pub(super) async fn resolve_cached_dm_lid(
        &self,
        to: &Jid,
        lid: &str,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<Option<ColdLidOutcome>, SendError> {
        use crate::client::PairVerdict;
        use futures::FutureExt as _;

        let verdict = self.scoped_pair_verdict(&to.user, lid, scope).await?;
        match &verdict {
            PairVerdict::Current => return Ok(None),
            PairVerdict::RetiredPhone { .. } => {
                // This alias proves a LID route. A phone-addressed send must
                // resolve the original number with the server.
                let migrated = self.is_lid_migrated().fuse();
                futures::pin_mut!(migrated);
                let migrated = futures::select_biased! {
                    error = self.wait_cold_lid_scope_retired(scope).fuse() => return Err(error),
                    migrated = migrated.as_mut() => migrated,
                };
                self.ensure_cold_lid_scope_ref_current(scope)?;
                if migrated {
                    return Ok(Some(ColdLidOutcome::RetiredAlias(lid.into())));
                }
            }
            PairVerdict::Superseded { lid: newer } => {
                if self.adopt_superseded_durable_pair(to, newer, scope).await? {
                    return Ok(None);
                }
            }
            PairVerdict::Conflict | PairVerdict::Absent | PairVerdict::Unknown => {}
        }
        let outcome = Box::pin(self.cold_query_lid_for_pn(to, scope)).await?;
        if matches!(verdict, PairVerdict::RetiredPhone { .. })
            && outcome == ColdLidOutcome::AnsweredNoLid
        {
            let replacement = self.recheck_native_phone_route(to, lid, scope).await?;
            return Ok(Some(
                replacement.unwrap_or_else(|| ColdLidOutcome::NativePhone(lid.into())),
            ));
        }
        Ok(Some(outcome))
    }

    pub(super) async fn scoped_dm_forward_lid(
        &self,
        to: &Jid,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<crate::cache_store::CacheResult<Option<wacore_binary::CompactString>>, SendError>
    {
        use futures::FutureExt as _;

        let read = self.lid_pn_cache.get_current_lid_checked(&to.user).fuse();
        futures::pin_mut!(read);
        let forward = futures::select_biased! {
            error = self.wait_cold_lid_scope_retired(scope).fuse() => return Err(error),
            forward = read.as_mut() => forward,
        };
        self.ensure_cold_lid_scope_ref_current(scope)?;
        Ok(forward)
    }

    async fn scoped_dm_durable_lid(
        &self,
        to: &Jid,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<Option<wacore_binary::CompactString>, SendError> {
        use futures::FutureExt as _;

        let backend = self.persistence_manager.backend();
        let read = backend.get_pn_mapping(&to.user).fuse();
        futures::pin_mut!(read);
        let row = futures::select_biased! {
            error = self.wait_cold_lid_scope_retired(scope).fuse() => return Err(error),
            row = read.as_mut() => row?,
        };
        self.ensure_cold_lid_scope_ref_current(scope)?;
        Ok(row.map(|row| row.lid.into()))
    }

    pub(super) async fn scoped_dm_wire_jid(
        &self,
        to: &Jid,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<Jid, SendError> {
        use futures::FutureExt as _;

        let read = self.resolve_dm_wire_jid(to).fuse();
        futures::pin_mut!(read);
        let wire = futures::select_biased! {
            error = self.wait_cold_lid_scope_retired(scope).fuse() => return Err(error),
            wire = read.as_mut() => wire,
        };
        self.ensure_cold_lid_scope_ref_current(scope)?;
        Ok(wire)
    }

    async fn native_phone_precedence(
        &self,
        to: &Jid,
        retired_lid: &str,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<NativePhonePrecedence, SendError> {
        use crate::client::PairVerdict;

        let (cached, durable) = match self.scoped_dm_forward_lid(to, scope).await? {
            Ok(Some(lid)) => (Some(lid), None),
            _ => {
                // Cache eviction loses historical ownership. Read the phone index
                // directly instead of testing the known other owner's LID.
                let durable = self.scoped_dm_durable_lid(to, scope).await?;
                let cached = self.scoped_dm_forward_lid(to, scope).await?.ok().flatten();
                (cached, durable)
            }
        };
        let candidate = match (&cached, durable) {
            (Some(lid), _) => lid.clone(),
            (None, Some(lid)) => lid,
            (None, None) => return Ok(NativePhonePrecedence::Stable),
        };
        match self
            .scoped_pair_verdict(&to.user, &candidate, scope)
            .await?
        {
            PairVerdict::Current => Ok(if cached.is_some() {
                NativePhonePrecedence::Current(candidate)
            } else {
                NativePhonePrecedence::Adopt(candidate.into())
            }),
            PairVerdict::Superseded { lid } => Ok(NativePhonePrecedence::Adopt(lid)),
            PairVerdict::RetiredPhone { .. } if candidate.as_str() == retired_lid => {
                Ok(NativePhonePrecedence::Stable)
            }
            PairVerdict::Absent if cached.is_none() => Ok(NativePhonePrecedence::Stable),
            _ => Err(SendInternalError::DmRecipientIdentityConflict.into()),
        }
    }

    pub(super) async fn recheck_native_phone_route(
        &self,
        to: &Jid,
        retired_lid: &str,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<Option<ColdLidOutcome>, SendError> {
        match self.native_phone_precedence(to, retired_lid, scope).await? {
            NativePhonePrecedence::Stable => Ok(None),
            NativePhonePrecedence::Current(lid) => Ok(Some(ColdLidOutcome::Resolved(lid))),
            NativePhonePrecedence::Adopt(lid) => {
                if self.adopt_superseded_durable_pair(to, &lid, scope).await? {
                    Ok(Some(ColdLidOutcome::Resolved(lid.into())))
                } else {
                    Err(SendInternalError::DmRecipientIdentityConflict.into())
                }
            }
        }
    }

    pub(super) async fn resolve_devices_for_dm_route(
        &self,
        to: &Jid,
        wire: &Jid,
        own: &Jid,
        own_lid: Option<&Jid>,
        freshness: crate::cache::Freshness,
        outcome: Option<&ColdLidOutcome>,
    ) -> Result<std::sync::Arc<wacore::send::ResolvedDmDevices>, SendError> {
        if matches!(outcome, Some(ColdLidOutcome::NativePhone(_))) {
            if !wire.server.is_pn_family() || wire.user != to.user {
                return Err(SendInternalError::DmRecipientIdentityConflict.into());
            }
            Ok(
                Box::pin(self.resolve_dm_native_phone_devices(wire, own, own_lid, freshness))
                    .await?,
            )
        } else {
            Ok(self
                .resolve_dm_devices_memoized(to, wire, own, own_lid, freshness)
                .await?)
        }
    }

    pub(super) async fn resolve_dm_route_encryption_jids(
        &self,
        phone: &Jid,
        devices: &[Jid],
        outcome: Option<&ColdLidOutcome>,
    ) -> Vec<Jid> {
        if !matches!(outcome, Some(ColdLidOutcome::NativePhone(_))) {
            return self.resolve_encryption_jids(devices).await;
        }
        let mut encryption = Vec::with_capacity(devices.len());
        for device in devices {
            let signal = if device.server.is_pn_family() && device.user == phone.user {
                device.clone()
            } else {
                self.resolve_encryption_jid(device).await
            };
            encryption.push(signal);
        }
        encryption
    }

    #[inline(never)]
    pub(super) fn filter_dm_repair_addressing<'a>(
        &'a self,
        wire: &'a Jid,
        devices: Vec<Jid>,
        outcome: Option<&'a ColdLidOutcome>,
        original_peer: Option<&'a DmOriginalPeer>,
        upgrade: Option<&'a DmRepairUpgrade>,
        scope: &'a ColdLidScopeRef<'_>,
    ) -> wacore::runtime::BoxFuture<'a, Result<DmRepairAddressing, SendError>> {
        Box::pin(async move {
            let encryption = self
                .resolve_dm_route_encryption_jids(wire, &devices, outcome)
                .await;
            let native_still_current = if let Some(ColdLidOutcome::NativePhone(retired_lid)) =
                outcome
            {
                match self.native_phone_precedence(wire, retired_lid, scope).await {
                    Ok(precedence) => matches!(precedence, NativePhonePrecedence::Stable),
                    Err(SendError::Preparation(source))
                        if matches!(*source, SendInternalError::DmRecipientIdentityConflict) =>
                    {
                        false
                    }
                    Err(error) => return Err(error),
                }
            } else {
                true
            };
            let upgrade = upgrade.filter(|proof| proof.identity_is_current(self));
            let mut retained = DmRepairAddressing {
                devices: Vec::with_capacity(devices.len()),
                encryption: Vec::with_capacity(encryption.len()),
                has_peer: false,
            };
            for (device, signal) in devices.into_iter().zip(encryption) {
                let peer = !scope
                    .account_pn
                    .into_iter()
                    .chain(scope.account_lid)
                    .any(|own| same_dm_peer(&device, own));
                if peer
                    && (!native_still_current
                        || !(original_peer
                            .is_some_and(|original| same_dm_peer(&signal, &original.address))
                            || upgrade.is_some_and(|upgrade| upgrade.authorizes(&signal))))
                {
                    continue;
                }
                retained.has_peer |= peer;
                retained.devices.push(device);
                retained.encryption.push(signal);
            }
            Ok(retained)
        })
    }

    pub(super) async fn scoped_dm_primary_identity(
        &self,
        peer: &Jid,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<Option<std::sync::Arc<[u8]>>, SendError> {
        use futures::FutureExt as _;

        let anchor = wacore::types::jid::adv_account_jid(peer).to_protocol_address();
        let backend = self.persistence_manager.backend();
        let read = self
            .signal_cache
            .get_identity(&anchor, backend.as_ref())
            .fuse();
        futures::pin_mut!(read);
        let key = futures::select_biased! {
            error = self.wait_cold_lid_scope_retired(scope).fuse() => return Err(error),
            key = read.as_mut() => key,
        };
        self.ensure_cold_lid_scope_ref_current(scope)?;
        Ok(key.ok().flatten())
    }

    pub(super) async fn scoped_dm_primary_key(
        &self,
        peer: &Jid,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<Option<[u8; 32]>, SendError> {
        Ok(self
            .scoped_dm_primary_identity(peer, scope)
            .await?
            .and_then(|key| key.as_ref().try_into().ok()))
    }

    pub(super) async fn dm_repair_lid_upgrade(
        &self,
        chat: &Jid,
        wire: &Jid,
        original_key: &[u8; 32],
        epoch: u64,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<Option<DmRepairUpgrade>, SendError> {
        let Ok(Some(lid)) = self.scoped_dm_forward_lid(chat, scope).await? else {
            return Ok(None);
        };
        let lid = Jid::lid(lid);
        if wire.server.is_lid_family() && !same_dm_peer(wire, &lid) {
            return Ok(None);
        }
        let continuity = &self.signal_cache.identity_continuity;
        let users = [chat.user.as_str(), lid.user.as_str()];
        if !continuity.unchanged_primary_for(Some(epoch), users) {
            return Ok(None);
        }

        // A current directory pair can represent a recycled number. Compare
        // against the send's key even if first discovery moved the PN anchor.
        if self.scoped_dm_primary_key(&lid, scope).await?.as_ref() != Some(original_key)
            || self
                .scoped_pair_verdict(&chat.user, &lid.user, scope)
                .await?
                != crate::client::PairVerdict::Current
            || !continuity.unchanged_primary_for(Some(epoch), users)
        {
            return Ok(None);
        }
        Ok(Some(DmRepairUpgrade {
            phone: chat.to_non_ad(),
            lid,
            epoch,
        }))
    }

    #[inline(never)]
    async fn adopt_superseded_durable_pair(
        &self,
        to: &Jid,
        newer: &str,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<bool, SendError> {
        use futures::FutureExt as _;

        let learn = self
            .adopt_durable_lid_pn_mapping_scoped(newer, &to.user, scope.to_owned())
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
        let verdict = self.scoped_pair_verdict(&to.user, newer, scope).await?;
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
                    .get_phone_number(newer)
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
        Ok(verdict == crate::client::PairVerdict::Current && cache_adopted)
    }
}
