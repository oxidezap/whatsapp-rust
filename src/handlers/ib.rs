use super::traits::StanzaHandler;
use crate::client::Client;
use crate::types::events::{
    ClientExpirationChanged, DirtyState, Event, EventKind, OfflineSyncPreview,
};
use async_trait::async_trait;
use futures::FutureExt;
use log::{debug, info, warn};
use std::sync::Arc;
use wacore::appstate::patch_decode::WAPatchName;
use wacore::iq::dirty::{DirtyBit, DirtyType};
use wacore::stanza::ib::InfoBulletinType;
use wacore::store::commands::DeviceCommand;
use wacore::store::device::{ClientExpirationUpdate, ServerClientExpiration};

fn parse_non_negative_i32_attr(
    attrs: &mut wacore_binary::attrs::AttrParserRef<'_>,
    key: &str,
) -> i32 {
    attrs
        .optional_u64(key)
        .and_then(|value| i32::try_from(value).ok())
        .unwrap_or(0)
}

/// Handler for `<ib>` (information broadcast) stanzas.
///
/// Processes various server notifications including:
/// - Dirty state notifications
/// - Edge routing information
/// - Offline sync previews and completion notifications
/// - Thread metadata
#[derive(Default)]
pub(crate) struct IbHandler;

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl StanzaHandler for IbHandler {
    async fn handle(
        &self,
        client: Arc<Client>,
        node: Arc<wacore_binary::OwnedNodeRef>,
        _cancelled: &mut bool,
    ) -> bool {
        handle_ib_impl(client, node.get()).await;
        true
    }
}

#[cfg_attr(
    feature = "tracing",
    tracing::instrument(name = "wa.recv.ib", level = "debug", skip_all)
)]
async fn handle_ib_impl(client: Arc<Client>, node: &wacore_binary::NodeRef<'_>) {
    // Opened on entry, before any await in this handler (offline completion
    // and client expiration both await), so dirty work raised by this
    // bulletin stays attributed to the connection that sent it even if a
    // reconnect lands while a later child is handled. Both barrier classes
    // share it. The per-connection shutdown signal is captured with it:
    // a connection can end through that signal without a generation
    // change, and admission must see both. Spawned rather than awaited:
    // the clean IQs are answered by the read loop this handler runs on, so
    // awaiting one inline would deadlock waiting for a response nobody
    // can deliver.
    let scope = client.sync_scope(None);
    let shutdown = client.connection_shutdown_signal();
    let mut waiting_bits: Vec<DirtyBit> = Vec::new();
    let mut immediate_bits: Vec<DirtyBit> = Vec::new();
    for child in node.children().unwrap_or_default() {
        match InfoBulletinType::try_from(child.tag.as_ref()).unwrap_or(InfoBulletinType::Unknown) {
            InfoBulletinType::Dirty => {
                let mut attrs = child.attrs();
                let dirty_type_str = match attrs.optional_string("type") {
                    Some(t) => t.to_string(),
                    None => {
                        warn!("Dirty notification missing 'type' attribute");
                        continue;
                    }
                };
                let timestamp_str = attrs.optional_string("timestamp");

                let bit = match DirtyBit::from_raw(&dirty_type_str, timestamp_str.as_deref()) {
                    Ok(b) => b,
                    Err(e) => {
                        warn!("Invalid dirty notification: {e}");
                        continue;
                    }
                };

                if client.core.event_bus.has_handler_for(EventKind::DirtyState) {
                    client.core.event_bus.dispatch(Event::DirtyState(
                        DirtyState::builder()
                            .dirty_type(bit.dirty_type.clone())
                            .maybe_timestamp(bit.timestamp)
                            .build(),
                    ));
                }

                debug!(
                    "Received dirty state notification for type: '{dirty_type_str}'. Sending clean IQ."
                );

                if matches!(
                    bit.dirty_type,
                    DirtyType::Groups | DirtyType::NewsletterMetadata
                ) {
                    waiting_bits.push(bit);
                } else {
                    immediate_bits.push(bit);
                }
            }
            InfoBulletinType::EdgeRouting => {
                // Edge routing info is used for optimized reconnection to WhatsApp servers.
                // When present, it should be sent as a pre-intro before the Noise handshake.
                // Format on wire: ED (2 bytes) + length (3 bytes BE) + routing_data + WA header
                if let Some(routing_info_node) = child.get_optional_child("routing_info")
                    && let Some(routing_bytes) = routing_info_node.content_bytes()
                    && !routing_bytes.is_empty()
                {
                    debug!(
                        "Received edge routing info ({} bytes), storing for reconnection",
                        routing_bytes.len()
                    );
                    let routing_bytes = routing_bytes.to_vec();
                    let client_clone = client.clone();
                    client
                        .runtime
                        .spawn(Box::pin(async move {
                            client_clone
                                .persistence_manager
                                .modify_device(|device| {
                                    device.edge_routing_info = Some(routing_bytes);
                                })
                                .await;
                        }))
                        .detach();
                }
            }
            InfoBulletinType::OfflinePreview => {
                let mut attrs = child.attrs();
                let total = parse_non_negative_i32_attr(&mut attrs, "count");
                let app_data_changes = parse_non_negative_i32_attr(&mut attrs, "appdata");
                let messages = parse_non_negative_i32_attr(&mut attrs, "message");
                let notifications = parse_non_negative_i32_attr(&mut attrs, "notification");
                let receipts = parse_non_negative_i32_attr(&mut attrs, "receipt");
                let calls = parse_non_negative_i32_attr(&mut attrs, "call");
                let statuses = parse_non_negative_i32_attr(&mut attrs, "status");

                debug!(
                    target: "Client/OfflineSync",
                    "Offline preview: {} total ({} messages, {} statuses, {} notifications, {} receipts, {} calls, {} app data changes)",
                    total, messages, statuses, notifications, receipts, calls, app_data_changes,
                );

                client.core.event_bus.dispatch(Event::OfflineSyncPreview(
                    OfflineSyncPreview::builder()
                        .total(total)
                        .app_data_changes(app_data_changes)
                        .messages(messages)
                        .notifications(notifications)
                        .receipts(receipts)
                        .calls(calls)
                        .statuses(statuses)
                        .build(),
                ));

                // Drive pull-based delivery: without this the server stops
                // after the ~5-stanza primer and the rest of the backlog is
                // never delivered (`WAWebOfflineHandler`). The claim binds
                // to the entry generation and noted pacing. Only the send
                // is spawned.
                if total > 0 {
                    crate::client::offline_resume::spawn_first_batch(
                        Arc::clone(&client),
                        scope.generation(),
                        total as usize,
                    );
                }
            }
            InfoBulletinType::Offline => {
                let mut attrs = child.attrs();
                let count = parse_non_negative_i32_attr(&mut attrs, "count");

                debug!(target: "Client/OfflineSync", "Offline sync completed, received {} items", count);
                client.complete_offline_sync(count).await;

                let client_clone = Arc::clone(&client);
                // Per-connection: the offline flush is tied to THIS connection.
                // A reconnect fires the per-connection signal; the old task exits
                // and the new connection spawns a fresh flush.
                let shutdown = client_clone.connection_shutdown_signal();
                client
                    .runtime
                    .spawn(Box::pin(async move {
                        // WA Web: OFFLINE_DEVICE_SYNC_DELAY = 2000ms
                        futures::select! {
                            _ = client_clone.runtime.sleep(std::time::Duration::from_secs(2)).fuse() => {
                                client_clone.flush_pending_device_sync().await;
                            }
                            _ = wacore::runtime::wait_for_shutdown(&shutdown).fuse() => {}
                        }
                    }))
                    .detach();
            }
            InfoBulletinType::ClientExpiration => {
                handle_client_expiration(&client, child).await;
            }
            // WA Web parses this into its info-bulletin union and then has no
            // `case` for it in the dispatch switch, so it is a marker the
            // server sends and the client is expected to do nothing with.
            // Named here so it does not read as a gap.
            InfoBulletinType::PriorityOfflineComplete => {}
            InfoBulletinType::ThreadMetadata => {
                // Present in some sessions; safe to ignore for now until feature implemented.
                debug!("Received thread metadata, ignoring for now.");
            }
            InfoBulletinType::Tos => {
                // WAWebTos.maybeUpdateServer can synchronize locally accepted
                // notices through a separate IQ. We do not model that state;
                // keep the missing behavior visible without inventing acceptance.
                log_unsupported_capability(
                    &client,
                    WARNED_TOS,
                    "Known ib child <tos>: local terms-of-service acceptance synchronization is not implemented",
                );
            }
            InfoBulletinType::RecoveryNonce => {
                // WA Web 2.3000.1047483476 resolves a pending CTWA nonce waiter
                // for use_case=547 and warns on unsolicited/unsupported pushes.
                // This workflow is not implemented here. Neither bulletin needs
                // an ACK, and the recovery code must never enter this diagnostic.
                log_unsupported_capability(
                    &client,
                    WARNED_RECOVERY_NONCE,
                    "Known ib child <recovery_nonce>: CTWA access-token nonce recovery is not implemented",
                );
            }
            InfoBulletinType::Unknown => {
                warn!("Unhandled ib child: <{}>", child.tag);
            }
        }
    }

    if !immediate_bits.is_empty() {
        spawn_dirty_batch_task(
            client.clone(),
            immediate_bits,
            false,
            scope,
            shutdown.clone(),
        );
    }
    if !waiting_bits.is_empty() {
        spawn_dirty_batch_task(client, waiting_bits, true, scope, shutdown);
    }
}

/// Groups markers by the offline barrier and spawns one grouped clean per
/// class. Waiting bits (groups, newsletter) clean after offline delivery
/// end, as WA Web's handler waits there. Immediate bits must not wait: a
/// syncd marker drives the app-state resync in the worker, and parking it
/// behind the drain would delay unrelated app-state progress. WA Web
/// clears in one IQ after concurrent handlers settle. Grouping here is by
/// barrier compatibility instead: at most two clean IQs per bulletin,
/// except a waiting batch whose bounded wait times out still draining:
/// its newsletter bits clean at once and its groups bits clean after
/// actual completion, in the same task.
fn spawn_dirty_batch_task(
    client: Arc<Client>,
    bits: Vec<DirtyBit>,
    wait_for_offline: bool,
    scope: crate::client::SyncScope,
    shutdown: wacore::runtime::ShutdownSignal,
) {
    let runtime = client.runtime.clone();
    runtime
        .spawn(Box::pin(run_dirty_batch(
            client,
            bits,
            wait_for_offline,
            scope,
            shutdown,
        )))
        .detach();
}

