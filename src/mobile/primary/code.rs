use super::*;
use crate::client::{BoundConnection, subsystem::Subsystem};
use crate::socket::NoiseSocket;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use wacore::pair_code::{PairCodeClaim, PairCodeUtils};
use wacore::runtime::ShutdownSignal;
use wacore::stats::{CollectionStats, HeapSize};
use wacore::time::Instant;

pub use wacore::types::events::{CompanionCodeRequest, CompanionCodeRequestId};

const MAX_PENDING_CODE_REQUESTS: usize = 8;
const MAX_SEEN_CODE_REQUESTS: usize = 256;

/// A primary approves either a scanned QR or a request emitted by
/// `Event::CompanionCodeRequest`. Code text is deliberately absent from Debug.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub enum CompanionInvitation<'a> {
    Qr(&'a CompanionQr),
    Code {
        request_id: CompanionCodeRequestId,
        code: &'a str,
    },
}

impl<'a> From<&'a CompanionQr> for CompanionInvitation<'a> {
    fn from(value: &'a CompanionQr) -> Self {
        Self::Qr(value)
    }
}

pub(crate) struct PrimaryCodeLinking;

impl Subsystem for PrimaryCodeLinking {
    type State = OnceLock<Box<CodeInbox>>;
    const NAME: &'static str = "mobile_primary_code";

    async fn on_connection_cleanup(client: &Client) {
        if let Some(inbox) = client.subsystem::<Self>().get() {
            *inbox.lock() = InboxState::default();
        }
    }

    fn memory(
        state: &Self::State,
        _now: impl FnOnce() -> Instant,
    ) -> Vec<(&'static str, CollectionStats)> {
        let Some(inbox) = state.get() else {
            return Vec::new();
        };
        let state = inbox.lock();
        let records = state
            .pending
            .iter()
            .chain(state.active.iter().map(|active| &active.request));
        let mut count = 0;
        let mut bytes = size_of::<CodeInbox>()
            + state.pending.capacity() * size_of::<CodeRequest>()
            + state.seen.capacity() * size_of::<[u8; 32]>();
        for request in records {
            count += 1;
            bytes += size_of::<CompanionCodeHello>() + request.hello.heap_bytes();
        }
        vec![("requests", CollectionStats::new(count, bytes as u64))]
    }
}

#[derive(Default)]
pub(crate) struct CodeInbox(Mutex<InboxState>);

#[derive(Default)]
struct InboxState {
    pending: VecDeque<CodeRequest>,
    active: Option<ActiveCodeRequest>,
    connection: Option<ConnectionStamp>,
    seen: Vec<[u8; 32]>,
}

struct ConnectionStamp {
    generation: u64,
    socket: Weak<NoiseSocket>,
    shutdown: ShutdownSignal,
}

impl ConnectionStamp {
    fn capture(scope: &BoundConnection<'_>) -> Self {
        Self {
            generation: scope.generation,
            socket: scope.socket.clone(),
            shutdown: scope.shutdown.clone(),
        }
    }
    fn matches(&self, scope: &BoundConnection<'_>) -> bool {
        !self.shutdown.is_fired()
            && self.generation == scope.generation
            && self.socket.ptr_eq(&scope.socket)
    }
}

struct CodeRequest {
    id: CompanionCodeRequestId,
    hello: Arc<CompanionCodeHello>,
    connection: ConnectionStamp,
    expires: Instant,
    attempts: u32,
}

impl CodeRequest {
    fn event(&self, now: Instant) -> CompanionCodeRequest {
        CompanionCodeRequest::builder()
            .request_id(self.id)
            .maybe_platform(self.hello.platform())
            .maybe_display(self.hello.display().map(str::to_owned))
            .timeout(self.expires.saturating_duration_since(now))
            .build()
    }
}

struct ActiveCodeRequest {
    request: CodeRequest,
    claim: PairCodeClaim,
    deadline: Instant,
    finish: async_channel::Sender<CompanionCodeFinish>,
    send_started: bool,
}

