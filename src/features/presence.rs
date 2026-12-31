use crate::client::{Client, ClientError};
use log::{debug, warn};
use thiserror::Error;
use wacore::iq::tctoken::build_tc_token_node;
pub use wacore::types::presence::PresenceStatus;
use wacore_binary::Jid;
use wacore_binary::Node;
use wacore_binary::builder::NodeBuilder;

#[path = "presence/subscriptions.rs"]
mod subscriptions;
pub(crate) use subscriptions::PresenceState;
use subscriptions::{PresenceClaimAction, PresenceSendClaim};
#[path = "presence/target.rs"]
mod target;

#[derive(Error)]
#[non_exhaustive]
pub enum PresenceError {
    #[error("cannot send presence without a push name set")]
    PushNameEmpty,
    /// Connection/transport failure sending the `<presence>` stanza.
    #[error("{0}")]
    Client(#[from] ClientError),
}

impl std::fmt::Debug for PresenceError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// Who announces the account's own `available` presence.
///
/// The client sends `<presence type="available">` on its own at three points,
/// matching WhatsApp Web: on connect when the push name is already known, when
/// the push name arrives through the initial app-state sync, and when the
/// server updates it. Explicit calls through [`Presence::set`] are unaffected
/// by this setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum PresencePolicy {
    /// The client announces `available` at those points (default).
    #[default]
    Automatic,
    /// The host owns every global presence transition. For a companion that
    /// stays connected around the clock, the automatic announcements would
    /// show the account online on every reconnect and, because the server
    /// treats an available device as where the user reads, stop the phone
    /// from being notified of new messages.
    Manual,
}

/// Feature handle for presence operations.
pub struct Presence<'a> {
    client: &'a Client,
}

