use wacore::session_engine::exchange::{AwaitingExchange, RegisteredExchange};

use crate::client::Client;
use crate::client::ClientError;
use crate::client::{ResponseWaiter, StreamSink, StreamedResponse};
use crate::socket::error::{EncryptSendError, SocketError};
use futures::FutureExt;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use thiserror::Error;
use wacore::iq::spec::IqStreamSpec;
use wacore::runtime::timeout as rt_timeout;
use wacore_binary::Node;

pub use wacore::request::{InfoQuery, InfoQueryType, RequestUtils};

/// How long an IQ waits for its answer when the caller does not pass a timeout
/// of its own. Callers may pass a longer one, so this bounds the default path
/// rather than every request; app-state derives its reservation wait from it on
/// that basis, since the sends it waits behind take the default.
pub(crate) const DEFAULT_IQ_TIMEOUT: Duration = Duration::from_secs(75);
const IQ_ID_ATTR: &str = "id";
const IQ_TAG: &str = "iq";
type IqAttributes = &'static [(&'static str, &'static str)];

fn with_iq_attributes(mut node: Node, attributes: IqAttributes) -> Node {
    for &(name, value) in attributes {
        if !matches!(name, "id" | "xmlns" | "type" | "to" | "target")
            && !node.attrs.contains_key(name)
        {
            node.attrs.insert(name, value);
        }
    }
    node
}

/// Type-erased send future handed to [`Client::send_and_wait_iq`]. Boxing it
/// keeps that function non-generic so it isn't re-monomorphized per `IqSpec`.
/// `Send` on native (IQ awaits happen inside spawned handler tasks); dropped
/// on wasm where the runtime is single-threaded.
#[cfg(not(target_arch = "wasm32"))]
type IqSendFuture<'a> =
    std::pin::Pin<Box<dyn Future<Output = Result<(), ClientError>> + Send + 'a>>;
#[cfg(target_arch = "wasm32")]
type IqSendFuture<'a> = std::pin::Pin<Box<dyn Future<Output = Result<(), ClientError>> + 'a>>;

/// Runs once the request is on the wire and before the response is awaited.
///
/// A caller that must hold a lock across the send — the waiter has to be in the
/// map before the stanza leaves, or a fast response is dropped as unmatched —
/// releases it here instead of holding it through the whole round trip. Boxed
/// rather than generic for the same reason [`IqSendFuture`] is, and `None` on
/// every other path costs nothing.
#[cfg(not(target_arch = "wasm32"))]
type IqOnSent<'a> = Box<dyn FnOnce() + Send + 'a>;
#[cfg(target_arch = "wasm32")]
type IqOnSent<'a> = Box<dyn FnOnce() + 'a>;

/// Submission options for the scoped prepared branches: response
/// policy and attributes from preparation, sender acceptance tracking
/// for the caller, and the on-sent hook.
struct ScopedIqOptions<'a> {
    attributes: IqAttributes,
    policy: IqResponsePolicy,
    accepted: Option<&'a std::sync::atomic::AtomicBool>,
    on_sent: Option<IqOnSent<'a>>,
}

/// Removes a pending `response_waiters` entry when dropped.
///
/// `send_and_wait_iq` can be cancelled mid-await — e.g. the losing side of a
/// `futures::try_join!` is dropped the instant its sibling errors. Without this
/// guard the registered waiter would linger in the map: the explicit cleanups
/// only fired on the send-fail / timeout / shutdown paths, never on
/// cancellation-via-drop, and a lingering waiter suppresses routine keepalives
/// until the watchdog requires a probe. Dropping the guard removes the entry on
/// every exit path; on success `resolve_waiters` already removed it, so it's a no-op.
pub(crate) struct ResponseWaiterGuard {
    waiters: Arc<std::sync::Mutex<crate::client::ResponseWaiterMap>>,
    req_id: String,
    cleanup_generation: NonZeroU64,
}

impl ResponseWaiterGuard {
    pub(crate) fn new(
        waiters: Arc<std::sync::Mutex<crate::client::ResponseWaiterMap>>,
        req_id: String,
        cleanup_generation: NonZeroU64,
    ) -> Self {
        Self {
            waiters,
            req_id,
            cleanup_generation,
        }
    }
}

impl Drop for ResponseWaiterGuard {
    fn drop(&mut self) {
        self.waiters
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove_guarded(&self.req_id, self.cleanup_generation);
    }
}

/// Outcome of the per-spec encode/build step in [`Client::execute`]. Owned (no
/// spec type parameter) so the send/wait tail behind it stays non-generic.
enum PreparedIq {
    /// Fully binary-encoded stanza from `encode_iq_direct` (fast path).
    Encoded(Vec<u8>),
    /// Fallback: an `InfoQuery` from `build_iq`, still to be marshalled.
    /// Boxed to keep the enum small (`InfoQuery` is ~200 bytes vs the
    /// fast-path `Vec`'s 24) — one alloc per fallback IQ, control-plane only.
    Query(Box<InfoQuery<'static>>),
}

#[derive(Clone, Copy)]
enum IqResponsePolicy {
    Raw,
    LegacySpec,
    ContextualSpec,
}

/// A rejection stanza kept for the caller, wrapping the node the receive path decoded.
///
/// Exists for its `Debug`, which summarizes safe protocol context: background IQ
/// failures are logged with `{e:?}` on the connect path, and an error stanza can carry a
/// JID. Reading the contents is [`Deref`] away, but that is now the caller's choice.
///
/// [`Deref`]: std::ops::Deref
#[derive(Clone)]
pub struct RejectionStanza(Arc<wacore_binary::OwnedNodeRef>);

impl RejectionStanza {
    /// The preserved node behind its refcount, for a caller that wants to keep or share it.
    pub fn as_arc(&self) -> &Arc<wacore_binary::OwnedNodeRef> {
        &self.0
    }

