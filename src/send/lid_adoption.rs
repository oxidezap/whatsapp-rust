//! Durable-pair adoption for cached DM hits.

use super::*;

/// Route evidence carried into DM preparation when the cache alone cannot
/// supply an ordinary current pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ColdLidOutcome {
    Resolved(wacore_binary::CompactString),
    /// The old number still routes to this LID on a migrated sender.
    RetiredAlias(wacore_binary::CompactString),
    /// The server answered and returned no LID for the queried number.
    AnsweredNoLid,
    /// An empty server reply for a retired alias permits only native PN sessions.
    NativePhone(wacore_binary::CompactString),
    /// The query itself failed, so nothing is known.
    Failed,
}

enum NativePhonePrecedence {
    Stable,
    Current(wacore_binary::CompactString),
    Adopt(String),
}

mod publication;
pub(crate) use publication::{DmRepairFence, NativePhonePublication};

impl DmSentFanout {
    pub(super) fn original_peer(&self) -> Option<DmOriginalPeer> {
        let addressing = self.devices.signal_addressing()?;
        let signals = addressing
            .encryption()
            .get(..self.devices.recipient_devices().len())?;
        let (first, rest) = signals.split_first()?;
        rest.iter()
            .all(|signal| same_dm_peer(signal, first))
            .then(|| DmOriginalPeer {
                address: first.to_non_ad(),
                primary: self.primary.as_ref().and_then(|identity| {
                    Some((identity.key.as_ref().try_into().ok()?, identity.epoch))
                }),
            })
    }
}

impl Client {
    pub(super) async fn resend_scheduled_dm(
        &self,
        chat: &Jid,
        message_id: &str,
        mut targets: DmRepairTargets,
        scheduled: ScheduledDmRepair,
        reservation: std::sync::Arc<futures::future::AbortHandle>,
    ) -> Result<(), SendError> {
        // The writer can revoke the native peer up to the transport write.
        // Keep our independently authorized companions out of that frame.
        let mut own_result = Ok(());
        if matches!(targets.cold_outcome, Some(ColdLidOutcome::NativePhone(_))) {
            let device = self.persistence_manager.get_device_snapshot();
            let own: Vec<_> = targets
                .uncovered
                .extract_if(.., |jid| {
                    crate::retry::is_own_account_jid(jid, device.pn.as_ref(), device.lid.as_ref())
                })
                .collect();
            if !own.is_empty() {
                let companions = DmRepairTargets {
                    recipient: targets.recipient.clone(),
                    uncovered: own,
                    cold_outcome: None,
                    original_peer: None,
                    upgrade: None,
                };
                own_result = self
                    .resend_scheduled_dm_batch(
                        chat,
                        message_id,
                        companions,
                        &scheduled,
                        reservation.clone(),
                    )
                    .await;
            }
        }
        if !targets.uncovered.is_empty() && !reservation.is_aborted() {
            self.resend_scheduled_dm_batch(chat, message_id, targets, &scheduled, reservation)
                .await?;
        }
        own_result
    }

    pub(super) async fn resolve_own_dm_repair_devices(
        &self,
        chat: &Jid,
        own: &Jid,
        own_lid: Option<&Jid>,
        addressed: &DmSentFanout,
        unreached: &[Jid],
        scope: &ColdLidScopeRef<'_>,
    ) -> Option<DmRepairTargets> {
        let (devices, _) = self
            .race_cold_lid_read(scope, async {
                self.refresh_user_devices(vec![own.to_non_ad()]).await?;
                self.get_devices_from_registry_checked(own).await
            })
            .await
            .ok()?
            .ok()?;
        let recipient = addressed
            .devices
            .recipient_devices()
            .first()
            .map_or_else(|| chat.to_non_ad(), Jid::to_non_ad);
        let mut devices = devices?;
        if recipient.is_lid() {
            let own_lid = own_lid?;
            for device in &mut devices {
                *device = own_lid.with_device_hosting(device.device, device.is_hosted());
            }
        }
        let fresh = wacore::send::ResolvedDmDevices::new(devices, own, own_lid);
        let uncovered = devices_missed_by_send(
            addressed.devices.devices(),
            unreached,
            fresh.own_other_devices(),
            None,
        );
        (!uncovered.is_empty()).then_some(DmRepairTargets {
            recipient,
            uncovered,
            cold_outcome: None,
            original_peer: None,
            upgrade: None,
        })
    }

