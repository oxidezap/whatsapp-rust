use super::*;

/// Whether `jid` addresses this account, given its two identities.
///
/// Both, because a JID reaches us as a phone number or a LID depending on the
/// thread's migration state, and only one of the two ever matches.
///
/// Addressing mode is part of the answer, not noise: WA Web's `isMeAccount`
/// keys on `isSameAccountAndAddressingMode`, so a peer LID whose digits happen
/// to spell our phone number is not us. `is_same_user_as` compares only the
/// user and would say it is — the same looseness `is_same_chat_as` exists to
/// guard, and the same rule `is_self_dm_recipient` already follows.
pub(crate) fn is_own_identity(own_pn: Option<&Jid>, own_lid: Option<&Jid>, jid: &Jid) -> bool {
    own_pn.is_some_and(|pn| pn.is_same_chat_as(jid))
        || own_lid.is_some_and(|lid| lid.is_same_chat_as(jid))
}

// The echoed token and issuance bucket each have independent merge rules.
impl Client {
    /// Whether `jid` is our own account (PN or LID). The privacy-token paths
    /// never attach to or issue for ourselves; a single source of truth keeps
    /// the message and call paths from drifting apart.
    pub(crate) fn is_own_jid(&self, jid: &Jid) -> bool {
        let snapshot = self.persistence_manager.get_device_snapshot();
        is_own_identity(snapshot.pn.as_ref(), snapshot.lid.as_ref(), jid)
    }

    /// Look up and include a privacy token in outgoing 1:1 message stanza nodes.
    ///
    /// Follows the fallback chain selected by [`wacore::iq::tctoken::choose_privacy_token`]:
    ///   1. tctoken — stored, non-empty, unexpired received trusted-contact token.
    ///   2. cstoken — `HMAC-SHA256(nct_salt, recipient_lid)` fallback, gated
    ///      independently on `wa_nct_token_send_enabled`.
    ///   3. No token — message sent without token (server may return 463).
    ///
    /// Returns whether a new tc token should be issued after send.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.send.maybe_tc_token", level = "debug", skip_all, fields(to = %to.observe())))]
    pub(super) async fn maybe_include_tc_token(
        &self,
        to: &Jid,
        extra_nodes: &mut Vec<Node>,
        sent_at: SendInstant,
    ) -> bool {
        use wacore::iq::abprops::web;
        use wacore::iq::tctoken::{
            PrivacyTokenChoice, build_cs_token_node, build_tc_token_node, choose_privacy_token,
            compute_cs_token, is_tc_token_expired_with_at, should_send_new_tc_token_with_at,
        };
        let now = sent_at.unix_secs();

        // Skip for own JID — no need to send a privacy token to ourselves.
        if self.is_own_jid(to) {
            return false;
        }

        // Bots and status broadcast don't participate in the privacy token system.
        if to.is_bot() || to.is_status_broadcast() {
            return false;
        }

        // Resolve the destination to an account LID once — reused for the tctoken
        // lookup key, the cstoken HMAC input, and issuance rate-limiting.
        let resolved_lid: Option<wacore_binary::CompactString> = if to.is_lid() {
            Some(to.user.clone())
        } else {
            self.lid_pn_cache.get_current_lid(&to.user).await
        };
        let token_key: &str = resolved_lid.as_deref().unwrap_or(&to.user);

        let backend = self.persistence_manager.backend();
        let tc_config = self.tc_token_config().await;

        let existing = match backend.get_tc_token(token_key).await {
            Ok(entry) => entry,
            Err(e) => {
                log::warn!(target: "Client/TcToken", "Failed to get tc_token for {}: {e}", to.observe());
                None
            }
        };

        // Issuance scheduling is independent of the AB props — WA Web's sendTcToken
        // in MsgJob.js fires regardless of whether a token was attached to the stanza.
        let should_issue_after_send = should_send_new_tc_token_with_at(
            existing.as_ref().and_then(|entry| entry.sender_timestamp),
            &tc_config,
            now,
        );

        // Bind the token payloads up front so the match arms encode the choice
        // without re-checking invariants that choose_privacy_token already proved.
        let valid_tc_token: Option<&wacore::types::byte_roles::TcToken> =
            existing.as_ref().and_then(|entry| {
                (!entry.token.is_empty()
                    && !is_tc_token_expired_with_at(entry.token_timestamp, &tc_config, now))
                .then_some(&entry.token)
            });
        // cstoken needs both the NCT salt and a resolved account LID.
        let snapshot = self.persistence_manager.get_device_snapshot();
        let cs_token_inputs: Option<(&[u8], &wacore_binary::CompactString)> =
            match (&snapshot.nct_salt, &resolved_lid) {
                (Some(salt), Some(lid)) => Some((salt.as_slice(), lid)),
                _ => None,
            };

        let nct_send_enabled = self
            .ab_props
            .is_enabled(web::WA_NCT_TOKEN_SEND_ENABLED)
            .await;

        let choice = choose_privacy_token(
            false,
            nct_send_enabled,
            valid_tc_token.is_some(),
            cs_token_inputs.is_some(),
        );
        match choice {
            PrivacyTokenChoice::TcToken => extra_nodes.extend(
                valid_tc_token
                    .as_ref()
                    .map(|token| build_tc_token_node(token)),
            ),
            PrivacyTokenChoice::CsToken => {
                extra_nodes.extend(cs_token_inputs.map(|(salt, lid_user)| {
                    // HMAC input is "user@lid" (account LID without device suffix),
                    // matching WA Web's accountLid.toString().
                    let recipient_lid = Jid::new(lid_user.as_str(), Server::Lid).to_string();
                    build_cs_token_node(&compute_cs_token(salt, &recipient_lid))
                }));
            }
            PrivacyTokenChoice::None => {}
        }
        log::debug!(target: "Client/TcToken", "privacy token for {}: {choice:?}", to.observe());

        should_issue_after_send
    }