    /// Takes the preserved node out, consuming the wrapper.
    pub fn into_arc(self) -> Arc<wacore_binary::OwnedNodeRef> {
        self.0
    }
}

impl From<Arc<wacore_binary::OwnedNodeRef>> for RejectionStanza {
    fn from(response: Arc<wacore_binary::OwnedNodeRef>) -> Self {
        Self(response)
    }
}

impl std::ops::Deref for RejectionStanza {
    type Target = wacore_binary::OwnedNodeRef;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::fmt::Debug for RejectionStanza {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(
            &wacore_binary::diagnostics::NodeSummary::from(self.0.get()),
            f,
        )
    }
}

/// Failure to encode or validate an IQ request.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum IqEncodeError {
    #[error("{0}")]
    Binary(#[from] wacore_binary::error::BinaryError),
    #[error("{0}")]
    UsyncValidation(#[from] wacore::iq::usync::UsyncValidationError),
    #[error("direct IQ encoder did not preserve the request ID")]
    RequestIdMismatch,
    #[error("contextual IQ contracts require execute, not execute_streaming")]
    StreamingContextUnsupported,
}

#[derive(Debug, Error)]
enum IqInputError {
    #[error("expected an <iq> stanza, got <{0}>")]
    UnexpectedTag(String),
    #[error("decoded response has no root node")]
    MissingRoot,
}

#[derive(Error)]
#[non_exhaustive]
pub enum IqError {
    #[error("IQ request timed out")]
    Timeout,
    #[error("client is not connected")]
    NotConnected,
    #[error("socket error: {0}")]
    Socket(#[from] SocketError),
    #[error("encrypted send pipeline failed: {0}")]
    EncryptSend(#[from] EncryptSendError),
    // Boxed to break the `ClientError::Iq(IqError)` <-> `IqError::ClientState`
    // type cycle (both would otherwise be infinitely sized).
    #[error("client state prevented send: {0}")]
    ClientState(#[source] wacore::error::BoxedErrorSource<ClientError>),
    #[error("received disconnect node during IQ wait: {}", wacore_binary::diagnostics::NodeSummary::from(.0.as_ref()))]
    Disconnected(Box<Node>),
    #[error("received a server error response: code={code}, text={}, class={:?}, backoff={backoff:?}", wacore_binary::diagnostics::ProtocolText::new(.text), .error_type.as_deref().map(wacore_binary::diagnostics::ProtocolText::new))]
    ServerError {
        code: u16,
        text: String,
        /// XMPP error class from the `type` attr; `None` if absent.
        error_type: Option<String>,
        /// Server-directed retry delay in seconds from the `backoff` attr; `None` if absent.
        backoff: Option<u32>,
        /// The `type="error"` stanza verbatim, handed over whole the way a `type="result"`
        /// one is. What matters in a protocol error is the caller's judgement, so the summary
        /// above does not replace it: unread attributes, children and bytes stay readable.
        response: RejectionStanza,
    },
    #[error("received unexpected IQ response type: {:?}", .got.as_deref().map(wacore_binary::diagnostics::ProtocolText::new))]
    UnexpectedResponseType { got: Option<String> },
    #[error("internal channel closed unexpectedly")]
    InternalChannelClosed,
    /// A newer core IQ error that this facade does not classify yet.
    ///
    /// Keeping the original error as the source avoids reporting a transport
    /// closure when a newer protocol or storage classification is introduced
    /// in `wacore` before this facade learns its dedicated variant.
    #[error("unclassified IQ error: {0}")]
    Unclassified(#[source] wacore::request::IqError),
    #[error("IQ request ID is already in flight: {}", wacore_binary::diagnostics::ObservedId::new(.0))]
    DuplicateRequestId(String),
    #[error("failed to encode IQ request: {}", wacore::diagnostics::ErrorSummary(.0))]
    EncodeError(#[source] IqEncodeError),
    #[error("failed to parse IQ response: {}", wacore::diagnostics::ErrorSummary(.0.as_ref()))]
    ParseError(#[source] Box<dyn std::error::Error + Send + Sync>),
}

// The disconnect stanza stays on the public error for programmatic handling,
// but IQ failures are routinely formatted by callers' warning/error logs.
impl std::fmt::Debug for IqError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => f.write_str("Timeout"),
            Self::NotConnected => f.write_str("NotConnected"),
            Self::InternalChannelClosed => f.write_str("InternalChannelClosed"),
            Self::Disconnected(node) => f
                .debug_tuple("Disconnected")
                .field(&wacore_binary::diagnostics::NodeSummary::from(
                    node.as_ref(),
                ))
                .finish(),
            Self::UnexpectedResponseType { got } => f
                .debug_struct("UnexpectedResponseType")
                .field(
                    "got",
                    &got.as_deref()
                        .map(wacore_binary::diagnostics::ProtocolText::new),
                )
                .finish(),
            Self::Socket(value) => f.debug_tuple("Socket").field(value).finish(),
            Self::EncryptSend(value) => f.debug_tuple("EncryptSend").field(value).finish(),
            Self::ClientState(value) => f.debug_tuple("ClientState").field(value).finish(),
            Self::Unclassified(value) => f.debug_tuple("Unclassified").field(value).finish(),
            Self::DuplicateRequestId(value) => f
                .debug_tuple("DuplicateRequestId")
                .field(&wacore_binary::diagnostics::ObservedId::new(value))
                .finish(),
            Self::EncodeError(value) => f
                .debug_tuple("EncodeError")
                .field(&wacore::diagnostics::ErrorSummary(value))
                .finish(),
            Self::ParseError(value) => f
                .debug_tuple("ParseError")
                .field(&wacore::diagnostics::ErrorSummary(value.as_ref()))
                .finish(),
            Self::ServerError {
                code,
                text,
                error_type,
                backoff,
                response,
            } => f
                .debug_struct("ServerError")
                .field("code", code)
                .field("text", &wacore_binary::diagnostics::ProtocolText::new(text))
                .field(
                    "error_type",
                    &error_type
                        .as_deref()
                        .map(wacore_binary::diagnostics::ProtocolText::new),
                )
                .field("backoff", backoff)
                .field("response", response)
                .finish(),
        }
    }
}

impl IqError {
    /// The server refusal's code and backoff hint, when this error is one.
    /// The facade variant and an unclassified core error carry the same
    /// pair; callers classifying a refusal read it here instead of
    /// restating both matches.
    #[cold]
    #[inline(never)]
    pub(crate) fn server_code_backoff(&self) -> Option<(u16, Option<u32>)> {
        match self {
            IqError::ServerError { code, backoff, .. } => Some((*code, *backoff)),
            IqError::Unclassified(wacore::request::IqError::ServerError {
                code, backoff, ..
            }) => Some((*code, *backoff)),
            _ => None,
        }
    }

    pub(crate) fn is_transport_unavailable(&self) -> bool {
        match self {
            IqError::NotConnected | IqError::Disconnected(_) | IqError::InternalChannelClosed => {
                true
            }
            IqError::EncryptSend(error) => error.is_transport_unavailable(),
            IqError::ClientState(client) => client.is_transport_unavailable(),
            IqError::Unclassified(error) => error.is_transport_unavailable(),
            _ => false,
        }
    }

    /// The request went out and no answer came back in time.
    ///
    /// Matched exhaustively so a new variant has to be classified here rather
    /// than defaulting to "not a timeout" unnoticed.
    pub(crate) fn is_timeout(&self) -> bool {
        match self {
            IqError::Timeout => true,
            IqError::NotConnected
            | IqError::Socket(_)
            | IqError::EncryptSend(_)
            | IqError::ClientState(_)
            | IqError::Disconnected(_)
            | IqError::ServerError { .. }
            | IqError::UnexpectedResponseType { .. }
            | IqError::InternalChannelClosed
            | IqError::DuplicateRequestId(_)
            | IqError::EncodeError(_)
            | IqError::ParseError(_) => false,
            IqError::Unclassified(error) => error.is_timeout(),
        }
    }

    /// Lifts a response-classification failure onto the response it was read
    /// from. Taken by reference and cloned only on the arm that keeps it, so
    /// the other arms cost nothing.
    pub fn from_response(
        err: wacore::request::IqError,
        response: &Arc<wacore_binary::OwnedNodeRef>,
    ) -> Self {
        match err {
            wacore::request::IqError::Timeout => Self::Timeout,
            wacore::request::IqError::NotConnected => Self::NotConnected,
            wacore::request::IqError::Disconnected(node) => Self::Disconnected(node),
            wacore::request::IqError::ServerError {
                code,
                text,
                error_type,
                backoff,
            } => Self::ServerError {
                code,
                text,
                error_type,
                backoff,
                response: response.clone().into(),
            },
            wacore::request::IqError::UnexpectedResponseType { got } => {
                Self::UnexpectedResponseType { got }
            }
            wacore::request::IqError::InternalChannelClosed => Self::InternalChannelClosed,
            // wacore::IqError is #[non_exhaustive]. Preserve a newer variant's
            // source until this facade can assign it a dedicated meaning.
            other => Self::Unclassified(other),
        }
    }
}

impl Client {
    pub(crate) fn generate_request_id(&self) -> String {
        self.request_utils.generate_request_id()
    }

    /// Generate a content identifier in the WhatsApp protocol format.
    ///
    /// [`Client::send`] generates an ID automatically. Use this method when
    /// the ID must be known before constructing a [`crate::SendRequest`], then
    /// pass it to [`crate::SendOptions::with_message_id`]. An edit or revoke
    /// retains its target's content ID and uses a separate [`crate::StanzaId`].
    pub fn generate_message_id(&self) -> crate::MessageId {
        crate::MessageId::try_from(self.generate_message_id_at(self.runtime.wall_time_secs_u64()))
            .expect("generated message IDs are nonempty")
    }

    /// Same as [`Self::generate_message_id`], but against a caller-supplied
    /// second (see [`RequestUtils::generate_message_id_at`]).
    pub(crate) fn generate_message_id_at(&self, unix_secs: u64) -> String {
        let device_snapshot = self.persistence_manager.get_device_snapshot();
        // Associated function on purpose: building a RequestUtils here cloned
        // the unique id per message, and the derivation never reads it.
        RequestUtils::message_id_at(device_snapshot.pn.as_ref(), unix_secs)
    }

    /// Sends a custom IQ (Info/Query) stanza to the WhatsApp server.
    ///
    /// This is an advanced function that allows library users to send custom IQ stanzas
    /// for protocol interactions that are not covered by higher-level methods. Common
    /// use cases include live location updates, custom presence management, or other
    /// advanced WhatsApp features.
    ///
    /// # Advanced Use Case
    ///
    /// This function bypasses some of the higher-level abstractions and safety checks
    /// provided by other client methods. Users should be familiar with the WhatsApp
    /// protocol and IQ stanza format before using this function.
    ///
    /// # Arguments
    ///
    /// * `query` - The IQ query to send, containing the stanza type, namespace, content, and optional timeout
    ///
    /// # Returns
    ///
    /// * `Ok(Arc<OwnedNodeRef>)` - The response node from the server (zero-copy, borrowed from decode buffer)
    /// * `Err(IqError)` - Various error conditions including timeout, connection issues, or server errors
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use wacore::request::{InfoQuery, InfoQueryType};
    /// use wacore_binary::builder::NodeBuilder;
    /// use wacore_binary::NodeContent;
    /// use wacore_binary::{Jid, Server};
    ///
    /// // This is a simplified example - real usage requires proper setup
    /// # async fn example(client: &whatsapp_rust::Client) -> Result<(), Box<dyn std::error::Error>> {
    /// let query_node = NodeBuilder::new("presence")
    ///     .attr("type", "available")
    ///     .build();
    ///
    /// let server_jid = Jid::new("", Server::Pn);
    ///
    /// let query = InfoQuery {
    ///     query_type: InfoQueryType::Set,
    ///     namespace: "presence",
    ///     to: server_jid,
    ///     target: None,
    ///     content: Some(NodeContent::Nodes(vec![query_node])),
    ///     id: None,
    ///     timeout: None,
    /// };
    ///
    /// let response = client.send_iq(query).await?;
    /// // Access the node via response.get()
    /// # Ok(())
    /// # }
    /// ```
    pub async fn send_iq(
        &self,
        query: InfoQuery<'_>,
    ) -> Result<Arc<wacore_binary::OwnedNodeRef>, IqError> {
        self.send_iq_inner(query, IqResponsePolicy::Raw, &[]).await
    }

    pub(crate) async fn send_iq_in_scope(
        &self,
        query: InfoQuery<'_>,
        guard: &crate::client::BoundConnection<'_>,
    ) -> Result<Arc<wacore_binary::OwnedNodeRef>, IqError> {
        self.send_iq_in_scope_tracked(query, guard, &std::sync::atomic::AtomicBool::new(false))
            .await
    }

    pub(crate) async fn send_iq_in_scope_tracked(
        &self,
        query: InfoQuery<'_>,
        guard: &crate::client::BoundConnection<'_>,
        attempted: &std::sync::atomic::AtomicBool,
    ) -> Result<Arc<wacore_binary::OwnedNodeRef>, IqError> {
        self.send_iq_in_scope_policy(
            query,
            guard,
            attempted,
            ScopedIqOptions {
                attributes: &[],
                policy: IqResponsePolicy::Raw,
                accepted: None,
                on_sent: None,
            },
        )
        .await
    }

    async fn send_iq_in_scope_policy(
        &self,
        query: InfoQuery<'_>,
        guard: &crate::client::BoundConnection<'_>,
        attempted: &std::sync::atomic::AtomicBool,
        options: ScopedIqOptions<'_>,
    ) -> Result<Arc<wacore_binary::OwnedNodeRef>, IqError> {
        let ScopedIqOptions {
            attributes,
            policy,
            accepted,
            on_sent,
        } = options;
        if !std::ptr::eq(self, guard.client) {
            return Err(IqError::NotConnected);
        }
        let (timeout, req_id, node) = self.prepare_iq_node(query, attributes);
        let send = self.send_and_wait_iq(
            req_id,
            timeout,
            Box::pin(async {
                guard
                    .ensure_current()
                    .map_err(|_| ClientError::StaleConnectionGeneration)?;
                let socket = guard
                    .socket
                    .upgrade()
                    .ok_or(ClientError::StaleConnectionGeneration)?;
                // Once enqueue may have begun, cancellation cannot prove the
                // peer did not receive bytes. The generation rejection occurs
                // synchronously before enqueue and is safe to classify as unsent.
                attempted.store(true, Ordering::Release);
                let result = self
                    .send_node_observed_in_scope_accepted(
                        node,
                        None,
                        guard.generation,
                        socket,
                        accepted,
                        Some(guard),
                    )
                    .await;
                if matches!(result, Err(ClientError::StaleConnectionGeneration)) {
                    attempted.store(false, Ordering::Release);
                }
                result
            }),
            on_sent,
            policy,
        );
        let shutdown = wacore::runtime::wait_for_shutdown(&guard.shutdown);
        futures::pin_mut!(send, shutdown);
        futures::select_biased! {
            result = send.fuse() => result,
            _ = shutdown.fuse() => Err(IqError::NotConnected),
        }
    }

    // Typed execution defers only the outcome counter until its parser finishes;
    // tracing, wire observers and the measured exchange remain shared with raw IQs.
    // A rejection can be a normal typed outcome (e.g. a missing picture); only
    // the caller knows whether it warrants a warning or error. Keep its diagnostic
    // at DEBUG here, independently of the subscriber's span filtering.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.iq",
            level = "debug",
            skip_all,
            fields(
                ns = %query.namespace,
                kind = ?query.query_type,
                lid = tracing::field::Empty,
                pn = tracing::field::Empty
            ),
            err(Debug, level = "debug")
        )
    )]
    async fn send_iq_inner(
        &self,
        query: InfoQuery<'_>,
        policy: IqResponsePolicy,
        attributes: IqAttributes,
    ) -> Result<Arc<wacore_binary::OwnedNodeRef>, IqError> {
        #[cfg(feature = "tracing")]
        self.record_identity_on_current_span("wa.iq", module_path!());

        let (iq_timeout, req_id, node) = self.prepare_iq_node(query, attributes);

        self.send_and_wait_iq(
            req_id,
            iq_timeout,
            Box::pin(async { self.send_node(node).await }),
            None,
            policy,
        )
        .await
    }

    fn prepare_iq_node(
        &self,
        mut query: InfoQuery<'_>,
        attributes: IqAttributes,
    ) -> (Duration, String, Node) {
        let timeout = query.timeout.unwrap_or(DEFAULT_IQ_TIMEOUT);
        let req_id = query
            .id
            .take()
            .unwrap_or_else(|| self.generate_request_id());
        let node = with_iq_attributes(
            RequestUtils::build_iq_node_with_id(query, req_id.as_str().into()),
            attributes,
        );
        (timeout, req_id, node)
    }

    /// Sends a fully constructed IQ stanza and waits for its matching response.
    ///
    /// The stanza ID is preserved when supplied and generated otherwise. The
    /// same waiter, cancellation, timeout and response validation path used by
    /// typed IQ specifications handles the request.
    pub async fn send_iq_node(
        &self,
        node: Node,
        timeout: Option<Duration>,
    ) -> Result<Arc<wacore_binary::OwnedNodeRef>, IqError> {
        self.send_iq_node_then(node, timeout, None).await
    }

    /// [`Self::send_iq_node`] with a hook that runs between the send and the
    /// wait. See [`IqOnSent`] for why a caller would want one.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.iq.node", level = "debug", skip_all, fields(lid = tracing::field::Empty, pn = tracing::field::Empty), err(Debug, level = "debug"))
    )]
    pub(crate) async fn send_iq_node_then(
        &self,
        mut node: Node,
        timeout: Option<Duration>,
        on_sent: Option<IqOnSent<'_>>,
    ) -> Result<Arc<wacore_binary::OwnedNodeRef>, IqError> {
        #[cfg(feature = "tracing")]
        self.record_identity_on_current_span("wa.iq.node", module_path!());

        if node.tag.as_ref() != IQ_TAG {
            return Err(IqError::ParseError(Box::new(IqInputError::UnexpectedTag(
                node.tag.to_string(),
            ))));
        }

        let req_id = node
            .attrs
            .get(IQ_ID_ATTR)
            .map(|value| value.as_str().into_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| self.generate_request_id());
        node.attrs.insert(IQ_ID_ATTR, req_id.clone());

        self.send_and_wait_iq(
            req_id,
            timeout.unwrap_or(DEFAULT_IQ_TIMEOUT),
            Box::pin(async { self.send_node(node).await }),
            on_sent,
            IqResponsePolicy::Raw,
        )
        .await
    }

