use crate::client::Client;
use crate::lid_pn_cache::LearningSource;
use crate::types::events::{Event, EventKind};
use log::{debug, info, warn};
use std::sync::Arc;
use wacore::stanza::devices::DeviceNotification;
use wacore::store::traits::{DeviceInfo, DeviceListRecord};
use wacore::types::events::{DeviceListUpdate, DeviceNotificationInfo};
use wacore_binary::NodeRef;
use wacore_binary::diagnostics::ObservedId;
use wacore_binary::{Jid, JidExt};

pub(crate) async fn handle_encrypt_notification(client: &Arc<Client>, nr: &NodeRef<'_>) {
    if nr.get_optional_child("identity").is_some() {
        handle_identity_change(client, nr).await;
    } else if nr
        .get_attr("from")
        .is_some_and(|v| v == wacore_binary::SERVER_JID)
    {
        let first_child_tag = nr
            .children()
            .and_then(|c| c.first().map(|n| n.tag.as_ref()));
        match first_child_tag {
            // WA Web's stanza router sends BOTH `count` and `pq_count` to
            // `WAWebHandlePreKeyLow` (`case"count":case"pq_count"` in
            // `Comms.handleStanza`), and that handler then decides what to
            // refill by *tag*, not by position: `hasLegacyCount =
            // maybeChild("count") != null` drives the classic one-time-prekey
            // upload, while `hasPqCount` drives a separate Kyber upload that is
            // additionally gated on `isPqKeysUploadEnabled()`.
            //
            // Matching only `count` here dropped the whole notification
            // whenever the server put `<pq_count>` first — including when the
            // same stanza also carried `<count>`, so the one-time prekey pool
            // never refilled and peers eventually could not fetch a bundle to
            // start a session with this device.
            Some("count" | "pq_count") => {
                if nr.get_optional_child("count").is_some() {
                    // The classic upload resets the PQ migration, so it is
                    // followed by the full Kyber upload, not a replenish.
                    handle_prekey_low(client).await;
                } else {
                    handle_pq_prekey_low(client);
                }
            }
            Some("digest") => handle_digest_key(client),
            other => warn!("Unhandled encrypt notification child: {:?}", other),
        }
    }
}

pub(crate) async fn handle_account_sync_notification(
    client: &Arc<Client>,
    nr: &NodeRef<'_>,
    shutdown: &wacore::runtime::ShutdownSignal,
    generation: u64,
) {
    // Captured before any await in this handler and only when a
    // privacy child is present, from the dispatcher's own generation
    // and shutdown signal. Pushname and device waits below therefore
    // cannot rebind the refresh to a successor connection or account.
    // The snapshot Arc is borrowed through validation and admission
    // and dropped by the scheduler once admission has validated the
    // identity, so no JID clones are made on this path.
    let privacy_capture = if nr.get_optional_child("privacy").is_some() {
        Some((
            crate::client::OwnedBoundConnection::capture(client, generation, shutdown.clone()),
            client.persistence_manager.get_device_snapshot(),
        ))
    } else {
        None
    };
    if let Some(new_push_name) = nr.attrs().optional_string("pushname") {
        client
            .clone()
            .update_push_name_and_notify(new_push_name.to_string())
            .await;
    }
    if let Some(devices_node) = nr.get_optional_child_by_tag(&["devices"]) {
        handle_account_sync_devices(client, nr, devices_node).await;
    }
    // WA Web's account_sync parser reads a `<disappearing_mode>` child
    // alongside `<devices>`, and both arms end at the same place the standalone
    // `type="disappearing_mode"` notification does —
    // `updateDisappearingModeForContact({contactId: from, ...})` — so the
    // difference is only whose setting it is: `from` on an account_sync is our
    // own account.
    //
    // The two arms are mutually exclusive, and the parser makes that explicit:
    //
    //     h.hasAttr("action") ? y = h.attrString("action")
    //                         : (C = h.attrInt("duration"), b = h.attrInt("t"))
    //
    // With `action` present the stanza carries no duration/`t` at all, and WA
    // Web answers `action === "modify"` by re-querying the server
    // (`getDisappearingMode(from, DM_FORCE_REFRESH)`) and applying the answer.
    // That needs a `disappearing_mode` *get* this client does not have — only
    // `SetDefaultDisappearingModeSpec`, the set — so the action arm is logged
    // rather than guessed at.
    //
    // Splitting the arms changes no outcome: the parser below already declines
    // an action-only stanza, because it requires `t`. What it does is stop that
    // decline being announced as `warn!("… missing or invalid 't' …")` on a
    // stanza that is perfectly well formed, which is a false lead for whoever
    // reads the log next.
    if let Some(dm) = nr.get_optional_child("disappearing_mode") {
        if dm.attrs().optional_string("action").is_some() {
            debug!(
                "account_sync disappearing_mode carried an action and no duration; \
                 re-querying the account default is not implemented"
            );
        } else {
            super::groups::handle_disappearing_mode_notification(client, nr);
        }
    }
    // WA Web maps a `<privacy>` child to a background settings refresh
    // (`forceUpdatePrivacySettings`). The child carries no values, so
    // the work is only to schedule that refresh off the dispatch lane.
    if let Some((bound, snapshot)) = privacy_capture {
        handle_account_sync_privacy(client, nr, bound, snapshot);
    }
}

