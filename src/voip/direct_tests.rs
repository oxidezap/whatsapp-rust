//! Standalone call control against a synthetic host. No authenticated Client or ratchet store.

use portable_atomic::AtomicU64;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::channel::oneshot;
use wacore::message_processing::EncType;
use wacore::messages::MessageUtils;
use wacore::runtime::Runtime;
use wacore::stanza::call::{CAPABILITY_OFFER, OfferDeviceKey, parse_call_stanza};
use wacore::voip_control::fake_backend::FakeMediaBackend;
use wacore::voip_control::registry::CallRegistry;
use wacore::voip_control::{
    AudioSink, AudioSource, CallDirection, MediaOpenContext, MediaSessionKey, MediaSessionSpec,
    MediaSetupError, VoipMediaBackend, VoipMediaSession,
};
use wacore_binary::{Jid, Node, Server, builder::NodeBuilder};

use super::direct::{
    self, CallAckFuture, DeviceKeyPolicy, DirectCallHost, DirectCallKeys, DirectCallState,
    GroupCallHost,
};
use crate::CallError;

fn own() -> Jid {
    Jid::new("111111111111111", Server::Lid).with_device(1)
}
fn peer() -> Jid {
    Jid::new("222222222222222", Server::Lid)
}

#[derive(Default)]
struct Backend {
    sessions: FakeMediaBackend,
    opened: Mutex<Vec<MediaSessionSpec>>,
    fail_open: AtomicBool,
    opened_signal: tokio::sync::Notify,
}

#[async_trait]
impl VoipMediaBackend for Backend {
    fn reserve(
        &self,
        key: &MediaSessionKey,
        direction: CallDirection,
    ) -> Arc<dyn VoipMediaSession> {
        self.sessions.reserve(key, direction)
    }

    async fn open(
        &self,
        spec: MediaSessionSpec,
        mut context: MediaOpenContext,
    ) -> Result<(), MediaSetupError> {
        if self.fail_open.load(Ordering::Relaxed) {
            return Err(MediaSetupError::Backend(
                "synthetic media setup failure".into(),
            ));
        }
        self.opened.lock().unwrap().push(spec);
        self.opened_signal.notify_one();
        if let Some(connected) = context.on_media_connected.take() {
            connected();
        }
        Ok(())
    }
}

type AckMap = Arc<Mutex<HashMap<String, (u64, oneshot::Sender<Node>)>>>;
struct AckLease {
    map: AckMap,
    id: String,
    generation: u64,
    released: async_channel::Sender<String>,
}
impl Drop for AckLease {
    fn drop(&mut self) {
        let mut map = self.map.lock().unwrap();
        if map
            .get(&self.id)
            .is_some_and(|(generation, _)| *generation == self.generation)
        {
            map.remove(&self.id);
        }
        let _ = self.released.try_send(self.id.clone());
    }
}

/// Runs once inside a host call, standing in for whatever else happens during that await.
type OnceHook = Mutex<Option<Box<dyn FnOnce() + Send>>>;

struct Host {
    state: DirectCallState,
    backend: Arc<Backend>,
    sent: Mutex<Vec<Node>>,
    plaintexts: Mutex<Vec<Vec<u8>>>,
    decryptions: Mutex<Vec<(Jid, EncType, Vec<u8>)>>,
    next: AtomicU64,
    own_identity: Option<Jid>,
    resolved_peer: Jid,
    resolutions: AtomicU64,
    connected: AtomicBool,
    fail_keys: AtomicBool,
    fail_token: AtomicBool,
    fail_decrypt: AtomicBool,
    fail_send: AtomicBool,
    gate_offer: AtomicBool,
    gate_sends: AtomicBool,
    without_group_support: AtomicBool,
    fail_learn: AtomicBool,
    during_group_ack: OnceHook,
    during_session_prepare: OnceHook,
    disconnect_during_keys: AtomicBool,
    disconnect_during_token: AtomicBool,
    disconnect_during_watch: AtomicBool,
    disconnect_during_decrypt: AtomicBool,
    ack: AckMap,
    encryptions: Mutex<Vec<(Vec<Jid>, DeviceKeyPolicy)>>,
    released_tx: async_channel::Sender<String>,
    released_rx: async_channel::Receiver<String>,
}

impl Host {
    fn new() -> Arc<Self> {
        let registry = Arc::new(CallRegistry::new());
        let backend = Arc::new(Backend::default());
        assert!(registry.install_backend(backend.clone()));
        let (released_tx, released_rx) = async_channel::bounded(64);
        Arc::new(Self {
            state: DirectCallState::new(registry),
            backend,
            sent: Mutex::new(Vec::new()),
            plaintexts: Mutex::new(Vec::new()),
            decryptions: Mutex::new(Vec::new()),
            next: AtomicU64::new(0),
            own_identity: Some(own()),
            resolved_peer: peer(),
            resolutions: AtomicU64::new(0),
            connected: AtomicBool::new(true),
            fail_keys: AtomicBool::new(false),
            fail_token: AtomicBool::new(false),
            fail_decrypt: AtomicBool::new(false),
            fail_send: AtomicBool::new(false),
            gate_offer: AtomicBool::new(false),
            gate_sends: AtomicBool::new(false),
            without_group_support: AtomicBool::new(false),
            fail_learn: AtomicBool::new(false),
            during_group_ack: Mutex::new(None),
            during_session_prepare: Mutex::new(None),
            disconnect_during_keys: AtomicBool::new(false),
            disconnect_during_token: AtomicBool::new(false),
            disconnect_during_watch: AtomicBool::new(false),
            disconnect_during_decrypt: AtomicBool::new(false),
            ack: Arc::new(Mutex::new(HashMap::new())),
            encryptions: Mutex::new(Vec::new()),
            released_tx,
            released_rx,
        })
    }

    fn assert_empty(&self) {
        assert_eq!(self.state.registry().memory_stats().entries, 0);
        assert!(self.state.pending_outgoing_calls.lock().unwrap().is_empty());
        assert!(self.ack.lock().unwrap().is_empty());
    }

    fn forget_ack(&self, id: &str) {
        self.ack.lock().unwrap().remove(id);
    }
}

