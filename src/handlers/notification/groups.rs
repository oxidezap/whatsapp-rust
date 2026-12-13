use crate::client::Client;
use crate::types::events::{Event, EventKind};
use log::{debug, warn};
use serde::Deserialize;
use std::sync::Arc;
use wacore::appstate::patch_decode::WAPatchName;
use wacore::client::context::GroupRoutingInfo;
use wacore::runtime::BoxFuture;
use wacore::stanza::groups::{
    GroupNotificationAction, GroupNotificationActionTag, GroupParticipantInfo,
};
use wacore::types::events::{
    GroupUpdate, MexNotification, ReachoutTimelock, ReachoutTimelockUpdate,
};
use wacore::types::message::AddressingMode;
use wacore_binary::NodeContentRef;
use wacore_binary::{NodeRef, OwnedNodeRef};

#[inline]
fn clone_or_take_last<T: Clone>(value: &mut Option<T>, is_last: bool) -> Option<T> {
    if is_last { value.take() } else { value.clone() }
}

fn is_bare_user_jid(jid: &wacore_binary::Jid) -> bool {
    !jid.user.is_empty() && jid.device == 0 && jid.user == jid.user_base()
}

fn is_bare_phone_jid(jid: &wacore_binary::Jid) -> bool {
    jid.server.is_pn_family()
        && is_bare_user_jid(jid)
        && jid.user.bytes().all(|b| b.is_ascii_digit())
}

/// Count participant children under the stanza's single modify child, or None
/// when there is not exactly one modify child. The parsers drop participant
/// children without a jid, so a parsed count alone cannot prove the action
/// carried exactly one replacement.
fn raw_modify_participant_count(node: &NodeRef<'_>) -> Option<usize> {
    let mut found = None;
    for child in node.children()?.iter() {
        if GroupNotificationActionTag::from(child.tag.as_ref())
            != GroupNotificationActionTag::Modify
        {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(
            child
                .children()
                .map(|participants| {
                    participants
                        .iter()
                        .filter(|participant| participant.tag.as_ref() == "participant")
                        .count()
                })
                .unwrap_or(0),
        );
    }
    found
}

enum ModifyAction<'a> {
    Replace {
        phone: Option<&'a wacore_binary::Jid>,
    },
    Backfill {
        phone: &'a wacore_binary::Jid,
    },
    Preserve,
}

/// Decide how a single-participant modify may touch a warm snapshot.
///
/// `None` is the conservative fallback. Anchors must match roster rows in the
/// snapshot addressing family, not just user strings, and a redelivery must
/// never overwrite a newer LID phone mapping. A same-LID phone change needs
/// the snapshot mapping to already hold the new phone, or to equal the
/// author phone the notification itself declares as the old value.
fn modify_action<'a>(
    info: &GroupRoutingInfo,
    old: &wacore_binary::Jid,
    new_participant: &'a GroupParticipantInfo,
    is_lid_addressing_mode: bool,
    author_pn: Option<&wacore_binary::Jid>,
) -> Option<ModifyAction<'a>> {
    let snapshot_is_lid = info.addressing_mode == AddressingMode::Lid;
    let in_snapshot_family = |jid: &wacore_binary::Jid| {
        if snapshot_is_lid {
            jid.server.is_lid_family()
        } else {
            jid.server.is_pn_family()
        }
    };
    // Roster edits match by user string alone, so any matching row in the
    // wrong family or with a device suffix silently absorbs the edit.
    let bad_match = |user: &wacore_binary::CompactString| {
        info.participants
            .iter()
            .any(|p| p.user == *user && (!in_snapshot_family(p) || !is_bare_user_jid(p)))
    };
    if bad_match(&old.user) || bad_match(&new_participant.jid.user) {
        return None;
    }
    let old_present = info.participants.iter().any(|p| p.user == old.user);
    let new_present = info
        .participants
        .iter()
        .any(|p| p.user == new_participant.jid.user);
    let same_identity = old.user == new_participant.jid.user;
    let phone = new_participant.phone_number.as_ref();
    let phone_valid = phone.is_none_or(|pn| {
        is_bare_phone_jid(pn) && pn.user != old.user && pn.user != new_participant.jid.user
    });
    let phone_collides = phone.is_some_and(|pn| {
        info.lid_user_for_phone_user(&pn.user).is_some_and(|lid| {
            lid.as_str() != new_participant.jid.user.as_str() && lid.as_str() != old.user.as_str()
        })
    });
    let existing_mapping = if snapshot_is_lid {
        info.phone_jid_for_lid_user(&new_participant.jid.user)
    } else {
        None
    };
    if !(snapshot_is_lid == is_lid_addressing_mode
        && is_bare_user_jid(old)
        && is_bare_user_jid(&new_participant.jid)
        && in_snapshot_family(old)
        && in_snapshot_family(&new_participant.jid)
        && phone_valid
        && (old_present || new_present))
    {
        return None;
    }
    if !snapshot_is_lid {
        return Some(if same_identity || !old_present {
            ModifyAction::Preserve
        } else {
            ModifyAction::Replace { phone: None }
        });
    }
    if same_identity {
        return match (phone, existing_mapping) {
            (Some(pn), Some(mapped)) if mapped == pn => Some(ModifyAction::Preserve),
            (Some(pn), Some(mapped)) if author_pn == Some(mapped) && !phone_collides => {
                Some(ModifyAction::Backfill { phone: pn })
            }
            _ => None,
        };
    }
    if !old_present {
        if existing_mapping.is_some() {
            return Some(ModifyAction::Preserve);
        }
        return match phone {
            Some(pn) if !phone_collides => Some(ModifyAction::Backfill { phone: pn }),
            Some(_) => None,
            None => Some(ModifyAction::Preserve),
        };
    }
    // Removing the old user also drops the mapping whose phone side matches
    // it, which may belong to a different LID.
    let reverse_collision = info
        .lid_user_for_phone_user(&old.user)
        .is_some_and(|lid| lid.as_str() != old.user.as_str());
    if phone_collides
        || reverse_collision
        || matches!((existing_mapping, phone), (Some(mapped), Some(pn)) if mapped != pn)
    {
        return None;
    }
    Some(ModifyAction::Replace { phone })
}