/// Schedule a privacy refresh for an own-account `<privacy>` child.
/// Sender validation is strict, matching Web's device-JID `from` parse:
/// a valid own PN or LID in its correct address family is required,
/// with device-qualified forms allowed. A missing or malformed `from`,
/// an unrelated namespace, or an unknown own identity never schedules.
fn handle_account_sync_privacy(
    client: &Arc<Client>,
    nr: &NodeRef<'_>,
    bound: Option<crate::client::OwnedBoundConnection>,
    snapshot: Arc<crate::store::Device>,
) {
    let Some(bound) = bound else {
        debug!(target: "Client/AccountSync", "account_sync privacy without a bound connection");
        return;
    };
    let Some(from_jid) = nr.attrs().optional_jid("from") else {
        debug!(target: "Client/AccountSync", "account_sync privacy without a valid from");
        return;
    };
    let is_own_account = if from_jid.server.is_pn_family() {
        snapshot
            .pn
            .as_ref()
            .is_some_and(|pn| pn.user == from_jid.user)
    } else if from_jid.server.is_lid_family() {
        snapshot
            .lid
            .as_ref()
            .is_some_and(|lid| lid.user == from_jid.user)
    } else {
        false
    };
    if !is_own_account {
        warn!(
            target: "Client/AccountSync",
            "Received account_sync privacy for another account: {}",
            from_jid.observe()
        );
        return;
    }

    client.schedule_account_sync_refresh(bound, snapshot);
}

/// Handle encrypt/count notification (PreKey Low).
///
/// Matches WA Web's `WAWebHandlePreKeyLow`:
/// 1. Mark `server_has_prekeys = false`
/// 2. Wait for offline delivery to complete
/// 3. Acquire dedup lock (prevents concurrent uploads)
/// 4. Upload prekeys with Fibonacci retry
pub(crate) async fn handle_prekey_low(client: &Arc<Client>) {
    // Persist flag matching WA Web's setServerHasPreKeys(false) (PreKeyLow.js:43)
    client
        .persistence_manager
        .modify_device(|d| d.server_has_prekeys = false)
        .await;

    let client_clone = client.clone();
    client
        .runtime
        .spawn(Box::pin(async move {
            // Wait for offline delivery first (matches WA Web's waitForOfflineDeliveryEnd)
            client_clone.wait_for_offline_delivery_end().await;

            if !client_clone.is_logged_in() {
                debug!("Pre-key upload skipped: disconnected during offline delivery wait");
                return;
            }

            {
                let _guard = client_clone.prekey_upload_lock.lock().await;

                // Dedup: check persisted flag in case another task already uploaded
                if client_clone
                    .persistence_manager
                    .get_device_snapshot()
                    .server_has_prekeys
                {
                    debug!("Pre-key upload already completed by another task, skipping");
                    return;
                }

                // WA Web's handlePreKeyLow uploads unconditionally (no server-count query).
                // Force past the count guard: the server only emits prekey-low after crossing
                // its own (higher) threshold, so re-querying and skipping when count >= 5 lets
                // the pool keep draining.
                if let Err(e) = client_clone.upload_pre_keys_with_retry(true).await {
                    warn!(
                        "Failed to upload pre-keys after prekey_low notification: {:?}",
                        e
                    );
                    return;
                }
            }

            // WA Web follows a successful classic upload with the Kyber one
            // when `pq_keys_upload` is on. It runs outside the classic lock:
            // its batches take several round trips.
            if let Err(e) = client_clone.upload_pq_pre_keys().await {
                warn!("Failed to upload Kyber prekeys after prekey_low notification: {e}");
            }
        }))
        .detach();
}