impl InboxState {
    fn expire(&mut self, scope: &BoundConnection<'_>, now: Instant) {
        if self
            .connection
            .as_ref()
            .is_none_or(|connection| !connection.matches(scope))
        {
            self.pending.clear();
            self.active = None;
            self.seen.clear();
            self.connection = Some(ConnectionStamp::capture(scope));
        }
        self.pending
            .retain(|request| request.expires > now && request.connection.matches(scope));
        if let Some(active) = &self.active
            && (active.deadline <= now || !active.request.connection.matches(scope))
        {
            let claim = active.claim;
            self.release(claim, true, scope, now);
        }
    }

    fn release(
        &mut self,
        claim: PairCodeClaim,
        requeue: bool,
        scope: &BoundConnection<'_>,
        now: Instant,
    ) {
        if self
            .active
            .as_ref()
            .is_none_or(|active| active.claim != claim)
        {
            return;
        }
        let Some(active) = self.active.take() else {
            return;
        };
        if requeue
            && active.request.expires > now
            && active.request.attempts < PairCodeUtils::max_primary_hello_attempts()
            && active.request.connection.matches(scope)
            && scope.ensure_current().is_ok()
        {
            self.pending.push_front(active.request);
        }
    }
}

impl CodeInbox {
    fn lock(&self) -> MutexGuard<'_, InboxState> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn receive(
        &self,
        scope: &BoundConnection<'_>,
        notification: PrimaryCodeNotification,
        now: Instant,
    ) -> Option<CompanionCodeRequest> {
        let mut state = self.lock();
        if scope.ensure_current().is_err() {
            return None;
        }
        state.expire(scope, now);
        match notification {
            PrimaryCodeNotification::Hello(hello) => {
                let digest: [u8; 32] = Sha256::digest(hello.reference().as_bytes()).into();
                if state.seen.contains(&digest)
                    || state.seen.len() >= MAX_SEEN_CODE_REQUESTS
                    || state.pending.len() + usize::from(state.active.is_some())
                        >= MAX_PENDING_CODE_REQUESTS
                {
                    return None;
                }
                state.seen.push(digest);
                let request = CodeRequest {
                    id: CompanionCodeRequestId::fresh(),
                    hello: Arc::new(hello),
                    connection: ConnectionStamp::capture(scope),
                    expires: now + PairCodeUtils::code_validity(),
                    attempts: 0,
                };
                let event = request.event(now);
                state.pending.push_back(request);
                Some(event)
            }
            PrimaryCodeNotification::Finish(finish) => {
                if let Some(active) = &state.active
                    && bool::from(
                        active
                            .request
                            .hello
                            .reference()
                            .as_bytes()
                            .ct_eq(finish.reference().as_bytes()),
                    )
                {
                    let _ = active.finish.try_send(finish);
                }
                None
            }
            _ => None,
        }
    }

    fn claim<'a>(
        &'a self,
        scope: &'a BoundConnection<'a>,
        id: CompanionCodeRequestId,
        now: Instant,
    ) -> Result<
        (
            Arc<CompanionCodeHello>,
            async_channel::Receiver<CompanionCodeFinish>,
            CodeReservation<'a>,
        ),
        PrimaryManagementError,
    > {
        let mut state = self.lock();
        scope
            .ensure_current()
            .map_err(|_| PrimaryManagementError::StaleConnection)?;
        state.expire(scope, now);
        if state.active.is_some() {
            return Err(PrimaryManagementError::CodeRequestUnavailable);
        }
        let index = state
            .pending
            .iter()
            .position(|request| request.id == id)
            .ok_or(PrimaryManagementError::CodeRequestUnavailable)?;
        let request = state
            .pending
            .remove(index)
            .ok_or(PrimaryManagementError::CodeRequestUnavailable)?;
        let hello = Arc::clone(&request.hello);
        let claim = PairCodeClaim::next();
        let (finish, receiver) = async_channel::bounded(4);
        let deadline =
            (now + PairCodeUtils::primary_hello_pair_success_timeout()).min(request.expires);
        state.active = Some(ActiveCodeRequest {
            request,
            claim,
            deadline,
            finish,
            send_started: false,
        });
        Ok((
            hello,
            receiver,
            CodeReservation {
                inbox: self,
                claim,
                return_pending: true,
                scope,
                deadline,
            },
        ))
    }
}

struct CodeReservation<'a> {
    inbox: &'a CodeInbox,
    claim: PairCodeClaim,
    return_pending: bool,
    scope: &'a BoundConnection<'a>,
    deadline: Instant,
}