    /// Identity forms whose issuance locks dedup one recipient across a
    /// PN-to-LID mapping learned mid-flight: the addressed form, the
    /// canonical resolved form, the issuance target itself, and, for a LID
    /// address, its reverse-mapped PN form when the pair is still current
    /// in both directions. A historical PN row whose current LID moved to
    /// another account is not included as a recipient form: that PN now
    /// belongs to a different recipient. It can still enter the set as the
    /// issuance target, which is correct: a historical LID resolving its
    /// issuance to that PN and a send to the PN itself issue the same IQ
    /// target, so one in-flight request must dedup the other.
    async fn tc_issuance_lock_ids(
        &self,
        to: &Jid,
        token_key: &str,
        issuance_jid: &Jid,
    ) -> Vec<Jid> {
        let mut ids = vec![to.to_non_ad()];
        let push_unique = |ids: &mut Vec<Jid>, jid: Jid| {
            if !ids.contains(&jid) {
                ids.push(jid);
            }
        };
        push_unique(&mut ids, issuance_jid.to_non_ad());
        if token_key != to.user {
            push_unique(&mut ids, Jid::lid(token_key));
        }
        if to.is_lid()
            && let Some(pn) = self.lid_pn_cache.get_phone_number(&to.user).await
            && self
                .lid_pn_cache
                .get_current_lid(&pn)
                .await
                .is_some_and(|lid| lid == to.user)
        {
            push_unique(&mut ids, Jid::pn(pn));
        }
        ids
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.send.issue_tc_token", level = "debug", skip_all, fields(to = %to.observe())))]
    pub(crate) async fn issue_tc_token_after_send(&self, to: &Jid) {
        use wacore::iq::tctoken::{IssuePrivacyTokensSpec, should_send_new_tc_token_with_at};

        // Bots and status broadcast don't participate in the privacy token system.
        if to.is_bot() || to.is_status_broadcast() {
            return;
        }

        // The sender timestamp that rate-limits issuance is only recorded
        // after the IQ succeeds, so every send in between would otherwise
        // spawn a duplicate issuance for the same recipient. Dedup locks
        // are namespaced full-JID forms covering every identity form of
        // this recipient (see `tc_issuance_lock_ids`): bare users collide
        // across the PN/LID namespaces, where PN X and LID X are different
        // accounts, and unprefixed full JIDs collide with the
        // identity-change reissue lock.
        let token_key = self.resolve_tc_token_key(to).await;
        let issuance_jid = self.resolve_issuance_jid(to).await;
        let lock_ids = self
            .tc_issuance_lock_ids(to, &token_key, &issuance_jid)
            .await;
        // Acquire in sorted key order: concurrent PN- and LID-addressed
        // sends build the same set in opposite insertion orders, and
        // opposite orders would let each hold its first lock, fail the
        // second try-lock, and both skip issuance.
        let mut lock_keys: Vec<String> = lock_ids
            .iter()
            .map(|jid| format!("tc-issue:{}", jid.to_non_ad_string()))
            .collect();
        lock_keys.sort();
        let mut in_flight = Vec::with_capacity(lock_keys.len());
        for key in &lock_keys {
            let mutex = self.session_lock_for(key).await;
            let Some(guard) = mutex.try_lock_arc() else {
                return;
            };
            in_flight.push(guard);
        }

        // Re-check eligibility under the locks: an overlapping send may
        // have recorded a fresh sender timestamp after this send's bucket
        // check ran, and re-issuing would waste an IQ on a token nobody
        // needs yet. Read only the canonical storage row, exactly like
        // `maybe_include_tc_token`: the bare PN user is another namespace's
        // storage key and its timestamp must never rate-limit this account.
        let sender_ts = match self
            .persistence_manager
            .backend()
            .get_tc_token(&token_key)
            .await
        {
            Ok(entry) => entry.and_then(|entry| entry.sender_timestamp),
            Err(_) => None,
        };
        let tc_config = self.tc_token_config().await;
        if !should_send_new_tc_token_with_at(sender_ts, &tc_config, self.runtime.wall_time_secs()) {
            return;
        }

        // WA Web's sendTcToken ignores the response body — the echoed token, if
        // any, is not the one we attach (that comes from the privacy_token
        // notification). Only the sender-side timestamp is recorded on success.
        // Record the IQ's own timestamp, not a fresh sample after the reply:
        // a slow IQ that straddles a bucket rollover must not mark the new
        // bucket as issued by a request that carried the old bucket's time.
        let issued_at = self.runtime.wall_time_secs();
        if let Err(e) = self
            .execute(IssuePrivacyTokensSpec::with_timestamp(
                std::slice::from_ref(&issuance_jid),
                issued_at,
            ))
            .await
        {
            log::debug!(target: "Client/TcToken", "Failed to issue tc_token for {}: {e}", issuance_jid.observe());
            return;
        }
        self.record_tc_token_sender_timestamp(to, issued_at).await;
    }

    /// Whether a fresh tctoken should be issued to `to`, rate-limited by the
    /// sender bucket. Independent of the 1:1 message AB props — WA Web schedules
    /// `sendTcToken` on its own cadence (`MsgJob`, `StartCall`) regardless of
    /// whether a token was attached to the outgoing stanza.
    #[cfg(feature = "voip-control")]
    pub(crate) async fn should_issue_tc_token(&self, to: &Jid) -> bool {
        use wacore::iq::tctoken::should_send_new_tc_token_with_at;

        // A self-call must never issue or record a token for our own account.
        if self.is_own_jid(to) {
            return false;
        }

        if to.is_bot() || to.is_status_broadcast() {
            return false;
        }

        let key = self.resolve_tc_token_key(to).await;
        let sender_ts = match self.persistence_manager.backend().get_tc_token(&key).await {
            Ok(entry) => entry.and_then(|e| e.sender_timestamp),
            Err(e) => {
                log::warn!(target: "Client/TcToken", "Failed to read tc_token for {}: {e}", to.observe());
                None
            }
        };

        should_send_new_tc_token_with_at(
            sender_ts,
            &self.tc_token_config().await,
            self.runtime.wall_time_secs(),
        )
    }

    /// Persist tokens returned by the explicit `tc_token().issue_tokens()` API.
    pub(crate) async fn store_issued_tc_tokens(
        &self,
        tokens: &[wacore::iq::tctoken::ReceivedTcToken],
    ) {
        let now = self.runtime.wall_time_secs();
        for received in tokens {
            if received.token.is_empty() {
                log::warn!(target: "Client/TcToken", "Server returned empty tc_token for {}, skipping", received.jid.observe());
                continue;
            }

            if let Err(e) = self
                .persist_tc_token_owned(
                    received.jid.clone(),
                    Some((received.token.clone(), received.timestamp)),
                    Some(now),
                    false,
                )
                .await
            {
                log::warn!(target: "Client/TcToken", "Failed to store issued tc_token: {e}");
            }
        }
    }

    /// Variant of [`store_issued_tc_tokens`] that preserves the original
    /// sender_timestamp for identity-change re-issuance (bucket continuity).
    async fn store_issued_tc_tokens_with_sender_ts(
        &self,
        tokens: &[wacore::iq::tctoken::ReceivedTcToken],
        sender_ts: i64,
    ) {
        for received in tokens {
            if received.token.is_empty() {
                continue;
            }
            if let Err(e) = self
                .persist_tc_token_owned(
                    received.jid.clone(),
                    Some((received.token.clone(), received.timestamp)),
                    Some(sender_ts),
                    false,
                )
                .await
            {
                log::warn!(target: "Client/TcToken", "Failed to store re-issued tc_token: {e}");
            }
        }
    }

    /// Advance the issuance rate-limit on IQ success, independent of any tokens
    /// echoed in the response.
    ///
    /// WA Web's `sendTcToken` persists `tcTokenSenderTimestamp` unconditionally
    /// on success; the real `set privacy` response echoes no bytes, so deriving
    /// the update from it would leave the sender bucket unset and re-issue on
    /// every 1:1 message — hence the byte-less placeholder when no entry exists.
    async fn record_tc_token_sender_timestamp(&self, to: &Jid, sender_timestamp: i64) {
        // Atomic merge so a concurrent privacy_token notification writing the real
        // token isn't clobbered by this placeholder's read-modify-write.
        if let Err(e) = self
            .persist_tc_token_owned(to.clone(), None, Some(sender_timestamp), false)
            .await
        {
            log::warn!(target: "Client/TcToken", "Failed to record tc_token sender_timestamp for {}: {e}", to.observe());
        }
    }

    /// Re-issue tctoken after a contact's device identity changes.
    /// Only re-issues if we previously sent a token (sender_timestamp valid).
    /// Uses session_locks to deduplicate concurrent spawns for the same sender.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.send.reissue_tc_token", level = "debug", skip_all, fields(sender = %sender.observe())))]
    pub(crate) async fn reissue_tc_token_after_identity_change(&self, sender: &Jid) {
        use wacore::iq::tctoken::{IssuePrivacyTokensSpec, is_sender_tc_token_expired_at};

        // Dedup via session_locks — bare JID won't collide with protocol addresses ("user:device")
        let bare = sender.to_non_ad_string();
        let mutex = self.session_lock_for(&bare).await;
        let Some(_guard) = mutex.try_lock() else {
            return;
        };

        let token_jid = self.resolve_tc_token_key(sender).await;

        let backend = self.persistence_manager.backend();
        let entry = match backend.get_tc_token(&token_jid).await {
            Ok(Some(e)) => e,
            _ => return,
        };

        let Some(sender_ts) = entry.sender_timestamp else {
            return;
        };

        // Sender-side expiration (may use different bucket config than receiver)
        let tc_config = self.tc_token_config().await;
        if is_sender_tc_token_expired_at(sender_ts, &tc_config, self.runtime.wall_time_secs()) {
            return;
        }

        // Use stored sender_ts so the bucket window isn't advanced
        let issuance_jid = self.resolve_issuance_jid(sender).await;
        match self
            .execute(IssuePrivacyTokensSpec::with_timestamp(
                std::slice::from_ref(&issuance_jid),
                sender_ts,
            ))
            .await
        {
            Ok(response) => {
                // Keep original sender_ts so the bucket window isn't advanced
                self.store_issued_tc_tokens_with_sender_ts(&response.tokens, sender_ts)
                    .await;
                log::debug!(
                    target: "Client/TcToken",
                    "Re-issued tctoken after identity change for {}",
                    sender.observe()
                );
            }
            Err(e) => {
                log::debug!(
                    target: "Client/TcToken",
                    "Failed to re-issue tctoken after identity change for {}: {e}",
                    sender.observe()
                );
            }
        }
    }

    /// Look up a valid (non-expired) tctoken for a JID. Returns the raw token bytes if found.
    ///
    /// Used by profile picture, presence subscribe, and other features that need tctoken gating.
    pub(crate) async fn lookup_tc_token_for_jid(
        &self,
        jid: &Jid,
    ) -> Option<wacore::types::byte_roles::TcToken> {
        let token_key = self.resolve_tc_token_key(jid).await;
        self.lookup_tc_token_for_key(jid, &token_key).await
    }

    /// Read a chosen token storage key without resolving it through aliases.
    pub(crate) async fn lookup_tc_token_for_key(
        &self,
        jid: &Jid,
        token_key: &str,
    ) -> Option<wacore::types::byte_roles::TcToken> {
        use wacore::iq::tctoken::is_tc_token_expired_with_at;

        let tc_config = self.tc_token_config().await;
        let backend = self.persistence_manager.backend();
        match backend.get_tc_token(token_key).await {
            Ok(Some(entry))
                if !entry.token.is_empty()
                    && !is_tc_token_expired_with_at(
                        entry.token_timestamp,
                        &tc_config,
                        self.runtime.wall_time_secs(),
                    ) =>
            {
                Some(entry.token)
            }
            Ok(_) => None,
            Err(e) => {
                log::warn!(target: "Client/TcToken", "Failed to get tc_token for {}: {e}", jid.observe());
                None
            }
        }
    }

    /// The live tcTokens for several JIDs at once, in the order asked.
    ///
    /// One backend call and one AB-props read for the whole set, where
    /// [`lookup_tc_token_for_jid`](Self::lookup_tc_token_for_jid) does both per
    /// JID. The reconnect presence re-subscribe walks the entire tracked
    /// contact set, so per-JID is a query per contact against one store.
    pub(crate) async fn lookup_tc_tokens_for_jids(
        &self,
        jids: &[Jid],
    ) -> Vec<Option<wacore::types::byte_roles::TcToken>> {
        use wacore::iq::tctoken::is_tc_token_expired_with_at;

        if jids.is_empty() {
            return Vec::new();
        }

        let mut token_keys = Vec::with_capacity(jids.len());
        for jid in jids {
            token_keys.push(self.resolve_tc_token_key(jid).await);
        }
        let tc_config = self.tc_token_config().await;
        let entries = match self
            .persistence_manager
            .backend()
            .get_tc_tokens(&token_keys)
            .await
        {
            Ok(entries) => entries,
            Err(e) => {
                log::warn!(target: "Client/TcToken", "Failed to get {} tc_tokens: {e}", token_keys.len());
                return vec![None; jids.len()];
            }
        };

        entries
            .into_iter()
            .map(|entry| {
                entry.filter(|entry| {
                    !entry.token.is_empty()
                        && !is_tc_token_expired_with_at(
                            entry.token_timestamp,
                            &tc_config,
                            self.runtime.wall_time_secs(),
                        )
                })
            })
            .map(|entry| entry.map(|entry| entry.token))
            .collect()
    }

    /// Build tctoken timing config from AB props, falling back to defaults.
    pub(crate) async fn tc_token_config(&self) -> wacore::iq::tctoken::TcTokenConfig {
        use wacore::iq::abprops::web;
        use wacore::iq::tctoken::TcTokenConfig;

        TcTokenConfig {
            bucket_duration: self.ab_props.get_int(web::TCTOKEN_DURATION).await,
            num_buckets: self.ab_props.get_int(web::TCTOKEN_NUM_BUCKETS).await,
            sender_bucket_duration: self.ab_props.get_int(web::TCTOKEN_DURATION_SENDER).await,
            sender_num_buckets: self.ab_props.get_int(web::TCTOKEN_NUM_BUCKETS_SENDER).await,
        }
        .clamped()
    }

    /// Resolve a JID to the tc_token storage key: the account LID user when
    /// resolvable, else the bare user. The attachment lookup, issuance
    /// rate-limiting, and feature-gating helpers all key on this so they stay
    /// consistent for the same contact.
    pub(crate) async fn resolve_tc_token_key(&self, jid: &Jid) -> String {
        if jid.is_lid() {
            jid.user.to_string()
        } else if let Some(lid_user) = self.lid_pn_cache.get_current_lid(&jid.user).await {
            lid_user.to_string()
        } else {
            jid.user.to_string()
        }
    }

    /// Resolve a JID to its LID form for tc_token issuance targeting.
    async fn resolve_to_lid_jid(&self, jid: &Jid) -> Jid {
        if jid.is_lid() {
            return jid.to_non_ad();
        }

        if let Some(lid_user) = self.lid_pn_cache.get_current_lid(&jid.user).await {
            Jid::new(lid_user, Server::Lid)
        } else {
            jid.to_non_ad()
        }
    }

    /// Resolve the target JID for privacy token issuance.
    /// Gated by `lid_trusted_token_issue_to_lid` — LID when true, PN when false.
    async fn resolve_issuance_jid(&self, jid: &Jid) -> Jid {
        use wacore::iq::abprops::web;

        // Matches the upstream default (false); the server overrides per-account.
        let issue_to_lid = self
            .ab_props
            .is_enabled(web::LID_TRUSTED_TOKEN_ISSUE_TO_LID)
            .await;

        let resolved = if issue_to_lid {
            self.resolve_to_lid_jid(jid).await
        } else if jid.is_lid() {
            if let Some(pn) = self.lid_pn_cache.get_phone_number(&jid.user).await {
                Jid::new(&pn, Server::Pn)
            } else {
                jid.to_non_ad()
            }
        } else {
            jid.to_non_ad()
        };
        // Issuance targets bare account JIDs, not device-scoped ones
        resolved.into_non_ad()
    }
}

#[cfg(test)]
mod tests {
    use super::is_own_identity;
    use crate::test_utils::create_test_client;
    use wacore::store::traits::TcTokenEntry;
    use wacore_binary::{Jid, Server};

