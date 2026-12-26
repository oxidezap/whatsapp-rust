use crate::client::Client;
use crate::lid_pn_cache::LearningSource;
use crate::types::events::{Event, PairError, PairSuccess};
use futures::FutureExt;
use log::{error, info, warn};

use std::sync::Arc;
use std::sync::atomic::Ordering;
use wacore::companion_reg::companion_web_client_type_for_props;
use wacore::libsignal::protocol::KeyPair;
use wacore_binary::NodeRef;
use wacore_binary::{Jid, SERVER_JID};

#[cfg(all(test, feature = "mobile-core"))]
pub(crate) use tests::{native_pair_test_client, signed_pair_success};
pub use wacore::companion_reg::{
    CompanionQrPlatform, CompanionWebClientType, NATIVE_CAMERA_DEEP_LINK_PREFIX,
};
pub use wacore::pair::{DeviceState, PairCryptoError, PairUtils};

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum PairWithQrError {
    #[error("{0}")]
    Qr(#[from] wacore::pair::PairQrError),
    #[error("{0}")]
    Crypto(#[from] wacore::pair::MasterPairingError),
    #[error("Cannot pair: device has no phone number JID configured")]
    MissingPhoneJid,
    #[error("{0}")]
    Send(#[from] crate::client::ClientError),
}

impl std::fmt::Debug for PairWithQrError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// Auto-derives client type from `device_props`; see
/// [`make_qr_data_with_client_type`] to override.
pub fn make_qr_data(store: &crate::store::Device, ref_str: &str) -> String {
    let client_type = companion_web_client_type_for_props(&store.device_props);
    make_qr_data_with_client_type(store, ref_str, client_type)
}

pub fn make_qr_data_with_client_type(
    store: &crate::store::Device,
    ref_str: &str,
    client_type: CompanionWebClientType,
) -> String {
    PairUtils::make_qr_data(
        &store.noise_key.public_key,
        &store.identity_key.public_key,
        &store.adv_secret_key,
        ref_str,
        client_type,
    )
}

impl Client {
    /// Ask the QR rotation task to re-render the ref it is currently showing.
    ///
    /// The QR payload embeds the adv secret key, so anything that re-mints that
    /// key has to reach the code already on screen — waiting out the current
    /// ref would leave a scannable code whose pairing data `handle_pair_success`
    /// then verifies against a secret that no longer matches. WA Web drives its
    /// QR re-render from an adv-secret change through the same path as a ref
    /// change (`Link/DeviceQrcode.react.js`).
    ///
    /// A no-op when no rotation is in progress.
    pub(crate) async fn refresh_pairing_qr(self: &Arc<Self>) {
        if let Some(tx) = self.pairing_qr_refresh_tx.lock().await.as_ref() {
            // Full means a refresh is already queued, which is just as good.
            let _ = tx.try_send(());
        }
    }
}

#[cfg(test)]
pub(crate) async fn handle_iq(client: &Arc<Client>, node: &NodeRef<'_>) -> bool {
    let shutdown = client.connection_shutdown_signal();
    handle_iq_scoped(client, node, &shutdown).await
}

async fn reject_pair_success_input<F>(
    client: &Arc<Client>,
    socket: &Arc<crate::socket::NoiseSocket>,
    request_id: &str,
    error: PairError,
    shutdown: &wacore::runtime::ShutdownSignal,
    stopped: &F,
) where
    F: Fn() -> bool + wacore::sync_marker::MaybeSendSync,
{
    if stopped() {
        return;
    }
    client.core.event_bus.dispatch(Event::PairError(error));
    if stopped() {
        return;
    }
    let response = PairUtils::build_pair_error_node(request_id, 400, "bad-request");
    let sent = client
        .send_node_on_socket_observed(response, None, socket.clone())
        .fuse();
    let closed = wacore::runtime::wait_for_shutdown(shutdown).fuse();
    let terminal = client.shutdown_signal();
    let terminal = wacore::runtime::wait_for_shutdown(&terminal).fuse();
    futures::pin_mut!(sent, closed, terminal);
    futures::select_biased! {
        _ = closed => {},
        _ = terminal => {},
        result = sent => if let Err(error) = result { warn!("Failed to reject pair-success: {error}"); },
    }
}

#[cfg_attr(
    feature = "tracing",
    tracing::instrument(name = "wa.pair.handle_iq", level = "debug", skip_all)
)]
pub(crate) async fn handle_iq_scoped(
    client: &Arc<Client>,
    node: &NodeRef<'_>,
    connection_shutdown: &wacore::runtime::ShutdownSignal,
) -> bool {
    if client.is_mobile_primary() {
        return false;
    }
    // Server JID is "s.whatsapp.net" (no @ prefix for server-only JIDs)
    if node.get_attr("from").is_none_or(|v| v != SERVER_JID) {
        return false;
    }

    if let Some(children) = node.children() {
        for child in children {
            let handled = match child.tag.as_ref() {
                "pair-device" => {
                    let connection_shutdown = connection_shutdown.clone();
                    let shutdown = client.shutdown_signal();
                    if let Some(ack_node) = PairUtils::build_ack_node_ref(node)
                        && let Err(e) = client.send_node(ack_node).await
                    {
                        warn!("Failed to send acknowledgement: {e:?}");
                    }

                    // Refs, not payloads: the QR string embeds the ADV secret,
                    // and anything that re-mints it mid-rotation (see the
                    // `companion_reg_refresh` handler) would leave every queued
                    // payload advertising a retired one. WA Web builds each
                    // payload as it publishes the ref, from the state of that
                    // moment.
                    let refs: Vec<String> = child
                        .get_children_by_tag("ref")
                        .filter_map(|grandchild| {
                            let bytes = grandchild.content_bytes()?;
                            std::str::from_utf8(bytes).ok().map(str::to_owned)
                        })
                        .collect();

                    let (stop_tx, stop_rx) = async_channel::bounded::<()>(1);
                    let (refresh_tx, refresh_rx) = async_channel::bounded::<()>(1);
                    // Published before the task can run: `spawn` may poll it
                    // immediately or on another thread, and a refresh arriving
                    // in that window would find no sender and be dropped —
                    // leaving the code already on screen keyed to a secret the
                    // server has retired.
                    {
                        let mut stop = client.pairing_cancellation_tx.lock().await;
                        let mut refresh = client.pairing_qr_refresh_tx.lock().await;
                        if shutdown.is_fired() || connection_shutdown.is_fired() {
                            return true;
                        }
                        *stop = Some(stop_tx);
                        *refresh = Some(refresh_tx);
                    }
                    let weak_client = Arc::downgrade(client);
                    let runtime = client.runtime.clone();

                    client
                        .runtime
                        .spawn(Box::pin(async move {
                            let stopped = || {
                                shutdown.is_fired()
                                    || connection_shutdown.is_fired()
                                    || stop_rx.is_closed()
                                    || !stop_rx.is_empty()
                            };
                            let mut is_first = true;

                            'refs: for pairing_ref in refs {
                                let ttl = if is_first {
                                    is_first = false;
                                    std::time::Duration::from_secs(60)
                                } else {
                                    std::time::Duration::from_secs(20)
                                };
                                let started = runtime.monotonic_time();

                                // Re-rendering the ref already on screen is its
                                // own loop, because the payload embeds the adv
                                // secret: a rotation mid-ref would otherwise
                                // leave a scannable code keyed to a secret the
                                // server has retired, for as long as this ref
                                // has left. WA Web re-renders through one path
                                // for a ref change and for an adv-secret change
                                // (`Link/DeviceQrcode.react.js`).
                                // One sleep for the whole ref, polled across
                                // re-renders rather than recreated by them: it
                                // is the runtime's own clock that decides when
                                // this ref is spent, and restarting it would
                                // let a refresh extend a ref past the deadline
                                // the server set. `started` only feeds the
                                // advisory countdown on the event.
                                let sleep = runtime.sleep(ttl);
                                futures::pin_mut!(sleep);

                                loop {
                                    if stopped() {
                                        return;
                                    }
                                    let Some(client_clone) = weak_client.upgrade() else {
                                        return;
                                    };
                                    // Pairing may finish before the first poll or a refresh.
                                    if client_clone.is_logged_in() {
                                        return;
                                    }
                                    let snapshot =
                                        client_clone.persistence_manager.get_device_snapshot();
                                    #[cfg(feature = "mobile-core")]
                                    let native_platform = client_clone
                                        .mobile_companion_session()
                                        .map(|session| session.qr_platform());
                                    #[cfg(not(feature = "mobile-core"))]
                                    let native_platform: Option<CompanionQrPlatform> = None;
                                    let code = match native_platform {
                                        Some(platform) => PairUtils::make_qr_data_with_platform(
                                            &snapshot.noise_key.public_key,
                                            &snapshot.identity_key.public_key,
                                            &snapshot.adv_secret_key,
                                            &pairing_ref,
                                            platform,
                                        ),
                                        None => make_qr_data(&snapshot, &pairing_ref),
                                    };
                                    client_clone.core.event_bus.dispatch(Event::PairingQrCode(
                                        crate::types::events::PairingQrCode::builder()
                                            .code(code)
                                            .timeout(
                                                ttl.saturating_sub(
                                                    client_clone
                                                        .runtime
                                                        .monotonic_time()
                                                        .saturating_duration_since(started),
                                                ),
                                            )
                                            .build(),
                                    ));
                                    drop(snapshot);
                                    drop(client_clone);

                                    let stop = stop_rx.recv().fuse();
                                    let refresh = refresh_rx.recv().fuse();
                                    let terminal =
                                        wacore::runtime::wait_for_shutdown(&shutdown).fuse();
                                    let disconnected =
                                        wacore::runtime::wait_for_shutdown(&connection_shutdown)
                                            .fuse();
                                    let tick = sleep.as_mut().fuse();
                                    futures::pin_mut!(stop, refresh, terminal, disconnected, tick);
                                    futures::select_biased! {
                                        _ = terminal => return,
                                        _ = disconnected => return,
                                        _ = stop => return,
                                        _ = tick => continue 'refs,
                                        result = refresh => {
                                            if result.is_err() { return; }
                                        },
                                    }
                                }
                            }

                            if stopped() {
                                return;
                            }
                            let Some(client_clone) = weak_client.upgrade() else {
                                return;
                            };
                            if client_clone.is_logged_in() {
                                return;
                            }

                            // WA Web stops here without closing the socket: its
                            // rotation timer (`Handle/PairDevice.js`) cancels
                            // itself and reports `UNPAIRED_IDLE`, leaving the
                            // "click to reload" decision to the surface above.
                            // That matters because the same connection can be
                            // carrying a phone-number flow, whose code stays
                            // valid past the rotation budget the six refs buy
                            // (60s + 5×20s) — disconnecting would revoke a code
                            // we advertised as still good, and the server would
                            // route the eventual `primary_hello` to a session
                            // that no longer exists. QR-only callers keep the
                            // self-disconnect they rely on to get fresh refs.
                            let state = client_clone.pair_code_state.lock().fuse();
                            let terminal = wacore::runtime::wait_for_shutdown(&shutdown).fuse();
                            let disconnected =
                                wacore::runtime::wait_for_shutdown(&connection_shutdown).fuse();
                            let stop = stop_rx.recv().fuse();
                            futures::pin_mut!(state, terminal, disconnected, stop);
                            let state = futures::select_biased! {
                                _ = terminal => return,
                                _ = disconnected => return,
                                _ = stop => return,
                                state = state => state,
                            };
                            let pair_code_outstanding =
                                state.is_outstanding(client_clone.runtime.monotonic_time());
                            drop(state);
                            if stopped() {
                                return;
                            }

                            info!(
                                "All QR codes for this session have expired\
                                 (pair-code flow outstanding: {pair_code_outstanding})."
                            );
                            client_clone
                                .core
                                .event_bus
                                .dispatch(Event::PairingQrCodesExhausted(
                                    crate::types::events::PairingQrCodesExhausted::builder()
                                        .disconnected(!pair_code_outstanding)
                                        .build(),
                                ));
                            if !pair_code_outstanding {
                                let report = client_clone.shutdown().await;
                                log::debug!("QR expiry shutdown outcome: {report:?}");
                            }
                        }))
                        .detach();

                    true
                }
                "pair-success" => {
                    handle_pair_success(client, node, child, connection_shutdown).await;
                    true
                }
                _ => false,
            };
            if handled {
                return true;
            }
        }
    }

    false
}