/// Handle a `<pq_count>` low-key notification: add one batch of Kyber
/// prekeys once the device is PQ-migrated (`WAWebHandlePreKeyLow`).
pub(crate) fn handle_pq_prekey_low(client: &Arc<Client>) {
    let client_clone = client.clone();
    client
        .runtime
        .spawn(Box::pin(async move {
            // A passive task, like the classic prekey-low upload: it waits
            // for the offline backlog and needs a live connection.
            client_clone.wait_for_offline_delivery_end().await;
            if !client_clone.is_logged_in() {
                debug!("Kyber prekey replenish skipped: disconnected during offline delivery wait");
                return;
            }
            if let Err(e) = client_clone.replenish_pq_pre_keys().await {
                warn!("Failed to replenish Kyber prekeys: {e}");
            }
        }))
        .detach();
}

/// Handle encrypt/digest notification (Digest Key validation).
///
/// Matches WA Web's `WAWebHandleDigestKey`:
/// Queries server for key bundle digest, validates SHA-1 hash locally,
/// re-uploads only when the server has no record (404).
///
/// `validate_digest_key` owns `prekey_upload_lock` acquisition internally, so
/// any upload it triggers stays serialized with `upload_pre_keys_at_login`,
/// `handle_prekey_low`, and `refresh_pre_keys` without this caller needing to
/// (and indeed, holding it here would deadlock — `async_lock::Mutex` is not
/// reentrant).
pub(crate) fn handle_digest_key(client: &Arc<Client>) {
    let client_clone = client.clone();
    client
        .runtime
        .spawn(Box::pin(async move {
            if let Err(e) = client_clone.validate_digest_key().await {
                warn!("Digest key validation failed: {:?}", e);
            }
        }))
        .detach();
}