#[async_trait]
impl DirectCallHost for Host {
    fn call_state(&self) -> &DirectCallState {
        &self.state
    }
    fn runtime(&self) -> Arc<dyn Runtime> {
        Arc::new(crate::runtime_impl::TokioRuntime)
    }
    fn own_lid(&self) -> Option<Jid> {
        self.own_identity.clone()
    }
    fn own_pn(&self) -> Option<Jid> {
        Some(Jid::new("15550001111", Server::Pn).with_device(1))
    }
    async fn namespace_alias(&self, _peer: &Jid) -> Option<Jid> {
        None
    }
    async fn learn_identity(
        &self,
        _lid: &Jid,
        _pn: &Jid,
        _learning: direct::IdentityLearning,
        _username: direct::CallerUsername,
    ) -> Result<(), CallError> {
        if self.fail_learn.load(Ordering::Relaxed) {
            return Err(CallError::Setup("synthetic identity store failure".into()));
        }
        Ok(())
    }
    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }
    fn generate_request_id(&self) -> String {
        format!("DIRECT-{}", self.next.fetch_add(1, Ordering::Relaxed))
    }
    async fn resolve_peer(&self, _peer: &Jid) -> Result<Jid, CallError> {
        self.resolutions.fetch_add(1, Ordering::Relaxed);
        Ok(self.resolved_peer.clone())
    }
    async fn prepare_keys(
        &self,
        _peer: &Jid,
        plaintext: &[u8],
    ) -> Result<DirectCallKeys, CallError> {
        if self.fail_keys.load(Ordering::Relaxed) {
            return Err(CallError::Setup("synthetic key commit failure".into()));
        }
        if self.disconnect_during_keys.load(Ordering::Relaxed) {
            self.connected.store(false, Ordering::Release);
            direct::disconnect(self);
            self.connected.store(true, Ordering::Release);
        }
        self.plaintexts.lock().unwrap().push(plaintext.to_vec());
        Ok(DirectCallKeys {
            device_keys: vec![OfferDeviceKey {
                device_jid: peer().with_device(2),
                ciphertext: vec![0x21, 0x22],
                enc_type: "msg".into(),
            }],
            ring_devices: vec![peer().with_device(0), peer().with_device(2)],
            device_identity: None,
        })
    }
    async fn decrypt(
        &self,
        peer: &Jid,
        enc_type: EncType,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, CallError> {
        self.decryptions
            .lock()
            .unwrap()
            .push((peer.clone(), enc_type, ciphertext.to_vec()));
        if self.fail_decrypt.load(Ordering::Relaxed) {
            return Err(CallError::Decrypt("synthetic decrypt failure".into()));
        }
        if self.disconnect_during_decrypt.swap(false, Ordering::AcqRel) {
            self.connected.store(false, Ordering::Release);
            direct::disconnect(self);
            self.connected.store(true, Ordering::Release);
        }
        let mut message = waproto::whatsapp::Message::default();
        let mut call = waproto::whatsapp::message::Call::default();
        call.call_key = Some(vec![0x55; 32]);
        message.call = waproto::protobuf::MessageField::some(call);
        Ok(MessageUtils::encode_and_pad(&message))
    }
    async fn read_token(
        &self,
        _peer: &Jid,
    ) -> Result<Option<wacore::types::byte_roles::TcToken>, CallError> {
        if self.fail_token.load(Ordering::Relaxed) {
            return Err(CallError::Setup("synthetic token store failure".into()));
        }
        if self.disconnect_during_token.load(Ordering::Relaxed) {
            self.connected.store(false, Ordering::Release);
            direct::disconnect(self);
            self.connected.store(true, Ordering::Release);
        }
        Ok(Some(wacore::types::byte_roles::TcToken::from_vec(vec![
            0x31, 0x32,
        ])))
    }
    async fn issue_token(&self, _peer: &Jid) {}
    async fn send_node(&self, node: Node) -> Result<(), CallError> {
        let is_outgoing_offer =
            node.tag == "call" && node.as_node_ref().get_optional_child("offer").is_some();
        if is_outgoing_offer
            && node
                .get_optional_child("offer")
                .and_then(|offer| offer.get_optional_child("silence"))
                .is_none()
        {
            let id = node
                .attrs
                .get("id")
                .expect("offer correlation id")
                .as_str()
                .into_owned();
            assert!(
                self.ack.lock().unwrap().contains_key(&id),
                "ACK observation precedes the transport write"
            );
        }
        // A rekey-requesting group_update is acked by type before its epoch fan-out.
        let is_group_update_ack = node.tag == "ack"
            && node
                .attrs
                .get("type")
                .is_some_and(|kind| kind.as_str() == "group_update");
        self.sent.lock().unwrap().push(node);
        if is_group_update_ack {
            let hook = self.during_group_ack.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        if self.fail_send.load(Ordering::Relaxed) {
            return Err(CallError::Setup("synthetic transport failure".into()));
        }
        if (is_outgoing_offer && self.gate_offer.load(Ordering::Relaxed))
            || self.gate_sends.load(Ordering::Relaxed)
        {
            futures::future::pending::<()>().await;
        }
        Ok(())
    }
    fn as_group_host(&self) -> Option<&dyn GroupCallHost> {
        (!self.without_group_support.load(Ordering::Relaxed)).then_some(self as _)
    }
    fn watch_ack(&self, id: &str) -> Result<CallAckFuture, CallError> {
        if self.disconnect_during_watch.swap(false, Ordering::AcqRel) {
            self.connected.store(false, Ordering::Release);
            direct::disconnect(self);
            self.connected.store(true, Ordering::Release);
        }
        let (sender, receiver) = oneshot::channel();
        let generation = self.next.fetch_add(1, Ordering::Relaxed);
        let mut map = self.ack.lock().unwrap();
        if map.contains_key(id) {
            return Err(CallError::Response("duplicate synthetic ACK id".into()));
        }
        map.insert(id.to_owned(), (generation, sender));
        let lease = AckLease {
            map: self.ack.clone(),
            id: id.to_owned(),
            generation,
            released: self.released_tx.clone(),
        };
        Ok(Box::pin(async move {
            let _lease = lease;
            receiver
                .await
                .map_err(|_| CallError::Response("synthetic ACK channel closed".into()))
        }))
    }
}

#[async_trait]
impl GroupCallHost for Host {
    async fn user_devices(&self, users: &[Jid]) -> Result<Vec<Jid>, CallError> {
        Ok(users
            .iter()
            .flat_map(|user| [user.to_non_ad(), user.to_non_ad().with_device(3)])
            .collect())
    }
    async fn group_participants(&self, _group: &Jid) -> Result<Vec<Jid>, CallError> {
        Ok(vec![own().to_non_ad(), peer(), group_peer()])
    }
    async fn prepare_device_sessions(&self, _devices: &[Jid]) -> Result<(), CallError> {
        let hook = self.during_session_prepare.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
        Ok(())
    }
    async fn encrypt_for_devices(
        &self,
        devices: &[Jid],
        plaintext: &[u8],
        policy: DeviceKeyPolicy,
    ) -> Result<DirectCallKeys, CallError> {
        self.encryptions
            .lock()
            .unwrap()
            .push((devices.to_vec(), policy));
        self.plaintexts.lock().unwrap().push(plaintext.to_vec());
        Ok(DirectCallKeys {
            device_keys: devices
                .iter()
                .map(|device| OfferDeviceKey {
                    device_jid: device.clone(),
                    ciphertext: vec![0x71, device.device as u8],
                    enc_type: "msg".into(),
                })
                .collect(),
            ring_devices: devices.to_vec(),
            device_identity: None,
        })
    }
}

fn group_peer() -> Jid {
    Jid::new("333333333333333", Server::Lid)
}

fn ports() -> (Arc<dyn AudioSource>, Arc<dyn AudioSink>) {
    let (_source, source) = async_channel::bounded::<Vec<i16>>(1);
    let (sink, _output) = async_channel::bounded::<Vec<i16>>(1);
    (Arc::new(source), Arc::new(sink))
}

fn relay() -> Node {
    NodeBuilder::new("relay")
        .children([
            NodeBuilder::new("key")
                .bytes(b"cmVsYXkta2V5".to_vec())
                .build(),
            NodeBuilder::new("warp_mi_tag_len")
                .bytes(b"4".to_vec())
                .build(),
            NodeBuilder::new("token")
                .attr("id", "0")
                .bytes(vec![0x41; 16])
                .build(),
            NodeBuilder::new("auth_token")
                .attr("id", "1")
                .bytes(vec![0x42; 16])
                .build(),
            NodeBuilder::new("te2")
                .attr("relay_id", "1")
                .attr("relay_name", "test-relay")
                .attr("token_id", "0")
                .attr("auth_token_id", "1")
                .bytes(vec![203, 0, 113, 7, 0x0d, 0x96])
                .build(),
        ])
        .build()
}

fn incoming_node() -> Node {
    incoming_node_with_caller_pn(None)
}

fn incoming_node_with_caller_pn(caller_pn: Option<Jid>) -> Node {
    let mut offer = NodeBuilder::new("offer")
        .attr("call-id", "DIRECT-INCOMING")
        .attr("call-creator", peer());
    if let Some(caller_pn) = caller_pn {
        offer = offer.attr("caller_pn", caller_pn);
    }
    NodeBuilder::new("call")
        .attr("from", peer())
        .attr("id", "INCOMING-STANZA")
        .attr("t", "1700000000")
        .children([
            offer
                .children([
                    NodeBuilder::new("audio")
                        .attr("enc", "opus")
                        .attr("rate", "16000")
                        .build(),
                    NodeBuilder::new("enc")
                        .attr("v", "2")
                        .attr("type", "msg")
                        .bytes(vec![0x61, 0x62])
                        .build(),
                    NodeBuilder::new("capability")
                        .attr("ver", "1")
                        .bytes(CAPABILITY_OFFER.to_vec())
                        .build(),
                ])
                .build(),
            relay(),
        ])
        .build()
}

fn incoming() -> wacore::types::call::IncomingCall {
    parse_call_stanza(&incoming_node().as_node_ref())
        .expect("valid synthetic offer")
        .expect("call")
}

#[tokio::test]
async fn outgoing_uses_host_keys_and_registers_ack_before_send() {
    let host = Host::new();
    let (source, sink) = ports();
    let handle = direct::call_pcm(
        host.clone(),
        &Jid::new("15550002222", Server::Pn),
        source,
        sink,
    )
    .await
    .expect("call");
    {
        let sent = host.sent.lock().unwrap();
        let offer = sent[0].as_node_ref();
        assert_eq!(offer.get_attr("to").unwrap().as_str(), peer().to_string());
        let action = offer.get_optional_child("offer").expect("offer child");
        let destinations = action
            .get_optional_child("destination")
            .expect("full ring set retains addressed form");
        let destination = &destinations.children().unwrap()[0];
        assert_eq!(
            destination.get_attr("jid").unwrap().as_str(),
            peer().with_device(2).to_string()
        );
        assert_eq!(
            destination
                .get_optional_child("enc")
                .unwrap()
                .content_bytes()
                .unwrap(),
            [0x21, 0x22]
        );
        assert_eq!(
            action
                .get_optional_child("privacy")
                .unwrap()
                .content_bytes()
                .unwrap(),
            [0x31, 0x32]
        );
    }
    {
        let payloads = host.plaintexts.lock().unwrap();
        let padded = &payloads[0];
        let proto =
            waproto::codec::message_decode(MessageUtils::unpad_message_ref(padded, 2).unwrap())
                .unwrap();
        assert_eq!(
            proto
                .call
                .as_option()
                .unwrap()
                .call_key
                .as_ref()
                .unwrap()
                .len(),
            32
        );
    }
    assert!(!handle.media_connected());
    assert!(matches!(
        handle.terminate().await,
        super::CallTermination::PeerNotified
    ));
    handle.wait_ended().await;
    host.released_rx
        .recv()
        .await
        .expect("ended call cancels ACK wait without timeout");
    host.assert_empty();
}

#[tokio::test]
async fn failed_keys_or_token_store_never_send_or_reserve_media() {
    for fail_keys in [true, false] {
        let host = Host::new();
        host.fail_keys.store(fail_keys, Ordering::Relaxed);
        host.fail_token.store(!fail_keys, Ordering::Relaxed);
        let (source, sink) = ports();
        assert!(
            direct::call_pcm(host.clone(), &peer(), source, sink)
                .await
                .is_err()
        );
        assert!(host.sent.lock().unwrap().is_empty());
        assert!(host.backend.sessions.sessions().is_empty());
        host.assert_empty();
    }
}

#[tokio::test]
async fn failed_offer_write_releases_registration_and_ack_without_background_timeout() {
    let host = Host::new();
    host.fail_send.store(true, Ordering::Relaxed);
    let (source, sink) = ports();
    assert!(
        direct::call_pcm(host.clone(), &peer(), source, sink)
            .await
            .is_err()
    );
    host.assert_empty();
    assert!(
        host.backend.sessions.sessions()[0]
            .record()
            .closed
            .is_some()
    );
}

#[tokio::test]
async fn cancellation_while_offer_write_is_pending_retires_only_its_generation() {
    let host = Host::new();
    host.gate_offer.store(true, Ordering::Relaxed);
    let (source, sink) = ports();
    let peer = peer();
    let mut starting = Box::pin(direct::call_pcm(host.clone(), &peer, source, sink));
    assert!(futures::poll!(starting.as_mut()).is_pending());
    assert_eq!(host.state.pending_outgoing_calls.lock().unwrap().len(), 1);
    drop(starting);
    host.assert_empty();
    assert!(
        host.backend.sessions.sessions()[0]
            .record()
            .closed
            .is_some()
    );
}

#[tokio::test]
async fn disconnect_ends_a_dormant_call_and_drops_its_response_observer() {
    let host = Host::new();
    let (source, sink) = ports();
    let handle = direct::call_pcm(host.clone(), &peer(), source, sink)
        .await
        .expect("call");
    host.connected.store(false, Ordering::Release);
    direct::disconnect(&*host);
    handle.wait_ended().await;
    host.released_rx
        .recv()
        .await
        .expect("disconnect wakes response wait");
    host.assert_empty();
    let (source, sink) = ports();
    assert!(matches!(
        direct::call_pcm(host.clone(), &peer(), source, sink).await,
        Err(CallError::Connect(_))
    ));
}

#[tokio::test]
async fn incoming_decrypts_through_host_and_opens_the_same_neutral_backend() {
    let host = Host::new();
    let (source, sink) = ports();
    let offer = incoming();
    let handle = direct::accept_pcm(host.clone(), &offer, source, sink)
        .await
        .expect("accept");
    {
        let decryptions = host.decryptions.lock().unwrap();
        assert_eq!(decryptions.len(), 1);
        assert_eq!(decryptions[0].0, peer());
        assert_eq!(decryptions[0].1, EncType::Message);
        assert_eq!(decryptions[0].2, [0x61, 0x62]);
    }
    {
        let opened = host.backend.opened.lock().unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].call_key, crate::CallKey::from_vec(vec![0x55; 32]));
        assert_eq!(opened[0].direction, CallDirection::Incoming);
    }
    assert!(handle.media_connected());
    assert!(matches!(
        handle.terminate().await,
        super::CallTermination::PeerNotified
    ));
    host.assert_empty();
}

#[tokio::test]
async fn failed_incoming_decryption_does_not_open_media_or_leave_a_ringing_call() {
    let host = Host::new();
    host.fail_decrypt.store(true, Ordering::Relaxed);
    let (source, sink) = ports();
    assert!(
        direct::accept_pcm(host.clone(), &incoming(), source, sink)
            .await
            .is_err()
    );
    assert!(host.backend.opened.lock().unwrap().is_empty());
    let sent = host.sent.lock().unwrap();
    let actions: Vec<_> = sent
        .iter()
        .filter_map(|node| {
            node.as_node_ref()
                .children()
                .and_then(|children| children.first())
                .map(|child| child.tag.to_string())
        })
        .collect();
    assert_eq!(actions, ["preaccept", "terminate"]);
    drop(sent);
    host.assert_empty();
}

#[tokio::test]
async fn dropping_old_ack_registration_cannot_cancel_a_reused_id() {
    let host = Host::new();
    let first = host.watch_ack("REUSED").unwrap();
    host.forget_ack("REUSED");
    let second = host.watch_ack("REUSED").unwrap();
    drop(first);
    assert!(host.ack.lock().unwrap().contains_key("REUSED"));
    drop(second);
    host.assert_empty();
}

#[tokio::test]
async fn cancelling_an_old_start_cannot_remove_a_replacement_with_the_same_call_id() {
    let host = Host::new();
    host.gate_offer.store(true, Ordering::Relaxed);
    let (source, sink) = ports();
    let peer = peer();
    let mut starting = Box::pin(direct::call_pcm(host.clone(), &peer, source, sink));
    assert!(futures::poll!(starting.as_mut()).is_pending());
    let id = host
        .state
        .pending_outgoing_calls
        .lock()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    let registry = host.state.registry();
    let old = registry.generation_of(&id).expect("original generation");
    let replacement = registry.insert(wacore::voip_control::CallSession::new_outgoing(
        &id,
        peer.clone(),
        own(),
    ));
    assert_ne!(replacement, old);
    drop(starting);
    assert_eq!(registry.generation_of(&id), Some(replacement));
    assert!(host.state.pending_outgoing_calls.lock().unwrap().is_empty());
    assert!(host.ack.lock().unwrap().is_empty());
    direct::disconnect(&*host);
    host.assert_empty();
}

#[tokio::test]
async fn an_error_ack_with_a_valid_relay_does_not_open_media() {
    let host = Host::new();
    let (source, sink) = ports();
    let handle = direct::call_pcm(host.clone(), &peer(), source, sink)
        .await
        .expect("call");
    let mut events = handle.take_events().expect("call events");
    let (id, (_, sender)) = {
        let mut pending = host.ack.lock().unwrap();
        let id = pending.keys().next().unwrap().clone();
        let waiter = pending.remove(&id).unwrap();
        (id, waiter)
    };
    sender
        .send(
            NodeBuilder::new("ack")
                .attr("id", &id)
                .attr("class", "call")
                .attr("type", "offer")
                .attr("error", "503")
                .children([relay()])
                .build(),
        )
        .expect("deliver rejection");
    tokio::select! {
        () = handle.wait_ended() => {},
        () = host.backend.opened_signal.notified() => panic!("an error ACK must not open the otherwise valid relay"),
    }
    assert!(
        matches!(events.try_recv(), Ok(wacore::voip_control::CallEvent::MediaSetupFailed(reason)) if reason.contains("503"))
    );
    host.released_rx
        .recv()
        .await
        .expect("response observer released");
    assert!(host.backend.opened.lock().unwrap().is_empty());
    host.assert_empty();
}

#[tokio::test]
async fn reconnect_during_key_or_token_callback_does_not_send_an_old_offer() {
    for during_keys in [true, false] {
        let host = Host::new();
        host.disconnect_during_keys
            .store(during_keys, Ordering::Relaxed);
        host.disconnect_during_token
            .store(!during_keys, Ordering::Relaxed);
        let (source, sink) = ports();
        assert!(
            direct::call_pcm(host.clone(), &peer(), source, sink)
                .await
                .is_err()
        );
        assert!(
            host.is_connected(),
            "the host already reports its new connection"
        );
        assert!(host.sent.lock().unwrap().is_empty());
        assert!(host.backend.sessions.sessions().is_empty());
        host.assert_empty();
    }
}

#[tokio::test]
async fn incoming_backend_setup_failure_ends_the_call_after_acceptance() {
    let host = Host::new();
    host.backend.fail_open.store(true, Ordering::Relaxed);
    let (source, sink) = ports();
    let result = direct::accept_pcm(host.clone(), &incoming(), source, sink).await;
    assert!(matches!(result, Err(CallError::Setup(_))));
    assert!(host.backend.opened.lock().unwrap().is_empty());
    assert!(
        host.backend.sessions.sessions()[0]
            .record()
            .closed
            .is_some()
    );
    host.assert_empty();
}