    /// Executes an IQ specification and returns the typed response.
    ///
    /// This is a convenience method that combines building the IQ request,
    /// sending it, and parsing the response into a single operation.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use wacore::iq::groups::{GroupMetadataOutcome, GroupQueryIq};
    ///
    /// let group_info = client.execute(GroupQueryIq::new(&group_jid)).await?;
    /// match group_info {
    ///     GroupMetadataOutcome::Full(metadata) => {
    ///         println!("Group subject: {:?}", metadata.subject);
    ///     }
    ///     GroupMetadataOutcome::NotModified => {
    ///         println!("Group metadata was not modified");
    ///     }
    /// }
    /// ```
    pub async fn execute<S>(&self, spec: S) -> Result<S::Response, IqError>
    where
        S: wacore::iq::spec::IqSpec,
    {
        // Only the three spec calls live in this generic body; the send/wait
        // machinery sits behind the non-generic `execute_prepared` so it isn't
        // re-stamped for every IqSpec instantiation (~55 of them).
        let (req_id, prepared, request, policy, attributes) = self.prepare_execute(&spec)?;
        let result = self
            .execute_prepared(req_id, prepared, policy, attributes)
            .await
            .and_then(|response| Self::parse_execute_response(&spec, &response, &request));
        record_iq_outcome(&result);
        result
    }