/// Handle identity change notification (user reinstalled WhatsApp).
///
/// Matches WA Web's `WAWebHandleIdentityChange`:
/// ```xml
/// <notification type="encrypt" from="user@s.whatsapp.net">
///   <identity/>
/// </notification>
/// ```
///
/// WA Web defers this when offline. We process immediately because all cleanup
/// is local-only, and `ensure_e2e_sessions` self-defers via `wait_for_offline_delivery_end`.
#[cfg_attr(
    feature = "tracing",
    tracing::instrument(name = "wa.notif.identity_change", level = "debug", skip_all)
)]
pub(crate) async fn handle_identity_change(client: &Arc<Client>, node: &NodeRef<'_>) {
    let from_jid = crate::require_from_jid!(node, "Identity change notification");

    // Only primary device identity changes matter
    if from_jid.device != 0 {
        debug!(
            "Ignoring identity change from companion device {}",
            from_jid.observe()
        );
        return;
    }

    // Self-identity changes use a different flow; clearing our own record would break sessions
    let device_snapshot = client.persistence_manager.get_device_snapshot();
    let is_me = device_snapshot
        .pn
        .as_ref()
        .is_some_and(|pn| pn.user == from_jid.user)
        || device_snapshot
            .lid
            .as_ref()
            .is_some_and(|lid| lid.user == from_jid.user);
    if is_me {
        debug!("Ignoring self-primary identity change");
        return;
    }

    use wacore::libsignal::store::sender_key_name::SenderKeyName;
    use wacore::types::jid::JidExt;

    let stanza_lid = node.attrs().optional_jid("lid");
    let resolved = client.resolve_encryption_jid(&from_jid).await;
    let alias = client.device_list_identity_alias(&from_jid).await;
    let reciprocal = if let Some(alias) = &alias {
        client.device_list_identity_alias(alias).await.as_ref() == Some(&from_jid.with_device(0))
    } else {
        false
    };
    let counterpart_known = reciprocal
        || (from_jid.server.is_pn_family()
            && stanza_lid
                .as_ref()
                .is_some_and(|jid| jid.server.is_lid_family()));
    // Retire authentication begun before this notification, even when the
    // primary was absent. Keep the marker through local cleanup and its ACK,
    // but release it before any fresh authentication triggered below.
    let users = std::iter::once(from_jid.user.as_ref())
        .chain(std::iter::once(resolved.user.as_ref()))
        .chain(stanza_lid.as_ref().map(|jid| jid.user.as_ref()))
        .chain(alias.as_ref().map(|jid| jid.user.as_ref()));
    // Without the counterpart we cannot safely scope a pending authentication
    // in its other namespace. Reject pre-reset epochs globally, without
    // inventing an alias or accepting any response key as current trust.
    let retirement = if counterpart_known {
        client
            .signal_cache
            .identity_continuity
            .changing_primary(users)
    } else {
        client.signal_cache.identity_continuity.changing_primary([])
    };

    // Always run the device-list cleanup, matching WA Web's
    // clearDeviceRecordForIdentityChange (which runs BEFORE the had-prior-identity
    // gate): drop companion device sessions + force a fresh usync of the peer's
    // device list on the next send.
    if let Some(record) = client.load_device_record(&from_jid.user).await {
        client
            .clear_device_record(&from_jid.user, from_jid.server.as_str(), &record)
            .await;
    }
    client.invalidate_device_cache(&from_jid.user).await;

    // WA Web gates the heavy reset behind loadIdentityKey(addr) != null
    // (WAWebHandleIdentityChange: `if (!isStringNullOrEmpty(t))`). Read the stored
    // identity non-destructively BEFORE deleting it. With no prior identity (e.g. a
    // group-only peer we never had a session with), skip the session delete/rebuild,
    // status sender-key rotation, tcToken reissue and the change notification — that
    // path would otherwise eagerly fetch prekeys + X3DH to build a session we may
    // never use.
    //
    // Check every address the identity could be stored under, because PN/LID
    // resolution can diverge from where the state actually lives:
    //   - the resolved (preferred LID-or-PN) address from resolve_encryption_jid;
    //   - the original PN address (state can still be under PN when a PN->LID
    //     mapping was learned from offline replay but the migration hasn't run yet);
    //   - the LID carried by the stanza itself (the local cache may be cold/evicted
    //     so resolve falls back to PN, yet the state lives under the stanza LID).
    // Reading only the resolved address would false-negative and skip a real reset.
    let backend = client.persistence_manager.backend();

    let mut reset_addrs = vec![resolved.to_protocol_address()];
    for candidate in [
        Some(from_jid.clone()),
        stanza_lid.clone(),
        alias.clone().filter(|_| reciprocal),
    ]
    .into_iter()
    .flatten()
    {
        let cand_addr = candidate.to_protocol_address();
        if !reset_addrs.contains(&cand_addr) {
            reset_addrs.push(cand_addr);
        }
    }

    let status_addrs: Vec<_> = reset_addrs
        .iter()
        .flat_map(wacore::types::jid::scoped_session_addresses)
        .collect();
    reset_addrs.extend(status_addrs);

    // Treat a backend read error as had-prior (fail-safe): run the reset rather
    // than silently skip it, matching the old always-reset behavior. Collapsing
    // an Err into "no prior identity" would be a fail-open regression on a
    // session-deletion path (see the same explicit-match rule in lid_pn.rs).
    let mut previous_identity_key = None;
    let mut had_prior_identity = false;
    for cand in &reset_addrs {
        match client
            .signal_cache
            .get_identity(cand, backend.as_ref())
            .await
        {
            Ok(Some(key)) => {
                previous_identity_key = key.as_ref().try_into().ok();
                had_prior_identity = true;
                break;
            }
            Ok(None) => {}
            Err(e) => {
                warn!(
                    "Identity change: failed reading stored identity for {}: {e}; proceeding with reset",
                    cand.observe()
                );
                had_prior_identity = true;
                break;
            }
        }
    }

    if !had_prior_identity {
        info!(
            "Identity change for {} (had_prior_identity=false): device record cleared, skipping session reset",
            from_jid.observe()
        );
        return;
    }

    // Counted here, past the companion/self/no-prior gates, so it reflects actual
    // session resets rather than every identity-change push received.
    wacore::telemetry::identity_change();
    info!(
        "Identity change for {} (had_prior_identity=true): resetting session",
        from_jid.observe()
    );

    // Delete the session + identity at every candidate address (resolved + the
    // pre-migration PN one) so a fresh session can be established, and rotate the
    // status sender key for forward secrecy. Single flush covers all of it.
    {
        for cand in &reset_addrs {
            // Hold the per-address session lock while deleting to prevent concurrent
            // encrypt/decrypt from recreating the stale session (mirrors
            // Signal::delete_sessions). One lock at a time, so no lock-ordering risk.
            let lock = client.session_lock_for(cand.as_str()).await;
            let _guard = lock.lock().await;
            client.signal_cache.delete_session(cand).await;
            client.signal_cache.delete_identity(cand).await;
        }

        let status_jid = Jid::status_broadcast();
        let distribution_guard = client.group_distribution_lock(&status_jid).await;
        let status_group = "status@broadcast";
        for own_jid in device_snapshot.pn.iter().chain(device_snapshot.lid.iter()) {
            let sk_name =
                SenderKeyName::from_parts(status_group, own_jid.to_protocol_address().as_str());
            client
                .signal_cache
                .delete_sender_key(sk_name.cache_key())
                .await;
        }
        drop(distribution_guard);

        client
            .flush_signal_cache_batch_safe_logged("identity change", None)
            .await;
    }

    drop(retirement);

    // Re-issue an active trusted-contact token, matching WA Web
    // handleE2eIdentityChange -> sendTcTokenWhenDeviceIdentityChange. Spawned so
    // the notification handler doesn't block on an IQ; it no-ops unless a
    // non-expired sender token already exists.
    if !from_jid.is_bot() && !from_jid.is_status_broadcast() {
        let tc_client = client.clone();
        let tc_jid = from_jid.clone();
        client
            .runtime
            .spawn(Box::pin(async move {
                tc_client
                    .reissue_tc_token_after_identity_change(&tc_jid)
                    .await;
            }))
            .detach();
    }

    // = addSecurityCodeChangedNotifications, which WA Web fires inside the gate.
    client
        .core
        .event_bus
        .dispatch_with(EventKind::IdentityChange, || {
            Event::IdentityChange(
                crate::types::events::IdentityChange::builder()
                    .user(from_jid.clone())
                    .maybe_lid_user(stanza_lid)
                    .implicit(false)
                    .maybe_previous_identity_key(previous_identity_key)
                    .build(),
            )
        });

    // Re-establish the session eagerly so the next send is fast (WA Web does this
    // inside the gate too). Skip only while the offline backlog is still draining,
    // matching WA Web's `C = !isEmpty(offline) && !isResumeFromRestartComplete()`:
    // deferring every offline-tagged push would otherwise pile up a prekey-fetch
    // burst when the resume completes. Deferral is safe because every send path
    // re-establishes before encrypting (ensure_e2e_sessions in the DM/group send
    // paths, plus encrypt_for_devices' own has_session->prekey-fetch fallback).
    let arrived_during_resume = node.attrs().optional_string("offline").is_some()
        && !client
            .offline_sync_completed
            .load(std::sync::atomic::Ordering::Relaxed);
    if arrived_during_resume {
        debug!(
            "Identity change for {} arrived during offline resume; deferring session re-establishment to next send",
            from_jid.observe()
        );
    } else {
        let client_clone = client.clone();
        let session_jid = from_jid;
        client
            .runtime
            .spawn(Box::pin(async move {
                if let Err(e) = client_clone.ensure_e2e_sessions(&[session_jid]).await {
                    warn!("Identity change: failed to re-establish session: {e}");
                }
            }))
            .detach();
    }
}