#[tokio::test]
async fn ingress_sends_only_the_distinct_offer_receipt_and_retains_an_acceptable_offer() {
    let host = Host::new();
    let node = incoming_node();
    let offer = direct::ingest(host.clone(), &node.as_node_ref())
        .await
        .expect("ingress")
        .expect("offer");
    {
        let sent = host.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        let receipt = sent[0].as_node_ref();
        assert_eq!(receipt.tag.as_ref(), "receipt");
        assert_eq!(receipt.get_attr("id").unwrap().as_str(), "INCOMING-STANZA");
        assert_eq!(
            receipt
                .get_optional_child("offer")
                .unwrap()
                .get_attr("call-id")
                .unwrap()
                .as_str(),
            "DIRECT-INCOMING"
        );
        assert!(
            !sent.iter().any(|node| node.tag == "ack"),
            "the existing host dispatcher remains the generic ACK owner"
        );
    }
    assert!(
        host.ack.lock().unwrap().is_empty(),
        "offer receipts do not reserve an outgoing-offer ACK observer"
    );
    let (source, sink) = ports();
    let handle = direct::accept_pcm(host.clone(), &offer, source, sink)
        .await
        .expect("accept retained offer");
    assert!(handle.media_connected());
    assert!(matches!(
        handle.terminate().await,
        super::CallTermination::PeerNotified
    ));
    host.assert_empty();
}

#[tokio::test]
async fn timeout_terminates_only_the_retained_direct_offer_once() {
    let host = Host::new();
    let mut node = incoming_node();
    node.attrs.insert("from", peer().with_device(2));
    let offer = direct::ingest(host.clone(), &node.as_node_ref())
        .await
        .expect("ingress")
        .expect("offer");
    assert!(matches!(
        direct::timeout(&*host, &incoming()).await,
        Err(CallError::CallEndedDuringSetup)
    ));
    let lane = host.lock_answer_transition("DIRECT-INCOMING").await;
    let mut timeout = Box::pin(direct::timeout(&*host, &offer));
    assert!(futures::poll!(timeout.as_mut()).is_pending());
    assert!(host.call_registry().is_ringing("DIRECT-INCOMING"));
    drop(lane);
    timeout.await.expect("timeout");
    assert!(!host.call_registry().is_ringing("DIRECT-INCOMING"));
    assert!(matches!(
        direct::timeout(&*host, &offer).await,
        Err(CallError::CallEndedDuringSetup)
    ));
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent.len(), 2); // offer receipt and timeout
    assert_eq!(
        sent[1],
        NodeBuilder::new("call")
            .attr("to", peer().with_device(2))
            .attr("id", "DIRECT-0")
            .children([NodeBuilder::new("terminate")
                .attr("call-id", "DIRECT-INCOMING")
                .attr("call-creator", peer())
                .attr("reason", "timeout")
                .build()])
            .build()
    );
}

#[tokio::test]
async fn cancelling_a_timeout_write_settles_without_resurrecting_the_offer() {
    let host = Host::new();
    let node = incoming_node();
    let offer = direct::ingest(host.clone(), &node.as_node_ref())
        .await
        .expect("ingress")
        .expect("offer");
    let token = offer.ringing_generation().expect("retained offer token");
    host.gate_sends.store(true, Ordering::Relaxed);
    let mut timeout = Box::pin(direct::timeout(&*host, &offer));
    assert!(futures::poll!(timeout.as_mut()).is_pending());
    assert!(!host.call_registry().is_ringing("DIRECT-INCOMING"));
    assert_eq!(host.call_registry().ringing_token("DIRECT-INCOMING"), None);
    let mut redelivery = incoming_node();
    redelivery.attrs.insert("id", "INCOMING-DURING-TIMEOUT");
    assert!(
        direct::ingest(host.clone(), &redelivery.as_node_ref())
            .await
            .expect("redelivery ingress")
            .is_none()
    );
    assert!(
        !host
            .call_registry()
            .is_current_ringing_offer("DIRECT-INCOMING", token)
    );
    assert_eq!(host.sent.lock().unwrap().len(), 2);
    drop(timeout);
    assert!(!host.call_registry().is_ringing("DIRECT-INCOMING"));
    assert!(matches!(
        direct::timeout(&*host, &offer).await,
        Err(CallError::CallEndedDuringSetup)
    ));
    assert_eq!(host.sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn timeout_of_a_same_id_redelivery_of_an_answered_call_sends_nothing() {
    let host = Host::new();
    let first_node = incoming_node();
    let first = direct::ingest(host.clone(), &first_node.as_node_ref())
        .await
        .expect("first ingress")
        .expect("first offer");
    let (source, sink) = ports();
    let handle = direct::accept_pcm(host.clone(), &first, source, sink)
        .await
        .expect("accept first offer");
    assert!(handle.media_connected());
    let active_generation = host
        .call_registry()
        .generation_of("DIRECT-INCOMING")
        .expect("answered call registered");

    let sent_before = host.sent.lock().unwrap().len();
    let mut redelivery_node = incoming_node();
    redelivery_node.attrs.insert("id", "INCOMING-REDELIVERY");
    assert!(
        direct::ingest(host.clone(), &redelivery_node.as_node_ref())
            .await
            .expect("redelivery ingress")
            .is_none()
    );
    assert_eq!(host.sent.lock().unwrap().len(), sent_before);
    assert!(!host.call_registry().is_ringing("DIRECT-INCOMING"));
    assert!(matches!(
        direct::timeout(&*host, &first).await,
        Err(CallError::CallEndedDuringSetup)
    ));
    assert!(matches!(
        direct::reject(&*host, &first).await,
        Err(CallError::CallEndedDuringSetup)
    ));
    assert_eq!(host.sent.lock().unwrap().len(), sent_before);
    assert_eq!(
        host.call_registry().generation_of("DIRECT-INCOMING"),
        Some(active_generation)
    );
    assert!(handle.media_connected());
    assert!(!host.call_registry().is_ringing("DIRECT-INCOMING"));
    assert!(matches!(
        handle.terminate().await,
        super::CallTermination::PeerNotified
    ));
    host.assert_empty();
}

#[tokio::test]
async fn timeout_still_ends_a_pending_offer_when_another_call_is_active() {
    let host = Host::new();
    let node = incoming_node();
    let offer = direct::ingest(host.clone(), &node.as_node_ref())
        .await
        .expect("ingress")
        .expect("offer");
    let other_generation =
        host.state
            .registry()
            .insert(wacore::voip_control::CallSession::new_outgoing(
                "OTHER-CALL",
                peer(),
                peer(),
            ));
    direct::timeout(&*host, &offer)
        .await
        .expect("timeout pending offer");
    assert!(!host.call_registry().is_ringing("DIRECT-INCOMING"));
    assert_eq!(
        host.call_registry().generation_of("OTHER-CALL"),
        Some(other_generation)
    );
    assert!(host.call_registry().remove("OTHER-CALL"));
    host.assert_empty();
}

#[tokio::test]
async fn an_old_retained_offer_cannot_time_out_or_accept_a_same_id_redelivery() {
    let host = Host::new();
    let first = incoming_node();
    let stale = direct::ingest(host.clone(), &first.as_node_ref())
        .await
        .expect("first ingress")
        .expect("first offer");
    let mut second = incoming_node();
    second.attrs.insert("id", "INCOMING-REPLACEMENT");
    let current = direct::ingest(host.clone(), &second.as_node_ref())
        .await
        .expect("replacement ingress")
        .expect("replacement offer");
    let current_token = current.ringing_generation().expect("retained offer token");
    assert_ne!(stale.ringing_generation(), Some(current_token));
    let sent_before = host.sent.lock().unwrap().len();
    assert!(matches!(
        direct::timeout(&*host, &stale).await,
        Err(CallError::CallEndedDuringSetup)
    ));
    let (source, sink) = ports();
    assert!(matches!(
        direct::accept_pcm(host.clone(), &stale, source, sink).await,
        Err(CallError::CallEndedDuringSetup)
    ));
    assert_eq!(host.sent.lock().unwrap().len(), sent_before);
    assert!(host.decryptions.lock().unwrap().is_empty());
    assert!(host.backend.sessions.sessions().is_empty());
    assert!(
        host.state
            .registry()
            .is_current_ringing_offer("DIRECT-INCOMING", current_token)
    );
    let (source, sink) = ports();
    let handle = direct::accept_pcm(host.clone(), &current, source, sink)
        .await
        .expect("the latest offer remains acceptable");
    assert!(matches!(
        handle.terminate().await,
        super::CallTermination::PeerNotified
    ));
    host.assert_empty();
}

#[tokio::test]
async fn non_user_or_empty_call_targets_are_rejected_before_host_resolution() {
    for target in [
        Jid::new("SYNTHETIC-GROUP", Server::Group),
        Jid::new("SYNTHETIC-CALL", Server::Call),
        Jid::new("status", Server::Broadcast),
        Jid::new("SYNTHETIC-CHANNEL", Server::Newsletter),
        Jid::new("", Server::Pn),
        Jid::new("", Server::Lid),
    ] {
        let host = Host::new();
        let (source, sink) = ports();
        assert!(matches!(
            direct::call_pcm(host.clone(), &target, source, sink).await,
            Err(CallError::Media(_))
        ));
        assert_eq!(
            host.resolutions.load(Ordering::Relaxed),
            0,
            "unsupported targets must not be normalized into a valid peer by the host"
        );
        assert!(host.plaintexts.lock().unwrap().is_empty());
        assert!(host.sent.lock().unwrap().is_empty());
        assert!(host.backend.sessions.sessions().is_empty());
        host.assert_empty();
    }
}

#[tokio::test]
async fn a_host_cannot_resolve_the_media_peer_to_a_non_lid_or_empty_user() {
    for resolved in [
        Jid::new("15550002222", Server::Pn),
        Jid::new("SYNTHETIC-GROUP", Server::Group),
        Jid::new("", Server::Lid),
    ] {
        let mut host = Host::new();
        Arc::get_mut(&mut host).unwrap().resolved_peer = resolved;
        let (source, sink) = ports();
        assert!(matches!(
            direct::call_pcm(host.clone(), &peer(), source, sink).await,
            Err(CallError::Media(_))
        ));
        assert_eq!(host.resolutions.load(Ordering::Relaxed), 1);
        assert!(
            host.plaintexts.lock().unwrap().is_empty(),
            "no envelope encryption may start with an invalid resolved identity"
        );
        assert!(host.sent.lock().unwrap().is_empty());
        assert!(host.backend.sessions.sessions().is_empty());
        host.assert_empty();
    }
}

#[tokio::test]
async fn missing_or_invalid_own_lid_is_rejected_before_resolving_or_encrypting() {
    for identity in [
        None,
        Some(Jid::new("15550001111", Server::Pn)),
        Some(Jid::new("", Server::Lid)),
    ] {
        let mut host = Host::new();
        Arc::get_mut(&mut host).unwrap().own_identity = identity;
        let (source, sink) = ports();
        assert!(matches!(
            direct::call_pcm(host.clone(), &peer(), source, sink).await,
            Err(CallError::Media(_))
        ));
        assert_eq!(host.resolutions.load(Ordering::Relaxed), 0);
        assert!(host.plaintexts.lock().unwrap().is_empty());
        assert!(host.sent.lock().unwrap().is_empty());
        assert!(host.backend.sessions.sessions().is_empty());
        host.assert_empty();
    }
}

#[tokio::test]
async fn a_synchronous_disconnect_in_ack_registration_cannot_publish_a_stale_offer() {
    let host = Host::new();
    host.disconnect_during_watch.store(true, Ordering::Relaxed);
    let (source, sink) = ports();
    assert!(
        direct::call_pcm(host.clone(), &peer(), source, sink)
            .await
            .is_err()
    );
    assert!(
        !host.disconnect_during_watch.load(Ordering::Acquire),
        "the synchronous watch callback was exercised"
    );
    assert!(
        host.is_connected(),
        "the socket already reports a new connection"
    );
    assert_eq!(host.plaintexts.lock().unwrap().len(), 1);
    assert!(
        host.sent.lock().unwrap().is_empty(),
        "an observer installation must not let an old offer reach the new transport"
    );
    for session in host.backend.sessions.sessions() {
        assert!(
            session.record().closed.is_some(),
            "any session published after the reentrant disconnect is retired"
        );
    }
    host.assert_empty();
}

fn video_channels() -> (
    async_channel::Receiver<Vec<u8>>,
    async_channel::Sender<wacore::voip_control::VideoFrame>,
) {
    let (_source, source) = async_channel::bounded::<Vec<u8>>(1);
    let (sink, _frames) = async_channel::bounded::<wacore::voip_control::VideoFrame>(1);
    (source, sink)
}

fn video_ports() -> direct::DirectVideo {
    let (source, sink) = video_channels();
    direct::DirectVideo {
        source: Arc::new(source),
        sink: Arc::new(sink),
    }
}

fn pcm() -> direct::DirectAudio {
    let (source, sink) = ports();
    direct::DirectAudio::Pcm { source, sink }
}

fn video_state_node(id: &str, state: &str) -> Node {
    NodeBuilder::new("call")
        .attr("from", peer())
        .attr("id", id)
        .attr("t", "1700000001")
        .children([NodeBuilder::new("video")
            .attr("call-id", "DIRECT-INCOMING")
            .attr("call-creator", peer())
            .attr("state", state)
            .attr("dec", "H264")
            .build()])
        .build()
}

fn video_states_sent(host: &Host) -> Vec<String> {
    host.sent
        .lock()
        .unwrap()
        .iter()
        .filter(|node| node.tag == "call")
        .filter_map(|node| {
            node.as_node_ref()
                .get_optional_child("video")
                .and_then(|video| video.get_attr("state").map(|state| state.as_str().into()))
        })
        .collect()
}

#[tokio::test]
async fn host_video_call_offers_video_from_start() {
    let host = Host::new();
    let handle = direct::call(host.clone(), &peer(), pcm(), Some(video_ports()))
        .await
        .expect("video call");
    {
        let sent = host.sent.lock().unwrap();
        let offer = sent[0].as_node_ref();
        let action = offer.get_optional_child("offer").expect("offer");
        assert!(action.get_optional_child("video").is_some());
    }
    handle.terminate().await;
    handle.wait_ended().await;
}

#[tokio::test]
async fn host_answers_a_video_offer_with_video() {
    let host = Host::new();
    let node = NodeBuilder::new("call")
        .attr("from", peer())
        .attr("id", "INCOMING-VIDEO-STANZA")
        .attr("t", "1700000000")
        .children([
            NodeBuilder::new("offer")
                .attr("call-id", "DIRECT-INCOMING")
                .attr("call-creator", peer())
                .children([
                    NodeBuilder::new("audio")
                        .attr("enc", "opus")
                        .attr("rate", "16000")
                        .build(),
                    NodeBuilder::new("video")
                        .attr("enc", "H264")
                        .attr("dec", "H264")
                        .build(),
                    NodeBuilder::new("enc")
                        .attr("v", "2")
                        .attr("type", "msg")
                        .bytes(vec![0x61, 0x62])
                        .build(),
                    NodeBuilder::new("capability")
                        .attr("ver", "1")
                        .bytes(CAPABILITY_OFFER.to_vec())
                        .build(),
                ])
                .build(),
            relay(),
        ])
        .build();
    let offer = parse_call_stanza(&node.as_node_ref())
        .expect("valid")
        .expect("call");
    assert!(matches!(
        offer.action,
        wacore::types::call::CallAction::Offer { is_video: true, .. }
    ));
    let handle = direct::accept(host.clone(), &offer, pcm(), Some(video_ports()), false)
        .await
        .expect("video accept");
    assert!(host.backend.opened.lock().unwrap()[0].enable_video);
    handle.terminate().await;
    host.assert_empty();
}

#[tokio::test]
async fn host_video_upgrade_is_typed_acked_and_answered_through_the_host() {
    let host = Host::new();
    let (source, sink) = ports();
    let handle = direct::accept_pcm(host.clone(), &incoming(), source, sink)
        .await
        .expect("accept");
    let mut events = handle.take_events().expect("events");

    let request = video_state_node("VIDEO-REQUEST", "11");
    // A host written against the generic-ack contract must never apply a stanza whose ack the
    // engine owns, or the requester would see both acks.
    assert!(matches!(
        direct::ingest(host.clone(), &request.as_node_ref()).await,
        Err(CallError::Media(_))
    ));
    assert!(video_states_sent(&host).is_empty());

    let ingested = direct::ingest_call(host.clone(), &request.as_node_ref())
        .await
        .expect("video request");
    assert_eq!(ingested.ack, direct::AckOwnership::Engine);
    assert!(ingested.call.is_some());
    {
        let sent = host.sent.lock().unwrap();
        let ack = sent.last().expect("typed ack").as_node_ref();
        assert_eq!(ack.tag, "ack");
        assert_eq!(ack.get_attr("type").unwrap().as_str(), "video");
        assert_eq!(ack.get_attr("id").unwrap().as_str(), "VIDEO-REQUEST");
    }
    let token = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match events.recv().await.expect("event") {
                wacore::voip_control::CallEvent::PeerVideoStateChanged {
                    upgrade_token: Some(token),
                    ..
                } => break token,
                _ => continue,
            }
        }
    })
    .await
    .expect("the upgrade request surfaces its token");
    let (source, sink) = video_channels();
    handle
        .accept_video(token, source, sink)
        .await
        .expect("accept upgrade through the host");
    assert_eq!(video_states_sent(&host), ["4", "1"]);
    {
        let sent = host.sent.lock().unwrap();
        let mut ids = sent
            .iter()
            .filter(|node| node.tag == "call")
            .filter_map(|node| {
                let call = node.as_node_ref();
                call.get_optional_child("video")?;
                Some(call.get_attr("id").unwrap().as_str().into_owned())
            });
        assert_ne!(ids.next().unwrap(), ids.next().unwrap());
    }

    handle.stop_video().await.expect("stop through the host");
    assert_eq!(video_states_sent(&host), ["4", "1", "6"]);
    handle.terminate().await;
}

