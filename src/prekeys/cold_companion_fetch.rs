use super::*;

pub(super) struct ColdCompanionFetch<'a> {
    pub(super) requested: &'a [Jid],
    pub(super) companions: Vec<Jid>,
    pub(super) primaries: Vec<Jid>,
    pub(super) reason: Option<PreKeyFetchReason>,
    pub(super) pq_support: bool,
    pub(super) guard: Option<&'a wacore::client::context::SessionLockGuard>,
    pub(super) epoch: Option<u64>,
}

impl Client {
    #[inline(never)]
    pub(super) async fn recover_cold_prekey_companions(
        &self,
        outcome: &mut wacore::prekeys::PreKeyFetchOutcome,
        fetch: ColdCompanionFetch<'_>,
    ) -> Result<(), PreKeyFetchError> {
        let ColdCompanionFetch {
            requested: jids,
            companions: cold_companions,
            primaries: bootstrap_primaries,
            reason: refetch_reason,
            pq_support,
            guard,
            epoch: bootstrap_epoch,
        } = fetch;
        // A refused cold primary leaves companions unanchored; recover its
        // anchor as bootstrap does. Only explicit refusals spend round
        // trips, and failure drops only that primary's companions.
        let missing_primaries: Vec<Jid> = bootstrap_primaries
            .iter()
            .filter(|primary| {
                // Verdict codes only: throttling/faults keep the prompt drop.
                !outcome.bundles.contains_key(*primary)
                    && outcome.rejected.iter().any(|entry| {
                        entry.jid.device == 0
                            && entry.jid.to_non_ad() == primary.to_non_ad()
                            && matches!(entry.code, 400 | 403 | 404 | 406)
                    })
            })
            .cloned()
            .collect();
        let mut recovered_identities: std::collections::HashMap<Jid, IdentityKeyBytes> =
            std::collections::HashMap::new();
        if !missing_primaries.is_empty() {
            use futures::StreamExt as _;
            let recovered: Vec<(Jid, Result<QueriedAccountIdentity, AdvIdentityQueryError>)> =
                futures::stream::iter(missing_primaries)
                    .map(|primary| async move {
                        // The shared permit bounds recovery across sends.
                        let _query = self.adv_bootstrap().queries.acquire().await;
                        let result = self.query_account_identity_key(&primary, None, None).await;
                        (primary, result)
                    })
                    .buffer_unordered(ADV_BOOTSTRAP_CONCURRENCY)
                    .collect()
                    .await;
            for (primary, result) in recovered {
                match result {
                    Ok(queried) => {
                        let key = queried.key;
                        // Alias conflict is local; queried alias fences moves.
                        if !matches!(
                            self.persist_adv_bootstrap_identity_with_alias_in_epoch(
                                &primary,
                                &key,
                                queried.parked_epoch.unwrap_or(bootstrap_epoch),
                                queried.alias,
                                None,
                            )
                            .await,
                            Ok(true)
                        ) {
                            log::debug!(
                                "cold primary identity recovery for {} conflicts with a \
                                 stored alias; its companions stay unkeyed this round",
                                primary.observe()
                            );
                            continue;
                        }
                        recovered_identities.insert(primary, key);
                    }
                    Err(error) => {
                        log::debug!(
                            "cold primary identity recovery for {} failed: {error:?}; \
                             its companions stay unkeyed this round",
                            primary.observe()
                        );
                    }
                }
            }
        }
        authenticate_cold_primary_bundles(
            outcome,
            &cold_companions,
            &bootstrap_primaries,
            &recovered_identities,
            authenticated_primary_identity,
        )?;
        // Remember cold anchors first: fanout validates before installing
        // any primary, and the fence excludes publication lock-free.
        let mut conflicted = Vec::new();
        for jid in &bootstrap_primaries {
            let Some(bundle) = outcome.bundles.get(jid) else {
                continue;
            };
            let identity = *bundle.identity_key()?;
            let persisted = self
                .persist_adv_bootstrap_identity_in_epoch(
                    jid,
                    &IdentityKeyBytes::from_bytes(*identity.public_key().public_key_bytes()),
                    bootstrap_epoch,
                )
                .await;
            match persisted {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    if jids.contains(jid)
                        || jids
                            .iter()
                            .all(|device| wacore::types::jid::adv_account_jid(device) == *jid)
                    {
                        return Err(error.into());
                    }
                    // One unreadable account must not discard the rest of
                    // the batch; its companions stay unkeyed this round.
                    log::debug!(
                        "remembering the bootstrap anchor for {} failed: {error:?}; \
                         its companions stay unkeyed this round",
                        jid.observe()
                    );
                    conflicted.push(jid.clone());
                    outcome.bundles.retain(|device, _| {
                        device != jid
                            && !(cold_companions.contains(device)
                                && wacore::types::jid::adv_account_jid(device) == *jid)
                    });
                    continue;
                }
            }
            // A stale alias key predating the fetch drops only this
            // implicit account in a multi-account batch; a mid-fetch
            // change, an explicit primary, or a fetch naming only this
            // account fails, so a caller asking for one contact learns
            // its anchor conflicts instead of silently losing it.
            let explicit = jids.contains(jid)
                || jids
                    .iter()
                    .all(|device| wacore::types::jid::adv_account_jid(device) == *jid);
            // Under the caller's locks only the captured alias is read;
            // a host cache callback here could wait on those locks.
            let alias = match guard {
                Some(guard) => guard.anchor_alias(jid).and_then(|alias| alias.cloned()),
                None if explicit => None,
                None => self.device_list_identity_alias(jid).await,
            };
            let users = [
                jid.user.as_str(),
                alias.as_ref().map_or("", |a| a.user.as_str()),
            ];
            if explicit
                || !self
                    .signal_cache
                    .identity_continuity
                    .unchanged_primary_for(bootstrap_epoch, users)
            {
                return Err(PreKeyFetchError::PrimaryIdentityChanged);
            }
            conflicted.push(jid.clone());
            outcome.bundles.retain(|device, _| {
                device != jid
                    && !(cold_companions.contains(device)
                        && wacore::types::jid::adv_account_jid(device) == *jid)
            });
        }
        // Re-fetch only companions still lacking an own-slot anchor: an
        // omitted one must not delay the batch; unreadable drops alone.
        let mut anchors: Vec<(Jid, IdentityKeyBytes)> = Vec::new();
        // Anchors rescued from an alias slot, per primary: remembering one
        // fills the LID slot, so sibling companions reuse it instead of
        // reading the now-filled slot as a reason to skip the re-fetch.
        let mut rescued: Vec<(Jid, IdentityKeyBytes)> = Vec::new();
        for companion in &cold_companions {
            if outcome.bundles.contains_key(companion) {
                continue;
            }
            let primary = wacore::types::jid::adv_account_jid(companion);
            if conflicted.contains(&primary) {
                continue;
            }
            let anchor = match recovered_identities.get(&primary).or_else(|| {
                rescued
                    .iter()
                    .find(|(account, _)| *account == primary)
                    .map(|(_, key)| key)
            }) {
                Some(key) => Some(*key),
                None if primary.is_lid()
                    && matches!(self.cached_adv_account_identity(companion).await, Ok(None)) =>
                {
                    // The alias may have been learned during this fetch,
                    // after the caller's locks bound no alias for this
                    // account. Remember the anchor in the LID slot first:
                    // validation reads that locked slot, so a bundle
                    // certified by the alias key is not dropped as
                    // unanchored. The source alias rides along so the
                    // write is refused if the mapping moved off it, and a
                    // failed write only leaves this companion unkeyed.
                    // Resolve the source alias first, then capture the
                    // epoch before reading its key: learning the alias
                    // during this fetch is the rescue's premise, not a
                    // change to refuse, but a reset retiring the key
                    // after the read must refuse the write. Under the
                    // caller's locks only the in-memory reciprocal pair
                    // is read, never a host cache callback.
                    let bound = guard.and_then(|g| g.anchor_alias(&primary));
                    let alias = match bound {
                        // The bound alias anchors only while the pair
                        // still resolves back locally; a mapping that
                        // moved during the fetch retires that key.
                        Some(Some(alias))
                            if !self
                                .lid_pn_cache
                                .pair_moved_local(&primary.user, &alias.user)
                                .await =>
                        {
                            Some(alias.clone())
                        }
                        Some(Some(_)) => None,
                        // Persistence re-resolves the alias through the
                        // mapping store; under the caller's locks a custom
                        // store callback must never run, and its epoch is
                        // unavailable anyway, so this companion stays
                        // unkeyed this round.
                        Some(None) if self.lid_pn_cache.has_custom_store() => None,
                        Some(None) => self
                            .lid_pn_cache
                            .reciprocal_phone_number_local(&primary.user)
                            .await
                            .map(|pn| Jid::pn(&*pn)),
                        // Planning drifted outside the held bindings;
                        // no live alias lookup under the session fence.
                        None if guard.is_some_and(|g| g.is_bound()) => None,
                        None => self.reciprocal_identity_alias(&primary).await,
                    };
                    let epoch = self.signal_cache.identity_continuity.primary_snapshot();
                    let found = self
                        .companion_anchor_identity(companion, alias.as_ref())
                        .await
                        .ok()
                        .flatten()
                        .map(|key| (key, alias));
                    match found {
                        // A bound alias validates the re-fetch against its
                        // own slot under the held locks; remembering the
                        // anchor in the LID slot is only needed when
                        // validation will read that slot instead.
                        Some((key, _)) if matches!(bound, Some(Some(_))) => {
                            rescued.push((primary.clone(), key));
                            Some(key)
                        }
                        Some((key, alias)) => {
                            match self
                                .persist_adv_bootstrap_identity_with_alias_in_epoch(
                                    &primary, &key, epoch, alias, None,
                                )
                                .await
                            {
                                Ok(true) => {
                                    rescued.push((primary.clone(), key));
                                    Some(key)
                                }
                                Ok(false) => None,
                                Err(error) => {
                                    log::debug!(
                                        "remembering the rescued anchor for {} failed: {error:?}; \
                                     its companions stay unkeyed this round",
                                        primary.observe()
                                    );
                                    None
                                }
                            }
                        }
                        None => None,
                    }
                }
                None => None,
            };
            if let Some(anchor) = anchor {
                anchors.push((companion.clone(), anchor));
            }
        }
        let mut missing_companions: Vec<Jid> = Vec::new();
        for companion in &cold_companions {
            if anchors.iter().any(|(device, _)| device == companion)
                && !missing_companions.contains(companion)
            {
                missing_companions.push(companion.clone());
            }
        }
        if !missing_companions.is_empty() {
            let spec = match &refetch_reason {
                Some(reason) => {
                    PreKeyFetchSpec::with_reason(missing_companions.clone(), reason.clone())
                }
                None => PreKeyFetchSpec::new(missing_companions.clone()),
            }
            .with_account_identities(anchors.into_iter().collect())
            .with_pq_support(pq_support);
            match self.execute(spec).await {
                Ok(refetched) => {
                    for (jid, bundle) in refetched.bundles {
                        if missing_companions.contains(&jid) {
                            // A working bundle supersedes the stale refusal,
                            // which would read as unregistered downstream.
                            outcome.rejected.retain(|entry| entry.jid != jid);
                            outcome.bundles.insert(jid, bundle);
                        }
                    }
                    for rejected in refetched.rejected {
                        if missing_companions.contains(&rejected.jid) {
                            // The refetch verdict replaces the stale entry,
                            // code included, for downstream handling.
                            outcome.rejected.retain(|entry| entry.jid != rejected.jid);
                            outcome.rejected.push(rejected);
                        }
                    }
                }
                Err(error) => {
                    log::debug!(
                        "companion re-fetch after primary identity recovery failed: {error:?}; \
                     those companions stay unkeyed this round"
                    );
                }
            }
        }
        Ok(())
    }
}
