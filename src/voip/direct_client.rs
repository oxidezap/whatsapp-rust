//! The native client's implementation of direct-call host capabilities.

use std::sync::Arc;

use async_trait::async_trait;
use wacore::message_processing::EncType;
use wacore::runtime::Runtime;
use wacore::stanza::call::OfferDeviceKey;
use wacore::stats::UnkeyableDevice;
use wacore_binary::{Jid, Node, Server};

use super::direct::{
    CallAckFuture, DeviceKeyPolicy, DirectCallHost, DirectCallKeys, DirectCallState, GroupCallHost,
    GroupLeave,
};
use super::facade::{drop_hosted_devices, keep_non_pkmsg_devices};
use crate::client::{CallError, Client};
use crate::send_observer::InternalSendObserver;

pub(crate) enum LeaveObserver {
    Required {
        _reservation: GroupLeave,
    },
    Revocable {
        queued: Arc<std::sync::Mutex<Option<GroupLeave>>>,
        writing: std::sync::OnceLock<GroupLeave>,
    },
}

impl wacore::socket::noise_socket::SendObserver for LeaveObserver {
    fn should_discard(&self) -> bool {
        // The producer can revoke a queued frame only until the writer claims it
        // before sealing. A claimed frame owns its reservation through transport completion.
        let Self::Revocable { queued, writing } = self else {
            return false;
        };
        let Some(leave) = queued.lock().unwrap_or_else(|p| p.into_inner()).take() else {
            return true;
        };
        writing.set(leave).is_err()
    }

    fn sending(&self) {}
    fn sent(&self) {}
}

impl Client {
    pub(super) async fn would_emit_pkmsg(
        &self,
        jid: &Jid,
    ) -> Result<bool, wacore::send::SessionPreflightError> {
        use wacore::types::jid::JidExt;
        let mut adapter = self.signal_adapter_from(self.persistence_manager.clone());
        wacore::send::pkmsg_would_be_emitted(&mut adapter.session_store, &jid.to_protocol_address())
            .await
    }