    /// [`Client::execute`] bound to a captured connection. Both prepared
    /// branches recheck the scope before enqueue and send on the captured
    /// socket, and the wait ends when the captured shutdown fires.
    /// Callers that waited on other work combine this with their own
    /// liveness check before accepting the parsed result. Kept separate
    /// from [`Client::execute`] so the unscoped path keeps its original
    /// future shape for every spec. Preparation and parsing are shared
    /// synchronous helpers, so neither path nests an async fn the other
    /// lacks.
    pub(crate) async fn execute_in_scope<S>(
        &self,
        spec: S,
        scope: &crate::client::BoundConnection<'_>,
    ) -> Result<S::Response, IqError>
    where
        S: wacore::iq::spec::IqSpec,
    {
        self.execute_in_scope_accepted(spec, scope, None).await
    }

    /// [`Self::execute_in_scope`] with sender acceptance tracked in
    /// `accepted`. The flag is set only after the sender queue accepts
    /// the job, immediately before awaiting its completion. A caller
    /// that must clean up only once the peer may have received the
    /// stanza reads it on every exit, including cancellation while
    /// waiting for the answer. Capacity waits cancelled before
    /// acceptance leave it false.
    pub(crate) async fn execute_in_scope_accepted<S>(
        &self,
        spec: S,
        scope: &crate::client::BoundConnection<'_>,
        accepted: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<S::Response, IqError>
    where
        S: wacore::iq::spec::IqSpec,
    {
        self.execute_in_scope_inner(spec, scope, accepted, None)
            .await
    }

    /// [`Self::execute_in_scope`] with a hook that runs once the
    /// request is on the wire and before the response is awaited, on
    /// both prepared branches. A caller holding a lock across
    /// preparation and submission releases it there instead of
    /// holding it through the round trip; dropping the future before
    /// submission drops the hook and releases with it.
    pub(crate) async fn execute_in_scope_then<S>(
        &self,
        spec: S,
        scope: &crate::client::BoundConnection<'_>,
        on_sent: IqOnSent<'_>,
    ) -> Result<S::Response, IqError>
    where
        S: wacore::iq::spec::IqSpec,
    {
        self.execute_in_scope_inner(spec, scope, None, Some(on_sent))
            .await
    }

    async fn execute_in_scope_inner<S>(
        &self,
        spec: S,
        scope: &crate::client::BoundConnection<'_>,
        accepted: Option<&std::sync::atomic::AtomicBool>,
        on_sent: Option<IqOnSent<'_>>,
    ) -> Result<S::Response, IqError>
    where
        S: wacore::iq::spec::IqSpec,
    {
        if !std::ptr::eq(self, scope.client) {
            return Err(IqError::NotConnected);
        }
        let (req_id, prepared, request, policy, attributes) = self.prepare_execute(&spec)?;
        let result = self
            .execute_prepared_in_scope(
                req_id,
                prepared,
                scope,
                ScopedIqOptions {
                    attributes,
                    policy,
                    accepted,
                    on_sent,
                },
            )
            .await
            .and_then(|response| Self::parse_execute_response(&spec, &response, &request));
        record_iq_outcome(&result);
        result
    }

    fn prepare_execute<S: wacore::iq::spec::IqSpec>(
        &self,
        spec: &S,
    ) -> Result<
        (
            String,
            PreparedIq,
            Option<Node>,
            IqResponsePolicy,
            IqAttributes,
        ),
        IqError,
    > {
        let mut req_id = self.generate_request_id();
        let mut buf = Vec::new();
        let mut prepared = match spec.encode_iq_direct(&req_id, &mut buf) {
            Ok(true) => PreparedIq::Encoded(buf),
            Ok(false) => PreparedIq::Query(Box::new(spec.build_iq())),
            Err(e) => return Err(IqError::EncodeError(e.into())),
        };

        let attributes = spec.additional_iq_attributes();
        let request = if spec.uses_contextual_response() {
            Some(match &mut prepared {
                PreparedIq::Query(iq) => {
                    if let Some(id) = iq.id.take() {
                        req_id = id;
                    }
                    with_iq_attributes(
                        RequestUtils::build_iq_node_with_id((**iq).clone(), req_id.as_str().into()),
                        attributes,
                    )
                }
                PreparedIq::Encoded(bytes) => {
                    let node = wacore_binary::marshal::unmarshal_packed_ref(bytes)
                        .map_err(|e| IqError::EncodeError(e.into()))?;
                    if node.tag.as_ref() != IQ_TAG
                        || node.get_attr(IQ_ID_ATTR).map(|v| v.as_str()).as_deref()
                            != Some(req_id.as_str())
                    {
                        return Err(IqError::EncodeError(IqEncodeError::RequestIdMismatch));
                    }
                    node.to_owned()
                }
            })
        } else {
            None
        };

        let policy = if spec.handles_iq_errors() {
            IqResponsePolicy::ContextualSpec
        } else {
            IqResponsePolicy::LegacySpec
        };
        Ok((req_id, prepared, request, policy, attributes))
    }

    fn parse_execute_response<S: wacore::iq::spec::IqSpec>(
        spec: &S,
        response: &Arc<wacore_binary::OwnedNodeRef>,
        request: &Option<Node>,
    ) -> Result<S::Response, IqError> {
        let parsed = match &request {
            Some(request) => {
                spec.parse_response_with_context(response.get(), &request.as_node_ref())
            }
            None => spec.parse_response(response.get()),
        };
        parsed.map_err(|error| {
            let error: Box<dyn std::error::Error + Send + Sync> = Box::new(error);
            // A spec can report a typed rejection embedded in a result IQ.
            // Attach its original response without changing ordinary parse errors.
            match iq_parser_rejection(error.as_ref()) {
                Some(wacore::request::IqError::ServerError {
                    code,
                    text,
                    error_type,
                    backoff,
                }) => IqError::ServerError {
                    code: *code,
                    text: text.clone(),
                    error_type: error_type.clone(),
                    backoff: *backoff,
                    response: response.clone().into(),
                },
                _ => IqError::ParseError(error),
            }
        })
    }

    /// [`Client::execute`] for a spec whose response is consumed as it is
    /// decoded rather than handed over as a tree; see [`IqStreamSpec`].
    ///
    /// The response is walked on the read loop, inside the frame's decode, so
    /// it never exists as more than the inflate window and one child at a
    /// time. An error response is reported from its decoded tree, as
    /// [`Client::execute`] reports one. A result that arrives while a raw-node
    /// observer is attached is decoded whole for the observer, then replayed
    /// to the spec's [`IqStreamSpec::consume_response`] from the node bytes it
    /// was decoded from, so the spec has one parser whichever way it arrives.
    pub async fn execute_streaming<S>(&self, spec: S) -> Result<S::Response, IqError>
    where
        S: IqStreamSpec + Send + 'static,
        S::Response: Send + 'static,
    {
        self.execute_streaming_scoped(spec, None).await
    }

    /// [`Client::execute_streaming`] optionally bound to a captured
    /// connection. With `Some`, the send rechecks the captured scope
    /// on both prepared branches and sends on the captured socket, so
    /// a caller that waited on other work cannot publish its query on
    /// a replacement connection. The wait also ends when the captured
    /// shutdown fires. Callers combine this with their own liveness
    /// check before accepting a result. With `None` the query is
    /// unscoped, as in [`Client::execute_streaming`].
    #[inline(never)]
    pub(crate) async fn execute_streaming_scoped<S>(
        &self,
        spec: S,
        scope: Option<&crate::client::BoundConnection<'_>>,
    ) -> Result<S::Response, IqError>
    where
        S: IqStreamSpec + Send + 'static,
        S::Response: Send + 'static,
    {
        if scope.is_some_and(|scope| !std::ptr::eq(self, scope.client)) {
            return Err(IqError::NotConnected);
        }
        if spec.uses_contextual_response() || spec.handles_iq_errors() {
            return Err(IqError::EncodeError(
                IqEncodeError::StreamingContextUnsupported,
            ));
        }
        let req_id = self.generate_request_id();
        let mut buf = Vec::new();
        let prepared = match spec.encode_iq_direct(&req_id, &mut buf) {
            Ok(true) => PreparedIq::Encoded(buf),
            Ok(false) => PreparedIq::Query(Box::new(spec.build_iq())),
            Err(e) => return Err(IqError::EncodeError(e.into())),
        };

        let attributes = spec.additional_iq_attributes();
        let (tx, rx) = futures::channel::oneshot::channel::<Result<S::Response, IqError>>();
        let sink: StreamSink = Box::new(move |response| {
            let outcome = match response {
                StreamedResponse::Stream(stream) => consume_streamed(&spec, stream),
                StreamedResponse::Node(node) => {
                    match RequestUtils::parse_iq_response_node(node.get()) {
                        // One parser for both deliveries: the tree was decoded
                        // from exactly these node bytes, so a stream over them
                        // yields what the read loop would have, and the spec's
                        // tree parser is never compiled into this path.
                        Ok(()) => {
                            let bytes = node.backing_bytes();
                            let mut stream = wacore_binary::NodeStream::from_node_bytes(&bytes);
                            match stream.open() {
                                Ok(Some(_)) => consume_streamed(&spec, &mut stream),
                                Ok(None) => {
                                    Err(IqError::ParseError(Box::new(IqInputError::MissingRoot)))
                                }
                                Err(e) => Err(IqError::ParseError(e.into())),
                            }
                        }
                        Err(e) => Err(IqError::from_response(e, node)),
                    }
                }
            };
            // A receiver gone away is a cancelled request; nothing to report.
            let _ = tx.send(outcome);
        });

        let (timeout, send_fn) = self.prepare_stream_send(&req_id, prepared, attributes, scope);

        let send = self.send_and_wait_for(
            req_id,
            timeout,
            send_fn,
            None,
            ResponseWaiter::Stream(sink),
            rx,
        );
        let result = match scope {
            Some(scope) => {
                let shutdown = wacore::runtime::wait_for_shutdown(&scope.shutdown);
                futures::pin_mut!(send, shutdown);
                futures::select_biased! {
                    result = send.fuse() => result,
                    _ = shutdown.fuse() => Err(IqError::NotConnected),
                }
            }
            None => send.await,
        }
        .and_then(|outcome| outcome);
        record_iq_outcome(&result);
        result
    }

    // Share scoped transport admission across all streaming response types.
    #[inline(never)]
    fn prepare_stream_send<'a>(
        &'a self,
        req_id: &str,
        prepared: PreparedIq,
        attributes: IqAttributes,
        scope: Option<&'a crate::client::BoundConnection<'_>>,
    ) -> (Duration, IqSendFuture<'a>) {
        match prepared {
            PreparedIq::Encoded(buf) => (
                DEFAULT_IQ_TIMEOUT,
                Box::pin(async move {
                    match scope {
                        Some(scope) => {
                            scope
                                .ensure_current()
                                .map_err(|_| ClientError::StaleConnectionGeneration)?;
                            let socket = scope
                                .socket
                                .upgrade()
                                .ok_or(ClientError::StaleConnectionGeneration)?;
                            self.send_raw_bytes_in_scope(
                                buf,
                                scope.generation,
                                socket,
                                None,
                                Some(scope),
                            )
                            .await
                        }
                        None => self.send_raw_bytes(buf).await,
                    }
                }),
            ),
            PreparedIq::Query(iq) => {
                let iq = *iq;
                let timeout = iq.timeout.unwrap_or(DEFAULT_IQ_TIMEOUT);
                let node = with_iq_attributes(
                    RequestUtils::build_iq_node_with_id(iq, req_id.into()),
                    attributes,
                );
                (
                    timeout,
                    Box::pin(async move {
                        match scope {
                            Some(scope) => {
                                scope
                                    .ensure_current()
                                    .map_err(|_| ClientError::StaleConnectionGeneration)?;
                                let socket = scope
                                    .socket
                                    .upgrade()
                                    .ok_or(ClientError::StaleConnectionGeneration)?;
                                self.send_node_observed_in_scope_accepted(
                                    node,
                                    None,
                                    scope.generation,
                                    socket,
                                    None,
                                    Some(scope),
                                )
                                .await
                            }
                            None => self.send_node(node).await,
                        }
                    }),
                )
            }
        }
    }