impl<'a> Presence<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Build the subscribe stanza and report the addressee it was sent to,
    /// so tracking records the target actually subscribed rather than
    /// re-resolving it later under a possibly changed mapping.
    async fn build_subscription_node(&self, jid: &Jid) -> (Node, Jid) {
        // Resolve first: a server lookup may also learn the mapping that the
        // privacy token is stored under. The token keys come from that same
        // resolution (no t attribute, matching WhatsApp Web).
        let target = self.client.presence_target(jid, true).await;
        let token = target.token(self.client).await;
        let node = Self::subscription_node_with_token(&target.addressee, token);
        (node, target.addressee)
    }

    fn subscription_node_with_token(
        jid: &Jid,
        token: Option<wacore::types::byte_roles::TcToken>,
    ) -> Node {
        let builder = NodeBuilder::new("presence")
            .attr("type", "subscribe")
            .attr("to", jid);

        match token {
            Some(token) => builder.children([build_tc_token_node(&token)]).build(),
            None => builder.build(),
        }
    }

    fn build_unsubscription_node(&self, jid: &Jid) -> Node {
        NodeBuilder::new("presence")
            .attr("type", "unsubscribe")
            .attr("to", jid)
            .build()
    }

    /// Set the presence status.
    pub async fn set(&self, status: PresenceStatus) -> Result<(), PresenceError> {
        let device_snapshot = self.client.persistence_manager().get_device_snapshot();

        debug!("send_presence called");

        if device_snapshot.push_name.is_empty() {
            warn!("Cannot send presence: push_name is empty!");
            return Err(PresenceError::PushNameEmpty);
        }

        // Track receipt activity like whatsmeow: available -> active receipts,
        // unavailable -> back to inactive (a forced value is preserved).
        if status == PresenceStatus::Available {
            self.client.send_unified_session().await;
            self.client.mark_receipts_active_on_presence();
        } else {
            self.client.mark_receipts_inactive_on_presence();
        }

        let presence_type = status.as_str();

        let node = NodeBuilder::new("presence")
            .attr("type", presence_type)
            .attr("name", &device_snapshot.push_name)
            .build();

        // The stanza carries the push name, so log the type alone: reprinting
        // the attribute puts the user's display name back in the log this
        // module just took it out of.
        debug!("Sending presence stanza: type={presence_type}");

        self.client.send_node(node).await?;
        Ok(())
    }

    /// Set presence to available (online).
    pub async fn set_available(&self) -> Result<(), PresenceError> {
        self.set(PresenceStatus::Available).await
    }

    /// Set presence to unavailable (offline).
    pub async fn set_unavailable(&self) -> Result<(), PresenceError> {
        self.set(PresenceStatus::Unavailable).await
    }

    /// Subscribe to a contact's presence updates, including a valid
    /// tctoken when one is stored.
    ///
    /// A phone-number JID (including `@hosted`) resolves to the contact's
    /// LID, which WhatsApp Web uses for presence subscriptions; with no
    /// LID available the original JID is sent, and updates for a resolved
    /// contact arrive under its LID. Tracking records the caller plus the
    /// addressee actually subscribed, so [`unsubscribe`](Self::unsubscribe)
    /// with the same JID cancels that addressee even if the mapping
    /// changes in between. PN and LID aliases share one server
    /// subscription: dropping one does not cancel it while the other
    /// remains. Wire: `<presence type="subscribe" to="user@lid">` with an
    /// optional `<tctoken>` child.
    pub async fn subscribe(&self, jid: impl Into<Jid>) -> Result<(), PresenceError> {
        let jid = &jid.into();
        debug!("presence subscribe: subscribing to {}", jid.observe());
        let (node, target) = self.build_subscription_node(jid).await;
        // Send and track under the op lock: an alias unsubscribe either
        // runs entirely before this (and this subscribe re-establishes the
        // subscription) or sees this alias tracked and leaves it alone.
        let _op = self.client.presence_state.ops().lock().await;
        let mut claim = PresenceSendClaim::new(
            self.client,
            jid.clone(),
            vec![target.clone()],
            PresenceClaimAction::Track,
        );
        self.client
            .send_presence_claimed(node, &mut claim, &target)
            .await?;
        self.client
            .track_presence_subscription_at(jid.clone(), target, claim.generation);
        Ok(())
    }

    /// Re-subscribe if tracked, after a privacy-token notification stored
    /// a token under `storage_key`; re-read per JID, not from a snapshot.
    #[inline(never)]
    pub(crate) fn re_subscribe_when_active<'a>(
        &'a self,
        jid: &'a Jid,
        storage_key: &'a Jid,
    ) -> wacore::runtime::BoxFuture<'a, Result<(), PresenceError>> {
        Box::pin(self.re_subscribe_when_active_inner(jid, storage_key))
    }

    async fn re_subscribe_when_active_inner(
        &self,
        jid: &Jid,
        storage_key: &Jid,
    ) -> Result<(), PresenceError> {
        if !self.client.is_presence_subscription_tracked(jid) {
            return Ok(());
        }

        // A notification that proved the sender LID also proves the
        // addressee, even when no mapping is learned yet. Otherwise the
        // addressee is resolved once and the token keys follow it.
        let mut target = if jid.server.is_pn_family() && storage_key.server.is_lid_family() {
            target::PresenceTarget::proven_lid(storage_key, None)
        } else {
            self.client.presence_target(jid, false).await
        };
        let mut token = self
            .client
            .lookup_tc_token_for_key(jid, &storage_key.user)
            .await;
        if token.is_none() && !storage_key.server.is_lid_family() {
            // A legacy PN row can be moved after the notification's write
            // ACK, possibly after the addressee above was resolved. Only
            // that storage namespace may follow the mapping; an expired
            // LID token must not fall back to an unrelated PN row.
            for key in target.token_keys().filter(|key| *key != storage_key.user) {
                token = self.client.lookup_tc_token_for_key(jid, key).await;
                if token.is_some() {
                    break;
                }
            }
            if token.is_none() {
                let resolved = self.client.presence_target(jid, false).await;
                if resolved.addressee != target.addressee {
                    token = resolved.token(self.client).await;
                    target = resolved;
                }
            }
        }
        // Aliases of this contact (the other namespace, hosted forms
        // included) share the server subscription this retry refreshes.
        let aliases = self.presence_aliases(jid, &target.addressee).await;
        let node = Self::subscription_node_with_token(&target.addressee, token);
        // Re-read after the lookups, which await: an `unsubscribe` landing
        // in that window has sent its own stanza, so subscribing now would
        // leave the peer subscribed while we no longer track it.
        let _op = self.client.presence_state.ops().lock().await;
        if !self.client.is_presence_subscription_tracked(jid) {
            return Ok(());
        }
        // A remap landing during the lookups retires the proposed
        // addressee: sending to it would switch the subscription back
        // to a former LID. The current mapping's subscribe/reconnect
        // owns the refresh then. No mapping yet keeps the proven LID.
        if jid.server.is_pn_family() && target.addressee.server.is_lid_family() {
            let current = self.client.presence_target(jid, false).await;
            if current.addressee.server.is_lid_family() && current.addressee != target.addressee {
                return Ok(());
            }
        }
        let mut claim = PresenceSendClaim::new(
            self.client,
            jid.clone(),
            vec![target.addressee.clone()],
            PresenceClaimAction::Update,
        )
        .with_aliases(aliases.clone());
        self.client
            .send_presence_claimed(node, &mut claim, &target.addressee)
            .await?;
        for alias in std::iter::once(jid).chain(&aliases) {
            self.client.update_presence_subscription_target_at(
                alias,
                target.addressee.clone(),
                claim.generation,
            );
        }
        Ok(())
    }

    /// Unsubscribe from a contact's presence updates: sends
    /// `<presence type="unsubscribe">` to the addressee the matching
    /// [`subscribe`](Self::subscribe) actually subscribed, even if the
    /// mapping has changed since. When another tracked alias still holds
    /// the same server subscription, no stanza is sent and only this
    /// alias is dropped.
    pub async fn unsubscribe(&self, jid: &Jid) -> Result<(), PresenceError> {
        debug!("presence unsubscribe: unsubscribing from {}", jid.observe());
        let _op = self.client.presence_state.ops().lock().await;
        // Claim the entry atomically: concurrent alias unsubscribes must
        // leave exactly one caller responsible for the stanzas, not zero.
        // Every addressee this caller subscribed this generation and no
        // alias still holds gets its own cancellation.
        let (targets, claimed_generation) = match self.client.claim_presence_unsubscribe(jid) {
            Some((targets, generation)) => (targets, Some(generation)),
            None => {
                let target = self.client.presence_target(jid, false).await.addressee;
                if self
                    .client
                    .presence_subscription_shared_with_alias(jid, &target)
                {
                    return Ok(());
                }
                (vec![target], None)
            }
        };
        let mut claim = claimed_generation.map(|generation| {
            let mut claim = PresenceSendClaim::new(
                self.client,
                jid.clone(),
                targets.clone(),
                PresenceClaimAction::Restore,
            );
            claim.generation = generation;
            claim
        });
        for target in &targets {
            let node = self.build_unsubscription_node(target);
            match claim.as_mut() {
                Some(claim) => {
                    self.client
                        .send_presence_claimed(node, claim, target)
                        .await?
                }
                None => self.client.send_node(node).await?,
            }
        }
        if let Some(claim) = claim.as_mut() {
            self.client.finish_presence_unsubscribe(jid);
            claim.disarm();
        }
        Ok(())
    }
}