#[tokio::test]
async fn host_initiated_video_upgrade_and_orientation_use_the_host() {
    let host = Host::new();
    let (source, sink) = ports();
    let handle = direct::accept_pcm(host.clone(), &incoming(), source, sink)
        .await
        .expect("accept");
    let (source, sink) = video_channels();
    handle
        .start_video(source, sink)
        .await
        .expect("upgrade request through the host");
    assert_eq!(video_states_sent(&host), ["11"]);
    handle
        .re_request_video_upgrade()
        .await
        .expect("re-request through the host");
    assert_eq!(video_states_sent(&host), ["11", "11"]);

    let accepted = video_state_node("VIDEO-ACCEPT", "4");
    let ingested = direct::ingest_call(host.clone(), &accepted.as_node_ref())
        .await
        .expect("peer accept");
    assert_eq!(ingested.ack, direct::AckOwnership::Engine);
    assert!(ingested.call.is_some());
    handle
        .set_video_orientation(1)
        .await
        .expect("orientation through the host");
    assert_eq!(
        video_states_sent(&host).last().map(String::as_str),
        Some("1")
    );
    handle.terminate().await;
}

#[tokio::test]
async fn video_state_from_a_non_peer_is_neither_acked_nor_applied() {
    let host = Host::new();
    let (source, sink) = ports();
    let handle = direct::accept_pcm(host.clone(), &incoming(), source, sink)
        .await
        .expect("accept");
    let sent_before = host.sent.lock().unwrap().len();
    let forged = |from: Jid, creator: Jid| {
        NodeBuilder::new("call")
            .attr("from", from)
            .attr("id", "VIDEO-FORGED")
            .attr("t", "1700000001")
            .children([NodeBuilder::new("video")
                .attr("call-id", "DIRECT-INCOMING")
                .attr("call-creator", creator)
                .attr("state", "11")
                .attr("dec", "H264")
                .build()])
            .build()
    };
    for node in [
        forged(group_peer(), peer()),
        forged(group_peer(), group_peer()),
        forged(peer(), group_peer()),
    ] {
        let ingested = direct::ingest_call(host.clone(), &node.as_node_ref())
            .await
            .expect("ingest");
        assert_eq!(ingested.ack, direct::AckOwnership::Host);
        assert!(ingested.call.is_none());
    }
    assert_eq!(host.sent.lock().unwrap().len(), sent_before, "no typed ack");
    let generation = host
        .call_registry()
        .generation_of("DIRECT-INCOMING")
        .expect("call still registered");
    assert_eq!(
        host.call_registry()
            .video_states("DIRECT-INCOMING", generation)
            .map(|(_, peer)| peer),
        Some(wacore::types::call::VideoState::Disabled)
    );
    handle.terminate().await;
}

#[tokio::test]
async fn video_state_for_an_unknown_call_leaves_the_ack_with_the_host() {
    let host = Host::new();
    let ingested = direct::ingest_call(
        host.clone(),
        &video_state_node("VIDEO-UNKNOWN", "11").as_node_ref(),
    )
    .await
    .expect("ingest");
    assert_eq!(ingested.ack, direct::AckOwnership::Host);
    assert!(ingested.call.is_none());
    assert!(host.sent.lock().unwrap().is_empty());
}

fn group_offer_node() -> Node {
    NodeBuilder::new("call")
        .attr("from", peer())
        .attr("id", "STANZA-GROUP")
        .attr("t", "1766847151")
        .children([NodeBuilder::new("offer")
            .attr("call-creator", peer())
            .attr("call-id", "GROUP-CALL")
            .attr("joinable", "1")
            .children([
                NodeBuilder::new("audio")
                    .attr("enc", "opus")
                    .attr("rate", "16000")
                    .build(),
                NodeBuilder::new("net").attr("medium", "2").build(),
                NodeBuilder::new("group_info")
                    .attr("transaction-id", "7")
                    .attr("connected-limit", "32")
                    .attr("media", "audio")
                    .attr("joinable", "1")
                    .attr("rekey", "0")
                    .children([NodeBuilder::new("user")
                        .attr("jid", peer())
                        .attr("state", "connected")
                        .children([NodeBuilder::new("device")
                            .attr("jid", peer().with_device(1))
                            .attr("pid", "4")
                            .build()])
                        .build()])
                    .build(),
            ])
            .build()])
        .build()
}

/// Yield until `probe` finds something, failing the test instead of hanging when it never does.
/// Counts scheduler turns rather than time so it also bounds tests on a paused clock.
async fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    for _ in 0..100_000 {
        if let Some(found) = probe() {
            return found;
        }
        tokio::task::yield_now().await;
    }
    panic!("timed out waiting for {what}");
}

/// [`wait_for`] a node `task` should send, surfacing the task's own outcome if it ends first.
async fn wait_for_sent<T>(
    host: &Host,
    task: &mut tokio::task::JoinHandle<Result<T, CallError>>,
    what: &str,
    mut find: impl FnMut(&Node) -> bool,
) -> Node {
    let found = wait_for(what, || {
        host.sent
            .lock()
            .unwrap()
            .iter()
            .find(|node| find(node))
            .cloned()
            .map(Some)
            .or_else(|| task.is_finished().then_some(None))
    })
    .await;
    match found {
        Some(node) => node,
        None => panic!(
            "{what} was never sent: {:?}",
            task.await.map(|outcome| outcome.err())
        ),
    }
}

fn sent_actions(host: &Host) -> Vec<String> {
    host.sent
        .lock()
        .unwrap()
        .iter()
        .filter(|node| node.tag == "call")
        .filter_map(|node| {
            node.as_node_ref()
                .children()
                .and_then(|children| children.first().map(|child| child.tag.to_string()))
        })
        .collect()
}

#[tokio::test]
async fn host_group_invitation_rings_preaccepts_and_rejects() {
    let host = Host::new();
    let ingested = direct::ingest_call(host.clone(), &group_offer_node().as_node_ref())
        .await
        .expect("group offer");
    assert_eq!(ingested.ack, direct::AckOwnership::Host);
    let offer = ingested.call.expect("group offer surfaced");
    assert!(offer.group.is_some());
    assert!(direct::timeout(&*host, &offer).await.is_err());
    let mut without_roster = offer.clone();
    without_roster.group = None;
    assert!(direct::timeout(&*host, &without_roster).await.is_err());
    assert!(host.call_registry().is_ringing("GROUP-CALL"));

    direct::preaccept_group_invite(&*host, &offer)
        .await
        .expect("preaccept through the host");
    direct::accept_group_invite(&*host, &offer)
        .await
        .expect("early accept through the host");
    direct::reject(&*host, &offer)
        .await
        .expect("reject through the host");
    assert_eq!(sent_actions(&host), ["preaccept", "accept", "reject"]);
    assert!(!host.call_registry().is_ringing("GROUP-CALL"));
    assert!(matches!(
        direct::preaccept_group_invite(&*host, &offer).await,
        Err(CallError::CallEndedDuringSetup)
    ));
}

// A group offer reserves its ringing entry before the receipt write. Ingress cancelled during
// that write never handed the offer to anyone, so the entry and its marker must not stay behind
// holding ringing capacity.
#[tokio::test]
async fn a_cancelled_group_offer_releases_its_ringing_entry() {
    let host = Host::new();
    host.gate_sends.store(true, Ordering::Relaxed);
    let mut ingesting = {
        let host = host.clone();
        tokio::spawn(async move {
            direct::ingest_call(host, &group_offer_node().as_node_ref())
                .await
                .map(|_| ())
        })
    };
    wait_for_sent(&host, &mut ingesting, "the offer receipt", |node| {
        node.tag == "receipt"
    })
    .await;
    assert!(host.call_registry().is_ringing("GROUP-CALL"));
    ingesting.abort();
    let _ = ingesting.await;
    assert!(!host.call_registry().is_ringing("GROUP-CALL"));
    assert_eq!(host.call_registry().generation_of("GROUP-CALL"), None);
}