/// Sync is fire-and-forget (spawned), so this is not async -- it parses
/// collection nodes synchronously and spawns the async sync task.
pub(crate) fn handle_server_sync_notification(client: &Arc<Client>, nr: &NodeRef<'_>) {
    use std::str::FromStr;

    let mut collections = Vec::new();
    if let Some(children) = nr.children() {
        for collection_node in children.iter().filter(|c| c.tag == "collection") {
            let name_cow = collection_node.attrs().optional_string("name");
            let name_str = name_cow.as_deref().unwrap_or("<unknown>");
            let server_version = collection_node.attrs().optional_u64("version").unwrap_or(0);
            debug!(
                target: "Client/AppState",
                "Received server_sync for collection '{}' version {}",
                name_str, server_version
            );
            if let Ok(patch_name) = WAPatchName::from_str(name_str)
                && !matches!(patch_name, WAPatchName::Unknown)
            {
                collections.push((patch_name, server_version));
            }
        }
    }

    if !collections.is_empty() {
        let client_clone = client.clone();
        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        // A notification can own a collection the post-login sync skips.
        // Include it in the benchmark drain even before its first poll.
        #[cfg(feature = "bench-harness")]
        let startup = client.bench_startup.begin_background();
        client
            .runtime
            .spawn(Box::pin(async move {
                #[cfg(feature = "bench-harness")]
                let _startup = startup;
                if client_clone
                    .connection_generation
                    .load(std::sync::atomic::Ordering::Acquire)
                    != generation
                {
                    log::debug!(target: "Client/AppState", "server_sync task cancelled: connection generation changed");
                    return;
                }

                let backend = client_clone.persistence_manager.backend();
                let mut to_sync = Vec::new();
                for (name, server_version) in collections {
                    if server_version > 0 {
                        match backend.get_version(name.as_str()).await {
                            Ok(Some(state)) if state.version >= server_version => {
                                debug!(
                                    target: "Client/AppState",
                                    "Skipping server_sync for {:?}: local version {} >= server version {}",
                                    name, state.version, server_version
                                );
                                continue;
                            }
                            Ok(_) => {}
                            Err(e) => {
                                warn!(
                                    target: "Client/AppState",
                                    "Failed to get local version for {:?}: {e}, syncing anyway",
                                    name
                                );
                            }
                        }
                    }
                    to_sync.push(name);
                }

                if !to_sync.is_empty() {
                    if client_clone.is_shutting_down() {
                        log::debug!(target: "Client/AppState", "Skipping server_sync: client is shutting down");
                        return;
                    }
                    if client_clone
                        .connection_generation
                        .load(std::sync::atomic::Ordering::Acquire)
                        != generation
                    {
                        log::debug!(target: "Client/AppState", "server_sync task cancelled: connection generation changed during version check");
                        return;
                    }
                    let scope = client_clone.sync_scope(None);
                    let sync_fut: BoxFuture<'static, ()> =
                        Box::pin(run_server_sync_collections(client_clone, to_sync, scope));
                    sync_fut.await;
                }
            }))
            .detach();
    }
}

/// The heavy half of the `server_sync` task, kept out of the spawned future's
/// layout on purpose. Awaiting `sync_collections_batched` inline unified its
/// ~8 KiB state machine into the task every notification allocates, so the
/// dispatch site awaits this through a boxed `dyn Future`: the no-op path
/// that only checks versions pays nothing, and the box is allocated solely
/// when a sync actually runs.
async fn run_server_sync_collections(
    client: Arc<Client>,
    to_sync: Vec<WAPatchName>,
    scope: crate::client::SyncScope,
) {
    let requested = to_sync.clone();
    let result = client.sync_collections_batched(to_sync, scope).await;
    if !client.is_shutting_down() {
        client.report_background_sync(
            "app state sync from server_sync",
            scope,
            crate::client::SyncSettles::JustTheCollections,
            &requested,
            result,
        );
    }
}