    /// Non-generic tail of [`Client::execute`]: sends the already-prepared IQ
    /// and waits for the response node.
    async fn execute_prepared(
        &self,
        req_id: String,
        prepared: PreparedIq,
        policy: IqResponsePolicy,
        attributes: IqAttributes,
    ) -> Result<Arc<wacore_binary::OwnedNodeRef>, IqError> {
        match prepared {
            // Direct-encode fast path: skip the Node tree for hot IQ specs
            // (e.g. PreKeyUploadSpec). Fixed 75s timeout — specs needing a
            // custom timeout don't opt into this path.
            PreparedIq::Encoded(buf) => {
                self.send_and_wait_iq(
                    req_id,
                    DEFAULT_IQ_TIMEOUT,
                    Box::pin(async { self.send_raw_bytes(buf).await }),
                    None,
                    policy,
                )
                .await
            }
            PreparedIq::Query(iq) => {
                let mut iq = *iq;
                // Reuse the id already generated for the fast-path attempt so
                // the shared send path doesn't mint a second one.
                if iq.id.is_none() {
                    iq.id = Some(req_id);
                }
                self.send_iq_inner(iq, policy, attributes).await
            }
        }
    }

    async fn execute_prepared_in_scope(
        &self,
        req_id: String,
        prepared: PreparedIq,
        scope: &crate::client::BoundConnection<'_>,
        options: ScopedIqOptions<'_>,
    ) -> Result<Arc<wacore_binary::OwnedNodeRef>, IqError> {
        let ScopedIqOptions {
            attributes,
            policy,
            accepted,
            on_sent,
        } = options;
        match prepared {
            PreparedIq::Encoded(buf) => {
                let send = self.send_and_wait_iq(
                    req_id,
                    DEFAULT_IQ_TIMEOUT,
                    Box::pin(async move {
                        scope
                            .ensure_current()
                            .map_err(|_| ClientError::StaleConnectionGeneration)?;
                        let socket = scope
                            .socket
                            .upgrade()
                            .ok_or(ClientError::StaleConnectionGeneration)?;
                        self.send_raw_bytes_in_scope(
                            buf,
                            scope.generation,
                            socket,
                            accepted,
                            Some(scope),
                        )
                        .await
                    }),
                    on_sent,
                    policy,
                );
                let shutdown = wacore::runtime::wait_for_shutdown(&scope.shutdown);
                futures::pin_mut!(send, shutdown);
                futures::select_biased! {
                    result = send.fuse() => result,
                    _ = shutdown.fuse() => Err(IqError::NotConnected),
                }
            }
            PreparedIq::Query(iq) => {
                let mut iq = *iq;
                if iq.id.is_none() {
                    iq.id = Some(req_id);
                }
                self.send_iq_in_scope_policy(
                    iq,
                    scope,
                    &std::sync::atomic::AtomicBool::new(false),
                    ScopedIqOptions {
                        attributes,
                        policy,
                        accepted,
                        on_sent,
                    },
                )
                .await
            }
        }
    }

    /// Centralizes waiter registration and shutdown/timeout handling.
    ///
    /// `send_fn` is type-erased (boxed) rather than a generic `F`: it's only
    /// awaited once, inline, and `execute<S>` would otherwise stamp out a
    /// fresh copy of this whole waiter/timeout body per IqSpec (the send
    /// closure's type is distinct per `S`). One box allocation per IQ — all
    /// control-plane, never the message hot path — collapses ~15 monomorphized
    /// copies into one.
    async fn send_and_wait_iq(
        &self,
        req_id: String,
        timeout: Duration,
        send_fn: IqSendFuture<'_>,
        on_sent: Option<IqOnSent<'_>>,
        policy: IqResponsePolicy,
    ) -> Result<Arc<wacore_binary::OwnedNodeRef>, IqError> {
        let (tx, rx) = futures::channel::oneshot::channel();
        let result = self
            .send_and_wait_for(
                req_id,
                timeout,
                send_fn,
                on_sent,
                ResponseWaiter::Iq(tx),
                rx,
            )
            .await
            .and_then(|response_node| {
                // Contracts see protocol alternatives before generic envelope
                // conversion. Transport termination retains its existing owner.
                if matches!(policy, IqResponsePolicy::ContextualSpec)
                    && !matches!(
                        response_node.get().tag.as_ref(),
                        "stream:error" | "xmlstreamend"
                    )
                {
                    return Ok(response_node);
                }
                match self.request_utils.parse_iq_response(response_node.get()) {
                    Ok(()) => Ok(response_node),
                    Err(e) => Err(IqError::from_response(e, &response_node)),
                }
            });
        if matches!(policy, IqResponsePolicy::Raw) {
            record_iq_outcome(&result);
        }
        result
    }