#[cfg_attr(
    feature = "tracing",
    tracing::instrument(name = "wa.pair.success", level = "debug", skip_all)
)]
async fn handle_pair_success<'a>(
    client: &Arc<Client>,
    request_node: &NodeRef<'a>,
    success_node: &NodeRef<'a>,
    connection_shutdown: &wacore::runtime::ShutdownSignal,
) {
    let terminal_shutdown = client.shutdown_signal();
    let generation = client.connection_generation.load(Ordering::SeqCst);
    let Ok(socket) = client.get_noise_socket() else {
        return;
    };
    let stopped = || {
        connection_shutdown.is_fired()
            || terminal_shutdown.is_fired()
            || client.connection_generation.load(Ordering::SeqCst) != generation
            || !client
                .get_noise_socket()
                .is_ok_and(|current| Arc::ptr_eq(&current, &socket))
    };
    if stopped() {
        return;
    }
    client.update_server_time_offset(request_node);

    let req_id = match request_node.get_attr("id").map(|v| v.as_str()) {
        Some(id) => id.into_owned(),
        None => {
            error!("Received pair-success without request ID");
            return;
        }
    };

    let business_name = success_node
        .get_optional_child("biz")
        .and_then(|node| node.get_attr("name"))
        .map(|value| value.as_str().into_owned())
        .unwrap_or_default();
    let platform = success_node
        .get_optional_child("platform")
        .and_then(|node| node.get_attr("name"))
        .map(|value| value.as_str().into_owned())
        .unwrap_or_default();
    if client.is_native_mobile()
        && (success_node.get_children_by_tag("device").count() != 1
            || success_node.get_children_by_tag("device-identity").count() != 1)
    {
        // The legacy PairError payload requires JIDs even when parsing failed.
        let error = PairError::builder()
            .id(Jid::default())
            .lid(Jid::default())
            .business_name(business_name)
            .platform(platform)
            .error("invalid native pair-success field set".into())
            .build();
        reject_pair_success_input(
            client,
            &socket,
            &req_id,
            error,
            connection_shutdown,
            &stopped,
        )
        .await;
        return;
    }

    let device_identity_bytes = match PairUtils::extract_device_identity_bytes(success_node) {
        Some(b) => b,
        None => {
            if client.is_native_mobile() {
                let error = PairError::builder()
                    .id(Jid::default())
                    .lid(Jid::default())
                    .business_name(business_name)
                    .platform(platform)
                    .error("invalid native device-identity content".into())
                    .build();
                reject_pair_success_input(
                    client,
                    &socket,
                    &req_id,
                    error,
                    connection_shutdown,
                    &stopped,
                )
                .await;
                return;
            }
            let error_node = PairUtils::build_pair_error_node(&req_id, 500, "internal-error");
            if let Err(e) = client
                .send_node_on_socket_observed(error_node, None, socket.clone())
                .await
            {
                error!("Failed to send pair error node: {e}");
            }
            error!("pair-success is missing device-identity");
            return;
        }
    };

    // For jid and lid, parse them together to handle errors correctly
    let (jid, lid) = if let Some(device_node) = success_node.get_optional_child_by_tag(&["device"])
    {
        let mut parser = device_node.attrs();
        if client.is_native_mobile()
            && (parser.required_jid("jid").is_err() || parser.optional_jid_result("lid").is_err())
        {
            warn!("Rejected native companion pairing with malformed device identifiers");
            let error = PairError::builder()
                .id(Jid::default())
                .lid(Jid::default())
                .business_name(business_name)
                .platform(platform)
                .error("invalid native paired device identifiers".into())
                .build();
            reject_pair_success_input(
                client,
                &socket,
                &req_id,
                error,
                connection_shutdown,
                &stopped,
            )
            .await;
            return;
        }
        let parsed_jid = parser.optional_jid("jid").unwrap_or_default();
        let parsed_lid = parser.optional_jid("lid").unwrap_or_default();
        (parsed_jid, parsed_lid)
    } else {
        (Jid::default(), Jid::default())
    };
    let persisted_lid = if client.is_native_mobile() && lid.user.is_empty() {
        None
    } else {
        Some(lid.clone())
    };

    // Taken before the secret is read, not just before the state is written: a
    // pair-code flow being retired re-mints the adv secret under this same lock,
    // and verifying against the old value and then completing against the new
    // one would persist a paired device whose ADV signatures cannot validate.
    let mut pair_code_state = client.pair_code_state.lock().await;
    if stopped() {
        return;
    }

    let device_snapshot = client.persistence_manager.get_device_snapshot();
    let device_state = DeviceState {
        identity_key: device_snapshot.identity_key.clone(),
        noise_key: device_snapshot.noise_key.clone(),
        adv_secret_key: device_snapshot.adv_secret_key,
    };

    let result = PairUtils::do_pair_crypto(&device_state, device_identity_bytes);

    match result {
        Ok((self_signed_identity_bytes, key_index)) => {
            // Both retired only once the identity and its HMAC check out. A
            // pair-success that arrives after its own flow was written off can
            // otherwise cancel the replacement that succeeded it, and then fail
            // verification against the secret that replacement derived —
            // leaving neither able to complete. Stopping the QR rotation early
            // is the same mistake in the other direction: a rejected response
            // would take the displayed code down with it, and nothing puts one
            // back.
            let mut signed_identity = match waproto::codec::adv_signed_device_identity_decode(
                self_signed_identity_bytes.as_slice(),
            ) {
                Ok(identity) => identity,
                Err(e) => {
                    error!(
                        "FATAL: Failed to re-decode self-signed identity for event, pairing cannot complete: {e}"
                    );
                    client.core.event_bus.dispatch(Event::PairError(
                        PairError::builder()
                            .id(jid.clone())
                            .lid(lid.clone())
                            .business_name(business_name.clone())
                            .platform(platform.clone())
                            .error(format!(
                                "internal error: failed to decode identity for event: {e}"
                            ))
                            .build(),
                    ));
                    return;
                }
            };

            #[cfg(feature = "mobile-core")]
            if let Some(session) = client.mobile_companion_session()
                && let Err(error) = session.validate_pairing_identity(
                    &device_snapshot,
                    &jid,
                    persisted_lid.as_ref(),
                    &signed_identity,
                )
            {
                warn!("Rejected native companion paired identity: {error}");
                drop(pair_code_state);
                let error = PairError::builder()
                    .id(jid)
                    .lid(lid)
                    .business_name(business_name)
                    .platform(platform)
                    .error("invalid native paired identity proof".into())
                    .build();
                reject_pair_success_input(
                    client,
                    &socket,
                    &req_id,
                    error,
                    connection_shutdown,
                    &stopped,
                )
                .await;
                return;
            }

            let mut qr_cancellation = client.pairing_cancellation_tx.lock().await;
            if stopped() {
                return;
            }
            // Publish the identity as one mutation, after checking the scope
            // inside the device lock. Keep pairing state locked until publication
            // so teardown/re-pair cannot interleave a replacement pairing.
            let props_migrated = PairUtils::extract_pairing_props(success_node)
                .is_some_and(|props| props.is_chat_db_lid_migrated.unwrap_or(false));
            let committed = client
                .persistence_manager
                .modify_device(|device| {
                    if stopped() {
                        return false;
                    }
                    // Block this connection's sync completions before publishing the new account.
                    client.needs_initial_full_sync.arm_for_pairing(generation);
                    let account_changed =
                        device.pn.as_ref().is_none_or(|prev| prev.user != jid.user);
                    if let Some(migrated) =
                        PairUtils::lid_migrated_update(props_migrated, account_changed)
                    {
                        device.lid_migrated = migrated;
                    }
                    device.pn = Some(jid.clone());
                    device.account = Some(Arc::new(signed_identity.clone()));
                    device.lid = persisted_lid;
                    device.server_has_prekeys = false;
                    #[cfg(feature = "mobile-core")]
                    if client.mobile_companion_session().is_some()
                        && let Some(binding) = device.mobile_session.as_deref()
                    {
                        let mut binding = binding.clone();
                        binding.companion_bootstrap_complete = false;
                        wacore::store::commands::apply_command_to_device(
                            &mut device.core,
                            wacore::store::DeviceCommand::SetMobileSessionBinding(binding),
                        );
                    }
                    if !business_name.is_empty() {
                        device.push_name = business_name.clone();
                    }
                    *pair_code_state = wacore::pair_code::PairCodeState::Completed;
                    true
                })
                .await;
            if committed && let Some(tx) = qr_cancellation.take() {
                let _ = tx.try_send(());
            }
            drop(qr_cancellation);
            let native_pairing_guard = client.is_native_mobile().then_some(pair_code_state);
            if !committed || stopped() {
                return;
            }

            #[cfg(feature = "mobile-core")]
            if client.mobile_companion_session().is_some() {
                let flush = client.persistence_manager.flush().fuse();
                let closed = wacore::runtime::wait_for_shutdown(connection_shutdown).fuse();
                let terminal = wacore::runtime::wait_for_shutdown(&terminal_shutdown).fuse();
                futures::pin_mut!(flush, closed, terminal);
                let result = futures::select_biased! {
                    _ = closed => return,
                    _ = terminal => return,
                    result = flush => result,
                };
                if let Err(error) = result {
                    drop(native_pairing_guard);
                    error!(
                        "Unable to persist native companion credentials: {}",
                        wacore::diagnostics::ErrorSummary(&error)
                    );
                    client.core.event_bus.dispatch(Event::PairError(
                        PairError::builder()
                            .id(jid)
                            .lid(lid)
                            .business_name(business_name)
                            .platform(platform)
                            .error("failed to persist native companion credentials".into())
                            .build(),
                    ));
                    client
                        .fail_mobile_connection(
                            generation,
                            crate::client::MobileConnectionFailure::PairingPersistence(&socket),
                        )
                        .await;
                    return;
                }
                if stopped() {
                    return;
                }
            }

            // Add the own LID-PN mapping to the cache so that when sending DMs to self,
            // we can find the existing LID-based session instead of creating a new PN-based one.
            // This is critical for self-messaging to work correctly.
            if !jid.user.is_empty() && !lid.user.is_empty() {
                if let Err(err) = client
                    .add_lid_pn_mapping(&lid.user, &jid.user, LearningSource::Pairing)
                    .await
                {
                    warn!(
                        "Failed to persist own LID-PN mapping {} <-> {}: {err}",
                        lid.user, jid.user
                    );
                } else {
                    info!(
                        "Added own LID-PN mapping to cache: {} <-> {}",
                        lid.user, jid.user
                    );
                }
            }

            if stopped() {
                return;
            }

            // WA Web retains the account key locally and omits it from the pairing ACK.
            signed_identity.account_signature_key = None;
            let response_node = PairUtils::build_pair_success_response(
                &req_id,
                waproto::codec::adv_signed_device_identity_to_vec(&signed_identity),
                key_index,
            );

            if let Err(e) = client
                .send_node_on_socket_observed(response_node, None, socket.clone())
                .await
            {
                error!("Failed to send pair-device-sign: {e}");
                return;
            }
            drop(native_pairing_guard);

            if stopped() {
                return;
            }
            let connection_for_unified = connection_shutdown.clone();
            let client_for_unified = client.clone();
            client
                .runtime
                .spawn(Box::pin(async move {
                    if !connection_for_unified.is_fired()
                        && !client_for_unified.shutdown_signal().is_fired()
                    {
                        client_for_unified.send_unified_session().await;
                    }
                }))
                .detach();

            client.expect_session_disconnect();

            info!("Successfully paired {}", jid.observe());

            let success_event = PairSuccess::builder()
                .id(jid)
                .lid(lid)
                .business_name(business_name)
                .platform(platform)
                .build();
            client
                .core
                .event_bus
                .dispatch(Event::PairSuccess(success_event));
        }
        Err(e) => {
            // Nothing left to keep atomic once verification failed: no pairing
            // will be completed against this secret, and the refusal below is a
            // socket write a retirement should not have to queue behind.
            drop(pair_code_state);
            error!("Pairing crypto failed: {e}");
            let error_node = PairUtils::build_pair_error_node(&req_id, e.code, e.text);
            if let Err(send_err) = client
                .send_node_on_socket_observed(error_node, None, socket.clone())
                .await
            {
                error!("Failed to send pair error node: {send_err}");
            }

            if stopped() {
                return;
            }
            let pair_error_event = PairError::builder()
                .id(jid)
                .lid(lid)
                .business_name(business_name)
                .platform(platform)
                .error(e.to_string())
                .build();
            client
                .core
                .event_bus
                .dispatch(Event::PairError(pair_error_event));
        }
    }
}