/// React to a locally-detected identity change.
///
/// Fires when decrypting a peer's message saved a new identity key that replaced
/// a different one (`IdentityChange::ReplacedExisting`). Mirrors WA Web
/// `ProtocolStoreUnifiedApi.saveIdentity` -> `handleNewIdentity`: clear the
/// device-list/sender-key tracking, force a fresh usync, re-issue an active tc
/// token, and emit `Event::IdentityChange { implicit: true }`.
///
/// Deliberately lighter than the server `<identity/>` push handler
/// ([`handle_identity_change`]): it does NOT delete the primary session, rotate
/// the status sender key, or re-establish sessions. The message that triggered
/// this is establishing the new session right now, and the heavier reset is the
/// server push's job (which reliably follows). This matches WA Web, where the
/// local `handleNewIdentity` omits those steps that only the server-push
/// `handleE2eIdentityChange` performs.
#[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.notif.local_identity_change", level = "debug", skip_all, fields(sender = %sender.observe())))]
pub(crate) async fn handle_local_identity_change(
    client: &Arc<Client>,
    sender: Jid,
    keys: Option<(
        wacore::libsignal::protocol::IdentityKey,
        wacore::libsignal::protocol::IdentityKey,
    )>,
) {
    // Only a peer's primary-device identity change matters; companion devices
    // carry their own identities (WA Web ignores them on this path).
    if sender.device != 0 {
        return;
    }

    // Self-identity changes use a separate flow; clearing our own record would
    // break our sessions.
    let device_snapshot = client.persistence_manager.get_device_snapshot();
    let is_me = device_snapshot
        .pn
        .as_ref()
        .is_some_and(|pn| pn.user == sender.user)
        || device_snapshot
            .lid
            .as_ref()
            .is_some_and(|lid| lid.user == sender.user);
    if is_me {
        return;
    }

    info!(
        "Local identity change detected for {}: clearing device record",
        sender.observe()
    );

    // Deletes non-primary sessions + all sender key device tracking.
    if let Some(record) = client.load_device_record(&sender.user).await {
        client
            .clear_device_record(&sender.user, sender.server.as_str(), &record)
            .await;
    }

    // Force a fresh usync on next send so we re-learn the peer's device list.
    client.invalidate_device_cache(&sender.user).await;

    // Re-issue an active trusted-contact token (no-op unless one is live).
    if !sender.is_bot() && !sender.is_status_broadcast() {
        client.reissue_tc_token_after_identity_change(&sender).await;
    }

    client
        .core
        .event_bus
        .dispatch_with(EventKind::IdentityChange, || {
            Event::IdentityChange(
                crate::types::events::IdentityChange::builder()
                    .user(sender)
                    .maybe_lid_user(None)
                    .implicit(true)
                    .maybe_previous_identity_key(
                        keys.map(|(previous, _)| *previous.public_key().public_key_bytes()),
                    )
                    .maybe_current_identity_key(
                        keys.map(|(_, current)| *current.public_key().public_key_bytes()),
                    )
                    .build(),
            )
        });
}