// Group startup is fenced on the connection it started on, like 1:1 startup: a reconnect while
// the ACK waiter is installed must keep the old attempt's offer (and any terminate) off the new
// connection's wire, and leave no local entry behind.
#[tokio::test]
async fn a_reconnect_during_group_startup_sends_nothing_on_the_new_connection() {
    let host = Host::new();
    host.disconnect_during_watch.store(true, Ordering::Relaxed);
    let targets = [peer(), group_peer()];
    let placing = direct::group_call(host.clone(), &targets, None, pcm(), None).await;
    assert!(placing.is_err());
    assert!(
        !host.disconnect_during_watch.load(Ordering::Acquire),
        "the synchronous watch callback was exercised"
    );
    assert!(
        sent_actions(&host).is_empty(),
        "nothing from the old attempt reaches the new connection: {:?}",
        sent_actions(&host)
    );
    assert_eq!(host.call_registry().memory_stats().entries, 0);
}

// A roster that overtook its offer is drained by the offer's delivery before the receipt write.
// If that delivery is cancelled, the roster goes back to the buffer for the next delivery instead
// of being lost with it.
#[tokio::test]
async fn a_cancelled_group_offer_hands_its_buffered_controls_back() {
    let host = Host::new();
    let update = NodeBuilder::new("call")
        .attr("from", peer())
        .attr("id", "STANZA-GROUP-UPDATE")
        .attr("t", "1766847151")
        .children([NodeBuilder::new("group_update")
            .attr("call-id", "GROUP-CALL")
            .attr("call-creator", peer())
            .children([NodeBuilder::new("group_info")
                .attr("transaction-id", "8")
                .attr("connected-limit", "32")
                .attr("media", "audio")
                .attr("joinable", "1")
                .attr("rekey", "0")
                .children([NodeBuilder::new("user")
                    .attr("jid", peer())
                    .attr("state", "connected")
                    .children([NodeBuilder::new("device")
                        .attr("jid", peer().with_device(1))
                        .attr("pid", "4")
                        .build()])
                    .build()])
                .build()])
            .build()])
        .build();
    let buffered = direct::ingest_call(host.clone(), &update.as_node_ref())
        .await
        .expect("an overtaking roster");
    assert!(buffered.call.is_none(), "the roster waits for its offer");
    host.gate_sends.store(true, Ordering::Relaxed);
    let mut ingesting = {
        let host = host.clone();
        tokio::spawn(async move {
            direct::ingest_call(host, &group_offer_node().as_node_ref())
                .await
                .map(|_| ())
        })
    };
    wait_for_sent(&host, &mut ingesting, "the offer receipt", |node| {
        node.tag == "receipt"
    })
    .await;
    ingesting.abort();
    let _ = ingesting.await;
    let restored = host
        .call_registry()
        .take_initial_group_controls("GROUP-CALL", &peer());
    assert_eq!(restored.len(), 1, "the drained roster is buffered again");
}

#[tokio::test]
async fn host_group_offer_uses_host_device_discovery() {
    let host = Host::new();
    let targets = [peer(), group_peer()];
    let mut placing = {
        let host = host.clone();
        tokio::spawn(async move { direct::group_call(host, &targets, None, pcm(), None).await })
    };
    let offer = wait_for_sent(&host, &mut placing, "the group offer", |node| {
        node.as_node_ref().get_optional_child("offer").is_some()
    })
    .await;
    placing.abort();
    fn device_jids(node: &wacore_binary::NodeRef<'_>, out: &mut Vec<Jid>) {
        if node.tag == "device"
            && let Some(jid) = node.attrs().optional_jid("jid")
        {
            out.push(jid);
        }
        for child in node.children().into_iter().flatten() {
            device_jids(child, out);
        }
    }
    let mut devices = Vec::new();
    device_jids(&offer.as_node_ref(), &mut devices);
    // Our own device plus the two devices the host's discovery reported for each target.
    assert_eq!(devices.len(), 5, "{devices:?}");
    assert!(devices.contains(&Jid::new("333333333333333", Server::Lid).with_device(3)));
}

#[tokio::test]
async fn host_epoch_fanout_requires_every_device_and_sends_one_rekey_each() {
    use wacore::types::group_call::{GroupCallDevice, GroupCallParticipant, GroupCallUpdate};
    let host = Host::new();
    let participant = |jid: Jid, pid: u32| {
        let mut device = GroupCallDevice::new(jid.clone());
        device.pid = Some(pid);
        let mut participant = GroupCallParticipant::new(jid.to_non_ad(), vec![device]);
        participant.state = Some("connected".to_string());
        participant
    };
    let update = GroupCallUpdate::builder()
        .call_id("00abcdef0123456789abcdef01234567".to_string())
        .call_creator(own())
        .transaction_id(7)
        .media("audio".to_string())
        .connected_limit(32)
        .joinable(true)
        .av_upgradable(true)
        .rekey_requested(true)
        .participants(vec![
            participant(own(), 1),
            participant(peer().with_device(1), 2),
            participant(group_peer(), 3),
        ])
        .build();
    let mut session =
        wacore::voip_control::CallSession::new_incoming(&update.call_id, own(), own());
    session.group = Some(update.clone());
    let generation = host.call_registry().insert(session);

    let fanout = super::facade::fanout_group_epoch_host(host.clone(), &update)
        .await
        .expect("fan-out through the host");
    assert_eq!(fanout.generation(), Some(generation));
    fanout.commit(|_| Ok(())).expect("commit");
    {
        let encryptions = host.encryptions.lock().unwrap();
        assert_eq!(
            *encryptions,
            vec![(
                vec![peer().with_device(1), group_peer()],
                DeviceKeyPolicy::RequireAll
            )]
        );
    }
    assert_eq!(sent_actions(&host), ["enc_rekey", "enc_rekey"]);
    let destinations: Vec<Jid> = host
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|node| node.tag == "call")
        .map(|node| {
            node.as_node_ref()
                .attrs()
                .optional_jid("to")
                .expect("rekey destination")
        })
        .collect();
    assert_eq!(destinations, [peer().with_device(1), group_peer()]);
}

// A call that ends while the fan-out asserts sessions must not reach encryption: the ratchets
// would advance for an epoch that is never sent.
#[tokio::test]
async fn host_epoch_fanout_stops_before_encryption_when_the_call_ends_during_session_setup() {
    use wacore::types::group_call::{GroupCallDevice, GroupCallParticipant, GroupCallUpdate};
    let host = Host::new();
    let mut device = GroupCallDevice::new(peer().with_device(1));
    device.pid = Some(2);
    let mut participant = GroupCallParticipant::new(peer(), vec![device]);
    participant.state = Some("connected".to_string());
    let update = GroupCallUpdate::builder()
        .call_id("00abcdef0123456789abcdef01234567".to_string())
        .call_creator(own())
        .transaction_id(7)
        .media("audio".to_string())
        .connected_limit(32)
        .joinable(true)
        .av_upgradable(true)
        .rekey_requested(true)
        .participants(vec![participant])
        .build();
    let mut session =
        wacore::voip_control::CallSession::new_incoming(&update.call_id, own(), own());
    session.group = Some(update.clone());
    let generation = host.call_registry().insert(session);
    let registry = host.call_registry();
    let call_id = update.call_id.clone();
    *host.during_session_prepare.lock().unwrap() = Some(Box::new(move || {
        registry.remove_if_current(&call_id, generation);
    }));
    assert!(matches!(
        super::facade::fanout_group_epoch_for_generation_host(
            host.clone(),
            &update,
            Some(generation)
        )
        .await,
        Err(CallError::CallEndedDuringSetup)
    ));
    assert!(host.encryptions.lock().unwrap().is_empty());
    assert!(sent_actions(&host).is_empty());
}

#[tokio::test]
async fn host_group_controls_send_through_the_host_and_commit_locally() {
    use wacore::types::group_call::{GroupCallDevice, GroupCallParticipant, GroupCallUpdate};
    let host = Host::new();
    let mut device = GroupCallDevice::new(own());
    device.pid = Some(1);
    let mut participant = GroupCallParticipant::new(own().to_non_ad(), vec![device]);
    participant.state = Some("connected".to_string());
    let update = GroupCallUpdate::builder()
        .call_id("00abcdef0123456789abcdef01234567".to_string())
        .call_creator(own())
        .transaction_id(7)
        .media("audio".to_string())
        .connected_limit(32)
        .joinable(true)
        .av_upgradable(true)
        .rekey_requested(false)
        .participants(vec![participant])
        .build();
    let mut session =
        wacore::voip_control::CallSession::new_outgoing(&update.call_id, own(), own());
    session.group = Some(update.clone());
    let generation = host.call_registry().insert_group(session);
    let dyn_host: Arc<dyn DirectCallHost> = host.clone();
    super::group_control::GroupControl::new(&dyn_host)
        .set_hand_raised_for_generation(&update.call_id, &own(), generation, true)
        .await
        .expect("raise hand through the host");
    assert_eq!(sent_actions(&host), ["user_action"]);
    let state = host
        .call_registry()
        .group_state_if_current(&update.call_id, generation)
        .expect("group state");
    assert!(state.raised_hands().contains(&own().to_non_ad()));
    // Screen sharing needs a running local video plane, which this audio call lacks.
    assert!(matches!(
        super::group_control::GroupControl::new(&dyn_host)
            .set_screen_share_for_generation(
                &update.call_id,
                &own(),
                generation,
                wacore::types::group_call::ScreenShareState::Started,
                None,
            )
            .await,
        Err(CallError::Media(_))
    ));
    // Waiting-room administration needs call-link waiting-room state.
    assert!(matches!(
        super::group_control::GroupControl::new(&dyn_host)
            .set_approval_required_for_generation(&update.call_id, &own(), generation, true)
            .await,
        Err(CallError::Media(_))
    ));
}

async fn answer_next_call_request(host: &Host, tag: &str, ack: impl FnOnce(&str) -> Node) {
    let id = wait_for(tag, || {
        host.sent.lock().unwrap().iter().find_map(|node| {
            node.as_node_ref()
                .get_optional_child(tag)
                .and_then(|_| node.attrs.get("id").map(|id| id.as_str().into_owned()))
        })
    })
    .await;
    let response = ack(&id);
    direct::observe_response(host, &response.as_node_ref());
    let (_, sender) = host
        .ack
        .lock()
        .unwrap()
        .remove(&id)
        .expect("request registered its waiter before sending");
    sender.send(response).expect("waiter alive");
}

#[tokio::test]
async fn host_call_links_round_trip_through_host_ack_correlation() {
    use wacore::types::group_call::CallLinkMedia;
    let host = Host::new();
    let creating = {
        let host = host.clone();
        tokio::spawn(async move { direct::create_call_link(&*host, CallLinkMedia::Video).await })
    };
    answer_next_call_request(&host, "link_create", |id| {
        NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_create")
            .attr("id", id)
            .children([NodeBuilder::new("link_create")
                .attr("token", "TEST-CALL-LINK")
                .attr("media", "video")
                .build()])
            .build()
    })
    .await;
    let link = creating.await.expect("task").expect("link");
    assert_eq!(link.token, "TEST-CALL-LINK");

    let previewing = {
        let host = host.clone();
        tokio::spawn(async move {
            direct::preview_call_link(
                &*host,
                "https://call.whatsapp.com/video/TEST-CALL-LINK",
                CallLinkMedia::Video,
            )
            .await
        })
    };
    answer_next_call_request(&host, "link_query", |id| {
        NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_query")
            .attr("id", id)
            .children([NodeBuilder::new("link_query")
                .attr("token", "TEST-CALL-LINK")
                .attr("media", "video")
                .attr("link_creator", peer())
                .children([NodeBuilder::new("waiting_room")
                    .attr("enabled", "1")
                    .attr("is_admin", "0")
                    .build()])
                .build()])
            .build()
    })
    .await;
    let preview = previewing.await.expect("task").expect("preview");
    assert_eq!(preview.token, "TEST-CALL-LINK");
    assert!(host.ack.lock().unwrap().is_empty());
}

