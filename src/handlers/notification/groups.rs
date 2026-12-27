use crate::client::{Client, global_iq_outcome};
use crate::features::{
    GroupMetadataGuard, GroupMetadataStoreError, PatchableSnapshot, publish_failure_reason,
    sender_key_failure_reason,
};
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
use wacore_binary::{JidExt, NodeRef, OwnedNodeRef};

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
    addressing_mode: AddressingMode,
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
    if !(info.addressing_mode == addressing_mode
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
/// collection nodes synchronously and spawns the async sync task. The
/// dispatcher's generation and shutdown signal move into the task with it,
/// so work parked behind a holder still ends when this connection does.
pub(crate) fn handle_server_sync_notification(
    client: &Arc<Client>,
    nr: &NodeRef<'_>,
    generation: u64,
    shutdown: &wacore::runtime::ShutdownSignal,
) {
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
        let shutdown = shutdown.clone();
        // A notification can own a collection the post-login sync skips.
        // Include it in the benchmark drain even before its first poll.
        #[cfg(feature = "bench-harness")]
        let startup = client.bench_startup.begin_background();
        client
            .runtime
            .spawn(Box::pin(async move {
                #[cfg(feature = "bench-harness")]
                let _startup = startup;
                let scope = crate::client::NotificationScope::new(generation, &shutdown);
                if !scope.is_current(&client_clone) {
                    log::debug!(target: "Client/AppState", "server_sync task cancelled: connection retired or shutting down");
                    return;
                }

                let backend = client_clone.persistence_manager.backend();
                // Coalesce before any version read. A notification may repeat
                // a collection child, and the recheck after a skip owes the
                // newest announcement, not one read or sync per mention.
                let mut announced: Vec<(WAPatchName, u64)> = Vec::new();
                for (name, server_version) in collections {
                    match announced.iter_mut().find(|(known, _)| *known == name) {
                        Some((_, known_version)) => {
                            *known_version = (*known_version).max(server_version);
                        }
                        None => announced.push((name, server_version)),
                    }
                }

                let mut to_sync: Vec<(WAPatchName, u64)> = Vec::new();
                for (name, server_version) in announced {
                    if server_version > 0 {
                        // Reads race the shutdown signal through the scope.
                        // Nothing already started is cancelled here, since a
                        // version read has no effect to finish.
                        let Some(read) = scope
                            .run(&client_clone, backend.get_version(name.as_str()))
                            .await
                        else {
                            return;
                        };
                        match read {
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
                    to_sync.push((name, server_version));
                }

                if !to_sync.is_empty() {
                    if client_clone.is_shutting_down() || !scope.is_current(&client_clone) {
                        log::debug!(target: "Client/AppState", "Skipping server_sync: connection retired or shutting down");
                        return;
                    }
                    // Reuse the generation captured at entry, not a fresh
                    // load, so the scope and every claim below it agree on
                    // the connection this notification belongs to.
                    let sync_scope = crate::client::SyncScope {
                        generation,
                        deadline: None,
                    };
                    let sync_fut: BoxFuture<'static, ()> = Box::pin(
                        run_server_sync_collections(client_clone, to_sync, sync_scope, shutdown),
                    );
                    sync_fut.await;
                }
            }))
            .detach();
    }
}

/// What one recheck attempt decided for a collection, read from the borrowed
/// outcome before the report consumes it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RecheckDecision {
    Skipped,
    Retryable,
    Settled,
}

/// Buckets decide: skipped stays owed here, retryable transfers to the
/// scheduler, anything else settles at its snapshot. At most five
/// collections exist, so the linear membership scans stay trivial.
fn recheck_decisions(
    owed: &[WAPatchName],
    outcome: &crate::client::BatchedSyncOutcome,
) -> Vec<(WAPatchName, RecheckDecision)> {
    owed.iter()
        .map(|name| {
            let decision = if outcome.skipped.contains(name) {
                RecheckDecision::Skipped
            } else if outcome.retryable.contains(name) {
                RecheckDecision::Retryable
            } else {
                RecheckDecision::Settled
            };
            (*name, decision)
        })
        .collect()
}

/// Runner ownership for claimed recheck marks.
///
/// Dropping the guard releases every mark still owned, which covers the
/// runner task being cancelled at any await. Marks leave the guard as they
/// finish, so dropping a completed runner releases nothing. The registry
/// check on abandon keeps a newer generation's mark untouched.
struct ServerSyncRecheckGuard {
    registry: Arc<crate::client::SyncInFlight>,
    generation: u64,
    owned: Vec<(WAPatchName, u64)>,
}

impl ServerSyncRecheckGuard {
    fn new(
        registry: Arc<crate::client::SyncInFlight>,
        generation: u64,
        owned: Vec<(WAPatchName, u64)>,
    ) -> Self {
        Self {
            registry,
            generation,
            owned,
        }
    }

    fn is_empty(&self) -> bool {
        self.owned.is_empty()
    }
}

impl Drop for ServerSyncRecheckGuard {
    fn drop(&mut self) {
        for (name, _) in &self.owned {
            self.registry
                .abandon_server_sync_recheck(*name, self.generation);
        }
    }
}

/// How a report may register. A current scope reports normally. A retired
/// generation or a fired connection signal alone is not terminal: owed
/// work registers quietly under the live generation, with no failure
/// event for the retired socket's outcome. A terminal client registers
/// nothing, and the caller abandons its marks instead of discharging them.
enum ReportRoute {
    Current(crate::client::SyncScope),
    Quiet(crate::client::SyncScope),
}

fn server_sync_report_route(
    client: &Client,
    scope: crate::client::NotificationScope<'_>,
    sync_scope: crate::client::SyncScope,
) -> Option<ReportRoute> {
    if client.is_terminal() {
        return None;
    }
    if scope.is_current(client) {
        return Some(ReportRoute::Current(sync_scope));
    }
    let live_generation = client
        .connection_generation
        .load(std::sync::atomic::Ordering::Acquire);
    Some(ReportRoute::Quiet(crate::client::SyncScope {
        generation: live_generation,
        deadline: sync_scope.deadline,
    }))
}