/// Refresh the device list of the contact a hash-only `<update>` names.
///
/// An unresolvable hash is a contact we never learned a mapping for, so there
/// is nothing to refresh; WA Web equally gives up when its own lookup misses.
async fn sync_hashed_contact(client: &Arc<Client>, wire_hash: Option<&str>) {
    let Some(hash) = wire_hash.and_then(wacore::crypto::parse_contact_notification_hash) else {
        debug!(
            "Device update with unusable contact hash (bytes={:?})",
            wire_hash.map(str::len)
        );
        return;
    };
    let Some(lid) = client.lid_pn_cache.lid_for_contact_hash(hash).await else {
        debug!(
            "Device update for an unknown contact hash {:?}",
            wire_hash.map(ObservedId::new)
        );
        return;
    };
    // Mirrors WA Web: an in-progress offline resume batches the refresh
    // (`addUserToPendingDeviceSync`) instead of firing a usync mid-drain.
    let is_offline = client
        .offline_sync_metrics
        .active
        .load(std::sync::atomic::Ordering::Acquire);
    let jid = Jid::new(lid.as_ref(), wacore_binary::Server::Lid);
    // The resolved contact is the one whose verdicts this update
    // invalidates. Stamp it before enqueueing the refresh so a late
    // identity answer sampled before the update cannot record over it.
    client.forget_group_identity_misses_for(&jid, None).await;
    client.schedule_unknown_device_sync(jid, is_offline).await;
}