    /// The registration, send, timeout and cancellation machinery shared by
    /// every IQ, whatever the waiter delivers: `waiter` is registered under
    /// `req_id` before the send, `rx` is what it resolves.
    ///
    /// Only the wait is generic over what arrives; registration and the send
    /// sit in [`Self::register_and_send`] so they are compiled once, not once
    /// per delivered type.
    async fn send_and_wait_for<T>(
        &self,
        req_id: String,
        timeout: Duration,
        send_fn: IqSendFuture<'_>,
        on_sent: Option<IqOnSent<'_>>,
        waiter: ResponseWaiter,
        rx: futures::channel::oneshot::Receiver<T>,
    ) -> Result<T, IqError> {
        let _t = wacore::telemetry::timer(wacore::telemetry::IQ_DURATION);
        // Per-connection: pending IQ requests are bound to the current socket;
        // a reconnect aborts them (sender retries on the new connection).
        // Subscribed before the send so a shutdown during it is not missed.
        let shutdown = wacore::runtime::wait_for_shutdown(&self.connection_shutdown_signal());
        // The deadline covers the send as well as the answer. A write into a
        // socket that stays established but no longer drains (a laptop that
        // resumed from suspend, a network that changed underneath it) never
        // completes and never errors; a deadline that only started after the
        // write left every IQ, the keepalive ping among them, waiting forever,
        // and the keepalive's dead-socket watchdog with it. Dropping the
        // exchange mid-send is safe: the waiter guard deregisters on drop.
        // The timeout owns two states for its input while pinning it. Keep the
        // registration and response wait in one small allocation instead of
        // embedding both copies in every IQ caller's coroutine.
        let exchange = Box::pin(async move {
            let exchange = self
                .register_and_send(req_id, send_fn, on_sent, waiter)
                .await?;
            let response = rx.await.map_err(|_| IqError::InternalChannelClosed)?;
            Ok(exchange.response(response).into_response())
        });

        futures::select! {
            result = rt_timeout(&*self.runtime, timeout, exchange).fuse() => {
                result.unwrap_or(Err(IqError::Timeout))
            }
            _ = shutdown.fuse() => Err(IqError::NotConnected),
        }
    }

    /// Register `waiter`, send the request and return the response-awaiting
    /// exchange whose guard removes the registration when waiting ends.
    async fn register_and_send(
        &self,
        req_id: String,
        send_fn: IqSendFuture<'_>,
        on_sent: Option<IqOnSent<'_>>,
        waiter: ResponseWaiter,
    ) -> Result<AwaitingExchange<ResponseWaiterGuard>, IqError> {
        if !self.driver_running(Ordering::Relaxed) {
            return Err(IqError::NotConnected);
        }

        let cleanup_generation = {
            let mut waiters = self.response_waiters_guard();
            // Explicit IDs are accepted by both InfoQuery and send_iq_node. Never
            // overwrite an older waiter. The per-registration generation also
            // prevents an older guard from removing a later reuse of this ID.
            let Some(cleanup_generation) = waiters.try_insert_guarded(req_id.clone(), waiter)
            else {
                return Err(IqError::DuplicateRequestId(req_id));
            };
            cleanup_generation
        };
        // RAII cleanup covers every exit below — including the waiting future
        // being dropped mid-await (cancellation), which the explicit paths
        // can't catch. So the send-fail / timeout / shutdown arms never remove
        // the waiter by hand; the guard does it on drop.
        let exchange = RegisteredExchange::new(ResponseWaiterGuard::new(
            self.response_waiters.clone(),
            req_id,
            cleanup_generation,
        ))
        .begin_send();

        if !self.driver_running(Ordering::Acquire) {
            return Err(IqError::NotConnected);
        }

        if let Err(e) = send_fn.await {
            return match e {
                ClientError::Socket(s_err) => Err(IqError::Socket(s_err)),
                ClientError::EncryptSend(es_err) => Err(IqError::EncryptSend(es_err)),
                ClientError::NotConnected => Err(IqError::NotConnected),
                // The send future only ever yields the transport/state errors
                // above; any other (incl. future #[non_exhaustive]) variant is
                // surfaced as a client-state failure.
                other => Err(IqError::ClientState(wacore::error::BoxedErrorSource::new(
                    other,
                ))),
            };
        }

        if let Some(on_sent) = on_sent {
            on_sent();
        }

        Ok(exchange.sent())
    }
}

#[cfg(test)]
#[path = "request_context_tests.rs"]
mod context_tests;

fn iq_parser_rejection<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a wacore::request::IqError> {
    // Brent's cycle detection reads each link once and does not cap valid chains.
    let mut checkpoint = error;
    let mut window = 1usize;
    let mut remaining = window;
    let mut cause = error;
    loop {
        if let Some(rejection) = cause.downcast_ref::<wacore::request::IqError>() {
            return Some(rejection);
        }
        cause = cause.source()?;
        if std::ptr::eq(cause, checkpoint) {
            return None;
        }
        remaining -= 1;
        if remaining == 0 {
            checkpoint = cause;
            window = window.saturating_mul(2);
            remaining = window;
        }
    }
}

/// Run `spec` over a stream positioned inside the `<iq type="result">` root
/// and close the stream out: the trailer is what says every inflated byte was
/// the one the peer sent, and a tree decode validates it too.
fn consume_streamed<S: IqStreamSpec>(
    spec: &S,
    stream: &mut wacore_binary::NodeStream<'_>,
) -> Result<S::Response, IqError> {
    let parsed = spec
        .consume_response(stream)
        .map_err(|error| IqError::ParseError(Box::new(error)))?;
    stream
        .finish()
        .map_err(|error| IqError::ParseError(error.into()))?;
    Ok(parsed)
}

/// The IQ outcome counter, recorded once per request at the point its final
/// result is known (a rejection stanza counts as an error, not a delivery).
fn record_iq_outcome<T>(result: &Result<T, IqError>) {
    wacore::telemetry::iq(match result {
        Ok(_) => "ok",
        Err(IqError::Timeout) => "timeout",
        Err(_) => "error",
    });
}

#[cfg(test)]
mod tests {
    use super::{Duration, IQ_ID_ATTR, IQ_TAG, IqError, ResponseWaiterGuard};
    use crate::client::{ResponseWaiter, ResponseWaiterMap};
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    use wacore_binary::builder::NodeBuilder;

    #[test]
    fn iq_parser_rejection_handles_wrapped_and_cyclic_sources() {
        #[derive(Debug, thiserror::Error)]
        #[error("wrapper")]
        struct Wrapped(#[source] Box<dyn std::error::Error + Send + Sync>);

        let mut rejection: Box<dyn std::error::Error + Send + Sync> =
            Box::new(wacore::request::IqError::ServerError {
                code: 403,
                text: String::new(),
                error_type: None,
                backoff: None,
            });
        for _ in 0..48 {
            rejection = Box::new(Wrapped(rejection));
        }
        assert!(matches!(
            super::iq_parser_rejection(rejection.as_ref()),
            Some(wacore::request::IqError::ServerError { code: 403, .. })
        ));

        #[derive(Debug)]
        struct Cyclic(std::cell::Cell<usize>);

        impl std::fmt::Display for Cyclic {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("cyclic source")
            }
        }

        impl std::error::Error for Cyclic {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                let calls = self.0.get();
                assert!(calls < 3, "self-cycle was not detected");
                self.0.set(calls + 1);
                Some(self)
            }
        }