/// Handle w:gp2 group notifications.
///
/// Parses all child actions (participant changes, setting changes, metadata updates)
/// and dispatches typed `Event::GroupUpdate` events for each.
///
/// Reference: WhatsApp Web `WAWebHandleGroupNotification` (Ri7Gf1BxhsX.js:12556-12962)
#[cfg_attr(
    feature = "tracing",
    tracing::instrument(name = "wa.notif.group", level = "debug", skip_all)
)]
pub(crate) async fn handle_group_notification(
    client: &Arc<Client>,
    node: Arc<OwnedNodeRef>,
    scope: crate::client::NotificationScope<'_>,
) -> bool {
    if !scope.is_current(client) {
        return false;
    }
    // `<groups_dirty>` is the one `w:gp2` stanza the server sends about itself:
    // `from` is `s.whatsapp.net`, not a group. Parsing it as an ordinary group
    // notification would name the server as the group in every event it
    // produced, so it is routed out before that can happen.
    if let Some(groups) = wacore::stanza::groups::parse_groups_dirty(node.get()) {
        handle_groups_dirty(client, groups);
        client
            .core
            .event_bus
            .dispatch(Event::Notification(Arc::clone(&node)));
        return true;
    }

    #[cfg(feature = "generated-group-notifications")]
    let parsed_notification = client.parse_group_notification(node.get());
    #[cfg(not(feature = "generated-group-notifications"))]
    let parsed_notification = Ok::<_, &'static str>(
        wacore::stanza::groups::GroupNotification::try_from_node_ref(node.get()),
    );
    let mut notification = match parsed_notification {
        Ok(Some(n)) => n,
        Ok(None) => {
            warn!(target: "Client/Group", "w:gp2 notification missing 'from' attribute");
            return true;
        }
        Err(error) => {
            warn!(target:"Client/Group","w:gp2 notification rejected: {error}");
            return true;
        }
    };

    let timestamp = i64::try_from(notification.timestamp)
        .ok()
        .and_then(wacore::time::from_secs)
        .unwrap_or_else(|| client.runtime.wall_time_utc());

    let actions = std::mem::take(&mut notification.actions);
    let action_count = actions.len();

    for (action_index, action) in actions.into_iter().enumerate() {
        if !scope.is_current(client) {
            return false;
        }
        // Granularly patch group cache instead of invalidating — matches WA Web's
        // addParticipantInfo / removeParticipantInfo pattern and avoids a
        // group metadata IQ round-trip.
        match &action {
            GroupNotificationAction::Add { participants, .. }
            | GroupNotificationAction::Promote { participants, .. } => {
                let Some(metadata) = scope
                    .run(client, client.lock_group_metadata(&notification.group_jid))
                    .await
                else {
                    return false;
                };
                let current = match scope.run(client, metadata.current_or_persisted()).await {
                    Some(Ok(current)) => current,
                    Some(Err(err)) => {
                        warn!(target: "Client/Group", "Failed to load group metadata from storage; ACK withheld: {err}");
                        return false;
                    }
                    None => return false,
                };
                let is_add = matches!(action, GroupNotificationAction::Add { .. });
                if let Some(info) = current {
                    let mut info = Arc::unwrap_or_clone(info);
                    info.add_participants(
                        participants
                            .iter()
                            .map(|p| (&p.jid, p.phone_number.as_ref())),
                    );
                    if let Err(err) = metadata.publish_scoped(Arc::new(info), Some(scope)).await {
                        warn!(target: "Client/Group", "Failed to persist group metadata on {}; ACK withheld: {err}", action.tag_name());
                        return false;
                    }
                    debug!(
                        target: "Client/Group",
                        "Patched group cache for {}: {} {} participants",
                        notification.group_jid.observe(),
                        if is_add { "added" } else { "promoted" },
                        participants.len()
                    );
                } else if is_add {
                    debug!(
                        target: "Client/Group",
                        "No group metadata found for {}: skipping in-place patch (add)",
                        notification.group_jid.observe()
                    );
                }
            }
            GroupNotificationAction::Remove { participants, .. } => {
                let users: Vec<&str> = participants.iter().map(|p| p.jid.user.as_str()).collect();
                let Some(metadata) = scope
                    .run(client, client.lock_group_metadata(&notification.group_jid))
                    .await
                else {
                    return false;
                };
                let current = match scope.run(client, metadata.current_or_persisted()).await {
                    Some(Ok(current)) => current,
                    Some(Err(err)) => {
                        warn!(target: "Client/Group", "Failed to load group metadata from storage; ACK withheld: {err}");
                        return false;
                    }
                    None => return false,
                };
                if !scope.is_current(client) {
                    return false;
                }
                let mut publish_err = None;
                if let Some(info) = current {
                    let mut info = Arc::unwrap_or_clone(info);
                    info.remove_participants(&users);
                    if let Err(err) = metadata.publish_scoped(Arc::new(info), Some(scope)).await {
                        warn!(target: "Client/Group", "Failed to persist group metadata on remove: {err}");
                        publish_err = Some(err);
                    }
                    debug!(
                        target: "Client/Group",
                        "Patched group cache for {}: removed {} participants",
                        notification.group_jid.observe(), participants.len()
                    );
                } else {
                    debug!(
                        target: "Client/Group",
                        "No group metadata found for {}: skipping in-place patch (remove)",
                        notification.group_jid.observe()
                    );
                }
                if let Err(error) = metadata
                    .rotate_sender_key_on_participant_remove(&users)
                    .await
                {
                    warn!(target: "Client/Group", "Sender-key retirement failed; ACK withheld: {error}");
                    return false;
                }
                if let Some(err) = publish_err {
                    warn!(target: "Client/Group", "Failed to persist group metadata on remove; ACK withheld: {err}");
                    return false;
                }
            }
            GroupNotificationAction::Demote { .. } => {
                // Roles changed; participant set and routing info remain valid.
                debug!(
                    target: "Client/Group",
                    "Group demote notification for {}: participant routing unchanged",
                    notification.group_jid.observe()
                );
            }
            GroupNotificationAction::MembershipApprovalMode { enabled, .. } => {
                debug!(
                    target: "Client/Group",
                    "Group membership approval mode changed for {} to {enabled}: retaining cached metadata",
                    notification.group_jid.observe()
                );
            }
            GroupNotificationAction::Locked { .. }
            | GroupNotificationAction::Unlocked
            | GroupNotificationAction::Announce
            | GroupNotificationAction::NotAnnounce
            | GroupNotificationAction::Ephemeral { .. }
            | GroupNotificationAction::MemberAddMode { .. } => {
                debug!(
                    target: "Client/Group",
                    "Group setting updated ({}) for {}: retaining cached metadata",
                    action.tag_name(),
                    notification.group_jid.observe()
                );
            }
            GroupNotificationAction::Modify { participants, .. } => {
                // A participant changed number / migrated PN<->LID. WA Web
                // (`modifyParticipantInfo`) removes the notification author,
                // which is the old identity from the `participant` attribute,
                // adds the single participant carried by the action, and sets
                // `rotateKey`. Patch only a warm snapshot. A cold persisted
                // roster has not been validated as a whole, and one
                // replacement cannot validate its other members, so cold
                // keeps the scoped invalidation below. Our own sender key
                // rotates unconditionally in both paths.
                let Some(metadata) = scope
                    .run(client, client.lock_group_metadata(&notification.group_jid))
                    .await
                else {
                    return false;
                };
                if !scope.is_current(client) {
                    return false;
                }
                let replacement = match (notification.participant.as_ref(), participants.as_slice())
                {
                    (Some(old), [new_participant])
                        if !notification.has_incomplete_participant_information
                            && raw_modify_participant_count(node.get()) == Some(1) =>
                    {
                        Some((old, new_participant))
                    }
                    _ => None,
                };
                let mut publish_err = None;
                let mut patched = false;
                if let Some((old, new_participant)) = replacement {
                    match scope.run(client, metadata.current()).await {
                        None => return false,
                        Some(None) => {}
                        Some(Some(info)) => {
                            if !scope.is_current(client) {
                                return false;
                            }
                            if let Some(action) = modify_action(
                                &info,
                                old,
                                new_participant,
                                notification.is_lid_addressing_mode,
                                notification.participant_pn.as_ref(),
                            ) {
                                let (patched_info, evict) = match action {
                                    ModifyAction::Preserve => (info, false),
                                    ModifyAction::Replace { phone } => {
                                        let mut info = Arc::unwrap_or_clone(info);
                                        info.remove_participants(&[old.user.as_str()]);
                                        info.add_participants(std::iter::once((
                                            &new_participant.jid,
                                            phone,
                                        )));
                                        (Arc::new(info), true)
                                    }
                                    ModifyAction::Backfill { phone } => {
                                        let mut info = Arc::unwrap_or_clone(info);
                                        info.add_participants(std::iter::once((
                                            &new_participant.jid,
                                            Some(phone),
                                        )));
                                        (Arc::new(info), true)
                                    }
                                };
                                if !scope.is_current(client) {
                                    return false;
                                }
                                patched = true;
                                let result = if evict {
                                    metadata.evict_and_publish(patched_info).await
                                } else {
                                    metadata.publish_scoped(patched_info, None).await
                                };
                                if let Err(err) = result {
                                    publish_err = Some(err);
                                }
                                debug!(
                                    target: "Client/Group",
                                    "Patched group cache: applied modify for 1 participant"
                                );
                            }
                        }
                    }
                }
                if !patched {
                    debug!(
                        target: "Client/Group",
                        "Group modify (number/LID migration) for {}: invalidating metadata and rotating sender key",
                        notification.group_jid.observe()
                    );
                    metadata.invalidate_scoped(Some(scope)).await;
                }
                if let Err(error) = metadata.force_rotate_own_sender_key().await {
                    warn!(target: "Client/Group", "Sender-key retirement failed; ACK withheld: {error}");
                    return false;
                }
                if publish_err.is_some() {
                    warn!(target: "Client/Group", "Failed to persist group metadata on modify; ACK withheld");
                    return false;
                }
            }
            _ => {}
        }

        if !scope.is_current(client) {
            return false;
        }
        debug!(
            target: "Client/Group",
            "Group notification: group={}, action={}",
            notification.group_jid.observe(), action.tag_name()
        );

        let is_last_action = action_index + 1 == action_count;
        client
            .core
            .event_bus
            .dispatch_with(EventKind::GroupUpdate, || {
                Event::GroupUpdate(
                    GroupUpdate::builder()
                        .group_jid(notification.group_jid.clone())
                        .maybe_notification_id(clone_or_take_last(
                            &mut notification.notification_id,
                            is_last_action,
                        ))
                        .maybe_notify(clone_or_take_last(&mut notification.notify, is_last_action))
                        .maybe_offline(clone_or_take_last(
                            &mut notification.offline,
                            is_last_action,
                        ))
                        .action_index(u32::try_from(action_index).unwrap_or(u32::MAX))
                        .maybe_participant(clone_or_take_last(
                            &mut notification.participant,
                            is_last_action,
                        ))
                        .maybe_participant_pn(clone_or_take_last(
                            &mut notification.participant_pn,
                            is_last_action,
                        ))
                        .maybe_participant_username(clone_or_take_last(
                            &mut notification.participant_username,
                            is_last_action,
                        ))
                        .maybe_participant_country_code(clone_or_take_last(
                            &mut notification.participant_country_code,
                            is_last_action,
                        ))
                        .timestamp(timestamp)
                        .is_lid_addressing_mode(notification.is_lid_addressing_mode)
                        .has_incomplete_participant_information(
                            notification.has_incomplete_participant_information,
                        )
                        .action(Box::new(action))
                        .build(),
                )
            });
    }

    // Also dispatch legacy generic notification for backward compatibility
    if !scope.is_current(client) {
        return false;
    }
    client
        .core
        .event_bus
        .dispatch(Event::Notification(Arc::clone(&node)));
    true
}