/// The heavy half of the `server_sync` task, kept out of the spawned future's
/// layout on purpose. Awaiting the batched sync inline unified its
/// ~8 KiB state machine into the task every notification allocates, so the
/// dispatch site awaits this through a boxed `dyn Future`: the no-op path
/// that only checks versions pays nothing, and the box is allocated solely
/// when a sync actually runs.
async fn run_server_sync_collections(
    client: Arc<Client>,
    announced: Vec<(WAPatchName, u64)>,
    sync_scope: crate::client::SyncScope,
    shutdown: wacore::runtime::ShutdownSignal,
) {
    // A collection handed here was behind its announced version when the
    // notification task checked. Standing down behind an equivalent sync
    // discharges the announcement only if that sync was issued after the
    // announcement, which this task cannot know, so a skipped collection is
    // rechecked once its holder releases. Duplicate announcements share one
    // registered runner through the marks in `SyncInFlight`, so N tasks
    // behind one holder produce at most one recheck per owed version. The
    // version gate below keeps that recheck free when the holder did reach
    // the announced version.
    let generation = sync_scope.generation();
    let scope = crate::client::NotificationScope::new(generation, &shutdown);
    if !scope.is_current(&client) {
        return;
    }
    let requested: Vec<WAPatchName> = announced.iter().map(|(name, _)| *name).collect();
    let (outcome, error) = client
        .sync_collections_batched_attempt(requested, sync_scope)
        .await;
    // Borrow the outcome for the names only. The full outcome moves into the
    // report below, and cloning it on every notification would allocate its
    // buckets even when nothing was skipped. An unclassified failure hands
    // every name to the scheduler, so claiming skipped names too would
    // fetch them twice.
    let unclassified = error
        .as_ref()
        .is_some_and(|error| global_iq_outcome(error).is_none());
    let skipped: Vec<WAPatchName> = if unclassified {
        Vec::new()
    } else {
        outcome.skipped.clone()
    };

    // Claim before reporting, because a handler the report wakes runs
    // synchronously and a duplicate announcement landing behind it must
    // already see the runner. A task that loses the claim exits with its
    // version raised into the runner's mark. The claim revalidates the live
    // generation inside the registry lock, covering a task that only gets
    // here after `sync_collections_batched` returns on a retired scope.
    let mut owned: Vec<(WAPatchName, u64)> = Vec::new();
    for name in &skipped {
        let version = announced
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, version)| *version)
            .unwrap_or(0);
        if let Some(effective) = client.app_state_syncing.claim_server_sync_recheck(
            *name,
            version,
            generation,
            &client.connection_generation,
        ) {
            owned.push((*name, effective));
        }
    }
    let mut guard =
        ServerSyncRecheckGuard::new(client.app_state_syncing.clone(), generation, owned);

    // The report reads the requested names only on the error arm, so the
    // common path rebuilds nothing for it. They are collected from the
    // announcements only when a failure actually needs them.
    let report_requested: Vec<WAPatchName> = if error.is_some() {
        announced.iter().map(|(name, _)| *name).collect()
    } else {
        Vec::new()
    };
    match server_sync_report_route(&client, scope, sync_scope) {
        Some(ReportRoute::Current(report_scope)) => {
            client.report_background_attempt(
                "app state sync from server_sync",
                report_scope,
                crate::client::SyncSettles::JustTheCollections,
                &report_requested,
                (outcome, error),
            );
        }
        Some(ReportRoute::Quiet(report_scope)) => {
            // The skipped names behind the retired scope are still owed,
            // and the quiet retain hands them to the scheduler beside the
            // retryable ones. Discharge their marks only once that
            // handoff registered, so the runner cannot fetch the same
            // work a second time and a failed registration keeps the
            // marks for the next announcement.
            if client.retain_background_retry_quiet(
                report_scope,
                crate::client::SyncSettles::JustTheCollections,
                &report_requested,
                &outcome,
                error.as_ref(),
            ) {
                for (name, _) in std::mem::take(&mut guard.owned) {
                    client
                        .app_state_syncing
                        .finish_server_sync_recheck(name, generation, u64::MAX);
                }
            }
        }
        None => {}
    }

    loop {
        if guard.is_empty() {
            return;
        }
        if client.is_shutting_down()
            || !scope.is_current(&client)
            || client.admits(sync_scope).is_err()
        {
            return;
        }
        let Some(released_any) = scope
            .run(
                &client,
                wait_for_any_sync_release(&client, &guard.owned, sync_scope),
            )
            .await
        else {
            return;
        };
        if !released_any {
            return;
        }

        // Only collections whose holder actually released enter the version
        // gate. A sibling still held stays owned for a later round instead
        // of delaying the ready ones behind it.
        let ready: Vec<WAPatchName> = guard
            .owned
            .iter()
            .map(|(name, _)| *name)
            .filter(|name| !client.app_state_syncing.is_held(*name))
            .collect();
        if ready.is_empty() {
            continue;
        }

        let backend = client.persistence_manager.backend();
        let mut owed_names: Vec<WAPatchName> = Vec::new();
        for name in ready {
            if client.is_shutting_down()
                || !scope.is_current(&client)
                || client.admits(sync_scope).is_err()
            {
                return;
            }
            let snapshot = owned_version(&guard.owned, name).max(
                client
                    .app_state_syncing
                    .server_sync_recheck_version(name, generation)
                    .unwrap_or(0),
            );
            set_owned_version(&mut guard.owned, name, snapshot);
            // An announced version of 0 carries no version claim. The holder
            // fetched to the server head, so there is nothing to re-ask.
            let mut discharged = snapshot == 0;
            if snapshot > 0 {
                let Some(read) = scope.run(&client, backend.get_version(name.as_str())).await
                else {
                    return;
                };
                match read {
                    Ok(Some(state)) if state.version >= snapshot => {
                        discharged = true;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        warn!(
                            target: "Client/AppState",
                            "Failed to get local version for {name:?} after release: {e}, syncing anyway",
                        );
                    }
                }
            }
            if discharged {
                match client
                    .app_state_syncing
                    .finish_server_sync_recheck(name, generation, snapshot)
                {
                    Some(leftover) => set_owned_version(&mut guard.owned, name, leftover),
                    None => remove_owned(&mut guard.owned, name),
                }
            } else {
                owed_names.push(name);
            }
        }
        if owed_names.is_empty() {
            continue;
        }
        if client.is_shutting_down()
            || !scope.is_current(&client)
            || client.admits(sync_scope).is_err()
        {
            return;
        }

        // The owed names move into the sync, so keep a stack copy for the
        // borrowed-outcome decisions and the error report. Distinct owed
        // collections are few enough for the buffer, with a heap spill
        // only if that ever stops holding.
        let owed_count = owed_names.len();
        let mut owed_buf = [WAPatchName::Unknown; 8];
        let mut owed_spill: Vec<WAPatchName> = Vec::new();
        if owed_count <= owed_buf.len() {
            owed_buf[..owed_count].copy_from_slice(&owed_names);
        } else {
            owed_spill.clone_from(&owed_names);
        }
        let owed_saved: &[WAPatchName] = if owed_spill.is_empty() {
            &owed_buf[..owed_count]
        } else {
            &owed_spill
        };

        let (outcome, error) = client
            .sync_collections_batched_attempt(owed_names, sync_scope)
            .await;
        // Decide from the borrowed outcome before the report consumes it.
        // Only the disposition of the owed names is kept, one small entry
        // per name, instead of cloning the whole outcome. A classified
        // global outcome decides by bucket like a clean one. Only an
        // unclassified failure falls back to handing every name over.
        let unclassified = error
            .as_ref()
            .is_some_and(|error| global_iq_outcome(error).is_none());
        let decisions: Vec<(WAPatchName, RecheckDecision)> = if unclassified {
            Vec::new()
        } else {
            recheck_decisions(owed_saved, &outcome)
        };
        let (registered, quiet) = match server_sync_report_route(&client, scope, sync_scope) {
            Some(ReportRoute::Current(report_scope)) => (
                client.report_background_attempt(
                    "app state sync from server_sync",
                    report_scope,
                    crate::client::SyncSettles::JustTheCollections,
                    if unclassified { owed_saved } else { &[] },
                    (outcome, error),
                ),
                false,
            ),
            Some(ReportRoute::Quiet(report_scope)) => (
                client.retain_background_retry_quiet(
                    report_scope,
                    crate::client::SyncSettles::JustTheCollections,
                    owed_saved,
                    &outcome,
                    error.as_ref(),
                ),
                true,
            ),
            None => (false, false),
        };

        if unclassified {
            if !registered {
                return;
            }
            // Unclassified only: the report handed every name to the retry
            // scheduler. The mark goes with it so the runner cannot
            // duplicate the scheduler's attempt.
            for name in owed_saved {
                client
                    .app_state_syncing
                    .finish_server_sync_recheck(*name, generation, u64::MAX);
                remove_owned(&mut guard.owned, *name);
            }
        } else {
            for (name, decision) in decisions {
                match decision {
                    RecheckDecision::Skipped => {
                        // Live, the equivalent sync still covers the name
                        // and the runner rechecks after it releases.
                        // Quiet, the retain already handed the skipped
                        // name to the scheduler, so discharge the mark
                        // after that handoff instead of fetching it twice.
                        if quiet {
                            if !registered {
                                return;
                            }
                            client.app_state_syncing.finish_server_sync_recheck(
                                name,
                                generation,
                                u64::MAX,
                            );
                            remove_owned(&mut guard.owned, name);
                        }
                    }
                    RecheckDecision::Retryable => {
                        if !registered {
                            return;
                        }
                        client.app_state_syncing.finish_server_sync_recheck(
                            name,
                            generation,
                            u64::MAX,
                        );
                        remove_owned(&mut guard.owned, name);
                    }
                    RecheckDecision::Settled => {
                        let snapshot = owned_version(&guard.owned, name);
                        match client
                            .app_state_syncing
                            .finish_server_sync_recheck(name, generation, snapshot)
                        {
                            Some(leftover) => set_owned_version(&mut guard.owned, name, leftover),
                            None => remove_owned(&mut guard.owned, name),
                        }
                    }
                }
            }
        }
    }
}

fn owned_version(owned: &[(WAPatchName, u64)], name: WAPatchName) -> u64 {
    owned
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, version)| *version)
        .unwrap_or(0)
}

fn set_owned_version(owned: &mut [(WAPatchName, u64)], name: WAPatchName, version: u64) {
    if let Some((_, known)) = owned.iter_mut().find(|(known, _)| *known == name) {
        *known = version;
    }
}

fn remove_owned(owned: &mut Vec<(WAPatchName, u64)>, name: WAPatchName) {
    owned.retain(|(known, _)| *known != name);
}

/// Park until any of `owned` carries no sync reservation, staying inside
/// `scope`.
///
/// The listener registers before the held check, the same order
/// `SyncInFlight::begin` uses, so a release landing between the two cannot
/// be missed. The scope is rechecked on both sides of that registration, so
/// a generation change cannot leave the waiter parked on a holder claimed
/// by the next connection. It wakes on the registry clear that accompanies
/// the change and stops at the top of the next pass.
async fn wait_for_any_sync_release(
    client: &Client,
    owned: &[(WAPatchName, u64)],
    scope: crate::client::SyncScope,
) -> bool {
    loop {
        if client.is_shutting_down() || client.admits(scope).is_err() {
            return false;
        }
        let released = client.app_state_syncing.released.listen();
        if client.is_shutting_down() || client.admits(scope).is_err() {
            return false;
        }
        if owned
            .iter()
            .any(|(name, _)| !client.app_state_syncing.is_held(*name))
        {
            return true;
        }
        released.await;
    }
}