impl CodeReservation<'_> {
    fn active<'s>(
        &self,
        state: &'s mut InboxState,
        now: Instant,
    ) -> Result<&'s mut ActiveCodeRequest, PrimaryManagementError> {
        self.scope
            .ensure_current()
            .map_err(|_| PrimaryManagementError::StaleConnection)?;
        let active = state
            .active
            .as_mut()
            .ok_or(PrimaryManagementError::CodeRequestUnavailable)?;
        if active.claim != self.claim
            || active.deadline <= now
            || !active.request.connection.matches(self.scope)
        {
            return Err(PrimaryManagementError::CodeRequestUnavailable);
        }
        Ok(active)
    }

    fn begin_send(&self, now: Instant) -> Result<(), PrimaryManagementError> {
        let mut state = self.inbox.lock();
        let active = self.active(&mut state, now)?;
        // Cancellation after handing over to the send path may leave bytes on the wire.
        if !active.send_started {
            active.request.attempts += 1;
            active.send_started = true;
        }
        Ok(())
    }

    fn consume(mut self) -> Result<(), PrimaryManagementError> {
        let mut state = self.inbox.lock();
        self.active(&mut state, self.scope.client.runtime.monotonic_time())?;
        self.return_pending = false;
        Ok(())
    }
}

impl Drop for CodeReservation<'_> {
    fn drop(&mut self) {
        self.inbox.lock().release(
            self.claim,
            self.return_pending,
            self.scope,
            self.scope.client.runtime.monotonic_time(),
        );
    }
}

pub(crate) fn handle_notification(
    client: &Arc<Client>,
    node: &wacore_binary::NodeRef<'_>,
    shutdown: &ShutdownSignal,
) {
    if shutdown.is_fired()
        || node.get_attr("from").map(|value| value.as_str()).as_deref() != Some("s.whatsapp.net")
    {
        return;
    }
    let Ok(scope) = client.capture_connection_scope() else {
        return;
    };
    let Some(registration) = node.get_optional_child("link_code_companion_reg") else {
        return;
    };
    let notification = match PrimaryCodeNotification::parse(registration) {
        Ok(Some(notification)) => notification,
        Ok(None) => return,
        Err(error) => {
            log::debug!("Rejected primary code notification: {error}");
            return;
        }
    };
    if shutdown.is_fired() {
        return;
    }
    let inbox = client
        .subsystem::<PrimaryCodeLinking>()
        .get_or_init(|| Box::new(CodeInbox::default()));
    if let Some(event) = inbox.receive(&scope, notification, client.runtime.monotonic_time()) {
        client
            .core
            .event_bus
            .dispatch(crate::types::events::Event::CompanionCodeRequest(event));
    }
}