/// Handle device list change notifications.
/// Matches WhatsApp Web's WAWebHandleDeviceNotification.handleDevicesNotification().
///
/// Device notifications have the structure:
/// ```xml
/// <notification type="devices" from="user@s.whatsapp.net">
///   <add device_hash="..."> or <remove device_hash="..."> or <update hash="...">
///     <device jid="user:device@server"/>
///     <key-index-list ts="..."/>
///   </add/remove/update>
/// </notification>
/// ```
#[cfg_attr(
    feature = "tracing",
    tracing::instrument(name = "wa.notif.devices", level = "debug", skip_all)
)]
pub(crate) async fn handle_devices_notification(client: &Arc<Client>, node: &NodeRef<'_>) -> bool {
    let notification = match DeviceNotification::try_parse(node) {
        Ok(n) => n,
        Err(e) => {
            warn!("Failed to parse device notification: {e}");
            return true;
        }
    };

    // Learn LID-PN mapping if present
    if let Some((lid, pn)) = notification.lid_pn_mapping()
        && let Err(e) = client
            .add_lid_pn_mapping(lid, pn, LearningSource::DeviceNotification)
            .await
    {
        warn!("Failed to add LID-PN mapping from device notification: {e}");
    }

    // A patch can be a no-op for a contact with no record, so drop any
    // remembered verdict explicitly: the next resolve must see this
    // notification instead of serving the short-lived miss. A hash-only
    // update names its contact by hash instead, so it forgets only that
    // resolved contact (inside `sync_hashed_contact`), never the sender.
    let hash_only_update = matches!(
        notification.operation.operation_type,
        wacore::stanza::devices::DeviceNotificationType::Update
    ) && notification.operation.devices.is_empty();
    if !hash_only_update {
        client
            .forget_group_identity_misses_for(&notification.from, notification.lid_user.as_ref())
            .await;
    }

    // Process the single operation (per WhatsApp Web: one operation per notification).
    // Granularly patch caches instead of invalidating — matches WA Web's
    // bulkCreateOrReplace pattern and avoids a usync IQ round-trip.
    let op = &notification.operation;
    debug!(
        "Device notification: user={}, type={:?}, devices={:?}",
        notification.from.observe(),
        op.operation_type,
        std::fmt::from_fn(|f| f
            .debug_list()
            .entries(op.devices.iter().map(|device| device.device_id()))
            .finish())
    );

    match op.operation_type {
        wacore::stanza::devices::DeviceNotificationType::Add => {
            for device in &op.devices {
                if !client
                    .patch_device_add(notification.user(), device, op.key_index.as_ref())
                    .await
                {
                    return false;
                }
            }
        }
        wacore::stanza::devices::DeviceNotificationType::Remove => {
            for device in &op.devices {
                if !client
                    .patch_device_remove(notification.user(), device.device_id())
                    .await
                {
                    return false;
                }
            }
        }
        wacore::stanza::devices::DeviceNotificationType::Update => {
            if op.devices.is_empty() {
                // The `hash` names the *contact* whose device list changed, not
                // the notification's `from` (our own account). WA Web resolves it
                // with `getContactRecordByHash` and runs `syncDeviceListJob` for
                // that contact alone; invalidating `from` instead dropped our own
                // companion list and made its next message look like an unknown
                // device.
                sync_hashed_contact(client, op.contact_hash.as_deref()).await;
            } else {
                for device in &op.devices {
                    if !client
                        .patch_device_update(notification.user(), device)
                        .await
                    {
                        return false;
                    }
                }
            }
        }
    }

    // Dispatch event to notify application layer
    client
        .core
        .event_bus
        .dispatch_with(EventKind::DeviceListUpdate, || {
            Event::DeviceListUpdate(
                DeviceListUpdate::builder()
                    .user(notification.from.clone())
                    .maybe_lid_user(notification.lid_user.clone())
                    .update_type(op.operation_type.into())
                    .devices(
                        op.devices
                            .iter()
                            .map(|d| {
                                DeviceNotificationInfo::builder()
                                    .device_id(d.device_id())
                                    .maybe_key_index(d.key_index)
                                    .build()
                            })
                            .collect(),
                    )
                    .maybe_key_index(op.key_index.clone())
                    .maybe_contact_hash(op.contact_hash.clone())
                    .build(),
            )
        });
    true
}

/// Parsed device info from account_sync notification
pub(crate) struct AccountSyncDevice {
    pub(crate) jid: Jid,
    pub(crate) key_index: Option<u32>,
}

/// Parse devices from account_sync notification's <devices> child.
///
/// Example structure:
/// ```xml
/// <devices dhash="2:FnEWjS13">
///   <device jid="15551234567@s.whatsapp.net"/>
///   <device jid="15551234567:64@s.whatsapp.net" key-index="2"/>
///   <key-index-list ts="1766612162"><!-- bytes --></key-index-list>
/// </devices>
/// ```
pub(crate) fn parse_account_sync_device_list(devices_node: &NodeRef<'_>) -> Vec<AccountSyncDevice> {
    let Some(children) = devices_node.children() else {
        return Vec::new();
    };

    children
        .iter()
        .filter(|n| n.tag == "device")
        .filter_map(|n| {
            let jid = n.attrs().optional_jid("jid")?;
            let key_index = n.attrs().optional_u64("key-index").map(|v| v as u32);
            Some(AccountSyncDevice { jid, key_index })
        })
        .collect()
}

