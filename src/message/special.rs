//! Special message types: newsletter, app-state key share, sender-key distribution.

use super::*;

const APP_STATE_KEY_SHARE_SEND_ATTEMPTS: u8 = 3;
const APP_STATE_KEY_SHARE_SEND_RETRY: std::time::Duration = std::time::Duration::from_secs(1);

fn app_state_key_share_requires_reconnect(error: &(dyn std::error::Error + 'static)) -> bool {
    crate::ErrorChainExt::is_transport_unavailable(error)
}

impl Client {
    /// Handles a newsletter plaintext message.
    /// Newsletters are not E2E encrypted and use the <plaintext> tag directly.
    /// They never carry a `secret_encrypted_message`, so no messageSecret is
    /// stored or retained for newsletter chats (no newsletter retention class).
    ///
    /// Returns whether the stanza reached a terminal outcome the caller
    /// should transport-ack. Decoded messages ack only once dispatch reports
    /// durable acceptance; a buffered, deferred or failed dispatch withholds
    /// the ack so the stanza stays recoverable. Missing or undecodable
    /// plaintext is terminal for this stanza and acks, as the enqueue ack
    /// did before this owner moved into the lane.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.newsletter", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), msg_id = %info.id)))]
    pub(crate) async fn handle_newsletter_message(
        self: &Arc<Self>,
        node: &NodeRef<'_>,
        info: &Arc<MessageInfo>,
        lane_shutdown: &wacore::runtime::ShutdownSignal,
    ) -> bool {
        let Some(plaintext_node) = node.get_optional_child_by_tag(&["plaintext"]) else {
            log::warn!(
                "[msg:{}] Received newsletter message without <plaintext> child: {}",
                info.id,
                node.tag
            );
            return true;
        };

        if let Some(bytes) = plaintext_node.content_bytes() {
            match waproto::codec::message_decode(bytes) {
                Ok(msg) => {
                    log::info!(
                        "[msg:{}] Received newsletter plaintext message from {}",
                        info.id,
                        info.source.chat.observe()
                    );
                    matches!(
                        self.dispatch_shared_message_with_carrier(
                            Arc::new(msg),
                            info,
                            false,
                            None,
                            None,
                            (None, None, Some(lane_shutdown)),
                        )
                        .await,
                        InboundCommitState::Durable
                    )
                }
                Err(e) => {
                    log::warn!(
                        "[msg:{}] Failed to decode newsletter plaintext: {e}",
                        info.id
                    );
                    true
                }
            }
        } else {
            log::debug!(
                "[msg:{}] Newsletter <plaintext> node from {} had no content bytes; skipping decode",
                info.id,
                info.source.chat.observe()
            );
            true
        }
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.recv.appstate_key_share", level = "debug", skip_all)
    )]
    pub(crate) async fn handle_app_state_sync_key_share(
        &self,
        keys: &wa::message::AppStateSyncKeyShare,
    ) {
        struct KeyComponents<'a> {
            key_id: crate::AppStateKeyId,
            data: &'a [u8],
            fingerprint_bytes: Vec<u8>,
            timestamp: i64,
        }

        /// Extract components from an AppStateSyncKey for storage.
        fn extract_key_components(key: &wa::message::AppStateSyncKey) -> Option<KeyComponents<'_>> {
            let key_id = key.key_id.as_option()?.key_id.as_ref()?;
            let key_data = key.key_data.as_option()?;
            let fingerprint = key_data.fingerprint.as_option()?;
            // Anything but a 32-byte master key opens nothing, and storing one
            // would put it over the keys already held under its id.
            let data = key_data.key_data.as_ref().filter(|data| data.len() == 32)?;
            Some(KeyComponents {
                key_id: crate::AppStateKeyId::from_vec(key_id.to_vec()),
                data,
                fingerprint_bytes: waproto::codec::app_state_sync_key_fingerprint_to_vec(
                    fingerprint,
                ),
                timestamp: key_data.timestamp.unwrap_or_default(),
            })
        }

        let device_snapshot = self.persistence_manager.get_device_snapshot();
        let key_store = device_snapshot.backend.clone();
        drop(device_snapshot);

        let mut stored_count = 0;
        let mut failed_count = 0;
        let mut fulfilled_request_ids = Vec::new();

        for key in &keys.keys {
            if let Some(components) = extract_key_components(key) {
                let new_key = crate::store::traits::AppStateSyncKey {
                    key_data: wacore::types::byte_roles::AppStateKeyData::from_vec(
                        components.data.to_vec(),
                    ),
                    fingerprint: wacore::types::byte_roles::AppStateKeyFingerprint::from_vec(
                        components.fingerprint_bytes,
                    ),
                    timestamp: components.timestamp,
                };

                if let Err(e) = key_store.set_sync_key(&components.key_id, new_key).await {
                    log::error!(
                        "Failed to store app state sync key {:02x?}: {:?}",
                        components.key_id.as_slice(),
                        e
                    );
                    failed_count += 1;
                } else {
                    stored_count += 1;
                    fulfilled_request_ids.push(components.key_id.clone());
                }
            }
        }

        if !fulfilled_request_ids.is_empty() {
            let mut requests = self.app_state_key_requests.lock().await;
            for key_id in fulfilled_request_ids {
                requests.remove(&key_id);
            }
        }

        if stored_count > 0 || failed_count > 0 {
            log::info!(
                target: "Client/AppState",
                "Processed app state key share: {} stored, {} failed.",
                stored_count,
                failed_count
            );
        }

        // A share can put another key under an id this process already expanded,
        // also when the store reports a failure after committing it.
        if (stored_count > 0 || failed_count > 0)
            && let Some(processor) = self.app_state_processor.get()
        {
            processor.clear_key_cache().await;
        }

        // Mark that keys have arrived (idempotent) and wake every waiter. Notifying
        // on each share, not just the first, lets the app-state retry loop repair
        // multiple missing keys one share at a time.
        if stored_count > 0 {
            self.initial_app_state_keys_received
                .store(true, Ordering::Relaxed);
            self.initial_keys_synced_notifier.notify(usize::MAX);
        }
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.recv.appstate_key_request.prepare", level = "debug", skip_all, fields(count = request.key_ids.len()), err(Debug))
    )]
    pub(super) async fn build_app_state_sync_key_share(
        &self,
        request: &wa::message::AppStateSyncKeyRequest,
    ) -> Result<wa::message::AppStateSyncKeyShare, crate::send::SendError> {
        #[cfg(test)]
        if self
            .app_state_key_share_prepare_test_failures
            .try_update(Ordering::AcqRel, Ordering::Acquire, |remaining| {
                remaining.checked_sub(1)
            })
            .is_ok()
        {
            return Err(crate::send::SendInternalError::AppStateKeySharePrepareFailed.into());
        }

        let device_snapshot = self.persistence_manager.get_device_snapshot();
        let key_store = device_snapshot.backend.clone();
        drop(device_snapshot);

        let mut keys = Vec::with_capacity(request.key_ids.len());
        for requested in &request.key_ids {
            let Some(key_id) = requested.key_id.as_deref() else {
                continue;
            };
            let key_data = if let Some(stored) = key_store
                .get_sync_key(&crate::AppStateKeyId::from_vec(key_id.to_vec()))
                .await?
            {
                match waproto::codec::app_state_sync_key_fingerprint_decode(
                    stored.fingerprint.as_slice(),
                ) {
                    Ok(fingerprint) => waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::AppStateSyncKeyData::default();
                        proto.key_data = Some(stored.key_data.into_vec());
                        proto.fingerprint = waproto::protobuf::MessageField::some(fingerprint);
                        proto.timestamp = Some(stored.timestamp);
                        proto
                    }),
                    Err(error) => {
                        warn!(target: "Client/AppState", "Stored app-state key fingerprint is invalid; returning orphan: {error}");
                        waproto::protobuf::MessageField::default()
                    }
                }
            } else {
                waproto::protobuf::MessageField::default()
            };
            keys.push({
                let mut proto = wa::message::AppStateSyncKey::default();
                proto.key_id = waproto::protobuf::MessageField::some(requested.clone());
                proto.key_data = key_data;
                proto
            });
        }

        Ok({
            let mut proto = wa::message::AppStateSyncKeyShare::default();
            proto.keys = keys;
            proto
        })
    }

    pub(crate) fn schedule_app_state_sync_key_share(
        self: &Arc<Self>,
        requester: Jid,
        request: wa::message::AppStateSyncKeyRequest,
        mut commit_ticket: Option<InboundCommitTicket>,
    ) {
        let weak = Arc::downgrade(self);
        let runtime = self.runtime.clone();
        let message_id = self.generate_message_id_at(self.runtime.wall_time_secs_u64());
        self.runtime
            .spawn(Box::pin(async move {
                let mut attempt = 0;
                let mut retry_delay = APP_STATE_KEY_SHARE_SEND_RETRY;
                let mut reconnect_after = None;
                let mut message = None;

                loop {
                    let wait_deadline =
                        runtime.monotonic_time() + Client::DEFAULT_OFFLINE_SYNC_TIMEOUT;
                    loop {
                        let Some(client) = weak.upgrade() else {
                            return;
                        };
                        let listener = client.offline_sync_notifier.listen();
                        let commit_ready = match commit_ticket
                            .as_ref()
                            .map(InboundCommitTicket::state)
                        {
                            Some(InboundCommitTicketState::Pending) => false,
                            Some(InboundCommitTicketState::Dropped) => return,
                            Some(InboundCommitTicketState::Durable) => {
                                commit_ticket = None;
                                true
                            }
                            None => true,
                        };
                        let ready = commit_ready
                            && client
                                .offline_sync_completed
                                .load(Ordering::Acquire)
                            && !client.inbound_commit_batch.is_active()
                            && reconnect_after.is_none_or(|generation| {
                                client
                                    .connection_generation
                                    .load(Ordering::Acquire)
                                    != generation
                            });
                        drop(client);

                        if ready {
                            reconnect_after = None;
                            break;
                        }
                        let remaining = wait_deadline
                            .saturating_duration_since(runtime.monotonic_time());
                        if remaining.is_zero()
                            || wacore::runtime::timeout(&*runtime, remaining, listener)
                                .await
                                .is_err()
                        {
                            warn!(
                                "Dropping deferred app-state key share to {} after offline sync timeout",
                                requester.observe()
                            );
                            return;
                        }
                    }

                    let Some(client) = weak.upgrade() else {
                        return;
                    };
                    let send_generation = client
                        .connection_generation
                        .load(Ordering::Acquire);
                    let Some(flush_guard) = client.outbound_flush.try_track() else {
                        reconnect_after = Some(send_generation);
                        drop(client);
                        continue;
                    };
                    let result = match message.as_ref() {
                        Some(message) => {
                            client
                                .send_app_state_sync_key_share_once(
                                    &requester,
                                    message,
                                    &message_id,
                                )
                                .await
                        }
                        None => match client.build_app_state_sync_key_share(&request).await {
                            Ok(share) => {
                                let prepared = { let mut proto_ = wa::Message::default(); proto_.protocol_message = waproto::protobuf::MessageField::some(
                                        { let mut proto_ = wa::message::ProtocolMessage::default(); proto_.r#type = Some(
                                                wa::message::protocol_message::Type::AppStateSyncKeyShare,
                                            ); proto_.app_state_sync_key_share = waproto::protobuf::MessageField::some(
                                                share,
                                            ); proto_ },
                                    ); proto_ };
                                let result = client
                                    .send_app_state_sync_key_share_once(
                                        &requester,
                                        &prepared,
                                        &message_id,
                                    )
                                    .await;
                                message = Some(prepared);
                                result
                            }
                            Err(error) => Err(error),
                        },
                    };
                    drop(flush_guard);
                    drop(client);

                    let Err(error) = result else {
                        return;
                    };
                    attempt += 1;
                    warn!(
                        "App-state key share to {} failed (attempt {attempt}/{APP_STATE_KEY_SHARE_SEND_ATTEMPTS}): {error}",
                        requester.observe()
                    );
                    if attempt >= APP_STATE_KEY_SHARE_SEND_ATTEMPTS {
                        return;
                    }

                    if app_state_key_share_requires_reconnect(&error) {
                        reconnect_after = Some(send_generation);
                    } else {
                        runtime.sleep(retry_delay).await;
                    }
                    retry_delay = retry_delay.saturating_mul(2);
                }
            }))
            .detach();
    }

    async fn send_app_state_sync_key_share_once(
        &self,
        requester: &Jid,
        message: &wa::Message,
        message_id: &str,
    ) -> Result<(), crate::send::SendError> {
        self.ensure_e2e_sessions(std::slice::from_ref(requester))
            .await?;
        self.send_message_impl(
            requester.clone(),
            message,
            crate::send::SendPipelineOptions {
                request_id: Some(message_id),
                peer: true,
                ..Default::default()
            },
        )
        .await?;
        Ok(())
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.skdm", level = "debug", skip_all, fields(group = %group_jid.observe(), sender = %sender_jid.observe())))]
    pub(crate) async fn handle_sender_key_distribution_message(
        self: &Arc<Self>,
        group_jid: &Jid,
        sender_jid: &Jid,
        message_id: &str,
        axolotl_bytes: &[u8],
    ) -> Result<(), crate::features::SignalError> {
        if let Err(e) = self
            .signal()
            .process_sender_key_distribution_cached(group_jid, sender_jid, axolotl_bytes)
            .await
        {
            // A malformed payload is what the sender put in the field, not a
            // fault of ours, and WA Web logs that one at WARN too. Everything
            // else reaching here is ours — `load_sender_key` surfaces storage
            // failures as `Protocol(BackendError)` — and a deployment alerting
            // on ERROR has to keep seeing those.
            //
            // The message id is what separates one peer resending a bad stanza
            // from a peer whose every stanza is bad, and a burst of
            // redeliveries is the shape this arrives in.
            if matches!(e, crate::features::SignalError::InvalidInput(_)) {
                log::warn!(
                    "[msg:{}] Failed to process SenderKeyDistributionMessage from {}: {:?}",
                    message_id,
                    sender_jid.observe(),
                    e
                );
            } else {
                log::error!(
                    "[msg:{}] Failed to process SenderKeyDistributionMessage from {}: {:?}",
                    message_id,
                    sender_jid.observe(),
                    e
                );
            }
            Err(e)
        } else {
            log::debug!(
                "Successfully processed sender key distribution for group {} from {}",
                group_jid.observe(),
                sender_jid.observe()
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::app_state_key_share_requires_reconnect;

    #[test]
    fn key_share_reconnects_for_direct_and_iq_connection_loss() {
        use wacore_binary::builder::NodeBuilder;

        let direct = crate::client::ClientError::NotConnected;
        assert!(app_state_key_share_requires_reconnect(&direct));

        let iq = crate::request::IqError::NotConnected;
        assert!(app_state_key_share_requires_reconnect(&iq));

        let channel_closed = crate::request::IqError::InternalChannelClosed;
        assert!(app_state_key_share_requires_reconnect(&channel_closed));

        let disconnected =
            crate::request::IqError::Disconnected(Box::new(NodeBuilder::new("disconnect").build()));
        assert!(app_state_key_share_requires_reconnect(&disconnected));

        let non_transport = std::io::Error::other("pre-wire failure");
        assert!(!app_state_key_share_requires_reconnect(&non_transport));
    }
}

#[cfg(test)]
mod enc_padding_version_tests {
    use super::*;
    use wacore_binary::builder::NodeBuilder;

    #[test]
    fn out_of_range_enc_padding_version_does_not_alias_version_3() {
        // 259 narrows to 3 as a u8, and version 3 skips PKCS unpadding.
        for (version, expected) in [
            (None, 2u8),
            (Some("3"), 3),
            (Some("255"), 255),
            (Some("256"), 2),
            (Some("259"), 2),
        ] {
            let mut builder = NodeBuilder::new("enc")
                .attr("type", "msg")
                .bytes(vec![1, 2, 3]);
            if let Some(version) = version {
                builder = builder.attr("v", version);
            }
            let node = builder.build();
            let payload = EncPayload::from_node_ref(&node.as_node_ref(), 0).expect("enc payload");
            assert_eq!(payload.padding_version, expected, "v={version:?}");
        }
    }
}