impl MobilePrimaryApi<'_> {
    /// Read unclaimed code requests for this authenticated primary connection.
    /// Reconnection, expiration and completed approvals retire their IDs.
    pub fn pending_code_requests(
        &self,
    ) -> Result<Vec<CompanionCodeRequest>, PrimaryManagementError> {
        let scope = self
            .client
            .capture_connection_scope()
            .map_err(PrimaryManagementError::connection)?;
        let Some(inbox) = self.client.subsystem::<PrimaryCodeLinking>().get() else {
            return Ok(Vec::new());
        };
        let now = self.client.runtime.monotonic_time();
        let mut state = inbox.lock();
        scope
            .ensure_current()
            .map_err(|_| PrimaryManagementError::StaleConnection)?;
        state.expire(&scope, now);
        Ok(state
            .pending
            .iter()
            .map(|request| request.event(now))
            .collect())
    }

    pub(super) async fn prepare_code_invitation<R: Rng + CryptoRng>(
        &self,
        id: CompanionCodeRequestId,
        code: &str,
        server: &Jid,
        scope: &BoundConnection<'_>,
        rng: &mut R,
    ) -> Result<CompanionQr, PrimaryManagementError> {
        use rand::RngExt as _;
        let code = CompanionPairingCode::parse(code)?;
        let inbox = self
            .client
            .subsystem::<PrimaryCodeLinking>()
            .get()
            .ok_or(PrimaryManagementError::CodeRequestUnavailable)?;
        let (invitation, receiver, reservation) =
            inbox.claim(scope, id, self.client.runtime.monotonic_time())?;
        let ephemeral = wacore::libsignal::protocol::KeyPair::generate(rng);
        let mut salt = [0; 32];
        let mut iv = [0; 16];
        rng.fill(&mut salt);
        rng.fill(&mut iv);
        let wrapped = *invitation.wrapped_ephemeral();
        let invitation = {
            let exchange = async {
                let hello = wacore::runtime::blocking(&*self.client.runtime, move || {
                    code.prepare_primary_hello(&wrapped, &ephemeral, &salt, &iv)
                })
                .await?;
                scope
                    .ensure_current()
                    .map_err(|_| PrimaryManagementError::StaleConnection)?;
                let platform = invitation
                    .platform()
                    .map_or_else(|| "link-code".to_owned(), |value| value.to_string());
                self.client.mobile_primary()?;
                reservation.begin_send(self.client.runtime.monotonic_time())?;
                let exchange = self
                    .send_code_hello_in_scope(
                        server,
                        invitation.reference(),
                        invitation.noise_public_key(),
                        &platform,
                        hello,
                        Some(scope),
                    )
                    .await?;
                for _ in 0..8 {
                    let finish = receiver
                        .recv()
                        .await
                        .map_err(|_| PrimaryManagementError::StaleConnection)?;
                    scope
                        .ensure_current()
                        .map_err(|_| PrimaryManagementError::StaleConnection)?;
                    self.client.mobile_primary()?;
                    match exchange.authenticate_finish(
                        &self.client.persistence_manager.get_device_snapshot(),
                        finish.reference().as_bytes(),
                        finish.identity_public_key(),
                        finish.wrapped_bundle(),
                    ) {
                        Ok(invitation) => return Ok(invitation),
                        Err(PrimaryManagementError::Crypto(_)) => continue,
                        Err(error) => return Err(error),
                    }
                }
                Err(PrimaryManagementError::Crypto(
                    PrimaryLinkError::Authentication,
                ))
            };
            let closed = wacore::runtime::wait_for_shutdown(&scope.shutdown);
            let deadline = wacore::runtime::timeout(
                &*self.client.runtime,
                reservation
                    .deadline
                    .saturating_duration_since(self.client.runtime.monotonic_time()),
                exchange,
            );
            use futures::FutureExt as _;
            futures::pin_mut!(closed, deadline);
            futures::select_biased! {
                _ = closed.fuse() => return Err(PrimaryManagementError::StaleConnection),
                result = deadline.fuse() => result.map_err(|_| PrimaryManagementError::CodeExchangeTimedOut)??,
            }
        };
        reservation.consume()?;
        Ok(invitation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore_binary::builder::NodeBuilder;

    fn hello(reference: &str) -> PrimaryCodeNotification {
        let node = NodeBuilder::new("link_code_companion_reg")
            .attr("stage", "companion_hello")
            .children([
                NodeBuilder::new("link_code_pairing_ref")
                    .bytes(reference.as_bytes().to_vec())
                    .build(),
                NodeBuilder::new("link_code_pairing_wrapped_companion_ephemeral_pub")
                    .bytes(vec![1; 80])
                    .build(),
                NodeBuilder::new("companion_server_auth_key_pub")
                    .bytes(vec![2; 32])
                    .build(),
            ])
            .build();
        PrimaryCodeNotification::parse(&node.as_node_ref())
            .unwrap()
            .unwrap()
    }

    async fn client() -> Arc<Client> {
        let (client, _) = crate::test_utils::create_primary_iq_test_client_with_backend(
            crate::test_utils::primary_test_backend(),
        )
        .await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client
    }

    #[tokio::test]
    async fn code_inbox_bounds_duplicates_and_expires_requests() {
        let client = client().await;
        let scope = client.capture_connection_scope().unwrap();
        let inbox = client
            .subsystem::<PrimaryCodeLinking>()
            .get_or_init(|| Box::new(CodeInbox::default()));
        let now = client.runtime.monotonic_time();
        let first = inbox.receive(&scope, hello("first"), now).unwrap();
        assert!(inbox.receive(&scope, hello("first"), now).is_none());
        for index in 1..MAX_PENDING_CODE_REQUESTS {
            assert!(
                inbox
                    .receive(&scope, hello(&format!("request-{index}")), now)
                    .is_some()
            );
        }
        assert!(inbox.receive(&scope, hello("overflow"), now).is_none());
        assert_eq!(
            client
                .mobile_primary()
                .unwrap()
                .pending_code_requests()
                .unwrap()
                .len(),
            MAX_PENDING_CODE_REQUESTS
        );
        assert!(matches!(
            inbox.claim(
                &scope,
                first.request_id,
                now + PairCodeUtils::code_validity()
            ),
            Err(PrimaryManagementError::CodeRequestUnavailable)
        ));
        assert!(
            client
                .mobile_primary()
                .unwrap()
                .pending_code_requests()
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn code_reservations_allow_bounded_retries_and_cannot_clear_successors() {
        let client = client().await;
        let scope = client.capture_connection_scope().unwrap();
        let inbox = client
            .subsystem::<PrimaryCodeLinking>()
            .get_or_init(|| Box::new(CodeInbox::default()));
        let now = client.runtime.monotonic_time();
        let first = inbox.receive(&scope, hello("first"), now).unwrap();
        let (_, _, reservation) = inbox.claim(&scope, first.request_id, now).unwrap();
        assert!(matches!(
            inbox.claim(&scope, first.request_id, now),
            Err(PrimaryManagementError::CodeRequestUnavailable)
        ));
        drop(reservation);
        assert_eq!(inbox.lock().pending.len(), 1);
        let (_, old_receiver, old_reservation) =
            inbox.claim(&scope, first.request_id, now).unwrap();
        PrimaryCodeLinking::on_connection_cleanup(&client).await;
        assert!(old_receiver.is_closed());
        let next = inbox.receive(&scope, hello("next"), now).unwrap();
        let (_, _, replacement) = inbox.claim(&scope, next.request_id, now).unwrap();
        drop(old_reservation);
        assert_eq!(
            inbox.lock().active.as_ref().unwrap().claim,
            replacement.claim
        );
        drop(replacement);
        for _ in 0..8 {
            let (_, _, reservation) = inbox.claim(&scope, next.request_id, now).unwrap();
            drop(reservation);
        }
        assert_eq!(inbox.lock().pending[0].attempts, 0);
        for _ in 0..PairCodeUtils::max_primary_hello_attempts() {
            let (_, _, reservation) = inbox.claim(&scope, next.request_id, now).unwrap();
            reservation.begin_send(now).unwrap();
            drop(reservation);
        }
        assert!(matches!(
            inbox.claim(&scope, next.request_id, now),
            Err(PrimaryManagementError::CodeRequestUnavailable)
        ));
    }

    #[tokio::test]
    async fn expired_active_claim_requeues_before_old_reservation_drop() {
        for sent in [false, true] {
            let client = client().await;
            let scope = client.capture_connection_scope().unwrap();
            let inbox = CodeInbox::default();
            let now = client.runtime.monotonic_time();
            let event = inbox.receive(&scope, hello("claim-expiry"), now).unwrap();
            let (_, _, old) = inbox.claim(&scope, event.request_id, now).unwrap();
            if sent {
                old.begin_send(now).unwrap();
            }
            let later = now + PairCodeUtils::primary_hello_pair_success_timeout();
            inbox.lock().expire(&scope, later);
            assert_eq!(inbox.lock().pending.len(), 1);
            let (_, _, replacement) = inbox.claim(&scope, event.request_id, later).unwrap();
            assert!(matches!(
                old.consume(),
                Err(PrimaryManagementError::CodeRequestUnavailable)
            ));
            assert_eq!(
                inbox.lock().active.as_ref().unwrap().claim,
                replacement.claim
            );
            assert_eq!(
                inbox.lock().active.as_ref().unwrap().request.attempts,
                u32::from(sent)
            );
            drop(replacement);
        }
    }

    #[tokio::test]
    async fn reference_history_is_bounded_and_resets_only_with_the_connection() {
        let client = client().await;
        let scope = client.capture_connection_scope().unwrap();
        let inbox = CodeInbox::default();
        let now = client.runtime.monotonic_time();
        for index in 0..MAX_SEEN_CODE_REQUESTS {
            let arrival = now + PairCodeUtils::code_validity() * index as u32;
            assert!(
                inbox
                    .receive(&scope, hello(&format!("seen-{index}")), arrival)
                    .is_some()
            );
        }
        assert_eq!(inbox.lock().seen.len(), MAX_SEEN_CODE_REQUESTS);
        let later = now + PairCodeUtils::code_validity() * MAX_SEEN_CODE_REQUESTS as u32;
        assert!(
            inbox
                .receive(&scope, hello("overflow-history"), later)
                .is_none()
        );
        assert!(inbox.receive(&scope, hello("seen-0"), later).is_none());
        crate::test_utils::install_iq_test_socket(
            &client,
            Arc::new(crate::transport::mock::CapturingMockTransport::new()),
        );
        let current = client.capture_connection_scope().unwrap();
        assert!(inbox.receive(&current, hello("seen-0"), later).is_some());
        assert_eq!(inbox.lock().seen.len(), 1);
    }

    #[tokio::test]
    async fn late_claim_cannot_extend_the_original_request_deadline() {
        let client = client().await;
        let scope = client.capture_connection_scope().unwrap();
        let inbox = CodeInbox::default();
        let now = client.runtime.monotonic_time();
        let event = inbox.receive(&scope, hello("late-claim"), now).unwrap();
        let expires = now + PairCodeUtils::code_validity();
        let (_, _, claim) = inbox
            .claim(
                &scope,
                event.request_id,
                expires - std::time::Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(claim.deadline, expires);
        assert!(matches!(
            claim.begin_send(expires),
            Err(PrimaryManagementError::CodeRequestUnavailable)
        ));
    }

    #[tokio::test]
    async fn expired_reference_cannot_restart_its_admission_window() {
        let client = client().await;
        let scope = client.capture_connection_scope().unwrap();
        let inbox = CodeInbox::default();
        let now = client.runtime.monotonic_time();
        inbox
            .receive(&scope, hello("replayed-expired"), now)
            .unwrap();
        assert!(
            inbox
                .receive(
                    &scope,
                    hello("replayed-expired"),
                    now + PairCodeUtils::code_validity()
                )
                .is_none()
        );
    }

    #[tokio::test]
    async fn code_requests_do_not_survive_same_generation_socket_replacement() {
        let client = client().await;
        let scope = client.capture_connection_scope().unwrap();
        let inbox = client
            .subsystem::<PrimaryCodeLinking>()
            .get_or_init(|| Box::new(CodeInbox::default()));
        inbox
            .receive(&scope, hello("retired"), client.runtime.monotonic_time())
            .unwrap();
        crate::test_utils::install_iq_test_socket(
            &client,
            Arc::new(crate::transport::mock::CapturingMockTransport::new()),
        );
        assert!(
            client
                .mobile_primary()
                .unwrap()
                .pending_code_requests()
                .unwrap()
                .is_empty()
        );
        assert!(scope.ensure_current().is_err());
    }

    #[tokio::test]
    async fn malformed_code_does_not_consume_a_request_or_emit_an_iq() {
        use rand::SeedableRng;
        let (client, transport) = crate::test_utils::create_primary_iq_test_client_with_backend(
            crate::test_utils::primary_test_backend(),
        )
        .await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let scope = client.capture_connection_scope().unwrap();
        let inbox = client
            .subsystem::<PrimaryCodeLinking>()
            .get_or_init(|| Box::new(CodeInbox::default()));
        let request = inbox
            .receive(
                &scope,
                hello("not-consumed"),
                client.runtime.monotonic_time(),
            )
            .unwrap();
        let server = "s.whatsapp.net".parse().unwrap();
        let mut rng = rand::rngs::StdRng::seed_from_u64(21713);
        for code in ["", "bad-code", "123456789", "1234😀"] {
            let error = client
                .mobile_primary()
                .unwrap()
                .link_companion(
                    CompanionLinkRequest::builder()
                        .invitation(CompanionInvitation::Code {
                            request_id: request.request_id,
                            code,
                        })
                        .server(&server)
                        .timestamp_seconds(100)
                        .build(),
                    &mut rng,
                )
                .await;
            assert!(matches!(
                error,
                Err(PrimaryManagementError::Crypto(
                    PrimaryLinkError::InvalidInput(_)
                ))
            ));
            assert_eq!(inbox.lock().pending[0].attempts, 0);
        }
        assert!(transport.sent().is_empty());
    }
}