/// The server named these groups' cached metadata stale.
///
/// Dropping the group's snapshot is what every other staleness signal in this
/// file does (see the `Remove` / expired-cache arms above); the next send or
/// `group_info` query re-fetches. Doing nothing would leave a group's
/// participant list wrong for as long as the cache lives, which is a message
/// encrypted to a device set the group no longer has.
///
/// Two properties are in tension here, and the lane wins.
///
/// It goes through `lock_group_metadata` rather than dropping the cache entry
/// directly, because that lane *is* the invalidation protocol. A cold
/// `routing_info` holds the guard across its IQ precisely so an invalidation
/// cannot be lost against it — with no cached `Arc` to compare, the lane is
/// the only thing that distinguishes "still absent" from "a notification
/// invalidated an already-absent snapshot", and it publishes its result
/// unconditionally. An eviction taken outside the lane is invisible to that
/// query, which then republishes membership it fetched before this
/// notification. (The warm path is safe either way: it publishes only when
/// `Arc::ptr_eq` says its snapshot is still current.)
///
/// It is spawned, because `Client::process_node` defers this stanza's
/// transport `<ack>` until the router's dispatch returns, and one notification
/// may name up to 10 000 groups — WA Web's parser bounds the `<group>`
/// children at `1..1e4`. A lane acquisition and a storage round trip each,
/// drained serially, is long enough for the server to retransmit and start the
/// work over.
///
/// That leaves a window between this returning and the task running, in which
/// a send can still read a stale snapshot. It is bounded by an uncontended
/// lane acquisition and the fan-out below, and it is strictly narrower than the official client's:
/// `handleGroupsDirtyNotificationJob` queues a persisted job and does not run
/// it until `waitForOfflineDeliveryEnd()` and `waitForConnection()` have both
/// resolved. Closing it entirely needs an invalidation generation the cache
/// does not have — see the PR discussion.
///
/// Deliberately unguarded, unlike the dirty-bit resync in `handlers/ib.rs`.
/// That one sends an IQ whose result belongs to the connection that asked for
/// it, so it checks the connection generation and `is_shutting_down`. Dropping
/// a snapshot is idempotent and correct on any generation, and
/// `is_shutting_down` would be actively wrong: it is `expected_disconnect ||
/// !is_running`, true between connections as well as at the end of one, so the
/// work would throw itself away exactly when a reconnect is about to make the
/// stale metadata reachable again.
fn handle_groups_dirty(client: &Arc<Client>, groups: Vec<wacore_binary::Jid>) {
    use futures::StreamExt;

    // Each group's work sits behind its own per-JID lane, so entries never
    // contend with one another; this bounds how many storage round trips — and,
    // for a custom cache store, remote ones — are in flight at once. Draining
    // serially would make a group's stale window the sum of every entry ahead
    // of it, which with the parser's 10 000-group ceiling is a tail measured in
    // whole round-trip multiples rather than one.
    const GROUPS_DIRTY_INVALIDATE_CONCURRENCY: usize = 16;

    let client = Arc::clone(client);
    client
        .clone()
        .runtime
        .spawn(Box::pin(async move {
            futures::stream::iter(groups)
                .map(|jid| {
                    let client = Arc::clone(&client);
                    async move {
                        debug!(
                            target: "Client/Group",
                            "groups_dirty: invalidating cached metadata for {}",
                            jid.observe()
                        );
                        client.lock_group_metadata(&jid).await.invalidate().await;
                    }
                })
                .buffer_unordered(GROUPS_DIRTY_INVALIDATE_CONCURRENCY)
                .for_each(|()| std::future::ready(()))
                .await;
        }))
        .detach();
}