        assert!(super::iq_parser_rejection(&Cyclic(0.into())).is_none());
    }

    #[tokio::test]
    async fn typed_catalog_iq_sends_smax_id_on_the_root() {
        use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
        use wacore::iq::business::{CatalogNonceRequestSpec, CatalogNonceStatus};

        let (client, transport) = create_iq_test_client().await;
        let request = async {
            let result = client.execute(CatalogNonceRequestSpec).await.unwrap();
            assert!(matches!(result, Some(CatalogNonceStatus::Success)));
        };
        let server = async {
            let sent = decode_sent_iq(&transport, 0).await;
            let mut attrs = sent.attrs();
            assert_eq!(attrs.optional_string("smax_id").as_deref(), Some("118"));
            assert_eq!(
                attrs.optional_string("xmlns").as_deref(),
                Some("fb:thrift_iq")
            );
            assert_eq!(
                attrs.optional_string("to").as_deref(),
                Some("s.whatsapp.net")
            );
            let id = attrs.optional_string("id").unwrap();
            let reply = NodeBuilder::new("iq")
                .attr("id", id.as_ref())
                .attr("type", "result")
                .children([NodeBuilder::new("result").attr("status", "Success").build()])
                .build();
            answer_iq(&client, id.as_ref(), &reply).await;
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(request, server)
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn streaming_rejects_contextual_or_error_handling_specs_before_sending() {
        struct GuardedSpec {
            contextual: bool,
            errors: bool,
        }
        impl wacore::iq::spec::IqSpec for GuardedSpec {
            type Response = ();
            type Error = std::convert::Infallible;
            fn build_iq(&self) -> super::InfoQuery<'static> {
                unreachable!("a contextual contract must not build a streaming request")
            }
            fn parse_response(&self, _: &wacore_binary::NodeRef<'_>) -> Result<(), Self::Error> {
                unreachable!("a contextual contract must not reach the legacy parser")
            }
            fn uses_contextual_response(&self) -> bool {
                self.contextual
            }
            fn handles_iq_errors(&self) -> bool {
                self.errors
            }
        }
        impl wacore::iq::spec::IqStreamSpec for GuardedSpec {
            fn consume_response(
                &self,
                _: &mut wacore_binary::NodeStream<'_>,
            ) -> Result<(), Self::Error> {
                unreachable!("a contextual contract must not reach the stream parser")
            }
        }
        let client = crate::test_utils::create_test_client().await;
        for (contextual, errors) in [(true, false), (false, true), (true, true)] {
            let result = client
                .execute_streaming(GuardedSpec { contextual, errors })
                .await;
            assert!(matches!(result, Err(IqError::EncodeError(_))));
            assert!(client.response_waiters_guard().is_empty());
            assert_eq!(client.stream_waiter_count.load(Ordering::Acquire), 0);
        }
    }

    #[test]
    fn generating_a_request_id_allocates_only_its_output() {
        let requests = super::RequestUtils::new("255.255".into());
        assert_eq!(
            crate::test_alloc::min_live((i64::MAX, 1), || requests.generate_request_id()).1,
            1,
        );
    }

    #[tokio::test]
    async fn prepare_iq_node_reuses_the_supplied_request_id_allocation() {
        let client = crate::test_utils::create_test_client().await;
        let mut query = super::InfoQuery::get(
            "ping",
            wacore_binary::Jid::new("", wacore_binary::Server::Pn),
            None,
        );
        let id = String::from("supplied-request-id");
        let original = id.as_ptr();
        query.id = Some(id);
        let (_, request_id, node) = client.prepare_iq_node(query, &[]);
        assert_eq!(request_id.as_ptr(), original);
        let node = node.as_node_ref();
        assert_eq!(
            node.get_attr(IQ_ID_ATTR)
                .map(|value| value.as_str())
                .as_deref(),
            Some(request_id.as_str()),
        );
    }

    #[tokio::test]
    async fn validating_a_successful_iq_response_does_not_allocate() {
        let client = crate::test_utils::create_test_client().await;
        let response = NodeBuilder::new(IQ_TAG).attr("type", "result").build();
        let response = response.as_node_ref();
        assert_eq!(
            crate::test_alloc::min_live((0, 0), || {
                client.request_utils.parse_iq_response(&response)
            }),
            (0, 0)
        );
    }

    #[tokio::test]
    async fn generated_message_id_retains_the_wire_format() {
        let client = crate::test_utils::create_test_client().await;
        let first: crate::MessageId = client.generate_message_id();
        let second = client.generate_message_id();
        assert_eq!(first.as_str().len(), 22);
        assert!(first.as_str().starts_with("3EB0"));
        assert!(
            first
                .as_str()
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
        );
        assert_ne!(first, second);
        let options = crate::SendOptions::default().with_message_id(first.clone());
        assert_eq!(options.message_id.as_ref(), Some(&first));
    }

    #[tokio::test]
    async fn send_iq_node_rejects_non_iq_stanzas() {
        let client = crate::test_utils::create_test_client_with_name("invalid_iq_node").await;
        let error = client
            .send_iq_node(NodeBuilder::new("message").build(), None)
            .await
            .expect_err("a non-IQ stanza must be rejected before transport");
        assert!(matches!(error, IqError::ParseError(_)));
    }

    #[tokio::test]
    async fn send_iq_node_rejects_duplicate_in_flight_id() {
        let client = crate::test_utils::create_test_client_with_name("duplicate_iq_id").await;
        client.set_driver_running_for_test(true, Ordering::Release);
        let request_id = "duplicate-request";
        let (tx, _rx) = futures::channel::oneshot::channel();
        client
            .response_waiters_guard()
            .insert(request_id.to_owned(), ResponseWaiter::Iq(tx));

        let error = client
            .send_iq_node(
                NodeBuilder::new(IQ_TAG)
                    .attr(IQ_ID_ATTR, request_id)
                    .build(),
                None,
            )
            .await
            .expect_err("a duplicate ID must not replace an existing waiter");
        assert!(matches!(error, IqError::DuplicateRequestId(id) if id == request_id));
        assert!(client.response_waiters_guard().contains_key(request_id));

        client.response_waiters_guard().remove(request_id);
        client.set_driver_running_for_test(false, Ordering::Release);
    }

    #[test]
    fn converts_unexpected_response_type() {
        let response = crate::test_utils::node_to_owned_ref(&NodeBuilder::new(IQ_TAG).build());
        let err = IqError::from_response(
            wacore::request::IqError::UnexpectedResponseType {
                got: Some("get".to_string()),
            },
            &response,
        );

        match err {
            IqError::UnexpectedResponseType { got } => assert_eq!(got.as_deref(), Some("get")),
            other => panic!("expected UnexpectedResponseType, got {other:?}"),
        }
    }

    #[test]
    fn unclassified_iq_error_preserves_its_typed_source() {
        let source = wacore::request::IqError::UnexpectedResponseType {
            got: Some("future".to_string()),
        };
        let error = IqError::Unclassified(source);

        assert!(!error.is_transport_unavailable());
        assert!(!error.is_timeout());
        let source = std::error::Error::source(&error).expect("source is retained");
        let source = source
            .downcast_ref::<wacore::request::IqError>()
            .expect("the core error remains downcastable");
        assert!(matches!(
            source,
            wacore::request::IqError::UnexpectedResponseType { got: Some(got) }
                if got == "future"
        ));
    }

    /// A rejection stanza carries more than the four attributes the parser reads: the
    /// `<iq>`'s own attributes, attributes on `<error>` this library does not model, and
    /// `<error>` children. All of it has to reach the caller.
    #[tokio::test]
    async fn a_server_error_keeps_the_stanza_behind_its_summary() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;

        let request = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                client
                    .send_iq_node(
                        NodeBuilder::new(IQ_TAG)
                            .attr("type", "get")
                            .attr("xmlns", "w:test")
                            .build(),
                        None,
                    )
                    .await
            })
        };

        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let request_id = sent
            .attrs()
            .optional_string(IQ_ID_ATTR)
            .expect("the request carries an id")
            .into_owned();
        let delivered = crate::test_utils::answer_iq(
            &client,
            &request_id,
            &NodeBuilder::new(IQ_TAG)
                .attr(IQ_ID_ATTR, request_id.as_str())
                .attr("type", "error")
                .attr("from", "s.whatsapp.net")
                .children([NodeBuilder::new("error")
                    .attr("code", "403")
                    .attr("text", "forbidden")
                    .attr("type", "cancel")
                    .attr("backoff", "30")
                    .attr("reason", "policy")
                    .children([NodeBuilder::new("not-authorized").build()])
                    .build()])
                .build(),
        )
        .await;

        let error = request
            .await
            .expect("the request task should not panic")
            .expect_err("a type=error response must fail the request");
        let IqError::ServerError {
            code,
            text,
            error_type,
            backoff,
            response,
        } = error
        else {
            panic!("expected ServerError, got {error:?}");
        };

        assert_eq!(code, 403);
        assert_eq!(text, "forbidden");
        assert_eq!(error_type.as_deref(), Some("cancel"));
        assert_eq!(backoff, Some(30));
        assert!(
            Arc::ptr_eq(response.as_arc(), &delivered),
            "the rejection must carry the decoded node itself, not a copy of it"
        );
        let summary = format!("{response:?}");
        assert!(summary.starts_with("<iq id=id#"));
        for context in [
            "type=error",
            "code=403",
            "type=cancel",
            "backoff=30",
            "not-authorized",
        ] {
            assert!(summary.contains(context), "missing {context}: {summary}");
        }
        assert!(!summary.contains(&request_id));

        let response = response.get();
        assert_eq!(
            response.attrs().optional_string("from").as_deref(),
            Some("s.whatsapp.net"),
            "an attribute of the <iq> itself must survive"
        );
        let error_node = response
            .get_optional_child("error")
            .expect("the preserved stanza keeps its <error>");
        assert_eq!(
            error_node.attrs().optional_string("reason").as_deref(),
            Some("policy"),
            "an <error> attribute the parser does not model must survive"
        );
        assert!(
            error_node.get_optional_child("not-authorized").is_some(),
            "an <error> child must survive"
        );
    }

    /// The corresponding failure: an `<error>` with neither `type` nor `backoff` still
    /// classifies as it did, and still hands back the stanza it was read from.
    #[tokio::test]
    async fn a_server_error_without_the_optional_attrs_still_classifies() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;

        let request = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                client
                    .send_iq_node(NodeBuilder::new(IQ_TAG).attr("type", "get").build(), None)
                    .await
            })
        };

        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let request_id = sent
            .attrs()
            .optional_string(IQ_ID_ATTR)
            .expect("the request carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &request_id,
            &NodeBuilder::new(IQ_TAG)
                .attr(IQ_ID_ATTR, request_id.as_str())
                .attr("type", "error")
                .children([NodeBuilder::new("error")
                    .attr("code", "404")
                    .attr("text", "item-not-found")
                    .build()])
                .build(),
        )
        .await;

        let error = request
            .await
            .expect("the request task should not panic")
            .expect_err("a type=error response must fail the request");
        let IqError::ServerError {
            code,
            text,
            error_type,
            backoff,
            response,
        } = error
        else {
            panic!("expected ServerError, got {error:?}");
        };

        assert_eq!(code, 404);
        assert_eq!(text, "item-not-found");
        assert_eq!(error_type, None);
        assert_eq!(backoff, None);
        assert_eq!(
            response
                .get()
                .attrs()
                .optional_string(IQ_ID_ATTR)
                .as_deref(),
            Some(request_id.as_str()),
        );
    }

    /// The success path is untouched: the caller gets back the very allocation the receive
    /// path decoded, so preserving the stanza on the error path bought no second parse here.
    #[tokio::test]
    async fn a_successful_iq_returns_the_delivered_allocation() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;

        let request = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                client
                    .send_iq_node(NodeBuilder::new(IQ_TAG).attr("type", "get").build(), None)
                    .await
            })
        };

        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let request_id = sent
            .attrs()
            .optional_string(IQ_ID_ATTR)
            .expect("the request carries an id")
            .into_owned();
        let delivered = crate::test_utils::answer_iq(
            &client,
            &request_id,
            &NodeBuilder::new(IQ_TAG)
                .attr(IQ_ID_ATTR, request_id.as_str())
                .attr("type", "result")
                .build(),
        )
        .await;

        let response = request
            .await
            .expect("the request task should not panic")
            .expect("a type=result response must succeed");
        assert!(
            Arc::ptr_eq(&response, &delivered),
            "the caller must receive the decoded node itself, not a re-parse of it"
        );
    }

    // Cancellation cleanup: dropping a `send_and_wait_iq` future mid-await (e.g.
    // the loser of a `try_join!`) must remove its still-pending waiter, or a
    // leaked entry suppresses routine keepalives until a watchdog probe is due.
    #[test]
    fn waiter_guard_removes_pending_entry_on_drop() {
        let waiters: Arc<Mutex<ResponseWaiterMap>> =
            Arc::new(Mutex::new(ResponseWaiterMap::default()));
        let (tx, _rx) = futures::channel::oneshot::channel();
        let cleanup_generation = waiters
            .lock()
            .unwrap()
            .try_insert_guarded("req-1".to_string(), ResponseWaiter::Iq(tx))
            .expect("unique request ID");
        assert!(waiters.lock().unwrap().contains_key("req-1"));

        {
            let _guard = ResponseWaiterGuard {
                waiters: waiters.clone(),
                req_id: "req-1".to_string(),
                cleanup_generation,
            };
        }
        assert!(
            !waiters.lock().unwrap().contains_key("req-1"),
            "dropping the guard must remove the pending waiter"
        );
    }

    // On the success path the resolver already removed the entry before the
    // guard drops, so the guard's removal must be a harmless no-op.
    #[test]
    fn waiter_guard_drop_is_noop_when_already_resolved() {
        let waiters: Arc<Mutex<ResponseWaiterMap>> =
            Arc::new(Mutex::new(ResponseWaiterMap::default()));
        let (tx, _rx) = futures::channel::oneshot::channel();
        let cleanup_generation = waiters
            .lock()
            .unwrap()
            .try_insert_guarded("req-1".to_string(), ResponseWaiter::Iq(tx))
            .expect("unique request ID");
        // Map empty = resolver already delivered + removed this request's waiter.
        waiters.lock().unwrap().remove("req-1");
        {
            let _guard = ResponseWaiterGuard {
                waiters: waiters.clone(),
                req_id: "req-1".to_string(),
                cleanup_generation,
            };
        }
        assert!(waiters.lock().unwrap().is_empty());
    }

    #[test]
    fn stale_waiter_guard_preserves_a_reused_request_id() {
        let waiters = Arc::new(Mutex::new(ResponseWaiterMap::default()));
        let (old_tx, _old_rx) = futures::channel::oneshot::channel();
        let old_generation = waiters
            .lock()
            .unwrap()
            .try_insert_guarded("reused-id".to_string(), ResponseWaiter::Iq(old_tx))
            .expect("initial request ID");
        let old_guard = ResponseWaiterGuard {
            waiters: waiters.clone(),
            req_id: "reused-id".to_string(),
            cleanup_generation: old_generation,
        };

        // Simulate response delivery removing the old sender, followed by a
        // new explicit-ID request registering before the old future is dropped.
        waiters.lock().unwrap().remove("reused-id");
        let (new_tx, _new_rx) = futures::channel::oneshot::channel();
        waiters
            .lock()
            .unwrap()
            .try_insert_guarded("reused-id".to_string(), ResponseWaiter::Iq(new_tx))
            .expect("reused request ID");

        drop(old_guard);
        assert!(
            waiters.lock().unwrap().contains_key("reused-id"),
            "an old guard must not remove the newer registration"
        );
    }

    #[test]
    fn disconnected_waiter_guard_preserves_a_reused_request_id() {
        let waiters = Arc::new(Mutex::new(ResponseWaiterMap::default()));
        let (old_tx, _old_rx) = futures::channel::oneshot::channel();
        let old_generation = waiters
            .lock()
            .unwrap()
            .try_insert_guarded("reused-id".to_string(), ResponseWaiter::Iq(old_tx))
            .expect("initial request ID");
        let old_guard = ResponseWaiterGuard {
            waiters: waiters.clone(),
            req_id: "reused-id".to_string(),
            cleanup_generation: old_generation,
        };

        // Disconnect drains the old sender but its request future (and guard)
        // may not be polled and dropped until after a reconnect reuses the ID.
        waiters.lock().unwrap().clear();
        let (new_tx, _new_rx) = futures::channel::oneshot::channel();
        waiters
            .lock()
            .unwrap()
            .try_insert_guarded("reused-id".to_string(), ResponseWaiter::Iq(new_tx))
            .expect("reused request ID");

        drop(old_guard);
        assert!(
            waiters.lock().unwrap().contains_key("reused-id"),
            "a pre-disconnect guard must not remove the post-reconnect waiter"
        );
    }
}

#[cfg(all(test, feature = "tracing"))]
pub(crate) mod tracing_tests;