/// Register quiet retry work for the dirty resync, resampling the live
/// generation when it moves between the caller's rebind and the
/// registration check. The helper admits only the sampled scope, so a
/// move landing in that gap used to drop the work after the server
/// already accepted the clean. Retries until registered or the client
/// is terminal.
async fn retain_dirty_work_quietly(
    client: &Arc<Client>,
    scope: crate::client::SyncScope,
    requested: &[WAPatchName],
) {
    let owed = crate::client::BatchedSyncOutcome::all_retryable(requested);
    if !client
        .retain_until_admitted(scope, &mut |scope| {
            client.retain_background_retry_quiet(
                scope,
                crate::client::SyncSettles::JustTheCollections,
                requested,
                &owed,
                None,
            )
        })
        .await
    {
        warn!("dirty resync work could not be retained before the client finished");
    }
}

/// One barrier class to completion: optional offline wait, admission on
/// `scope`, one grouped clean, then the syncd resync a marker in the class
/// triggers. Split from the spawn so tests can await it with a retired
/// scope and observe that nothing is sent.
async fn run_dirty_batch(
    client_clone: Arc<Client>,
    bits: Vec<DirtyBit>,
    wait_for_offline: bool,
    scope: crate::client::SyncScope,
    shutdown: wacore::runtime::ShutdownSignal,
) {
    let needs_resync = bits
        .iter()
        .any(|bit| bit.dirty_type == DirtyType::SyncdAppState);
    // Captured before the clean IQ: the post-clean resync's retirement
    // check reads this signal, because a planned retirement fires it
    // without bumping the generation the scope rebind below keys on.
    let attempt_signal = client_clone.connection_shutdown_signal();

    // Both cleans bind to the connection this batch was admitted on,
    // captured before any wait: a clean goes on that socket or not at
    // all, never on a replacement installed while the batch waited.
    let bound = crate::client::OwnedBoundConnection::capture(
        &client_clone,
        scope.generation(),
        shutdown.clone(),
    );

    // Groups/newsletter_metadata: wait for offline sync per WAWebHandleDirtyBits.
    if wait_for_offline {
        client_clone.wait_for_offline_delivery_end().await;
    }
    if client_clone.is_shutting_down() {
        return;
    }
    // The wait above can outlast the connection that asked for this,
    // and the report is keyed to the scope opened before it — so a
    // task that ran on the replacement socket would do the work only
    // to have it thrown away, taking the retry with it. Stop before
    // doing any.
    if let Err(lost) = client_clone.admits(scope) {
        debug!(target: "Client/AppState", "Dirty-bit task cancelled after the offline wait: {lost:?}");
        return;
    }

    // Groups bits refresh once before the class cleans, after the offline
    // wait and admission. A failed refresh withholds only the groups bits;
    // newsletter bits in the same class still clean. WA Web awaits
    // queryAndUpdateAllGroupMetadata under the same offline wait and only
    // then clears.
    let bits = if bits.iter().any(|bit| bit.dirty_type == DirtyType::Groups) {
        // One guard for both paths: a wait that timed out with the drain
        // still running has not reached the point Web refreshes at, and a
        // refresh that outlasted its connection must not clean on the
        // replacement socket. Other wait callers keep their
        // timeout-and-proceed shape; only this batch waits on.
        let mut bits = bits;
        if wait_for_offline
            && !client_clone
                .offline_sync_completed
                .load(std::sync::atomic::Ordering::Acquire)
        {
            // The bounded wait returned while the drain is still running,
            // possibly by waking on this connection's shutdown. Check the
            // captured signal before splitting anything off: a retired
            // connection must not clean on its replacement socket.
            if client_clone.is_shutting_down()
                || shutdown.is_fired()
                || client_clone.admits(scope).is_err()
            {
                return;
            }
            // Newsletter bits clean on their own now; the groups bits stay
            // in this Vec and this task, then wait for actual completion
            // instead of being dropped. A failed newsletter clean does not
            // drop the group work.
            let newsletter_bits: Vec<DirtyBit> = bits
                .extract_if(.., |bit| bit.dirty_type != DirtyType::Groups)
                .collect();
            if !newsletter_bits.is_empty() {
                // Independent of the completion wait below: an unanswered
                // newsletter clean must not hold the groups refresh and
                // clean behind its reply. The detached clean runs under
                // the same bound connection, so retirement stops it too,
                // and the groups bits stay out of it either way.
                match bound.clone() {
                    Some(bound) => {
                        let client2 = Arc::clone(&client_clone);
                        let runtime = client2.runtime.clone();
                        runtime
                            .spawn(Box::pin(async move {
                                let bound = bound.bind(&client2);
                                if let Err(e) = client2
                                    .clean_dirty_bits_batch_in_scope(newsletter_bits, &bound)
                                    .await
                                    && !client2.is_shutting_down()
                                {
                                    warn!("Failed to send clean dirty bits IQ: {e:?}");
                                }
                            }))
                            .detach();
                    }
                    None => {
                        warn!("Failed to send clean dirty bits IQ: not connected");
                    }
                }
            }
            if !wait_for_offline_completion(&client_clone, scope, &shutdown).await {
                return;
            }
        }
        let drained = !wait_for_offline
            || client_clone
                .offline_sync_completed
                .load(std::sync::atomic::Ordering::Acquire);
        let refreshed = drained
            && match client_clone
                .groups()
                .refresh_participating_groups(scope, &shutdown)
                .await
            {
                Ok(()) => true,
                Err(error) => {
                    if !client_clone.is_shutting_down() {
                        warn!(
                            "Groups dirty-bit refresh did not complete ({error}); leaving the groups bits dirty"
                        );
                    }
                    false
                }
            };
        if client_clone.is_shutting_down()
            || shutdown.is_fired()
            || client_clone.admits(scope).is_err()
        {
            return;
        }
        if refreshed {
            bits
        } else {
            bits.into_iter()
                .filter(|bit| bit.dirty_type != DirtyType::Groups)
                .collect()
        }
    } else {
        bits
    };

    let final_clean = match &bound {
        Some(bound) => {
            let bound = bound.bind(&client_clone);
            client_clone
                .clean_dirty_bits_batch_in_scope(bits, &bound)
                .await
        }
        None => Err(crate::request::IqError::NotConnected),
    };
    if let Err(e) = final_clean
        && !client_clone.is_shutting_down()
    {
        warn!("Failed to send clean dirty bits IQ: {e:?}");
    }

    // Rebound, not dropped. The server has already accepted the dirty
    // bit as clean, so it will not raise it again, and an ordinary
    // reconnect with a known push name runs no app-state bootstrap —
    // returning here would leave these collections stale until
    // something unrelated asked. The work carries over to the live
    // connection; only the retired generation's outcome would not.
    let mut scope = scope;
    if scope.rebind(
        client_clone
            .connection_generation
            .load(std::sync::atomic::Ordering::SeqCst),
    ) {
        debug!(
            target: "Client/AppState",
            "Dirty-bit resync rebinding after the clean IQ"
        );
    }

    if needs_resync {
        info!("syncd_app_state dirty -- re-syncing all app state collections");
        let requested = vec![
            WAPatchName::CriticalBlock,
            WAPatchName::CriticalUnblockLow,
            WAPatchName::RegularLow,
            WAPatchName::RegularHigh,
            WAPatchName::Regular,
        ];
        // Retired before the attempt even starts (the clean IQ above is
        // an await retirement can cross): the server already took the
        // dirty bit as clean, so the owed sync is retained quietly for
        // the replacement now instead of being dropped with the attempt.
        // A terminal client stops here, as everywhere below.
        if attempt_signal.is_fired() || client_clone.is_shutting_down() {
            if !client_clone.is_terminal() {
                retain_dirty_work_quietly(&client_clone, scope, &requested).await;
            }
            return;
        }
        let (outcome, error) = client_clone
            .sync_collections_batched_attempt(requested.clone(), scope)
            .await;
        // A reconnect during the batch moved the generation, or the
        // captured attempt signal fired without one: this outcome
        // belongs to the retired socket either way. Drop its
        // classification entirely and retain the owed work quietly on
        // the live connection instead. Same generation, signal quiet,
        // reports as before.
        let mut scope = scope;
        let moved = scope.rebind(
            client_clone
                .connection_generation
                .load(std::sync::atomic::Ordering::SeqCst),
        );
        if moved || attempt_signal.is_fired() {
            if !client_clone.is_terminal() {
                retain_dirty_work_quietly(&client_clone, scope, &requested).await;
            }
        } else if !client_clone.is_terminal() {
            // Reported unless the client is going away for good. A planned
            // reconnect used to drop this, which took the retry with it —
            // and the server already considers the dirty bit clean, so
            // nothing would ask again. The scheduler rebinds once the
            // replacement is live.
            client_clone.report_background_attempt(
                "app state re-sync after dirty notification",
                scope,
                crate::client::SyncSettles::JustTheCollections,
                &requested,
                (outcome, error),
            );
        }
    }
}

/// Wait for actual offline completion on the original connection, with no
/// further timeout. The listener is registered before each completion
/// check, so a completion that lands during the newsletter clean above is
/// seen by the check instead of being lost between waits. Retirement
/// (generation change or the captured shutdown signal) ends the wait.
#[inline(never)]
async fn wait_for_offline_completion(
    client: &Client,
    scope: crate::client::SyncScope,
    shutdown: &wacore::runtime::ShutdownSignal,
) -> bool {
    let nscope = crate::client::NotificationScope::new(scope.generation(), shutdown);
    loop {
        let listener = client.offline_sync_notifier.listen();
        if !nscope.is_current(client) {
            return false;
        }
        if client
            .offline_sync_completed
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return true;
        }
        let Some(()) = nscope.run(client, listener).await else {
            return false;
        };
    }
}

const WARNED_TOS: u8 = 1;
const WARNED_RECOVERY_NONCE: u8 = 2;