/// Handle account_sync notification with <devices> child.
///
/// This is sent when devices are added/removed from OUR account (e.g., pairing a new WhatsApp Web).
/// Matches WhatsApp Web's `handleAccountSyncNotification` for `AccountSyncType.DEVICES`.
///
/// Key behaviors:
/// 1. Check if notification is for our own account (isSameAccountAndAddressingMode)
/// 2. Parse device list from notification
/// 3. Update device registry with new device list
/// 4. Does NOT trigger app state sync (that's handled by server_sync)
pub(crate) async fn handle_account_sync_devices(
    client: &Arc<Client>,
    node: &NodeRef<'_>,
    devices_node: &NodeRef<'_>,
) {
    // Extract the "from" JID - this is the account the notification is about
    let from_jid = crate::require_from_jid!(
        node,
        target: "Client/AccountSync",
        "account_sync devices"
    );

    // Get our own JIDs (PN and LID) to verify this is about our account
    let device_snapshot = client.persistence_manager.get_device_snapshot();
    let own_pn = device_snapshot.pn.as_ref();
    let own_lid = device_snapshot.lid.as_ref();

    // Check if notification is about our own account
    // Matches WhatsApp Web's isSameAccountAndAddressingMode check
    let is_own_account = own_pn.is_some_and(|pn| pn.is_same_user_as(&from_jid))
        || own_lid.is_some_and(|lid| lid.is_same_user_as(&from_jid));

    if !is_own_account {
        // WhatsApp Web logs "wid-is-not-self" error in this case
        warn!(
            target: "Client/AccountSync",
            "Received account_sync devices for non-self user: {} (our PN: {:?}, LID: {:?})",
            from_jid.observe(),
            own_pn.map(|j| j.observe()),
            own_lid.map(|j| j.observe())
        );
        return;
    }

    // Parse device list from notification
    let devices = parse_account_sync_device_list(devices_node);
    if devices.is_empty() {
        debug!(target: "Client/AccountSync", "account_sync devices list is empty");
        return;
    }

    // Extract dhash (device hash) for cache validation
    let dhash = devices_node
        .attrs()
        .optional_string("dhash")
        .map(|s| s.into_owned());

    // Get timestamp from notification
    let timestamp = node
        .attrs()
        .optional_u64("t")
        .map(|v| v as i64)
        .unwrap_or_else(|| client.runtime.wall_time_secs());

    // Preserve existing raw_id so account_sync doesn't erase it.
    let existing = client.load_device_record(&from_jid.user).await;
    let existing_raw_id = existing.as_ref().and_then(|r| r.raw_id);
    // A verified signed bound on the stored row is monotonic
    // evidence this unverified notification cannot erase: keep the
    // bound timestamp and re-stamp the marker over the sanitized
    // dhash, so a later stale signed refresh still fails its check.
    // The notification timestamp itself is never marked signed.
    let signed_bound = existing
        .as_ref()
        .and_then(crate::usync::signed_timestamp_bound);
    let (timestamp, phash) = match signed_bound {
        Some(bound) => (
            bound,
            Some(crate::usync::mark_signed_phash(
                crate::usync::sanitize_wire_phash(dhash.as_deref()).as_deref(),
            )),
        ),
        None => (
            timestamp,
            crate::usync::sanitize_wire_phash(dhash.as_deref()),
        ),
    };

    // Build DeviceListRecord for storage
    // Note: update_device_list() will automatically store under LID if mapping is known
    let device_list = DeviceListRecord {
        user: Arc::from(from_jid.user.as_str()),
        devices: devices
            .iter()
            .map(|d| {
                DeviceInfo::new(d.jid.device, d.key_index).with_hosting(JidExt::is_hosted(&d.jid))
            })
            .collect(),
        timestamp,
        phash,
        raw_id: existing_raw_id,
    };

    if let Err(e) = client.update_device_list(device_list).await {
        warn!(
            target: "Client/AccountSync",
            "Failed to update device list from account_sync: {}",
            e
        );
        return;
    }

    info!(
        target: "Client/AccountSync",
        "Updated own device list from account_sync: {} devices (user: {})",
        devices.len(),
        from_jid.observe()
    );

    // Log individual devices at debug level
    for device in &devices {
        debug!(
            target: "Client/AccountSync",
            "  Device: {} (key-index: {:?})",
            device.jid.observe(),
            device.key_index
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::log_capture;
    use wacore_binary::builder::NodeBuilder;

    #[tokio::test]
    async fn hash_update_logs_only_shape_and_correlation() {
        if log_capture::delegated_to_child(
            "handlers::notification::device::tests::hash_update_logs_only_shape_and_correlation",
        ) {
            return;
        }
        let client =
            crate::test_utils::create_test_client_with_name("device_hash_log_privacy").await;
        let capture = log_capture::session();
        for hash in ["synthetic-key-in-hash", "AQID"] {
            let node = NodeBuilder::new("notification")
                .attr("type", "devices")
                .attr("from", "19990000046@s.whatsapp.net")
                .children([NodeBuilder::new("update").attr("hash", hash).build()])
                .build();
            handle_devices_notification(&client, &node.as_node_ref()).await;
        }
        let records = capture.records_for("whatsapp_rust::handlers::notification::device");
        for context in ["unusable contact hash", "unknown contact hash"] {
            assert!(
                records.iter().any(|(_, text)| text.contains(context)),
                "missing {context}"
            );
        }
        for (_, text) in records {
            for marker in ["synthetic-key-in-hash", "AQID"] {
                assert!(!text.contains(marker));
            }
            if !cfg!(feature = "tracing-pii") {
                assert!(!text.contains("19990000046"));
            }
        }
    }
}