#[cfg_attr(
    feature = "tracing",
    tracing::instrument(name = "wa.pair.qr", level = "debug", skip_all, err(Debug))
)]
pub async fn pair_with_qr_code(client: &Arc<Client>, qr_code: &str) -> Result<(), PairWithQrError> {
    info!(target: "Client/PairTest", "Master client attempting to pair with QR code.");

    let (pairing_ref, dut_noise_pub, dut_identity_pub) = PairUtils::parse_qr_code(qr_code)?;

    let master_ephemeral = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());

    let device_snapshot = client.persistence_manager.get_device_snapshot();
    let device_state = DeviceState {
        identity_key: device_snapshot.identity_key.clone(),
        noise_key: device_snapshot.noise_key.clone(),
        adv_secret_key: device_snapshot.adv_secret_key,
    };

    let encrypted = PairUtils::prepare_master_pairing_message(
        &device_state,
        &pairing_ref,
        &dut_noise_pub,
        &dut_identity_pub,
        master_ephemeral,
    )?;

    let master_jid = device_snapshot
        .pn
        .clone()
        .ok_or(PairWithQrError::MissingPhoneJid)?;
    let req_id = client.generate_request_id();

    let iq = PairUtils::build_master_pair_iq(&master_jid, encrypted, req_id);

    client.send_node(iq).await?;

    info!(target: "Client/PairTest", "Master client sent pairing confirmation.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{TestEventCollector, create_iq_test_client, poll_until};
    use wacore::pair_code::PairCodeState;
    use wacore_binary::Node;
    use wacore_binary::builder::NodeBuilder;

    // Primary-side fixture messages have decode-only production codecs.
    #[allow(clippy::disallowed_methods)]
    pub(crate) fn signed_pair_success(client: &Client) -> Node {
        use hmac::{KeyInit, Mac};
        use waproto::protobuf::Message;
        use waproto::whatsapp as wa;
        let device = client.persistence_manager.get_device_snapshot();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let account = KeyPair::generate(&mut rng);
        let details = {
            let mut proto_value = wa::ADVDeviceIdentity::default();
            proto_value.key_index = Some(1);
            proto_value
        }
        .encode_to_vec();
        let signature = account
            .private_key
            .calculate_signature(
                &[
                    &[6, 0][..],
                    &details,
                    device.identity_key.public_key.public_key_bytes(),
                ]
                .concat(),
                &mut rng,
            )
            .unwrap();
        let identity = waproto::codec::adv_signed_device_identity_to_vec(&{
            let mut proto_value = wa::ADVSignedDeviceIdentity::default();
            proto_value.details = Some(details);
            proto_value.account_signature_key =
                Some(account.public_key.public_key_bytes().to_vec());
            proto_value.account_signature = Some(signature.to_vec());
            proto_value
        });
        let mut mac =
            hmac::Hmac::<sha2::Sha256>::new_from_slice(device.adv_secret_key.as_bytes()).unwrap();
        mac.update(&identity);
        let payload = {
            let mut proto_value = wa::ADVSignedDeviceIdentityHMAC::default();
            proto_value.details = Some(identity);
            proto_value.hmac = Some(mac.finalize().into_bytes().to_vec());
            proto_value
        }
        .encode_to_vec();
        NodeBuilder::new("iq")
            .attrs([
                ("from", "s.whatsapp.net"),
                ("type", "set"),
                ("id", "signed-success"),
            ])
            .children([NodeBuilder::new("pair-success")
                .children([
                    NodeBuilder::new("device-identity").bytes(payload).build(),
                    NodeBuilder::new("device")
                        .attr("jid", "15550001111:1@s.whatsapp.net")
                        .build(),
                ])
                .build()])
            .build()
    }

    #[cfg(feature = "mobile-core")]
    struct NativePairFixture {
        client: Arc<Client>,
        transport: Arc<crate::transport::mock::CapturingMockTransport>,
        stored: Arc<wacore::store::InMemoryBackend>,
        gate_enabled: Arc<std::sync::atomic::AtomicBool>,
        fail_save: Arc<std::sync::atomic::AtomicBool>,
        release: async_channel::Sender<()>,
        entered: async_channel::Receiver<()>,
        dial_count: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[cfg(feature = "mobile-core")]
    struct NativeDialCounter(Arc<std::sync::atomic::AtomicUsize>);

    #[cfg(feature = "mobile-core")]
    #[async_trait::async_trait]
    impl crate::transport::TransportFactory for NativeDialCounter {
        async fn create_transport(
            &self,
        ) -> Result<
            (
                Arc<dyn crate::transport::Transport>,
                async_channel::Receiver<crate::transport::TransportEvent>,
            ),
            crate::transport::TransportError,
        > {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err("synthetic dial reached".into())
        }
    }

    #[cfg(feature = "mobile-core")]
    pub(crate) async fn native_pair_test_client() -> Arc<Client> {
        native_pair_fixture().await.client
    }

    #[cfg(feature = "mobile-core")]
    async fn native_pair_fixture() -> NativePairFixture {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        let stored = crate::test_utils::primary_test_backend();
        let (mut backend, _) = ProbeBackend::new();
        backend.backend = stored.clone();
        let gate_enabled = Arc::new(AtomicBool::new(false));
        backend.gate_enabled = Some(gate_enabled.clone());
        let fail_save = Arc::new(AtomicBool::new(false));
        backend.fail_before_method = Some(("save", fail_save.clone()));
        let (release, gate) = async_channel::bounded(1);
        backend.gate = Some(gate);
        let (started, entered) = async_channel::bounded(1);
        backend.entered = Some(started);
        let backend: Arc<dyn crate::store::Backend> = Arc::new(backend);
        let (session, keys) = crate::MobileCompanionSession::synthetic_fixture();
        session.provision(backend.clone(), keys).await.unwrap();
        let clock = backend.clock().unwrap().clone();
        let persistence = Arc::new(
            crate::store::persistence_manager::PersistenceManager::new(backend)
                .await
                .unwrap(),
        );
        let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
        let dial_count = Arc::new(AtomicUsize::new(0));
        let (client, _receiver) = Client::builder()
            .with_runtime_arc(Arc::new(crate::ClockedRuntime::new_erased(
                Arc::new(crate::TokioRuntime),
                clock,
            )))
            .with_persistence_manager(persistence)
            .with_transport_factory(NativeDialCounter(dial_count.clone()))
            .with_http_client(crate::test_utils::MockHttpClient)
            .with_mobile_companion_session(Arc::new(session))
            .build()
            .await
            .unwrap()
            .into_parts();
        crate::test_utils::install_iq_test_socket(&client, transport.clone());
        client.persistence_manager.flush().await.unwrap();
        NativePairFixture {
            client,
            transport,
            stored,
            gate_enabled,
            fail_save,
            release,
            entered,
            dial_count,
        }
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn native_pair_success_waits_for_credentials_before_acknowledging() {
        use wacore::store::traits::DeviceStore as _;
        let f = native_pair_fixture().await;
        let client = &f.client;
        f.gate_enabled.store(true, Ordering::Release);
        let iq = signed_pair_success(client);
        let node = iq.as_node_ref();
        let shutdown = client.connection_shutdown_signal();
        let mut pairing = Box::pin(handle_iq_scoped(client, &node, &shutdown));
        assert!(futures::poll!(pairing.as_mut()).is_pending());
        assert!(f.entered.try_recv().is_ok());
        assert!(client.needs_initial_full_sync.is_armed());
        assert!(
            client
                .persistence_manager
                .get_device_snapshot()
                .account
                .is_some()
        );
        assert!(
            f.transport.sent().is_empty(),
            "pair-device-sign must wait for durable credentials"
        );
        assert!(f.stored.load().await.unwrap().unwrap().account.is_none());
        f.release.send(()).await.unwrap();
        assert!(pairing.await);
        let restored = f.stored.load().await.unwrap().unwrap();
        let account = restored.account.as_deref().unwrap();
        assert!(account.account_signature_key.is_some());
        assert_eq!(
            restored.pn.as_ref().unwrap().to_string(),
            "15550001111:1@s.whatsapp.net"
        );
        assert!(restored.lid.is_none());
        let payload = waproto::codec::client_payload_decode(
            &client
                .mobile_companion_session()
                .unwrap()
                .encode_payload(&restored)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(payload.device, Some(1));
        assert_eq!(payload.username, Some(15550001111));
        assert!(payload.device_pairing_data.is_unset());
        let frames = crate::test_utils::decrypt_wire_frames(&f.transport.sent(), &[0; 32]);
        let unpacked = wacore_binary::util::unpack(&frames[0]).unwrap();
        let ack = wacore_binary::OwnedNodeRef::new(unpacked.into_owned()).unwrap();
        let identity = ack
            .get()
            .get_optional_child("pair-device-sign")
            .unwrap()
            .get_optional_child("device-identity")
            .unwrap();
        let mut proof =
            waproto::codec::adv_signed_device_identity_decode(identity.content_bytes().unwrap())
                .unwrap();
        assert!(proof.account_signature_key.is_none());
        proof
            .account_signature_key
            .clone_from(&account.account_signature_key);
        assert_eq!(&proof, account);
    }

    #[cfg(feature = "mobile-core")]
    async fn restore_native_client(f: &NativePairFixture) -> Arc<Client> {
        let restored = Arc::new(
            crate::store::persistence_manager::PersistenceManager::new(f.stored.clone())
                .await
                .unwrap(),
        );
        let (restarted, _) = Client::builder()
            .with_runtime_arc(f.client.runtime.clone())
            .with_persistence_manager(restored)
            .with_transport_factory(NativeDialCounter(f.dial_count.clone()))
            .with_http_client(crate::test_utils::MockHttpClient)
            .with_mobile_companion_session(f.client.mobile_companion_session().unwrap().clone())
            .build()
            .await
            .unwrap()
            .into_parts();
        restarted
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn native_bootstrap_requirement_survives_restart_with_a_known_push_name() {
        let f = native_pair_fixture().await;
        let iq = signed_pair_success(&f.client);
        assert!(handle_iq(&f.client, &iq.as_node_ref()).await);
        f.client
            .persistence_manager
            .process_command(wacore::store::DeviceCommand::SetPushName(
                "Synthetic known name".into(),
            ))
            .await;
        f.client.persistence_manager.flush().await.unwrap();
        let restarted = restore_native_client(&f).await;
        assert!(
            !restarted
                .persistence_manager
                .get_device_snapshot()
                .push_name
                .is_empty()
        );
        assert!(restarted.needs_initial_full_sync.is_armed());
        let retired = restarted.sync_scope(None);
        restarted
            .connection_generation
            .fetch_add(1, Ordering::SeqCst);
        restarted.settle_bootstrap(retired, false);
        assert!(restarted.needs_initial_full_sync.is_armed());
        let current = restarted.sync_scope(None);
        restarted.settle_bootstrap(current, true);
        assert!(
            !restarted
                .persistence_manager
                .get_device_snapshot()
                .mobile_session
                .as_ref()
                .unwrap()
                .companion_bootstrap_complete
        );
        restarted.settle_bootstrap(current, false);
        poll_until("durable companion bootstrap publication", || {
            restarted
                .persistence_manager
                .get_device_snapshot()
                .mobile_session
                .as_ref()
                .unwrap()
                .companion_bootstrap_complete
        })
        .await;
        restarted.persistence_manager.flush().await.unwrap();
        let settled = restore_native_client(&f).await;
        assert!(!settled.needs_initial_full_sync.is_armed());
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn native_bootstrap_checkpoint_rechecks_retirement_and_account_publication() {
        use std::sync::atomic::AtomicBool;
        let f = native_pair_fixture().await;
        assert!(handle_iq(&f.client, &signed_pair_success(&f.client).as_node_ref()).await);
        let manager = &f.client.persistence_manager;
        let expected = manager.get_device_snapshot();
        let admitted = Arc::new(AtomicBool::new(true));
        let mut held =
            Box::pin(manager.modify_device_async(|_| Box::pin(std::future::pending::<()>())));
        assert!(futures::poll!(held.as_mut()).is_pending());
        let mut completion = Box::pin(manager.complete_mobile_companion_bootstrap_if(
            expected.clone(),
            {
                let admitted = admitted.clone();
                move || admitted.load(Ordering::SeqCst)
            },
        ));
        assert!(futures::poll!(completion.as_mut()).is_pending());
        admitted.store(false, Ordering::SeqCst);
        drop(held);
        let before = manager.get_device_snapshot();
        assert!(!completion.await.unwrap());
        assert!(Arc::ptr_eq(&before, &manager.get_device_snapshot()));
        manager
            .process_command(wacore::store::DeviceCommand::SetAccount(Some(
                expected.account.as_ref().unwrap().as_ref().clone(),
            )))
            .await;
        manager.flush().await.unwrap();
        assert!(
            !manager
                .complete_mobile_companion_bootstrap_if(expected, || true)
                .await
                .unwrap()
        );
        assert!(
            !manager
                .get_device_snapshot()
                .mobile_session
                .as_ref()
                .unwrap()
                .companion_bootstrap_complete
        );
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn native_bootstrap_checkpoint_save_failure_keeps_restart_work_pending() {
        use wacore::store::traits::DeviceStore as _;
        let f = native_pair_fixture().await;
        assert!(handle_iq(&f.client, &signed_pair_success(&f.client).as_node_ref()).await);
        f.fail_save.store(true, Ordering::Release);
        let manager = &f.client.persistence_manager;
        assert!(
            manager
                .complete_mobile_companion_bootstrap_if(manager.get_device_snapshot(), || true)
                .await
                .is_err()
        );
        assert!(
            !f.stored
                .load()
                .await
                .unwrap()
                .unwrap()
                .mobile_session
                .as_ref()
                .unwrap()
                .companion_bootstrap_complete
        );
        assert!(
            restore_native_client(&f)
                .await
                .needs_initial_full_sync
                .is_armed()
        );
        f.fail_save.store(false, Ordering::Release);
        manager.flush().await.unwrap();
        assert!(
            !restore_native_client(&f)
                .await
                .needs_initial_full_sync
                .is_armed()
        );
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn native_pair_save_failure_keeps_credentials_and_sends_no_success() {
        use wacore::store::traits::DeviceStore as _;
        let f = native_pair_fixture().await;
        let events = Arc::new(TestEventCollector::default());
        f.client.subscribe_handler(events.clone()).detach();
        f.fail_save.store(true, Ordering::Release);
        let iq = signed_pair_success(&f.client);
        assert!(handle_iq(&f.client, &iq.as_node_ref()).await);
        assert!(f.client.connection_shutdown_signal().is_fired());
        assert!(f.transport.sent().is_empty());
        assert!(f.stored.load().await.unwrap().unwrap().account.is_none());
        assert!(
            f.client
                .persistence_manager
                .get_device_snapshot()
                .account
                .is_some()
        );
        assert!(
            events
                .events()
                .iter()
                .any(|event| matches!(&**event, Event::PairError(_)))
        );
        assert!(
            !events
                .events()
                .iter()
                .any(|event| matches!(&**event, Event::PairSuccess(_)))
        );
        f.fail_save.store(false, Ordering::Release);
        f.client.persistence_manager.flush().await.unwrap();
        let restored = f.stored.load().await.unwrap().unwrap();
        f.client
            .mobile_companion_session()
            .unwrap()
            .validate_device(&restored)
            .unwrap();
        assert!(restored.account.is_some());
        assert!(f.transport.sent().is_empty());
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn native_pair_save_cancellation_and_socket_replacement_never_ack_on_new_socket() {
        use wacore::store::traits::DeviceStore as _;
        for close in [true, false] {
            let f = native_pair_fixture().await;
            f.gate_enabled.store(true, Ordering::Release);
            let iq = signed_pair_success(&f.client);
            let node = iq.as_node_ref();
            let shutdown = f.client.connection_shutdown_signal();
            let mut pairing = Box::pin(handle_iq_scoped(&f.client, &node, &shutdown));
            assert!(futures::poll!(pairing.as_mut()).is_pending());
            assert!(f.entered.try_recv().is_ok());
            if close {
                f.client.notify_connection_shutdown();
                f.client.reset_connection_shutdown();
            }
            let replacement = Arc::new(crate::transport::mock::CapturingMockTransport::new());
            crate::test_utils::install_iq_test_socket(&f.client, replacement.clone());
            if close {
                assert!(pairing.await);
                assert!(f.stored.load().await.unwrap().unwrap().account.is_none());
                f.release.send(()).await.unwrap();
                f.client.persistence_manager.flush().await.unwrap();
            } else {
                f.release.send(()).await.unwrap();
                assert!(pairing.await);
            }
            assert!(!f.client.connection_shutdown_signal().is_fired());
            assert!(f.transport.sent().is_empty());
            assert!(replacement.sent().is_empty());
            assert!(f.stored.load().await.unwrap().unwrap().account.is_some());
        }
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn native_connect_refuses_storage_failure_before_dialing() {
        let f = native_pair_fixture().await;
        let _outcome = f.client.cleanup_connection_state().await;
        f.client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetPushName(
                "Synthetic".into(),
            ))
            .await;
        f.fail_save.store(true, Ordering::Release);
        assert!(matches!(
            f.client.connect().await,
            Err(crate::ConnectError::Persistence(_))
        ));
        assert_eq!(f.dial_count.load(Ordering::Acquire), 0);
        assert!(f.transport.sent().is_empty());
    }

    #[cfg(feature = "mobile-core")]
    #[tokio::test]
    async fn malformed_native_pair_success_reports_an_error_without_publishing_credentials() {
        enum InvalidPairing {
            MissingId,
            WrongLidSlot,
            DuplicateDevice,
            MissingProof,
        }
        for invalid in [
            InvalidPairing::MissingId,
            InvalidPairing::WrongLidSlot,
            InvalidPairing::DuplicateDevice,
            InvalidPairing::MissingProof,
        ] {
            let f = native_pair_fixture().await;
            let events = Arc::new(TestEventCollector::default());
            f.client.subscribe_handler(events.clone()).detach();
            let mut iq = signed_pair_success(&f.client);
            let Some(wacore_binary::NodeContent::Nodes(children)) = &mut iq.content else {
                panic!("IQ children")
            };
            let Some(wacore_binary::NodeContent::Nodes(children)) = &mut children[0].content else {
                panic!("success children")
            };
            match invalid {
                InvalidPairing::MissingId => children
                    .iter_mut()
                    .find(|node| node.tag == "device")
                    .unwrap()
                    .attrs
                    .0
                    .retain(|(name, _)| name.as_ref() != "jid"),
                InvalidPairing::WrongLidSlot => children
                    .iter_mut()
                    .find(|node| node.tag == "device")
                    .unwrap()
                    .attrs
                    .insert("lid", "99900000000:2@lid"),
                InvalidPairing::DuplicateDevice => {
                    let duplicate = children
                        .iter()
                        .find(|node| node.tag == "device")
                        .unwrap()
                        .clone();
                    children.push(duplicate);
                }
                InvalidPairing::MissingProof => {
                    children.retain(|node| node.tag != "device-identity")
                }
            }
            assert!(handle_iq(&f.client, &iq.as_node_ref()).await);
            assert!(
                events
                    .events()
                    .iter()
                    .any(|event| matches!(&**event, Event::PairError(_)))
            );
            assert!(
                !events
                    .events()
                    .iter()
                    .any(|event| matches!(&**event, Event::PairSuccess(_)))
            );
            assert!(
                f.client
                    .persistence_manager
                    .get_device_snapshot()
                    .pn
                    .is_none()
            );
            assert!(
                f.client
                    .persistence_manager
                    .get_device_snapshot()
                    .account
                    .is_none()
            );
            let response = crate::test_utils::decode_sent_iq(&f.transport, 0).await;
            assert_eq!(response.get().get_attr("type").unwrap().as_str(), "error");
            assert_eq!(
                response.get().get_attr("id").unwrap().as_str(),
                "signed-success"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn signed_pair_success_commits_only_on_its_original_connection() {
        for replace in [false, true] {
            let (client, transport) = create_iq_test_client().await;
            let collector = Arc::new(TestEventCollector::default());
            client.subscribe_handler(collector.clone()).detach();
            let iq = signed_pair_success(&client);
            let node = iq.as_node_ref();
            let shutdown = client.connection_shutdown_signal();
            let state = client.pair_code_state.lock().await;
            let pending = handle_iq_scoped(&client, &node, &shutdown);
            futures::pin_mut!(pending);
            assert!(futures::poll!(&mut pending).is_pending());
            if replace {
                client.notify_connection_shutdown();
                client.reset_connection_shutdown();
            }
            drop(state);
            assert!(pending.await);
            let device = client.persistence_manager.get_device_snapshot();
            assert_eq!(device.pn.is_some(), !replace);
            assert_eq!(device.account.is_some(), !replace);
            assert_eq!(
                client.expected_session_disconnect(Ordering::Relaxed),
                !replace
            );
            assert_eq!(transport.sent().is_empty(), replace);
            assert_eq!(
                collector
                    .events()
                    .iter()
                    .any(|e| matches!(&**e, Event::PairSuccess(_))),
                !replace
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn pair_success_waiting_for_device_cannot_publish_after_reconnect() {
        let (client, transport) = create_iq_test_client().await;
        let iq = signed_pair_success(&client);
        let node = iq.as_node_ref();
        let shutdown = client.connection_shutdown_signal();
        let mut device_lock = Box::pin(
            client
                .persistence_manager
                .modify_device_async(|_| Box::pin(futures::future::pending::<()>())),
        );
        assert!(futures::poll!(&mut device_lock).is_pending());
        let pending = handle_iq_scoped(&client, &node, &shutdown);
        futures::pin_mut!(pending);
        assert!(futures::poll!(&mut pending).is_pending());
        client.notify_connection_shutdown();
        client.reset_connection_shutdown();
        drop(device_lock);
        assert!(pending.await);
        let device = client.persistence_manager.get_device_snapshot();
        assert!(device.pn.is_none());
        assert!(device.account.is_none());
        assert!(!matches!(
            *client.pair_code_state.lock().await,
            PairCodeState::Completed
        ));
        assert!(!client.expected_session_disconnect(Ordering::Relaxed));
        assert!(transport.sent().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn pair_success_waiting_for_state_cannot_reply_on_a_new_connection() {
        let (client, transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        let iq = NodeBuilder::new("iq")
            .attrs([
                ("from", "s.whatsapp.net"),
                ("type", "set"),
                ("id", "stale-success"),
            ])
            .children([NodeBuilder::new("pair-success")
                .children([NodeBuilder::new("device-identity").bytes(vec![0]).build()])
                .build()])
            .build();
        let node = iq.as_node_ref();
        let shutdown = client.connection_shutdown_signal();
        let state = client.pair_code_state.lock().await;
        let pending = handle_iq_scoped(&client, &node, &shutdown);
        futures::pin_mut!(pending);
        assert!(futures::poll!(&mut pending).is_pending());
        client.notify_connection_shutdown();
        client.reset_connection_shutdown();
        drop(state);
        assert!(pending.await);
        assert!(
            transport.sent().is_empty(),
            "old pair-success must not reply on the new socket"
        );
        assert!(collector.events().is_empty());
        assert!(!client.expected_session_disconnect(Ordering::Relaxed));
        assert!(
            client
                .persistence_manager
                .get_device_snapshot()
                .pn
                .is_none()
        );
    }

    /// The six refs the server hands out in one `<pair-device>`, and the
    /// rotation budget they buy: WA Web `Handle/PairDevice.js` waits 60s on the
    /// first (`u = 6e4`) and 20s on each of the rest (`c = 20 * 1e3`).
    const QR_REFS: usize = 6;

    #[tokio::test(start_paused = true)]
    async fn shutdown_wins_over_ready_qr_tick_and_refresh() {
        for elapsed in [0, 60, 80] {
            let (client, _transport) = create_iq_test_client().await;
            let collector = Arc::new(TestEventCollector::default());
            client.subscribe_handler(collector.clone()).detach();
            assert!(handle_iq(&client, &pair_device_iq().as_node_ref()).await);
            if elapsed > 0 {
                poll_until("first QR", || qr_codes_seen(&collector) == 1).await;
                tokio::time::advance(std::time::Duration::from_secs(elapsed)).await;
            }
            client.refresh_pairing_qr().await;
            client.signal_shutdown_sync();
            let seen = collector.events().len();
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            tokio::time::advance(std::time::Duration::from_secs(180)).await;
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            assert_eq!(collector.events().len(), seen, "elapsed={elapsed}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retired_qr_rotation_does_not_stop_new_session_at_exhaustion() {
        let (client, _transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        assert!(handle_iq(&client, &pair_device_iq().as_node_ref()).await);
        poll_until("first QR", || qr_codes_seen(&collector) == 1).await;
        client.notify_connection_shutdown();
        client.reset_connection_shutdown();
        for _ in 0..QR_REFS {
            tokio::time::advance(std::time::Duration::from_secs(61)).await;
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        }
        assert_eq!(qr_codes_seen(&collector), 1);
        assert!(!client.shutdown_signal().is_fired());
        assert!(handle_iq(&client, &pair_device_iq().as_node_ref()).await);
        poll_until("new session QR", || qr_codes_seen(&collector) == 2).await;
        client.signal_shutdown_sync();
    }

    #[tokio::test(start_paused = true)]
    async fn stopped_qr_task_cannot_start_on_a_replacement_connection() {
        let (client, _transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        assert!(handle_iq(&client, &pair_device_iq().as_node_ref()).await);
        client.notify_connection_shutdown();
        client.reset_connection_shutdown();
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(qr_codes_seen(&collector), 0);
        assert!(!client.shutdown_signal().is_fired());
    }

    #[tokio::test(start_paused = true)]
    async fn replacement_refs_cancel_the_old_rotation_before_its_first_poll() {
        let (client, _transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        // Omit the ACK ID so neither call yields to the transport task.
        let mut iq = pair_device_iq();
        iq.attrs.0.retain(|(key, _)| key != "id");
        assert!(handle_iq(&client, &iq.as_node_ref()).await);
        assert!(handle_iq(&client, &iq.as_node_ref()).await);
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(qr_codes_seen(&collector), 1);
        client.signal_shutdown_sync();
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_during_qr_rotation_releases_client_and_store() {
        let (client, transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        let iq = pair_device_iq();
        assert!(handle_iq(&client, &iq.as_node_ref()).await);
        poll_until("first QR", || qr_codes_seen(&collector) == 1).await;
        let weak = Arc::downgrade(&client);
        let released = client.store_release();
        let _ = client.shutdown().await;
        let _ = client.shutdown().await;
        let seen = collector.events().len();
        drop(client);
        drop(transport);
        poll_until("client release after shutdown", || weak.upgrade().is_none()).await;
        assert!(released.wait().now_or_never().is_some());
        tokio::time::advance(std::time::Duration::from_secs(180)).await;
        tokio::task::yield_now().await;
        assert_eq!(collector.events().len(), seen);
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_client_during_qr_rotation_releases_store() {
        let (client, transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        assert!(handle_iq(&client, &pair_device_iq().as_node_ref()).await);
        poll_until("first QR", || qr_codes_seen(&collector) == 1).await;
        let weak = Arc::downgrade(&client);
        let released = client.store_release();
        drop(client);
        drop(transport);
        poll_until("client release on drop", || weak.upgrade().is_none()).await;
        assert!(released.wait().now_or_never().is_some());
        poll_until("all dropped-client tasks to exit", || {
            tokio::runtime::Handle::current()
                .metrics()
                .num_alive_tasks()
                == 0
        })
        .await;
    }

    fn qr_codes_seen(collector: &Arc<TestEventCollector>) -> usize {
        collector
            .events()
            .iter()
            .filter(|e| matches!(&***e, Event::PairingQrCode(_)))
            .count()
    }

    /// Burn the whole rotation budget without a real-time wait.
    ///
    /// Each step waits for the code to actually be published before moving the
    /// clock: the rotation task must have registered its sleep first, or the
    /// jump lands before the timer exists and the deadline is simply pushed out
    /// of reach.
    async fn exhaust_qr_rotation(collector: &Arc<TestEventCollector>) {
        for nth in 1..=QR_REFS {
            poll_until("the next QR code to be published", || {
                qr_codes_seen(collector) >= nth
            })
            .await;
            // Longer than the first ref's 60s, which covers the 20s ones too.
            tokio::time::advance(std::time::Duration::from_secs(61)).await;
        }
    }

    fn pair_device_iq() -> Node {
        NodeBuilder::new("iq")
            .attrs([
                ("from", SERVER_JID.to_string()),
                ("type", "set".to_string()),
                ("id", "pair-1".to_string()),
                ("xmlns", "md".to_string()),
            ])
            .children([NodeBuilder::new("pair-device")
                .children((0..QR_REFS).map(|i| {
                    NodeBuilder::new("ref")
                        .bytes(format!("2@ref{i}").into_bytes())
                        .build()
                }))
                .build()])
            .build()
    }

    async fn set_pair_code_waiting(client: &Arc<Client>) {
        *client.pair_code_state.lock().await = PairCodeState::WaitingForPhoneConfirmation {
            pairing_ref: b"3@2:ref".to_vec(),
            phone_jid: "15551234567".to_string(),
            pair_code: "ABCD1234".to_string(),
            ephemeral_keypair: Box::new(KeyPair::generate(
                &mut rand::make_rng::<rand::rngs::StdRng>(),
            )),
            code_expires_at: wacore::time::Instant::now()
                + wacore::pair_code::PairCodeUtils::code_validity(),
            primary_hello_attempt_count: 0,
        };
    }

    /// Regression: the six payloads used to be built once, from a single
    /// snapshot, and handed to the rotation task. Anything that re-mints the ADV
    /// secret mid-rotation (see the `companion_reg_refresh` handler) then left
    /// every queued payload advertising a secret the server had retired, so a
    /// scan produced pairing data `handle_pair_success` verifies against the new
    /// one. WA Web builds each payload when it publishes the ref, not up front.
    #[tokio::test(start_paused = true)]
    async fn each_qr_payload_carries_the_adv_secret_of_its_own_moment() {
        use base64::Engine as _;

        let (client, _transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();

        let iq = pair_device_iq();
        assert!(handle_iq(&client, &iq.as_node_ref()).await);
        poll_until("the first QR code", || qr_codes_seen(&collector) >= 1).await;

        let rotated = crate::AdvSecretKey::from_bytes([7u8; 32]);
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetAdvSecretKey(
                rotated,
            ))
            .await;
        tokio::time::advance(std::time::Duration::from_secs(61)).await;
        poll_until("the second QR code", || qr_codes_seen(&collector) >= 2).await;

        let expected = base64::engine::general_purpose::STANDARD.encode(rotated);
        let codes: Vec<String> = collector
            .events()
            .iter()
            .filter_map(|e| match &**e {
                Event::PairingQrCode(qr) => Some(qr.code.clone()),
                _ => None,
            })
            .collect();
        assert!(
            !codes[0].contains(&expected),
            "the first code predates the rotation"
        );
        assert!(
            codes[1].contains(&expected),
            "a code published after the rotation must advertise the new secret"
        );
    }

    /// Regression: rotating the ADV secret has to reach the code already on
    /// screen, not just the next one. WA Web listens on `advSecretEventEmitter`
    /// and re-renders through the same path as a ref change
    /// (`Link/DeviceQrcode.react.js`); waiting out the current 20s or 60s ref
    /// leaves a QR whose scan produces pairing data verified against a secret
    /// that no longer matches.
    #[tokio::test(start_paused = true)]
    async fn rotating_the_adv_secret_re_emits_the_qr_on_screen() {
        use base64::Engine as _;

        let (client, _transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();

        let iq = pair_device_iq();
        assert!(handle_iq(&client, &iq.as_node_ref()).await);
        poll_until("the first QR code", || qr_codes_seen(&collector) >= 1).await;

        let rotated = crate::AdvSecretKey::from_bytes([7u8; 32]);
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetAdvSecretKey(
                rotated,
            ))
            .await;
        client.refresh_pairing_qr().await;

        // No clock movement: the current ref is nowhere near expiry.
        poll_until("the QR to be re-emitted", || qr_codes_seen(&collector) >= 2).await;
        let expected = base64::engine::general_purpose::STANDARD.encode(rotated);
        let codes: Vec<String> = collector
            .events()
            .iter()
            .filter_map(|e| match &**e {
                Event::PairingQrCode(qr) => Some(qr.code.clone()),
                _ => None,
            })
            .collect();
        assert!(
            codes[1].contains(&expected),
            "the re-emitted code must carry the new secret"
        );
        assert_eq!(
            codes[0].split(',').next(),
            codes[1].split(',').next(),
            "it is the same ref, re-rendered — not the next one"
        );
    }

    /// Regression: the pair-code lifetime the exhaustion guard has to respect is
    /// the link's, not the code's. A `primary_hello` accepted near the end of
    /// the validity window leaves `companion_finish` pending for up to a minute
    /// more, and tearing the socket down there kills a confirmation still on its
    /// way.
    #[tokio::test(start_paused = true)]
    async fn qr_exhaustion_keeps_the_socket_up_for_a_pending_pair_success() {
        let (client, _transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();

        let expired = wacore::time::Instant::ZERO;
        *client.pair_code_state.lock().await = PairCodeState::WaitingForPhoneConfirmation {
            pairing_ref: b"3@2:ref".to_vec(),
            phone_jid: "15551234567".to_string(),
            pair_code: "ABCD1234".to_string(),
            ephemeral_keypair: Box::new(KeyPair::generate(
                &mut rand::make_rng::<rand::rngs::StdRng>(),
            )),
            code_expires_at: expired,
            // Stage 2 ran: pair-success is still due.
            primary_hello_attempt_count: 1,
        };

        let iq = pair_device_iq();
        assert!(handle_iq(&client, &iq.as_node_ref()).await);
        exhaust_qr_rotation(&collector).await;
        poll_until("the QR rotation task to run out of refs", || {
            collector
                .events()
                .iter()
                .any(|e| matches!(&**e, Event::PairingQrCodesExhausted(_)))
        })
        .await;

        assert!(
            client.driver_running(Ordering::Relaxed),
            "a pending pair-success still needs this socket"
        );
    }

    /// Regression: a pair-code flow outlives the QR refs. WA Web's rotation
    /// timer (`Handle/PairDevice.js`) cancels itself and reports
    /// `UNPAIRED_IDLE` when the refs run out — it never closes the socket — so
    /// tearing the connection down here would kill a phone-number link that the
    /// server still considers open (and whose code we advertised for longer
    /// than the rotation budget).
    #[tokio::test(start_paused = true)]
    async fn qr_exhaustion_keeps_the_socket_up_while_a_pair_code_is_outstanding() {
        let (client, _transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        set_pair_code_waiting(&client).await;

        let iq = pair_device_iq();
        assert!(handle_iq(&client, &iq.as_node_ref()).await);

        exhaust_qr_rotation(&collector).await;
        poll_until("the QR rotation task to run out of refs", || {
            collector
                .events()
                .iter()
                .any(|e| matches!(&**e, Event::PairingQrCodesExhausted(x) if !x.disconnected))
        })
        .await;

        assert!(
            client.driver_running(Ordering::Relaxed),
            "exhausted QR refs must not tear down a connection a pair-code flow is still using"
        );
    }

    /// The companion still needs to hear that the QR codes are gone: WA Web
    /// switches the screen to `UNPAIRED_IDLE` ("click to reload"), which is the
    /// consumer's cue to reconnect. Without a pair-code flow in progress the
    /// legacy self-disconnect stays, so QR-only consumers keep the reconnect
    /// they already rely on.
    #[tokio::test(start_paused = true)]
    async fn qr_exhaustion_reports_itself_and_still_disconnects_a_qr_only_flow() {
        let (client, _transport) = create_iq_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();

        let iq = pair_device_iq();
        assert!(handle_iq(&client, &iq.as_node_ref()).await);

        exhaust_qr_rotation(&collector).await;
        poll_until("the QR rotation task to give up", || {
            collector
                .events()
                .iter()
                .any(|e| matches!(&**e, Event::PairingQrCodesExhausted(x) if x.disconnected))
        })
        .await;

        poll_until("the QR-only client to disconnect", || {
            !client.driver_running(Ordering::Relaxed)
        })
        .await;
    }
}