/// Take the group-metadata lane and load the patchable snapshot for a
/// participant action. `None` means the scope retired or the load failed;
/// the caller withholds the ACK either way. Add, Promote and Remove
/// journal the mutation inside the lane acquisition, before the load, so
/// a running bulk refresh cannot publish over it. Promote records because
/// `add_participants` can rewrite routing aliases and a mode-conflicting
/// snapshot can be dropped, even though membership itself is unchanged.
async fn lock_and_load_patchable<'a>(
    client: &'a Arc<Client>,
    scope: crate::client::NotificationScope<'a>,
    group_jid: &'a wacore_binary::Jid,
    explicit_mode: Option<AddressingMode>,
    participants: &[GroupParticipantInfo],
    owe_rotation: bool,
    record_membership: bool,
) -> Option<(GroupMetadataGuard<'a>, PatchableSnapshot)> {
    let metadata = scope
        .run(
            client,
            client.lock_group_membership_change(group_jid, Some(scope), record_membership),
        )
        .await?;
    let snapshot = match metadata
        .patchable_snapshot_scoped(scope, explicit_mode, participants, owe_rotation)
        .await
    {
        Ok(snapshot) => snapshot,
        Err(GroupMetadataStoreError::StaleScope) => {
            debug!(target: "Client/Group", "Group notification scope retired for {}; ACK withheld", group_jid.observe());
            return None;
        }
        Err(err) => {
            warn!(target: "Client/Group", "Failed to load patchable group metadata for {}: {}; ACK withheld", group_jid.observe(), publish_failure_reason(&err));
            return None;
        }
    };
    Some((metadata, snapshot))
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
        handle_groups_dirty(client, DirtyGroups::Roster(groups));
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

    // Only recognized wire values assert a mode. An unknown or omitted
    // attribute asserts nothing, leaving participant evidence to decide.
    let explicit_addressing_mode = node.get().get_attr("addressing_mode").and_then(|value| {
        let raw = &*value.as_str();
        if raw == AddressingMode::Lid.as_str() {
            Some(AddressingMode::Lid)
        } else if raw == AddressingMode::Pn.as_str() {
            Some(AddressingMode::Pn)
        } else {
            None
        }
    });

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
                let is_add = matches!(action, GroupNotificationAction::Add { .. });
                let Some((metadata, snapshot)) = lock_and_load_patchable(
                    client,
                    scope,
                    &notification.group_jid,
                    explicit_addressing_mode,
                    participants,
                    false,
                    true,
                )
                .await
                else {
                    return false;
                };

                match snapshot {
                    PatchableSnapshot::Patchable(mut loaded) => {
                        loaded.info_mut().add_participants(
                            participants
                                .iter()
                                .map(|p| (&p.jid, p.phone_number.as_ref())),
                        );
                        let write = metadata.publish_patch_scoped(loaded, Some(scope)).await;
                        if let Err(err) = write {
                            warn!(target: "Client/Group", "Failed to persist group metadata on {} for {}: {}; ACK withheld", action.tag_name(), notification.group_jid.observe(), publish_failure_reason(&err));
                            return false;
                        }
                        debug!(
                            target: "Client/Group",
                            "Patched group metadata for {}: {} {} participants",
                            notification.group_jid.observe(),
                            if is_add { "added" } else { "promoted" },
                            participants.len()
                        );
                    }
                    PatchableSnapshot::Absent | PatchableSnapshot::Invalidated => {
                        if is_add {
                            debug!(
                                target: "Client/Group",
                                "No patchable group metadata for {}: skipping in-place patch (add)",
                                notification.group_jid.observe()
                            );
                        }
                    }
                    PatchableSnapshot::RecoveryFailed { .. }
                    | PatchableSnapshot::RecoveryRequired { .. } => {
                        debug!(target: "Client/Group", "Stale group metadata delete failed for {}; ACK withheld", notification.group_jid.observe());
                        return false;
                    }
                }
            }
            GroupNotificationAction::Remove { participants, .. } => {
                let users: Vec<&str> = participants.iter().map(|p| p.jid.user.as_str()).collect();
                let Some((metadata, snapshot)) = lock_and_load_patchable(
                    client,
                    scope,
                    &notification.group_jid,
                    explicit_addressing_mode,
                    participants,
                    true,
                    true,
                )
                .await
                else {
                    return false;
                };
                // A recovery delete that started finishes under the lane. Retire
                // the key before the scope recheck, because the redelivery will
                // see only an absent snapshot and lose the recovery context.
                // The departed row may live in the other namespace, where the
                // conditional user-string match would miss it.
                let recovery_token = match &snapshot {
                    PatchableSnapshot::RecoveryRequired { token }
                    | PatchableSnapshot::RecoveryFailed { token } => *token,
                    _ => None,
                };
                if matches!(
                    snapshot,
                    PatchableSnapshot::Invalidated
                        | PatchableSnapshot::RecoveryFailed { .. }
                        | PatchableSnapshot::RecoveryRequired { .. }
                ) && let Err(error) = metadata
                    .force_retire_sender_key_on_remove_with_token(recovery_token)
                    .await
                {
                    warn!(target: "Client/Group", "Sender-key retirement failed for {}: {}; ACK withheld", notification.group_jid.observe(), sender_key_failure_reason(&error));
                    return false;
                }
                if matches!(snapshot, PatchableSnapshot::RecoveryRequired { .. }) {
                    match metadata.confirm_recovery_delete(scope).await {
                        Ok(()) => {}
                        Err(GroupMetadataStoreError::StaleScope) => {
                            debug!(target: "Client/Group", "Group notification scope retired for {}; ACK withheld", notification.group_jid.observe());
                            return false;
                        }
                        Err(_) => {
                            debug!(target: "Client/Group", "Stale group metadata delete failed for {}; ACK withheld", notification.group_jid.observe());
                            return false;
                        }
                    }
                }
                if !scope.is_current(client) {
                    return false;
                }
                let mut publish_err = None;
                match snapshot {
                    PatchableSnapshot::Patchable(mut loaded) => {
                        loaded.info_mut().remove_participants(&users);
                        let write = metadata.publish_patch_scoped(loaded, Some(scope)).await;
                        if let Err(err) = write {
                            warn!(target: "Client/Group", "Failed to persist group metadata on remove for {}: {}; ACK withheld", notification.group_jid.observe(), publish_failure_reason(&err));
                            publish_err = Some(err);
                        }
                        debug!(
                            target: "Client/Group",
                            "Patched group metadata for {}: removed {} participants",
                            notification.group_jid.observe(), participants.len()
                        );
                        if let Err(error) = metadata
                            .rotate_sender_key_on_remove(&users, participants)
                            .await
                        {
                            warn!(target: "Client/Group", "Sender-key retirement failed for {}: {}; ACK withheld", notification.group_jid.observe(), sender_key_failure_reason(&error));
                            return false;
                        }
                    }
                    PatchableSnapshot::Absent => {
                        debug!(
                            target: "Client/Group",
                            "No patchable group metadata for {}: skipping in-place patch (remove)",
                            notification.group_jid.observe()
                        );
                        if let Err(error) = metadata
                            .rotate_sender_key_on_remove(&users, participants)
                            .await
                        {
                            warn!(target: "Client/Group", "Sender-key retirement failed for {}: {}; ACK withheld", notification.group_jid.observe(), sender_key_failure_reason(&error));
                            return false;
                        }
                    }
                    PatchableSnapshot::Invalidated | PatchableSnapshot::RecoveryRequired { .. } => {
                        debug!(
                            target: "Client/Group",
                            "No patchable group metadata for {}: skipping in-place patch (remove)",
                            notification.group_jid.observe()
                        );
                    }
                    PatchableSnapshot::RecoveryFailed { .. } => {
                        debug!(target: "Client/Group", "Group metadata recovery failed for {}; ACK withheld", notification.group_jid.observe());
                        return false;
                    }
                }
                if publish_err.is_some() {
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
                if !metadata.note_membership_mutation(Some(scope)) {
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
                    match scope.run(client, metadata.warm_for_patch()).await {
                        None => return false,
                        Some(Err(error)) => publish_err = Some(error),
                        Some(Ok(None)) => {}
                        Some(Ok(Some(info))) => {
                            if !scope.is_current(client) {
                                return false;
                            }
                            if let Some(action) = modify_action(
                                &info,
                                old,
                                new_participant,
                                notification.addressing_mode,
                                notification.participant_pn.as_ref(),
                            ) {
                                let (patched_info, evict) = match action {
                                    ModifyAction::Preserve => (info, false),
                                    ModifyAction::Replace { phone } => {
                                        let mut info = Arc::unwrap_or_clone(info);
                                        info.refresh_publication_token();
                                        info.remove_participants(&[old.user.as_str()]);
                                        info.add_participants(std::iter::once((
                                            &new_participant.jid,
                                            phone,
                                        )));
                                        (Arc::new(info), true)
                                    }
                                    ModifyAction::Backfill { phone } => {
                                        let mut info = Arc::unwrap_or_clone(info);
                                        info.refresh_publication_token();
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
                if !patched && publish_err.is_none() {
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
                        .addressing_mode(notification.addressing_mode)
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

/// Finishes one notice's registration when the detached drain ends for any
/// reason, completion or cancellation alike. Finishing is idempotent and
/// removes only this notice's sequence, so a dropped later notice cannot
/// erase an earlier notice's outstanding drain or its refresh proofs.
struct GroupsDirtyDrainGuard {
    registry: Arc<crate::features::GroupMetadataRegistry>,
    seq: u64,
}

impl Drop for GroupsDirtyDrainGuard {
    fn drop(&mut self) {
        self.registry.finish_groups_dirty(self.seq);
    }
}

enum DirtyGroups {
    Roster(Vec<wacore_binary::Jid>),
    RestrictedChat(wacore_binary::Jid),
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
/// resolved.
///
/// The notice sequence recorded in `handle_groups_dirty` closes the other
/// half of the race: a routing query that began after the notice and
/// published a full server answer before this group's drain turn keeps its
/// snapshot, because the answer already accounts for the change the notice
/// announced. Every other case still invalidates. The stale-read window
/// above remains open by design: the ACK cannot wait for the drain.
///
/// Deliberately unguarded, unlike the dirty-bit resync in `handlers/ib.rs`.
/// That one sends an IQ whose result belongs to the connection that asked for
/// it, so it checks the connection generation and `is_shutting_down`. Dropping
/// a snapshot is idempotent and correct on any generation, and
/// `is_shutting_down` would be actively wrong: it is `expected_disconnect ||
/// !is_running`, true between connections as well as at the end of one, so the
/// work would throw itself away exactly when a reconnect is about to make the
/// stale metadata reachable again.
fn handle_groups_dirty(client: &Arc<Client>, dirty: DirtyGroups) {
    use futures::StreamExt;

    // Each group's work sits behind its own per-JID lane, so entries never
    // contend with one another; this bounds how many storage round trips — and,
    // for a custom cache store, remote ones — are in flight at once. Draining
    // serially would make a group's stale window the sum of every entry ahead
    // of it, which with the parser's 10 000-group ceiling is a tail measured in
    // whole round-trip multiples rather than one.
    const GROUPS_DIRTY_INVALIDATE_CONCURRENCY: usize = 16;

    // Recorded here, synchronously, before the drain is spawned. A routing
    // query that begins after this point captures a sequence at or above
    // `notice_seq` and its full answer proves the snapshot against the
    // notice. The detached drain below only spares that one case.
    let notice_seq = client.note_groups_dirty();
    let (groups, restriction) = match dirty {
        DirtyGroups::Roster(groups) => (groups, None),
        DirtyGroups::RestrictedChat(group) => {
            let pending = client.begin_restriction_update(&group, notice_seq);
            (vec![group], Some(pending))
        }
    };
    let drain_guard = GroupsDirtyDrainGuard {
        registry: Arc::clone(&client.group_metadata_inflight),
        seq: notice_seq,
    };
    let drain_client = Arc::clone(client);
    client
        .runtime
        .spawn(Box::pin(async move {
            let _drain_guard = drain_guard;
            let _restriction = restriction;
            futures::stream::iter(groups)
                .map(|jid| {
                    let client = Arc::clone(&drain_client);
                    async move {
                        debug!(
                            target: "Client/Group",
                            "groups_dirty: invalidating cached metadata for {}",
                            jid.observe()
                        );
                        client
                            .lock_group_metadata(&jid)
                            .await
                            .invalidate_for_groups_dirty(notice_seq)
                            .await;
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
                            .option_hash(v.option_hash.into_bytes())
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

    // A replay can predate the cached settings. Suppress both copies before
    // dispatch, then let the next full group reply settle the current value.
    if op_name == "NotificationGroupLimitSharingPropertyUpdate"
        && let Some(group) = from.as_ref()
        && group.is_group()
        && !group.user.is_empty()
        && group.device == 0
        && payload
            .get("data")
            .and_then(|data| data.get("xwa2_notify_group_on_prop_change"))
            .and_then(|change| change.get("properties"))
            .and_then(|properties| properties.get("limit_sharing"))
            .and_then(|settings| settings.get("limit_companion_sharing_enabled"))
            .is_some_and(serde_json::Value::is_boolean)
    {
        handle_groups_dirty(client, DirtyGroups::RestrictedChat(group.clone()));
    }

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
    super::username::dispatch(
        client,
        &op_name,
        &payload,
        super::username::MexSource {
            from: &from,
            stanza_id: &stanza_id,
            offline: &offline,
        },
    );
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
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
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

    /// Dispatch through the handler the way the scoped router does, with the
    /// client's current generation and a live shutdown subscription.
    fn dispatch_server_sync(client: &Arc<Client>, node: &Node) {
        let node_ref = node.as_node_ref();
        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let shutdown = client.connection_shutdown_signal();
        handle_server_sync_notification(client, &node_ref, generation, &shutdown);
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
        dispatch_server_sync(&client, &node);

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
        crate::test_utils::authenticate_iq_test_client(&client);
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
        #[cfg(feature = "bench-harness")]
        tokio::time::timeout(Duration::from_secs(5), client.bench_startup.wait())
            .await
            .expect("client setup must finish before the notification");
        dispatch_server_sync(&client, &node);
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
            dispatch_server_sync(&client, &node);
        }

        // The checks above are two local store reads; a sync that ran by
        // mistake would have an IQ on the wire long before this elapses.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            transport.sent().is_empty(),
            "an up-to-date server_sync must not reach the wire"
        );
    }

    /// An empty-mutation patch at v2, carrying the MACs a v1 to v2 answer
    /// needs. The collection starts from an empty ltHash at v1, so applying it
    /// moves the persisted version to the announced v2 and nothing else.
    fn patch_answer_at_v2(
        request_id: &str,
        key_id: &[u8],
        keys: &wacore::appstate::keys::ExpandedAppStateKeys,
    ) -> Node {
        use wacore::appstate::hash::{HashState, generate_patch_mac};

        let state = HashState {
            version: 2,
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        let mut patch = waproto::whatsapp::SyncdPatch::default();
        patch.version = waproto::protobuf::MessageField::some({
            let mut version = waproto::whatsapp::SyncdVersion::default();
            version.version = Some(2);
            version
        });
        patch.snapshot_mac =
            Some(state.generate_snapshot_mac("regular", keys.snapshot_mac.as_bytes()));
        patch.key_id = waproto::protobuf::MessageField::some({
            let mut key = waproto::whatsapp::KeyId::default();
            key.id = Some(key_id.to_vec());
            key
        });
        patch.patch_mac = Some(generate_patch_mac(
            &patch,
            "regular",
            keys.patch_mac.as_bytes(),
            2,
        ));
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", request_id.to_owned())
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("sync")
                .children([NodeBuilder::new("collection")
                    .attr("name", "regular")
                    .attr("version", 2u64)
                    .children([NodeBuilder::new("patches")
                        .children([NodeBuilder::new("patch")
                            .bytes(waproto::codec::syncd_patch_to_vec(&patch))
                            .build()])
                        .build()])
                    .build()])
                .build()])
            .build()
    }

    /// Hold `regular` with one equivalent sync whose only IQ is already on the
    /// wire, announce `announced_version` through the real `server_sync`
    /// handler `notifications` times while that sync is still unanswered,
    /// wait until every notification task has stood down behind the holder,
    /// then answer the holder.
    ///
    /// The unanswered IQ is the ordering barrier. The holder asked from v1
    /// before the announcement existed, and a notification task can only
    /// have run its version check and its reservation attempt while the
    /// holder still stands, because the answer that releases it is sent
    /// afterwards. Claims register before the skipped report is dispatched,
    /// so the report count is also the registration barrier.
    struct HeldSync {
        client: Arc<Client>,
        transport: Arc<crate::transport::mock::CapturingMockTransport>,
        collector: Arc<crate::test_utils::TestEventCollector>,
        holder: tokio::task::JoinHandle<
            Result<crate::client::BatchedSyncOutcome, crate::client::AppStateSyncFailure>,
        >,
        holder_id: String,
        key_id: crate::AppStateKeyId,
        keys: wacore::appstate::keys::ExpandedAppStateKeys,
    }

    /// Seed `collections` at v1 on the supplied client and start one
    /// equivalent sync whose only IQ is already on the wire and unanswered.
    /// Dispatching the announcement is left to the caller so each scenario
    /// chooses its entry point.
    async fn start_held_sync_with(
        client: Arc<Client>,
        transport: Arc<crate::transport::mock::CapturingMockTransport>,
        collections: &[WAPatchName],
    ) -> HeldSync {
        use crate::test_utils::TestEventCollector;

        let backend = client.persistence_manager.backend();
        for name in collections {
            backend
                .set_version(
                    name.as_str(),
                    wacore::appstate::hash::HashState {
                        version: 1,
                        bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                        ..Default::default()
                    },
                )
                .await
                .expect("the test backend should accept a version");
        }
        let key_id = crate::AppStateKeyId::from_vec(b"server-sync-test-key".to_vec());
        let master = [0x42u8; 32];
        let keys = wacore::appstate::keys::expand_app_state_keys(&master);
        backend
            .set_sync_key(
                &key_id,
                wacore::store::traits::AppStateSyncKey {
                    key_data: crate::AppStateKeyData::from_vec(master.to_vec()),
                    ..Default::default()
                },
            )
            .await
            .expect("the test backend should accept a sync key");

        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();

        let holder_client = client.clone();
        let requested = collections.to_vec();
        let holder = tokio::spawn(async move {
            let scope = holder_client.sync_scope(None);
            holder_client
                .sync_collections_batched(requested, scope)
                .await
        });
        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let sent = sent.get().to_owned();
        let holder_id = sent
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();

        HeldSync {
            client,
            transport,
            collector,
            holder,
            holder_id,
            key_id,
            keys,
        }
    }

    async fn start_held_sync() -> HeldSync {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        // The retry scheduler waits for a reachable session before its first
        // attempt, which the plain IQ fixture does not model.
        crate::test_utils::authenticate_iq_test_client(&client);
        start_held_sync_with(client, transport, &[WAPatchName::Regular]).await
    }

    fn skipped_event_count(
        collector: &crate::test_utils::TestEventCollector,
        expected: &[&str],
    ) -> usize {
        collector
            .events()
            .iter()
            .filter(|event| {
                matches!(event.as_ref(), Event::AppStateSyncFailed(failed)
                    if failed.skipped.len() == expected.len()
                    && failed.skipped.iter().zip(expected).all(|(name, want)| name == want))
            })
            .count()
    }

    /// Every failure event, whatever bucket it carries. The quiet-route
    /// assertions count these so a stray dispatch in any bucket fails
    /// them, not only one with the expected skipped shape.
    fn failed_event_count(collector: &crate::test_utils::TestEventCollector) -> usize {
        collector
            .events()
            .iter()
            .filter(|event| matches!(event.as_ref(), Event::AppStateSyncFailed(_)))
            .count()
    }

    async fn wait_for_skipped_barrier(
        collector: &crate::test_utils::TestEventCollector,
        expected: &[&str],
        notifications: usize,
    ) {
        crate::test_utils::poll_until(
            "every server_sync task to stand down behind the holder",
            || skipped_event_count(collector, expected) >= notifications,
        )
        .await;
    }

    async fn finish_held_sync_with_response(
        held: HeldSync,
        response: Node,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Arc<crate::test_utils::TestEventCollector>,
    ) {
        crate::test_utils::answer_iq(&held.client, &held.holder_id, &response).await;

        let outcome = tokio::time::timeout(Duration::from_secs(5), held.holder)
            .await
            .expect("the holder must finish once its IQ is answered")
            .expect("the holder task should not panic")
            .expect("the holder sync should be answered, not fail");
        assert!(
            outcome.all_synced(),
            "the holder's own answers applied: {outcome:?}"
        );
        (held.client, held.transport, held.collector)
    }

    async fn finish_held_sync(
        held: HeldSync,
        answer_at_announced: bool,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Arc<crate::test_utils::TestEventCollector>,
    ) {
        use crate::client::batch_result;

        let response = if answer_at_announced {
            patch_answer_at_v2(&held.holder_id, held.key_id.as_slice(), &held.keys)
        } else {
            batch_result(&held.holder_id, &[("regular", None)])
        };
        finish_held_sync_with_response(held, response).await
    }

    async fn held_sync_then_server_syncs(
        notifications: usize,
        announced_version: u64,
        answer_at_announced: bool,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Arc<crate::test_utils::TestEventCollector>,
    ) {
        let held = start_held_sync().await;
        for _ in 0..notifications {
            let node = server_sync_node(&[("regular", announced_version)]);
            dispatch_server_sync(&held.client, &node);
        }
        wait_for_skipped_barrier(&held.collector, &["regular"], notifications).await;
        finish_held_sync(held, answer_at_announced).await
    }

    /// The runner removes its mark only after its version decision and any
    /// recheck attempt, so a missing mark is the completion barrier for the
    /// notification side. Anything it was going to send is already sent.
    async fn wait_for_no_server_sync_mark(client: &Client) {
        crate::test_utils::poll_until("the server_sync recheck mark to clear", || {
            !client
                .app_state_syncing
                .has_server_sync_mark(WAPatchName::Regular)
        })
        .await;
    }

    async fn sent_iq_id(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
    ) -> (Node, String) {
        let sent = crate::test_utils::decode_sent_iq(transport, index).await;
        let sent = sent.get().to_owned();
        let id = sent
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        (sent, id)
    }

    fn asked_collection_names(sent: &Node) -> Vec<String> {
        sent.get_optional_child("sync")
            .expect("the frame is a sync IQ")
            .children()
            .expect("the sync carries collections")
            .iter()
            .filter(|child| child.tag == "collection")
            .filter_map(|child| child.attrs().optional_string("name"))
            .map(|name| name.into_owned())
            .collect()
    }

    /// One held sync, two holder answers. An answer that leaves local behind
    /// the announcement owes exactly one recheck. An answer that reaches the
    /// announcement discharges it with no traffic.
    #[tokio::test]
    async fn a_server_sync_behind_a_sync_rechecks_only_when_still_owed() {
        use crate::client::batch_result;

        let (client, transport, _) = held_sync_then_server_syncs(1, 2, false).await;
        crate::test_utils::poll_until("the recheck IQ to reach the wire", || {
            transport.sent().len() >= 2
        })
        .await;
        let (sent, recheck_id) = sent_iq_id(&transport, 1).await;
        let sync = sent
            .get_optional_child("sync")
            .expect("the recheck is a sync IQ");
        let collection = sync
            .children()
            .expect("the recheck carries a collection")
            .iter()
            .find(|child| child.tag == "collection")
            .expect("the recheck asks about a collection");
        assert_eq!(
            collection.attrs().optional_string("version").as_deref(),
            Some("1"),
            "the recheck asks from the version the holder left behind"
        );
        crate::test_utils::answer_iq(
            &client,
            &recheck_id,
            &batch_result(&recheck_id, &[("regular", None)]),
        )
        .await;
        wait_for_no_server_sync_mark(&client).await;
        assert_eq!(
            transport.sent().len(),
            2,
            "one recheck discharges the announcement and must not repeat itself"
        );

        let (client, transport, _) = held_sync_then_server_syncs(1, 2, true).await;
        wait_for_no_server_sync_mark(&client).await;
        let stored = client
            .persistence_manager
            .backend()
            .get_version(WAPatchName::Regular.as_str())
            .await
            .expect("the test backend should stay readable")
            .expect("the patch answer persists a version");
        assert_eq!(
            stored.version, 2,
            "the holder reached the announced version"
        );
        assert_eq!(
            transport.sent().len(),
            1,
            "a collection already at the announced version must not be fetched again"
        );
    }

    /// Four announcements behind one holder share one mark and one runner.
    /// A stale recheck answer discharges the mark instead of waking each
    /// duplicate into its own IQ. A retryable recheck answer hands the
    /// collection to the existing retry scheduler and sends nothing itself.
    /// An announced version of 0 claims nothing once the holder has fetched.
    #[tokio::test]
    async fn duplicate_server_syncs_share_one_recheck_and_leave_retries_to_the_scheduler() {
        use crate::client::batch_result;

        let (client, transport, collector) = held_sync_then_server_syncs(4, 2, false).await;
        crate::test_utils::poll_until("the shared recheck IQ to reach the wire", || {
            transport.sent().len() >= 2
        })
        .await;
        assert_eq!(
            transport.sent().len(),
            2,
            "four announcements behind one holder share one recheck IQ"
        );
        let (_, recheck_id) = sent_iq_id(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &recheck_id,
            &batch_result(&recheck_id, &[("regular", None)]),
        )
        .await;
        wait_for_no_server_sync_mark(&client).await;
        assert_eq!(
            transport.sent().len(),
            2,
            "a stale recheck answer must not wake the duplicates into more IQs"
        );
        assert_eq!(
            skipped_event_count(&collector, &["regular"]),
            4,
            "each duplicate stood down once, with no further reports"
        );

        let (client, transport, _) = held_sync_then_server_syncs(4, 2, false).await;
        crate::test_utils::poll_until("the shared recheck IQ to reach the wire", || {
            transport.sent().len() >= 2
        })
        .await;
        let (_, recheck_id) = sent_iq_id(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &recheck_id,
            &batch_result(&recheck_id, &[("regular", Some("500"))]),
        )
        .await;
        wait_for_no_server_sync_mark(&client).await;
        crate::test_utils::poll_until("the retry scheduler IQ to reach the wire", || {
            transport.sent().len() >= 3
        })
        .await;
        assert_eq!(
            transport.sent().len(),
            3,
            "the retryable answer belongs to the scheduler, not to more notification tasks"
        );
        let (_, retry_id) = sent_iq_id(&transport, 2).await;
        crate::test_utils::answer_iq(
            &client,
            &retry_id,
            &batch_result(&retry_id, &[("regular", None)]),
        )
        .await;

        let (client, transport, _) = held_sync_then_server_syncs(4, 0, false).await;
        wait_for_no_server_sync_mark(&client).await;
        assert_eq!(
            transport.sent().len(),
            1,
            "an announced version of 0 carries no claim the holder sync did not already cover"
        );
    }

    /// A higher version announced while the recheck itself is in flight is
    /// not discharged by that recheck. The mark keeps the newer version and
    /// the runner takes one more gated pass for it.
    #[tokio::test]
    async fn a_higher_version_announced_during_the_recheck_gets_its_own_pass() {
        use crate::client::batch_result;

        let (client, transport, collector) = held_sync_then_server_syncs(1, 2, false).await;
        crate::test_utils::poll_until("the first recheck IQ to reach the wire", || {
            transport.sent().len() >= 2
        })
        .await;
        let (_, recheck_id) = sent_iq_id(&transport, 1).await;

        let node = server_sync_node(&[("regular", 3)]);
        dispatch_server_sync(&client, &node);
        crate::test_utils::poll_until("the newer announcement to register its mark", || {
            skipped_event_count(&collector, &["regular"]) >= 2
        })
        .await;

        crate::test_utils::answer_iq(
            &client,
            &recheck_id,
            &batch_result(&recheck_id, &[("regular", None)]),
        )
        .await;
        crate::test_utils::poll_until("the second recheck IQ to reach the wire", || {
            transport.sent().len() >= 3
        })
        .await;
        assert_eq!(
            transport.sent().len(),
            3,
            "the newer announcement gets one pass of its own"
        );

        let (_, second_id) = sent_iq_id(&transport, 2).await;
        crate::test_utils::answer_iq(
            &client,
            &second_id,
            &batch_result(&second_id, &[("regular", None)]),
        )
        .await;
        wait_for_no_server_sync_mark(&client).await;
        assert_eq!(
            transport.sent().len(),
            3,
            "the second pass discharges the newer announcement and stops"
        );
    }

    fn global_error_response(id: &str, code: &str) -> Node {
        NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error")
                .attr("code", code)
                .attr("text", "global")
                .build()])
            .build()
    }

    /// A global fatal on the v2 recheck settles only v2. A v3 announcement
    /// raised behind it keeps its mark and gets a pass of its own.
    #[tokio::test]
    async fn a_higher_version_announced_during_a_fatal_recheck_gets_its_own_pass() {
        use crate::client::batch_result;

        let (client, transport, collector) = held_sync_then_server_syncs(1, 2, false).await;
        crate::test_utils::poll_until("the recheck IQ to reach the wire", || {
            transport.sent().len() >= 2
        })
        .await;
        let (_, recheck_id) = sent_iq_id(&transport, 1).await;

        let node = server_sync_node(&[("regular", 3)]);
        dispatch_server_sync(&client, &node);
        crate::test_utils::poll_until("the newer announcement to register its mark", || {
            skipped_event_count(&collector, &["regular"]) >= 2
        })
        .await;

        crate::test_utils::answer_iq(
            &client,
            &recheck_id,
            &global_error_response(&recheck_id, "400"),
        )
        .await;
        crate::test_utils::poll_until("the v3 recheck IQ to reach the wire", || {
            transport.sent().len() >= 3
        })
        .await;
        assert_eq!(
            transport.sent().len(),
            3,
            "the v3 announcement gets one pass of its own"
        );

        let (_, second_id) = sent_iq_id(&transport, 2).await;
        crate::test_utils::answer_iq(
            &client,
            &second_id,
            &batch_result(&second_id, &[("regular", None)]),
        )
        .await;
        wait_for_no_server_sync_mark(&client).await;
        assert_eq!(transport.sent().len(), 3);
    }

    /// A global fatal on the recheck with nothing newer announced ends that
    /// trigger. The mark clears and nothing is re-asked.
    #[tokio::test]
    async fn a_fatal_recheck_with_no_newer_announcement_ends_without_reask() {
        let (client, transport, _collector) = held_sync_then_server_syncs(1, 2, false).await;
        crate::test_utils::poll_until("the recheck IQ to reach the wire", || {
            transport.sent().len() >= 2
        })
        .await;
        let (_, recheck_id) = sent_iq_id(&transport, 1).await;

        crate::test_utils::answer_iq(
            &client,
            &recheck_id,
            &global_error_response(&recheck_id, "400"),
        )
        .await;
        wait_for_no_server_sync_mark(&client).await;
        assert_eq!(
            transport.sent().len(),
            2,
            "the fatal recheck ends the trigger with no re-ask"
        );
    }

    /// An unclassified failure on the initial attempt hands every name to
    /// the retry scheduler. The runner must not also claim the skipped
    /// names, or the holder release would fetch them twice.
    #[tokio::test]
    async fn an_unclassified_initial_failure_does_not_claim_skipped_names() {
        use crate::client::{SyncHolder, batch_result};

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::RegularLow, SyncHolder::Sync)
            .expect("hold regular_low behind an equivalent sync");

        let node = server_sync_node(&[("regular_low", 2), ("regular", 2)]);
        dispatch_server_sync(&client, &node);
        crate::test_utils::poll_until("the initial IQ to reach the wire", || {
            !transport.sent().is_empty()
        })
        .await;
        let (_, initial_id) = sent_iq_id(&transport, 0).await;

        // A result IQ carrying no sync classifies as neither fatal nor
        // retryable-global, so the initial failure stays unclassified.
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &initial_id)
            .attr("from", "s.whatsapp.net")
            .build();
        crate::test_utils::answer_iq(&client, &initial_id, &response).await;

        // The scheduler owns the retry after its budget sleep. Its frame
        // proves the report ran, and no server-sync mark may exist beside it.
        drop(held);
        crate::test_utils::poll_until("the scheduler retry IQ", || transport.sent().len() >= 2)
            .await;
        assert!(
            !client
                .app_state_syncing
                .has_server_sync_mark(WAPatchName::RegularLow),
            "skipped names stay with the scheduler fallback, not the runner"
        );

        let (retry_frame, retry_id) = sent_iq_id(&transport, 1).await;
        let mut asked = asked_collection_names(&retry_frame);
        asked.sort_unstable();
        assert_eq!(
            asked,
            vec!["regular".to_owned(), "regular_low".to_owned()],
            "the fallback hands every requested name to the scheduler"
        );
        crate::test_utils::answer_iq(
            &client,
            &retry_id,
            &batch_result(&retry_id, &[("regular", None), ("regular_low", None)]),
        )
        .await;
        assert_eq!(transport.sent().len(), 2, "only the scheduler fetched");
    }

    /// A recheck whose global fatal lands after the generation moved is a
    /// retired refusal: it publishes nothing and floors nothing on the new
    /// generation, and the owed name is carried there instead of being
    /// discharged as settled.
    #[tokio::test]
    async fn a_recheck_retired_by_generation_change_carries_fatal_to_recovery() {
        use crate::client::batch_result;

        let (client, transport, collector) = held_sync_then_server_syncs(1, 2, false).await;
        crate::test_utils::poll_until("the recheck IQ to reach the wire", || {
            transport.sent().len() >= 2
        })
        .await;
        let (_, recheck_id) = sent_iq_id(&transport, 1).await;

        rotate_generation(&client);
        crate::test_utils::answer_iq(
            &client,
            &recheck_id,
            &global_error_response(&recheck_id, "400"),
        )
        .await;

        crate::test_utils::poll_until("the recovery IQ on the new generation", || {
            transport.sent().len() >= 3
        })
        .await;
        let (_, retry_id) = sent_iq_id(&transport, 2).await;
        crate::test_utils::answer_iq(
            &client,
            &retry_id,
            &batch_result(&retry_id, &[("regular", None)]),
        )
        .await;
        wait_for_no_server_sync_mark(&client).await;
        assert!(
            collector.events().iter().all(|event| {
                !matches!(event.as_ref(), Event::AppStateSyncFailed(failed) if !failed.fatal.is_empty())
            }),
            "no retired fatal publishes on the new generation"
        );
        assert_eq!(transport.sent().len(), 3);
    }

    /// The initial-sync twin for a direct fatal: the refused name is
    /// carried to recovery with no event on the new generation.
    #[tokio::test]
    async fn an_initial_sync_retired_by_generation_change_carries_fatal() {
        use crate::client::batch_result;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client
            .persistence_manager
            .backend()
            .set_version(
                WAPatchName::Regular.as_str(),
                wacore::appstate::hash::HashState {
                    version: 1,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
            )
            .await
            .expect("the test backend should accept a version");
        let collector = Arc::new(crate::test_utils::TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();

        let node = server_sync_node(&[("regular", 2)]);
        dispatch_server_sync(&client, &node);
        crate::test_utils::poll_until("the initial fetch to reach the wire", || {
            !transport.sent().is_empty()
        })
        .await;
        let (_, initial_id) = sent_iq_id(&transport, 0).await;

        rotate_generation(&client);
        crate::test_utils::answer_iq(
            &client,
            &initial_id,
            &global_error_response(&initial_id, "400"),
        )
        .await;
        crate::test_utils::poll_until("the recovery IQ on the new generation", || {
            transport.sent().len() >= 2
        })
        .await;
        assert!(
            collector.events().iter().all(|event| {
                !matches!(event.as_ref(), Event::AppStateSyncFailed(failed) if !failed.fatal.is_empty())
            }),
            "no retired refusal publishes on the new generation"
        );

        let (_, retry_id) = sent_iq_id(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &retry_id,
            &batch_result(&retry_id, &[("regular", None)]),
        )
        .await;
        assert_eq!(transport.sent().len(), 2);
    }

    /// The initial-sync twin: a directed global refusal arriving after
    /// retirement registers quietly with no floor carried across.
    #[tokio::test]
    async fn an_initial_sync_retired_by_generation_change_carries_directed_retry() {
        use crate::client::batch_result;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client
            .persistence_manager
            .backend()
            .set_version(
                WAPatchName::Regular.as_str(),
                wacore::appstate::hash::HashState {
                    version: 1,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
            )
            .await
            .expect("the test backend should accept a version");
        let collector = Arc::new(crate::test_utils::TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();

        let node = server_sync_node(&[("regular", 2)]);
        dispatch_server_sync(&client, &node);
        crate::test_utils::poll_until("the initial fetch to reach the wire", || {
            !transport.sent().is_empty()
        })
        .await;
        let (_, initial_id) = sent_iq_id(&transport, 0).await;

        rotate_generation(&client);
        let response = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", &initial_id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error")
                .attr("code", "503")
                .attr("backoff", "3600")
                .attr("text", "global")
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &initial_id, &response).await;

        // Ordinary budget only: the recovery IQ lands within the poll
        // window instead of behind the retired socket's hour-long hint.
        crate::test_utils::poll_until("the recovery IQ on the new generation", || {
            transport.sent().len() >= 2
        })
        .await;
        assert!(
            collector.events().iter().all(|event| {
                !matches!(event.as_ref(), Event::AppStateSyncFailed(failed) if !failed.fatal.is_empty())
            }),
            "no retired refusal publishes on the new generation"
        );

        let (_, retry_id) = sent_iq_id(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &retry_id,
            &batch_result(&retry_id, &[("regular", None)]),
        )
        .await;
        assert_eq!(transport.sent().len(), 2);
    }

    fn rotate_generation(client: &Arc<Client>) {
        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire)
            + 1;
        client.set_generation_for_test(generation, std::sync::atomic::Ordering::SeqCst);
        client
            .authenticated_generation
            .store(generation, std::sync::atomic::Ordering::SeqCst);
    }

    /// Rotation while the initial sync is still in flight abandons the
    /// runner without discharging its mark. The next announcement on the
    /// new generation takes the runner over and rechecks exactly once.
    #[tokio::test]
    async fn a_retired_initial_sync_preserves_the_mark_for_the_next_connection() {
        use crate::client::batch_result;

        let held = start_held_sync().await;
        let node = server_sync_node(&[("regular", 2)]);
        dispatch_server_sync(&held.client, &node);
        wait_for_skipped_barrier(&held.collector, &["regular"], 1).await;

        rotate_generation(&held.client);
        let client = held.client.clone();
        let transport = held.transport.clone();
        let _collector = held.collector.clone();
        let response = batch_result(&held.holder_id, &[("regular", None)]);
        crate::test_utils::answer_iq(&held.client, &held.holder_id, &response).await;
        let _ = held.holder.await;
        crate::test_utils::poll_until("the retired runner to abandon its mark", || {
            !client
                .app_state_syncing
                .has_active_server_sync_runner(WAPatchName::Regular)
        })
        .await;
        assert!(
            client
                .app_state_syncing
                .has_server_sync_mark(WAPatchName::Regular),
            "the owed announcement survives retirement"
        );
        assert_eq!(
            transport.sent().len(),
            1,
            "no recheck runs on the retired socket"
        );

        let node = server_sync_node(&[("regular", 2)]);
        dispatch_server_sync(&client, &node);
        crate::test_utils::poll_until("the replacement initial IQ", || transport.sent().len() >= 2)
            .await;
        let (_, initial_id) = sent_iq_id(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &initial_id,
            &batch_result(&initial_id, &[("regular", None)]),
        )
        .await;

        // The retired generation's mark lingers until a skipped
        // announcement on the new generation takes it over.
        crate::test_utils::poll_until("the replacement sync to release regular", || {
            !client.app_state_syncing.is_held(WAPatchName::Regular)
        })
        .await;
        let held_again = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, crate::client::SyncHolder::Sync)
            .expect("hold regular again");
        let node = server_sync_node(&[("regular", 2)]);
        dispatch_server_sync(&client, &node);
        wait_for_skipped_barrier(&_collector, &["regular"], 2).await;
        crate::test_utils::poll_until("the takeover runner to activate", || {
            client
                .app_state_syncing
                .has_active_server_sync_runner(WAPatchName::Regular)
        })
        .await;
        drop(held_again);
        crate::test_utils::poll_until("the takeover recheck IQ", || transport.sent().len() >= 3)
            .await;
        let (_, recheck_id) = sent_iq_id(&transport, 2).await;
        crate::test_utils::answer_iq(
            &client,
            &recheck_id,
            &batch_result(&recheck_id, &[("regular", None)]),
        )
        .await;
        wait_for_no_server_sync_mark(&client).await;
        assert_eq!(transport.sent().len(), 3);
    }

    /// Rotation after the recheck IQ fired, but before its answer, must
    /// not lose the handoff to the retry scheduler. The runner registers
    /// the owed work under the live generation and only then discharges
    /// its mark, for both a retryable bucket and a top-level IQ error.
    #[tokio::test]
    async fn a_recheck_retired_mid_iq_still_hands_owed_work_to_the_scheduler() {
        use crate::client::batch_result;

        for global_error in [false, true] {
            let (client, transport, _collector) = held_sync_then_server_syncs(1, 2, false).await;
            crate::test_utils::poll_until("the recheck IQ to reach the wire", || {
                transport.sent().len() >= 2
            })
            .await;
            let (_, recheck_id) = sent_iq_id(&transport, 1).await;

            rotate_generation(&client);
            if global_error {
                let response = NodeBuilder::new("iq")
                    .attr("type", "error")
                    .attr("id", &recheck_id)
                    .attr("from", "s.whatsapp.net")
                    .children([NodeBuilder::new("error")
                        .attr("code", "500")
                        .attr("text", "boom")
                        .build()])
                    .build();
                crate::test_utils::answer_iq(&client, &recheck_id, &response).await;
            } else {
                crate::test_utils::answer_iq(
                    &client,
                    &recheck_id,
                    &batch_result(&recheck_id, &[("regular", Some("500"))]),
                )
                .await;
            }

            crate::test_utils::poll_until("the scheduler IQ to reach the wire", || {
                transport.sent().len() >= 3
            })
            .await;
            wait_for_no_server_sync_mark(&client).await;
            let (_, retry_id) = sent_iq_id(&transport, 2).await;
            crate::test_utils::answer_iq(
                &client,
                &retry_id,
                &batch_result(&retry_id, &[("regular", None)]),
            )
            .await;
            assert_eq!(transport.sent().len(), 3);
        }
    }

    /// A newer announcement raised into the mark while the recheck is in
    /// flight survives rotation of that recheck. The runner abandons its
    /// ownership without discharging, and the next announcement on the new
    /// generation takes the newer version over.
    #[tokio::test]
    async fn a_newer_announcement_survives_recheck_retirement() {
        use crate::client::batch_result;

        let held = start_held_sync().await;
        let node = server_sync_node(&[("regular", 2)]);
        dispatch_server_sync(&held.client, &node);
        wait_for_skipped_barrier(&held.collector, &["regular"], 1).await;
        let (client, transport, collector) = finish_held_sync(held, false).await;
        crate::test_utils::poll_until("the recheck IQ to reach the wire", || {
            transport.sent().len() >= 2
        })
        .await;
        let (_, recheck_id) = sent_iq_id(&transport, 1).await;

        let node = server_sync_node(&[("regular", 3)]);
        dispatch_server_sync(&client, &node);
        wait_for_skipped_barrier(&collector, &["regular"], 2).await;

        rotate_generation(&client);
        crate::test_utils::answer_iq(
            &client,
            &recheck_id,
            &batch_result(&recheck_id, &[("regular", None)]),
        )
        .await;
        crate::test_utils::poll_until("the retired runner to abandon its mark", || {
            !client
                .app_state_syncing
                .has_active_server_sync_runner(WAPatchName::Regular)
        })
        .await;
        // The answer arrived on a retired scope, so the batch itself
        // reports the collection retryable. The runner registers that
        // work with the scheduler under the live generation and only then
        // discharges the mark, newer announcement included: the scheduler
        // fetches to the head regardless of the announced version.
        crate::test_utils::poll_until("the scheduler IQ to reach the wire", || {
            transport.sent().len() >= 3
        })
        .await;
        wait_for_no_server_sync_mark(&client).await;
        let (_, retry_id) = sent_iq_id(&transport, 2).await;
        crate::test_utils::answer_iq(
            &client,
            &retry_id,
            &batch_result(&retry_id, &[("regular", None)]),
        )
        .await;
        assert_eq!(transport.sent().len(), 3);
    }

    /// Terminal shutdown abandons the runner without claiming coverage.
    /// The mark stays for a future claim and no retry is registered.
    #[tokio::test]
    async fn a_terminal_recheck_abandons_without_claiming_coverage() {
        use crate::client::batch_result;

        let (client, transport, _collector) = held_sync_then_server_syncs(1, 2, false).await;
        crate::test_utils::poll_until("the recheck IQ to reach the wire", || {
            transport.sent().len() >= 2
        })
        .await;
        let (_, recheck_id) = sent_iq_id(&transport, 1).await;

        client.signal_shutdown_sync();
        crate::test_utils::answer_iq(
            &client,
            &recheck_id,
            &batch_result(&recheck_id, &[("regular", Some("500"))]),
        )
        .await;
        crate::test_utils::poll_until("the runner to abandon its mark", || {
            !client
                .app_state_syncing
                .has_active_server_sync_runner(WAPatchName::Regular)
        })
        .await;
        assert!(
            client
                .app_state_syncing
                .has_server_sync_mark(WAPatchName::Regular),
            "terminal abandonment must not discharge the mark"
        );
        let arrived = tokio::time::timeout(Duration::from_millis(1500), async {
            crate::test_utils::poll_until("a scheduler IQ", || transport.sent().len() >= 3).await
        })
        .await;
        assert!(
            arrived.is_err(),
            "no retry registers after terminal shutdown"
        );
        assert_eq!(transport.sent().len(), 2);
    }

    /// Firing only the connection shutdown signal mid-flight, with no
    /// generation change, is not terminal. The initial sync's retryable
    /// outcome registers quietly with the scheduler, publishes nothing,
    /// and fetches again after the replacement connection is reachable.
    #[tokio::test]
    async fn a_signal_only_retired_initial_sync_registers_quietly() {
        use crate::client::batch_result;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client
            .persistence_manager
            .backend()
            .set_version(
                WAPatchName::Regular.as_str(),
                wacore::appstate::hash::HashState {
                    version: 1,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
            )
            .await
            .expect("the test backend should accept a version");
        let collector = Arc::new(crate::test_utils::TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();

        let node = server_sync_node(&[("regular", 2)]);
        dispatch_server_sync(&client, &node);
        crate::test_utils::poll_until("the initial fetch to reach the wire", || {
            !transport.sent().is_empty()
        })
        .await;
        let (_, initial_id) = sent_iq_id(&transport, 0).await;

        client.set_logged_in_for_test(false, std::sync::atomic::Ordering::Relaxed);
        client.notify_connection_shutdown();
        crate::test_utils::answer_iq(
            &client,
            &initial_id,
            &batch_result(&initial_id, &[("regular", Some("500"))]),
        )
        .await;
        crate::test_utils::poll_until("the scheduler to park on reachability", || {
            client.session_state_notifier.total_listeners() >= 1
        })
        .await;
        assert!(
            collector
                .events()
                .iter()
                .all(|event| !matches!(event.as_ref(), Event::AppStateSyncFailed(_))),
            "no failure event for the retired socket's outcome"
        );
        assert_eq!(transport.sent().len(), 1, "the fired signal admits no send");

        client.reset_connection_shutdown();
        rotate_generation(&client);
        crate::test_utils::authenticate_iq_test_client(&client);
        client.notify_session_state();
        crate::test_utils::poll_until("the scheduler IQ to reach the wire", || {
            transport.sent().len() >= 2
        })
        .await;
        let (_, retry_id) = sent_iq_id(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &retry_id,
            &batch_result(&retry_id, &[("regular", None)]),
        )
        .await;
        assert_eq!(transport.sent().len(), 2);
    }

    /// The recheck twin: only the connection signal fires while the
    /// recheck IQ is in flight. Its retryable and top-level-error outcomes
    /// both register quietly and discharge the mark only after that
    /// registration, with no stale failure event.
    #[tokio::test]
    async fn a_recheck_retired_by_signal_only_still_hands_owed_work_to_the_scheduler() {
        use crate::client::batch_result;

        for global_error in [false, true] {
            let (client, transport, collector) = held_sync_then_server_syncs(1, 2, false).await;
            crate::test_utils::poll_until("the recheck IQ to reach the wire", || {
                transport.sent().len() >= 2
            })
            .await;
            let (_, recheck_id) = sent_iq_id(&transport, 1).await;

            client.set_logged_in_for_test(false, std::sync::atomic::Ordering::Relaxed);
            client.notify_connection_shutdown();
            if global_error {
                let response = NodeBuilder::new("iq")
                    .attr("type", "error")
                    .attr("id", &recheck_id)
                    .attr("from", "s.whatsapp.net")
                    .children([NodeBuilder::new("error")
                        .attr("code", "500")
                        .attr("text", "boom")
                        .build()])
                    .build();
                crate::test_utils::answer_iq(&client, &recheck_id, &response).await;
            } else {
                crate::test_utils::answer_iq(
                    &client,
                    &recheck_id,
                    &batch_result(&recheck_id, &[("regular", Some("500"))]),
                )
                .await;
            }

            wait_for_no_server_sync_mark(&client).await;
            crate::test_utils::poll_until("the scheduler to park on reachability", || {
                client.session_state_notifier.total_listeners() >= 1
            })
            .await;
            assert_eq!(
                failed_event_count(&collector),
                1,
                "only the initial stand-down published an event, in any bucket"
            );
            assert_eq!(
                skipped_event_count(&collector, &["regular"]),
                1,
                "only the initial stand-down published an event"
            );
            assert_eq!(transport.sent().len(), 2, "the fired signal admits no send");

            client.reset_connection_shutdown();
            rotate_generation(&client);
            crate::test_utils::authenticate_iq_test_client(&client);
            client.notify_session_state();
            crate::test_utils::poll_until("the scheduler IQ to reach the wire", || {
                transport.sent().len() >= 3
            })
            .await;
            let (_, retry_id) = sent_iq_id(&transport, 2).await;
            crate::test_utils::answer_iq(
                &client,
                &retry_id,
                &batch_result(&retry_id, &[("regular", None)]),
            )
            .await;
            assert_eq!(transport.sent().len(), 3);
        }
    }

    /// The initial sync stands down behind the holder for Regular and
    /// fetches RegularLow, which fails retryable. The runner's own
    /// notification signal fires before the answer lands, so the whole
    /// outcome registers quietly: the skipped name is still owed and
    /// requeues beside its retryable sibling, the mark discharges only
    /// after that handoff, and no failure event publishes for the
    /// retired scope. The notifier is distinct from the connection
    /// signal, so the exchange stays alive and the scripted answer is
    /// the one that lands, with no cancellation race.
    #[tokio::test]
    async fn a_retired_initial_sync_with_a_skipped_sibling_requeues_both_names_quietly() {
        use crate::client::batch_result;

        let held = start_held_sync().await;
        let notifier = wacore::runtime::ShutdownNotifier::new();
        let runner = tokio::spawn(run_server_sync_collections(
            held.client.clone(),
            vec![(WAPatchName::Regular, 2), (WAPatchName::RegularLow, 2)],
            held.client.sync_scope(None),
            notifier.subscribe(),
        ));
        crate::test_utils::poll_until("the initial sibling fetch to reach the wire", || {
            held.transport.sent().len() >= 2
        })
        .await;
        let (sent, initial_id) = sent_iq_id(&held.transport, 1).await;
        assert_eq!(
            asked_collection_names(&sent),
            ["regular_low"],
            "regular stands down behind the holder while regular_low fetches"
        );

        let client = held.client.clone();
        let transport = held.transport.clone();
        let collector = held.collector.clone();
        let holder_response = batch_result(&held.holder_id, &[("regular", None)]);
        crate::test_utils::answer_iq(&held.client, &held.holder_id, &holder_response).await;
        let _ = held.holder.await;
        notifier.notify();
        crate::test_utils::answer_iq(
            &client,
            &initial_id,
            &batch_result(&initial_id, &[("regular_low", Some("500"))]),
        )
        .await;
        client.set_logged_in_for_test(false, std::sync::atomic::Ordering::Relaxed);
        let _ = runner.await;
        crate::test_utils::poll_until("the scheduler to park on reachability", || {
            client.session_state_notifier.total_listeners() >= 1
        })
        .await;
        assert_eq!(
            failed_event_count(&collector),
            0,
            "the quiet handoff publishes no failure event"
        );
        assert_eq!(
            transport.sent().len(),
            2,
            "the retired scope admits no send"
        );

        rotate_generation(&client);
        crate::test_utils::authenticate_iq_test_client(&client);
        client.notify_session_state();
        crate::test_utils::poll_until("the scheduler IQ to reach the wire", || {
            transport.sent().len() >= 3
        })
        .await;
        let (sent, retry_id) = sent_iq_id(&transport, 2).await;
        assert_eq!(
            asked_collection_names(&sent),
            ["regular", "regular_low"],
            "the skipped name requeues beside its retryable sibling"
        );
        crate::test_utils::answer_iq(
            &client,
            &retry_id,
            &batch_result(&retry_id, &[("regular", None), ("regular_low", None)]),
        )
        .await;
        wait_for_no_server_sync_mark(&client).await;
        assert_eq!(
            transport.sent().len(),
            3,
            "no duplicate fetch for the same work"
        );
        assert_eq!(failed_event_count(&collector), 0);
    }

    /// Skipped-only twin. The fetched sibling syncs clean and the held
    /// name is the only thing owed. Quiet registration still hands it to
    /// the scheduler instead of scheduling nothing. The runner signal
    /// is again separate from the connection signal, so the clean answer
    /// deterministically lands instead of racing exchange cancellation.
    #[tokio::test]
    async fn a_retired_initial_sync_with_only_a_skipped_name_requeues_it_quietly() {
        use crate::client::batch_result;

        // Gated runtime so the retained scheduler's first budget sleep
        // cannot elapse on wall time before authentication clears.
        let runtime = crate::test_utils::GatedSleepRuntime::new();
        let (gated_client, gated_transport) =
            crate::test_utils::create_iq_test_client_with_runtime(
                create_test_backend().await,
                runtime.clone(),
            )
            .await;
        crate::test_utils::wait_for_lid_pn_startup(&gated_client).await;
        crate::test_utils::authenticate_iq_test_client(&gated_client);
        let held =
            start_held_sync_with(gated_client, gated_transport, &[WAPatchName::Regular]).await;
        let notifier = wacore::runtime::ShutdownNotifier::new();
        let runner = tokio::spawn(run_server_sync_collections(
            held.client.clone(),
            vec![(WAPatchName::Regular, 2), (WAPatchName::RegularLow, 2)],
            held.client.sync_scope(None),
            notifier.subscribe(),
        ));
        crate::test_utils::poll_until("the initial sibling fetch to reach the wire", || {
            held.transport.sent().len() >= 2
        })
        .await;
        let (sent, initial_id) = sent_iq_id(&held.transport, 1).await;
        assert_eq!(asked_collection_names(&sent), ["regular_low"]);

        let client = held.client.clone();
        let transport = held.transport.clone();
        let collector = held.collector.clone();
        let holder_response = batch_result(&held.holder_id, &[("regular", None)]);
        crate::test_utils::answer_iq(&held.client, &held.holder_id, &holder_response).await;
        let _ = held.holder.await;
        notifier.notify();
        runtime.arm_next_sleep();
        crate::test_utils::answer_iq(
            &client,
            &initial_id,
            &batch_result(&initial_id, &[("regular_low", None)]),
        )
        .await;
        let _ = runner.await;
        // After the runner has processed the clean answer: the bound
        // batch now (correctly) refuses a response whose connection
        // stopped being reachable before it was polled, and this flip
        // is only meant to park the retained scheduler below. Its
        // budget sleep is gated, so releasing it only after the flip
        // parks the scheduler on reachability deterministically. No
        // wall-clock delay can let it send first.
        client.set_logged_in_for_test(false, std::sync::atomic::Ordering::Relaxed);
        runtime.release(1);
        crate::test_utils::poll_until("the scheduler to park on reachability", || {
            client.session_state_notifier.total_listeners() >= 1
        })
        .await;
        assert_eq!(failed_event_count(&collector), 0);
        assert_eq!(
            transport.sent().len(),
            2,
            "the retired scope admits no send"
        );

        rotate_generation(&client);
        crate::test_utils::authenticate_iq_test_client(&client);
        client.notify_session_state();
        crate::test_utils::poll_until("the scheduler IQ to reach the wire", || {
            transport.sent().len() >= 3
        })
        .await;
        let (sent, retry_id) = sent_iq_id(&transport, 2).await;
        assert_eq!(
            asked_collection_names(&sent),
            ["regular"],
            "the only owed name is the skipped one"
        );
        crate::test_utils::answer_iq(
            &client,
            &retry_id,
            &batch_result(&retry_id, &[("regular", None)]),
        )
        .await;
        wait_for_no_server_sync_mark(&client).await;
        assert_eq!(
            transport.sent().len(),
            3,
            "no duplicate fetch for the same work"
        );
        assert_eq!(failed_event_count(&collector), 0);
    }

    /// Dropping the runner guard releases ownership without discharging, so
    /// a cancelled runner cannot strand its mark as active forever.
    #[test]
    fn dropping_the_recheck_guard_releases_the_runner() {
        let registry = crate::client::SyncInFlight::new();
        let live = portable_atomic::AtomicU64::new(1);
        assert_eq!(
            registry.claim_server_sync_recheck(WAPatchName::Regular, 3, 1, &live),
            Some(3)
        );
        {
            let guard =
                ServerSyncRecheckGuard::new(registry.clone(), 1, vec![(WAPatchName::Regular, 3)]);
            drop(guard);
        }
        assert_eq!(
            registry.claim_server_sync_recheck(WAPatchName::Regular, 4, 1, &live),
            Some(4),
            "the next claim on this generation takes the runner over"
        );
    }

    /// The parked runner must notice the connection shutdown signal itself.
    /// Firing it changes neither the generation nor the disconnect flags,
    /// and the reservation stays held throughout, so only the signal can
    /// wake the runner before the holder releases.
    #[tokio::test]
    async fn a_runner_parked_behind_a_holder_exits_on_connection_shutdown() {
        use crate::client::SyncHolder;
        use crate::test_utils::TestEventCollector;
        use std::sync::atomic::Ordering;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client
            .persistence_manager
            .backend()
            .set_version(
                WAPatchName::Regular.as_str(),
                wacore::appstate::hash::HashState {
                    version: 1,
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
            )
            .await
            .expect("the test backend should accept a version");
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();

        // A directly held reservation, so firing the signal cannot release
        // the holder through its own IQ path the way a live sync would.
        let held = client
            .app_state_syncing
            .try_begin_as(WAPatchName::Regular, SyncHolder::Sync)
            .expect("reserve the collection first");

        let generation = client.connection_generation.load(Ordering::Acquire);
        let shutdown = client.connection_shutdown_signal();
        let node = server_sync_node(&[("regular", 2)]);
        let node = crate::test_utils::node_to_owned_ref(&node);
        super::super::handle_notification_scoped(&client, node, &shutdown, generation).await;

        wait_for_skipped_barrier(&collector, &["regular"], 1).await;
        crate::test_utils::poll_until("the runner to park behind the holder", || {
            client
                .app_state_syncing
                .has_active_server_sync_runner(WAPatchName::Regular)
                && client.app_state_syncing.released.total_listeners() >= 1
        })
        .await;

        client.notify_connection_shutdown();
        assert_eq!(
            client.connection_generation.load(Ordering::Acquire),
            generation,
            "the signal fired without retiring the generation"
        );
        assert!(
            !client.is_shutting_down(),
            "the signal fired without the disconnect flags the fixture leaves alone"
        );
        crate::test_utils::poll_until(
            "the runner to exit on shutdown before the holder releases",
            || {
                !client
                    .app_state_syncing
                    .has_active_server_sync_runner(WAPatchName::Regular)
            },
        )
        .await;

        drop(held);
        assert!(
            transport.sent().is_empty(),
            "no recheck may follow a shutdown exit once the holder releases"
        );
    }

    /// Like `start_held_sync`, but the client runtime and backend share a
    /// virtual clock, so the retry scheduler's backoff only elapses when the
    /// test advances it. That ordering window is what lets a holder be
    /// interposed deterministically before the retry wakes.
    #[cfg(feature = "instance-clock")]
    async fn start_clocked_held_sync(
        collections: &[WAPatchName],
    ) -> (HeldSync, Arc<crate::VirtualClock>) {
        let clock = Arc::new(
            crate::VirtualClock::new(1_700_000_000_000, wacore::time::Instant::ZERO).unwrap(),
        );
        let backend: Arc<dyn wacore::store::traits::Backend> =
            Arc::new(wacore::store::InMemoryBackend::new().with_clock(clock.clone()));
        let runtime = Arc::new(crate::ClockedRuntime::new(
            Arc::new(TokioRuntime),
            clock.clone(),
        ));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_runtime(backend, runtime).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let held = start_held_sync_with(client, transport, collections).await;
        (held, clock)
    }

    /// Drive a failed recheck for `collections` into the retry scheduler,
    /// interpose a holder on the first collection before the retry wakes,
    /// then retire it and return the retry frame's id.
    #[cfg(feature = "instance-clock")]
    async fn drive_retry_behind_interposed_holder(
        collections: &[WAPatchName],
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        String,
    ) {
        use crate::client::{SyncHolder, batch_result};

        let (held, clock) = start_clocked_held_sync(collections).await;
        let announce: Vec<(&str, u64)> =
            collections.iter().map(|name| (name.as_str(), 2)).collect();
        dispatch_server_sync(&held.client, &server_sync_node(&announce));
        let mut expected: Vec<&str> = collections.iter().map(|name| name.as_str()).collect();
        expected.sort_unstable();
        wait_for_skipped_barrier(&held.collector, &expected, 1).await;

        let held_answers: Vec<(&str, Option<&str>)> =
            expected.iter().map(|name| (*name, None)).collect();
        let response = batch_result(&held.holder_id, &held_answers);
        let (client, transport, _) = finish_held_sync_with_response(held, response).await;

        crate::test_utils::poll_until("the recheck IQ to reach the wire", || {
            transport.sent().len() >= 2
        })
        .await;
        let (_, recheck_id) = sent_iq_id(&transport, 1).await;
        let retryable_answers: Vec<(&str, Option<&str>)> =
            expected.iter().map(|name| (*name, Some("500"))).collect();
        crate::test_utils::answer_iq(
            &client,
            &recheck_id,
            &batch_result(&recheck_id, &retryable_answers),
        )
        .await;

        // The marks clearing proves the runner handed off and released the
        // reservations. The scheduler is a separate task sleeping on the
        // virtual clock, so interposing the holder now cannot be overtaken
        // by its wake unless it has not registered the sleep yet.
        crate::test_utils::poll_until("the recheck marks to clear", || {
            collections
                .iter()
                .all(|name| !client.app_state_syncing.has_server_sync_mark(*name))
        })
        .await;
        let interposed = client
            .app_state_syncing
            .try_begin_as(collections[0], SyncHolder::Sync)
            .expect("reserve the collection before the retry wakes");

        // Advance in bounded steps until the retry attempt parks behind the
        // holder. That listener registration proves the sleep was installed
        // and its deadline passed, however late the scheduler first polled.
        for _ in 0..40 {
            if client.app_state_syncing.released.total_listeners() >= 1 {
                break;
            }
            clock.advance(Duration::from_millis(50)).unwrap();
            tokio::task::yield_now().await;
        }
        crate::test_utils::poll_until("the retry attempt to park behind the holder", || {
            client.app_state_syncing.released.total_listeners() >= 1
        })
        .await;

        drop(interposed);
        crate::test_utils::poll_until("the retry IQ to reach the wire", || {
            transport.sent().len() >= 3
        })
        .await;
        assert_eq!(
            transport.sent().len(),
            3,
            "the held retry must fetch once the interposed holder retires"
        );
        let (sent, retry_id) = sent_iq_id(&transport, 2).await;
        let frame_names: Vec<String> = sent
            .get_optional_child("sync")
            .expect("the retry is a sync IQ")
            .children()
            .expect("the retry carries collections")
            .iter()
            .filter(|child| child.tag == "collection")
            .filter_map(|child| child.attrs().optional_string("name"))
            .map(|name| name.into_owned())
            .collect();
        let expected_owned: Vec<String> = expected.iter().map(|name| name.to_string()).collect();
        assert_eq!(
            frame_names, expected_owned,
            "the retry fetches every owed collection in one attempt"
        );
        (client, transport, retry_id)
    }

    /// A retryable recheck hands the collection to the scheduler. If another
    /// sync holds the collection when the retry wakes and then retires
    /// without applying anything, the collection must still be fetched. No
    /// fresh trigger arrives in this scenario.
    #[cfg(feature = "instance-clock")]
    #[tokio::test]
    async fn a_retry_behind_an_interposed_holder_still_fetches_after_it_retires() {
        use crate::client::batch_result;

        let (client, _transport, retry_id) =
            drive_retry_behind_interposed_holder(&[WAPatchName::Regular]).await;
        crate::test_utils::answer_iq(
            &client,
            &retry_id,
            &batch_result(&retry_id, &[("regular", None)]),
        )
        .await;
    }

    /// Mixed scheduler batch. The unheld sibling cannot complete ahead of
    /// the held collection in the waiting pass, but both must be fetched in
    /// the attempt that follows the holder retiring.
    #[cfg(feature = "instance-clock")]
    #[tokio::test]
    async fn a_retry_behind_a_holder_still_fetches_its_unheld_sibling() {
        use crate::client::batch_result;

        let (client, _transport, retry_id) =
            drive_retry_behind_interposed_holder(&[WAPatchName::Regular, WAPatchName::RegularLow])
                .await;
        crate::test_utils::answer_iq(
            &client,
            &retry_id,
            &batch_result(&retry_id, &[("regular", None), ("regular_low", None)]),
        )
        .await;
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
            mode: AddressingMode,
        ) -> String {
            let old_jid: Jid = old.parse().unwrap();
            let author_pn_jid: Option<Jid> = author_pn.map(|p| p.parse().unwrap());
            let participant = GroupParticipantInfo::builder()
                .jid(newcomer.parse().unwrap())
                .maybe_phone_number(phone.map(|p| p.parse::<Jid>().unwrap()))
                .build();
            match modify_action(info, &old_jid, &participant, mode, author_pn_jid.as_ref()) {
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
            label(&pn(&[OLD, OTHER]), OLD, None, NEW, None, Pn),
            "replace:none"
        );
        assert_eq!(
            label(&pn(&[OTHER, NEW]), OLD, None, NEW, None, Pn),
            "preserve"
        );
        assert_eq!(
            label(&pn(&[OTHER, THIRD]), OLD, None, NEW, None, Pn),
            "fallback"
        );
        assert_eq!(
            label(&pn(&[OLD, NEW, OTHER]), OLD, None, NEW, None, Pn),
            "replace:none"
        );
        assert_eq!(
            label(&pn(&[OLD, OTHER]), OLD, None, OLD, None, Pn),
            "preserve"
        );
        assert_eq!(
            label(&pn(&[OLD, OTHER]), OLD, None, NEW, None, Lid),
            "fallback"
        );
        assert_eq!(
            label(&pn(&[OLD, OTHER]), OLD, None, LID_B, None, Pn),
            "fallback"
        );
        assert_eq!(
            label(
                &pn(&[OLD, OTHER]),
                OLD,
                None,
                "12025550110:3@s.whatsapp.net",
                None,
                Pn
            ),
            "fallback"
        );
        let foreign = routing(
            &["100000000000001@s.whatsapp.net", LID_O],
            Lid,
            &[(LID_O, OTHER)],
        );
        assert_eq!(
            label(&foreign, LID_A, Some(PN0), LID_B, Some(PN1), Lid),
            "fallback"
        );
        let foreign_new = routing(
            &[LID_A, "100000000000002@s.whatsapp.net"],
            Lid,
            &[(LID_A, PN0)],
        );
        assert_eq!(
            label(&foreign_new, LID_A, Some(PN0), LID_B, Some(PN1), Lid),
            "fallback"
        );
        let foreign_old = routing(
            &["100000000000001@s.whatsapp.net", LID_B],
            Lid,
            &[(LID_B, PN2)],
        );
        assert_eq!(
            label(&foreign_old, LID_A, Some(PN0), LID_B, Some(PN1), Lid),
            "fallback"
        );
        let device_old = routing(&["100000000000001:3@lid", LID_O], Lid, &[(LID_O, OTHER)]);
        assert_eq!(
            label(&device_old, LID_A, Some(PN0), LID_B, Some(PN1), Lid),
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
                Lid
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
                Lid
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
                Lid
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
                Lid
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
                Lid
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
                Lid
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
                Lid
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
                Lid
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
                Lid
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
                Lid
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
                Lid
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
                Lid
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
                Lid
            ),
            "fallback"
        );
    }
}