#[tokio::test]
async fn host_call_link_request_times_out_and_releases_its_waiter() {
    use wacore::types::group_call::CallLinkMedia;
    tokio::time::pause();
    let host = Host::new();
    let mut creating = {
        let host = host.clone();
        tokio::spawn(async move { direct::create_call_link(&*host, CallLinkMedia::Audio).await })
    };
    wait_for_sent(&host, &mut creating, "the link_create request", |_| true).await;
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), creating)
        .await
        .expect("the request deadline ends an unanswered request");
    assert!(matches!(
        outcome.expect("task"),
        Err(CallError::ResponseTimeout)
    ));
    assert!(host.ack.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_call_service_ack_that_overtakes_its_write_completes_the_request() {
    use wacore::types::group_call::CallLinkMedia;
    let host = Host::new();
    host.gate_sends.store(true, Ordering::Relaxed);
    let creating = {
        let host = host.clone();
        tokio::spawn(async move { direct::create_call_link(&*host, CallLinkMedia::Audio).await })
    };
    answer_next_call_request(&host, "link_create", |id| {
        NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_create")
            .attr("id", id)
            .children([NodeBuilder::new("link_create")
                .attr("token", "TEST-CALL-LINK")
                .attr("media", "audio")
                .build()])
            .build()
    })
    .await;
    let link = tokio::time::timeout(std::time::Duration::from_secs(5), creating)
        .await
        .expect("the ACK completes the request while its write is still pending")
        .expect("task")
        .expect("link");
    assert_eq!(link.token, "TEST-CALL-LINK");
    assert!(host.ack.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_stalled_call_service_write_counts_against_the_request_deadline() {
    use wacore::types::group_call::CallLinkMedia;
    tokio::time::pause();
    let host = Host::new();
    host.gate_sends.store(true, Ordering::Relaxed);
    let mut creating = {
        let host = host.clone();
        tokio::spawn(async move { direct::create_call_link(&*host, CallLinkMedia::Audio).await })
    };
    wait_for_sent(&host, &mut creating, "the link_create request", |_| true).await;
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), creating)
        .await
        .expect("the deadline ends a request whose write never completes");
    assert!(matches!(
        outcome.expect("task"),
        Err(CallError::ResponseTimeout)
    ));
    assert!(host.ack.lock().unwrap().is_empty());
}

#[tokio::test]
async fn host_call_link_join_waits_in_the_room_and_heartbeats_through_the_host() {
    use wacore::types::group_call::CallLinkMedia;
    use wacore::voip_control::{CallPhase, MediaAudioFormat};
    let host = Host::new();
    let dyn_host: Arc<dyn DirectCallHost> = host.clone();
    let joining = tokio::spawn(async move {
        super::call_link::join_registration(
            &dyn_host,
            "TEST-CALL-LINK",
            CallLinkMedia::Video,
            MediaAudioFormat::MLOW_16KHZ_60MS,
        )
        .await
    });
    answer_next_call_request(&host, "link_join", |id| {
        NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_join")
            .attr("id", id)
            .children([NodeBuilder::new("waiting_room")
                .attr("call-id", "TEST-CALL-ID")
                .attr("call-creator", peer())
                .attr("link-token", "TEST-CALL-LINK")
                .attr("media", "video")
                .attr("enabled", "1")
                .attr("is_admin", "0")
                .attr("transaction-id", "7")
                .build()])
            .build()
    })
    .await;
    let registration = joining.await.expect("task").expect("join");
    assert!(registration.join.in_waiting_room);
    assert_eq!(
        host.call_registry()
            .phase_if_current("TEST-CALL-ID", registration.generation),
        Some(CallPhase::WaitingRoom)
    );
    // The first heartbeat goes out with the join; the call-id binding was released with it.
    let actions = sent_actions(&host);
    assert!(
        actions.iter().any(|action| action == "heartbeat"),
        "{actions:?}"
    );
    assert!(
        host.call_state()
            .pending_call_link_joins
            .lock()
            .unwrap()
            .memory_stats()
            .entries
            == 0
    );
    host.call_registry()
        .remove_if_current("TEST-CALL-ID", registration.generation);
}

#[tokio::test]
async fn an_admitted_call_link_join_cancelled_before_registration_leaves_the_call() {
    use wacore::types::group_call::CallLinkMedia;
    use wacore::voip_control::MediaAudioFormat;
    let host = Host::new();
    // Hold the call-id lane so registration cannot run once the ACK admits the join.
    let lane = host.lock_answer_transition("TEST-CALL-ID").await;
    let dyn_host: Arc<dyn DirectCallHost> = host.clone();
    let joining = tokio::spawn(async move {
        super::call_link::join_registration(
            &dyn_host,
            "TEST-CALL-LINK",
            CallLinkMedia::Audio,
            MediaAudioFormat::MLOW_16KHZ_60MS,
        )
        .await
    });
    answer_next_call_request(&host, "link_join", |id| {
        NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_join")
            .attr("id", id)
            .children([NodeBuilder::new("group_info")
                .attr("call-id", "TEST-CALL-ID")
                .attr("call-creator", peer())
                .attr("transaction-id", "5")
                .attr("media", "audio")
                .attr("connected-limit", "8")
                .build()])
            .build()
    })
    .await;
    // The current-thread test runtime runs the join only when this task yields; a few turns
    // take it from the ACK to the held lane, where nothing else can wake it.
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert!(!joining.is_finished());
    joining.abort();
    assert!(joining.await.is_err_and(|error| error.is_cancelled()));
    assert!(host.call_registry().generation_of("TEST-CALL-ID").is_none());
    drop(lane);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !sent_actions(&host)
            .iter()
            .any(|action| action == "terminate")
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the admitted join must leave the call it never registered");
}

// A link_join whose deadline expires can still be admitted by an ACK that arrives later. The
// join already failed, so nothing registers it: the late admission must still be left.
#[tokio::test]
async fn a_late_admission_after_the_join_deadline_is_left() {
    use wacore::types::group_call::CallLinkMedia;
    use wacore::voip_control::MediaAudioFormat;
    tokio::time::pause();
    let host = Host::new();
    host.gate_sends.store(true, Ordering::Relaxed);
    let dyn_host: Arc<dyn DirectCallHost> = host.clone();
    let mut joining = tokio::spawn(async move {
        super::call_link::join_registration(
            &dyn_host,
            "TEST-CALL-LINK",
            CallLinkMedia::Audio,
            MediaAudioFormat::MLOW_16KHZ_60MS,
        )
        .await
        .map(|_| ())
    });
    wait_for_sent(&host, &mut joining, "the link_join request", |node| {
        node.as_node_ref().get_optional_child("link_join").is_some()
    })
    .await;
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), joining)
        .await
        .expect("the request deadline ends the join");
    assert!(matches!(
        outcome.expect("task"),
        Err(CallError::ResponseTimeout)
    ));
    host.gate_sends.store(false, Ordering::Relaxed);
    answer_next_call_request(&host, "link_join", |id| {
        NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_join")
            .attr("id", id)
            .children([NodeBuilder::new("group_info")
                .attr("call-id", "TEST-CALL-ID")
                .attr("call-creator", peer())
                .attr("transaction-id", "5")
                .attr("media", "audio")
                .attr("connected-limit", "8")
                .build()])
            .build()
    })
    .await;
    wait_for("the late admission to be left", || {
        sent_actions(&host)
            .iter()
            .any(|action| action == "terminate")
            .then_some(())
    })
    .await;
    assert!(host.call_registry().generation_of("TEST-CALL-ID").is_none());
}

// A caller that gives up on a link_join after it was written hands the ACK to the same late
// cleanup a deadline does: the service may still admit this device.
#[tokio::test]
async fn an_admission_after_the_join_was_cancelled_is_left() {
    use wacore::types::group_call::CallLinkMedia;
    use wacore::voip_control::MediaAudioFormat;
    let host = Host::new();
    host.gate_sends.store(true, Ordering::Relaxed);
    let dyn_host: Arc<dyn DirectCallHost> = host.clone();
    let mut joining = tokio::spawn(async move {
        super::call_link::join_registration(
            &dyn_host,
            "TEST-CALL-LINK",
            CallLinkMedia::Audio,
            MediaAudioFormat::MLOW_16KHZ_60MS,
        )
        .await
        .map(|_| ())
    });
    wait_for_sent(&host, &mut joining, "the link_join request", |node| {
        node.as_node_ref().get_optional_child("link_join").is_some()
    })
    .await;
    joining.abort();
    assert!(joining.await.is_err_and(|error| error.is_cancelled()));
    host.gate_sends.store(false, Ordering::Relaxed);
    answer_next_call_request(&host, "link_join", |id| {
        NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_join")
            .attr("id", id)
            .children([NodeBuilder::new("group_info")
                .attr("call-id", "TEST-CALL-ID")
                .attr("call-creator", peer())
                .attr("transaction-id", "5")
                .attr("media", "audio")
                .attr("connected-limit", "8")
                .build()])
            .build()
    })
    .await;
    wait_for("the cancelled join's admission to be left", || {
        sent_actions(&host)
            .iter()
            .any(|action| action == "terminate")
            .then_some(())
    })
    .await;
    assert!(host.call_registry().generation_of("TEST-CALL-ID").is_none());
}

// A call-link rekey whose decrypt outlives its connection must not reach the staging of a join
// that is still pending, and its receipt must not go out on the next connection.
#[tokio::test]
async fn a_call_link_rekey_decrypted_across_a_reconnect_is_dropped() {
    use wacore::types::group_call::CallLinkMedia;
    let host = Host::new();
    let _pending = host
        .call_state()
        .begin_call_link_join_for(CallLinkMedia::Audio);
    host.disconnect_during_decrypt
        .store(true, Ordering::Relaxed);
    let rekey = NodeBuilder::new("call")
        .attr("from", peer().with_device(1))
        .attr("id", "STALE-REKEY")
        .children([NodeBuilder::new("enc_rekey")
            .attr("call-id", "TEST-CALL-ID")
            .attr("call-creator", peer())
            .attr("transaction-id", "2")
            .children([
                NodeBuilder::new("encopt").attr("keygen", "2").build(),
                NodeBuilder::new("enc")
                    .attr("type", "msg")
                    .attr("v", "2")
                    .attr("count", "1")
                    .bytes(vec![0x33; 48])
                    .build(),
            ])
            .build()])
        .build();
    let _ = direct::ingest_call(host.clone(), &rekey.as_node_ref()).await;
    assert!(
        !host.disconnect_during_decrypt.load(Ordering::Acquire),
        "the rekey reached decrypt"
    );
    assert_eq!(
        host.call_state()
            .pending_call_link_joins
            .lock()
            .unwrap()
            .memory_stats()
            .entries,
        0,
        "the stale epoch must not be staged for the join"
    );
    assert!(
        !host
            .sent
            .lock()
            .unwrap()
            .iter()
            .any(|node| node.tag == "receipt"),
        "no receipt on the new connection"
    );
}

#[tokio::test]
async fn a_call_link_join_needs_a_host_with_group_support() {
    use wacore::types::group_call::CallLinkMedia;
    let host = Host::new();
    host.without_group_support.store(true, Ordering::Relaxed);
    // Admission into a waiting room arrives as a group update, which this host cannot ingest.
    // The join must fail up front rather than wait for it.
    let joined = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        direct::call_link(
            host.clone(),
            "TEST-CALL-LINK",
            CallLinkMedia::Audio,
            pcm(),
            None,
        ),
    )
    .await
    .expect("the join fails without waiting");
    assert!(matches!(joined, Err(CallError::Media(_))));
    assert!(host.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn group_call_targets_outside_the_user_namespaces_are_refused() {
    let host = Host::new();
    // This host's resolver answers any input with its peer, as a resolver keyed by the bare
    // user part would for a group sharing a contact's number.
    let targets = [peer(), Jid::new("120363000000099", Server::Group)];
    let placed = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        direct::group_call(host.clone(), &targets, None, pcm(), None),
    )
    .await
    .expect("refused without waiting");
    assert!(matches!(placed, Err(CallError::NoDevices)));
    assert!(sent_actions(&host).is_empty());
}

#[tokio::test]
async fn a_group_offer_notice_needs_group_support() {
    let host = Host::new();
    host.without_group_support.store(true, Ordering::Relaxed);
    let notice = NodeBuilder::new("call")
        .attr("from", peer())
        .attr("id", "GROUP-NOTICE")
        .attr("t", "1700000001")
        .children([NodeBuilder::new("offer_notice")
            .attr("call-id", "GROUP-NOTICE-CALL")
            .attr("call-creator", peer())
            .attr("media", "audio")
            .attr("type", "group")
            .build()])
        .build();
    assert!(matches!(
        direct::ingest(host.clone(), &notice.as_node_ref()).await,
        Err(CallError::Media(_))
    ));
    assert!(matches!(
        direct::ingest_call(host.clone(), &notice.as_node_ref()).await,
        Err(CallError::Media(_))
    ));
}