/// How many presence re-subscriptions a reconnect keeps in flight at once.
///
/// Matched to the noise sender's own job channel (`bounded(8)`): the point of
/// the window is to give that sender several frames to coalesce, and a window
/// wider than its queue only blocks on it.
pub(super) const RESUBSCRIBE_WINDOW: usize = 8;

impl Client {
    /// Access presence operations.
    #[allow(clippy::wrong_self_convention)]
    pub fn presence(&self) -> Presence<'_> {
        Presence::new(self)
    }

    /// The `available` announcement the connection lifecycle makes on its
    /// own. Returns `Ok(false)` when [`PresencePolicy::Manual`] suppressed it,
    /// so callers can log the two outcomes apart. The policy is checked before
    /// the push name, because a manual host must not be told that a stanza it
    /// never asked for could not be sent.
    pub(crate) async fn send_automatic_available(&self) -> Result<bool, PresenceError> {
        if self.presence_policy() == PresencePolicy::Manual {
            debug!("Automatic available presence suppressed by the manual policy");
            return Ok(false);
        }
        self.presence().set_available().await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TokioRuntime;
    use crate::bot::Bot;
    use crate::http::{HttpClient, HttpRequest, HttpResponse};
    use crate::store::SqliteStore;
    use crate::store::commands::DeviceCommand;
    use std::str::FromStr;
    use std::sync::Arc;
    use wacore::store::traits::Backend;
    use whatsapp_rust_tokio_transport::TokioWebSocketTransportFactory;

    // Mock HTTP client for testing
    #[derive(Debug, Clone)]
    struct MockHttpClient;

    #[async_trait::async_trait]
    impl HttpClient for MockHttpClient {
        async fn execute(
            &self,
            _request: HttpRequest,
        ) -> Result<HttpResponse, crate::http::HttpError> {
            Ok(HttpResponse::new(200, br#"self.__swData=JSON.parse(/*BTDS*/"{\"dynamic_data\":{\"SiteData\":{\"server_revision\":1026131876,\"client_revision\":1026131876}}}");"#.to_vec()))
        }
    }

    async fn create_test_backend() -> Arc<dyn Backend> {
        let temp_db = format!(
            "file:memdb_presence_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        Arc::new(
            SqliteStore::open(&temp_db)
                .await
                .expect("Failed to create test SqliteStore"),
        ) as Arc<dyn Backend>
    }

    /// Verifies WhatsApp Web behavior: presence deferred until pushname available.
    #[tokio::test]
    async fn test_presence_rejected_when_pushname_empty() {
        let backend = create_test_backend().await;
        let transport = TokioWebSocketTransportFactory::new();

        let bot = Bot::builder()
            .with_backend_arc(backend)
            .with_transport_factory(transport)
            .with_http_client(MockHttpClient)
            .with_runtime(TokioRuntime)
            .build()
            .await
            .expect("Failed to build bot");

        let client = bot.client();

        let snapshot = client.persistence_manager().get_device_snapshot();
        assert!(
            snapshot.push_name.is_empty(),
            "Pushname should be empty on fresh device"
        );

        let result = client.presence().set(PresenceStatus::Available).await;

        assert!(
            result.is_err(),
            "Presence should fail when pushname is empty"
        );
        assert!(
            matches!(result.unwrap_err(), PresenceError::PushNameEmpty),
            "Error should be PushNameEmpty"
        );
    }

    /// Simulates pushname arriving from app state sync (setting_pushName mutation).
    #[tokio::test]
    async fn test_presence_succeeds_after_pushname_set() {
        let backend = create_test_backend().await;
        let transport = TokioWebSocketTransportFactory::new();

        let bot = Bot::builder()
            .with_backend_arc(backend)
            .with_transport_factory(transport)
            .with_http_client(MockHttpClient)
            .with_runtime(TokioRuntime)
            .build()
            .await
            .expect("Failed to build bot");

        let client = bot.client();

        client
            .persistence_manager()
            .process_command(DeviceCommand::SetPushName("Test User".to_string()))
            .await;

        let snapshot = client.persistence_manager().get_device_snapshot();
        assert_eq!(snapshot.push_name, "Test User");

        // Validation passes; error should be connection-related, not pushname
        let result = client.presence().set(PresenceStatus::Available).await;

        if let Err(e) = result {
            assert!(
                !matches!(e, PresenceError::PushNameEmpty),
                "Should not fail due to pushname, got: {}",
                e
            );
            assert!(
                matches!(e, PresenceError::Client(_)),
                "Expected connection error (Client), got: {}",
                e
            );
        }
    }

    /// Matches WAWebPushNameSync.js: fresh pairing -> app state sync -> presence.
    #[tokio::test]
    async fn test_pushname_presence_flow_matches_whatsapp_web() {
        let backend = create_test_backend().await;
        let transport = TokioWebSocketTransportFactory::new();

        let bot = Bot::builder()
            .with_backend_arc(backend)
            .with_transport_factory(transport)
            .with_http_client(MockHttpClient)
            .with_runtime(TokioRuntime)
            .build()
            .await
            .expect("Failed to build bot");

        let client = bot.client();

        // Fresh device has empty pushname
        let snapshot = client.persistence_manager().get_device_snapshot();
        assert!(snapshot.push_name.is_empty());

        // Presence deferred when pushname empty
        let result = client.presence().set(PresenceStatus::Available).await;
        assert!(matches!(result, Err(PresenceError::PushNameEmpty)));

        // Pushname arrives via app state sync
        client
            .persistence_manager()
            .process_command(DeviceCommand::SetPushName("WhatsApp User".to_string()))
            .await;

        // Now presence validation passes
        let result = client.presence().set(PresenceStatus::Available).await;

        if let Err(e) = result {
            assert!(
                !matches!(e, PresenceError::PushNameEmpty),
                "Error should be connection-related: {}",
                e
            );
        }
    }

    /// The policy only decides the lifecycle's own announcement: manual mode
    /// answers `Ok(false)` before the push-name check, while an explicit
    /// `set_available` keeps validating and sending as before.
    #[tokio::test]
    async fn manual_policy_suppresses_only_the_automatic_announcement() {
        let backend = create_test_backend().await;
        let transport = TokioWebSocketTransportFactory::new();

        let bot = Bot::builder()
            .with_backend_arc(backend)
            .with_transport_factory(transport)
            .with_http_client(MockHttpClient)
            .with_runtime(TokioRuntime)
            .with_presence_policy(PresencePolicy::Manual)
            .build()
            .await
            .expect("Failed to build bot");

        let client = bot.client();
        assert_eq!(client.presence_policy(), PresencePolicy::Manual);

        // Push name is empty on a fresh device, so an announcement that got
        // as far as the explicit path would fail rather than be skipped.
        assert!(matches!(client.send_automatic_available().await, Ok(false)));
        assert!(matches!(
            client.presence().set_available().await,
            Err(PresenceError::PushNameEmpty)
        ));

        client.set_presence_policy(PresencePolicy::Automatic);
        assert_eq!(client.presence_policy(), PresencePolicy::Automatic);
        assert!(matches!(
            client.send_automatic_available().await,
            Err(PresenceError::PushNameEmpty)
        ));
    }

    #[tokio::test]
    async fn presence_policy_defaults_to_automatic() {
        let backend = create_test_backend().await;
        let transport = TokioWebSocketTransportFactory::new();

        let bot = Bot::builder()
            .with_backend_arc(backend)
            .with_transport_factory(transport)
            .with_http_client(MockHttpClient)
            .with_runtime(TokioRuntime)
            .build()
            .await
            .expect("Failed to build bot");

        assert_eq!(bot.client().presence_policy(), PresencePolicy::Automatic);
    }

    #[tokio::test]
    async fn test_presence_subscription_tracking_is_deduplicated() {
        let backend = create_test_backend().await;
        let transport = TokioWebSocketTransportFactory::new();

        let bot = Bot::builder()
            .with_backend_arc(backend)
            .with_transport_factory(transport)
            .with_http_client(MockHttpClient)
            .with_runtime(TokioRuntime)
            .build()
            .await
            .expect("Failed to build bot");

        let client = bot.client();
        let jid = Jid::from_str("1234567890@s.whatsapp.net").expect("valid jid");

        client.track_presence_subscription(jid.clone(), jid.clone());
        client.track_presence_subscription(jid.clone(), jid.clone());

        let tracked = client.tracked_presence_subscriptions();
        assert_eq!(tracked, vec![jid]);
    }

    #[tokio::test]
    async fn test_presence_unsubscription_removes_tracked_jid() {
        let backend = create_test_backend().await;
        let transport = TokioWebSocketTransportFactory::new();

        let bot = Bot::builder()
            .with_backend_arc(backend)
            .with_transport_factory(transport)
            .with_http_client(MockHttpClient)
            .with_runtime(TokioRuntime)
            .build()
            .await
            .expect("Failed to build bot");

        let client = bot.client();
        let jid = Jid::from_str("1234567890@s.whatsapp.net").expect("valid jid");

        client.track_presence_subscription(jid.clone(), jid.clone());
        client.claim_presence_unsubscribe(&jid);

        assert!(
            client.tracked_presence_subscriptions().is_empty(),
            "unsubscribe tracking should remove the jid"
        );
    }

    #[tokio::test]
    async fn test_unsubscribe_builds_expected_presence_stanza() {
        let jid = Jid::from_str("1234567890@s.whatsapp.net").expect("valid jid");
        let backend = create_test_backend().await;
        let transport = TokioWebSocketTransportFactory::new();

        let bot = Bot::builder()
            .with_backend_arc(backend)
            .with_transport_factory(transport)
            .with_http_client(MockHttpClient)
            .with_runtime(TokioRuntime)
            .build()
            .await
            .expect("Failed to build bot");

        let client = bot.client();
        let node = client.presence().build_unsubscription_node(&jid);

        assert_eq!(node.tag, "presence");
        assert!(node.attrs.get("type").is_some_and(|v| v == "unsubscribe"));
        assert_eq!(
            node.attrs.get("to").map(ToString::to_string),
            Some(jid.to_string())
        );
        assert!(
            node.content.is_none(),
            "unsubscribe stanza should not have children"
        );
    }

    /// Awaiting each subscribe in turn left the noise sender with one job
    /// queued at a time, so every stanza became its own transport write. A
    /// window's worth in flight is what gives the sender something to coalesce.
    #[tokio::test]
    async fn resubscribe_batches_its_stanzas_into_fewer_transport_writes() {
        use std::sync::atomic::Ordering;

        const TRACKED: usize = 24;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        for i in 0..TRACKED {
            let jid: Jid = format!("1904555{i:04}@s.whatsapp.net")
                .parse()
                .expect("valid jid");
            client.track_presence_subscription(jid.clone(), jid);
        }

        let generation = client.connection_generation.load(Ordering::SeqCst);
        client.resubscribe_presence_subscriptions(generation).await;

        assert_eq!(
            transport.sent_count(),
            TRACKED,
            "every tracked contact is still re-subscribed exactly once"
        );
        assert!(
            transport.write_count() < TRACKED,
            "{TRACKED} frames reached the transport in {} writes; the point of \
             the window is that the sender coalesces them",
            transport.write_count(),
        );
    }

    /// The resubscribe walk snapshots the tracked set, then re-checks each JID
    /// before building and sending its stanza. This gates the first window's
    /// first write so an `unsubscribe` lands after the snapshot was taken but
    /// before the walk reaches the window that JID is in.
    #[tokio::test]
    async fn resubscribe_skips_a_jid_unsubscribed_before_its_window() {
        use bytes::Bytes;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct GatedTransport {
            inner: Arc<crate::transport::mock::CapturingMockTransport>,
            started: async_channel::Sender<()>,
            release: async_channel::Receiver<()>,
            gate_next_send: AtomicBool,
        }

        #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
        #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
        impl crate::transport::Transport for GatedTransport {
            async fn send(&self, data: Bytes) -> Result<(), crate::transport::TransportError> {
                if self.gate_next_send.swap(false, Ordering::AcqRel) {
                    self.started
                        .send(())
                        .await
                        .map_err(|_| anyhow::anyhow!("gate observer closed"))?;
                    self.release
                        .recv()
                        .await
                        .map_err(|_| anyhow::anyhow!("gate closed"))?;
                }
                self.inner.send(data).await
            }

            async fn disconnect(&self) {}
        }

        let (client, _transport) = crate::test_utils::create_iq_test_client().await;

        let (started_tx, started_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let captured = Arc::new(crate::transport::mock::CapturingMockTransport::new());
        let gated = crate::socket::NoiseSocket::new(
            Arc::new(TokioRuntime),
            Arc::new(GatedTransport {
                inner: captured.clone(),
                started: started_tx,
                release: release_rx,
                gate_next_send: AtomicBool::new(true),
            }),
            wacore::handshake::NoiseCipher::new(&[0u8; 32]).expect("valid key"),
            wacore::handshake::NoiseCipher::new(&[0u8; 32]).expect("valid key"),
        );
        *client.noise_socket.lock().unwrap() = Some(Arc::new(gated));

        // One full window plus one, so there is a JID the walk has not reached
        // when the first window's first write blocks.
        for i in 0..=RESUBSCRIBE_WINDOW {
            let jid: Jid = format!("1202555{i:04}@s.whatsapp.net")
                .parse()
                .expect("valid jid");
            client.track_presence_subscription(jid.clone(), jid);
        }
        // The set is not modified between this read and the walk's own, and a
        // `HashSet` iterates one state in one order, so this is the order the
        // walk will use — which is what makes "in the second window" true.
        let walk_order = client.tracked_presence_subscriptions();
        let unsubscribed = walk_order[RESUBSCRIBE_WINDOW].clone();

        let generation = client.connection_generation.load(Ordering::SeqCst);
        let resubscribe = {
            let client = client.clone();
            tokio::spawn(async move { client.resubscribe_presence_subscriptions(generation).await })
        };

        started_rx.recv().await.expect("the first write is gated");
        client.claim_presence_unsubscribe(&unsubscribed);
        release_tx.send(()).await.expect("gate released");
        resubscribe
            .await
            .expect("resubscribe task should not panic");

        let targets: Vec<String> =
            crate::test_utils::decrypt_wire_frames(&captured.sent(), &[0u8; 32])
                .iter()
                .map(|plaintext| {
                    let unpacked =
                        wacore_binary::util::unpack(plaintext).expect("a sent frame unpacks");
                    let node = wacore_binary::OwnedNodeRef::new(unpacked.into_owned())
                        .expect("a sent frame decodes");
                    node.get()
                        .get_attr("to")
                        .map(|to| to.to_string())
                        .unwrap_or_default()
                })
                .collect();

        assert_eq!(
            targets.len(),
            RESUBSCRIBE_WINDOW,
            "the window that was in flight is re-subscribed; the next one is not, \
             because the JID it held was untracked first"
        );
        assert!(
            !targets.contains(&unsubscribed.to_string()),
            "a JID unsubscribed before its window is reached must not be re-subscribed"
        );
        assert!(
            !client
                .tracked_presence_subscriptions()
                .contains(&unsubscribed),
            "and the unsubscribe must stand"
        );
    }
}

#[cfg(test)]
#[path = "presence/lid_tests.rs"]
mod lid_tests;