    /// Self-detection keys on the addressing mode, not just the digits. A LID
    /// is an assigned number in its own namespace, so one can spell a phone
    /// number that belongs to somebody else — and a user-only comparison would
    /// hand that peer our own identity: no privacy token where one is due, and
    /// a call they placed filed as one we placed.
    #[test]
    fn a_peer_addressed_in_the_other_namespace_is_not_us() {
        let own_pn = Jid::new("5511888880000", Server::Pn);
        let own_lid = Jid::new("111122223333444", Server::Lid);

        // Each identity matches itself, device suffix and all.
        assert!(is_own_identity(Some(&own_pn), Some(&own_lid), &own_pn));
        assert!(is_own_identity(Some(&own_pn), Some(&own_lid), &own_lid));
        assert!(is_own_identity(
            Some(&own_pn),
            Some(&own_lid),
            &own_pn.with_device(12)
        ));

        // Same digits, other namespace: a different account, both ways round.
        let peer_lid = Jid::new("5511888880000", Server::Lid);
        let peer_pn = Jid::new("111122223333444", Server::Pn);
        assert!(!is_own_identity(Some(&own_pn), Some(&own_lid), &peer_lid));
        assert!(!is_own_identity(Some(&own_pn), Some(&own_lid), &peer_pn));

        // And with no LID known, our PN's digits in the LID namespace are still
        // not us — the case `lid_recipient_without_own_lid_is_not_self_dm`
        // pins for self-DM detection, which follows the same rule.
        assert!(!is_own_identity(Some(&own_pn), None, &peer_lid));
    }