#[tokio::test]
async fn a_typed_child_after_the_dispatched_action_does_not_take_the_ack() {
    let host = Host::new();
    let node = NodeBuilder::new("call")
        .attr("from", peer())
        .attr("id", "MIXED-ACTIONS")
        .attr("t", "1700000001")
        .children([
            NodeBuilder::new("terminate")
                .attr("call-id", "MIXED-CALL")
                .attr("call-creator", peer())
                .build(),
            NodeBuilder::new("screen_share")
                .attr("call-id", "MIXED-CALL")
                .attr("call-creator", peer())
                .attr("state", "1")
                .build(),
        ])
        .build();
    let ingested = direct::ingest_call(host.clone(), &node.as_node_ref())
        .await
        .expect("ingest");
    // The parser dispatches the terminate; the trailing screen_share is never applied, so the
    // host's generic ack is the right one and no typed screen_share ack goes out.
    assert_eq!(ingested.ack, direct::AckOwnership::Host);
    assert!(host.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_rekey_update_acked_across_a_replacement_does_not_touch_the_new_call() {
    use wacore::types::group_call::{GroupCallDevice, GroupCallParticipant, GroupCallUpdate};
    const CALL_ID: &str = "00abcdef0123456789abcdef01234567";
    let host = Host::new();
    let session = || {
        let mut device = GroupCallDevice::new(peer().with_device(1));
        device.pid = Some(2);
        let mut participant = GroupCallParticipant::new(peer().to_non_ad(), vec![device]);
        participant.state = Some("connected".to_string());
        let update = GroupCallUpdate::builder()
            .call_id(CALL_ID.to_string())
            .call_creator(peer())
            .transaction_id(7)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(vec![participant])
            .build();
        let mut session = wacore::voip_control::CallSession::new_incoming(CALL_ID, peer(), peer());
        session.group = Some(update);
        session
    };
    let first = host.call_registry().insert_group(session());
    // The call this update was sent for ends while its early ack is on the wire, and a new one
    // takes the same id.
    let replacement = Arc::new(AtomicU64::new(0));
    {
        let registry = host.call_registry().clone();
        let replacement = replacement.clone();
        *host.during_group_ack.lock().unwrap() = Some(Box::new(move || {
            registry.remove_if_current(CALL_ID, first);
            replacement.store(registry.insert_group(session()), Ordering::SeqCst);
        }));
    }
    let update = NodeBuilder::new("call")
        .attr("from", peer())
        .attr("id", "REKEY-ACROSS-REPLACEMENT")
        .attr("t", "1700000001")
        .children([NodeBuilder::new("group_update")
            .attr("call-id", CALL_ID)
            .attr("call-creator", peer())
            .children([NodeBuilder::new("group_info")
                .attr("transaction-id", "8")
                .attr("connected-limit", "32")
                .attr("media", "audio")
                .attr("joinable", "1")
                .attr("rekey", "1")
                .children([NodeBuilder::new("user")
                    .attr("jid", peer())
                    .attr("state", "connected")
                    .children([NodeBuilder::new("device")
                        .attr("jid", peer().with_device(1))
                        .attr("pid", "2")
                        .build()])
                    .build()])
                .build()])
            .build()])
        .build();
    let ingested = direct::ingest_call(host.clone(), &update.as_node_ref())
        .await
        .expect("ingest");
    assert!(ingested.call.is_none());
    let replacement = replacement.load(Ordering::SeqCst);
    assert_ne!(replacement, first);
    assert_eq!(
        host.call_registry()
            .group_state_if_current(CALL_ID, replacement)
            .and_then(|state| state.snapshot().map(|snapshot| snapshot.transaction_id)),
        Some(7),
        "an update for the ended call must not move the replacement's roster"
    );
}

const PID_GAP_CALL: &str = "00abcdef0123456789abcdef01234568";

/// A group call whose committed roster at transaction 7 has a connected device without a PID.
fn pid_gap_host() -> Arc<Host> {
    use wacore::types::group_call::{GroupCallDevice, GroupCallParticipant, GroupCallUpdate};
    let host = Host::new();
    let mut keyed = GroupCallDevice::new(peer().with_device(1));
    keyed.pid = Some(2);
    let mut first = GroupCallParticipant::new(peer().to_non_ad(), vec![keyed]);
    first.state = Some("connected".to_string());
    let mut second = GroupCallParticipant::new(
        group_peer(),
        vec![GroupCallDevice::new(group_peer().with_device(1))],
    );
    second.state = Some("connected".to_string());
    let roster = GroupCallUpdate::builder()
        .call_id(PID_GAP_CALL.to_string())
        .call_creator(peer())
        .transaction_id(7)
        .media("audio".to_string())
        .connected_limit(32)
        .joinable(true)
        .av_upgradable(true)
        .rekey_requested(false)
        .participants(vec![first, second])
        .build();
    let mut session = wacore::voip_control::CallSession::new_incoming(PID_GAP_CALL, peer(), peer());
    session.group = Some(roster);
    host.call_registry().insert_group(session);
    host
}

fn pid_gap_update(
    id: &str,
    transaction: u32,
    second_pid: Option<&str>,
    relay: bool,
    rekey: bool,
) -> Node {
    let mut device = NodeBuilder::new("device").attr("jid", group_peer().with_device(1));
    if let Some(pid) = second_pid {
        device = device.attr("pid", pid);
    }
    let mut children = vec![
        NodeBuilder::new("group_info")
            .attr("transaction-id", transaction.to_string())
            .attr("connected-limit", "32")
            .attr("media", "audio")
            .attr("joinable", "1")
            .attr("rekey", if rekey { "1" } else { "0" })
            .children([
                NodeBuilder::new("user")
                    .attr("jid", peer())
                    .attr("state", "connected")
                    .children([NodeBuilder::new("device")
                        .attr("jid", peer().with_device(1))
                        .attr("pid", "2")
                        .build()])
                    .build(),
                NodeBuilder::new("user")
                    .attr("jid", group_peer())
                    .attr("state", "connected")
                    .children([device.build()])
                    .build(),
            ])
            .build(),
    ];
    if relay {
        children.push(
            NodeBuilder::new("relay")
                .attr("transaction-id", "7")
                .attr("self_pid", "11")
                .attr("uuid", "relay-uuid")
                .attr("participant_uuid", "participant-uuid")
                .attr("warp_mi_tag_len", "8")
                .children([
                    NodeBuilder::new("key").bytes(b"relay-key".to_vec()).build(),
                    NodeBuilder::new("hbh_key")
                        .bytes(b"hbh-key".to_vec())
                        .build(),
                    NodeBuilder::new("token")
                        .attr("id", "0")
                        .bytes(b"token".to_vec())
                        .build(),
                    NodeBuilder::new("auth_token")
                        .attr("id", "0")
                        .bytes(b"auth".to_vec())
                        .build(),
                    NodeBuilder::new("te2")
                        .attr("relay_id", "3")
                        .attr("token_id", "0")
                        .attr("auth_token_id", "0")
                        .attr("relay_name", "zrh1c01")
                        .attr("c2r_rtt", "24")
                        .attr("is_fna", "0")
                        .bytes(vec![1, 2, 3, 4, 0x1f, 0x90])
                        .build(),
                ])
                .build(),
        );
    }
    NodeBuilder::new("call")
        .attr("from", peer())
        .attr("id", id)
        .attr("t", "1700000001")
        .children([NodeBuilder::new("group_update")
            .attr("call-id", PID_GAP_CALL)
            .attr("call-creator", peer())
            .children(children)
            .build()])
        .build()
}

async fn ingest(host: &Arc<Host>, node: Node) {
    direct::ingest_call(host.clone(), &node.as_node_ref())
        .await
        .expect("ingest group_update");
}

fn keyed_the_late_device(host: &Host) -> bool {
    let encryptions = host.encryptions.lock().unwrap();
    encryptions.len() == 1 && encryptions[0].0.contains(&group_peer().with_device(1))
}

// A same-transaction update that only brings the relay can carry the rekey request while a connected
// device still has no PID. Keying then would skip that device for good, so the request waits for
// the update that completes the PIDs, which carries no request of its own.
#[tokio::test]
async fn a_relay_only_rekey_waits_for_every_connected_pid() {
    let host = pid_gap_host();
    ingest(&host, pid_gap_update("RELAY-ONLY", 7, None, true, true)).await;
    assert!(
        host.encryptions.lock().unwrap().is_empty(),
        "no key while a connected device has no PID"
    );
    ingest(
        &host,
        pid_gap_update("PID-COMPLETION", 7, Some("3"), false, false),
    )
    .await;
    assert!(
        keyed_the_late_device(&host),
        "keyed once the PIDs are complete"
    );
}

// The same holds for a fresh roster: a newer transaction does not mean every PID is known.
#[tokio::test]
async fn a_fresh_roster_rekey_waits_for_every_connected_pid() {
    let host = pid_gap_host();
    ingest(&host, pid_gap_update("FRESH-ROSTER", 8, None, false, true)).await;
    assert!(
        host.encryptions.lock().unwrap().is_empty(),
        "no key while a connected device has no PID"
    );
    ingest(
        &host,
        pid_gap_update("PID-COMPLETION", 8, Some("3"), false, false),
    )
    .await;
    assert!(
        keyed_the_late_device(&host),
        "keyed once the PIDs are complete"
    );
}

// One request, one key: a parked request answered at its own transaction is not answered again by
// a later roster that asks for nothing.
#[tokio::test]
async fn a_rekey_answered_at_its_transaction_is_not_answered_again() {
    let host = pid_gap_host();
    ingest(&host, pid_gap_update("RELAY-ONLY", 7, None, true, true)).await;
    ingest(
        &host,
        pid_gap_update("PID-COMPLETION", 7, Some("3"), false, true),
    )
    .await;
    assert!(
        keyed_the_late_device(&host),
        "keyed once the PIDs are complete"
    );
    ingest(
        &host,
        pid_gap_update("NEWER-ROSTER", 8, Some("3"), false, false),
    )
    .await;
    assert_eq!(
        host.encryptions.lock().unwrap().len(),
        1,
        "a roster that asks for nothing gets no key"
    );
}

// A parked request whose PIDs only arrive with a newer roster is answered by that roster.
#[tokio::test]
async fn a_parked_rekey_is_answered_by_a_newer_complete_roster() {
    let host = pid_gap_host();
    ingest(&host, pid_gap_update("RELAY-ONLY", 7, None, true, true)).await;
    assert!(host.encryptions.lock().unwrap().is_empty());
    ingest(
        &host,
        pid_gap_update("NEWER-ROSTER", 8, Some("3"), false, false),
    )
    .await;
    assert!(
        keyed_the_late_device(&host),
        "the newer complete roster answers it"
    );
}

#[tokio::test]
async fn a_stalled_cleanup_terminate_releases_the_call_id_lane() {
    use wacore::voip_control::CallPhase;
    tokio::time::pause();
    let host = Host::new();
    let dyn_host: Arc<dyn DirectCallHost> = host.clone();
    let mut session = wacore::voip_control::CallSession::new_outgoing(
        "TEST-CALL-ID",
        Jid::new("TEST-CALL-ID", Server::Call),
        peer(),
    );
    let _ = session.transition_to(CallPhase::Calling);
    let _ = session.transition_to(CallPhase::Connecting);
    let generation = host
        .call_registry()
        .insert_call_link_checked(session)
        .expect("admitted call-link generation");
    host.gate_sends.store(true, Ordering::Relaxed);
    drop(super::call_link::CallLinkRegistrationGuard::new(
        &dyn_host,
        host.call_registry().clone(),
        "TEST-CALL-ID",
        peer(),
        generation,
    ));
    wait_for("the cleanup terminate", || {
        sent_actions(&host)
            .iter()
            .any(|action| action == "terminate")
            .then_some(())
    })
    .await;
    assert!(
        host.call_state()
            .transition("TEST-CALL-ID")
            .try_lock()
            .is_none(),
        "the cleanup holds the lane while its terminate is on the wire"
    );
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    wait_for("the lane to be released", || {
        host.call_state()
            .transition("TEST-CALL-ID")
            .try_lock()
            .map(drop)
    })
    .await;
}

#[tokio::test]
async fn a_stalled_first_heartbeat_does_not_hold_the_join() {
    use wacore::types::group_call::CallLinkMedia;
    use wacore::voip_control::MediaAudioFormat;
    tokio::time::pause();
    let host = Host::new();
    let dyn_host: Arc<dyn DirectCallHost> = host.clone();
    let mut joining = tokio::spawn(async move {
        super::call_link::join_registration(
            &dyn_host,
            "TEST-CALL-LINK",
            CallLinkMedia::Audio,
            MediaAudioFormat::MLOW_16KHZ_60MS,
        )
        .await
    });
    answer_next_call_request(&host, "link_join", |id| {
        NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_join")
            .attr("id", id)
            .children([NodeBuilder::new("waiting_room")
                .attr("call-id", "TEST-CALL-ID")
                .attr("call-creator", peer())
                .attr("link-token", "TEST-CALL-LINK")
                .attr("media", "audio")
                .attr("enabled", "1")
                .attr("is_admin", "0")
                .attr("transaction-id", "7")
                .build()])
            .build()
    })
    .await;
    // Everything from here on stalls in the transport, the first heartbeat included.
    host.gate_sends.store(true, Ordering::Relaxed);
    wait_for_sent(&host, &mut joining, "the first heartbeat", |node| {
        node.as_node_ref().get_optional_child("heartbeat").is_some()
    })
    .await;
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    wait_for("the join to give up on its heartbeat", || {
        joining.is_finished().then_some(())
    })
    .await;
    assert!(matches!(
        joining.await.expect("task"),
        Err(CallError::ResponseTimeout)
    ));
}

// A recurring heartbeat write that never completes counts as a failed heartbeat, so the loop
// keeps its retry budget and ends a join that can no longer reach the call service.
#[tokio::test]
async fn stalled_recurring_heartbeats_end_the_waiting_room_join() {
    use wacore::types::group_call::CallLinkMedia;
    use wacore::voip_control::MediaAudioFormat;
    tokio::time::pause();
    let host = Host::new();
    let dyn_host: Arc<dyn DirectCallHost> = host.clone();
    let joining = tokio::spawn(async move {
        super::call_link::join_registration(
            &dyn_host,
            "TEST-CALL-LINK",
            CallLinkMedia::Audio,
            MediaAudioFormat::MLOW_16KHZ_60MS,
        )
        .await
    });
    answer_next_call_request(&host, "link_join", |id| {
        NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_join")
            .attr("id", id)
            .children([NodeBuilder::new("waiting_room")
                .attr("call-id", "TEST-CALL-ID")
                .attr("call-creator", peer())
                .attr("link-token", "TEST-CALL-LINK")
                .attr("media", "audio")
                .attr("enabled", "1")
                .attr("is_admin", "0")
                .attr("transaction-id", "7")
                .build()])
            .build()
    })
    .await;
    let registration = joining.await.expect("task").expect("join");
    host.gate_sends.store(true, Ordering::Relaxed);
    // Three intervals to the next heartbeat, each followed by its write deadline.
    for _ in 0..80 {
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
    }
    wait_for("the stalled heartbeats to end the join", || {
        host.call_registry()
            .generation_of("TEST-CALL-ID")
            .is_none()
            .then_some(())
    })
    .await;
    assert_ne!(
        host.call_registry().generation_of("TEST-CALL-ID"),
        Some(registration.generation)
    );
}

// A join whose ACK arrived on the old connection must not replace a same-id entry the new
// connection registered: the epoch fence runs inside the registration lane, before insertion.
#[tokio::test]
async fn a_stale_call_link_registration_leaves_the_new_connections_offer_alone() {
    use wacore::types::group_call::CallLinkMedia;
    let host = Host::new();
    let stale_epoch = host.call_state().epoch();
    direct::disconnect(&*host);
    let ingested = direct::ingest_call(host.clone(), &group_offer_node().as_node_ref())
        .await
        .expect("group offer on the new connection");
    assert!(ingested.call.is_some());
    let offer_generation = host
        .call_registry()
        .generation_of("GROUP-CALL")
        .expect("offer registered");
    let mut session = wacore::voip_control::CallSession::new_outgoing(
        "GROUP-CALL",
        Jid::new("GROUP-CALL", Server::Call),
        peer(),
    );
    let _ = session.transition_to(wacore::voip_control::CallPhase::Calling);
    let _ = session.transition_to(wacore::voip_control::CallPhase::Connecting);
    let _pending = host.call_state().begin_call_link_join();
    assert!(
        host.call_state()
            .register_call_link_session_in_epoch(
                session,
                None,
                CallLinkMedia::Audio,
                "TEST-CALL-LINK",
                Some(stale_epoch),
            )
            .await
            .is_err()
    );
    assert_eq!(
        host.call_registry().generation_of("GROUP-CALL"),
        Some(offer_generation)
    );
    assert!(host.call_registry().is_ringing("GROUP-CALL"));
}

#[tokio::test]
async fn a_join_acked_before_a_disconnect_does_not_register_afterwards() {
    use wacore::types::group_call::CallLinkMedia;
    use wacore::voip_control::MediaAudioFormat;
    let host = Host::new();
    let dyn_host: Arc<dyn DirectCallHost> = host.clone();
    let joining = tokio::spawn(async move {
        super::call_link::join_registration(
            &dyn_host,
            "TEST-CALL-LINK",
            CallLinkMedia::Audio,
            MediaAudioFormat::MLOW_16KHZ_60MS,
        )
        .await
    });
    answer_next_call_request(&host, "link_join", |id| {
        NodeBuilder::new("ack")
            .attr("class", "call")
            .attr("type", "link_join")
            .attr("id", id)
            .children([NodeBuilder::new("waiting_room")
                .attr("call-id", "TEST-CALL-ID")
                .attr("call-creator", peer())
                .attr("link-token", "TEST-CALL-LINK")
                .attr("media", "audio")
                .attr("enabled", "1")
                .attr("is_admin", "0")
                .attr("transaction-id", "7")
                .build()])
            .build()
    })
    .await;
    // The ACK is already with the join task; the connection drops before it runs.
    direct::disconnect(&*host);
    let joined = tokio::time::timeout(std::time::Duration::from_secs(5), joining)
        .await
        .expect("the join settles")
        .expect("task");
    assert!(matches!(joined, Err(CallError::Connect(_))));
    assert!(host.call_registry().generation_of("TEST-CALL-ID").is_none());
    assert!(
        !sent_actions(&host)
            .iter()
            .any(|action| action == "heartbeat"),
        "nothing goes out on the new connection for the old join"
    );
}

#[tokio::test]
async fn legacy_ingest_drops_an_offer_whose_identity_learning_fails() {
    let host = Host::new();
    host.fail_learn.store(true, Ordering::Relaxed);
    let offer = incoming_node_with_caller_pn(Some(Jid::new("15550002222", Server::Pn)));
    assert!(matches!(
        direct::ingest(host.clone(), &offer.as_node_ref()).await,
        Err(CallError::Setup(_))
    ));
    assert!(
        !host.call_registry().is_ringing("DIRECT-INCOMING"),
        "the legacy entry point keeps no ringing token for an offer it refused"
    );
    // The host-generic entry point rings anyway, as the native handler does.
    let ingested = direct::ingest_call(host.clone(), &offer.as_node_ref())
        .await
        .expect("ingest");
    assert!(ingested.call.is_some());
}

#[tokio::test]
async fn the_answering_devices_mute_state_ahead_of_its_accept_is_applied() {
    let host = Host::new();
    let (source, sink) = ports();
    let handle = direct::call_pcm(host.clone(), &peer(), source, sink)
        .await
        .expect("call");
    let mut events = handle.take_events().expect("call events");
    let creator = {
        let sent = host.sent.lock().unwrap();
        let offer = sent[0].as_node_ref();
        let action = offer.get_optional_child("offer").expect("offer child");
        action
            .get_attr("call-creator")
            .unwrap()
            .as_str()
            .to_string()
    };
    // A callee device sends its `<mute_v2>` a couple of milliseconds before its `<accept>`,
    // while our call still rings.
    let mute = NodeBuilder::new("call")
        .attr("from", peer().with_device(2))
        .attr("id", "MUTE-BEFORE-ACCEPT")
        .attr("t", "1700000001")
        .children([NodeBuilder::new("mute_v2")
            .attr("call-id", handle.call_id())
            .attr("call-creator", creator.as_str())
            .attr("mute-state", "1")
            .build()])
        .build();
    let ingested = direct::ingest_call(host.clone(), &mute.as_node_ref())
        .await
        .expect("ingest");
    assert!(
        ingested.call.is_some(),
        "the mute state is applied, not rejected"
    );
    let muted = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let wacore::voip_control::CallEvent::PeerMuteChanged { muted, .. } =
                events.recv().await.expect("event")
            {
                break muted;
            }
        }
    })
    .await
    .expect("the mute state surfaces");
    assert!(muted);
    handle.terminate().await;
}