/// Handle `<notification type="newsletter">` live updates.
///
/// The notif IR confirms the notification type but exposes no structure for
/// `<live_updates>`; the fields read here come from a capture. Each
/// `<message server_id>` carried `<forwards_count>`, `<votes>` (polls only)
/// and `<reactions>`, in the same shapes as the history IQ, so the history
/// parsers read them. The first notification after subscribing is a snapshot
/// of the recent messages and later ones carry only the messages that changed,
/// so a message missing from an update has not changed, not dropped to zero.
/// The raw notification is always forwarded too.
pub(crate) fn handle_newsletter_notification(client: &Arc<Client>, node: Arc<OwnedNodeRef>) {
    use crate::features::newsletter::{parse_count_child, parse_poll_votes, parse_reaction_counts};
    use wacore::types::events::{
        NewsletterLiveUpdate, NewsletterLiveUpdateMessage, NewsletterLiveUpdatePollVote,
        NewsletterLiveUpdateReaction,
    };

    let nr = node.get();

    let Some(newsletter_jid) = nr.attrs().optional_jid("from") else {
        return;
    };

    if let Some(live_updates) = nr.get_optional_child("live_updates")
        && let Some(messages_node) = live_updates.get_optional_child("messages")
        && let Some(children) = messages_node.children()
    {
        let messages: Vec<_> = children
            .iter()
            .filter(|n| n.tag.as_ref() == "message")
            .filter_map(|msg_node| {
                let server_id = msg_node
                    .get_attr("server_id")
                    .map(|v| v.as_str())
                    .and_then(|s| s.parse::<u64>().ok())?;

                let reactions = parse_reaction_counts(msg_node)
                    .into_iter()
                    .map(|r| {
                        NewsletterLiveUpdateReaction::builder()
                            .code(r.code)
                            .count(r.count)
                            .build()
                    })
                    .collect();

                let votes = parse_poll_votes(msg_node)
                    .into_iter()
                    .map(|v| {
                        NewsletterLiveUpdatePollVote::builder()
                            .option_hash(v.option_hash)
                            .count(v.count)
                            .build()
                    })
                    .collect();

                Some(
                    NewsletterLiveUpdateMessage::builder()
                        .server_id(server_id)
                        .reactions(reactions)
                        .votes(votes)
                        .maybe_forwards_count(parse_count_child(msg_node, "forwards_count"))
                        .build(),
                )
            })
            .collect();

        if !messages.is_empty() {
            client.core.event_bus.dispatch(Event::NewsletterLiveUpdate(
                NewsletterLiveUpdate::builder()
                    .newsletter_jid(newsletter_jid)
                    .messages(messages)
                    .build(),
            ));
        }
    }

    // Also dispatch raw notification for backward compatibility
    client
        .core
        .event_bus
        .dispatch(Event::Notification(Arc::clone(&node)));
}

/// `<notification type="mex"><update op_name="…">{json}</update></notification>`
/// Routed by `op_name` so the dispatcher survives bundle rebuilds.
pub(crate) fn handle_mex_notification(client: &Arc<Client>, node: &NodeRef<'_>) {
    let Some(update_node) = node.get_optional_child("update") else {
        warn!(
            target: "Client/Mex",
            "mex notification missing <update> child: {}",
            crate::logging::StanzaSummary::from(node)
        );
        return;
    };

    let Some(op_name) = update_node.attrs().optional_string("op_name") else {
        warn!(
            target: "Client/Mex",
            "mex notification <update> missing op_name attribute: {}",
            crate::logging::StanzaSummary::from(node)
        );
        return;
    };

    // `from_str` skips the redundant UTF-8 validation `from_slice` would
    // do on a `&str`.
    let parsed = match update_node.content.as_ref() {
        Some(NodeContentRef::String(s)) => serde_json::from_str(s),
        Some(NodeContentRef::Bytes(b)) => serde_json::from_slice(b.as_ref()),
        _ => {
            warn!(target: "Client/Mex", "mex notification op={op_name} has no JSON body");
            return;
        }
    };
    let payload: serde_json::Value = match parsed {
        Ok(v) => v,
        Err(e) => {
            warn!(target: "Client/Mex", "mex notification op={op_name} JSON parse failed: {e}");
            return;
        }
    };

    super::scheduled::dispatch(&client.core.event_bus, &op_name, &payload);

    let mut attrs = node.attrs();
    let from = attrs.optional_jid("from");
    let stanza_id = attrs.optional_string("id").map(|s| s.into_owned());
    let offline = attrs.optional_string("offline").map(|s| s.into_owned());
    let op_name = op_name.into_owned();

    debug!(
        target: "Client/Mex",
        "mex notification received: op_name={op_name} offline={}",
        offline.is_some()
    );
    // WAWebHandleMexNotification routes this exact op with mexResponse.data;
    // WAWebMexReachoutTimelockNotificationHandler reads the notify field. Reuse
    // the pull state's Deserialize impl on the borrowed subtree: the raw twin
    // retains the entire original Value, including fields we do not model.
    if op_name == "NotificationUserReachoutTimelockUpdate"
        && client
            .core
            .event_bus
            .has_handler_for(EventKind::ReachoutTimelockUpdate)
        && let Some(state) = payload
            .get("data")
            .and_then(|data| data.get("xwa2_notify_account_reachout_timelock"))
            .filter(|state| state.is_object())
    {
        match ReachoutTimelock::deserialize(state) {
            Ok(state) => client
                .core
                .event_bus
                .dispatch(Event::ReachoutTimelockUpdate(
                    ReachoutTimelockUpdate::builder()
                        .state(state)
                        .maybe_from(from.clone())
                        .maybe_stanza_id(stanza_id.clone())
                        .maybe_offline(offline.clone())
                        .build(),
                )),
            Err(e) => {
                warn!(target: "Client/Mex", "mex notification op={op_name} invalid reachout state: {e}");
            }
        }
    }
    client
        .core
        .event_bus
        .dispatch_with(EventKind::MexNotification, || {
            Event::MexNotification(
                MexNotification::builder()
                    .op_name(op_name)
                    .maybe_from(from)
                    .maybe_stanza_id(stanza_id)
                    .maybe_offline(offline)
                    .payload(payload)
                    .build(),
            )
        });
}