    #[tokio::test]
    async fn issuance_skips_while_another_issuance_holds_the_recipient_lock() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let to = Jid::new("770000006", Server::Lid);
        let token_key = client.resolve_tc_token_key(&to).await;
        let issuance_jid = client.resolve_issuance_jid(&to).await;
        let lock_ids = client
            .tc_issuance_lock_ids(&to, &token_key, &issuance_jid)
            .await;
        let mut in_flight = Vec::new();
        for jid in &lock_ids {
            let key = format!("tc-issue:{}", jid.to_non_ad_string());
            let mutex = client.session_lock_for(&key).await;
            in_flight.push(mutex.lock_arc().await);
        }

        // While the dedup lock is held, issuance must not reach the wire.
        let frames_before = transport.sent_count();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.issue_tc_token_after_send(&to),
        )
        .await
        .expect("concurrent issuance must skip while one is in flight");
        assert_eq!(
            transport.sent_count(),
            frames_before,
            "held dedup lock must suppress the issuance IQ"
        );
        drop(in_flight);

        // Released, exactly one issuance goes out and records its timestamp.
        let issuance = tokio::spawn({
            let client = client.clone();
            let to = to.clone();
            async move { client.issue_tc_token_after_send(&to).await }
        });
        let request = crate::test_utils::decode_sent_iq(&transport, frames_before).await;
        let request_id = request
            .get()
            .attrs()
            .optional_string("id")
            .expect("issuance IQ carries an id");
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &*request_id)
            .build();
        crate::test_utils::answer_iq(&client, &request_id, &response).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), issuance)
            .await
            .expect("issuance completes once answered")
            .expect("issuance task panicked");

        let entry = client
            .persistence_manager
            .backend()
            .get_tc_token(&to.user)
            .await
            .unwrap()
            .expect("completed issuance records a sender timestamp");
        assert!(
            entry.sender_timestamp.is_some(),
            "completed issuance must advance the sender timestamp"
        );
    }

    #[tokio::test]
    async fn record_sender_timestamp_creates_byteless_placeholder() {
        let client = create_test_client().await;
        let jid = Jid::new("770000001", Server::Lid);

        client
            .record_tc_token_sender_timestamp(&jid, wacore::time::now_secs())
            .await;

        let entry = client
            .persistence_manager
            .backend()
            .get_tc_token("770000001")
            .await
            .unwrap()
            .expect("placeholder entry should be created");
        assert!(entry.token.is_empty(), "placeholder carries no token bytes");
        assert!(
            entry.sender_timestamp.is_some(),
            "placeholder records the issuance timestamp"
        );
    }

    #[tokio::test]
    async fn record_sender_timestamp_preserves_existing_token() {
        let client = create_test_client().await;
        let backend = client.persistence_manager.backend();
        backend
            .put_tc_token(
                "770000002",
                &TcTokenEntry {
                    token: wacore::types::byte_roles::TcToken::from_vec(vec![1, 2, 3]),
                    token_timestamp: 1_700_000_000,
                    sender_timestamp: None,
                },
            )
            .await
            .unwrap();

        let jid = Jid::new("770000002", Server::Lid);
        client
            .record_tc_token_sender_timestamp(&jid, wacore::time::now_secs())
            .await;

        let entry = backend.get_tc_token("770000002").await.unwrap().unwrap();
        assert_eq!(
            entry.token,
            wacore::types::byte_roles::TcToken::from_vec(vec![1, 2, 3]),
            "received token is preserved"
        );
        assert_eq!(entry.token_timestamp, 1_700_000_000);
        assert!(
            entry.sender_timestamp.is_some(),
            "sender_timestamp is advanced on issuance"
        );
    }

    #[cfg(feature = "voip-control")]
    #[tokio::test]
    async fn should_issue_tc_token_true_for_unknown_contact() {
        let client = create_test_client().await;
        let jid = Jid::new("770000003", Server::Lid);
        assert!(
            client.should_issue_tc_token(&jid).await,
            "a contact with no recorded issuance should get a token"
        );
    }

    #[cfg(feature = "voip-runtime")]
    #[tokio::test]
    async fn should_issue_tc_token_false_within_sender_bucket() {
        let client = create_test_client().await;
        client
            .persistence_manager
            .backend()
            .put_tc_token(
                "770000004",
                &TcTokenEntry {
                    token: wacore::types::byte_roles::TcToken::from_vec(Vec::new()),
                    token_timestamp: 0,
                    sender_timestamp: Some(wacore::time::now_secs()),
                },
            )
            .await
            .unwrap();

        let jid = Jid::new("770000004", Server::Lid);
        assert!(
            !client.should_issue_tc_token(&jid).await,
            "a fresh issuance in the current bucket must not re-issue"
        );
    }

    #[cfg(feature = "voip-runtime")]
    #[tokio::test]
    async fn should_issue_tc_token_false_for_self() {
        let client = create_test_client().await;
        let own = Jid::new("999000111", Server::Lid);
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(
                own.clone(),
            )))
            .await;

        assert!(
            !client.should_issue_tc_token(&own).await,
            "a self-call must never issue a tc token for our own account"
        );
    }
    #[tokio::test]
    async fn issued_token_merge_preserves_newer_notification_and_sender() {
        assert_issued_token_merge(false).await;
    }

    #[tokio::test]
    async fn reissued_token_merge_preserves_newer_notification_and_sender() {
        assert_issued_token_merge(true).await;
    }

    async fn assert_issued_token_merge(reissue: bool) {
        use wacore::iq::tctoken::ReceivedTcToken;
        let client = create_test_client().await;
        let backend = client.persistence_manager.backend();
        let jid = Jid::new("770000099", Server::Lid);
        let sender = wacore::time::now_secs() + 1000;
        // A notification and another successful issuance landed while this IQ was pending.
        backend
            .store_received_tc_token(
                &jid.user,
                &wacore::types::byte_roles::TcToken::from_vec(b"notification".to_vec()),
                6000,
            )
            .await
            .unwrap();
        backend
            .touch_tc_token_sender_timestamp(&jid.user, sender)
            .await
            .unwrap();
        for (token, timestamp, expected) in [
            (b"old-response".as_slice(), 3000, b"notification".as_slice()),
            (b"new-response".as_slice(), 7000, b"new-response".as_slice()),
        ] {
            let tokens = [ReceivedTcToken {
                jid: jid.clone(),
                token: wacore::types::byte_roles::TcToken::from_vec(token.to_vec()),
                timestamp,
            }];
            if reissue {
                client
                    .store_issued_tc_tokens_with_sender_ts(&tokens, 100)
                    .await;
            } else {
                client.store_issued_tc_tokens(&tokens).await;
            }
            let held = backend.get_tc_token(&jid.user).await.unwrap().unwrap();
            assert_eq!(held.token.as_slice(), expected);
            assert_eq!(held.token_timestamp, timestamp.max(6000));
            assert_eq!(held.sender_timestamp, Some(sender));
        }
    }
}