fn voice_offer(joinable: bool, silent: bool) -> Node {
    let group = group_offer_node();
    let mut children = group
        .get_optional_child("offer")
        .unwrap()
        .children()
        .unwrap()
        .to_vec();
    if silent {
        children.push(
            NodeBuilder::new("silence")
                .attr("reason", "vc_wave")
                .build(),
        );
    }
    NodeBuilder::new("call")
        .attr("from", peer())
        .attr("id", "STANZA")
        .attr("t", "1766847151")
        .children([NodeBuilder::new("offer")
            .attr("call-id", "GROUP-CALL")
            .attr("call-creator", peer())
            .attr("group-jid", Jid::new("123", Server::Group))
            .attr("lightweight", "1")
            .attr("joinable", if joinable { "1" } else { "0" })
            .children(children)
            .build()])
        .build()
}

#[tokio::test]
async fn voice_chat_announcements_do_not_claim_or_replace_a_ringing_invite() {
    let host = Host::new();
    for (joinable, silent) in [(false, false), (true, true)] {
        let result =
            direct::ingest_call(host.clone(), &voice_offer(joinable, silent).as_node_ref())
                .await
                .unwrap();
        assert!(result.call.unwrap().is_voice_chat_announcement());
        assert!(result.notices.is_empty());
        assert!(!host.call_registry().is_ringing("GROUP-CALL"));
    }
    assert_eq!(
        host.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|n| n.tag == "receipt")
            .count(),
        2
    );
    let invite = direct::ingest_call(host.clone(), &voice_offer(true, false).as_node_ref())
        .await
        .unwrap()
        .call
        .unwrap();
    assert!(!invite.is_voice_chat_announcement());
    let generation = invite.ringing_generation().unwrap();
    ingest(&host, voice_offer(false, true)).await;
    assert_eq!(
        host.call_registry()
            .ringing_group_generation("GROUP-CALL", &peer()),
        Some(generation)
    );
    direct::reject(&*host, &invite).await.unwrap();
    assert!(!host.call_registry().is_ringing("GROUP-CALL"));
}

fn lobby_reply(id: &str, call_id: &str, media: &str) -> Node {
    let update = pid_gap_update("S", 7, Some("3"), true, false);
    let update = update.get_optional_child("group_update").unwrap();
    let mut info = update.get_optional_child("group_info").unwrap().clone();
    info.attrs.insert("call-id", call_id.to_owned());
    info.attrs.insert("call-creator", peer());
    info.attrs
        .insert("group-jid", Jid::new("123", Server::Group));
    info.attrs.insert("media", media.to_owned());
    NodeBuilder::new("ack")
        .attr("id", id)
        .attr("class", "call")
        .attr("type", "lobby")
        .children([info, update.get_optional_child("relay").unwrap().clone()])
        .build()
}

#[tokio::test]
async fn voice_chat_lobby_rejects_unrelated_or_video_rosters_before_answering() {
    for (call_id, media, group) in [
        ("OTHER", "audio", "123"),
        ("GROUP-CALL", "video", "123"),
        ("GROUP-CALL", "audio", "456"),
    ] {
        let host = Host::new();
        let join = {
            let host = host.clone();
            tokio::spawn(async move {
                direct::join_voice_chat(
                    host,
                    "GROUP-CALL",
                    &peer(),
                    Some(&Jid::new(group, Server::Group)),
                    pcm(),
                )
                .await
            })
        };
        answer_next_call_request(&host, "lobby", |id| lobby_reply(id, call_id, media)).await;
        assert!(join.await.unwrap().is_err());
        assert_eq!(sent_actions(&host), ["lobby"]);
        host.assert_empty();
    }
}

#[tokio::test]
async fn voice_chat_lobby_can_join_without_an_invite_and_releases_failed_setup() {
    for fail in [false, true] {
        let host = Host::new();
        host.backend.fail_open.store(fail, Ordering::Relaxed);
        let join = {
            let host = host.clone();
            tokio::spawn(async move {
                direct::join_voice_chat(host, "GROUP-CALL", &peer(), None, pcm()).await
            })
        };
        answer_next_call_request(&host, "lobby", |id| lobby_reply(id, "GROUP-CALL", "audio")).await;
        let result = join.await.unwrap();
        if fail {
            assert!(result.is_err());
        } else {
            let handle = result.expect("voice chat join");
            assert!(sent_actions(&host).contains(&"accept".to_owned()));
            handle
                .wave_participant(&Jid::new("999999", Server::Lid))
                .await
                .expect("wave");
            handle.wave_all().await.expect("wave all");
            let reasons = host
                .sent
                .lock()
                .unwrap()
                .iter()
                .filter_map(|node| {
                    let offer = node.get_optional_child("offer")?;
                    assert_eq!(offer.attrs.get("lightweight")?.as_str(), "1");
                    assert!(offer.get_optional_child("video").is_none());
                    Some(
                        offer
                            .get_optional_child("silence")?
                            .attrs
                            .get("reason")?
                            .as_str()
                            .into_owned(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(reasons, ["vc_wave", "vc_wave_all"]);
            handle.hangup_local().await;
        }
        assert!(!host.call_registry().is_ringing("GROUP-CALL"));
        host.assert_empty();
    }
}

#[tokio::test]
async fn voice_chat_lobby_does_not_displace_an_invite_that_arrived_during_the_query() {
    let host = Host::new();
    let join = {
        let host = host.clone();
        tokio::spawn(async move {
            direct::join_voice_chat(host, "GROUP-CALL", &peer(), None, pcm()).await
        })
    };
    wait_for("lobby", || {
        sent_actions(&host)
            .contains(&"lobby".to_owned())
            .then_some(())
    })
    .await;
    let invite = direct::ingest_call(host.clone(), &voice_offer(true, false).as_node_ref())
        .await
        .unwrap()
        .call
        .unwrap();
    answer_next_call_request(&host, "lobby", |id| lobby_reply(id, "GROUP-CALL", "audio")).await;
    assert!(join.await.unwrap().is_err());
    assert_eq!(
        host.call_registry()
            .ringing_group_generation("GROUP-CALL", &peer()),
        invite.ringing_generation()
    );
    direct::reject(&*host, &invite).await.unwrap();
    host.assert_empty();
}