/// Handle `<notification type="disappearing_mode">` — a contact changed
/// their default disappearing messages setting.
///
/// WA Web: `WAWebHandleDisappearingModeNotification` parses the
/// `<disappearing_mode duration="..." t="..."/>` child and calls
/// `WAWebUpdateDisappearingModeForContact` which applies the update only
/// if the new timestamp is newer than the stored one.
///
/// We dispatch `Event::DisappearingModeChanged` and let consumers decide
/// how to persist/apply it.
pub(crate) fn handle_disappearing_mode_notification(client: &Arc<Client>, node: &NodeRef<'_>) {
    let mut attrs = node.attrs();
    let from = attrs.jid("from").to_non_ad();

    let Some(dm_node) = node.get_optional_child("disappearing_mode") else {
        warn!(
            "disappearing_mode notification missing <disappearing_mode> child: {}",
            crate::logging::StanzaSummary::from(node)
        );
        return;
    };

    let mut dm_attrs = dm_node.attrs();

    // WA Web: `t.attrInt("duration", 0)` — defaults to 0 (disabled).
    let duration = dm_attrs
        .optional_string("duration")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);

    // WA Web: `t.attrTime("t")` — required, no default.
    let Some(setting_timestamp) = dm_attrs
        .optional_string("t")
        .and_then(|s| s.parse::<i64>().ok())
        .and_then(wacore::time::from_secs)
    else {
        warn!(
            "disappearing_mode notification missing or invalid 't' attribute: {}",
            crate::logging::StanzaSummary::from(node)
        );
        return;
    };

    debug!(
        "Disappearing mode changed for {}: duration={}s, t={}",
        from.observe(),
        duration,
        setting_timestamp
    );

    client
        .core
        .event_bus
        .dispatch(Event::DisappearingModeChanged(
            wacore::types::events::DisappearingModeChanged::builder()
                .from(from)
                .duration(duration)
                .setting_timestamp(setting_timestamp)
                .build(),
        ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_impl::TokioRuntime;
    use crate::store::persistence_manager::PersistenceManager;
    use crate::test_utils::{MockHttpClient, create_test_backend};
    use crate::transport::mock::MockTransportFactory;
    use std::future::Future;
    use std::mem::size_of_val;
    use std::pin::Pin;
    use std::time::Duration;
    use wacore::runtime::{AbortHandle, Runtime};
    use wacore_binary::builder::NodeBuilder;
    use wacore_binary::node::Node;

    /// Records the concrete size of every future handed to the runtime.
    ///
    /// Same probe as the post-login task ceiling in `crate::client::node_io`:
    /// `size_of_val` on the unsized `dyn Future` behind the `Pin<Box<_>>`
    /// reads the vtable, so what it reports is exactly the coroutine layout
    /// the boxing allocated.
    struct SizingRuntime {
        inner: TokioRuntime,
        sizes: Arc<std::sync::Mutex<Vec<usize>>>,
    }

    #[async_trait::async_trait]
    impl Runtime for SizingRuntime {
        fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            self.sizes
                .lock()
                .expect("sizes mutex")
                .push(size_of_val(&*future));
            self.inner.spawn(future)
        }

        fn spawn_detached(&self, future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) {
            self.sizes
                .lock()
                .expect("sizes mutex")
                .push(size_of_val(&*future));
            self.inner.spawn_detached(future);
        }

        fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            self.inner.sleep(duration)
        }

        fn spawn_blocking(
            &self,
            f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            self.inner.spawn_blocking(f)
        }

        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            self.inner.yield_now()
        }
    }

    fn server_sync_node(collections: &[(&str, u64)]) -> Node {
        NodeBuilder::new("notification")
            .attr("type", "server_sync")
            .attr("from", "s.whatsapp.net")
            .attr("id", "server-sync-1")
            .attr("t", "1704067200")
            .children(collections.iter().map(|(name, version)| {
                NodeBuilder::new("collection")
                    .attr("name", *name)
                    .attr("version", version.to_string())
                    .build()
            }))
            .build()
    }

    /// The `server_sync` task is spawned on every burst the server sends during
    /// connect and reconnect, so its future is allocated once per notification
    /// even when the version check inside finds nothing to do. Awaiting the
    /// sync engine inline put the union of its locals in there (8,072 B
    /// measured on x86_64); awaiting it behind a boxed `dyn Future` keeps the
    /// task to its own locals (152 B). This pins the shape, not the exact
    /// number: a future above the bound means the engine has been inlined
    /// back in. Budget: rebaseline per
    /// [layout asserts](../../../agent_docs/testing.md).
    #[tokio::test]
    async fn the_server_sync_task_does_not_carry_the_sync_engine() {
        const MAX_SERVER_SYNC_FUTURE_BYTES: usize = 512;

        let sizes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let persistence_manager = Arc::new(
            PersistenceManager::new(create_test_backend().await)
                .await
                .expect("persistence manager"),
        );
        // Seed the announced version, so the task in the background takes the
        // version-check exit instead of driving a sync against a client with
        // no socket.
        persistence_manager
            .backend()
            .set_version(
                WAPatchName::Regular.as_str(),
                wacore::appstate::hash::HashState {
                    version: 7,
                    ..Default::default()
                },
            )
            .await
            .expect("the test backend should accept a version");
        let client = Client::builder()
            .with_runtime(SizingRuntime {
                inner: TokioRuntime,
                sizes: sizes.clone(),
            })
            .with_persistence_manager(persistence_manager)
            .with_transport_factory(MockTransportFactory::new())
            .with_http_client(MockHttpClient)
            .build()
            .await
            .expect("client build")
            .into_client();

        // Only what this dispatch spawns: construction has already recorded
        // its own, and the spawn below happens inline in this call.
        let before = sizes.lock().expect("sizes mutex").len();
        let node = server_sync_node(&[("regular", 7)]);
        let node_ref = node.as_node_ref();
        handle_server_sync_notification(&client, &node_ref);

        let spawned = sizes.lock().expect("sizes mutex")[before..].to_vec();
        assert_eq!(
            spawned.len(),
            1,
            "dispatching server_sync must spawn exactly one task, spawned: {spawned:?}"
        );
        assert!(
            spawned[0] < MAX_SERVER_SYNC_FUTURE_BYTES,
            "server_sync future grew to {} B (spawned: {spawned:?}); \
             the limit is {MAX_SERVER_SYNC_FUTURE_BYTES} B",
            spawned[0],
        );
    }

    /// A collection the server announces ahead of the local version must reach
    /// the sync engine: the notification path ends in an IQ on the wire, and
    /// the answered round persists a version for the collection.
    #[tokio::test]
    async fn a_stale_server_sync_drives_a_sync_and_persists_a_version() {
        use crate::client::batch_result;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        assert!(
            client
                .persistence_manager
                .backend()
                .get_version(WAPatchName::Regular.as_str())
                .await
                .expect("the test backend should be readable")
                .is_none(),
            "the collection starts with no local version"
        );

        let node = server_sync_node(&[("regular", 1)]);
        let node_ref = node.as_node_ref();
        #[cfg(feature = "bench-harness")]
        tokio::time::timeout(Duration::from_secs(5), client.bench_startup.wait())
            .await
            .expect("client setup must finish before the notification");
        handle_server_sync_notification(&client, &node_ref);
        #[cfg(feature = "bench-harness")]
        {
            assert_eq!(client.bench_startup.pending(), 1);
            assert_eq!(client.bench_startup.pending_before_offline(), 0);
        }

        // The engine asks the server exactly what the direct-call harness
        // answers with an empty collection result, which counts as synced.
        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let sent = sent.get().to_owned();
        let id = sent
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        let response = batch_result(&id, &[("regular", None)]);
        #[cfg(feature = "bench-harness")]
        assert_eq!(client.bench_startup.pending(), 1);
        crate::test_utils::answer_iq(&client, &id, &response).await;
        #[cfg(feature = "bench-harness")]
        tokio::time::timeout(Duration::from_secs(5), client.bench_startup.wait())
            .await
            .expect("the notification task must finish after applying the response");

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let stored = client
                    .persistence_manager
                    .backend()
                    .get_version(WAPatchName::Regular.as_str())
                    .await
                    .expect("the test backend should stay readable");
                if stored.is_some() {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the answered sync must persist a version for the collection");
        assert!(
            !transport.sent().is_empty(),
            "a stale server_sync must engage the sync engine on the wire"
        );
    }

    /// A collection already at (or ahead of) the announced version syncs
    /// nothing: the version check inside the task filters it before any IQ.
    /// An unrecognized collection name never even reaches the task.
    #[tokio::test]
    async fn a_current_server_sync_sends_nothing() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client
            .persistence_manager
            .backend()
            .set_version(
                WAPatchName::Regular.as_str(),
                wacore::appstate::hash::HashState {
                    version: 5,
                    ..Default::default()
                },
            )
            .await
            .expect("the test backend should accept a version");

        for collections in [
            // Local version 5 >= server version 5: filtered by the check.
            vec![("regular", 5)],
            // Unknown names are dropped while parsing: nothing to spawn for.
            vec![("not-a-collection", 9)],
        ] {
            let node = server_sync_node(&collections);
            let node_ref = node.as_node_ref();
            handle_server_sync_notification(&client, &node_ref);
        }

        // The checks above are two local store reads; a sync that ran by
        // mistake would have an IQ on the wire long before this elapses.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            transport.sent().is_empty(),
            "an up-to-date server_sync must not reach the wire"
        );
    }

    fn counter(tag: &'static str, count: u64) -> Node {
        NodeBuilder::new(tag).attr("count", count).build()
    }

    fn live_message(server_id: u64, children: Vec<Node>) -> Node {
        NodeBuilder::new("message")
            .attr("server_id", server_id)
            .children(children)
            .build()
    }

    fn live_updates(messages: Vec<Node>) -> Arc<OwnedNodeRef> {
        let node = NodeBuilder::new("notification")
            .attr(
                "from",
                "120363000000000001@newsletter"
                    .parse::<wacore_binary::Jid>()
                    .expect("jid"),
            )
            .attr("type", "newsletter")
            .attr("id", "140965900")
            .children([NodeBuilder::new("live_updates")
                .children([NodeBuilder::new("messages").children(messages).build()])
                .build()])
            .build();
        crate::test_utils::node_to_owned_ref(&node)
    }

    async fn live_update_messages(
        node: Arc<OwnedNodeRef>,
    ) -> Vec<wacore::types::events::NewsletterLiveUpdateMessage> {
        let client = crate::test_utils::create_test_client().await;
        let collector = Arc::new(crate::test_utils::TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();

        handle_newsletter_notification(&client, node);

        let updates: Vec<_> = collector
            .events()
            .iter()
            .filter_map(|event| match &**event {
                Event::NewsletterLiveUpdate(update) => Some(update.messages.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(updates.len(), 1, "one notification is one live update");
        updates.into_iter().next().expect("one update")
    }

    /// The shape of a captured live update: every message carries
    /// `<forwards_count>` and `<reactions>`, and a poll adds `<votes>` between
    /// them, each in the history IQ's shape.
    #[tokio::test]
    async fn a_live_update_carries_poll_tallies_and_forwards() {
        let hashes = [[1u8; 32], [2u8; 32], [3u8; 32], [4u8; 32]];
        let counts = [183_189u64, 179_386, 392_787, 225_555];
        let votes = hashes.iter().zip(counts).map(|(hash, count)| {
            NodeBuilder::new("vote")
                .attr("count", count)
                .bytes(hash.as_slice())
                .build()
        });
        let reactions = || {
            NodeBuilder::new("reactions")
                .children([NodeBuilder::new("reaction")
                    .attr("code", "😡")
                    .attr("count", 61u64)
                    .build()])
                .build()
        };

        let messages = live_update_messages(live_updates(vec![
            live_message(
                777,
                vec![
                    counter("forwards_count", 9426),
                    NodeBuilder::new("votes").children(votes).build(),
                    reactions(),
                ],
            ),
            live_message(778, vec![counter("forwards_count", 12), reactions()]),
        ]))
        .await;

        assert_eq!(messages.len(), 2);
        let poll = &messages[0];
        assert_eq!(poll.server_id, 777);
        assert_eq!(poll.forwards_count, Some(9426));
        assert_eq!(
            poll.votes
                .iter()
                .map(|v| (v.option_hash, v.count))
                .collect::<Vec<_>>(),
            hashes.into_iter().zip(counts).collect::<Vec<_>>()
        );
        assert_eq!(poll.reactions.len(), 1);
        assert_eq!(poll.reactions[0].code, "😡");
        assert_eq!(poll.reactions[0].count, 61);

        let post = &messages[1];
        assert_eq!(post.server_id, 778);
        assert_eq!(post.forwards_count, Some(12));
        assert!(post.votes.is_empty(), "a non-poll message has no tallies");
        assert_eq!(post.reactions.len(), 1);
    }

    /// A counter the server left out stays absent rather than reading as zero,
    /// and a zero it did send is kept.
    #[tokio::test]
    async fn a_live_update_keeps_an_absent_forward_count_apart_from_zero() {
        let messages = live_update_messages(live_updates(vec![
            live_message(1, vec![]),
            live_message(2, vec![counter("forwards_count", 0)]),
        ]))
        .await;

        assert_eq!(messages[0].forwards_count, None);
        assert!(messages[0].votes.is_empty());
        assert!(messages[0].reactions.is_empty());
        assert_eq!(messages[1].forwards_count, Some(0));
    }

    #[test]
    fn modify_action_decision_matrix() {
        use wacore_binary::Jid;

        fn routing(
            participants: &[&str],
            mode: AddressingMode,
            maps: &[(&str, &str)],
        ) -> GroupRoutingInfo {
            let mappings = maps
                .iter()
                .map(|(lid, pn)| (lid.parse::<Jid>().unwrap().user, pn.parse::<Jid>().unwrap()))
                .collect();
            GroupRoutingInfo::with_lid_to_pn_map(
                participants.iter().map(|p| p.parse().unwrap()).collect(),
                mode,
                mappings,
            )
        }
        fn label(
            info: &GroupRoutingInfo,
            old: &str,
            author_pn: Option<&str>,
            newcomer: &str,
            phone: Option<&str>,
            lid_flag: bool,
        ) -> String {
            let old_jid: Jid = old.parse().unwrap();
            let author_pn_jid: Option<Jid> = author_pn.map(|p| p.parse().unwrap());
            let participant = GroupParticipantInfo::builder()
                .jid(newcomer.parse().unwrap())
                .maybe_phone_number(phone.map(|p| p.parse::<Jid>().unwrap()))
                .build();
            match modify_action(
                info,
                &old_jid,
                &participant,
                lid_flag,
                author_pn_jid.as_ref(),
            ) {
                None => "fallback".to_string(),
                Some(ModifyAction::Preserve) => "preserve".to_string(),
                Some(ModifyAction::Backfill { phone }) => {
                    format!("backfill:{}", phone.user.as_str())
                }
                Some(ModifyAction::Replace { phone }) => format!(
                    "replace:{}",
                    phone.map_or_else(|| "none".to_string(), |p| p.user.as_str().to_string())
                ),
            }
        }

        use AddressingMode::{Lid, Pn};
        const OLD: &str = "12025550109@s.whatsapp.net";
        const NEW: &str = "12025550110@s.whatsapp.net";
        const OTHER: &str = "12025550101@s.whatsapp.net";
        const THIRD: &str = "12025550102@s.whatsapp.net";
        const LID_A: &str = "100000000000001@lid";
        const LID_B: &str = "100000000000002@lid";
        const LID_O: &str = "100000000000003@lid";
        const PN0: &str = "12025550120@s.whatsapp.net";
        const PN1: &str = "12025550121@s.whatsapp.net";
        const PN2: &str = "12025550122@s.whatsapp.net";
        const PN3: &str = "12025550123@s.whatsapp.net";

        let pn = |roster: &[&str]| routing(roster, Pn, &[]);
        assert_eq!(
            label(&pn(&[OLD, OTHER]), OLD, None, NEW, None, false),
            "replace:none"
        );
        assert_eq!(
            label(&pn(&[OTHER, NEW]), OLD, None, NEW, None, false),
            "preserve"
        );
        assert_eq!(
            label(&pn(&[OTHER, THIRD]), OLD, None, NEW, None, false),
            "fallback"
        );
        assert_eq!(
            label(&pn(&[OLD, NEW, OTHER]), OLD, None, NEW, None, false),
            "replace:none"
        );
        assert_eq!(
            label(&pn(&[OLD, OTHER]), OLD, None, OLD, None, false),
            "preserve"
        );
        assert_eq!(
            label(&pn(&[OLD, OTHER]), OLD, None, NEW, None, true),
            "fallback"
        );
        assert_eq!(
            label(&pn(&[OLD, OTHER]), OLD, None, LID_B, None, false),
            "fallback"
        );
        assert_eq!(
            label(
                &pn(&[OLD, OTHER]),
                OLD,
                None,
                "12025550110:3@s.whatsapp.net",
                None,
                false
            ),
            "fallback"
        );
        let foreign = routing(
            &["100000000000001@s.whatsapp.net", LID_O],
            Lid,
            &[(LID_O, OTHER)],
        );
        assert_eq!(
            label(&foreign, LID_A, Some(PN0), LID_B, Some(PN1), true),
            "fallback"
        );
        let foreign_new = routing(
            &[LID_A, "100000000000002@s.whatsapp.net"],
            Lid,
            &[(LID_A, PN0)],
        );
        assert_eq!(
            label(&foreign_new, LID_A, Some(PN0), LID_B, Some(PN1), true),
            "fallback"
        );
        let foreign_old = routing(
            &["100000000000001@s.whatsapp.net", LID_B],
            Lid,
            &[(LID_B, PN2)],
        );
        assert_eq!(
            label(&foreign_old, LID_A, Some(PN0), LID_B, Some(PN1), true),
            "fallback"
        );
        let device_old = routing(&["100000000000001:3@lid", LID_O], Lid, &[(LID_O, OTHER)]);
        assert_eq!(
            label(&device_old, LID_A, Some(PN0), LID_B, Some(PN1), true),
            "fallback"
        );

        let lid = |roster: &[&str], maps: &[(&str, &str)]| routing(roster, Lid, maps);
        assert_eq!(
            label(
                &lid(&[LID_A, LID_O], &[(LID_A, PN0), (LID_O, OTHER)]),
                LID_A,
                Some(PN0),
                LID_B,
                Some(PN1),
                true
            ),
            format!("replace:{}", PN1.split('@').next().unwrap())
        );
        assert_eq!(
            label(
                &lid(&[LID_B, LID_O], &[(LID_B, PN2), (LID_O, OTHER)]),
                LID_A,
                Some(PN0),
                LID_B,
                Some(PN1),
                true
            ),
            "preserve"
        );
        assert_eq!(
            label(
                &lid(&[LID_B, LID_O], &[(LID_O, OTHER)]),
                LID_A,
                Some(PN0),
                LID_B,
                Some(PN1),
                true
            ),
            format!("backfill:{}", PN1.split('@').next().unwrap())
        );
        assert_eq!(
            label(
                &lid(&[LID_A, LID_O], &[(LID_A, PN0), (LID_O, PN1)]),
                LID_A,
                Some(PN0),
                LID_B,
                Some(PN1),
                true
            ),
            "fallback"
        );
        assert_eq!(
            label(
                &lid(&[LID_A, LID_O], &[(LID_A, PN0), (LID_O, OTHER)]),
                LID_A,
                Some(PN0),
                LID_B,
                Some(LID_B),
                true
            ),
            "fallback"
        );
        assert_eq!(
            label(
                &lid(
                    &[LID_A, LID_B, LID_O],
                    &[(LID_A, PN0), (LID_B, PN2), (LID_O, OTHER)]
                ),
                LID_A,
                Some(PN0),
                LID_B,
                Some(PN1),
                true
            ),
            "fallback"
        );
        assert_eq!(
            label(
                &lid(
                    &[LID_A, LID_O],
                    &[(LID_A, PN0), (LID_O, "100000000000001@s.whatsapp.net")]
                ),
                LID_A,
                Some(PN0),
                LID_B,
                Some(PN1),
                true
            ),
            "fallback"
        );
        assert_eq!(
            label(
                &lid(&[LID_A, LID_O], &[(LID_A, PN1), (LID_O, OTHER)]),
                LID_A,
                Some(PN1),
                LID_A,
                Some(PN2),
                true
            ),
            format!("backfill:{}", PN2.split('@').next().unwrap())
        );
        assert_eq!(
            label(
                &lid(&[LID_A, LID_O], &[(LID_A, PN2), (LID_O, OTHER)]),
                LID_A,
                Some(PN1),
                LID_A,
                Some(PN2),
                true
            ),
            "preserve"
        );
        assert_eq!(
            label(
                &lid(&[LID_A, LID_O], &[(LID_A, PN3), (LID_O, OTHER)]),
                LID_A,
                Some(PN1),
                LID_A,
                Some(PN2),
                true
            ),
            "fallback"
        );
        assert_eq!(
            label(
                &lid(&[LID_A, LID_O], &[(LID_A, PN1), (LID_O, OTHER)]),
                LID_A,
                None,
                LID_A,
                Some(PN2),
                true
            ),
            "fallback"
        );
        assert_eq!(
            label(
                &lid(&[LID_A, LID_O], &[(LID_A, PN1), (LID_O, OTHER)]),
                LID_A,
                Some(PN1),
                LID_A,
                None,
                true
            ),
            "fallback"
        );
        assert_eq!(
            label(
                &lid(&[LID_A, LID_O], &[(LID_O, OTHER)]),
                LID_A,
                Some(PN1),
                LID_A,
                Some(PN2),
                true
            ),
            "fallback"
        );
    }
}