fn log_unsupported_capability(client: &Client, bit: u8, message: &'static str) {
    use std::sync::atomic::Ordering;

    // Capability support does not change on reconnect. Keep the first warning
    // for each Client's lifetime, then retain subsequent arrivals at DEBUG.
    // Only diagnostic bookkeeping is shared; no payload or state is published.
    let warned = &client.unsupported_ib_warnings;
    if warned.load(Ordering::Relaxed) & bit != 0 {
        debug!("{message}");
    } else if log::log_enabled!(log::Level::Warn) {
        // Do not spend the first warning while WARN is filtered out. A racing
        // caller may have warned since the load; fetch_or elects just one.
        if warned.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
            warn!("{message}; further occurrences for this client are logged at DEBUG");
        } else {
            debug!("{message}");
        }
    }
}

/// `<ib><client_expiration t=...>`: the server naming the date it expects to
/// stop accepting this build.
///
/// Recorded rather than acted on. The deadline is notice about the *build*, not
/// about this connection: the server keeps serving until the date arrives, and
/// what to do before then -- ship a newer version, alert an operator -- is the
/// consumer's call, not something this client can decide by disconnecting.
///
/// Stamped with the running version, because a deadline issued against one
/// build says nothing about the next.
async fn handle_client_expiration(client: &Arc<Client>, child: &wacore_binary::NodeRef<'_>) {
    // WA Web parses this as `attrIntRange(node, "t", 0, undefined)`: present
    // and non-negative, or a parse failure -- never silently absent. The
    // distinction matters here because an absent `t` is a withdrawal, so a
    // value we cannot read must not be mistaken for one and clear a deadline
    // the server never retracted. Read presence first, then the value.
    let raw = child.attrs().optional_string("t");
    let t = match raw.as_deref() {
        None => None,
        // `parse::<i64>` rejects a non-numeric value and one past `i64::MAX` in
        // one step; the sign check is WA Web's `min = 0`.
        Some(raw) => match raw.parse::<i64>() {
            Ok(t) if t >= 0 => Some(t),
            _ => {
                warn!(target: "Client/Ib", "client_expiration carried an unusable t={raw:?}; ignoring");
                return;
            }
        },
    };
    let snapshot = client.persistence_manager.get_device_snapshot();
    let version = (
        snapshot.app_version_primary,
        snapshot.app_version_secondary,
        snapshot.app_version_tertiary,
    );
    let decision = ServerClientExpiration::decide(
        snapshot.server_client_expiration.as_ref(),
        t,
        client.runtime.wall_time_secs(),
        version,
    );

    let (command, event) = match decision {
        ClientExpirationUpdate::Unchanged => {
            debug!(
                target: "Client/Ib",
                "client_expiration t={t:?} is not sooner than the deadline held; ignoring"
            );
            return;
        }
        ClientExpirationUpdate::Clear => {
            // Nothing held means nothing to withdraw, and an event announcing a
            // change that did not happen would be worse than silence.
            if snapshot.server_client_expiration.is_none() {
                return;
            }
            // A record left from an earlier build is dropped -- it describes a
            // build that is no longer running -- but silently: this build never
            // had a deadline, so it has nothing withdrawn from it.
            let applied = ServerClientExpiration::held_for(
                snapshot.server_client_expiration.as_ref(),
                version,
            )
            .is_some();
            if !applied {
                client
                    .persistence_manager
                    .process_command(DeviceCommand::SetServerClientExpiration(None))
                    .await;
                return;
            }
            info!(target: "Client/Ib", "server withdrew the client expiration deadline");
            (
                None,
                ClientExpirationChanged::builder()
                    .version(version)
                    .withdrawn(true)
                    .build(),
            )
        }
        ClientExpirationUpdate::Set(expiration) => {
            info!(
                target: "Client/Ib",
                "server set the client expiration deadline to {} for build {:?}",
                expiration.expires_at, expiration.version
            );
            let event = ClientExpirationChanged::builder()
                .expires_at(expiration.expires_at)
                .version(expiration.version)
                .withdrawn(false)
                .build();
            (Some(expiration), event)
        }
    };

    client
        .persistence_manager
        .process_command(DeviceCommand::SetServerClientExpiration(command))
        .await;
    client
        .core
        .event_bus
        .dispatch(Event::ClientExpirationChanged(event));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{TestEventCollector, create_test_client};
    use wacore_binary::builder::NodeBuilder;

    fn ib_with(child: wacore_binary::Node) -> wacore_binary::Node {
        NodeBuilder::new("ib").children([child]).build()
    }

    #[tokio::test]
    async fn known_unsupported_bulletins_are_not_reported_as_unknown() {
        if crate::test_utils::log_capture::delegated_to_child(
            "handlers::ib::tests::known_unsupported_bulletins_are_not_reported_as_unknown",
        ) {
            return;
        }
        let logs = crate::test_utils::log_capture::session();
        // Each client must announce each missing capability independently.
        for client_index in 0..2 {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            let collector = Arc::new(TestEventCollector::default());
            let _subscription = client.subscribe_handler(collector.clone());
            let snapshot = client.persistence_manager.get_device_snapshot();

            // Fictional values deliberately appear in attributes and content, so
            // dumping a bulletin in either a log or an event fails this test.
            for child in [
                NodeBuilder::new("recovery_nonce")
                    .attr("code", "synthetic-secret-code")
                    .attr("use_case", "547")
                    .bytes(b"synthetic-secret-body".to_vec())
                    .build(),
                NodeBuilder::new("recovery_nonce")
                    .attr("code", "synthetic-other-secret")
                    .attr("use_case", "999")
                    .build(),
                NodeBuilder::new("recovery_nonce").build(),
                NodeBuilder::new("tos")
                    .children([NodeBuilder::new("notice")
                        .attr("id", "synthetic-notice")
                        .build()])
                    .build(),
                NodeBuilder::new("tos").build(),
                NodeBuilder::new("sonar")
                    .attr("code", "synthetic-unknown-secret")
                    .build(),
                NodeBuilder::new("sonar").build(),
                NodeBuilder::new("unknown").build(),
            ] {
                let bulletin = NodeBuilder::new("ib")
                    .attr("id", "synthetic-ib")
                    .attr("from", "s.whatsapp.net")
                    .children([child])
                    .build();
                let node = crate::test_utils::node_to_owned_ref(&bulletin);
                // Even with enough addressing for an ACK, the dispatcher must
                // leave it unsent. Returning handled below also avoids a NACK.
                assert!(!client.should_ack(node.get()));
                let mut cancelled = false;
                assert!(IbHandler.handle(client.clone(), node, &mut cancelled).await);
                assert!(!cancelled);
            }

            let records = logs.records_for("whatsapp_rust::handlers::ib");
            let expected = vec![
                (log::Level::Warn, "Known ib child <recovery_nonce>: CTWA access-token nonce recovery is not implemented; further occurrences for this client are logged at DEBUG".into()),
                (log::Level::Debug, "Known ib child <recovery_nonce>: CTWA access-token nonce recovery is not implemented".into()),
                (log::Level::Debug, "Known ib child <recovery_nonce>: CTWA access-token nonce recovery is not implemented".into()),
                (log::Level::Warn, "Known ib child <tos>: local terms-of-service acceptance synchronization is not implemented; further occurrences for this client are logged at DEBUG".into()),
                (log::Level::Debug, "Known ib child <tos>: local terms-of-service acceptance synchronization is not implemented".into()),
                (log::Level::Warn, "Unhandled ib child: <sonar>".into()),
                (log::Level::Warn, "Unhandled ib child: <sonar>".into()),
                (log::Level::Warn, "Unhandled ib child: <unknown>".into()),
            ];
            assert_eq!(&records[client_index * expected.len()..], expected);

            assert!(
                collector.events().is_empty(),
                "no public nonce or acceptance event"
            );
            assert!(
                transport.sent().is_empty(),
                "IB requires no ACK; do not invent a ToS acceptance IQ"
            );
            assert!(
                Arc::ptr_eq(&snapshot, &client.persistence_manager.get_device_snapshot()),
                "unsupported bulletins must not mutate device state"
            );
        }
    }

    fn client_expiration(t: Option<i64>) -> wacore_binary::Node {
        let mut b = NodeBuilder::new("client_expiration");
        if let Some(t) = t {
            b = b.attr("t", t.to_string());
        }
        ib_with(b.build())
    }

    /// The stored deadline, read by borrowing from the cached snapshot rather
    /// than cloning the record out of it.
    fn stored_deadline(client: &Arc<Client>) -> Option<i64> {
        client
            .persistence_manager
            .get_device_snapshot()
            .server_client_expiration
            .as_ref()
            .map(|e| e.expires_at)
    }

    /// The deadline is persisted, not just announced: a consumer that restarts
    /// before the next `<ib>` still knows the build is being retired.
    #[tokio::test]
    async fn a_client_expiration_is_persisted_and_announced() {
        let client = create_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());

        let far = wacore::time::now_secs() as i64 + 90 * 86_400;
        handle_ib_impl(client.clone(), &client_expiration(Some(far)).as_node_ref()).await;

        let snapshot = client.persistence_manager.get_device_snapshot();
        let stored = snapshot
            .server_client_expiration
            .as_ref()
            .expect("deadline stored");
        assert_eq!(stored.expires_at, far);
        assert!(stored.applies_to((
            snapshot.app_version_primary,
            snapshot.app_version_secondary,
            snapshot.app_version_tertiary,
        )));

        assert!(collector.events().iter().any(|event| matches!(
            &**event,
            Event::ClientExpirationChanged(ClientExpirationChanged {
                expires_at: Some(t),
                withdrawn: false,
                ..
            }) if *t == far
        )));
    }

    /// A restatement that changes nothing must stay silent, or a consumer
    /// wired to alert on this event would alert on every reconnect.
    #[tokio::test]
    async fn an_unchanged_deadline_is_not_reannounced() {
        let client = create_test_client().await;
        let far = wacore::time::now_secs() as i64 + 90 * 86_400;
        handle_ib_impl(client.clone(), &client_expiration(Some(far)).as_node_ref()).await;

        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());
        handle_ib_impl(client.clone(), &client_expiration(Some(far)).as_node_ref()).await;

        assert!(
            !collector
                .events()
                .iter()
                .any(|e| matches!(&**e, Event::ClientExpirationChanged(_))),
            "restating the same deadline must not dispatch"
        );
        assert_eq!(stored_deadline(&client), Some(far));
    }

    /// `<client_expiration>` with no `t` retracts the deadline.
    #[tokio::test]
    async fn a_missing_t_withdraws_the_deadline() {
        let client = create_test_client().await;
        let far = wacore::time::now_secs() as i64 + 90 * 86_400;
        handle_ib_impl(client.clone(), &client_expiration(Some(far)).as_node_ref()).await;

        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());
        handle_ib_impl(client.clone(), &client_expiration(None).as_node_ref()).await;

        assert!(stored_deadline(&client).is_none());
        assert!(collector.events().iter().any(|event| matches!(
            &**event,
            Event::ClientExpirationChanged(ClientExpirationChanged {
                expires_at: None,
                withdrawn: true,
                ..
            })
        )));
    }

    /// Nothing held means nothing to withdraw, so the common case -- a server
    /// that never set a deadline -- announces nothing.
    #[tokio::test]
    async fn withdrawing_a_deadline_never_held_is_silent() {
        let client = create_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());

        handle_ib_impl(client.clone(), &client_expiration(None).as_node_ref()).await;

        assert!(stored_deadline(&client).is_none());
        assert!(
            !collector
                .events()
                .iter()
                .any(|e| matches!(&**e, Event::ClientExpirationChanged(_)))
        );
    }

    /// A `t` we cannot read is not a withdrawal. Treating it as one would let
    /// a malformed or out-of-range value clear a deadline the server never
    /// retracted.
    #[tokio::test]
    async fn an_unusable_t_leaves_the_deadline_alone() {
        let client = create_test_client().await;
        let far = wacore::time::now_secs() as i64 + 90 * 86_400;
        handle_ib_impl(client.clone(), &client_expiration(Some(far)).as_node_ref()).await;

        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());

        for bad in ["9223372036854775808", "-1", "soon", ""] {
            let node = ib_with(NodeBuilder::new("client_expiration").attr("t", bad).build());
            handle_ib_impl(client.clone(), &node.as_node_ref()).await;
            assert_eq!(
                stored_deadline(&client),
                Some(far),
                "t={bad:?} must not disturb the stored deadline"
            );
        }
        assert!(
            !collector
                .events()
                .iter()
                .any(|e| matches!(&**e, Event::ClientExpirationChanged(_))),
            "an unusable t announces nothing"
        );
    }

    fn dirty_ib(markers: &[(&str, &str)]) -> wacore_binary::Node {
        NodeBuilder::new("ib")
            .children(
                markers
                    .iter()
                    .map(|(ty, ts)| {
                        NodeBuilder::new("dirty")
                            .attr("type", *ty)
                            .attr("timestamp", *ts)
                            .build()
                    })
                    .collect::<Vec<_>>(),
            )
            .build()
    }

    fn sent_iq_id(node: &wacore_binary::OwnedNodeRef) -> String {
        node.get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned()
    }

    /// Decodes the dirty clean IQ at `index`, answers it with a result, and
    /// returns its `(type, timestamp)` children in wire order.
    async fn answer_clean_iq(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
    ) -> Vec<(String, Option<String>)> {
        let frame = crate::test_utils::decode_sent_iq(transport, index).await;
        let node = frame.get();
        assert_eq!(node.tag.as_ref(), "iq");
        let mut attrs = node.attrs();
        assert_eq!(
            attrs.optional_string("xmlns").as_deref(),
            Some("urn:xmpp:whatsapp:dirty")
        );
        assert_eq!(attrs.optional_string("type").as_deref(), Some("set"));
        let id = sent_iq_id(&frame);
        let children = node.children().expect("clean IQ children");
        let mut cleaned = Vec::with_capacity(children.len());
        for clean in children.iter() {
            assert_eq!(clean.tag.as_ref(), "clean");
            let mut clean_attrs = clean.attrs();
            cleaned.push((
                clean_attrs
                    .optional_string("type")
                    .expect("clean type")
                    .into_owned(),
                clean_attrs
                    .optional_string("timestamp")
                    .map(|s| s.into_owned()),
            ));
        }
        let result = NodeBuilder::new("iq").attr("type", "result").build();
        crate::test_utils::answer_iq(client, &id, &result).await;
        cleaned
    }

    /// One bulletin with markers from both barrier classes costs one grouped
    /// clean per class, not one per marker. The immediate class cleans and
    /// starts its app-state resync without waiting for offline delivery end,
    /// so a delayed groups or newsletter bit cannot park unrelated app-state
    /// progress behind the drain. The waiting class cleans grouped only
    /// after offline end. Each marker still dispatches its own event.
    #[tokio::test]
    async fn mixed_bulletin_cleans_by_barrier_class_without_delaying_app_state() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client.enter_drain_mode_for_tests();
        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());

        let node = dirty_ib(&[
            ("groups", "1725000201"),
            ("syncd_app_state", "1725000202"),
            ("account_sync", "1725000203"),
            ("newsletter_metadata", "1725000204"),
        ]);
        handle_ib_impl(client.clone(), &node.as_node_ref()).await;

        let events: Vec<(String, Option<u64>)> = collector
            .events()
            .iter()
            .filter_map(|event| match event.as_ref() {
                Event::DirtyState(state) => {
                    Some((state.dirty_type.as_str().to_string(), state.timestamp))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            events,
            vec![
                ("groups".to_string(), Some(1725000201)),
                ("syncd_app_state".to_string(), Some(1725000202)),
                ("account_sync".to_string(), Some(1725000203)),
                ("newsletter_metadata".to_string(), Some(1725000204)),
            ],
            "one DirtyState event per marker, in bulletin order"
        );

        // Frame 0 is the immediate class clean, sent without any offline wait.
        crate::test_utils::poll_until("immediate clean frame", || transport.sent_count() >= 1)
            .await;
        let cleaned = answer_clean_iq(&client, &transport, 0).await;
        assert_eq!(
            cleaned,
            vec![
                (
                    "syncd_app_state".to_string(),
                    Some("1725000202".to_string())
                ),
                ("account_sync".to_string(), Some("1725000203".to_string())),
            ]
        );

        // The syncd resync starts next, still before offline delivery end.
        crate::test_utils::poll_until("app-state resync frame", || transport.sent_count() >= 2)
            .await;
        let resync_frame = crate::test_utils::decode_sent_iq(&transport, 1).await;
        assert_eq!(
            resync_frame
                .get()
                .attrs()
                .optional_string("xmlns")
                .as_deref(),
            Some("w:sync:app:state"),
            "the frame after the immediate clean is the app-state batch sync"
        );

        client.complete_offline_sync(0).await;
        // The waiting class refreshes groups once before it cleans.
        crate::test_utils::poll_until("groups refresh frame", || transport.sent_count() >= 3).await;
        let refresh_frame = crate::test_utils::decode_sent_iq(&transport, 2).await;
        assert_eq!(
            refresh_frame
                .get()
                .attrs()
                .optional_string("xmlns")
                .as_deref(),
            Some("w:g2"),
            "the frame after offline end is the groups refresh"
        );
        crate::test_utils::answer_iq(
            &client,
            &sent_iq_id(&refresh_frame),
            &refresh_groups_result(&sent_iq_id(&refresh_frame), vec![]),
        )
        .await;

        crate::test_utils::poll_until("waiting clean frame", || transport.sent_count() >= 4).await;
        let cleaned = answer_clean_iq(&client, &transport, 3).await;
        assert_eq!(
            cleaned,
            vec![
                ("groups".to_string(), Some("1725000201".to_string())),
                (
                    "newsletter_metadata".to_string(),
                    Some("1725000204".to_string())
                ),
            ],
            "the waiting class cleans as one grouped IQ after the refresh"
        );
        assert_eq!(
            transport.sent_count(),
            4,
            "two cleans, one resync frame, and one refresh frame in total"
        );
        client.signal_shutdown_sync();
    }

    /// A failed grouped clean does not strand the syncd resync: the batch
    /// still runs and reports through the background scheduler, as the
    /// per-bit path did after a failed single-bit clean.
    #[tokio::test]
    async fn failed_grouped_clean_still_resyncs_syncd_app_state() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client.enter_live_mode_for_tests();

        let node = dirty_ib(&[
            ("syncd_app_state", "1725000211"),
            ("account_sync", "1725000212"),
        ]);
        handle_ib_impl(client.clone(), &node.as_node_ref()).await;

        crate::test_utils::poll_until("clean frame", || transport.sent_count() >= 1).await;
        let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let error_response = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", sent_iq_id(&frame))
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "synthetic failure")
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &sent_iq_id(&frame), &error_response).await;

        crate::test_utils::poll_until("resync frame after failed clean", || {
            transport.sent_count() >= 2
        })
        .await;
        let resync_frame = crate::test_utils::decode_sent_iq(&transport, 1).await;
        {
            let sent = resync_frame.get();
            let mut attrs = sent.attrs();
            assert_eq!(
                attrs.optional_string("xmlns").as_deref(),
                Some("w:sync:app:state"),
                "the frame after the failed clean is the app-state batch sync"
            );
            assert_eq!(attrs.optional_string("type").as_deref(), Some("set"));
            let sync = sent.get_optional_child("sync").expect("sync payload");
            let mut names: Vec<String> = sync
                .get_children_by_tag("collection")
                .map(|collection| {
                    collection
                        .attrs()
                        .optional_string("name")
                        .expect("collection name")
                        .into_owned()
                })
                .collect();
            names.sort();
            assert_eq!(
                names,
                vec![
                    "critical_block".to_string(),
                    "critical_unblock_low".to_string(),
                    "regular".to_string(),
                    "regular_high".to_string(),
                    "regular_low".to_string(),
                ],
                "the resync asks for every app-state collection"
            );
        }
        let batch_response = crate::client::batch_result(
            &sent_iq_id(&resync_frame),
            &[
                ("critical_block", None),
                ("critical_unblock_low", None),
                ("regular", None),
                ("regular_high", None),
                ("regular_low", None),
            ],
        );
        crate::test_utils::answer_iq(&client, &sent_iq_id(&resync_frame), &batch_response).await;
        client.signal_shutdown_sync();
    }

    /// A worker carrying a retired scope sends nothing in either class. The
    /// worker future is awaited directly, so its completion is the signal:
    /// no polling for frames that must not appear.
    #[tokio::test]
    async fn dirty_batch_with_retired_scope_sends_nothing() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_drain_mode_for_tests();

        let scope = client.sync_scope(None);
        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        client.set_generation_for_test(generation + 1, std::sync::atomic::Ordering::SeqCst);
        client.complete_offline_sync(0).await;

        let shutdown = client.connection_shutdown_signal();
        run_dirty_batch(
            client.clone(),
            vec![DirtyBit::with_timestamp(DirtyType::Groups, 1725000221)],
            true,
            scope,
            shutdown.clone(),
        )
        .await;
        run_dirty_batch(
            client.clone(),
            vec![DirtyBit::with_timestamp(DirtyType::AccountSync, 1725000222)],
            false,
            scope,
            shutdown,
        )
        .await;

        assert_eq!(
            transport.sent_count(),
            0,
            "a retired scope sends no clean in either class"
        );
        client.signal_shutdown_sync();
    }

    /// One dirty batch against a scripted transport: the clean IQ answers
    /// at once, the sync IQ answer is held until `release_sync` permits it.
    async fn dirty_batch_fixture() -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Arc<tokio::sync::Semaphore>,
        crate::test_utils::AppStateFailureRecorder,
        crate::types::events::Subscription,
    ) {
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime(
            crate::test_utils::create_test_backend().await,
            Arc::new(crate::runtime_impl::TokioRuntime),
        )
        .await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let recorder = crate::test_utils::AppStateFailureRecorder::default();
        let subscription = recorder.subscribe(&client);
        let answers = Arc::new(tokio::sync::Semaphore::new(0));
        (client, transport, answers, recorder, subscription)
    }

    fn spawn_dirty_server(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        sync_code: &'static str,
        sync_backoff: Option<&'static str>,
        answers: Arc<tokio::sync::Semaphore>,
    ) -> tokio::task::JoinHandle<()> {
        let client = Arc::clone(client);
        let transport = Arc::clone(transport);
        tokio::spawn(async move {
            let mut frame = 0usize;
            loop {
                let node = crate::test_utils::decode_sent_iq(&transport, frame).await;
                let node = node.get().to_owned();
                let id = node
                    .attrs()
                    .optional_string("id")
                    .expect("every IQ carries an id")
                    .into_owned();
                let response = if frame == 0 {
                    NodeBuilder::new("iq")
                        .attr("type", "result")
                        .attr("id", &id)
                        .attr("from", "s.whatsapp.net")
                        .build()
                } else if frame == 1 {
                    answers
                        .clone()
                        .acquire_owned()
                        .await
                        .expect("answer gate is never closed")
                        .forget();
                    let mut error = NodeBuilder::new("error")
                        .attr("code", sync_code)
                        .attr("text", "global");
                    if let Some(backoff) = sync_backoff {
                        error = error.attr("backoff", backoff);
                    }
                    NodeBuilder::new("iq")
                        .attr("type", "error")
                        .attr("id", &id)
                        .attr("from", "s.whatsapp.net")
                        .children([error.build()])
                        .build()
                } else {
                    let collections: Vec<_> = node
                        .get_optional_child("sync")
                        .expect("sync child")
                        .get_children_by_tag("collection")
                        .map(|collection| {
                            NodeBuilder::new("collection")
                                .attr(
                                    "name",
                                    collection
                                        .attrs()
                                        .optional_string("name")
                                        .expect("every collection is named")
                                        .into_owned(),
                                )
                                .build()
                        })
                        .collect();
                    NodeBuilder::new("iq")
                        .attr("type", "result")
                        .attr("id", &id)
                        .attr("from", "s.whatsapp.net")
                        .children([NodeBuilder::new("sync").children(collections).build()])
                        .build()
                };
                // A bound send whose connection signal fired drops its
                // waiter before the held answer is released. The atomic
                // optional answer skips it instead of panicking this
                // server task, so later recovery frames still answer.
                crate::test_utils::answer_iq_if_waiting(&client, &id, &response).await;
                frame += 1;
            }
        })
    }

    fn syncd_dirty_node() -> wacore_binary::Node {
        NodeBuilder::new("ib")
            .children([NodeBuilder::new("dirty")
                .attr("type", "syncd_app_state")
                .build()])
            .build()
    }

    async fn retire_generation(client: &Client) {
        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        client.set_generation_for_test(generation + 1, std::sync::atomic::Ordering::SeqCst);
        client
            .authenticated_generation
            .store(generation + 1, std::sync::atomic::Ordering::SeqCst);
    }

    /// A global 400 that lands after the generation moved belongs to the
    /// retired socket. It publishes no fatal event on the replacement, and
    /// the owed work is scheduled there as ordinary recovery.
    #[tokio::test]
    async fn dirty_sync_fatal_after_generation_change_schedules_recovery_without_event() {
        let (client, transport, answers, recorder, _subscription) = dirty_batch_fixture().await;
        let server = spawn_dirty_server(&client, &transport, "400", None, Arc::clone(&answers));

        let node = syncd_dirty_node();
        handle_ib_impl(client.clone(), &node.as_node_ref()).await;
        crate::test_utils::poll_until("the sync IQ", || transport.sent().len() >= 2).await;

        retire_generation(&client).await;
        answers.add_permits(1);

        // Ordinary recovery fetches on the replacement after its budget sleep.
        crate::test_utils::poll_until("the recovery IQ", || transport.sent().len() >= 3).await;
        assert!(
            recorder.records().is_empty(),
            "the stale fatal must not publish on the new generation: {:?}",
            recorder.records()
        );
        server.abort();
    }

    /// The stale-classification twin for a retryable answer with a large
    /// hint: no floor crosses the generation boundary either.
    #[tokio::test]
    async fn dirty_sync_backoff_after_generation_change_schedules_without_floor() {
        let (client, transport, answers, recorder, _subscription) = dirty_batch_fixture().await;
        let server = spawn_dirty_server(
            &client,
            &transport,
            "503",
            Some("3600"),
            Arc::clone(&answers),
        );

        let node = syncd_dirty_node();
        handle_ib_impl(client.clone(), &node.as_node_ref()).await;
        crate::test_utils::poll_until("the sync IQ", || transport.sent().len() >= 2).await;

        retire_generation(&client).await;
        answers.add_permits(1);

        crate::test_utils::poll_until("the recovery IQ", || transport.sent().len() >= 3).await;
        assert!(recorder.records().is_empty());
        server.abort();
    }

    /// Same-generation control: the fatal publishes as before.
    #[tokio::test]
    async fn dirty_sync_fatal_same_generation_still_publishes() {
        let (client, transport, answers, recorder, _subscription) = dirty_batch_fixture().await;
        let server = spawn_dirty_server(&client, &transport, "400", None, Arc::clone(&answers));

        let node = syncd_dirty_node();
        handle_ib_impl(client.clone(), &node.as_node_ref()).await;
        crate::test_utils::poll_until("the sync IQ", || transport.sent().len() >= 2).await;
        answers.add_permits(1);

        crate::test_utils::poll_until("the fatal dispatch", || !recorder.records().is_empty())
            .await;
        assert_eq!(recorder.records()[0].fatal.len(), 5);
        server.abort();
    }

    /// Same-generation shutdown race: a ready 400 lands after the captured
    /// shutdown signal fired, with no generation change. The fatal belongs
    /// to the retiring socket, so it publishes nothing, and the unfinished
    /// work is retained quietly for the replacement instead of dropped.
    /// The recovery frame and the persisted version are the completion
    /// witnesses the batch task ran to its end.
    #[tokio::test]
    async fn dirty_sync_fatal_after_shutdown_retains_quietly_without_publishing() {
        dirty_shutdown_scenario(true).await;
    }

    /// Cancellation ordering: retirement fires before the answer is
    /// released, so the send may return a cancellation instead of the
    /// fatal outcome. The dirty worker still retains the work quietly.
    #[tokio::test]
    async fn dirty_sync_cancelled_by_shutdown_before_answer_recovers_quietly() {
        dirty_shutdown_scenario(false).await;
    }

    async fn dirty_shutdown_scenario(answer_first: bool) {
        let runtime = crate::test_utils::GatedSleepRuntime::new();
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime(
            crate::test_utils::create_test_backend().await,
            runtime.clone(),
        )
        .await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let recorder = crate::test_utils::AppStateFailureRecorder::default();
        let _subscription = recorder.subscribe(&client);
        let answers = Arc::new(tokio::sync::Semaphore::new(0));
        let server = spawn_dirty_server(&client, &transport, "400", None, Arc::clone(&answers));
        // The gate parks the worker after the 400 is classified and
        // before the dirty worker decides what to do with it. Firing
        // retirement while it is parked proves the answer was received
        // before the signal, with no reliance on task scheduling.
        let gate = crate::client::FatalSyncOutcomeGate::new();
        if answer_first {
            client.install_fatal_sync_outcome_gate_for_test(Arc::clone(&gate));
        }

        let node = syncd_dirty_node();
        handle_ib_impl(client.clone(), &node.as_node_ref()).await;
        crate::test_utils::poll_until("the sync IQ", || transport.sent().len() >= 2).await;
        runtime.arm_next_sleep();
        if answer_first {
            answers.add_permits(1);
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                gate.wait_until_classified(),
            )
            .await
            .expect("the 400 must be classified behind the gate");
            assert!(
                recorder.records().is_empty(),
                "nothing publishes while the caller decision is parked: {:?}",
                recorder.records()
            );
            client.notify_connection_shutdown();
            gate.release_worker();
        } else {
            client.notify_connection_shutdown();
            answers.add_permits(1);
        }

        // The retained work registers a fresh scheduler: its gated
        // budget sleep is the witness the batch task processed the
        // racing 400 and handed the work over instead of publishing it.
        crate::test_utils::poll_until("the retained scheduler budget sleep", || {
            runtime.recorded_len() > 0
        })
        .await;
        assert_eq!(runtime.recorded(), vec![std::time::Duration::from_secs(1)]);
        assert!(
            recorder.records().is_empty(),
            "a fatal that lands after shutdown is retained quietly, not published: {:?}",
            recorder.records()
        );
        retire_generation(&client).await;
        client.reset_connection_shutdown();
        runtime.release(1);
        crate::test_utils::poll_until("the quietly retained recovery IQ", || {
            transport.sent().len() >= 3
        })
        .await;
        assert!(
            recorder.records().is_empty(),
            "a fatal that lands after shutdown is retained quietly, not published: {:?}",
            recorder.records()
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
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
        .expect("the retained recovery must persist a version");
        assert!(
            recorder.records().is_empty(),
            "quiet retention publishes nothing at any point: {:?}",
            recorder.records()
        );
        server.abort();
    }

    use wacore_binary::Jid;

    fn refresh_full_group_node(group: &Jid, participants: &[Jid]) -> wacore_binary::Node {
        NodeBuilder::new("group")
            .attr("id", group.to_string())
            .attr("subject", "Synthetic group")
            .children(
                participants
                    .iter()
                    .map(|participant| {
                        NodeBuilder::new("participant")
                            .attr("jid", participant.to_string())
                            .build()
                    })
                    .collect::<Vec<_>>(),
            )
            .build()
    }

    fn refresh_groups_result(id: &str, children: Vec<wacore_binary::Node>) -> wacore_binary::Node {
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", id)
            .attr(
                "from",
                Jid::new("", wacore_binary::Server::Group).to_string(),
            )
            .children([NodeBuilder::new("groups").children(children).build()])
            .build()
    }

    async fn refresh_cached_participants(client: &Arc<Client>, group: &Jid) -> Option<Vec<Jid>> {
        client
            .get_group_cache()
            .get(group)
            .await
            .map(|info| info.participants.clone())
    }

    fn spawn_groups_batch(
        client: &Arc<Client>,
        bits: Vec<DirtyBit>,
    ) -> tokio::task::JoinHandle<()> {
        crate::test_utils::authenticate_iq_test_client(client);
        let scope = client.sync_scope(None);
        let client = Arc::clone(client);
        let shutdown = client.connection_shutdown_signal();
        tokio::spawn(run_dirty_batch(client, bits, true, scope, shutdown))
    }

    #[tokio::test]
    async fn groups_bit_refreshes_roster_before_the_grouped_clean() {
        use crate::store::release::tests::ProbeBackend;
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let (mut probe, _) = ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "put_group_metadata";
        probe.gate_once = true;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000201@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000202"), Jid::pn("1555000203")];
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![Jid::pn("1555000201")],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let node = dirty_ib(&[("groups", "1725000201")]);
        handle_ib_impl(client.clone(), &node.as_node_ref()).await;

        let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(
            frame.get().attrs().optional_string("xmlns").as_deref(),
            Some("w:g2"),
            "the first frame is the refresh, not the clean"
        );
        crate::test_utils::answer_iq(
            &client,
            &sent_iq_id(&frame),
            &refresh_groups_result(
                &sent_iq_id(&frame),
                vec![refresh_full_group_node(&group, &members)],
            ),
        )
        .await;

        // The roster write is parked in the backend. No clean frame may
        // reach the wire while persistence is still blocked.
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("the roster write reaches the gated backend")
            .unwrap();
        assert_eq!(
            transport.sent_count(),
            1,
            "no clean frame is sent while the roster write is blocked"
        );
        release_tx.send(()).await.unwrap();

        crate::test_utils::poll_until("clean frame after the roster write", || {
            transport.sent_count() >= 2
        })
        .await;
        assert!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .is_some(),
            "the refreshed roster is persisted before the clean frame"
        );
        let cleaned = answer_clean_iq(&client, &transport, 1).await;
        assert_eq!(
            cleaned,
            vec![("groups".to_string(), Some("1725000201".to_string()))]
        );
        assert_eq!(
            refresh_cached_participants(&client, &group).await,
            Some(members),
            "the clean follows the published roster"
        );
        assert_eq!(transport.sent_count(), 2);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn repeated_groups_markers_clean_together_after_one_refresh() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000210@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000341")];

        let node = dirty_ib(&[("groups", "1725000201"), ("groups", "1725000999")]);
        handle_ib_impl(client.clone(), &node.as_node_ref()).await;

        let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(
            frame.get().attrs().optional_string("xmlns").as_deref(),
            Some("w:g2")
        );
        crate::test_utils::answer_iq(
            &client,
            &sent_iq_id(&frame),
            &refresh_groups_result(
                &sent_iq_id(&frame),
                vec![refresh_full_group_node(&group, &members)],
            ),
        )
        .await;

        let cleaned = answer_clean_iq(&client, &transport, 1).await;
        assert_eq!(
            cleaned,
            vec![
                ("groups".to_string(), Some("1725000201".to_string())),
                ("groups".to_string(), Some("1725000999".to_string())),
            ],
            "one grouped clean carries both timestamps after one refresh"
        );
        assert_eq!(transport.sent_count(), 2, "one refresh IQ and one clean IQ");
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn failed_groups_refresh_withholds_only_the_groups_bit() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000202@g.us".parse().unwrap();
        let stale_member = Jid::pn("1555000211");
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![stale_member.clone()],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let node = dirty_ib(&[
            ("groups", "1725000201"),
            ("newsletter_metadata", "1725000204"),
        ]);
        handle_ib_impl(client.clone(), &node.as_node_ref()).await;

        let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(
            frame.get().attrs().optional_string("xmlns").as_deref(),
            Some("w:g2")
        );
        let error_response = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", sent_iq_id(&frame))
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "synthetic failure")
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &sent_iq_id(&frame), &error_response).await;

        let cleaned = answer_clean_iq(&client, &transport, 1).await;
        assert_eq!(
            cleaned,
            vec![(
                "newsletter_metadata".to_string(),
                Some("1725000204".to_string())
            )],
            "the newsletter bit still cleans; the groups bit stays dirty"
        );
        assert_eq!(
            refresh_cached_participants(&client, &group).await,
            Some(vec![stale_member]),
            "the stale roster stays untouched"
        );
        assert_eq!(transport.sent_count(), 2);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn groups_only_batch_is_not_cleaned_when_the_refresh_iq_fails() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();

        let task = spawn_groups_batch(
            &client,
            vec![DirtyBit::with_timestamp(DirtyType::Groups, 1725000201)],
        );
        let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let error_response = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", sent_iq_id(&frame))
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "synthetic failure")
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &sent_iq_id(&frame), &error_response).await;

        task.await.unwrap();
        assert_eq!(
            transport.sent_count(),
            1,
            "no clean follows a failed refresh"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn retired_connection_parked_on_the_group_lane_cleans_nothing() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000209@g.us".parse().unwrap();
        let stale_member = Jid::pn("1555000291");
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![stale_member.clone()],
                    AddressingMode::Pn,
                )),
            )
            .await;

        // Hold the group lane so the refresh parks on it deterministically.
        let held = client.lock_group_metadata(&group).await;
        let lane = client
            .group_distribution_locks
            .get(&group)
            .await
            .expect("lane exists under the held guard");
        let baseline = Arc::strong_count(&lane);

        let task = spawn_groups_batch(
            &client,
            vec![
                DirtyBit::with_timestamp(DirtyType::Groups, 1725000201),
                DirtyBit::with_timestamp(DirtyType::NewsletterMetadata, 1725000204),
            ],
        );
        let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(
            frame.get().attrs().optional_string("xmlns").as_deref(),
            Some("w:g2")
        );
        crate::test_utils::answer_iq(
            &client,
            &sent_iq_id(&frame),
            &refresh_groups_result(
                &sent_iq_id(&frame),
                vec![refresh_full_group_node(&group, &[Jid::pn("1555000292")])],
            ),
        )
        .await;
        crate::test_utils::wait_for_lock_waiter(&lane, baseline).await;

        client
            .connection_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        drop(held);

        task.await.unwrap();
        assert_eq!(
            refresh_cached_participants(&client, &group).await,
            Some(vec![stale_member]),
            "a retired connection publishes nothing"
        );
        assert_eq!(
            transport.sent_count(),
            1,
            "a retired scope cleans neither bit"
        );
        client.signal_shutdown_sync();
    }

    /// Same parking as the generation case, but retirement arrives only
    /// through the per-connection shutdown signal: generation unchanged,
    /// no disconnect flags. The parked lane wait must cancel promptly
    /// without the lane ever being released.
    #[tokio::test]
    async fn shutdown_signal_parked_on_the_group_lane_exits_without_release() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000211@g.us".parse().unwrap();
        let stale_member = Jid::pn("1555000371");
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![stale_member.clone()],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let held = client.lock_group_metadata(&group).await;
        let lane = client
            .group_distribution_locks
            .get(&group)
            .await
            .expect("lane exists under the held guard");
        let baseline = Arc::strong_count(&lane);

        let task = spawn_groups_batch(
            &client,
            vec![
                DirtyBit::with_timestamp(DirtyType::Groups, 1725000201),
                DirtyBit::with_timestamp(DirtyType::NewsletterMetadata, 1725000204),
            ],
        );
        let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(
            frame.get().attrs().optional_string("xmlns").as_deref(),
            Some("w:g2")
        );
        crate::test_utils::answer_iq(
            &client,
            &sent_iq_id(&frame),
            &refresh_groups_result(
                &sent_iq_id(&frame),
                vec![refresh_full_group_node(&group, &[Jid::pn("1555000372")])],
            ),
        )
        .await;
        crate::test_utils::wait_for_lock_waiter(&lane, baseline).await;

        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        client.notify_connection_shutdown();
        assert_eq!(
            client
                .connection_generation
                .load(std::sync::atomic::Ordering::SeqCst),
            generation,
            "signal-only retirement leaves the generation unchanged"
        );

        // The lane is still held here: completion proves the wait itself
        // cancelled instead of publishing after a later release.
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("parked lane wait cancels on the shutdown signal")
            .unwrap();
        assert_eq!(
            refresh_cached_participants(&client, &group).await,
            Some(vec![stale_member]),
            "the retired answer is not published"
        );
        assert_eq!(transport.sent_count(), 1, "neither bit cleans");
        drop(held);
        client.signal_shutdown_sync();
    }

    /// Answers the empty refresh at `refresh_index` and then the grouped
    /// clean right after it, returning the clean children.
    async fn answer_refresh_then_groups_clean(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        refresh_index: usize,
    ) -> Vec<(String, Option<String>)> {
        let frame = crate::test_utils::decode_sent_iq(transport, refresh_index).await;
        assert_eq!(
            frame.get().attrs().optional_string("xmlns").as_deref(),
            Some("w:g2"),
            "frame {refresh_index} is the groups refresh"
        );
        crate::test_utils::answer_iq(
            client,
            &sent_iq_id(&frame),
            &refresh_groups_result(&sent_iq_id(&frame), vec![]),
        )
        .await;
        answer_clean_iq(client, transport, refresh_index + 1).await
    }

    /// The still-draining timeout path on a virtual clock: the 60-second
    /// wait elapses with the drain incomplete, so the newsletter bit cleans
    /// on its own while the groups bit is kept in the same task. When the
    /// drain later completes, the task refreshes once and cleans groups
    /// with their original timestamp.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn waiting_batch_splits_newsletter_on_timeout_then_refreshes_groups() {
        let (client, transport) = crate::test_utils::create_iq_test_client_with_backend(
            crate::test_utils::create_test_backend().await,
        )
        .await;
        client.enter_drain_mode_for_tests();

        let listeners_before = client.offline_sync_notifier.total_listeners();
        let task = spawn_groups_batch(
            &client,
            vec![
                DirtyBit::with_timestamp(DirtyType::Groups, 1725000201),
                DirtyBit::with_timestamp(DirtyType::NewsletterMetadata, 1725000204),
            ],
        );
        // The waiting batch subscribes to offline completion before it
        // parks; only then is the virtual clock free to jump the full wait.
        crate::test_utils::poll_until("offline wait registered", || {
            client.offline_sync_notifier.total_listeners() > listeners_before
        })
        .await;
        tokio::time::advance(std::time::Duration::from_secs(61)).await;
        let cleaned = answer_clean_iq(&client, &transport, 0).await;
        assert_eq!(
            cleaned,
            vec![(
                "newsletter_metadata".to_string(),
                Some("1725000204".to_string())
            )],
            "only the newsletter bit cleans after a still-draining timeout"
        );

        client.complete_offline_sync(0).await;
        crate::test_utils::poll_until("groups refresh after completion", || {
            transport.sent_count() >= 2
        })
        .await;
        let cleaned = answer_refresh_then_groups_clean(&client, &transport, 1).await;
        assert_eq!(
            cleaned,
            vec![("groups".to_string(), Some("1725000201".to_string()))],
            "groups clean once, with the original timestamp, no duplicate newsletter"
        );
        task.await.unwrap();
        assert_eq!(transport.sent_count(), 3);
        client.signal_shutdown_sync();
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn waiting_groups_only_batch_refreshes_after_late_completion() {
        let (client, transport) = crate::test_utils::create_iq_test_client_with_backend(
            crate::test_utils::create_test_backend().await,
        )
        .await;
        client.enter_drain_mode_for_tests();

        let listeners_before = client.offline_sync_notifier.total_listeners();
        let task = spawn_groups_batch(
            &client,
            vec![DirtyBit::with_timestamp(DirtyType::Groups, 1725000201)],
        );
        crate::test_utils::poll_until("offline wait registered", || {
            client.offline_sync_notifier.total_listeners() > listeners_before
        })
        .await;
        tokio::time::advance(std::time::Duration::from_secs(61)).await;
        // The bounded wait timed out with the drain still running: the
        // groups-only batch must be parked in the extended wait, with
        // no refresh sent early.
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            transport.sent_count(),
            0,
            "no groups traffic before offline completion"
        );
        client.complete_offline_sync(0).await;
        crate::test_utils::poll_until("groups refresh after completion", || {
            transport.sent_count() >= 1
        })
        .await;
        let cleaned = answer_refresh_then_groups_clean(&client, &transport, 0).await;
        assert_eq!(
            cleaned,
            vec![("groups".to_string(), Some("1725000201".to_string()))]
        );
        task.await.unwrap();
        assert_eq!(transport.sent_count(), 2);
        client.signal_shutdown_sync();
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn waiting_batch_retirement_during_extended_wait_sends_no_groups_traffic() {
        let (client, transport) = crate::test_utils::create_iq_test_client_with_backend(
            crate::test_utils::create_test_backend().await,
        )
        .await;
        client.enter_drain_mode_for_tests();

        let listeners_before = client.offline_sync_notifier.total_listeners();
        let task = spawn_groups_batch(
            &client,
            vec![
                DirtyBit::with_timestamp(DirtyType::Groups, 1725000201),
                DirtyBit::with_timestamp(DirtyType::NewsletterMetadata, 1725000204),
            ],
        );
        crate::test_utils::poll_until("offline wait registered", || {
            client.offline_sync_notifier.total_listeners() > listeners_before
        })
        .await;
        tokio::time::advance(std::time::Duration::from_secs(61)).await;
        let cleaned = answer_clean_iq(&client, &transport, 0).await;
        assert_eq!(
            cleaned,
            vec![(
                "newsletter_metadata".to_string(),
                Some("1725000204".to_string())
            )]
        );
        // Parked in the extended completion wait now; retirement must
        // release it with no refresh and no groups clean.
        crate::test_utils::poll_until("extended completion wait registered", || {
            client.offline_sync_notifier.total_listeners() > listeners_before
        })
        .await;
        client.notify_connection_shutdown();
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("extended wait exits on retirement")
            .unwrap();
        assert_eq!(
            transport.sent_count(),
            1,
            "only the newsletter clean was sent"
        );

        // The replacement connection refreshes and cleans normally.
        client.reset_connection_shutdown();
        client.complete_offline_sync(0).await;
        let replacement = spawn_groups_batch(
            &client,
            vec![DirtyBit::with_timestamp(DirtyType::Groups, 1725000201)],
        );
        crate::test_utils::poll_until("replacement refresh frame", || transport.sent_count() >= 2)
            .await;
        let cleaned = answer_refresh_then_groups_clean(&client, &transport, 1).await;
        assert_eq!(
            cleaned,
            vec![("groups".to_string(), Some("1725000201".to_string()))]
        );
        replacement.await.unwrap();
        assert_eq!(transport.sent_count(), 3);
        client.signal_shutdown_sync();
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn waiting_batch_completion_racing_newsletter_reply_is_not_lost() {
        let (client, transport) = crate::test_utils::create_iq_test_client_with_backend(
            crate::test_utils::create_test_backend().await,
        )
        .await;
        client.enter_drain_mode_for_tests();

        let listeners_before = client.offline_sync_notifier.total_listeners();
        let task = spawn_groups_batch(
            &client,
            vec![
                DirtyBit::with_timestamp(DirtyType::Groups, 1725000201),
                DirtyBit::with_timestamp(DirtyType::NewsletterMetadata, 1725000204),
            ],
        );
        crate::test_utils::poll_until("offline wait registered", || {
            client.offline_sync_notifier.total_listeners() > listeners_before
        })
        .await;
        tokio::time::advance(std::time::Duration::from_secs(61)).await;
        // The newsletter clean is on the wire but unanswered when the
        // drain completes underneath it.
        let clean_frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(
            clean_frame
                .get()
                .attrs()
                .optional_string("xmlns")
                .as_deref(),
            Some("urn:xmpp:whatsapp:dirty")
        );
        client.complete_offline_sync(0).await;
        // Even a failed newsletter clean must not drop the group work.
        let error_response = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", sent_iq_id(&clean_frame))
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "synthetic failure")
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &sent_iq_id(&clean_frame), &error_response).await;

        crate::test_utils::poll_until("groups refresh after raced completion", || {
            transport.sent_count() >= 2
        })
        .await;
        let cleaned = answer_refresh_then_groups_clean(&client, &transport, 1).await;
        assert_eq!(
            cleaned,
            vec![("groups".to_string(), Some("1725000201".to_string()))]
        );
        task.await.unwrap();
        assert_eq!(transport.sent_count(), 3);
        client.signal_shutdown_sync();
    }

    /// Retirement arriving through the captured signal while parked in the
    /// first bounded wait wakes that wait on the same generation. The
    /// batch must exit before splitting anything: zero frames, even after
    /// the replacement signal is installed on the same generation.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn waiting_batch_shutdown_during_first_wait_sends_nothing() {
        let (client, transport) = crate::test_utils::create_iq_test_client_with_backend(
            crate::test_utils::create_test_backend().await,
        )
        .await;
        client.enter_drain_mode_for_tests();

        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        let listeners_before = client.offline_sync_notifier.total_listeners();
        let task = spawn_groups_batch(
            &client,
            vec![
                DirtyBit::with_timestamp(DirtyType::Groups, 1725000201),
                DirtyBit::with_timestamp(DirtyType::NewsletterMetadata, 1725000204),
            ],
        );
        crate::test_utils::poll_until("offline wait registered", || {
            client.offline_sync_notifier.total_listeners() > listeners_before
        })
        .await;

        client.notify_connection_shutdown();
        client.reset_connection_shutdown();
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("batch exits on the original shutdown signal")
            .unwrap();
        assert_eq!(
            client
                .connection_generation
                .load(std::sync::atomic::Ordering::SeqCst),
            generation,
            "signal-only retirement leaves the generation unchanged"
        );
        assert_eq!(
            transport.sent_count(),
            0,
            "no newsletter split clean and no refresh on the replacement socket"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn waiting_batch_final_clean_is_bound_to_the_original_socket() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let task = spawn_groups_batch(
            &client,
            vec![DirtyBit::with_timestamp(DirtyType::Groups, 1725000201)],
        );
        let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(
            frame.get().attrs().optional_string("xmlns").as_deref(),
            Some("w:g2"),
            "the first frame is the refresh"
        );

        // Replace the socket under the same generation while the refresh
        // reply is pending, then answer it. The final clean captured the
        // original socket and must not go out on the replacement.
        crate::test_utils::install_iq_test_socket(&client, transport.clone());
        crate::test_utils::answer_iq(
            &client,
            &sent_iq_id(&frame),
            &refresh_groups_result(&sent_iq_id(&frame), vec![]),
        )
        .await;

        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("the batch settles after the refresh answer")
            .unwrap();
        assert_eq!(
            transport.sent_count(),
            1,
            "only the refresh frame was sent; no clean reaches the replacement socket"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn waiting_batch_refresh_starts_while_newsletter_clean_is_unanswered() {
        let (client, transport) = crate::test_utils::create_iq_test_client_with_backend(
            crate::test_utils::create_test_backend().await,
        )
        .await;
        client.enter_drain_mode_for_tests();

        let listeners_before = client.offline_sync_notifier.total_listeners();
        let task = spawn_groups_batch(
            &client,
            vec![
                DirtyBit::with_timestamp(DirtyType::Groups, 1725000201),
                DirtyBit::with_timestamp(DirtyType::NewsletterMetadata, 1725000204),
            ],
        );
        crate::test_utils::poll_until("offline wait registered", || {
            client.offline_sync_notifier.total_listeners() > listeners_before
        })
        .await;
        tokio::time::advance(std::time::Duration::from_secs(61)).await;

        // The newsletter clean is on the wire and stays unanswered. The
        // refresh must still start as soon as offline delivery ends.
        let clean_frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(
            clean_frame
                .get()
                .attrs()
                .optional_string("xmlns")
                .as_deref(),
            Some("urn:xmpp:whatsapp:dirty"),
            "the split frame is the newsletter clean"
        );
        client.complete_offline_sync(0).await;
        crate::test_utils::poll_until("groups refresh without the newsletter reply", || {
            transport.sent_count() >= 2
        })
        .await;
        let cleaned = answer_refresh_then_groups_clean(&client, &transport, 1).await;
        assert_eq!(
            cleaned,
            vec![("groups".to_string(), Some("1725000201".to_string()))],
            "groups clean once, with no duplicate newsletter bit"
        );
        task.await.unwrap();
        assert_eq!(transport.sent_count(), 3);

        let result = NodeBuilder::new("iq").attr("type", "result").build();
        crate::test_utils::answer_iq(&client, &sent_iq_id(&clean_frame), &result).await;
        client.signal_shutdown_sync();
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn waiting_batch_newsletter_clean_is_bound_to_the_original_socket() {
        let (client, transport) = crate::test_utils::create_iq_test_client_with_backend(
            crate::test_utils::create_test_backend().await,
        )
        .await;
        client.enter_drain_mode_for_tests();

        let listeners_before = client.offline_sync_notifier.total_listeners();
        let task = spawn_groups_batch(
            &client,
            vec![
                DirtyBit::with_timestamp(DirtyType::Groups, 1725000201),
                DirtyBit::with_timestamp(DirtyType::NewsletterMetadata, 1725000204),
            ],
        );
        crate::test_utils::poll_until("offline wait registered", || {
            client.offline_sync_notifier.total_listeners() > listeners_before
        })
        .await;

        // Replace the socket under the same generation while the batch
        // waits, then let the bounded wait time out into the split.
        crate::test_utils::install_iq_test_socket(&client, transport.clone());
        client.enter_drain_mode_for_tests();
        tokio::time::advance(std::time::Duration::from_secs(61)).await;
        crate::test_utils::poll_until("extended completion wait registered", || {
            client.offline_sync_notifier.total_listeners() > listeners_before
        })
        .await;
        assert_eq!(
            transport.sent_count(),
            0,
            "no newsletter clean reaches the replacement socket"
        );

        client.notify_connection_shutdown();
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("extended wait exits on retirement")
            .unwrap();
        assert_eq!(transport.sent_count(), 0);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn groups_refresh_waits_for_offline_delivery_end() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client.enter_drain_mode_for_tests();

        let node = dirty_ib(&[("groups", "1725000201")]);
        handle_ib_impl(client.clone(), &node.as_node_ref()).await;

        let appeared = tokio::time::timeout(std::time::Duration::from_millis(400), async {
            loop {
                if transport.sent_count() > 0 {
                    break true;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(
            appeared.is_err(),
            "the refresh must wait for offline delivery end"
        );

        client.complete_offline_sync(0).await;
        crate::test_utils::poll_until("refresh frame after offline end", || {
            transport.sent_count() >= 1
        })
        .await;
        let frame = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(
            frame.get().attrs().optional_string("xmlns").as_deref(),
            Some("w:g2")
        );
        crate::test_utils::answer_iq(
            &client,
            &sent_iq_id(&frame),
            &refresh_groups_result(&sent_iq_id(&frame), vec![]),
        )
        .await;
        let cleaned = answer_clean_iq(&client, &transport, 1).await;
        assert_eq!(
            cleaned,
            vec![("groups".to_string(), Some("1725000201".to_string()))]
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn offline_preview_rejects_out_of_range_counts() {
        for raw in [
            (i32::MAX as u64 + 1).to_string(),
            (u32::MAX as u64 + 1).to_string(),
            (u32::MAX as u64 + 2).to_string(),
            u64::MAX.to_string(),
            "-1".to_string(),
            "not-a-number".to_string(),
        ] {
            let client = create_test_client().await;
            let collector = Arc::new(TestEventCollector::default());
            let _subscription = client.subscribe_handler(collector.clone());
            let node = ib_with(
                NodeBuilder::new("offline_preview")
                    .attr("count", raw.as_str())
                    .attr("appdata", raw.as_str())
                    .attr("message", raw.as_str())
                    .attr("notification", raw.as_str())
                    .attr("receipt", raw.as_str())
                    .attr("call", raw.as_str())
                    .attr("status", raw.as_str())
                    .build(),
            );

            handle_ib_impl(client.clone(), &node.as_node_ref()).await;

            let preview = collector
                .events()
                .iter()
                .find_map(|event| match &**event {
                    Event::OfflineSyncPreview(preview) => Some(preview.clone()),
                    _ => None,
                })
                .expect("OfflineSyncPreview should be dispatched");
            assert_eq!(preview.total, 0, "raw={raw}");
            assert_eq!(preview.app_data_changes, 0, "raw={raw}");
            assert_eq!(preview.messages, 0, "raw={raw}");
            assert_eq!(preview.notifications, 0, "raw={raw}");
            assert_eq!(preview.receipts, 0, "raw={raw}");
            assert_eq!(preview.calls, 0, "raw={raw}");
            assert_eq!(preview.statuses, 0, "raw={raw}");
            client.signal_shutdown_sync();
        }

        // Valid upper-bound i32::MAX counts are preserved.
        let client = create_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());
        let max_str = i32::MAX.to_string();
        let node = ib_with(
            NodeBuilder::new("offline_preview")
                .attr("count", max_str.as_str())
                .attr("appdata", "1")
                .attr("message", "2")
                .attr("notification", "3")
                .attr("receipt", "4")
                .attr("call", "5")
                .attr("status", "6")
                .build(),
        );

        handle_ib_impl(client.clone(), &node.as_node_ref()).await;

        let preview = collector
            .events()
            .iter()
            .find_map(|event| match &**event {
                Event::OfflineSyncPreview(preview) => Some(preview.clone()),
                _ => None,
            })
            .expect("OfflineSyncPreview should be dispatched");
        assert_eq!(preview.total, i32::MAX);
        assert_eq!(preview.app_data_changes, 1);
        assert_eq!(preview.messages, 2);
        assert_eq!(preview.notifications, 3);
        assert_eq!(preview.receipts, 4);
        assert_eq!(preview.calls, 5);
        assert_eq!(preview.statuses, 6);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn offline_completed_rejects_out_of_range_count() {
        for raw in [
            (i32::MAX as u64 + 1).to_string(),
            (u32::MAX as u64 + 1).to_string(),
            (u32::MAX as u64 + 2).to_string(),
            u64::MAX.to_string(),
            "-1".to_string(),
            "not-a-number".to_string(),
        ] {
            let client = create_test_client().await;
            client.enter_drain_mode_for_tests();
            let collector = Arc::new(TestEventCollector::default());
            let _subscription = client.subscribe_handler(collector.clone());
            let node = ib_with(
                NodeBuilder::new("offline")
                    .attr("count", raw.as_str())
                    .build(),
            );

            handle_ib_impl(client.clone(), &node.as_node_ref()).await;
            crate::test_utils::poll_until("offline sync completed", || {
                collector
                    .events()
                    .iter()
                    .any(|event| matches!(&**event, Event::OfflineSyncCompleted(_)))
            })
            .await;

            let completed = collector
                .events()
                .iter()
                .find_map(|event| match &**event {
                    Event::OfflineSyncCompleted(completed) => Some(completed.count),
                    _ => None,
                })
                .expect("OfflineSyncCompleted should be dispatched");
            assert_eq!(completed, 0, "raw={raw}");
            client.signal_shutdown_sync();
        }

        let client = create_test_client().await;
        client.enter_drain_mode_for_tests();
        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());
        let max_str = i32::MAX.to_string();
        let node = ib_with(
            NodeBuilder::new("offline")
                .attr("count", max_str.as_str())
                .build(),
        );

        handle_ib_impl(client.clone(), &node.as_node_ref()).await;
        crate::test_utils::poll_until("offline sync completed", || {
            collector
                .events()
                .iter()
                .any(|event| matches!(&**event, Event::OfflineSyncCompleted(_)))
        })
        .await;

        let completed = collector
            .events()
            .iter()
            .find_map(|event| match &**event {
                Event::OfflineSyncCompleted(completed) => Some(completed.count),
                _ => None,
            })
            .expect("OfflineSyncCompleted should be dispatched");
        assert_eq!(completed, i32::MAX);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn valid_dirty_marker_dispatches_typed_event() {
        let client = create_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());
        let node = NodeBuilder::new("ib")
            .children([NodeBuilder::new("dirty")
                .attr("type", "account_sync")
                .attr("timestamp", "1725000000")
                .build()])
            .build();

        handle_ib_impl(client, &node.as_node_ref()).await;

        assert!(collector.events().iter().any(|event| {
            matches!(
                &**event,
                Event::DirtyState(DirtyState {
                    dirty_type: DirtyType::AccountSync,
                    timestamp: Some(1_725_000_000),
                    ..
                })
            )
        }));
    }
}