    pub(super) async fn resolve_dm_repair_lid(
        &self,
        chat: &Jid,
        candidate: Option<&str>,
        original: Option<&DmOriginalPeer>,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<Option<ColdLidOutcome>, SendError> {
        let outcome = match candidate {
            Some(lid) => self.resolve_cached_dm_lid(chat, lid, scope).await?,
            None => None,
        };
        // Migration permits a retired alias for a new chat, but cannot change
        // the Signal peer of a phone-addressed retransmission.
        if !original.is_some_and(|peer| same_dm_peer(&peer.address, chat)) {
            return Ok(outcome);
        }
        match (&outcome, candidate) {
            (Some(ColdLidOutcome::RetiredAlias(lid)), _) => {
                self.query_dm_phone(chat, scope, Some(lid)).await
            }
            (_, None) => {
                let retired = self
                    .race_cold_lid_read(
                        scope,
                        self.lid_pn_cache.retired_phone_owner_checked(&chat.user),
                    )
                    .await?;
                match retired {
                    Ok(Some(lid)) => self.query_dm_phone(chat, scope, Some(&lid)).await,
                    Ok(None) => Ok(None),
                    Err(_) => Ok(Some(ColdLidOutcome::Failed)),
                }
            }
            _ => Ok(outcome),
        }
    }

    /// PN-to-LID resolution for one DM send. Outlined from
    /// `send_dm_branch` so the cold path's locals do not live across
    /// the whole send state machine.
    #[inline(never)]
    pub(super) async fn resolve_cold_lid_for_dm_send(
        &self,
        to: &Jid,
        device_snapshot: &crate::store::Device,
        account_revision: u64,
    ) -> Result<Option<ColdLidOutcome>, SendError> {
        // The scope is bound to the snapshot the send branch already
        // read, before the cache await, and revalidated after it: a
        // stale cache hit must not proceed with this sender after a
        // move.
        let scope = self.cold_lid_scope_from_snapshot(device_snapshot, account_revision);
        // Race the cache read against retirement like the cold
        // query: a host-supplied remote cache can stall, and a
        // retired scope must not wait on it. The post-read
        // check still runs on both hits and misses.
        let cached = self
            .race_cold_lid_read(
                &scope,
                self.lid_pn_cache.get_current_lid_and_persisted(&to.user),
            )
            .await?;
        // A storage-only pair (cache eviction, retired caller number)
        // resumes here, under the send scope: the owned resume worker
        // records, persists and migrates it, so wire resolution never
        // addresses the LID slot ahead of discovery migration and a
        // retired send cannot leave a half-written cache pair behind.
        let cached = match cached {
            Some(cached) => Some(cached),
            None => {
                let backend = self.persistence_manager.backend();
                let entry = self
                    .race_cold_lid_read(&scope, backend.get_pn_mapping(&to.user))
                    .await?;
                match entry {
                    Ok(Some(entry)) => Some((entry.lid.into(), false, true)),
                    Ok(None) => match self
                        .race_cold_lid_read(&scope, self.lid_pn_cache.retired_phone_owner(&to.user))
                        .await?
                    {
                        Some(lid) => {
                            return Box::pin(self.query_dm_phone(to, &scope, Some(&lid))).await;
                        }
                        _ => None,
                    },
                    Err(e) => {
                        // Not absence: the cold query below re-resolves
                        // from the server instead of trusting a failed
                        // durable read as an unmapped peer.
                        log::warn!("Durable LID lookup for {} failed: {e:?}", to.observe());
                        None
                    }
                }
            }
        };
        match cached {
            None => Box::pin(self.query_dm_phone(to, &scope, None)).await,
            Some((lid, persisted, migration_pending)) => {
                if !persisted || migration_pending {
                    let outcome = self
                        .race_cold_lid_read(
                            &scope,
                            self.resume_lid_pn_migration_scoped(&lid, &to.user, scope.to_owned()),
                        )
                        .await?;
                    match outcome {
                        Ok(()) => {}
                        Err(crate::client::ScopedLearnError::Stale) => {
                            return Err(ClientError::StaleConnectionGeneration.into());
                        }
                        Err(crate::client::ScopedLearnError::Learn(e)) => {
                            log::warn!(
                                "Failed to resume LID migration for {}: {e:?}",
                                to.observe()
                            );
                        }
                    }
                }
                Box::pin(self.resolve_cached_dm_lid(to, &lid, &scope)).await
            }
        }
    }

    #[inline(never)]
    pub(super) async fn scoped_pair_verdict(
        &self,
        phone: &str,
        lid: &str,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<crate::client::PairVerdict, SendError> {
        self.race_cold_lid_read(scope, self.pair_verdict(phone, lid))
            .await
    }

    #[inline(never)]
    pub(super) fn confirm_dm_phone_route<'a>(
        &'a self,
        to: &'a Jid,
        wire: &'a Jid,
        outcome: Option<&'a ColdLidOutcome>,
        devices: &'a [Jid],
        encryption: &'a [Jid],
        scope: &'a ColdLidScopeRef<'_>,
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<Jid>, SendError>> {
        Box::pin(async move {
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
                PairVerdict::RetiredPhone { current }
                    if wire.server.is_lid_family()
                        && !matches!(outcome, Some(ColdLidOutcome::AnsweredNoLid)) =>
                {
                    Ok(Some(Jid::pn(&current)))
                }
                _ => Err(conflict.into()),
            }
        })
    }

    #[inline(never)]
    pub(super) async fn resolve_cached_dm_lid(
        &self,
        to: &Jid,
        lid: &str,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<Option<ColdLidOutcome>, SendError> {
        use crate::client::PairVerdict;

        let verdict = self.scoped_pair_verdict(&to.user, lid, scope).await?;
        match &verdict {
            PairVerdict::Current => return Ok(None),
            PairVerdict::RetiredPhone { .. } => {
                // This alias proves a LID route. A phone-addressed send must
                // resolve the original number with the server.
                let migrated = self
                    .race_cold_lid_read(scope, self.is_lid_migrated())
                    .await?;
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
        self.query_dm_phone(
            to,
            scope,
            matches!(verdict, PairVerdict::RetiredPhone { .. }).then_some(lid),
        )
        .await
    }

    async fn query_dm_phone(
        &self,
        to: &Jid,
        scope: &ColdLidScopeRef<'_>,
        retired: Option<&str>,
    ) -> Result<Option<ColdLidOutcome>, SendError> {
        let outcome = self.cold_query_lid_for_pn(to, scope).await?;
        if let Some(lid) = retired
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
        self.race_cold_lid_read(
            scope,
            self.lid_pn_cache.get_forward_candidate_checked(&to.user),
        )
        .await
    }

    async fn scoped_dm_durable_lid(
        &self,
        to: &Jid,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<Option<wacore_binary::CompactString>, SendError> {
        let backend = self.persistence_manager.backend();
        let row = self
            .race_cold_lid_read(scope, backend.get_pn_mapping(&to.user))
            .await??;
        Ok(row.map(|row| row.lid.into()))
    }

    pub(super) async fn scoped_dm_wire_jid(
        &self,
        to: &Jid,
        scope: &ColdLidScopeRef<'_>,
        outcome: Option<&ColdLidOutcome>,
    ) -> Result<Jid, SendError> {
        // A live empty answer rules out routing through the old chat, even
        // when a migrated account can still resolve that historical alias.
        if matches!(outcome, Some(ColdLidOutcome::NativePhone(_))) {
            self.ensure_cold_lid_scope_ref_current(scope)?;
            return Ok(to.to_non_ad());
        }
        self.race_cold_lid_read(scope, self.resolve_dm_wire_jid(to))
            .await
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

    pub(super) fn recheck_native_phone_route<'a>(
        &'a self,
        to: &'a Jid,
        retired_lid: &'a str,
        scope: &'a ColdLidScopeRef<'_>,
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<ColdLidOutcome>, SendError>> {
        Box::pin(async move {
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
        })
    }

    #[inline(never)]
    pub(super) async fn resolve_devices_for_dm_route(
        &self,
        to: &Jid,
        wire: &Jid,
        (own, own_lid): (&Jid, Option<&Jid>),
        freshness: crate::cache::Freshness,
        outcome: Option<&ColdLidOutcome>,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<std::sync::Arc<wacore::send::ResolvedDmDevices>, SendError> {
        use crate::client::DmRecipientRoster;

        let (to, roster) = if matches!(outcome, Some(ColdLidOutcome::NativePhone(_))) {
            if !wire.server.is_pn_family() || wire.user != to.user {
                return Err(SendInternalError::DmRecipientIdentityConflict.into());
            }
            (wire, DmRecipientRoster::NativePhone)
        } else {
            (to, DmRecipientRoster::MappingAware)
        };
        Ok(self
            .race_cold_lid_read(
                scope,
                self.resolve_dm_devices_with_roster(to, wire, own, own_lid, freshness, roster),
            )
            .await??)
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
                native: None,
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
            if retained.has_peer
                && let Some(ColdLidOutcome::NativePhone(retired)) = outcome
            {
                retained.native = Some(Box::new(NativePhonePublication::new(
                    self,
                    wire,
                    retired.clone(),
                    scope,
                )));
            }
            Ok(retained)
        })
    }

    pub(super) async fn scoped_dm_primary_identity(
        &self,
        peer: &Jid,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<Option<std::sync::Arc<[u8]>>, SendError> {
        let anchor = wacore::types::jid::adv_account_jid(peer).to_protocol_address();
        let backend = self.persistence_manager.backend();
        let key = self
            .race_cold_lid_read(
                scope,
                self.signal_cache.get_identity(&anchor, backend.as_ref()),
            )
            .await?;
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
        let outcome = self
            .race_cold_lid_read(
                scope,
                self.adopt_durable_lid_pn_mapping_scoped(newer, &to.user, scope.to_owned()),
            )
            .await?;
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
        // Adoption declined under the guard (a newer
        // learn landed, or a reread failed): the wire
        // must not keep the retired LID, so re-resolve
        // from the server instead.
        let verdict = self.scoped_pair_verdict(&to.user, newer, scope).await?;
        // The wire can use the replacement once both cache indexes agree.
        let cache_adopted = self
            .race_cold_lid_read(scope, async {
                self.lid_pn_cache
                    .get_current_lid(&to.user)
                    .await
                    .is_some_and(|current| current == newer)
                    && self
                        .lid_pn_cache
                        .get_phone_number(newer)
                        .await
                        .is_some_and(|owner| owner == to.user)
            })
            .await?;
        Ok(verdict == crate::client::PairVerdict::Current && cache_adopted)
    }
}