    pub(crate) fn direct_host(&self) -> Result<Arc<dyn DirectCallHost>, CallError> {
        self.self_weak
            .get()
            .and_then(std::sync::Weak::upgrade)
            .map(|client| client as Arc<dyn DirectCallHost>)
            .ok_or(CallError::CallEndedDuringSetup)
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl DirectCallHost for Client {
    fn call_state(&self) -> &DirectCallState {
        &self.voip_state().direct
    }

    fn runtime(&self) -> Arc<dyn Runtime> {
        self.runtime.clone()
    }

    fn own_lid(&self) -> Option<Jid> {
        self.lid()
    }

    fn own_pn(&self) -> Option<Jid> {
        self.pn()
    }

    async fn namespace_alias(&self, jid: &Jid) -> Option<Jid> {
        self.swap_pn_lid_namespace(jid).await
    }

    async fn learn_identity(
        &self,
        lid: &Jid,
        pn: &Jid,
        learning: super::direct::IdentityLearning,
        username: super::direct::CallerUsername,
    ) -> Result<(), CallError> {
        use crate::lid_pn_cache::LearningSource;
        use wacore::iq::abprops::web;

        if username == super::direct::CallerUsername::Present {
            let privacy = self.ab_props.snapshot().await;
            if (self.ab_props_fetch_enabled() && !privacy.applied_in_generation())
                || (privacy.is_enabled(web::USERNAME_CONTACT_DISPLAY)
                    && privacy.is_enabled(web::ENABLE_CALLING_PHONE_NUMBER_PRIVACY))
            {
                return Ok(());
            }
        }
        if learning == super::direct::IdentityLearning::CacheOnly {
            let client = self
                .self_weak
                .get()
                .and_then(std::sync::Weak::upgrade)
                .ok_or(CallError::CallEndedDuringSetup)?;
            client
                .learn_lid_pn_mapping_fast(&lid.user, &pn.user, LearningSource::Other, true)
                .await;
            Ok(())
        } else {
            self.add_lid_pn_mapping(&lid.user, &pn.user, LearningSource::Other)
                .await
                .map_err(|error| CallError::Setup(error.to_string()))
        }
    }

    fn is_connected(&self) -> bool {
        self.is_socket_connected()
    }

    fn generate_request_id(&self) -> String {
        Client::generate_request_id(self)
    }

    async fn resolve_peer(&self, peer: &Jid) -> Result<Jid, CallError> {
        if peer.server == Server::Lid {
            return Ok(peer.clone());
        }
        // Cache-aside: a durable mapping counts even while the in-process cache is cold, because
        // device discovery below can answer from a warm device list without learning it again.
        if let Some(lid) = self.resolve_recipient_to_lid(peer).await {
            return Ok(lid);
        }
        if let Some(lid) = self.lid_pn_cache.get_current_lid(&peer.user).await {
            return Ok(Jid::new(lid.as_str(), Server::Lid));
        }
        self.signal()
            .get_user_devices(std::slice::from_ref(peer))
            .await
            .map_err(|error| CallError::Setup(error.to_string()))?;
        self.lid_pn_cache
            .get_current_lid(&peer.user)
            .await
            .map(|lid| Jid::new(lid.as_str(), Server::Lid))
            .ok_or(CallError::Media(
                "no known LID for the PN callee; cannot derive media keys",
            ))
    }

    async fn prepare_keys(
        &self,
        peer: &Jid,
        plaintext: &[u8],
    ) -> Result<DirectCallKeys, CallError> {
        self.sending_identity_role()
            .validate()
            .map_err(|_| CallError::MissingDeviceIdentity)?;
        let epoch = self.call_state().epoch();
        let devices = GroupCallHost::user_devices(self, std::slice::from_ref(peer)).await?;
        self.call_state().ensure_epoch(epoch)?;
        self.encrypt_for_devices(
            &devices,
            plaintext,
            DeviceKeyPolicy::SkipUnverifiablePrekeys,
        )
        .await
    }

    async fn decrypt(
        &self,
        peer: &Jid,
        enc_type: EncType,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, CallError> {
        self.signal()
            .decrypt_message(peer, enc_type, ciphertext)
            .await
            .map_err(|error| match error {
                crate::features::SignalError::Protocol(error) => {
                    CallError::SignalProtocol(error.to_string())
                }
                error => CallError::Decrypt(error.to_string()),
            })
    }

    async fn read_token(
        &self,
        peer: &Jid,
    ) -> Result<Option<wacore::types::byte_roles::TcToken>, CallError> {
        Ok(self.lookup_tc_token_for_jid(peer).await)
    }

    async fn issue_token(&self, peer: &Jid) {
        if self.should_issue_tc_token(peer).await {
            self.issue_tc_token_after_send(peer).await;
        }
    }

    async fn send_node(&self, node: Node) -> Result<(), CallError> {
        Client::send_node(self, node).await.map_err(Into::into)
    }

    async fn send_node_in_epoch(&self, node: Node, epoch: u64) -> Result<(), CallError> {
        let socket = self.get_noise_socket()?;
        self.call_state().ensure_epoch(epoch)?;
        self.send_node_on_socket_observed(node, None, socket)
            .await?;
        Ok(())
    }

    async fn send_group_leave(&self, node: Node, reservation: GroupLeave) -> Result<(), CallError> {
        use crate::client::ClientError;
        use wacore::socket::noise_socket::NoiseSocket;
        let plaintext = self.marshal_checked_node(node)?;
        let socket = self.get_noise_socket()?;
        self.call_state().ensure_epoch(reservation.epoch())?;
        if reservation.is_required() {
            // The writer owns a required leave even if the caller's deadline expires.
            // If the queue itself is full, keep the same admission future alive.
            let mut admission = Box::pin(async move {
                let observer = InternalSendObserver::GroupLeave(LeaveObserver::Required {
                    _reservation: reservation,
                });
                socket
                    .enqueue_send_observed(plaintext.into(), Some(Box::new(observer)))
                    .await
            });
            let receiver = match futures::poll!(&mut admission) {
                std::task::Poll::Ready(result) => result,
                std::task::Poll::Pending => {
                    let (tx, rx) = futures::channel::oneshot::channel();
                    self.runtime.spawn_detached(Box::pin(async move {
                        let _ = tx.send(admission.await);
                    }));
                    rx.await.map_err(|_| CallError::CallEndedDuringSetup)?
                }
            }
            .map_err(ClientError::from)?;
            return NoiseSocket::await_send(receiver)
                .await
                .map_err(ClientError::from)
                .map_err(Into::into);
        }
        let queued = Arc::new(std::sync::Mutex::new(Some(reservation)));
        let observer = InternalSendObserver::GroupLeave(LeaveObserver::Revocable {
            queued: queued.clone(),
            writing: std::sync::OnceLock::new(),
        });
        let _revoke = scopeguard::guard(queued, |slot| {
            slot.lock().unwrap_or_else(|p| p.into_inner()).take();
        });
        let receiver = socket
            .enqueue_send_observed(plaintext.into(), Some(Box::new(observer)))
            .await
            .map_err(ClientError::from)?;
        NoiseSocket::await_send(receiver)
            .await
            .map_err(ClientError::from)?;
        Ok(())
    }

    fn watch_ack(&self, id: &str) -> Result<CallAckFuture, CallError> {
        let (receiver, generation) = self
            .try_register_ack_waiter(id)
            .ok_or_else(|| CallError::Response("duplicate call request id".into()))?;
        let guard = crate::request::ResponseWaiterGuard::new(
            self.response_waiters.clone(),
            id.to_owned(),
            generation,
        );
        Ok(Box::pin(async move {
            let _guard = guard;
            receiver
                .await
                .map(|node| node.to_owned_node())
                .map_err(|error| CallError::Response(error.to_string()))
        }))
    }

    fn as_group_host(&self) -> Option<&dyn GroupCallHost> {
        Some(self)
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl GroupCallHost for Client {
    fn sender_identity_role(&self) -> wacore::send::SenderIdentityRole {
        self.sending_identity_role()
    }

    fn registration_id(&self) -> Option<u32> {
        Some(
            self.persistence_manager
                .get_device_snapshot()
                .registration_id,
        )
    }

    async fn user_devices(&self, users: &[Jid]) -> Result<Vec<Jid>, CallError> {
        Ok(drop_hosted_devices(
            self.signal()
                .get_user_devices(users)
                .await
                .map_err(|error| CallError::Setup(error.to_string()))?,
        ))
    }

    async fn group_participants(&self, group: &Jid) -> Result<Vec<Jid>, CallError> {
        self.groups()
            .routing_info(group)
            .await
            .map(|info| info.participants.clone())
            .map_err(|error| CallError::Setup(error.to_string()))
    }

    async fn voice_chat_participants(&self, group: &Jid) -> Result<Vec<Jid>, CallError> {
        self.groups()
            .routing_info_with_freshness(group, crate::cache::Freshness::Refresh)
            .await
            .map(|info| info.participants.clone())
            .map_err(|error| CallError::Setup(error.to_string()))
    }

    async fn prepare_device_sessions(&self, devices: &[Jid]) -> Result<(), CallError> {
        let epoch = self.call_state().epoch();
        self.signal()
            .assert_sessions(devices)
            .await
            .map_err(|error| CallError::Setup(error.to_string()))?;
        self.call_state().ensure_epoch(epoch)
    }

    async fn encrypt_for_devices(
        &self,
        devices: &[Jid],
        plaintext: &[u8],
        policy: DeviceKeyPolicy,
    ) -> Result<DirectCallKeys, CallError> {
        let sender_role = self.sending_identity_role();
        sender_role
            .validate()
            .map_err(|_| CallError::MissingDeviceIdentity)?;
        let epoch = self.call_state().epoch();
        if devices.is_empty() {
            return Err(CallError::NoDevices);
        }
        let ring_devices = devices.to_vec();
        let mut devices = ring_devices.clone();
        let needs_identity_check = self
            .persistence_manager()
            .get_device_snapshot()
            .account
            .is_none()
            && wacore::send::needs_device_identity_for_role(true, None, sender_role).is_err();
        // Skipping probes before sessions exist, so a device with no session counts as a pkmsg
        // and is left out. Requiring all asserts first: the probe then sees the sessions the
        // encrypt will use, and any pkmsg among them fails the request.
        if policy == DeviceKeyPolicy::RequireAll {
            self.signal()
                .assert_sessions(&devices)
                .await
                .map_err(|error| CallError::Setup(error.to_string()))?;
            self.call_state().ensure_epoch(epoch)?;
        }
        if needs_identity_check {
            let lock_jids = self.build_session_lock_keys(&devices).await;
            let guards = self.session_guards_for(&lock_jids).await;
            self.call_state().ensure_epoch(epoch)?;
            let mut would_pkmsg = Vec::with_capacity(devices.len());
            for device in &devices {
                self.call_state().ensure_epoch(epoch)?;
                would_pkmsg.push(
                    self.would_emit_pkmsg(device)
                        .await
                        .map_err(|error| CallError::Setup(error.to_string()))?,
                );
            }
            if policy == DeviceKeyPolicy::RequireAll {
                if would_pkmsg.iter().any(|pkmsg| *pkmsg) {
                    return Err(CallError::MissingDeviceIdentity);
                }
                // Encrypt under the guards the preflight read the sessions with: released in
                // between, a session deletion could leave one recipient unkeyed after the others'
                // ratchets had already advanced.
                return encrypt_call_keys_under(
                    self,
                    guards,
                    &devices,
                    &ring_devices,
                    plaintext,
                    epoch,
                )
                .await;
            }
            drop(guards);
            devices = keep_non_pkmsg_devices(devices, &would_pkmsg)?;
        }
        if policy != DeviceKeyPolicy::RequireAll {
            self.signal()
                .assert_sessions(&devices)
                .await
                .map_err(|error| CallError::Setup(error.to_string()))?;
            self.call_state().ensure_epoch(epoch)?;
        }
        encrypt_known_call_keys(self, &devices, &ring_devices, plaintext).await
    }
}

/// Kept separate from discovery for native callers that already resolved and locked their device set.
pub(crate) async fn encrypt_known_call_keys(
    client: &Client,
    devices: &[Jid],
    ring_devices: &[Jid],
    plaintext: &[u8],
) -> Result<DirectCallKeys, CallError> {
    let sender_role = client.sending_identity_role();
    sender_role
        .validate()
        .map_err(|_| CallError::MissingDeviceIdentity)?;
    let epoch = client.voip_state().direct.epoch();
    let lock_jids = client.build_session_lock_keys(devices).await;
    let guards = client.session_guards_for(&lock_jids).await;
    encrypt_call_keys_under(client, guards, devices, ring_devices, plaintext, epoch).await
}

/// Encrypt with the session guards the caller already holds for `devices`.
async fn encrypt_call_keys_under(
    client: &Client,
    guards: Vec<async_lock::MutexGuardArc<()>>,
    devices: &[Jid],
    ring_devices: &[Jid],
    plaintext: &[u8],
    epoch: u64,
) -> Result<DirectCallKeys, CallError> {
    let sender_role = client.sending_identity_role();
    let raw = {
        client.voip_state().direct.ensure_epoch(epoch)?;
        let plan = wacore::send::SessionPlan::assume_ready(devices.len());
        let mut adapter = client.signal_adapter().with_session_fence(guards);
        let mut stores = adapter.as_signal_stores();
        let raw = wacore::send::encrypt_for_devices_with_sessions_raw(
            &*client.runtime,
            &mut stores,
            devices,
            plaintext,
            plan,
        )
        .await;
        client
            .stats
            .record_unkeyable_devices(UnkeyableDevice::Encrypt, raw.unkeyed_at_encrypt);
        raw
    };
    let raw = wacore::session_engine::publication::PreparedSignal::new(raw).begin_commit();
    let confirmation = client
        .confirm_signal_state_pre_wire(None)
        .await
        .map_err(|error| CallError::Setup(error.to_string()))?;
    let raw = raw.confirm(confirmation).into_payload();
    let device_keys: Vec<OfferDeviceKey> = devices
        .iter()
        .filter_map(|device| raw.devices.iter().find(|entry| &entry.device_jid == device))
        .map(|entry| OfferDeviceKey {
            device_jid: entry.device_jid.clone(),
            ciphertext: entry.ciphertext.clone(),
            enc_type: entry.enc_type.to_string(),
        })
        .collect();
    if device_keys.is_empty() {
        return Err(CallError::NoDevices);
    }
    let account = client
        .persistence_manager()
        .get_device_snapshot()
        .account
        .clone();
    let device_identity = wacore::send::needs_device_identity_for_role(
        raw.includes_prekey_message,
        account.as_deref(),
        sender_role,
    )
    .map_err(|_| CallError::MissingDeviceIdentity)?;
    Ok(DirectCallKeys {
        device_keys,
        ring_devices: ring_devices.to_vec(),
        device_identity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore_binary::{OwnedNodeRef, builder::NodeBuilder};

    #[tokio::test]
    async fn ack_registration_is_immediate_and_cancelled_future_releases_it() {
        let client = crate::test_utils::create_test_client().await;
        let first = client.watch_ack("DIRECT-WAITER").expect("reserve waiter");
        assert!(client.try_register_ack_waiter("DIRECT-WAITER").is_none());
        drop(first);
        let second = client
            .watch_ack("DIRECT-WAITER")
            .expect("release on cancellation");
        drop(second);
        assert!(client.try_register_ack_waiter("DIRECT-WAITER").is_some());
    }

    #[tokio::test]
    async fn ack_error_metadata_survives_host_correlation_without_query_coercion() {
        let client = crate::test_utils::create_test_client().await;
        let ack = NodeBuilder::new("ack")
            .attr("id", "DIRECT-ERROR")
            .attr("class", "call")
            .attr("type", "offer")
            .attr("error", "synthetic-error")
            .attr("code", "503")
            .build();
        let waiting = client
            .watch_ack("DIRECT-ERROR")
            .expect("reserve before receipt");
        let bytes = wacore_binary::marshal::marshal_ref(&ack.as_node_ref()).expect("marshal ack");
        let parsed = OwnedNodeRef::new(
            wacore_binary::util::unpack(&bytes)
                .expect("unpack")
                .into_owned(),
        )
        .expect("parse ack");
        assert!(client.handle_ack_response_owned(parsed));
        let received = waiting
            .await
            .expect("raw ack remains a successful host result");
        assert_eq!(received, ack);
        assert!(client.try_register_ack_waiter("DIRECT-ERROR").is_some());
    }

    #[tokio::test]
    async fn resolve_peer_reads_a_durable_mapping_the_in_process_cache_lacks() {
        use wacore::store::traits::LidPnMappingEntry;
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .backend()
            .put_lid_mapping(&LidPnMappingEntry {
                lid: "100000000000077".into(),
                phone_number: "15550000077".into(),
                created_at: 0,
                updated_at: 0,
                learning_source: "test".into(),
            })
            .await
            .expect("durable mapping");
        assert!(
            client
                .lid_pn_cache
                .get_current_lid("15550000077")
                .await
                .is_none()
        );
        assert_eq!(
            DirectCallHost::resolve_peer(&*client, &Jid::pn("15550000077"))
                .await
                .expect("resolved from the durable mapping"),
            Jid::lid("100000000000077")
        );
    }

    #[tokio::test]
    async fn native_and_host_paths_share_the_same_registry_and_transition_lane() {
        let client = crate::test_utils::create_test_client().await;
        let host = client.direct_host().expect("host from native lifetime");
        assert!(Arc::ptr_eq(
            host.call_state().registry(),
            &client.call_registry()
        ));
        assert!(Arc::ptr_eq(
            &host.call_state().transition("DIRECT-LANE"),
            &client.answer_transition_lock("DIRECT-LANE"),
        ));
    }
}
