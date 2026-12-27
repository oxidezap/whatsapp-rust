//! Build-time client plugins and their capability-scoped host.

mod events;
mod iq_reply;

use iq_reply::PluginIqInterceptorAdapter;
pub use iq_reply::{PluginIqInterceptor, PluginIqReply};

pub use events::{
    PluginEventEndpointConfig, PluginEventEndpointStats, PluginEventEnvelope, PluginEventOverflow,
    PluginEventPayloadEncoding, PluginEventPublishError, PluginEventPublishReport,
    PluginEventPublisherStats, PluginEventReceiveError, PluginEventRouteError, PluginEventRouter,
    PluginEventRouterStats, PluginEventSelector, PluginEventSubscribeError,
    PluginEventSubscription, PluginEventTopic, PluginEventTryReceiveError, PluginEvents,
};

use std::any::{Any, TypeId};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use futures::FutureExt;
use portable_atomic::AtomicU64;
use thiserror::Error;
use wacore::iq::spec::IqSpec;
use wacore::runtime::{
    BoxFuture, Runtime, ShutdownNotifier, ShutdownSignal, Spawnable, timeout as runtime_timeout,
    wait_for_shutdown,
};
use wacore::sync_marker::MaybeSendSync;
use wacore::types::events::{EventHandler, EventInterest, EventKind, Subscription};
use wacore_binary::Jid;
use waproto::whatsapp::Message;

use crate::Client;
use crate::client::interceptor::{
    Interception, InterceptionScope, InterceptorHandle, StanzaInterceptor,
};
use crate::client::{
    ClientLifecycle, ConnectionScope, ConnectionScopeState, DecryptedPayloadLease,
    EncDecryptFailedLease, LifecycleError, RawNodeLease, SentFrameLease,
};
use crate::request::IqError;
use crate::send::{SendError, SendResult};
use wacore_binary::node::OwnedNodeRef;

const CAP_CORE_EVENTS: u64 = 1 << 0;
const CAP_TASKS: u64 = 1 << 1;
const CAP_MESSAGING: u64 = 1 << 2;
const CAP_IQ: u64 = 1 << 3;
const CAP_PLUGIN_EVENTS: u64 = 1 << 4;
const CAP_STANZA_INTERCEPTION: u64 = 1 << 5;
const CAP_CLIENT_INFO: u64 = 1 << 6;
const CAP_IQ_REPLY: u64 = 1 << 7;
const DEFAULT_PLUGIN_INSTALL_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_PLUGIN_CALLBACK_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_PLUGIN_TASK_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// A capability a plugin asks the host to expose during installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PluginCapability {
    CoreEvents,
    Tasks,
    Messaging,
    Iq,
    PluginEvents,
    StanzaInterception,
    ClientInfo,
    /// Reply once to a claimed, authenticated inbound IQ request. Requires
    /// `StanzaInterception` to register its handler.
    IqReply,
}

impl PluginCapability {
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::CoreEvents => "events.core.observe",
            Self::Tasks => "tasks.spawn",
            Self::Messaging => "messaging.send",
            Self::Iq => "iq.execute",
            Self::PluginEvents => "events.plugin.publish",
            Self::StanzaInterception => "stanza.intercept",
            Self::ClientInfo => "client.info.read",
            Self::IqReply => "iq.reply",
        }
    }

    const fn bit(self) -> u64 {
        match self {
            Self::CoreEvents => CAP_CORE_EVENTS,
            Self::Tasks => CAP_TASKS,
            Self::Messaging => CAP_MESSAGING,
            Self::Iq => CAP_IQ,
            Self::PluginEvents => CAP_PLUGIN_EVENTS,
            Self::StanzaInterception => CAP_STANZA_INTERCEPTION,
            Self::ClientInfo => CAP_CLIENT_INFO,
            Self::IqReply => CAP_IQ_REPLY,
        }
    }
}

/// Compact set of capabilities requested by one plugin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PluginCapabilities(u64);

impl PluginCapabilities {
    pub const NONE: Self = Self(0);

    pub const fn with(self, capability: PluginCapability) -> Self {
        Self(self.0 | capability.bit())
    }

    pub const fn contains(self, capability: PluginCapability) -> bool {
        self.0 & capability.bit() != 0
    }
}

/// Deadlines applied by the native plugin host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginHostConfig {
    install_timeout: Duration,
    callback_timeout: Duration,
    task_drain_timeout: Duration,
}

impl PluginHostConfig {
    pub const fn new() -> Self {
        Self {
            install_timeout: DEFAULT_PLUGIN_INSTALL_TIMEOUT,
            callback_timeout: DEFAULT_PLUGIN_CALLBACK_TIMEOUT,
            task_drain_timeout: DEFAULT_PLUGIN_TASK_DRAIN_TIMEOUT,
        }
    }

    /// Bound each plugin and upstream lifecycle installation.
    pub const fn with_install_timeout(mut self, timeout: Duration) -> Self {
        self.install_timeout = timeout;
        self
    }

    /// Bound each `on_ready`, `on_closed`, and `shutdown` callback.
    pub const fn with_callback_timeout(mut self, timeout: Duration) -> Self {
        self.callback_timeout = timeout;
        self
    }

    /// Bound each install- or connection-scoped task drain.
    pub const fn with_task_drain_timeout(mut self, timeout: Duration) -> Self {
        self.task_drain_timeout = timeout;
        self
    }

    pub const fn install_timeout(self) -> Duration {
        self.install_timeout
    }

    pub const fn callback_timeout(self) -> Duration {
        self.callback_timeout
    }

    pub const fn task_drain_timeout(self) -> Duration {
        self.task_drain_timeout
    }
}

impl Default for PluginHostConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// Build-time declaration used for validation, ordering, and future foreign adapters.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PluginManifest {
    id: String,
    version: String,
    dependencies: Vec<String>,
    capabilities: PluginCapabilities,
}

impl PluginManifest {
    pub fn new(id: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            version: version.into(),
            dependencies: Vec::new(),
            capabilities: PluginCapabilities::NONE,
        }
    }

    pub fn with_dependency(mut self, plugin_id: impl Into<String>) -> Self {
        self.dependencies.push(plugin_id.into());
        self
    }

    pub const fn with_capability(mut self, capability: PluginCapability) -> Self {
        self.capabilities = self.capabilities.with(capability);
        self
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn dependencies(&self) -> &[String] {
        &self.dependencies
    }

    pub const fn capabilities(&self) -> PluginCapabilities {
        self.capabilities
    }
}

/// Target-correct future returned by native plugin entry points.
pub type PluginFuture<'a, T> = BoxFuture<'a, T>;

/// Erased error returned by client plugins during lifecycle methods.
pub type PluginError = Box<dyn std::error::Error + Send + Sync>;

/// Convenience alias for results returned by client plugins.
pub type PluginResult<T = ()> = Result<T, PluginError>;

/// A trusted native plugin installed exactly once while the client is still inert.
/// Capabilities shape the handles it receives; they are not an in-process sandbox.
/// A plugin value belongs to one client installation, even when registered through an `Arc`.
pub trait ClientPlugin: MaybeSendSync + 'static {
    type Api: MaybeSendSync + 'static;

    fn manifest(&self) -> PluginManifest;

    fn install(&self, context: PluginContext) -> PluginFuture<'_, PluginResult<Arc<Self::Api>>>;

    fn on_ready(&self, _scope: PluginConnectionScope) -> PluginFuture<'_, PluginResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn on_closed(&self, _scope: PluginConnectionScope) -> PluginFuture<'_, PluginResult<()>> {
        Box::pin(async { Ok(()) })
    }

    /// Release plugin-owned state. This may run after `install` began but returned an error.
    fn shutdown(&self) -> PluginFuture<'_, PluginResult<()>> {
        Box::pin(async { Ok(()) })
    }
}

/// A trusted plugin instance identified only by its manifest ID.
///
/// Unlike [`ClientPlugin`], this trait publishes no Rust type-indexed API, so
/// multiple instances of the same adapter type may be registered. It is the
/// intended host seam for runtime-defined or foreign-language plugins.
pub trait UntypedClientPlugin: MaybeSendSync + 'static {
    fn manifest(&self) -> PluginManifest;

    fn install(&self, context: PluginContext) -> PluginFuture<'_, PluginResult<()>>;

    fn on_ready(&self, _scope: PluginConnectionScope) -> PluginFuture<'_, PluginResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn on_closed(&self, _scope: PluginConnectionScope) -> PluginFuture<'_, PluginResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn shutdown(&self) -> PluginFuture<'_, PluginResult<()>> {
        Box::pin(async { Ok(()) })
    }
}

/// Manifest validation or dependency-ordering failure.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PluginPlanError {
    #[error("plugin {plugin_type} panicked while producing its manifest")]
    ManifestPanicked { plugin_type: &'static str },
    #[error("invalid plugin id `{id}`")]
    InvalidId { id: String },
    #[error("plugin `{plugin_id}` has an invalid version `{version}`")]
    InvalidVersion { plugin_id: String, version: String },
    #[error("plugin id `{id}` is registered more than once")]
    DuplicateId { id: String },
    #[error("plugin marker type `{plugin_type}` is registered more than once")]
    DuplicateType { plugin_type: &'static str },
    #[error("plugin `{plugin_id}` lists dependency `{dependency}` more than once")]
    DuplicateDependency {
        plugin_id: String,
        dependency: String,
    },
    #[error("plugin `{plugin_id}` requires missing plugin `{dependency}`")]
    MissingDependency {
        plugin_id: String,
        dependency: String,
    },
    #[error("plugin `{plugin_id}` capability {capability:?} requires {required:?}")]
    MissingCapabilityDependency {
        plugin_id: String,
        capability: PluginCapability,
        required: PluginCapability,
    },
    #[error("plugin dependency cycle involves: {plugins:?}")]
    DependencyCycle { plugins: Vec<String> },
}

/// Capability use after the client or plugin scope has ended.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PluginResourceError {
    #[error("the client is no longer available")]
    ClientUnavailable,
    #[error("the plugin host has not started yet")]
    NotActive,
    #[error("the plugin scope is shutting down")]
    ShuttingDown,
    #[error("the plugin task capacity is exhausted")]
    TaskCapacityExceeded,
}

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PluginMessagingError {
    #[error("{0}")]
    Resource(#[from] PluginResourceError),
    #[error("{0}")]
    Send(#[from] SendError),
}

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PluginIqError {
    #[error("{0}")]
    Resource(#[from] PluginResourceError),
    #[error("{0}")]
    Iq(#[from] IqError),
}

/// Failure to admit or send one inbound IQ reply.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PluginIqReplyError {
    #[error("{0}")]
    Resource(#[from] PluginResourceError),
    #[error("the IQ reply capability was not requested")]
    CapabilityRequired,
    #[error("the interceptor did not claim this IQ")]
    NotClaimed,
    #[error("this IQ reply grant has already been used")]
    AlreadyUsed,
    #[error("the IQ's connection has retired")]
    ConnectionRetired,
    #[error("IQ error codes must be between 400 and 599")]
    InvalidErrorCode,
    #[error("IQ error text must not be empty")]
    InvalidErrorText,
    #[error("{0}")]
    Send(#[from] crate::client::ClientError),
}

/// Lifecycle state of one installed plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PluginState {
    Installing,
    Active,
    ShuttingDown,
    /// The bounded shutdown attempt completed; health and task counts show incomplete cleanup.
    Stopped,
}

/// Sticky health derived from cumulative host and event-router failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PluginHealth {
    Healthy,
    Degraded,
}

/// On-demand runtime snapshot for one plugin, identified only by its public manifest ID.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PluginStats {
    pub plugin_id: String,
    pub state: PluginState,
    pub health: PluginHealth,
    /// Lifecycle hooks that returned successfully.
    pub callbacks_completed: u64,
    /// Lifecycle hook errors and isolated panics.
    pub callback_failures: u64,
    pub callback_timeouts: u64,
    pub task_drain_timeouts: u64,
    /// Spawned workers that panicked while running or being cancelled.
    pub task_panics: u64,
    /// Core-event handler calls that returned without panicking.
    pub core_events_delivered: u64,
    /// Panics isolated before they could unwind through the client's event dispatcher.
    pub core_event_panics: u64,
    pub resource_teardown_panics: u64,
    pub install_tasks: u64,
    pub connection_tasks: u64,
    pub connection_generations: u64,
    pub core_event_subscriptions: u64,
    pub stanza_interceptors: u64,
    /// Panics isolated before they could unwind through the read loop.
    pub stanza_interception_panics: u64,
    pub events: Option<PluginEventPublisherStats>,
}

/// On-demand aggregate for the native plugin host.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PluginHostStats {
    pub terminal: bool,
    pub health: PluginHealth,
    pub upstream_callback_failures: u64,
    pub upstream_callback_timeouts: u64,
    pub plugins: Vec<PluginStats>,
    pub event_router: Option<PluginEventRouterStats>,
}

/// Resource lifecycle: activation is prepared, then published, and close
/// is terminal from either state. One phase word keeps "closed but never
/// active" and "active then closed" from needing two flags to disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ResourcePhase {
    #[default]
    Inactive,
    Active,
    Closed,
}

impl ResourcePhase {
    fn from_word(word: u8) -> Self {
        match word {
            1 => Self::Active,
            2 => Self::Closed,
            _ => Self::Inactive,
        }
    }

    fn word(self) -> u8 {
        match self {
            Self::Inactive => 0,
            Self::Active => 1,
            Self::Closed => 2,
        }
    }
}

struct PluginResources {
    phase: AtomicU8,
    activation: ShutdownNotifier,
    shutdown: ShutdownNotifier,
    install_tasks: Arc<TaskTracker>,
    connection_tasks: Mutex<ConnectionTaskRegistry>,
    subscriptions: Mutex<Vec<Weak<PluginCoreEventSubscriptionInner>>>,
    interceptors: Mutex<Vec<Weak<PluginInterceptorRegistrationInner>>>,
    teardown_panics: AtomicU64,
}

#[derive(Default)]
struct ConnectionTaskRegistry {
    closed: bool,
    trackers: HashMap<u64, Arc<TaskTracker>>,
}

/// Bit 0 of [`TaskTracker::state`]: the tracker is closed to new leases.
const TRACKER_CLOSED: usize = 1;
/// One live [`TaskLease`]; the count occupies bits 1.. of the same word.
/// Packing the flag next to the count makes "refuse if closed, otherwise
/// increment" a single read-modify-write, which is what guarantees no lease is
/// handed out after `close()` returns.
const ONE_TASK: usize = 2;

struct TaskTracker {
    state: AtomicUsize,
    idle: ShutdownNotifier,
}

impl TaskTracker {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: AtomicUsize::new(0),
            idle: ShutdownNotifier::new(),
        })
    }

    fn closed() -> Arc<Self> {
        let tracker = Self::new();
        tracker.close();
        tracker
    }

    fn register(self: &Arc<Self>) -> Result<TaskLease, PluginResourceError> {
        // Relaxed: no data crosses here, and the exclusion against `close`
        // comes from both being read-modify-writes on one location, which the
        // per-location modification order already totally orders.
        self.state
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |state| {
                if state & TRACKER_CLOSED != 0 {
                    return None;
                }
                state.checked_add(ONE_TASK)
            })
            .map_err(|state| {
                if state & TRACKER_CLOSED != 0 {
                    PluginResourceError::ShuttingDown
                } else {
                    PluginResourceError::TaskCapacityExceeded
                }
            })?;
        Ok(TaskLease {
            tracker: Arc::clone(self),
        })
    }

    fn close(&self) {
        // Without the lock, a concurrent last `TaskLease::drop` can reach the
        // same idle edge and both sides notify. That is sound because
        // `ShutdownNotifier::notify` is sticky and wakes every listener, so the
        // second call changes nothing an observer can see.
        //
        // Acquire: whoever declares idle must have observed the work of every
        // lease that finished before it, which is the happens-before the lock
        // used to provide to the waiter it wakes.
        if self.state.fetch_or(TRACKER_CLOSED, Ordering::Acquire) >> 1 == 0 {
            self.idle.notify();
        }
    }

    fn completion_signal(&self) -> ShutdownSignal {
        self.idle.subscribe()
    }

    fn active(&self) -> usize {
        self.state.load(Ordering::Acquire) >> 1
    }
}

struct TaskLease {
    tracker: Arc<TaskTracker>,
}

impl Drop for TaskLease {
    fn drop(&mut self) {
        // AcqRel: release publishes this task's work, acquire makes the thread
        // that sees the idle edge observe every other lease's work too.
        let previous = self.tracker.state.fetch_sub(ONE_TASK, Ordering::AcqRel);
        debug_assert!(previous >> 1 > 0, "TaskLease outlived its registration");
        if previous >> 1 == 1 && previous & TRACKER_CLOSED != 0 {
            self.tracker.idle.notify();
        }
    }
}

/// Forwarding leases held on behalf of one subscription's interest.
///
/// A few events are gated: the client produces them only while a consumer asks,
/// so subscribing to one is not enough — the subscription has to hold the lease
/// for as long as its interest names the kind, and give it up as soon as it
/// stops. Adding a gated kind means adding it here; nothing else in the
/// subscription path knows which kinds are gated.
#[derive(Default)]
struct GatedForwarding {
    raw_node: Option<RawNodeLease>,
    decrypted_payload: Option<DecryptedPayloadLease>,
    sent_frame: Option<SentFrameLease>,
    enc_decrypt_failed: Option<EncDecryptFailedLease>,
}

impl GatedForwarding {
    /// Whether `interest` names a gated kind this does not already cover.
    ///
    /// Checked before upgrading the client so an interest change that needs no
    /// lease cannot fail on a client that is going away.
    fn is_short_for(&self, interest: EventInterest) -> bool {
        (interest.wants(EventKind::RawNode) && self.raw_node.is_none())
            || (interest.wants(EventKind::DecryptedPayload) && self.decrypted_payload.is_none())
            || (interest.wants(EventKind::SentFrame) && self.sent_frame.is_none())
            || (interest.wants(EventKind::EncDecryptFailed) && self.enc_decrypt_failed.is_none())
    }

    /// Acquire what `interest` needs and this does not hold yet.
    ///
    /// Kept separate from committing it: the caller may still abandon the
    /// interest change, and dropping the result is then the whole rollback.
    fn acquire_missing(&self, client: &Arc<Client>, interest: EventInterest) -> Self {
        Self {
            raw_node: (interest.wants(EventKind::RawNode) && self.raw_node.is_none())
                .then(|| client.acquire_raw_node_forwarding()),
            decrypted_payload: (interest.wants(EventKind::DecryptedPayload)
                && self.decrypted_payload.is_none())
            .then(|| client.acquire_decrypted_payload_forwarding()),
            sent_frame: (interest.wants(EventKind::SentFrame) && self.sent_frame.is_none())
                .then(|| client.acquire_sent_frame_forwarding()),
            enc_decrypt_failed: (interest.wants(EventKind::EncDecryptFailed)
                && self.enc_decrypt_failed.is_none())
            .then(|| client.acquire_enc_decrypt_failed_forwarding()),
        }
    }

    /// Take over leases from [`Self::acquire_missing`], keeping those held.
    fn commit(&mut self, acquired: Self) {
        self.raw_node = self.raw_node.take().or(acquired.raw_node);
        self.decrypted_payload = self.decrypted_payload.take().or(acquired.decrypted_payload);
        self.sent_frame = self.sent_frame.take().or(acquired.sent_frame);
        self.enc_decrypt_failed = self
            .enc_decrypt_failed
            .take()
            .or(acquired.enc_decrypt_failed);
    }

    /// Give up what `interest` no longer asks for.
    ///
    /// Returned rather than dropped so the caller releases it outside the state
    /// lock, where a consumer's `Drop` cannot deadlock against this one.
    #[must_use]
    fn retire_unwanted(&mut self, interest: EventInterest) -> Self {
        Self {
            raw_node: (!interest.wants(EventKind::RawNode))
                .then(|| self.raw_node.take())
                .flatten(),
            decrypted_payload: (!interest.wants(EventKind::DecryptedPayload))
                .then(|| self.decrypted_payload.take())
                .flatten(),
            sent_frame: (!interest.wants(EventKind::SentFrame))
                .then(|| self.sent_frame.take())
                .flatten(),
            enc_decrypt_failed: (!interest.wants(EventKind::EncDecryptFailed))
                .then(|| self.enc_decrypt_failed.take())
                .flatten(),
        }
    }
}

struct PluginCoreEventSubscriptionState {
    subscription: Option<Subscription>,
    leases: GatedForwarding,
    interest: EventInterest,
}

struct PluginCoreEventSubscriptionInner {
    client: Weak<Client>,
    resources: Weak<PluginResources>,
    plugin_id: Arc<str>,
    state: Mutex<PluginCoreEventSubscriptionState>,
}

impl PluginCoreEventSubscriptionInner {
    fn is_active(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .subscription
            .is_some()
    }

    fn update_interest(&self, interest: EventInterest) -> Result<bool, PluginResourceError> {
        let resources = self
            .resources
            .upgrade()
            .ok_or(PluginResourceError::ShuttingDown)?;
        if resources.is_closed() {
            return Err(PluginResourceError::ShuttingDown);
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let acquired = if state.leases.is_short_for(interest) {
            let client = self
                .client
                .upgrade()
                .ok_or(PluginResourceError::ClientUnavailable)?;
            state.leases.acquire_missing(&client, interest)
        } else {
            GatedForwarding::default()
        };
        let Some(subscription) = state.subscription.as_ref() else {
            return Ok(false);
        };
        if !subscription.update_interest(interest) {
            drop(state);
            drop(acquired);
            self.close();
            return Ok(false);
        }

        state.interest = interest;
        state.leases.commit(acquired);
        let retired = state.leases.retire_unwanted(interest);
        drop(state);
        drop(retired);
        Ok(true)
    }

    fn close(&self) -> bool {
        let resources = self.resources.upgrade();
        let registration = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (state.subscription.take(), std::mem::take(&mut state.leases))
        };
        let active = registration.0.is_some();
        if std::panic::catch_unwind(AssertUnwindSafe(|| drop(registration))).is_err() {
            if let Some(resources) = &resources {
                resources.teardown_panics.fetch_add(1, Ordering::Relaxed);
            }
            log::warn!(
                "Plugin `{}` core-event subscription panicked while closing",
                self.plugin_id
            );
        }
        if let Some(resources) = resources {
            resources.forget_subscription(self);
        }
        active
    }
}

/// Ownership token for one plugin core-event subscription.
///
/// Dropping the token unsubscribes immediately. Host shutdown also invalidates
/// a retained token, so keeping it in a plugin API cannot extend client work.
#[must_use = "dropping the token immediately unregisters the plugin event handler"]
pub struct PluginCoreEventSubscription {
    inner: Arc<PluginCoreEventSubscriptionInner>,
}

impl PluginCoreEventSubscription {
    pub fn interest(&self) -> EventInterest {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .interest
    }

    /// Replace the filter while preserving the handler registration.
    pub fn update_interest(&self, interest: EventInterest) -> Result<bool, PluginResourceError> {
        self.inner.update_interest(interest)
    }

    pub fn is_active(&self) -> bool {
        self.inner.is_active()
    }

    /// Remove the handler now instead of waiting for `Drop`.
    pub fn unsubscribe(&self) -> bool {
        self.inner.close()
    }
}

impl Drop for PluginCoreEventSubscription {
    fn drop(&mut self) {
        self.inner.close();
    }
}

impl PluginResources {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            phase: AtomicU8::new(ResourcePhase::Inactive.word()),
            activation: ShutdownNotifier::new(),
            shutdown: ShutdownNotifier::new(),
            install_tasks: TaskTracker::new(),
            connection_tasks: Mutex::new(ConnectionTaskRegistry::default()),
            subscriptions: Mutex::new(Vec::new()),
            interceptors: Mutex::new(Vec::new()),
            teardown_panics: AtomicU64::new(0),
        })
    }

    #[cfg(test)]
    fn activate(&self) {
        self.prepare_activation();
        self.publish_activation();
    }

    fn phase(&self) -> ResourcePhase {
        ResourcePhase::from_word(self.phase.load(Ordering::Acquire))
    }

    fn is_closed(&self) -> bool {
        self.phase() == ResourcePhase::Closed
    }

    fn prepare_activation(&self) {
        // Only the inactive-to-active edge moves; a close that already
        // landed stays terminal instead of being overwritten.
        let _ = self.phase.compare_exchange(
            ResourcePhase::Inactive.word(),
            ResourcePhase::Active.word(),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    fn publish_activation(&self) {
        if self.phase() == ResourcePhase::Active {
            self.activation.notify();
        }
    }

    fn ensure_active(&self) -> Result<(), PluginResourceError> {
        match self.phase() {
            ResourcePhase::Closed => Err(PluginResourceError::ShuttingDown),
            ResourcePhase::Inactive => Err(PluginResourceError::NotActive),
            ResourcePhase::Active => Ok(()),
        }
    }

    fn retain_subscription(
        &self,
        client: Weak<Client>,
        resources: Weak<PluginResources>,
        plugin_id: Arc<str>,
        interest: EventInterest,
        subscription: Subscription,
        leases: GatedForwarding,
    ) -> Result<PluginCoreEventSubscription, PluginResourceError> {
        let registration = Arc::new(PluginCoreEventSubscriptionInner {
            client,
            resources,
            plugin_id,
            state: Mutex::new(PluginCoreEventSubscriptionState {
                subscription: Some(subscription),
                leases,
                interest,
            }),
        });
        self.retain_weakly(&self.subscriptions, registration)
            .map(|inner| PluginCoreEventSubscription { inner })
    }

    /// Index a registration weakly, refusing once this plugin is closing.
    ///
    /// Weakly, so terminal shutdown can invalidate a token a plugin API
    /// retained without keeping alive one the plugin already released. Dead and
    /// closed entries are swept here, which is the only place the index grows.
    fn retain_weakly<T: WeaklyIndexed>(
        &self,
        index: &Mutex<Vec<Weak<T>>>,
        registration: Arc<T>,
    ) -> Result<Arc<T>, PluginResourceError> {
        let rejected = {
            let mut index = index
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.is_closed() {
                true
            } else {
                index.retain(|entry| entry.upgrade().is_some_and(|entry| entry.is_active()));
                index.push(Arc::downgrade(&registration));
                false
            }
        };
        if rejected {
            registration.close();
            Err(PluginResourceError::ShuttingDown)
        } else {
            Ok(registration)
        }
    }

    fn retain_interceptor(
        &self,
        resources: Weak<PluginResources>,
        plugin_id: Arc<str>,
        handle: InterceptorHandle,
    ) -> Result<PluginInterceptorRegistration, PluginResourceError> {
        let registration = Arc::new(PluginInterceptorRegistrationInner {
            resources,
            plugin_id,
            handle: Mutex::new(Some(handle)),
        });
        self.retain_weakly(&self.interceptors, registration)
            .map(|inner| PluginInterceptorRegistration { inner })
    }

    fn forget_interceptor(&self, registration: &PluginInterceptorRegistrationInner) {
        forget_weakly(&self.interceptors, registration);
    }

    fn forget_subscription(&self, subscription: &PluginCoreEventSubscriptionInner) {
        forget_weakly(&self.subscriptions, subscription);
    }

    fn connection_task_tracker(&self, generation: u64) -> (Arc<TaskTracker>, bool) {
        let mut registry = self
            .connection_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if registry.closed {
            return (TaskTracker::closed(), false);
        }
        match registry.trackers.entry(generation) {
            std::collections::hash_map::Entry::Occupied(entry) => (Arc::clone(entry.get()), false),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let tracker = TaskTracker::new();
                entry.insert(Arc::clone(&tracker));
                (tracker, true)
            }
        }
    }

    fn retire_connection_tasks_on_cancel(
        self: &Arc<Self>,
        runtime: &Arc<dyn Runtime>,
        generation: u64,
        tracker: Arc<TaskTracker>,
        cancellation: ShutdownSignal,
    ) {
        // Lifecycle queue pressure may discard on_closed, so retirement follows cancellation.
        let resources = Arc::downgrade(self);
        runtime
            .spawn(Box::pin(async move {
                wait_for_shutdown(&cancellation).await;
                tracker.close();
                wait_for_shutdown(&tracker.completion_signal()).await;
                if let Some(resources) = resources.upgrade() {
                    resources.forget_connection_tasks(generation, &tracker);
                }
            }))
            .detach();
    }

    fn close_connection_tasks(&self, generation: u64) -> Arc<TaskTracker> {
        let tracker = self
            .connection_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .trackers
            .get(&generation)
            .cloned()
            .unwrap_or_else(TaskTracker::closed);
        tracker.close();
        tracker
    }

    fn forget_connection_tasks(&self, generation: u64, tracker: &Arc<TaskTracker>) {
        let mut registry = self
            .connection_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if registry
            .trackers
            .get(&generation)
            .is_some_and(|current| Arc::ptr_eq(current, tracker))
        {
            registry.trackers.remove(&generation);
        }
    }

    fn task_completion_signals(&self) -> Vec<ShutdownSignal> {
        let mut signals = vec![self.install_tasks.completion_signal()];
        signals.extend(
            self.connection_tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .trackers
                .values()
                .map(|tracker| tracker.completion_signal()),
        );
        signals
    }

    fn close(&self) {
        if ResourcePhase::from_word(
            self.phase
                .swap(ResourcePhase::Closed.word(), Ordering::AcqRel),
        ) == ResourcePhase::Closed
        {
            return;
        }
        self.install_tasks.close();
        let connection_trackers = {
            let mut registry = self
                .connection_tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            registry.closed = true;
            registry.trackers.values().cloned().collect::<Vec<_>>()
        };
        for tracker in connection_trackers {
            tracker.close();
        }
        self.shutdown.notify();
        close_weakly(&self.subscriptions);
        close_weakly(&self.interceptors);
    }
}

/// A registration the host holds weakly and can invalidate on shutdown.
///
/// Core-event subscriptions and stanza interceptors are the same object with
/// different contents: an owned token the plugin drops, indexed weakly so the
/// host can close it first. One implementation of the indexing keeps the two
/// from drifting.
trait WeaklyIndexed {
    /// Whether this registration is still installed.
    fn is_active(&self) -> bool;
    /// Remove it, returning whether it was installed. Must not unwind.
    fn close(&self) -> bool;
}

// Both forward to the inherent method of the same name. Naming the type is not
// redundant: `self.is_active()` inside a trait impl resolves to the inherent
// method only because inherent methods win, and a later refactor that removed
// one would turn the call into infinite recursion instead of a compile error.
impl WeaklyIndexed for PluginCoreEventSubscriptionInner {
    fn is_active(&self) -> bool {
        PluginCoreEventSubscriptionInner::is_active(self)
    }

    fn close(&self) -> bool {
        PluginCoreEventSubscriptionInner::close(self)
    }
}

impl WeaklyIndexed for PluginInterceptorRegistrationInner {
    fn is_active(&self) -> bool {
        PluginInterceptorRegistrationInner::is_active(self)
    }

    fn close(&self) -> bool {
        PluginInterceptorRegistrationInner::close(self)
    }
}

/// Drop `registration` from its index, along with any entry already dead.
fn forget_weakly<T: WeaklyIndexed>(index: &Mutex<Vec<Weak<T>>>, registration: &T) {
    let registration_ptr = std::ptr::from_ref(registration);
    index
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .retain(|candidate| {
            candidate.strong_count() != 0 && !std::ptr::eq(candidate.as_ptr(), registration_ptr)
        });
}

/// Close every live registration in an index and empty it.
fn close_weakly<T: WeaklyIndexed>(index: &Mutex<Vec<Weak<T>>>) {
    let entries = {
        let mut index = index
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *index)
    };
    for entry in entries {
        if let Some(entry) = entry.upgrade() {
            entry.close();
        }
    }
}

fn count_active<T: WeaklyIndexed>(index: &Mutex<Vec<Weak<T>>>) -> usize {
    index
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|entry| entry.is_active())
        .count()
}

fn close_plugin_resources(plugin_id: &str, resources: &PluginResources) {
    if std::panic::catch_unwind(AssertUnwindSafe(|| resources.close())).is_err() {
        resources.teardown_panics.fetch_add(1, Ordering::Relaxed);
        log::warn!("Plugin `{plugin_id}` resource closure panicked");
    }
}

impl PluginResources {
    fn stats(&self) -> PluginResourceStats {
        let (connection_generations, connection_trackers) = {
            let registry = self
                .connection_tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                registry.trackers.len(),
                registry.trackers.values().cloned().collect::<Vec<_>>(),
            )
        };
        let connection_tasks = connection_trackers.iter().fold(0usize, |total, tracker| {
            total.saturating_add(tracker.active())
        });
        PluginResourceStats {
            phase: self.phase(),
            install_tasks: self.install_tasks.active(),
            connection_tasks,
            connection_generations,
            core_event_subscriptions: count_active(&self.subscriptions),
            stanza_interceptors: count_active(&self.interceptors),
            teardown_panics: self.teardown_panics.load(Ordering::Relaxed),
        }
    }
}

#[derive(Default)]
struct PluginResourceStats {
    phase: ResourcePhase,
    install_tasks: usize,
    connection_tasks: usize,
    connection_generations: usize,
    core_event_subscriptions: usize,
    stanza_interceptors: usize,
    teardown_panics: u64,
}

struct PluginDiagnostics {
    resources: Mutex<Weak<PluginResources>>,
    callbacks_completed: AtomicU64,
    callback_failures: AtomicU64,
    callback_timeouts: AtomicU64,
    task_drain_timeouts: AtomicU64,
    task_panics: AtomicU64,
    core_events_delivered: AtomicU64,
    core_event_panics: AtomicU64,
    stanza_interception_panics: AtomicU64,
    shutdown_complete: AtomicBool,
}

impl PluginDiagnostics {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            resources: Mutex::new(Weak::new()),
            callbacks_completed: AtomicU64::new(0),
            callback_failures: AtomicU64::new(0),
            callback_timeouts: AtomicU64::new(0),
            task_drain_timeouts: AtomicU64::new(0),
            task_panics: AtomicU64::new(0),
            core_events_delivered: AtomicU64::new(0),
            core_event_panics: AtomicU64::new(0),
            stanza_interception_panics: AtomicU64::new(0),
            shutdown_complete: AtomicBool::new(false),
        })
    }

    fn attach_resources(&self, resources: &Arc<PluginResources>) {
        *self
            .resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::downgrade(resources);
    }

    fn record_callback(&self, result: &Result<(), PluginCallbackError>) {
        match result {
            Ok(()) => {
                self.callbacks_completed.fetch_add(1, Ordering::Relaxed);
            }
            Err(PluginCallbackError::Timeout { .. }) => {
                self.callback_timeouts.fetch_add(1, Ordering::Relaxed);
            }
            Err(PluginCallbackError::TimeoutCancellationPanic { .. }) => {
                self.callback_timeouts.fetch_add(1, Ordering::Relaxed);
                self.callback_failures.fetch_add(1, Ordering::Relaxed);
            }
            Err(PluginCallbackError::Callback(_)) => {
                self.callback_failures.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn record_task_drain(&self, result: &Result<(), PluginTaskDrainError>) {
        if matches!(result, Err(PluginTaskDrainError::Timeout { .. })) {
            self.task_drain_timeouts.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn mark_stopped(&self) {
        self.shutdown_complete.store(true, Ordering::Release);
    }

    fn snapshot(
        &self,
        plugin_id: &str,
        terminal: bool,
        events: Option<PluginEventPublisherStats>,
    ) -> PluginStats {
        let resources = self
            .resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .upgrade()
            .map(|resources| resources.stats())
            .unwrap_or_default();
        let callbacks_completed = self.callbacks_completed.load(Ordering::Relaxed);
        let callback_failures = self.callback_failures.load(Ordering::Relaxed);
        let callback_timeouts = self.callback_timeouts.load(Ordering::Relaxed);
        let task_drain_timeouts = self.task_drain_timeouts.load(Ordering::Relaxed);
        let task_panics = self.task_panics.load(Ordering::Relaxed);
        let core_events_delivered = self.core_events_delivered.load(Ordering::Relaxed);
        let core_event_panics = self.core_event_panics.load(Ordering::Relaxed);
        let stanza_interception_panics = self.stanza_interception_panics.load(Ordering::Relaxed);
        let state = if self.shutdown_complete.load(Ordering::Acquire) {
            PluginState::Stopped
        } else if resources.phase == ResourcePhase::Closed || terminal {
            PluginState::ShuttingDown
        } else if resources.phase == ResourcePhase::Active {
            PluginState::Active
        } else {
            PluginState::Installing
        };
        let event_degraded = events
            .as_ref()
            .is_some_and(|events| events.publish_failures > 0 || events.dropped > 0);
        let health = if callback_failures > 0
            || callback_timeouts > 0
            || task_drain_timeouts > 0
            || task_panics > 0
            || core_event_panics > 0
            || stanza_interception_panics > 0
            || resources.teardown_panics > 0
            || event_degraded
        {
            PluginHealth::Degraded
        } else {
            PluginHealth::Healthy
        };
        PluginStats {
            plugin_id: plugin_id.to_string(),
            state,
            health,
            callbacks_completed,
            callback_failures,
            callback_timeouts,
            task_drain_timeouts,
            task_panics,
            core_events_delivered,
            core_event_panics,
            resource_teardown_panics: resources.teardown_panics,
            install_tasks: u64::try_from(resources.install_tasks).unwrap_or(u64::MAX),
            connection_tasks: u64::try_from(resources.connection_tasks).unwrap_or(u64::MAX),
            connection_generations: u64::try_from(resources.connection_generations)
                .unwrap_or(u64::MAX),
            core_event_subscriptions: u64::try_from(resources.core_event_subscriptions)
                .unwrap_or(u64::MAX),
            stanza_interceptors: u64::try_from(resources.stanza_interceptors).unwrap_or(u64::MAX),
            stanza_interception_panics,
            events,
        }
    }
}

/// Install-scoped task capability. Work starts after the complete plugin set is published and
/// stops during rollback or shutdown.
#[derive(Clone)]
pub struct PluginTasks {
    runtime: Arc<dyn Runtime>,
    resources: Arc<PluginResources>,
    diagnostics: Arc<PluginDiagnostics>,
    plugin_id: Arc<str>,
}

impl PluginTasks {
    pub fn spawn<F>(&self, future: F) -> Result<(), PluginResourceError>
    where
        F: Future<Output = ()> + Spawnable,
    {
        self.spawn_with_mode(future, PluginTaskShutdown::Abort)
    }

    /// Track work that must observe [`shutdown_signal`](Self::shutdown_signal)
    /// and finish itself after shutdown is signalled.
    pub fn spawn_cooperative<F>(&self, future: F) -> Result<(), PluginResourceError>
    where
        F: Future<Output = ()> + Spawnable,
    {
        self.spawn_with_mode(future, PluginTaskShutdown::Cooperative)
    }

    fn spawn_with_mode<F>(
        &self,
        future: F,
        shutdown: PluginTaskShutdown,
    ) -> Result<(), PluginResourceError>
    where
        F: Future<Output = ()> + Spawnable,
    {
        if self.resources.is_closed() {
            return Err(PluginResourceError::ShuttingDown);
        }
        let lease = self.resources.install_tasks.register()?;
        spawn_after_activation(
            &self.runtime,
            Arc::clone(&self.resources),
            Arc::clone(&self.diagnostics),
            Arc::clone(&self.plugin_id),
            lease,
            future,
            shutdown,
        );
        Ok(())
    }

    pub fn shutdown_signal(&self) -> ShutdownSignal {
        self.resources.shutdown.subscribe()
    }

    /// Sleep through the configured runtime, returning promptly when this plugin shuts down.
    pub async fn sleep(&self, duration: Duration) -> Result<(), PluginResourceError> {
        self.resources.ensure_active()?;
        let shutdown = self.resources.shutdown.subscribe();
        let cancelled = Box::pin(wait_for_shutdown(&shutdown));
        match futures::future::select(cancelled, self.runtime.sleep(duration)).await {
            futures::future::Either::Left(_) => Err(PluginResourceError::ShuttingDown),
            futures::future::Either::Right(_) => self.resources.ensure_active(),
        }
    }
}

/// Selective subscription access to the sealed core event bus.
/// Handlers run inline and must hand slow work to a task capability.
#[derive(Clone)]
pub struct PluginCoreEvents {
    client: Weak<Client>,
    resources: Arc<PluginResources>,
    plugin_id: Arc<str>,
    diagnostics: Arc<PluginDiagnostics>,
}

struct PluginCoreEventHandler {
    plugin_id: Arc<str>,
    inner: Option<Arc<dyn EventHandler>>,
    resources: Weak<PluginResources>,
    diagnostics: Arc<PluginDiagnostics>,
}

impl EventHandler for PluginCoreEventHandler {
    fn handle_event(&self, event: Arc<wacore::types::events::Event>) {
        let Some(resources) = self.resources.upgrade() else {
            return;
        };
        if resources.ensure_active().is_err() {
            return;
        }
        let Some(inner) = &self.inner else {
            return;
        };
        if std::panic::catch_unwind(AssertUnwindSafe(|| inner.handle_event(event))).is_err() {
            self.diagnostics
                .core_event_panics
                .fetch_add(1, Ordering::Relaxed);
            log::warn!("Plugin `{}` core-event handler panicked", self.plugin_id);
        } else {
            self.diagnostics
                .core_events_delivered
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Drop for PluginCoreEventHandler {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take()
            && std::panic::catch_unwind(AssertUnwindSafe(|| drop(inner))).is_err()
        {
            if let Some(resources) = self.resources.upgrade() {
                resources.teardown_panics.fetch_add(1, Ordering::Relaxed);
            }
            log::warn!(
                "Plugin `{}` core-event handler panicked while being dropped",
                self.plugin_id
            );
        }
    }
}

impl PluginCoreEvents {
    pub fn subscribe(
        &self,
        interest: EventInterest,
        handler: Arc<dyn EventHandler>,
    ) -> Result<PluginCoreEventSubscription, PluginResourceError> {
        let client = self
            .client
            .upgrade()
            .ok_or(PluginResourceError::ClientUnavailable)?;
        let leases = GatedForwarding::default().acquire_missing(&client, interest);
        let handler = Arc::new(PluginCoreEventHandler {
            plugin_id: Arc::clone(&self.plugin_id),
            inner: Some(handler),
            resources: Arc::downgrade(&self.resources),
            diagnostics: Arc::clone(&self.diagnostics),
        });
        let subscription = client.subscribe(interest, handler);
        self.resources.retain_subscription(
            self.client.clone(),
            Arc::downgrade(&self.resources),
            Arc::clone(&self.plugin_id),
            interest,
            subscription,
            leases,
        )
    }
}

/// Claiming a stanza before the built-in pipeline sees it.
///
/// Observation is [`PluginCoreEvents`]' job. This is the other half: a plugin
/// that can *act* on a stanza the client does not model, instead of watching it
/// get nacked. See [`crate::client::interceptor`] for what may be claimed and
/// what the server is owed afterwards.
///
/// # What a claim skips
///
/// A claim skips the built-in handler. Claiming a Signal message transfers
/// decryption, session state and receipt handling to the plugin. Direct/group
/// messages and IQ claims receive no generic ACK; other classes follow the rules in
/// [`crate::client::interceptor`]. Claims do not establish server redelivery
/// policy. Match narrowly.
#[derive(Clone)]
pub struct PluginStanzaInterception {
    client: Weak<Client>,
    resources: Arc<PluginResources>,
    plugin_id: Arc<str>,
    diagnostics: Arc<PluginDiagnostics>,
    iq_reply_allowed: bool,
}

impl PluginStanzaInterception {
    /// Register a narrowly matched inbound IQ handler with a one-use reply grant.
    ///
    /// Both `StanzaInterception` and `IqReply` must be declared. Only authenticated
    /// `get`/`set` requests with nonempty `id` and valid `from` are offered here.
    /// Pings, connection-critical stanzas and correlated responses remain owned
    /// by the core. Returning `Handled` authorizes the grant; returning `Pass`
    /// or panicking permanently rejects it. The callback runs inline and must
    /// return promptly. Move the grant into a bounded worker for async work.
    ///
    /// A grant fixes the destination, ID and connection. It can send one result
    /// with extension-defined children, or an error with a code/text pair. It
    /// cannot initiate IQs, alter the envelope, access storage or send receipts.
    /// `xmlns` must be present and the request must contain exactly one child;
    /// pairing namespace `md` and ping payloads are excluded.
    ///
    /// ```no_run
    /// use std::sync::Arc;
    /// use whatsapp_rust::client::interceptor::Interception;
    /// use whatsapp_rust::plugins::{PluginContext, PluginInterceptorRegistration, PluginIqReply};
    /// use wacore_binary::node::OwnedNodeRef;
    ///
    /// // The plugin manifest declares StanzaInterception, IqReply and Tasks.
    /// fn install(context: PluginContext) -> Result<PluginInterceptorRegistration, Box<dyn std::error::Error>> {
    ///     let (sender, receiver) = async_channel::bounded::<PluginIqReply>(8);
    ///     context.tasks().ok_or("Tasks required")?
    ///         .spawn(async move {
    ///             // One worker. Host shutdown aborts it and drops queued grants.
    ///             while let Ok(reply) = receiver.recv().await {
    ///                 if let Err(error) = reply.result(Vec::new()).await {
    ///                     log::debug!("extension reply incomplete: {error}");
    ///                 }
    ///             }
    ///         })?;
    ///     let registration = context.stanza_interception()
    ///         .ok_or("StanzaInterception required")?
    ///         .register_iq(Arc::new(move |node: &OwnedNodeRef, reply: PluginIqReply| {
    ///             if node.get().get_attr("xmlns")
    ///                 .is_some_and(|namespace| namespace.as_str() == "test:extension")
    ///                 && sender.try_send(reply).is_ok()
    ///             {
    ///                 Interception::Handled
    ///             } else {
    ///                 // Full/closed queues decline ownership without blocking.
    ///                 Interception::Pass
    ///             }
    ///         }))?;
    ///     Ok(registration) // Retain this in the plugin's API.
    /// }
    /// ```
    pub fn register_iq(
        &self,
        interceptor: Arc<dyn PluginIqInterceptor>,
    ) -> Result<PluginInterceptorRegistration, PluginIqReplyError> {
        if !self.iq_reply_allowed {
            return Err(PluginIqReplyError::CapabilityRequired);
        }
        Ok(self.register(Arc::new(PluginIqInterceptorAdapter {
            client: self.client.clone(),
            resources: Arc::clone(&self.resources),
            inner: interceptor,
        }))?)
    }

    /// Register `interceptor` for the life of the returned token.
    ///
    /// Dropping the token removes it, and host shutdown invalidates a token a
    /// plugin API retained.
    pub fn register(
        &self,
        interceptor: Arc<dyn StanzaInterceptor>,
    ) -> Result<PluginInterceptorRegistration, PluginResourceError> {
        let client = self
            .client
            .upgrade()
            .ok_or(PluginResourceError::ClientUnavailable)?;
        if self.resources.is_closed() {
            return Err(PluginResourceError::ShuttingDown);
        }
        let handle = client.add_stanza_interceptor(Arc::new(GuardedStanzaInterceptor {
            plugin_id: Arc::clone(&self.plugin_id),
            inner: interceptor,
            diagnostics: Arc::clone(&self.diagnostics),
        }));
        self.resources.retain_interceptor(
            Arc::downgrade(&self.resources),
            Arc::clone(&self.plugin_id),
            handle,
        )
    }
}

/// Wraps a plugin's interceptor so a panic cannot unwind through the read loop.
///
/// The trait asks implementations not to panic, and a directly registered
/// interceptor is trusted to honour that. A plugin is not: one faulty plugin
/// must not take the connection with it. A panicking interceptor passes, which
/// leaves the stanza with the client — the same outcome as not being there.
struct GuardedStanzaInterceptor {
    plugin_id: Arc<str>,
    inner: Arc<dyn StanzaInterceptor>,
    diagnostics: Arc<PluginDiagnostics>,
}

impl StanzaInterceptor for GuardedStanzaInterceptor {
    fn intercept(&self, node: &OwnedNodeRef) -> Interception {
        match std::panic::catch_unwind(AssertUnwindSafe(|| self.inner.intercept(node))) {
            Ok(interception) => interception,
            Err(_) => {
                self.diagnostics
                    .stanza_interception_panics
                    .fetch_add(1, Ordering::Relaxed);
                log::warn!("Plugin `{}` stanza interceptor panicked", self.plugin_id);
                Interception::Pass
            }
        }
    }

    fn intercept_scoped(&self, node: &OwnedNodeRef, scope: &InterceptionScope) -> Interception {
        match std::panic::catch_unwind(AssertUnwindSafe(|| {
            self.inner.intercept_scoped(node, scope)
        })) {
            Ok(interception) => interception,
            Err(_) => {
                self.diagnostics
                    .stanza_interception_panics
                    .fetch_add(1, Ordering::Relaxed);
                log::warn!("Plugin `{}` stanza interceptor panicked", self.plugin_id);
                Interception::Pass
            }
        }
    }
}

struct PluginInterceptorRegistrationInner {
    resources: Weak<PluginResources>,
    plugin_id: Arc<str>,
    handle: Mutex<Option<InterceptorHandle>>,
}

impl PluginInterceptorRegistrationInner {
    fn is_active(&self) -> bool {
        self.handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    fn close(&self) -> bool {
        let resources = self.resources.upgrade();
        let handle = self
            .handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let active = handle.is_some();
        // Dropping the handle drops the plugin's interceptor, whose destructor
        // is the plugin's code. An unwind here during shutdown would leave
        // every later registration open, so it is isolated like the
        // core-event subscription path isolates its own.
        if std::panic::catch_unwind(AssertUnwindSafe(|| drop(handle))).is_err() {
            if let Some(resources) = &resources {
                resources.teardown_panics.fetch_add(1, Ordering::Relaxed);
            }
            log::warn!(
                "Plugin `{}` stanza interceptor panicked while being dropped",
                self.plugin_id
            );
        }
        if let Some(resources) = resources {
            resources.forget_interceptor(self);
        }
        active
    }
}

/// Ownership token for one plugin stanza interceptor.
///
/// Dropping the token unregisters immediately. Host shutdown also invalidates a
/// retained token, so keeping it in a plugin API cannot leave an interceptor
/// deciding for a client that is shutting down.
#[must_use = "dropping the token immediately unregisters the interceptor"]
pub struct PluginInterceptorRegistration {
    inner: Arc<PluginInterceptorRegistrationInner>,
}

impl PluginInterceptorRegistration {
    pub fn is_active(&self) -> bool {
        self.inner.is_active()
    }

    /// Unregister now instead of waiting for `Drop`.
    pub fn unregister(&self) -> bool {
        self.inner.close()
    }
}

impl Drop for PluginInterceptorRegistration {
    fn drop(&mut self) {
        self.inner.close();
    }
}

/// High-level message sending without exposing the raw client or backend.
#[derive(Clone)]
pub struct PluginMessaging {
    client: Weak<Client>,
    resources: Arc<PluginResources>,
}

impl PluginMessaging {
    pub async fn send_message(
        &self,
        to: Jid,
        message: Message,
    ) -> Result<SendResult, PluginMessagingError> {
        self.resources.ensure_active()?;
        let client = self
            .client
            .upgrade()
            .ok_or(PluginResourceError::ClientUnavailable)?;
        Ok(client.send_message(to, message).await?)
    }

    pub async fn send_text(
        &self,
        to: Jid,
        text: String,
    ) -> Result<SendResult, PluginMessagingError> {
        self.resources.ensure_active()?;
        let client = self
            .client
            .upgrade()
            .ok_or(PluginResourceError::ClientUnavailable)?;
        Ok(client.send_text(to, text).await?)
    }
}

/// Typed IQ execution without exposing the raw client or stores.
#[derive(Clone)]
pub struct PluginIq {
    client: Weak<Client>,
    resources: Arc<PluginResources>,
}

impl PluginIq {
    pub async fn execute<S>(&self, spec: S) -> Result<S::Response, PluginIqError>
    where
        S: IqSpec,
    {
        self.resources.ensure_active()?;
        let client = self
            .client
            .upgrade()
            .ok_or(PluginResourceError::ClientUnavailable)?;
        Ok(client.execute(spec).await?)
    }
}

/// Read-only access to the profile and app version used to build `ClientPayload`.
/// Reads the existing device snapshot; no plugin-specific cache is maintained.
#[derive(Clone)]
pub struct PluginClientInfo {
    client: Weak<Client>,
}

impl PluginClientInfo {
    /// Return both values from one coherent device snapshot.
    /// Remains readable during shutdown so tasks can finish buffered work.
    /// Profile changes apply to the next handshake. This is configuration,
    /// not proof that a server has accepted a connection with these values.
    pub fn identity(
        &self,
    ) -> Result<(wacore::client_profile::ClientProfile, (u32, u32, u32)), PluginResourceError> {
        let client = self
            .client
            .upgrade()
            .ok_or(PluginResourceError::ClientUnavailable)?;
        let device = client.persistence_manager.get_device_snapshot();
        Ok((
            device.client_profile.clone(),
            (
                device.app_version_primary,
                device.app_version_secondary,
                device.app_version_tertiary,
            ),
        ))
    }
}

/// Capabilities and already-installed dependencies visible during installation.
pub struct PluginContext {
    client_info: Option<PluginClientInfo>,
    plugin_id: String,
    dependencies: HashMap<TypeId, WeakErasedApi>,
    core_events: Option<PluginCoreEvents>,
    tasks: Option<PluginTasks>,
    messaging: Option<PluginMessaging>,
    iq: Option<PluginIq>,
    plugin_events: Option<PluginEvents>,
    stanza_interception: Option<PluginStanzaInterception>,
}

impl PluginContext {
    pub fn client_info(&self) -> Option<&PluginClientInfo> {
        self.client_info.as_ref()
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    /// Return a declared dependency without making retained contexts own it.
    /// Clone the returned API during installation if it must outlive this call.
    pub fn plugin<P: ClientPlugin>(&self) -> Option<Arc<P::Api>> {
        let api = self.dependencies.get(&TypeId::of::<P>())?.upgrade()?;
        downcast_api::<P::Api>(&api)
    }

    pub fn core_events(&self) -> Option<&PluginCoreEvents> {
        self.core_events.as_ref()
    }

    pub fn tasks(&self) -> Option<&PluginTasks> {
        self.tasks.as_ref()
    }

    pub fn messaging(&self) -> Option<&PluginMessaging> {
        self.messaging.as_ref()
    }

    pub fn iq(&self) -> Option<&PluginIq> {
        self.iq.as_ref()
    }

    pub fn plugin_events(&self) -> Option<&PluginEvents> {
        self.plugin_events.as_ref()
    }

    pub fn stanza_interception(&self) -> Option<&PluginStanzaInterception> {
        self.stanza_interception.as_ref()
    }
}

/// One connection generation plus its optional connection-scoped task capability.
#[derive(Clone)]
pub struct PluginConnectionScope {
    scope: ConnectionScope,
    tasks: Option<PluginConnectionTasks>,
}

impl PluginConnectionScope {
    pub fn generation(&self) -> u64 {
        self.scope.generation()
    }

    pub fn state(&self) -> ConnectionScopeState {
        self.scope.state()
    }

    pub fn is_cancelled(&self) -> bool {
        self.scope.is_cancelled()
    }

    pub fn cancellation_signal(&self) -> ShutdownSignal {
        self.scope.cancellation_signal()
    }

    pub fn tasks(&self) -> Option<&PluginConnectionTasks> {
        self.tasks.as_ref()
    }
}

/// Task capability whose cancellation is signalled synchronously when its generation retires.
#[derive(Clone)]
pub struct PluginConnectionTasks {
    runtime: Arc<dyn Runtime>,
    scope: ConnectionScope,
    tracker: Arc<TaskTracker>,
    diagnostics: Arc<PluginDiagnostics>,
    plugin_id: Arc<str>,
}

impl PluginConnectionTasks {
    pub fn spawn<F>(&self, future: F) -> Result<(), PluginResourceError>
    where
        F: Future<Output = ()> + Spawnable,
    {
        self.spawn_with_mode(future, PluginTaskShutdown::Abort)
    }

    /// Track work that must observe [`cancellation_signal`](Self::cancellation_signal)
    /// and finish itself after this generation is cancelled.
    pub fn spawn_cooperative<F>(&self, future: F) -> Result<(), PluginResourceError>
    where
        F: Future<Output = ()> + Spawnable,
    {
        self.spawn_with_mode(future, PluginTaskShutdown::Cooperative)
    }

    fn spawn_with_mode<F>(
        &self,
        future: F,
        shutdown: PluginTaskShutdown,
    ) -> Result<(), PluginResourceError>
    where
        F: Future<Output = ()> + Spawnable,
    {
        if self.scope.is_cancelled() {
            return Err(PluginResourceError::ShuttingDown);
        }
        let lease = self.tracker.register()?;
        spawn_until_cancelled(
            &self.runtime,
            self.scope.cancellation_signal(),
            Arc::clone(&self.diagnostics),
            Arc::clone(&self.plugin_id),
            lease,
            future,
            shutdown,
        );
        Ok(())
    }

    pub fn cancellation_signal(&self) -> ShutdownSignal {
        self.scope.cancellation_signal()
    }

    /// Sleep through the configured runtime, returning promptly when this generation retires.
    pub async fn sleep(&self, duration: Duration) -> Result<(), PluginResourceError> {
        if self.scope.is_cancelled() {
            return Err(PluginResourceError::ShuttingDown);
        }
        let cancellation = self.scope.cancellation_signal();
        let cancelled = Box::pin(wait_for_shutdown(&cancellation));
        match futures::future::select(cancelled, self.runtime.sleep(duration)).await {
            futures::future::Either::Left(_) => Err(PluginResourceError::ShuttingDown),
            futures::future::Either::Right(_) if self.scope.is_cancelled() => {
                Err(PluginResourceError::ShuttingDown)
            }
            futures::future::Either::Right(_) => Ok(()),
        }
    }
}

struct GuardedPluginTask<F: Future<Output = ()>> {
    future: Option<std::pin::Pin<Box<F>>>,
    diagnostics: Arc<PluginDiagnostics>,
    plugin_id: Arc<str>,
    failure_recorded: bool,
}

impl<F> GuardedPluginTask<F>
where
    F: Future<Output = ()>,
{
    fn new(future: F, diagnostics: Arc<PluginDiagnostics>, plugin_id: Arc<str>) -> Self {
        Self {
            future: Some(Box::pin(future)),
            diagnostics,
            plugin_id,
            failure_recorded: false,
        }
    }

    fn record_panic(&mut self, stage: &str) {
        if !self.failure_recorded {
            self.failure_recorded = true;
            self.diagnostics.task_panics.fetch_add(1, Ordering::Relaxed);
        }
        log::warn!("Plugin `{}` task panicked {stage}", self.plugin_id);
    }

    fn drop_future(&mut self) -> bool {
        let future = self.future.take();
        std::panic::catch_unwind(AssertUnwindSafe(|| drop(future))).is_err()
    }
}

impl<F> Unpin for GuardedPluginTask<F> where F: Future<Output = ()> {}

impl<F> Future for GuardedPluginTask<F>
where
    F: Future<Output = ()>,
{
    type Output = ();

    fn poll(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let this = self.get_mut();
        let Some(future) = this.future.as_mut() else {
            return std::task::Poll::Ready(());
        };
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(context)));
        match result {
            Ok(std::task::Poll::Pending) => std::task::Poll::Pending,
            Ok(std::task::Poll::Ready(())) => {
                if this.drop_future() {
                    this.record_panic("after completion");
                }
                std::task::Poll::Ready(())
            }
            Err(_) => {
                this.record_panic("while running");
                if this.drop_future() {
                    this.record_panic("while cleaning up after failure");
                }
                std::task::Poll::Ready(())
            }
        }
    }
}

impl<F: Future<Output = ()>> Drop for GuardedPluginTask<F> {
    fn drop(&mut self) {
        if self.drop_future() {
            self.record_panic("while being cancelled");
        }
    }
}

#[derive(Clone, Copy)]
enum PluginTaskShutdown {
    Abort,
    Cooperative,
}

fn spawn_until_cancelled<F>(
    runtime: &Arc<dyn Runtime>,
    cancellation: ShutdownSignal,
    diagnostics: Arc<PluginDiagnostics>,
    plugin_id: Arc<str>,
    lease: TaskLease,
    future: F,
    shutdown: PluginTaskShutdown,
) where
    F: Future<Output = ()> + Spawnable,
{
    let work = GuardedPluginTask::new(future, diagnostics, plugin_id);
    runtime
        .spawn(Box::pin(async move {
            let _lease = lease;
            let work = Box::pin(work);
            match shutdown {
                PluginTaskShutdown::Abort => {
                    let cancelled = Box::pin(wait_for_shutdown(&cancellation));
                    let _ = futures::future::select(cancelled, work).await;
                }
                PluginTaskShutdown::Cooperative => work.await,
            }
        }))
        .detach();
}

fn spawn_after_activation<F>(
    runtime: &Arc<dyn Runtime>,
    resources: Arc<PluginResources>,
    diagnostics: Arc<PluginDiagnostics>,
    plugin_id: Arc<str>,
    lease: TaskLease,
    future: F,
    shutdown: PluginTaskShutdown,
) where
    F: Future<Output = ()> + Spawnable,
{
    let activation = resources.activation.subscribe();
    let cancellation = resources.shutdown.subscribe();
    let work = GuardedPluginTask::new(future, diagnostics, plugin_id);
    runtime
        .spawn(Box::pin(async move {
            let _lease = lease;
            let cancelled = Box::pin(wait_for_shutdown(&cancellation));
            let activated = Box::pin(wait_for_shutdown(&activation));
            if matches!(
                futures::future::select(cancelled, activated).await,
                futures::future::Either::Left(_)
            ) {
                return;
            }
            if resources.is_closed() {
                return;
            }
            let work = Box::pin(work);
            match shutdown {
                PluginTaskShutdown::Abort => {
                    let cancelled = Box::pin(wait_for_shutdown(&cancellation));
                    let _ = futures::future::select(cancelled, work).await;
                }
                PluginTaskShutdown::Cooperative => work.await,
            }
        }))
        .detach();
}

trait ErasedApiValue: MaybeSendSync {
    fn as_any(&self) -> &dyn Any;
}

struct TypedApi<T>(Arc<T>);

impl<T: MaybeSendSync + 'static> ErasedApiValue for TypedApi<T> {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

type ErasedApi = Arc<dyn ErasedApiValue>;
type WeakErasedApi = Weak<dyn ErasedApiValue>;

#[derive(Default)]
struct ApiRegistry {
    values: Mutex<HashMap<TypeId, ErasedApi>>,
}

impl ApiRegistry {
    fn insert(&self, marker: TypeId, api: ErasedApi) {
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(marker, api);
    }

    fn snapshot(&self) -> HashMap<TypeId, ErasedApi> {
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn dependency_view(&self, markers: &[TypeId]) -> HashMap<TypeId, WeakErasedApi> {
        let values = self
            .values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        markers
            .iter()
            .filter_map(|marker| values.get(marker).map(|api| (*marker, Arc::downgrade(api))))
            .collect()
    }
}

fn downcast_api<T: MaybeSendSync + 'static>(api: &ErasedApi) -> Option<Arc<T>> {
    api.as_any()
        .downcast_ref::<TypedApi<T>>()
        .map(|typed| typed.0.clone())
}

trait ErasedClientPlugin: MaybeSendSync {
    fn marker_type_id(&self) -> Option<TypeId>;
    fn marker_type_name(&self) -> &'static str;
    fn manifest(&self) -> PluginManifest;
    fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Option<ErasedApi>>>;
    fn on_ready(&self, scope: PluginConnectionScope) -> BoxFuture<'_, PluginResult<()>>;
    fn on_closed(&self, scope: PluginConnectionScope) -> BoxFuture<'_, PluginResult<()>>;
    fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>>;
}

struct PluginAdapter<P>(Arc<P>);

impl<P: ClientPlugin> ErasedClientPlugin for PluginAdapter<P> {
    fn marker_type_id(&self) -> Option<TypeId> {
        Some(TypeId::of::<P>())
    }

    fn marker_type_name(&self) -> &'static str {
        std::any::type_name::<P>()
    }

    fn manifest(&self) -> PluginManifest {
        self.0.manifest()
    }

    fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Option<ErasedApi>>> {
        Box::pin(async move {
            let api = self.0.install(context).await?;
            Ok(Some(Arc::new(TypedApi(api)) as ErasedApi))
        })
    }

    fn on_ready(&self, scope: PluginConnectionScope) -> BoxFuture<'_, PluginResult<()>> {
        self.0.on_ready(scope)
    }

    fn on_closed(&self, scope: PluginConnectionScope) -> BoxFuture<'_, PluginResult<()>> {
        self.0.on_closed(scope)
    }

    fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
        self.0.shutdown()
    }
}

struct UntypedPluginAdapter<P: ?Sized>(Arc<P>);

impl<P: UntypedClientPlugin + ?Sized> ErasedClientPlugin for UntypedPluginAdapter<P> {
    fn marker_type_id(&self) -> Option<TypeId> {
        None
    }

    fn marker_type_name(&self) -> &'static str {
        std::any::type_name::<P>()
    }

    fn manifest(&self) -> PluginManifest {
        self.0.manifest()
    }

    fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Option<ErasedApi>>> {
        Box::pin(async move {
            self.0.install(context).await?;
            Ok(None)
        })
    }

    fn on_ready(&self, scope: PluginConnectionScope) -> BoxFuture<'_, PluginResult<()>> {
        self.0.on_ready(scope)
    }

    fn on_closed(&self, scope: PluginConnectionScope) -> BoxFuture<'_, PluginResult<()>> {
        self.0.on_closed(scope)
    }

    fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
        self.0.shutdown()
    }
}

pub(crate) struct PluginRegistration {
    plugin: Arc<dyn ErasedClientPlugin>,
}

impl PluginRegistration {
    pub(crate) fn new<P: ClientPlugin>(plugin: P) -> Self {
        Self::new_arc(Arc::new(plugin))
    }

    pub(crate) fn new_arc<P: ClientPlugin>(plugin: Arc<P>) -> Self {
        Self {
            plugin: Arc::new(PluginAdapter(plugin)),
        }
    }

    pub(crate) fn new_untyped<P: UntypedClientPlugin>(plugin: P) -> Self {
        Self::new_untyped_arc(Arc::new(plugin))
    }

    pub(crate) fn new_untyped_arc<P: UntypedClientPlugin + ?Sized>(plugin: Arc<P>) -> Self {
        Self {
            plugin: Arc::new(UntypedPluginAdapter(plugin)),
        }
    }
}

struct PlannedPlugin {
    plugin: Arc<dyn ErasedClientPlugin>,
    manifest: PluginManifest,
    dependency_markers: Vec<TypeId>,
}

pub(crate) struct PluginPlan {
    ordered: Vec<PlannedPlugin>,
}

impl PluginPlan {
    pub(crate) fn prepare(
        registrations: Vec<PluginRegistration>,
    ) -> Result<Option<Self>, PluginPlanError> {
        if registrations.is_empty() {
            return Ok(None);
        }

        let mut plugins = Vec::with_capacity(registrations.len());
        let mut ids = HashMap::with_capacity(registrations.len());
        let mut marker_types = HashSet::with_capacity(registrations.len());

        for registration in registrations {
            let plugin = registration.plugin;
            if let Some(marker) = plugin.marker_type_id()
                && !marker_types.insert(marker)
            {
                return Err(PluginPlanError::DuplicateType {
                    plugin_type: plugin.marker_type_name(),
                });
            }
            let manifest = std::panic::catch_unwind(AssertUnwindSafe(|| plugin.manifest()))
                .map_err(|_| PluginPlanError::ManifestPanicked {
                    plugin_type: plugin.marker_type_name(),
                })?;
            validate_manifest(&manifest)?;
            let index = plugins.len();
            if ids.insert(manifest.id.clone(), index).is_some() {
                return Err(PluginPlanError::DuplicateId {
                    id: manifest.id.clone(),
                });
            }
            plugins.push(PlannedPlugin {
                plugin,
                manifest,
                dependency_markers: Vec::new(),
            });
        }

        let mut indegree = vec![0usize; plugins.len()];
        let mut dependents = vec![Vec::new(); plugins.len()];
        let mut dependency_markers = vec![Vec::new(); plugins.len()];
        for (plugin_index, planned) in plugins.iter().enumerate() {
            let mut seen = HashSet::with_capacity(planned.manifest.dependencies.len());
            for dependency in &planned.manifest.dependencies {
                if !seen.insert(dependency) {
                    return Err(PluginPlanError::DuplicateDependency {
                        plugin_id: planned.manifest.id.clone(),
                        dependency: dependency.clone(),
                    });
                }
                let Some(&dependency_index) = ids.get(dependency) else {
                    return Err(PluginPlanError::MissingDependency {
                        plugin_id: planned.manifest.id.clone(),
                        dependency: dependency.clone(),
                    });
                };
                indegree[plugin_index] += 1;
                dependents[dependency_index].push(plugin_index);
                if let Some(marker) = plugins[dependency_index].plugin.marker_type_id() {
                    dependency_markers[plugin_index].push(marker);
                }
            }
        }
        for (planned, markers) in plugins.iter_mut().zip(dependency_markers) {
            planned.dependency_markers = markers;
        }

        let mut ready = indegree
            .iter()
            .enumerate()
            .filter_map(|(index, count)| (*count == 0).then_some(index))
            .collect::<BTreeSet<_>>();
        let mut order = Vec::with_capacity(plugins.len());
        while let Some(index) = ready.pop_first() {
            order.push(index);
            for &dependent in &dependents[index] {
                indegree[dependent] -= 1;
                if indegree[dependent] == 0 {
                    ready.insert(dependent);
                }
            }
        }

        if order.len() != plugins.len() {
            let cycle = indegree
                .iter()
                .enumerate()
                .filter(|(_, count)| **count > 0)
                .map(|(index, _)| plugins[index].manifest.id.clone())
                .collect();
            return Err(PluginPlanError::DependencyCycle { plugins: cycle });
        }

        let mut slots = plugins.into_iter().map(Some).collect::<Vec<_>>();
        let ordered = order
            .into_iter()
            .filter_map(|index| slots[index].take())
            .collect();
        Ok(Some(Self { ordered }))
    }
}

fn validate_manifest(manifest: &PluginManifest) -> Result<(), PluginPlanError> {
    if !valid_plugin_id(&manifest.id) {
        return Err(PluginPlanError::InvalidId {
            id: manifest.id.clone(),
        });
    }
    if manifest.version.is_empty()
        || manifest.version.len() > 64
        || !manifest.version.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(PluginPlanError::InvalidVersion {
            plugin_id: manifest.id.clone(),
            version: manifest.version.clone(),
        });
    }
    if manifest.capabilities.contains(PluginCapability::IqReply)
        && !manifest
            .capabilities
            .contains(PluginCapability::StanzaInterception)
    {
        return Err(PluginPlanError::MissingCapabilityDependency {
            plugin_id: manifest.id.clone(),
            capability: PluginCapability::IqReply,
            required: PluginCapability::StanzaInterception,
        });
    }
    Ok(())
}

fn valid_plugin_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 128 {
        return false;
    }
    let mut previous_separator = true;
    for byte in id.bytes() {
        let separator = matches!(byte, b'.' | b'-' | b'_');
        if separator {
            if previous_separator {
                return false;
            }
        } else if !byte.is_ascii_lowercase() && !byte.is_ascii_digit() {
            return false;
        }
        previous_separator = separator;
    }
    !previous_separator && id.as_bytes()[0].is_ascii_lowercase()
}

struct InstalledPlugin {
    plugin: Arc<dyn ErasedClientPlugin>,
    manifest: PluginManifest,
    resources: Arc<PluginResources>,
    diagnostics: Arc<PluginDiagnostics>,
}

struct PluginInstallRollback {
    runtime: Arc<dyn Runtime>,
    config: PluginHostConfig,
    installed: Vec<InstalledPlugin>,
    current: Option<InstalledPlugin>,
    upstream: Option<Arc<dyn ClientLifecycle>>,
    staged_apis: Option<Arc<ApiRegistry>>,
    armed: bool,
}

impl PluginInstallRollback {
    fn new(runtime: Arc<dyn Runtime>, capacity: usize, config: PluginHostConfig) -> Self {
        Self {
            runtime,
            config,
            installed: Vec::with_capacity(capacity),
            current: None,
            upstream: None,
            staged_apis: None,
            armed: true,
        }
    }

    fn close_resources(&self) {
        if let Some(current) = &self.current {
            close_plugin_resources(&current.manifest.id, &current.resources);
        }
        for plugin in self.installed.iter().rev() {
            close_plugin_resources(&plugin.manifest.id, &plugin.resources);
        }
    }

    fn schedule_rollback(&mut self) -> Option<ShutdownSignal> {
        if !self.armed {
            return None;
        }
        self.close_resources();
        let current = self.current.take();
        let installed = std::mem::take(&mut self.installed);
        let upstream = self.upstream.take();
        let staged_apis = self.staged_apis.take();
        self.armed = false;
        if current.is_none() && installed.is_empty() && upstream.is_none() {
            return None;
        }
        if let Some(upstream) = &upstream
            && std::panic::catch_unwind(AssertUnwindSafe(|| upstream.signal_shutdown())).is_err()
        {
            log::warn!("Upstream lifecycle rollback shutdown signal panicked");
        }

        let completed = ShutdownNotifier::new();
        let completion = completed.subscribe();
        let runtime = self.runtime.clone();
        let cleanup_runtime = runtime.clone();
        let config = self.config;
        runtime
            .spawn(Box::pin(async move {
                let result = AssertUnwindSafe(shutdown_staged_plugins(
                    cleanup_runtime,
                    config,
                    current,
                    installed,
                    upstream,
                    staged_apis,
                ))
                .catch_unwind()
                .await;
                completed.notify();
                if result.is_err() {
                    log::warn!("Plugin installation rollback panicked");
                }
            }))
            .detach();
        Some(completion)
    }

    async fn rollback(&mut self) {
        if let Some(completion) = self.schedule_rollback() {
            wait_for_shutdown(&completion).await;
        }
    }

    fn take_installed(&mut self) -> Vec<InstalledPlugin> {
        std::mem::take(&mut self.installed)
    }

    fn restore_installed(&mut self, installed: Vec<InstalledPlugin>) {
        self.installed = installed;
    }

    fn disarm(&mut self) {
        self.armed = false;
        self.upstream = None;
        self.staged_apis = None;
    }
}

impl Drop for PluginInstallRollback {
    fn drop(&mut self) {
        let _ = self.schedule_rollback();
    }
}

struct PluginContextParts {
    resources: Arc<PluginResources>,
    apis: Arc<ApiRegistry>,
    runtime: Arc<dyn Runtime>,
    connection_generation: Arc<AtomicU64>,
    diagnostics: Arc<PluginDiagnostics>,
}

struct InstalledPlugins {
    plugins: Vec<InstalledPlugin>,
    staged_apis: Mutex<Option<HashMap<TypeId, ErasedApi>>>,
}

pub(crate) struct PluginHost {
    ordered: Vec<PlannedPlugin>,
    manifests: Vec<PluginManifest>,
    diagnostics: Vec<Arc<PluginDiagnostics>>,
    upstream: Option<Arc<dyn ClientLifecycle>>,
    installed: OnceLock<InstalledPlugins>,
    apis: OnceLock<HashMap<TypeId, ErasedApi>>,
    runtime: OnceLock<Arc<dyn Runtime>>,
    event_router: Option<PluginEventRouter>,
    config: PluginHostConfig,
    terminal: AtomicBool,
    terminal_notifier: ShutdownNotifier,
    installing_resources: Mutex<Vec<Weak<PluginResources>>>,
    upstream_callback_failures: AtomicU64,
    upstream_callback_timeouts: AtomicU64,
}

impl PluginHost {
    pub(crate) fn new(
        plan: PluginPlan,
        upstream: Option<Arc<dyn ClientLifecycle>>,
        config: PluginHostConfig,
    ) -> Arc<Self> {
        Self::new_with_config(plan, upstream, config)
    }

    #[cfg(test)]
    fn new_with_callback_timeout(
        plan: PluginPlan,
        upstream: Option<Arc<dyn ClientLifecycle>>,
        callback_timeout: Duration,
    ) -> Arc<Self> {
        Self::new_with_config(
            plan,
            upstream,
            PluginHostConfig::new().with_callback_timeout(callback_timeout),
        )
    }

    fn new_with_config(
        plan: PluginPlan,
        upstream: Option<Arc<dyn ClientLifecycle>>,
        config: PluginHostConfig,
    ) -> Arc<Self> {
        let manifests = plan
            .ordered
            .iter()
            .map(|plugin| plugin.manifest.clone())
            .collect::<Vec<_>>();
        let event_publishers = manifests
            .iter()
            .filter(|manifest| {
                manifest
                    .capabilities
                    .contains(PluginCapability::PluginEvents)
            })
            .map(|manifest| manifest.id.clone())
            .collect::<Vec<_>>();
        let event_router =
            (!event_publishers.is_empty()).then(|| PluginEventRouter::new(event_publishers));
        let diagnostics = (0..manifests.len())
            .map(|_| PluginDiagnostics::new())
            .collect();
        Arc::new(Self {
            ordered: plan.ordered,
            manifests,
            diagnostics,
            upstream,
            installed: OnceLock::new(),
            apis: OnceLock::new(),
            runtime: OnceLock::new(),
            event_router,
            config,
            terminal: AtomicBool::new(false),
            terminal_notifier: ShutdownNotifier::new(),
            installing_resources: Mutex::new(Vec::new()),
            upstream_callback_failures: AtomicU64::new(0),
            upstream_callback_timeouts: AtomicU64::new(0),
        })
    }

    pub(crate) fn plugin<P: ClientPlugin>(&self) -> Option<Arc<P::Api>> {
        downcast_api::<P::Api>(self.apis.get()?.get(&TypeId::of::<P>())?)
    }

    fn is_published(&self) -> bool {
        self.apis.get().is_some()
    }

    fn installed_plugins(&self) -> &[InstalledPlugin] {
        self.installed
            .get()
            .map(|installed| installed.plugins.as_slice())
            .unwrap_or_default()
    }

    pub(crate) fn manifests(&self) -> &[PluginManifest] {
        &self.manifests
    }

    pub(crate) fn stats(&self) -> PluginHostStats {
        let terminal = self.terminal.load(Ordering::Acquire);
        let upstream_callback_failures = self.upstream_callback_failures.load(Ordering::Relaxed);
        let upstream_callback_timeouts = self.upstream_callback_timeouts.load(Ordering::Relaxed);
        let plugins = self
            .manifests
            .iter()
            .zip(&self.diagnostics)
            .map(|(manifest, diagnostics)| {
                let events = self
                    .event_router
                    .as_ref()
                    .and_then(|router| router.publisher_stats(&manifest.id));
                diagnostics.snapshot(&manifest.id, terminal, events)
            })
            .collect::<Vec<_>>();
        let health = if upstream_callback_failures > 0
            || upstream_callback_timeouts > 0
            || plugins
                .iter()
                .any(|plugin| plugin.health == PluginHealth::Degraded)
        {
            PluginHealth::Degraded
        } else {
            PluginHealth::Healthy
        };
        PluginHostStats {
            terminal,
            health,
            upstream_callback_failures,
            upstream_callback_timeouts,
            plugins,
            event_router: self.event_router.as_ref().map(PluginEventRouter::stats),
        }
    }

    pub(crate) fn lifecycle_callback_timeout(&self) -> Duration {
        let callback_count = self.ordered.len() + usize::from(self.upstream.is_some());
        let task_barrier_count = self
            .ordered
            .iter()
            .filter(|plugin| {
                plugin
                    .manifest
                    .capabilities
                    .contains(PluginCapability::Tasks)
            })
            .count();
        self.config
            .callback_timeout()
            .saturating_mul(callback_count as u32)
            .saturating_add(
                self.config
                    .task_drain_timeout()
                    .saturating_mul(task_barrier_count as u32),
            )
            .saturating_add(Duration::from_secs(1))
    }

    fn context(
        &self,
        client: &Weak<Client>,
        planned: &PlannedPlugin,
        parts: PluginContextParts,
    ) -> PluginContext {
        let PluginContextParts {
            resources,
            apis,
            runtime,
            connection_generation,
            diagnostics,
        } = parts;
        let manifest = &planned.manifest;
        let capabilities = manifest.capabilities;
        let plugin_id: Arc<str> = Arc::from(manifest.id.as_str());
        PluginContext {
            client_info: capabilities
                .contains(PluginCapability::ClientInfo)
                .then(|| PluginClientInfo {
                    client: client.clone(),
                }),
            plugin_id: manifest.id.clone(),
            dependencies: apis.dependency_view(&planned.dependency_markers),
            core_events: capabilities
                .contains(PluginCapability::CoreEvents)
                .then(|| PluginCoreEvents {
                    client: client.clone(),
                    resources: Arc::clone(&resources),
                    plugin_id: Arc::clone(&plugin_id),
                    diagnostics: Arc::clone(&diagnostics),
                }),
            tasks: capabilities
                .contains(PluginCapability::Tasks)
                .then(|| PluginTasks {
                    runtime: Arc::clone(&runtime),
                    resources: Arc::clone(&resources),
                    diagnostics: Arc::clone(&diagnostics),
                    plugin_id: Arc::clone(&plugin_id),
                }),
            messaging: capabilities.contains(PluginCapability::Messaging).then(|| {
                PluginMessaging {
                    client: client.clone(),
                    resources: Arc::clone(&resources),
                }
            }),
            iq: capabilities
                .contains(PluginCapability::Iq)
                .then(|| PluginIq {
                    client: client.clone(),
                    resources: Arc::clone(&resources),
                }),
            stanza_interception: capabilities
                .contains(PluginCapability::StanzaInterception)
                .then(|| PluginStanzaInterception {
                    client: client.clone(),
                    resources: Arc::clone(&resources),
                    plugin_id,
                    diagnostics: Arc::clone(&diagnostics),
                    iq_reply_allowed: capabilities.contains(PluginCapability::IqReply),
                }),
            plugin_events: self
                .event_router
                .as_ref()
                .filter(|_| capabilities.contains(PluginCapability::PluginEvents))
                .and_then(|router| {
                    events::publisher(
                        &manifest.id,
                        router.clone(),
                        Arc::clone(&resources),
                        connection_generation,
                    )
                }),
        }
    }

    fn connection_scope(
        &self,
        scope: ConnectionScope,
        plugin: &InstalledPlugin,
        task_tracker: Option<Arc<TaskTracker>>,
    ) -> PluginConnectionScope {
        let tasks = if plugin
            .manifest
            .capabilities
            .contains(PluginCapability::Tasks)
        {
            self.runtime
                .get()
                .cloned()
                .zip(task_tracker)
                .map(|(runtime, tracker)| PluginConnectionTasks {
                    runtime,
                    scope: scope.clone(),
                    tracker,
                    diagnostics: Arc::clone(&plugin.diagnostics),
                    plugin_id: Arc::from(plugin.manifest.id.as_str()),
                })
        } else {
            None
        };
        PluginConnectionScope { scope, tasks }
    }

    async fn wait_for_tasks(
        &self,
        completion_signals: Vec<ShutdownSignal>,
    ) -> Result<(), PluginTaskDrainError> {
        let runtime = self
            .runtime
            .get()
            .ok_or(PluginTaskDrainError::RuntimeUnavailable)?;
        wait_for_plugin_tasks(
            &**runtime,
            self.config.task_drain_timeout(),
            completion_signals,
        )
        .await
    }

    async fn install_all(&self, client: Weak<Client>) -> Result<(), PluginError> {
        let Some(strong_client) = client.upgrade() else {
            return Err("client was dropped during plugin installation".into());
        };
        let runtime = strong_client.runtime.clone();
        let connection_generation = strong_client.connection_generation.clone();
        drop(strong_client);
        self.runtime
            .set(runtime.clone())
            .map_err(|_| -> PluginError { "plugin host was installed more than once".into() })?;

        let installing_resources = &self.installing_resources;
        let _installing_resources = scopeguard::guard((), move |_| {
            installing_resources
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
        });
        let mut rollback =
            PluginInstallRollback::new(runtime.clone(), self.ordered.len(), self.config);
        self.abort_install_if_terminal(&mut rollback).await?;
        if let Some(upstream) = &self.upstream {
            rollback.upstream = Some(upstream.clone());
            if let Err(error) =
                bounded_plugin_install(&*runtime, self.config.install_timeout(), || {
                    upstream.install(client.clone())
                })
                .await
            {
                rollback.rollback().await;
                return Err(error);
            }
            self.abort_install_if_terminal(&mut rollback).await?;
        }

        let staging = Arc::new(ApiRegistry::default());
        rollback.staged_apis = Some(Arc::clone(&staging));
        for (planned, diagnostics) in self.ordered.iter().zip(&self.diagnostics) {
            self.abort_install_if_terminal(&mut rollback).await?;
            let resources = PluginResources::new();
            diagnostics.attach_resources(&resources);
            let context = self.context(
                &client,
                planned,
                PluginContextParts {
                    resources: Arc::clone(&resources),
                    apis: Arc::clone(&staging),
                    runtime: runtime.clone(),
                    connection_generation: connection_generation.clone(),
                    diagnostics: Arc::clone(diagnostics),
                },
            );
            rollback.current = Some(InstalledPlugin {
                plugin: planned.plugin.clone(),
                manifest: planned.manifest.clone(),
                resources: Arc::clone(&resources),
                diagnostics: Arc::clone(diagnostics),
            });
            if !self.track_installing_resources(&resources) {
                rollback.rollback().await;
                return Err("plugin host shut down during installation".into());
            }
            let terminal = self.terminal_notifier.subscribe();
            let cancelled = Box::pin(wait_for_shutdown(&terminal));
            let install = Box::pin(bounded_plugin_install(
                &*runtime,
                self.config.install_timeout(),
                || planned.plugin.install(context),
            ));
            let install_result = match futures::future::select(cancelled, install).await {
                futures::future::Either::Left((_, install)) => {
                    if std::panic::catch_unwind(AssertUnwindSafe(|| drop(install))).is_err() {
                        log::warn!(
                            "Plugin `{}` install future panicked while being cancelled",
                            planned.manifest.id
                        );
                    }
                    rollback.rollback().await;
                    return Err("plugin host shut down during installation".into());
                }
                futures::future::Either::Right((result, _)) => result,
            };
            let api = match install_result {
                Ok(api) => api,
                Err(error) => {
                    rollback.rollback().await;
                    return Err(format!(
                        "plugin `{}` installation failed: {error:#}",
                        planned.manifest.id
                    )
                    .into());
                }
            };
            match (planned.plugin.marker_type_id(), api) {
                (Some(marker), Some(api)) => staging.insert(marker, api),
                (None, None) => {}
                _ => {
                    rollback.rollback().await;
                    return Err(format!(
                        "plugin `{}` returned an API inconsistent with its registration",
                        planned.manifest.id
                    )
                    .into());
                }
            }
            self.abort_install_if_terminal(&mut rollback).await?;
            let Some(installed) = rollback.current.take() else {
                rollback.rollback().await;
                return Err("plugin installation rollback state was lost".into());
            };
            rollback.installed.push(installed);
        }
        self.abort_install_if_terminal(&mut rollback).await?;

        let installed = rollback.take_installed();
        let installed = InstalledPlugins {
            plugins: installed,
            staged_apis: Mutex::new(Some(staging.snapshot())),
        };
        if let Err(installed) = self.installed.set(installed) {
            rollback.restore_installed(installed.plugins);
            return Err("plugins were installed more than once".into());
        }
        rollback.disarm();
        Ok(())
    }

    async fn abort_install_if_terminal(
        &self,
        rollback: &mut PluginInstallRollback,
    ) -> Result<(), PluginError> {
        if !self.terminal.load(Ordering::Acquire) {
            return Ok(());
        }
        rollback.rollback().await;
        Err("plugin host shut down during installation".into())
    }

    fn track_installing_resources(&self, resources: &Arc<PluginResources>) -> bool {
        let mut installing = self
            .installing_resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.terminal.load(Ordering::Acquire) {
            drop(installing);
            if std::panic::catch_unwind(AssertUnwindSafe(|| resources.close())).is_err() {
                resources.teardown_panics.fetch_add(1, Ordering::Relaxed);
                log::warn!("Installing plugin resource closure panicked");
            }
            return false;
        }
        installing.push(Arc::downgrade(resources));
        true
    }

    fn close_installing_resources(&self) {
        let resources = self
            .installing_resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>();
        for resources in resources {
            if std::panic::catch_unwind(AssertUnwindSafe(|| resources.close())).is_err() {
                resources.teardown_panics.fetch_add(1, Ordering::Relaxed);
                log::warn!("Installing plugin resource closure panicked");
            }
        }
    }

    pub(crate) fn commit(&self) -> bool {
        if self.terminal.load(Ordering::Acquire) {
            self.close_installed_resources();
            return false;
        }
        let Some(installed) = self.installed.get() else {
            return false;
        };
        let mut staged = installed
            .staged_apis
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(apis) = staged.take()
            && let Err(apis) = self.apis.set(apis)
        {
            *staged = Some(apis);
            return false;
        }
        if self.apis.get().is_none() {
            return false;
        }
        for plugin in &installed.plugins {
            plugin.resources.prepare_activation();
        }
        for plugin in &installed.plugins {
            plugin.resources.publish_activation();
        }
        true
    }

    fn close_installed_resources(&self) {
        for plugin in self.installed_plugins().iter().rev() {
            close_plugin_resources(&plugin.manifest.id, &plugin.resources);
        }
    }

    async fn run_callback<'a>(
        &'a self,
        make_future: impl FnOnce() -> BoxFuture<'a, Result<(), PluginError>>,
    ) -> Result<(), PluginCallbackError> {
        let runtime = self
            .runtime
            .get()
            .ok_or_else(|| PluginCallbackError::Callback("plugin runtime is unavailable".into()))?;
        bounded_plugin_callback(&**runtime, self.config.callback_timeout(), make_future).await
    }

    fn record_upstream_callback(&self, result: &Result<(), PluginCallbackError>) {
        match result {
            Ok(()) => {}
            Err(PluginCallbackError::Timeout { .. }) => {
                self.upstream_callback_timeouts
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(PluginCallbackError::TimeoutCancellationPanic { .. }) => {
                self.upstream_callback_timeouts
                    .fetch_add(1, Ordering::Relaxed);
                self.upstream_callback_failures
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(PluginCallbackError::Callback(_)) => {
                self.upstream_callback_failures
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

impl ClientLifecycle for PluginHost {
    fn install(&self, client: Weak<Client>) -> BoxFuture<'_, Result<(), LifecycleError>> {
        Box::pin(async move { self.install_all(client).await })
    }

    fn on_ready(&self, scope: ConnectionScope) -> BoxFuture<'_, Result<(), LifecycleError>> {
        Box::pin(async move {
            let mut failures = Vec::new();
            if let Some(upstream) = &self.upstream {
                let result = self.run_callback(|| upstream.on_ready(scope.clone())).await;
                self.record_upstream_callback(&result);
                if let Err(error) = result {
                    failures.push(format!("upstream: {error:#}"));
                }
            }
            for plugin in self.installed_plugins() {
                let task_tracker = plugin
                    .manifest
                    .capabilities
                    .contains(PluginCapability::Tasks)
                    .then(|| {
                        let (tracker, created) =
                            plugin.resources.connection_task_tracker(scope.generation());
                        if created && let Some(runtime) = self.runtime.get() {
                            plugin.resources.retire_connection_tasks_on_cancel(
                                runtime,
                                scope.generation(),
                                Arc::clone(&tracker),
                                scope.cancellation_signal(),
                            );
                        }
                        tracker
                    });
                let plugin_scope = self.connection_scope(scope.clone(), plugin, task_tracker);
                let result = self
                    .run_callback(|| plugin.plugin.on_ready(plugin_scope))
                    .await;
                plugin.diagnostics.record_callback(&result);
                if let Err(error) = result {
                    failures.push(format!("{}: {error:#}", plugin.manifest.id));
                }
            }
            finish_callbacks("ready", failures)
        })
    }

    fn on_closed(&self, scope: ConnectionScope) -> BoxFuture<'_, Result<(), LifecycleError>> {
        Box::pin(async move {
            let mut failures = Vec::new();
            for plugin in self.installed_plugins().iter().rev() {
                let task_tracker = plugin
                    .manifest
                    .capabilities
                    .contains(PluginCapability::Tasks)
                    .then(|| plugin.resources.close_connection_tasks(scope.generation()));
                if let Some(task_tracker) = &task_tracker {
                    let result = self
                        .wait_for_tasks(vec![task_tracker.completion_signal()])
                        .await;
                    plugin.diagnostics.record_task_drain(&result);
                    match result {
                        Ok(()) => plugin
                            .resources
                            .forget_connection_tasks(scope.generation(), task_tracker),
                        Err(error) => {
                            failures.push(format!("{} tasks: {error:#}", plugin.manifest.id));
                        }
                    }
                }
                let plugin_scope = self.connection_scope(scope.clone(), plugin, task_tracker);
                let result = self
                    .run_callback(|| plugin.plugin.on_closed(plugin_scope))
                    .await;
                plugin.diagnostics.record_callback(&result);
                if let Err(error) = result {
                    failures.push(format!("{}: {error:#}", plugin.manifest.id));
                }
            }
            if let Some(upstream) = &self.upstream {
                let result = self.run_callback(|| upstream.on_closed(scope)).await;
                self.record_upstream_callback(&result);
                if let Err(error) = result {
                    failures.push(format!("upstream: {error:#}"));
                }
            }
            finish_callbacks("closed", failures)
        })
    }

    fn signal_shutdown(&self) {
        self.terminal.store(true, Ordering::Release);
        self.close_installing_resources();
        self.terminal_notifier.notify();
        if let Some(router) = &self.event_router {
            router.close();
        }
        self.close_installed_resources();
        if let Some(upstream) = &self.upstream
            && std::panic::catch_unwind(AssertUnwindSafe(|| upstream.signal_shutdown())).is_err()
        {
            self.upstream_callback_failures
                .fetch_add(1, Ordering::Relaxed);
            log::warn!("Upstream lifecycle synchronous shutdown signal panicked");
        }
    }

    fn shutdown(&self) -> BoxFuture<'_, Result<(), LifecycleError>> {
        Box::pin(async move {
            let mut failures = Vec::new();
            self.signal_shutdown();
            for plugin in self.installed_plugins().iter().rev() {
                let task_result = self
                    .wait_for_tasks(plugin.resources.task_completion_signals())
                    .await;
                plugin.diagnostics.record_task_drain(&task_result);
                if let Err(error) = task_result {
                    failures.push(format!("{} tasks: {error:#}", plugin.manifest.id));
                }
                let callback_result = self.run_callback(|| plugin.plugin.shutdown()).await;
                plugin.diagnostics.record_callback(&callback_result);
                plugin.diagnostics.mark_stopped();
                if let Err(error) = callback_result {
                    failures.push(format!("{}: {error:#}", plugin.manifest.id));
                }
            }
            if let Some(upstream) = &self.upstream {
                let result = self.run_callback(|| upstream.shutdown()).await;
                self.record_upstream_callback(&result);
                if let Err(error) = result {
                    failures.push(format!("upstream: {error:#}"));
                }
            }
            finish_callbacks("shutdown", failures)
        })
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        self.signal_shutdown();
    }
}

#[derive(Debug, Error)]
enum PluginCallbackError {
    #[error("callback timed out after {timeout_seconds:.3} seconds")]
    Timeout { timeout_seconds: f64 },
    #[error(
        "callback timed out after {timeout_seconds:.3} seconds and panicked while being cancelled"
    )]
    TimeoutCancellationPanic { timeout_seconds: f64 },
    #[error("{0}")]
    Callback(#[from] PluginError),
}

#[derive(Debug, Error)]
enum PluginTaskDrainError {
    #[error("plugin runtime is unavailable")]
    RuntimeUnavailable,
    #[error("plugin tasks did not stop within {timeout_seconds:.3} seconds")]
    Timeout { timeout_seconds: f64 },
}

async fn shutdown_staged_plugins(
    runtime: Arc<dyn Runtime>,
    config: PluginHostConfig,
    current: Option<InstalledPlugin>,
    mut installed: Vec<InstalledPlugin>,
    upstream: Option<Arc<dyn ClientLifecycle>>,
    staged_apis: Option<Arc<ApiRegistry>>,
) {
    if let Some(plugin) = current {
        let task_result = wait_for_plugin_tasks(
            &*runtime,
            config.task_drain_timeout(),
            plugin.resources.task_completion_signals(),
        )
        .await;
        plugin.diagnostics.record_task_drain(&task_result);
        if let Err(error) = task_result {
            log::warn!(
                "Plugin `{}` failed-install task cleanup failed: {error:#}",
                plugin.manifest.id
            );
        }
        let callback_result = bounded_plugin_callback(&*runtime, config.callback_timeout(), || {
            plugin.plugin.shutdown()
        })
        .await;
        plugin.diagnostics.record_callback(&callback_result);
        plugin.diagnostics.mark_stopped();
        if let Err(error) = callback_result {
            log::warn!(
                "Plugin `{}` failed-install rollback failed: {error:#}",
                plugin.manifest.id
            );
        }
    }
    while let Some(plugin) = installed.pop() {
        let task_result = wait_for_plugin_tasks(
            &*runtime,
            config.task_drain_timeout(),
            plugin.resources.task_completion_signals(),
        )
        .await;
        plugin.diagnostics.record_task_drain(&task_result);
        if let Err(error) = task_result {
            log::warn!(
                "Plugin `{}` rollback task cleanup failed: {error:#}",
                plugin.manifest.id
            );
        }
        let callback_result = bounded_plugin_callback(&*runtime, config.callback_timeout(), || {
            plugin.plugin.shutdown()
        })
        .await;
        plugin.diagnostics.record_callback(&callback_result);
        plugin.diagnostics.mark_stopped();
        if let Err(error) = callback_result {
            log::warn!("Plugin `{}` rollback failed: {error:#}", plugin.manifest.id);
        }
    }
    if let Some(upstream) = upstream
        && let Err(error) =
            bounded_plugin_callback(&*runtime, config.callback_timeout(), || upstream.shutdown())
                .await
    {
        log::warn!("Upstream lifecycle rollback failed: {error:#}");
    }
    if std::panic::catch_unwind(AssertUnwindSafe(|| drop(staged_apis))).is_err() {
        log::warn!("Plugin API panicked while being dropped during rollback");
    }
}

async fn wait_for_plugin_tasks(
    runtime: &dyn Runtime,
    timeout: Duration,
    completion_signals: Vec<ShutdownSignal>,
) -> Result<(), PluginTaskDrainError> {
    let wait_for_all = async move {
        for signal in completion_signals {
            wait_for_shutdown(&signal).await;
        }
    };
    runtime_timeout(runtime, timeout, wait_for_all)
        .await
        .map_err(|_| PluginTaskDrainError::Timeout {
            timeout_seconds: timeout.as_secs_f64(),
        })
}

async fn bounded_plugin_callback<'a>(
    runtime: &dyn Runtime,
    timeout: Duration,
    make_future: impl FnOnce() -> BoxFuture<'a, Result<(), PluginError>>,
) -> Result<(), PluginCallbackError> {
    let callback = Box::pin(plugin_callback(make_future));
    match futures::future::select(callback, runtime.sleep(timeout)).await {
        futures::future::Either::Left((result, _)) => result.map_err(PluginCallbackError::Callback),
        futures::future::Either::Right(((), callback)) => {
            let cancellation_panicked =
                std::panic::catch_unwind(AssertUnwindSafe(|| drop(callback))).is_err();
            if cancellation_panicked {
                return Err(PluginCallbackError::TimeoutCancellationPanic {
                    timeout_seconds: timeout.as_secs_f64(),
                });
            }
            Err(PluginCallbackError::Timeout {
                timeout_seconds: timeout.as_secs_f64(),
            })
        }
    }
}

async fn plugin_callback<'a>(
    make_future: impl FnOnce() -> BoxFuture<'a, Result<(), PluginError>>,
) -> Result<(), PluginError> {
    let mut future = std::panic::catch_unwind(AssertUnwindSafe(make_future))
        .map_err(|_| -> PluginError { "callback panicked before returning a future".into() })?;
    let result = AssertUnwindSafe(std::future::poll_fn(|context| {
        future.as_mut().poll(context)
    }))
    .catch_unwind()
    .await
    .map_err(|_| -> PluginError { "callback future panicked".into() });
    let drop_result = std::panic::catch_unwind(AssertUnwindSafe(|| drop(future)));
    if drop_result.is_err() {
        return Err("callback future panicked while being dropped".into());
    }
    result?
}

async fn plugin_install<'a, T>(
    make_future: impl FnOnce() -> BoxFuture<'a, Result<T, PluginError>>,
) -> Result<T, PluginError> {
    let mut future = std::panic::catch_unwind(AssertUnwindSafe(make_future))
        .map_err(|_| -> PluginError { "install panicked before returning a future".into() })?;
    let result = AssertUnwindSafe(std::future::poll_fn(|context| {
        future.as_mut().poll(context)
    }))
    .catch_unwind()
    .await
    .map_err(|_| -> PluginError { "install future panicked".into() });
    let drop_result = std::panic::catch_unwind(AssertUnwindSafe(|| drop(future)));
    if drop_result.is_err() {
        return Err("install future panicked while being dropped".into());
    }
    result?
}

async fn bounded_plugin_install<'a, T>(
    runtime: &dyn Runtime,
    timeout: Duration,
    make_future: impl FnOnce() -> BoxFuture<'a, Result<T, PluginError>>,
) -> Result<T, PluginError> {
    let install = Box::pin(plugin_install(make_future));
    match futures::future::select(install, runtime.sleep(timeout)).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(((), install)) => {
            if std::panic::catch_unwind(AssertUnwindSafe(|| drop(install))).is_err() {
                return Err(format!(
                    "install timed out after {:.3} seconds and panicked while being cancelled",
                    timeout.as_secs_f64()
                )
                .into());
            }
            Err(format!(
                "install timed out after {:.3} seconds",
                timeout.as_secs_f64()
            )
            .into())
        }
    }
}

fn finish_callbacks(stage: &str, failures: Vec<String>) -> Result<(), LifecycleError> {
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!("plugin {stage} callbacks failed: {}", failures.join("; ")).into())
    }
}

impl Client {
    /// Return the API exposed by plugin marker `P`, if that plugin was installed.
    pub fn plugin<P: ClientPlugin>(&self) -> Option<Arc<P::Api>> {
        self.plugin_host.as_ref()?.plugin::<P>()
    }

    /// Manifests in dependency-resolved installation order.
    pub fn plugin_manifests(&self) -> &[PluginManifest] {
        self.plugin_host
            .as_ref()
            .filter(|host| host.is_published())
            .map(|host| host.manifests())
            .unwrap_or_default()
    }

    /// Snapshot lifecycle, task, subscription, and custom-event health for installed plugins.
    pub fn plugin_stats(&self) -> Option<PluginHostStats> {
        self.plugin_host
            .as_ref()
            .filter(|host| host.is_published())
            .map(|host| host.stats())
    }

    /// Subscribe to custom events emitted by installed plugins.
    ///
    /// Returns `None` when no manifest requested custom-event publication.
    pub fn plugin_event_router(&self) -> Option<PluginEventRouter> {
        self.plugin_host
            .as_ref()
            .filter(|host| host.is_published())
            .and_then(|host| host.event_router.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::Barrier;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use bytes::Bytes;

    use super::*;
    use crate::client::{ClientBuilder, ClientBuilderError};
    use crate::runtime_impl::TokioRuntime;
    use crate::store::persistence_manager::PersistenceManager;
    use crate::test_utils::MockHttpClient;
    use crate::transport::mock::MockTransportFactory;

    type Log = Arc<Mutex<Vec<String>>>;

    fn record(log: &Log, value: impl Into<String>) {
        log.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(value.into());
    }

    async fn complete_builder() -> ClientBuilder {
        let persistence_manager = Arc::new(
            PersistenceManager::new(crate::test_utils::create_test_backend().await)
                .await
                .expect("persistence manager"),
        );
        ClientBuilder::new()
            .with_runtime(TokioRuntime)
            .with_persistence_manager(persistence_manager)
            .with_transport_factory(MockTransportFactory::new())
            .with_http_client(MockHttpClient)
    }

    struct ClientInfoPlugin(bool);

    impl ClientPlugin for ClientInfoPlugin {
        type Api = Option<PluginClientInfo>;

        fn manifest(&self) -> PluginManifest {
            let manifest = PluginManifest::new("test.client-info", "0.1.0");
            if self.0 {
                manifest.with_capability(PluginCapability::ClientInfo)
            } else {
                manifest
            }
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async move { Ok(Arc::new(context.client_info().cloned())) })
        }
    }

    #[tokio::test]
    async fn client_info_is_opt_in_coherent_and_does_not_own_the_client() {
        let without = complete_builder()
            .await
            .with_plugin(ClientInfoPlugin(false))
            .build()
            .await
            .unwrap()
            .into_client();
        assert!(without.plugin::<ClientInfoPlugin>().unwrap().is_none());
        let (client, sync_tasks) = complete_builder()
            .await
            .with_plugin(ClientInfoPlugin(true))
            .build()
            .await
            .unwrap()
            .into_parts();
        drop(sync_tasks);
        let api = client.plugin::<ClientInfoPlugin>().unwrap();
        let info = api.as_ref().as_ref().unwrap();
        client
            .set_client_profile(wacore::client_profile::ClientProfile::android("13"))
            .await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetAppVersion((
                2, 3000, 123,
            )))
            .await;
        let (profile, version) = info.identity().unwrap();
        let payload = client
            .persistence_manager
            .get_device_snapshot()
            .get_client_payload();
        assert_eq!(Some(profile.os_version), payload.user_agent.os_version);
        assert_eq!(
            version,
            (
                payload.user_agent.app_version.primary.unwrap(),
                payload.user_agent.app_version.secondary.unwrap(),
                payload.user_agent.app_version.tertiary.unwrap()
            )
        );
        let _ = client.shutdown().await;
        assert_eq!(info.identity().unwrap().1, version);
        drop(client);
        // Background services release their transient client references on cancellation.
        tokio::time::timeout(Duration::from_secs(2), async {
            while info.client.strong_count() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("client-info handle retained the client");
        assert!(matches!(
            info.identity(),
            Err(PluginResourceError::ClientUnavailable)
        ));
        let _ = without.shutdown().await;
    }

    #[test]
    fn capability_bits_are_distinct_and_composable() {
        let capabilities = [
            PluginCapability::CoreEvents,
            PluginCapability::Tasks,
            PluginCapability::Messaging,
            PluginCapability::Iq,
            PluginCapability::PluginEvents,
            PluginCapability::StanzaInterception,
            PluginCapability::ClientInfo,
            PluginCapability::IqReply,
        ];
        let combined = capabilities
            .into_iter()
            .fold(PluginCapabilities::NONE, PluginCapabilities::with);

        assert!(
            capabilities
                .into_iter()
                .all(|capability| combined.contains(capability))
        );
        assert_eq!(combined.0.count_ones(), capabilities.len() as u32);
    }

    #[tokio::test]
    async fn rejects_zero_plugin_host_deadlines() {
        let install = complete_builder()
            .await
            .with_plugin_host_config(PluginHostConfig::new().with_install_timeout(Duration::ZERO))
            .build()
            .await;
        assert!(matches!(
            install,
            Err(ClientBuilderError::InvalidPluginInstallTimeout)
        ));

        let callback = complete_builder()
            .await
            .with_plugin_host_config(PluginHostConfig::new().with_callback_timeout(Duration::ZERO))
            .build()
            .await;
        assert!(matches!(
            callback,
            Err(ClientBuilderError::InvalidPluginCallbackTimeout)
        ));

        let task_drain = complete_builder()
            .await
            .with_plugin_host_config(
                PluginHostConfig::new().with_task_drain_timeout(Duration::ZERO),
            )
            .build()
            .await;
        assert!(matches!(
            task_drain,
            Err(ClientBuilderError::InvalidPluginTaskDrainTimeout)
        ));
    }

    struct FoundationPlugin {
        log: Log,
    }

    struct RuntimePluginAdapter {
        id: &'static str,
        dependency: Option<&'static str>,
        log: Log,
    }

    impl UntypedClientPlugin for RuntimePluginAdapter {
        fn manifest(&self) -> PluginManifest {
            let manifest = PluginManifest::new(self.id, "0.1.0");
            match self.dependency {
                Some(dependency) => manifest.with_dependency(dependency),
                None => manifest,
            }
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<()>> {
            let id = self.id;
            let log = Arc::clone(&self.log);
            Box::pin(async move {
                record(&log, format!("install:{id}"));
                Ok(())
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let id = self.id;
            let log = Arc::clone(&self.log);
            Box::pin(async move {
                record(&log, format!("shutdown:{id}"));
                Ok(())
            })
        }
    }

    struct ShutdownDuringPluginInstall;

    struct FailingInstallLifecycle {
        log: Log,
    }

    struct CaptureInstallClient {
        client: async_channel::Sender<Weak<Client>>,
    }

    struct BlockingFirstSpawnRuntime {
        blocked: AtomicBool,
        entered: async_channel::Sender<()>,
        release: Arc<Barrier>,
    }

    #[async_trait::async_trait]
    impl Runtime for BlockingFirstSpawnRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(
            &self,
            future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) -> wacore::runtime::AbortHandle {
            if !self.blocked.swap(true, Ordering::AcqRel) {
                self.entered.try_send(()).expect("first spawn observer");
                self.release.wait();
            }
            TokioRuntime.spawn(future)
        }

        fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            TokioRuntime.sleep(duration)
        }

        fn spawn_blocking(
            &self,
            f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            TokioRuntime.spawn_blocking(f)
        }

        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            TokioRuntime.yield_now()
        }
    }

    impl ClientLifecycle for CaptureInstallClient {
        fn install(&self, client: Weak<Client>) -> BoxFuture<'_, Result<(), LifecycleError>> {
            let sender = self.client.clone();
            Box::pin(async move {
                sender.send(client).await?;
                Ok(())
            })
        }
    }

    struct PublicationProbePlugin;

    impl ClientPlugin for PublicationProbePlugin {
        type Api = String;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("publication-probe", "0.1.0")
                .with_capability(PluginCapability::PluginEvents)
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async { Ok(Arc::new("published-api".to_string())) })
        }
    }

    struct TerminalBlockingInstallPlugin {
        started: async_channel::Sender<ShutdownSignal>,
        install_dropped: Arc<AtomicBool>,
        shutdown_called: Arc<AtomicBool>,
    }

    impl ClientPlugin for TerminalBlockingInstallPlugin {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("terminal-blocking-install", "0.1.0")
                .with_capability(PluginCapability::Tasks)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            let started = self.started.clone();
            let install_dropped = self.install_dropped.clone();
            Box::pin(async move {
                let _drop = DropFlag(install_dropped);
                let shutdown = context
                    .tasks()
                    .ok_or("tasks capability missing")?
                    .shutdown_signal();
                started.send(shutdown).await?;
                futures::future::pending().await
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let shutdown_called = self.shutdown_called.clone();
            Box::pin(async move {
                shutdown_called.store(true, Ordering::Release);
                Ok(())
            })
        }
    }

    impl ClientLifecycle for ShutdownDuringPluginInstall {
        fn install(&self, client: Weak<Client>) -> BoxFuture<'_, Result<(), LifecycleError>> {
            Box::pin(async move {
                client
                    .upgrade()
                    .ok_or("client unavailable during install")?
                    .signal_shutdown_sync();
                Ok(())
            })
        }
    }

    impl ClientLifecycle for FailingInstallLifecycle {
        fn install(&self, _client: Weak<Client>) -> BoxFuture<'_, Result<(), LifecycleError>> {
            let log = Arc::clone(&self.log);
            Box::pin(async move {
                record(&log, "install:failing-upstream");
                Err("injected upstream install failure".into())
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, Result<(), LifecycleError>> {
            let log = Arc::clone(&self.log);
            Box::pin(async move {
                record(&log, "shutdown:failing-upstream");
                Ok(())
            })
        }
    }

    impl ClientPlugin for FoundationPlugin {
        type Api = String;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("foundation", "0.1.0")
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            let log = self.log.clone();
            Box::pin(async move {
                record(&log, "install:foundation");
                Ok(Arc::new("foundation-api".to_string()))
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let log = self.log.clone();
            Box::pin(async move {
                record(&log, "shutdown:foundation");
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn untyped_instances_share_an_adapter_type_and_remain_manifest_keyed() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let foundation: Arc<dyn UntypedClientPlugin> = Arc::new(RuntimePluginAdapter {
            id: "runtime-foundation",
            dependency: None,
            log: Arc::clone(&log),
        });
        let client = complete_builder()
            .await
            .with_untyped_plugin(RuntimePluginAdapter {
                id: "runtime-dependent",
                dependency: Some("runtime-foundation"),
                log: Arc::clone(&log),
            })
            .with_untyped_plugin_arc(foundation)
            .build()
            .await
            .expect("untyped plugin plan")
            .into_client();

        assert_eq!(
            client
                .plugin_manifests()
                .iter()
                .map(PluginManifest::id)
                .collect::<Vec<_>>(),
            vec!["runtime-foundation", "runtime-dependent"]
        );
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec!["install:runtime-foundation", "install:runtime-dependent"]
        );

        let _ = client.shutdown().await;
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![
                "install:runtime-foundation",
                "install:runtime-dependent",
                "shutdown:runtime-dependent",
                "shutdown:runtime-foundation"
            ]
        );
    }

    #[tokio::test]
    async fn shutdown_during_upstream_install_prevents_plugin_installation() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let result = complete_builder()
            .await
            .with_lifecycle(ShutdownDuringPluginInstall)
            .with_plugin(FoundationPlugin { log: log.clone() })
            .build()
            .await;

        assert!(matches!(result, Err(ClientBuilderError::PluginInstall(_))));
        assert!(
            log.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty()
        );
    }

    #[tokio::test]
    async fn upstream_install_failure_runs_partial_rollback() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let result = complete_builder()
            .await
            .with_lifecycle(FailingInstallLifecycle {
                log: Arc::clone(&log),
            })
            .with_plugin(FoundationPlugin {
                log: Arc::clone(&log),
            })
            .build()
            .await;

        assert!(matches!(result, Err(ClientBuilderError::PluginInstall(_))));
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec!["install:failing-upstream", "shutdown:failing-upstream"]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plugin_surfaces_publish_only_after_final_activation() {
        let (client_tx, client_rx) = async_channel::bounded(1);
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let release = Arc::new(Barrier::new(2));
        let builder = complete_builder()
            .await
            .with_runtime(BlockingFirstSpawnRuntime {
                blocked: AtomicBool::new(false),
                entered: entered_tx,
                release: Arc::clone(&release),
            })
            .with_lifecycle(CaptureInstallClient { client: client_tx })
            .with_plugin(PublicationProbePlugin);

        let build = tokio::spawn(async move { builder.build().await });
        let leaked_client = client_rx
            .recv()
            .await
            .expect("captured install client")
            .upgrade()
            .expect("client under construction");
        entered_rx.recv().await.expect("client service startup");

        assert!(leaked_client.plugin::<PublicationProbePlugin>().is_none());
        assert!(leaked_client.plugin_manifests().is_empty());
        assert!(leaked_client.plugin_stats().is_none());
        assert!(leaked_client.plugin_event_router().is_none());

        release.wait();
        let client = build
            .await
            .expect("builder task")
            .expect("successful build")
            .into_client();
        assert_eq!(
            client
                .plugin::<PublicationProbePlugin>()
                .as_deref()
                .map(String::as_str),
            Some("published-api")
        );
        assert_eq!(client.plugin_manifests().len(), 1);
        assert!(client.plugin_stats().is_some());
        assert!(client.plugin_event_router().is_some());
        let _ = client.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rejected_construction_never_publishes_staged_plugin_surfaces() {
        let (client_tx, client_rx) = async_channel::bounded(1);
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let release = Arc::new(Barrier::new(2));
        let builder = complete_builder()
            .await
            .with_runtime(BlockingFirstSpawnRuntime {
                blocked: AtomicBool::new(false),
                entered: entered_tx,
                release: Arc::clone(&release),
            })
            .with_lifecycle(CaptureInstallClient { client: client_tx })
            .with_plugin(PublicationProbePlugin);

        let build = tokio::spawn(async move { builder.build().await });
        let leaked_client = client_rx
            .recv()
            .await
            .expect("captured install client")
            .upgrade()
            .expect("client under construction");
        entered_rx.recv().await.expect("client service startup");
        leaked_client.signal_shutdown_sync();

        assert!(leaked_client.plugin::<PublicationProbePlugin>().is_none());
        assert!(leaked_client.plugin_manifests().is_empty());
        assert!(leaked_client.plugin_stats().is_none());
        assert!(leaked_client.plugin_event_router().is_none());

        release.wait();
        assert!(matches!(
            build.await.expect("builder task"),
            Err(ClientBuilderError::PluginInstall(_))
        ));
        assert!(leaked_client.plugin::<PublicationProbePlugin>().is_none());
        assert!(leaked_client.plugin_manifests().is_empty());
        assert!(leaked_client.plugin_stats().is_none());
        assert!(leaked_client.plugin_event_router().is_none());
    }

    #[tokio::test]
    async fn shutdown_cancels_an_inflight_plugin_install_and_closes_its_resources() {
        let (client_tx, client_rx) = async_channel::bounded(1);
        let (started_tx, started_rx) = async_channel::bounded(1);
        let install_dropped = Arc::new(AtomicBool::new(false));
        let shutdown_called = Arc::new(AtomicBool::new(false));
        let builder = complete_builder()
            .await
            .with_lifecycle(CaptureInstallClient { client: client_tx })
            .with_plugin(TerminalBlockingInstallPlugin {
                started: started_tx,
                install_dropped: install_dropped.clone(),
                shutdown_called: shutdown_called.clone(),
            });

        let build = tokio::spawn(async move { builder.build().await });
        let client = client_rx
            .recv()
            .await
            .expect("captured install client")
            .upgrade()
            .expect("client under construction");
        let resource_shutdown = started_rx.recv().await.expect("plugin install started");

        client.signal_shutdown_sync();
        assert!(resource_shutdown.is_fired());
        let result = tokio::time::timeout(Duration::from_secs(2), build)
            .await
            .expect("plugin install ignored terminal shutdown")
            .expect("build task");

        assert!(matches!(result, Err(ClientBuilderError::PluginInstall(_))));
        assert!(install_dropped.load(Ordering::Acquire));
        assert!(shutdown_called.load(Ordering::Acquire));
        drop(client);
    }

    #[tokio::test]
    async fn install_timeout_rolls_back_the_partial_plugin() {
        let (started_tx, started_rx) = async_channel::unbounded();
        let install_dropped = Arc::new(AtomicBool::new(false));
        let shutdown_called = Arc::new(AtomicBool::new(false));
        let result = complete_builder()
            .await
            .with_plugin_host_config(
                PluginHostConfig::new().with_install_timeout(Duration::from_millis(10)),
            )
            .with_plugin(TerminalBlockingInstallPlugin {
                started: started_tx,
                install_dropped: install_dropped.clone(),
                shutdown_called: shutdown_called.clone(),
            })
            .build()
            .await;

        let resource_shutdown = started_rx.recv().await.expect("plugin install started");
        assert!(matches!(result, Err(ClientBuilderError::PluginInstall(_))));
        assert!(resource_shutdown.is_fired());
        assert!(install_dropped.load(Ordering::Acquire));
        assert!(shutdown_called.load(Ordering::Acquire));
    }

    struct DependentPlugin {
        log: Log,
    }

    impl ClientPlugin for DependentPlugin {
        type Api = String;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("dependent", "0.1.0").with_dependency("foundation")
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            let log = self.log.clone();
            Box::pin(async move {
                let foundation = context
                    .plugin::<FoundationPlugin>()
                    .ok_or("foundation API is unavailable")?;
                if &*foundation != "foundation-api" {
                    return Err("foundation mismatch".into());
                }
                record(&log, "install:dependent");
                Ok(Arc::new("dependent-api".to_string()))
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let log = self.log.clone();
            Box::pin(async move {
                record(&log, "shutdown:dependent");
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn installs_in_dependency_order_and_indexes_by_marker_type() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let build = complete_builder()
            .await
            .with_plugin(DependentPlugin { log: log.clone() })
            .with_plugin(FoundationPlugin { log: log.clone() })
            .build()
            .await
            .expect("valid plugin plan");
        let client = build.into_client();

        assert_eq!(
            client
                .plugin::<FoundationPlugin>()
                .as_deref()
                .map(String::as_str),
            Some("foundation-api")
        );
        assert_eq!(
            client
                .plugin::<DependentPlugin>()
                .as_deref()
                .map(String::as_str),
            Some("dependent-api")
        );
        assert_eq!(
            client
                .plugin_manifests()
                .iter()
                .map(PluginManifest::id)
                .collect::<Vec<_>>(),
            vec!["foundation", "dependent"]
        );
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec!["install:foundation", "install:dependent"]
        );

        let _ = client.shutdown().await;
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![
                "install:foundation",
                "install:dependent",
                "shutdown:dependent",
                "shutdown:foundation"
            ]
        );
    }

    struct DeclarativePlugin<const MARKER: u8> {
        id: &'static str,
        dependency: Option<&'static str>,
    }

    struct TransitiveProbe;

    impl ClientPlugin for TransitiveProbe {
        type Api = bool;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("transitive-probe", "0.1.0").with_dependency("dependent")
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async move {
                if context.plugin::<DependentPlugin>().is_none() {
                    return Err("missing dependent plugin".into());
                }
                Ok(Arc::new(context.plugin::<FoundationPlugin>().is_none()))
            })
        }
    }

    #[tokio::test]
    async fn install_context_exposes_only_direct_declared_dependencies() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let build = complete_builder()
            .await
            .with_plugin(FoundationPlugin { log: log.clone() })
            .with_plugin(DependentPlugin { log })
            .with_plugin(TransitiveProbe)
            .build()
            .await
            .expect("declared dependency plan");
        let client = build.into_client();
        assert_eq!(client.plugin::<TransitiveProbe>().as_deref(), Some(&true));
        let _ = client.shutdown().await;
    }

    impl<const MARKER: u8> ClientPlugin for DeclarativePlugin<MARKER> {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            let manifest = PluginManifest::new(self.id, "0.1.0");
            match self.dependency {
                Some(dependency) => manifest.with_dependency(dependency),
                None => manifest,
            }
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async { Ok(Arc::new(())) })
        }
    }

    #[test]
    fn rejects_duplicate_ids_missing_dependencies_and_cycles() {
        let duplicate = PluginPlan::prepare(vec![
            PluginRegistration::new(DeclarativePlugin::<1> {
                id: "same",
                dependency: None,
            }),
            PluginRegistration::new(DeclarativePlugin::<2> {
                id: "same",
                dependency: None,
            }),
        ]);
        assert!(matches!(
            duplicate,
            Err(PluginPlanError::DuplicateId { ref id }) if id == "same"
        ));

        let missing = PluginPlan::prepare(vec![PluginRegistration::new(DeclarativePlugin::<3> {
            id: "orphan",
            dependency: Some("absent"),
        })]);
        assert!(matches!(
            missing,
            Err(PluginPlanError::MissingDependency {
                ref plugin_id,
                ref dependency,
            }) if plugin_id == "orphan" && dependency == "absent"
        ));

        let cycle = PluginPlan::prepare(vec![
            PluginRegistration::new(DeclarativePlugin::<4> {
                id: "cycle-a",
                dependency: Some("cycle-b"),
            }),
            PluginRegistration::new(DeclarativePlugin::<5> {
                id: "cycle-b",
                dependency: Some("cycle-a"),
            }),
        ]);
        assert!(matches!(
            cycle,
            Err(PluginPlanError::DependencyCycle { ref plugins })
                if plugins == &["cycle-a", "cycle-b"]
        ));
    }

    struct FixedManifestPlugin<const MARKER: u8>(PluginManifest);

    impl<const MARKER: u8> ClientPlugin for FixedManifestPlugin<MARKER> {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            self.0.clone()
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async { Ok(Arc::new(())) })
        }
    }

    #[test]
    fn iq_reply_requires_stanza_interception_at_plan_time() {
        let manifest = PluginManifest::new("reply-extension", "0.1.0")
            .with_capability(PluginCapability::IqReply);
        let invalid = PluginPlan::prepare(vec![PluginRegistration::new(FixedManifestPlugin::<6>(
            manifest.clone(),
        ))]);
        assert!(matches!(
            invalid,
            Err(PluginPlanError::MissingCapabilityDependency {
                ref plugin_id,
                capability: PluginCapability::IqReply,
                required: PluginCapability::StanzaInterception,
            }) if plugin_id == "reply-extension"
        ));

        let paired = PluginPlan::prepare(vec![PluginRegistration::new(FixedManifestPlugin::<6>(
            manifest.with_capability(PluginCapability::StanzaInterception),
        ))])
        .expect("declared reply requirements")
        .expect("nonempty plugin plan");
        assert_eq!(paired.ordered.len(), 1);

        let outbound_only =
            PluginPlan::prepare(vec![PluginRegistration::new(FixedManifestPlugin::<6>(
                PluginManifest::new("outbound-only", "0.1.0").with_capability(PluginCapability::Iq),
            ))]);
        assert!(matches!(outbound_only, Ok(Some(_))));
    }

    struct PanickingManifestPlugin;

    impl ClientPlugin for PanickingManifestPlugin {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            panic!("injected manifest panic")
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async { Ok(Arc::new(())) })
        }
    }

    #[test]
    fn rejects_invalid_or_ambiguous_manifests_without_installing() {
        let duplicate_type = PluginPlan::prepare(vec![
            PluginRegistration::new(FixedManifestPlugin::<1>(PluginManifest::new(
                "first", "0.1.0",
            ))),
            PluginRegistration::new(FixedManifestPlugin::<1>(PluginManifest::new(
                "second", "0.1.0",
            ))),
        ]);
        assert!(matches!(
            duplicate_type,
            Err(PluginPlanError::DuplicateType { .. })
        ));

        let invalid_id = PluginPlan::prepare(vec![PluginRegistration::new(
            FixedManifestPlugin::<2>(PluginManifest::new("Invalid", "0.1.0")),
        )]);
        assert!(matches!(invalid_id, Err(PluginPlanError::InvalidId { .. })));

        let invalid_version = PluginPlan::prepare(vec![PluginRegistration::new(
            FixedManifestPlugin::<3>(PluginManifest::new("invalid-version", "0.1 0")),
        )]);
        assert!(matches!(
            invalid_version,
            Err(PluginPlanError::InvalidVersion { .. })
        ));

        let duplicate_dependency = PluginPlan::prepare(vec![
            PluginRegistration::new(FixedManifestPlugin::<4>(PluginManifest::new(
                "base", "0.1.0",
            ))),
            PluginRegistration::new(FixedManifestPlugin::<5>(
                PluginManifest::new("duplicate-dependency", "0.1.0")
                    .with_dependency("base")
                    .with_dependency("base"),
            )),
        ]);
        assert!(matches!(
            duplicate_dependency,
            Err(PluginPlanError::DuplicateDependency { .. })
        ));

        let manifest_panic =
            PluginPlan::prepare(vec![PluginRegistration::new(PanickingManifestPlugin)]);
        assert!(matches!(
            manifest_panic,
            Err(PluginPlanError::ManifestPanicked { .. })
        ));
    }

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    struct PendingDropPanic;

    impl Future for PendingDropPanic {
        type Output = ();

        fn poll(
            self: Pin<&mut Self>,
            _context: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            std::task::Poll::Pending
        }
    }

    impl Drop for PendingDropPanic {
        fn drop(&mut self) {
            panic!("injected task cancellation panic");
        }
    }

    struct PanickingDropApi;

    impl Drop for PanickingDropApi {
        fn drop(&mut self) {
            panic!("injected API drop panic");
        }
    }

    struct PanickingDropPlugin {
        shutdown_called: Arc<AtomicBool>,
    }

    impl ClientPlugin for PanickingDropPlugin {
        type Api = PanickingDropApi;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("panicking-drop", "0.1.0")
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async { Ok(Arc::new(PanickingDropApi)) })
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let shutdown_called = self.shutdown_called.clone();
            Box::pin(async move {
                shutdown_called.store(true, Ordering::Release);
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn panicking_staged_api_drop_cannot_strand_rollback_completion() {
        let shutdown_called = Arc::new(AtomicBool::new(false));
        let plugin = Arc::new(PanickingDropPlugin {
            shutdown_called: shutdown_called.clone(),
        });
        let manifest = plugin.manifest();
        let erased_plugin: Arc<dyn ErasedClientPlugin> = Arc::new(PluginAdapter(plugin));
        let resources = PluginResources::new();
        let registry = Arc::new(ApiRegistry::default());
        let api: ErasedApi = Arc::new(TypedApi(Arc::new(PanickingDropApi)));
        registry.insert(TypeId::of::<PanickingDropPlugin>(), api);

        let mut rollback =
            PluginInstallRollback::new(Arc::new(TokioRuntime), 1, PluginHostConfig::default());
        rollback.installed.push(InstalledPlugin {
            plugin: erased_plugin,
            manifest,
            resources,
            diagnostics: PluginDiagnostics::new(),
        });
        rollback.staged_apis = Some(registry);

        tokio::time::timeout(Duration::from_secs(2), rollback.rollback())
            .await
            .expect("panicking API drop stranded rollback completion");
        assert!(shutdown_called.load(Ordering::Acquire));
    }

    struct ContextRetainingApi {
        _context: PluginContext,
        _drop_flag: DropFlag,
    }

    struct ContextRetainingPlugin {
        api_dropped: Arc<AtomicBool>,
    }

    impl ClientPlugin for ContextRetainingPlugin {
        type Api = ContextRetainingApi;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("context-retaining", "0.1.0")
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            let api_dropped = self.api_dropped.clone();
            Box::pin(async move {
                Ok(Arc::new(ContextRetainingApi {
                    _context: context,
                    _drop_flag: DropFlag(api_dropped),
                }))
            })
        }
    }

    #[tokio::test]
    async fn retained_context_does_not_cycle_with_the_api_registry() {
        let api_dropped = Arc::new(AtomicBool::new(false));
        let build = complete_builder()
            .await
            .with_plugin(ContextRetainingPlugin {
                api_dropped: api_dropped.clone(),
            })
            .build()
            .await
            .expect("context-retaining plugin");
        let (client, sync_tasks) = build.into_parts();
        drop(sync_tasks);
        let api = client
            .plugin::<ContextRetainingPlugin>()
            .expect("retained-context API");
        let weak_api = Arc::downgrade(&api);
        drop(api);

        let _ = client.shutdown().await;
        drop(client);
        wait_for_flag(&api_dropped).await;
        assert!(weak_api.upgrade().is_none());
    }

    struct RollbackPlugin {
        log: Log,
        task_dropped: Arc<AtomicBool>,
        api_dropped: Arc<AtomicBool>,
    }

    struct RollbackApi {
        _drop_flag: DropFlag,
    }

    impl ClientPlugin for RollbackPlugin {
        type Api = RollbackApi;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("rollback", "0.1.0").with_capability(PluginCapability::Tasks)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            let log = self.log.clone();
            let task_dropped = self.task_dropped.clone();
            let api_dropped = self.api_dropped.clone();
            Box::pin(async move {
                record(&log, "install:rollback");
                let guard = DropFlag(task_dropped);
                context
                    .tasks()
                    .ok_or("tasks capability missing")?
                    .spawn(async move {
                        let _guard = guard;
                        futures::future::pending::<()>().await;
                    })?;
                Ok(Arc::new(RollbackApi {
                    _drop_flag: DropFlag(api_dropped),
                }))
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let log = self.log.clone();
            let task_dropped = self.task_dropped.clone();
            let api_dropped = self.api_dropped.clone();
            Box::pin(async move {
                if !task_dropped.load(Ordering::Acquire) {
                    return Err("rollback task still running during shutdown".into());
                }
                if api_dropped.load(Ordering::Acquire) {
                    return Err("rollback API dropped before shutdown".into());
                }
                record(&log, "shutdown:rollback");
                Ok(())
            })
        }
    }

    struct FailingPlugin {
        log: Log,
    }

    impl ClientPlugin for FailingPlugin {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("failing", "0.1.0").with_dependency("rollback")
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            let log = self.log.clone();
            Box::pin(async move {
                record(&log, "install:failing");
                Err("injected failure".into())
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let log = self.log.clone();
            Box::pin(async move {
                record(&log, "shutdown:failing");
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn install_failure_rolls_back_resources_and_plugins_in_lifo_order() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let task_dropped = Arc::new(AtomicBool::new(false));
        let api_dropped = Arc::new(AtomicBool::new(false));
        let result = complete_builder()
            .await
            .with_lifecycle(UpstreamLifecycle { log: log.clone() })
            .with_plugin(FailingPlugin { log: log.clone() })
            .with_plugin(RollbackPlugin {
                log: log.clone(),
                task_dropped: task_dropped.clone(),
                api_dropped: api_dropped.clone(),
            })
            .build()
            .await;

        assert!(matches!(result, Err(ClientBuilderError::PluginInstall(_))));
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![
                "install:upstream",
                "install:rollback",
                "install:failing",
                "shutdown:failing",
                "shutdown:rollback",
                "shutdown:upstream"
            ]
        );
        tokio::time::timeout(Duration::from_secs(1), async {
            while !task_dropped.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("rollback aborted the install-scoped task");
        assert!(api_dropped.load(Ordering::Acquire));
    }

    struct BlockingFailingPlugin {
        log: Log,
        started: async_channel::Sender<()>,
        release: async_channel::Receiver<()>,
    }

    impl ClientPlugin for BlockingFailingPlugin {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("blocking-failure", "0.1.0").with_dependency("rollback")
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            let log = self.log.clone();
            Box::pin(async move {
                record(&log, "install:blocking-failure");
                Err("injected failure".into())
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let log = self.log.clone();
            let started = self.started.clone();
            let release = self.release.clone();
            Box::pin(async move {
                record(&log, "shutdown:blocking-failure-started");
                let _ = started.try_send(());
                let _ = release.recv().await;
                record(&log, "shutdown:blocking-failure-finished");
                Ok(())
            })
        }
    }

    struct SignalAwareUpstream {
        log: Log,
        signalled: Arc<AtomicBool>,
        shutdown_saw_signal: Arc<AtomicBool>,
    }

    impl ClientLifecycle for SignalAwareUpstream {
        fn install(&self, _client: Weak<Client>) -> BoxFuture<'_, Result<(), LifecycleError>> {
            let log = self.log.clone();
            Box::pin(async move {
                record(&log, "install:upstream");
                Ok(())
            })
        }

        fn signal_shutdown(&self) {
            if !self.signalled.swap(true, Ordering::AcqRel) {
                record(&self.log, "signal:upstream");
            }
        }

        fn shutdown(&self) -> BoxFuture<'_, Result<(), LifecycleError>> {
            let log = self.log.clone();
            let signalled = self.signalled.clone();
            let shutdown_saw_signal = self.shutdown_saw_signal.clone();
            Box::pin(async move {
                shutdown_saw_signal.store(signalled.load(Ordering::Acquire), Ordering::Release);
                record(&log, "shutdown:upstream");
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn cancelled_explicit_rollback_finishes_detached_and_signals_upstream() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let task_dropped = Arc::new(AtomicBool::new(false));
        let api_dropped = Arc::new(AtomicBool::new(false));
        let signalled = Arc::new(AtomicBool::new(false));
        let shutdown_saw_signal = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        let builder = complete_builder()
            .await
            .with_lifecycle(SignalAwareUpstream {
                log: log.clone(),
                signalled: signalled.clone(),
                shutdown_saw_signal: shutdown_saw_signal.clone(),
            })
            .with_plugin(BlockingFailingPlugin {
                log: log.clone(),
                started: started_tx,
                release: release_rx,
            })
            .with_plugin(RollbackPlugin {
                log: log.clone(),
                task_dropped: task_dropped.clone(),
                api_dropped: api_dropped.clone(),
            });

        let build = tokio::spawn(async move { builder.build().await });
        started_rx
            .recv()
            .await
            .expect("failed plugin rollback started");
        assert!(signalled.load(Ordering::Acquire));
        build.abort();
        let _ = build.await;
        release_tx.send(()).await.expect("release rollback hook");

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let complete = log
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .last()
                    .is_some_and(|entry| entry == "shutdown:upstream");
                if complete
                    && task_dropped.load(Ordering::Acquire)
                    && api_dropped.load(Ordering::Acquire)
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("detached rollback completed after build cancellation");

        assert!(shutdown_saw_signal.load(Ordering::Acquire));
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![
                "install:upstream",
                "install:rollback",
                "install:blocking-failure",
                "signal:upstream",
                "shutdown:blocking-failure-started",
                "shutdown:blocking-failure-finished",
                "shutdown:rollback",
                "shutdown:upstream"
            ]
        );
    }

    struct BlockingInstallPlugin {
        log: Log,
        started: async_channel::Sender<()>,
        release: async_channel::Receiver<()>,
    }

    impl ClientPlugin for BlockingInstallPlugin {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("blocking-install", "0.1.0").with_dependency("rollback")
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            let log = self.log.clone();
            let started = self.started.clone();
            let release = self.release.clone();
            Box::pin(async move {
                record(&log, "install:blocking");
                let _ = started.try_send(());
                release.recv().await?;
                Ok(Arc::new(()))
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let log = self.log.clone();
            Box::pin(async move {
                record(&log, "shutdown:blocking");
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn cancelled_build_closes_resources_and_schedules_lifo_rollback() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let task_dropped = Arc::new(AtomicBool::new(false));
        let api_dropped = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = async_channel::bounded(1);
        let (_release_tx, release_rx) = async_channel::bounded(1);
        let builder = complete_builder()
            .await
            .with_plugin(BlockingInstallPlugin {
                log: log.clone(),
                started: started_tx,
                release: release_rx,
            })
            .with_plugin(RollbackPlugin {
                log: log.clone(),
                task_dropped: task_dropped.clone(),
                api_dropped: api_dropped.clone(),
            });

        let build = tokio::spawn(async move { builder.build().await });
        started_rx.recv().await.expect("blocking install started");
        build.abort();
        let _ = build.await;

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let complete = log
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .last()
                    .is_some_and(|entry| entry == "shutdown:rollback");
                if complete
                    && task_dropped.load(Ordering::Acquire)
                    && api_dropped.load(Ordering::Acquire)
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancelled build rollback completed");

        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![
                "install:rollback",
                "install:blocking",
                "shutdown:blocking",
                "shutdown:rollback"
            ]
        );
    }

    struct PanickingPlugin {
        log: Log,
    }

    impl ClientPlugin for PanickingPlugin {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("panicking", "0.1.0").with_dependency("rollback")
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            record(&self.log, "install:panicking");
            panic!("injected install panic")
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let log = self.log.clone();
            Box::pin(async move {
                record(&log, "shutdown:panicking");
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn install_panic_isolated_and_rolled_back() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let result = complete_builder()
            .await
            .with_plugin(PanickingPlugin { log: log.clone() })
            .with_plugin(RollbackPlugin {
                log: log.clone(),
                task_dropped: Arc::new(AtomicBool::new(false)),
                api_dropped: Arc::new(AtomicBool::new(false)),
            })
            .build()
            .await;

        assert!(matches!(result, Err(ClientBuilderError::PluginInstall(_))));
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![
                "install:rollback",
                "install:panicking",
                "shutdown:panicking",
                "shutdown:rollback"
            ]
        );
    }

    struct ScopedTaskPlugin {
        install_started: Arc<AtomicBool>,
        install_dropped: Arc<AtomicBool>,
        connection_started: Arc<AtomicBool>,
        connection_dropped: Arc<AtomicBool>,
        closed_after_task: Arc<AtomicBool>,
        shutdown_after_task: Arc<AtomicBool>,
    }

    struct CooperativeTaskPlugin {
        install_started: Arc<AtomicBool>,
        install_finished: Arc<AtomicBool>,
        connection_started: Arc<AtomicBool>,
        connection_finished: Arc<AtomicBool>,
        closed_after_task: Arc<AtomicBool>,
        shutdown_after_task: Arc<AtomicBool>,
    }

    impl ClientPlugin for CooperativeTaskPlugin {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("cooperative-tasks", "0.1.0")
                .with_capability(PluginCapability::Tasks)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            let tasks = context.tasks().cloned().ok_or("tasks capability missing");
            let started = Arc::clone(&self.install_started);
            let finished = Arc::clone(&self.install_finished);
            Box::pin(async move {
                let tasks = tasks?;
                let shutdown = tasks.shutdown_signal();
                tasks.spawn_cooperative(async move {
                    started.store(true, Ordering::Release);
                    wait_for_shutdown(&shutdown).await;
                    tokio::task::yield_now().await;
                    finished.store(true, Ordering::Release);
                })?;
                Ok(Arc::new(()))
            })
        }

        fn on_ready(&self, scope: PluginConnectionScope) -> BoxFuture<'_, PluginResult<()>> {
            let tasks = scope
                .tasks()
                .cloned()
                .ok_or("connection tasks capability missing");
            let started = Arc::clone(&self.connection_started);
            let finished = Arc::clone(&self.connection_finished);
            Box::pin(async move {
                let tasks = tasks?;
                let cancelled = tasks.cancellation_signal();
                tasks.spawn_cooperative(async move {
                    started.store(true, Ordering::Release);
                    wait_for_shutdown(&cancelled).await;
                    tokio::task::yield_now().await;
                    finished.store(true, Ordering::Release);
                })?;
                Ok(())
            })
        }

        fn on_closed(&self, _scope: PluginConnectionScope) -> BoxFuture<'_, PluginResult<()>> {
            let finished = self.connection_finished.load(Ordering::Acquire);
            let observed = Arc::clone(&self.closed_after_task);
            Box::pin(async move {
                observed.store(finished, Ordering::Release);
                Ok(())
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let finished = self.install_finished.load(Ordering::Acquire);
            let observed = Arc::clone(&self.shutdown_after_task);
            Box::pin(async move {
                observed.store(finished, Ordering::Release);
                Ok(())
            })
        }
    }

    struct TimedDrainPlugin {
        started: Arc<AtomicBool>,
        finished: Arc<AtomicBool>,
        release_tx: async_channel::Sender<()>,
        release_rx: async_channel::Receiver<()>,
    }

    impl ClientPlugin for TimedDrainPlugin {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("timed-drain", "0.1.0").with_capability(PluginCapability::Tasks)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            let tasks = context.tasks().cloned().ok_or("tasks capability missing");
            let started = Arc::clone(&self.started);
            let finished = Arc::clone(&self.finished);
            let release = self.release_rx.clone();
            Box::pin(async move {
                tasks?.spawn_cooperative(async move {
                    started.store(true, Ordering::Release);
                    let _ = release.recv().await;
                    finished.store(true, Ordering::Release);
                })?;
                Ok(Arc::new(()))
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let release = self.release_tx.clone();
            Box::pin(async move {
                let _ = release.try_send(());
                Ok(())
            })
        }
    }

    impl ClientPlugin for ScopedTaskPlugin {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("scoped-tasks", "0.1.0").with_capability(PluginCapability::Tasks)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            let started = self.install_started.clone();
            let observed = self.install_started.clone();
            let dropped = self.install_dropped.clone();
            Box::pin(async move {
                context
                    .tasks()
                    .ok_or("tasks capability missing")?
                    .spawn(async move {
                        started.store(true, Ordering::Release);
                        let _guard = DropFlag(dropped);
                        futures::future::pending::<()>().await;
                    })?;
                tokio::task::yield_now().await;
                if observed.load(Ordering::Acquire) {
                    return Err("observed unexpected".into());
                }
                Ok(Arc::new(()))
            })
        }

        fn on_ready(&self, scope: PluginConnectionScope) -> BoxFuture<'_, PluginResult<()>> {
            let started = self.connection_started.clone();
            let dropped = self.connection_dropped.clone();
            Box::pin(async move {
                scope
                    .tasks()
                    .ok_or("connection tasks capability missing")?
                    .spawn(async move {
                        started.store(true, Ordering::Release);
                        let _guard = DropFlag(dropped);
                        futures::future::pending::<()>().await;
                    })?;
                Ok(())
            })
        }

        fn on_closed(&self, _scope: PluginConnectionScope) -> BoxFuture<'_, PluginResult<()>> {
            let task_dropped = self.connection_dropped.load(Ordering::Acquire);
            let closed_after_task = self.closed_after_task.clone();
            Box::pin(async move {
                closed_after_task.store(task_dropped, Ordering::Release);
                Ok(())
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, PluginResult<()>> {
            let task_dropped = self.install_dropped.load(Ordering::Acquire);
            let shutdown_after_task = self.shutdown_after_task.clone();
            Box::pin(async move {
                shutdown_after_task.store(task_dropped, Ordering::Release);
                Ok(())
            })
        }
    }

    async fn wait_for_flag(flag: &AtomicBool) {
        tokio::time::timeout(Duration::from_secs(1), async {
            while !flag.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("task state transition");
    }

    #[tokio::test]
    async fn install_tasks_start_after_publish_and_outlive_connection_tasks() {
        let install_started = Arc::new(AtomicBool::new(false));
        let install_dropped = Arc::new(AtomicBool::new(false));
        let connection_started = Arc::new(AtomicBool::new(false));
        let connection_dropped = Arc::new(AtomicBool::new(false));
        let closed_after_task = Arc::new(AtomicBool::new(false));
        let shutdown_after_task = Arc::new(AtomicBool::new(false));
        let build = complete_builder()
            .await
            .with_plugin(ScopedTaskPlugin {
                install_started: install_started.clone(),
                install_dropped: install_dropped.clone(),
                connection_started: connection_started.clone(),
                connection_dropped: connection_dropped.clone(),
                closed_after_task: closed_after_task.clone(),
                shutdown_after_task: shutdown_after_task.clone(),
            })
            .build()
            .await
            .expect("scoped task plugin");
        let client = build.into_client();
        wait_for_flag(&install_started).await;
        let host = client.plugin_host.as_ref().expect("plugin host").clone();
        let resources =
            Arc::clone(&host.installed.get().expect("installed plugins").plugins[0].resources);
        let stats = client.plugin_stats().expect("plugin stats");
        assert_eq!(stats.health, PluginHealth::Healthy);
        assert_eq!(stats.plugins[0].state, PluginState::Active);
        assert_eq!(stats.plugins[0].install_tasks, 1);
        assert_eq!(stats.plugins[0].connection_tasks, 0);

        let scope = ConnectionScope::new(88);
        host.on_ready(scope.clone())
            .await
            .expect("plugin ready callback");
        wait_for_flag(&connection_started).await;
        let stats = client.plugin_stats().expect("ready plugin stats");
        assert_eq!(stats.plugins[0].install_tasks, 1);
        assert_eq!(stats.plugins[0].connection_tasks, 1);
        assert_eq!(stats.plugins[0].connection_generations, 1);
        assert_eq!(stats.plugins[0].callbacks_completed, 1);
        scope.cancel();
        wait_for_flag(&connection_dropped).await;
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let retained = resources
                    .connection_tasks
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .trackers
                    .contains_key(&scope.generation());
                if !retained {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancelled generation tracker retired without on_closed");
        host.on_closed(scope).await.expect("plugin closed callback");
        assert!(connection_dropped.load(Ordering::Acquire));
        assert!(closed_after_task.load(Ordering::Acquire));
        assert!(!install_dropped.load(Ordering::Acquire));
        let stats = client.plugin_stats().expect("closed plugin stats");
        assert_eq!(stats.plugins[0].connection_tasks, 0);
        assert_eq!(stats.plugins[0].connection_generations, 0);
        assert_eq!(stats.plugins[0].callbacks_completed, 2);

        let _ = client.shutdown().await;
        assert!(install_dropped.load(Ordering::Acquire));
        assert!(shutdown_after_task.load(Ordering::Acquire));
        let stats = client.plugin_stats().expect("stopped plugin stats");
        assert_eq!(stats.plugins[0].state, PluginState::Stopped);
        assert_eq!(stats.plugins[0].install_tasks, 0);
        assert_eq!(stats.plugins[0].callbacks_completed, 3);
    }

    #[tokio::test]
    async fn cooperative_tasks_drain_before_lifecycle_callbacks() {
        let install_started = Arc::new(AtomicBool::new(false));
        let install_finished = Arc::new(AtomicBool::new(false));
        let connection_started = Arc::new(AtomicBool::new(false));
        let connection_finished = Arc::new(AtomicBool::new(false));
        let closed_after_task = Arc::new(AtomicBool::new(false));
        let shutdown_after_task = Arc::new(AtomicBool::new(false));
        let config = PluginHostConfig::new()
            .with_callback_timeout(Duration::from_secs(1))
            .with_task_drain_timeout(Duration::from_secs(1));
        let client = complete_builder()
            .await
            .with_plugin_host_config(config)
            .with_plugin(CooperativeTaskPlugin {
                install_started: Arc::clone(&install_started),
                install_finished: Arc::clone(&install_finished),
                connection_started: Arc::clone(&connection_started),
                connection_finished: Arc::clone(&connection_finished),
                closed_after_task: Arc::clone(&closed_after_task),
                shutdown_after_task: Arc::clone(&shutdown_after_task),
            })
            .build()
            .await
            .expect("cooperative task plugin")
            .into_client();
        let host = client.plugin_host.as_ref().expect("plugin host").clone();
        assert_eq!(host.config, config);
        wait_for_flag(&install_started).await;

        let scope = ConnectionScope::new(212);
        host.on_ready(scope.clone())
            .await
            .expect("cooperative ready callback");
        wait_for_flag(&connection_started).await;
        scope.cancel();
        host.on_closed(scope)
            .await
            .expect("cooperative closed callback");
        assert!(connection_finished.load(Ordering::Acquire));
        assert!(closed_after_task.load(Ordering::Acquire));

        let _ = client.shutdown().await;
        assert!(install_finished.load(Ordering::Acquire));
        assert!(shutdown_after_task.load(Ordering::Acquire));
        let stats = client.plugin_stats().expect("cooperative plugin stats");
        assert_eq!(stats.plugins[0].task_drain_timeouts, 0);
        assert_eq!(stats.plugins[0].health, PluginHealth::Healthy);
    }

    #[tokio::test]
    async fn configured_task_drain_timeout_degrades_and_continues_shutdown() {
        let started = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let (release_tx, release_rx) = async_channel::bounded(1);
        let client = complete_builder()
            .await
            .with_plugin_host_config(
                PluginHostConfig::new()
                    .with_callback_timeout(Duration::from_secs(1))
                    .with_task_drain_timeout(Duration::from_millis(10)),
            )
            .with_plugin(TimedDrainPlugin {
                started: Arc::clone(&started),
                finished: Arc::clone(&finished),
                release_tx,
                release_rx,
            })
            .build()
            .await
            .expect("timed drain plugin")
            .into_client();
        wait_for_flag(&started).await;

        let _ = client.shutdown().await;
        wait_for_flag(&finished).await;
        let stats = client.plugin_stats().expect("timed drain stats");
        assert_eq!(stats.plugins[0].task_drain_timeouts, 1);
        assert_eq!(stats.plugins[0].health, PluginHealth::Degraded);
        assert_eq!(stats.plugins[0].state, PluginState::Stopped);
    }

    #[tokio::test]
    async fn tracker_tracks_leases_and_signals_when_the_last_one_drains() {
        let tracker = TaskTracker::new();
        let signal = tracker.completion_signal();
        let leases: Vec<_> = (0..3)
            .map(|_| tracker.register().expect("open tracker must register"))
            .collect();
        assert_eq!(tracker.active(), 3);

        tracker.close();
        assert!(matches!(
            tracker.register(),
            Err(PluginResourceError::ShuttingDown)
        ));
        assert!(!signal.is_fired(), "leases are still outstanding");

        drop(leases);
        assert_eq!(tracker.active(), 0);
        tokio::time::timeout(Duration::from_secs(1), wait_for_shutdown(&signal))
            .await
            .expect("draining the last lease must signal completion");
    }

    /// The guarantee that decides the packed layout: once `close()` has
    /// returned, no further lease is handed out. Raced, because the failure
    /// mode is a check-then-increment window a serial test cannot open.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn tracker_close_wins_against_concurrent_register() {
        for _ in 0..64 {
            let tracker = TaskTracker::new();
            let start = Arc::new(Barrier::new(5));
            // Published by the closer the instant `close()` returns. Read
            // BEFORE each attempt: seeing it set means close already returned,
            // so a registration that then succeeds is a violation on its own,
            // with no shared count to launder it.
            let closed = Arc::new(AtomicBool::new(false));

            let registrars: Vec<_> = (0..4)
                .map(|_| {
                    let tracker = Arc::clone(&tracker);
                    let start = Arc::clone(&start);
                    let closed = Arc::clone(&closed);
                    std::thread::spawn(move || {
                        start.wait();
                        let mut late = 0usize;
                        // The leases are handed back rather than dropped here,
                        // so the count the closer sampled stays comparable.
                        let leases: Vec<_> = std::iter::from_fn(|| {
                            let seen_closed = closed.load(Ordering::SeqCst);
                            let lease = tracker.register().ok()?;
                            if seen_closed {
                                late += 1;
                            }
                            Some(lease)
                        })
                        .take(256)
                        .collect();
                        (leases, late)
                    })
                })
                .collect();

            start.wait();
            tracker.close();
            // Sampled before the flag is published, so the two nets abut: a
            // grant later than this sample is caught by the count, an earlier
            // one by a racer that already saw the flag. Only a grant between
            // close() returning and this single load escapes both.
            let after_close = tracker.active();
            closed.store(true, Ordering::SeqCst);

            let results: Vec<_> = registrars
                .into_iter()
                .map(|t| t.join().expect("registrar thread"))
                .collect();
            let granted: usize = results.iter().map(|(leases, _)| leases.len()).sum();
            let late: usize = results.iter().map(|(_, late)| late).sum();
            assert_eq!(late, 0, "register granted a lease after close() returned");
            assert_eq!(
                granted, after_close,
                "register granted a lease after close() returned"
            );
        }
    }

    /// Dropping the lock lets `close` and the last `TaskLease::drop` both reach
    /// the idle edge, so the notification can fire twice. What matters is that
    /// it is a double notification and not a double observation: every
    /// subscriber, early or late, still sees one sticky completion.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn tracker_idle_notification_survives_a_close_drop_race() {
        for _ in 0..64 {
            let tracker = TaskTracker::new();
            let lease = tracker.register().expect("open tracker must register");
            let early = tracker.completion_signal();
            let start = Arc::new(Barrier::new(2));

            let closer = {
                let tracker = Arc::clone(&tracker);
                let start = Arc::clone(&start);
                std::thread::spawn(move || {
                    start.wait();
                    tracker.close();
                })
            };
            let dropper = {
                let start = Arc::clone(&start);
                std::thread::spawn(move || {
                    start.wait();
                    drop(lease);
                })
            };
            closer.join().expect("closer thread");
            dropper.join().expect("dropper thread");

            assert_eq!(tracker.active(), 0);
            let late = tracker.completion_signal();
            for signal in [early, late] {
                tokio::time::timeout(Duration::from_secs(1), wait_for_shutdown(&signal))
                    .await
                    .expect("idle must be signalled whichever side got there first");
            }
        }
    }

    /// The idempotence the racing notification rests on, asserted directly:
    /// a repeated notify is invisible to subscribers taken before or after it.
    #[tokio::test]
    async fn tracker_idle_notification_is_idempotent() {
        let tracker = TaskTracker::new();
        let early = tracker.completion_signal();
        tracker.idle.notify();
        tracker.idle.notify();
        let late = tracker.completion_signal();

        for signal in [early, late] {
            assert!(signal.is_fired());
            tokio::time::timeout(Duration::from_secs(1), wait_for_shutdown(&signal))
                .await
                .expect("a repeated notify must not strand a subscriber");
        }
    }

    #[tokio::test]
    async fn tracker_reports_capacity_exceeded_at_saturation() {
        let tracker = TaskTracker::new();
        tracker
            .state
            .store(usize::MAX & !TRACKER_CLOSED, Ordering::Relaxed);
        assert!(matches!(
            tracker.register(),
            Err(PluginResourceError::TaskCapacityExceeded)
        ));
        assert_eq!(
            tracker.state.load(Ordering::Relaxed) & TRACKER_CLOSED,
            0,
            "a refused registration must not corrupt the closed flag"
        );

        // Closed still outranks saturation, as it did when both lived under
        // the lock.
        tracker.state.store(usize::MAX, Ordering::Relaxed);
        assert!(matches!(
            tracker.register(),
            Err(PluginResourceError::ShuttingDown)
        ));
    }

    #[tokio::test]
    async fn connection_scoped_tasks_stop_when_the_generation_is_cancelled() {
        let scope = ConnectionScope::new(77);
        let task_dropped = Arc::new(AtomicBool::new(false));
        let tasks = PluginConnectionTasks {
            runtime: Arc::new(TokioRuntime),
            scope: scope.clone(),
            tracker: TaskTracker::new(),
            diagnostics: PluginDiagnostics::new(),
            plugin_id: Arc::from("connection-task-test"),
        };
        let guard = DropFlag(task_dropped.clone());
        tasks
            .spawn(async move {
                let _guard = guard;
                futures::future::pending::<()>().await;
            })
            .expect("open connection scope");

        scope.cancel();
        tokio::time::timeout(Duration::from_secs(1), async {
            while !task_dropped.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("connection cancellation stopped the scoped task");
        assert!(matches!(
            tasks.spawn(async {}),
            Err(PluginResourceError::ShuttingDown)
        ));
    }

    #[tokio::test]
    async fn spawned_task_panics_are_isolated_and_degrade_health() {
        let diagnostics = PluginDiagnostics::new();
        let plugin_id: Arc<str> = Arc::from("panicking-task-test");
        let resources = PluginResources::new();
        diagnostics.attach_resources(&resources);
        resources.activate();
        let install_tasks = PluginTasks {
            runtime: Arc::new(TokioRuntime),
            resources: resources.clone(),
            diagnostics: diagnostics.clone(),
            plugin_id: plugin_id.clone(),
        };
        install_tasks
            .spawn(async { panic!("injected install task panic") })
            .expect("spawn install task");

        tokio::time::timeout(Duration::from_secs(1), async {
            while diagnostics.task_panics.load(Ordering::Relaxed) < 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("install task panic was not recorded");
        assert_eq!(resources.install_tasks.active(), 0);

        let connection_scope = ConnectionScope::new(101);
        let connection_tracker = TaskTracker::new();
        let connection_tasks = PluginConnectionTasks {
            runtime: Arc::new(TokioRuntime),
            scope: connection_scope,
            tracker: connection_tracker.clone(),
            diagnostics: diagnostics.clone(),
            plugin_id: plugin_id.clone(),
        };
        connection_tasks
            .spawn(async { panic!("injected connection task panic") })
            .expect("spawn connection task");

        tokio::time::timeout(Duration::from_secs(1), async {
            while diagnostics.task_panics.load(Ordering::Relaxed) < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("connection task panic was not recorded");
        assert_eq!(connection_tracker.active(), 0);

        let cancellation_scope = ConnectionScope::new(102);
        let cancellation_tracker = TaskTracker::new();
        let cancellation_tasks = PluginConnectionTasks {
            runtime: Arc::new(TokioRuntime),
            scope: cancellation_scope.clone(),
            tracker: cancellation_tracker.clone(),
            diagnostics: diagnostics.clone(),
            plugin_id,
        };
        cancellation_tasks
            .spawn(PendingDropPanic)
            .expect("spawn cancellation task");
        cancellation_scope.cancel();

        tokio::time::timeout(Duration::from_secs(1), async {
            while diagnostics.task_panics.load(Ordering::Relaxed) < 3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("task cancellation panic was not recorded");
        assert_eq!(cancellation_tracker.active(), 0);

        let stats = diagnostics.snapshot("panicking-task-test", false, None);
        assert_eq!(stats.task_panics, 3);
        assert_eq!(stats.health, PluginHealth::Degraded);
        resources.close();
    }

    #[tokio::test]
    async fn task_sleeps_return_when_their_owner_is_cancelled() {
        let resources = PluginResources::new();
        resources.activate();
        let install_tasks = PluginTasks {
            runtime: Arc::new(TokioRuntime),
            resources: resources.clone(),
            diagnostics: PluginDiagnostics::new(),
            plugin_id: Arc::from("install-sleep-test"),
        };
        let install_sleeper =
            tokio::spawn(async move { install_tasks.sleep(Duration::from_secs(60)).await });
        tokio::task::yield_now().await;
        resources.close();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), install_sleeper)
                .await
                .expect("install sleep cancellation")
                .expect("install sleeper task"),
            Err(PluginResourceError::ShuttingDown)
        );

        let scope = ConnectionScope::new(91);
        let connection_tasks = PluginConnectionTasks {
            runtime: Arc::new(TokioRuntime),
            scope: scope.clone(),
            tracker: TaskTracker::new(),
            diagnostics: PluginDiagnostics::new(),
            plugin_id: Arc::from("connection-sleep-test"),
        };
        let connection_sleeper =
            tokio::spawn(async move { connection_tasks.sleep(Duration::from_secs(60)).await });
        tokio::task::yield_now().await;
        scope.cancel();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), connection_sleeper)
                .await
                .expect("connection sleep cancellation")
                .expect("connection sleeper task"),
            Err(PluginResourceError::ShuttingDown)
        );
    }

    struct UpstreamLifecycle {
        log: Log,
    }

    impl ClientLifecycle for UpstreamLifecycle {
        fn install(&self, _client: Weak<Client>) -> BoxFuture<'_, Result<(), LifecycleError>> {
            let log = self.log.clone();
            Box::pin(async move {
                record(&log, "install:upstream");
                Ok(())
            })
        }

        fn shutdown(&self) -> BoxFuture<'_, Result<(), LifecycleError>> {
            let log = self.log.clone();
            Box::pin(async move {
                record(&log, "shutdown:upstream");
                Ok(())
            })
        }
    }

    struct FailingReadyLifecycle;

    impl ClientLifecycle for FailingReadyLifecycle {
        fn on_ready(&self, _scope: ConnectionScope) -> BoxFuture<'_, Result<(), LifecycleError>> {
            Box::pin(async { Err("injected upstream ready failure".into()) })
        }
    }

    struct ReadyPlugin<const MARKER: u8> {
        id: &'static str,
        dependency: Option<&'static str>,
        log: Log,
        stalls: bool,
    }

    impl<const MARKER: u8> ClientPlugin for ReadyPlugin<MARKER> {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            let manifest = PluginManifest::new(self.id, "0.1.0");
            match self.dependency {
                Some(dependency) => manifest.with_dependency(dependency),
                None => manifest,
            }
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async { Ok(Arc::new(())) })
        }

        fn on_ready(&self, _scope: PluginConnectionScope) -> BoxFuture<'_, PluginResult<()>> {
            let id = self.id;
            let log = self.log.clone();
            let stalls = self.stalls;
            Box::pin(async move {
                record(&log, format!("ready:{id}"));
                if stalls {
                    futures::future::pending::<()>().await;
                }
                Ok(())
            })
        }
    }

    struct DropPanickingReadyPlugin {
        log: Log,
    }

    struct DropPanickingPendingFuture;

    impl Future for DropPanickingPendingFuture {
        type Output = PluginResult<()>;

        fn poll(
            self: Pin<&mut Self>,
            _context: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            std::task::Poll::Pending
        }
    }

    impl Drop for DropPanickingPendingFuture {
        fn drop(&mut self) {
            panic!("injected callback cancellation panic");
        }
    }

    impl ClientPlugin for DropPanickingReadyPlugin {
        type Api = ();

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("drop-panicking-ready", "0.1.0")
        }

        fn install(&self, _context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async { Ok(Arc::new(())) })
        }

        fn on_ready(&self, _scope: PluginConnectionScope) -> BoxFuture<'_, PluginResult<()>> {
            record(&self.log, "ready:drop-panicking-ready");
            Box::pin(DropPanickingPendingFuture)
        }
    }

    #[tokio::test]
    async fn upstream_ready_failure_does_not_suppress_plugins() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let client = complete_builder()
            .await
            .with_lifecycle(FailingReadyLifecycle)
            .with_plugin(ReadyPlugin::<1> {
                id: "ready-probe",
                dependency: None,
                log: log.clone(),
                stalls: false,
            })
            .build()
            .await
            .expect("ready probe client")
            .into_client();

        let result = client
            .plugin_host
            .as_ref()
            .expect("plugin host")
            .on_ready(ConnectionScope::new(91))
            .await;
        assert!(result.is_err());
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec!["ready:ready-probe"]
        );
        let stats = client.plugin_stats().expect("plugin host stats");
        assert_eq!(stats.health, PluginHealth::Degraded);
        assert_eq!(stats.upstream_callback_failures, 1);
        assert_eq!(stats.upstream_callback_timeouts, 0);
        assert_eq!(stats.plugins[0].health, PluginHealth::Healthy);
        let _ = client.shutdown().await;
    }

    #[tokio::test]
    async fn timed_out_plugin_callback_does_not_suppress_following_plugins() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let plan = PluginPlan::prepare(vec![
            PluginRegistration::new(ReadyPlugin::<2> {
                id: "stalling-ready",
                dependency: None,
                log: log.clone(),
                stalls: true,
            }),
            PluginRegistration::new(ReadyPlugin::<3> {
                id: "following-ready",
                dependency: Some("stalling-ready"),
                log: log.clone(),
                stalls: false,
            }),
        ])
        .expect("valid callback plan")
        .expect("non-empty callback plan");
        let host = PluginHost::new_with_callback_timeout(plan, None, Duration::from_millis(10));
        let client = complete_builder()
            .await
            .with_lifecycle_arc(host.clone())
            .build()
            .await
            .expect("callback timeout client")
            .into_client();

        let result = host.on_ready(ConnectionScope::new(92)).await;
        assert!(result.is_err());
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec!["ready:stalling-ready", "ready:following-ready"]
        );
        let stats = host.stats();
        assert_eq!(stats.health, PluginHealth::Degraded);
        let stalling = stats
            .plugins
            .iter()
            .find(|plugin| plugin.plugin_id == "stalling-ready")
            .expect("stalling plugin stats");
        assert_eq!(stalling.health, PluginHealth::Degraded);
        assert_eq!(stalling.callback_timeouts, 1);
        assert_eq!(stalling.callback_failures, 0);
        let following = stats
            .plugins
            .iter()
            .find(|plugin| plugin.plugin_id == "following-ready")
            .expect("following plugin stats");
        assert_eq!(following.health, PluginHealth::Healthy);
        assert_eq!(following.callbacks_completed, 1);
        let _ = client.shutdown().await;
    }

    #[tokio::test]
    async fn panicking_timeout_cancellation_does_not_suppress_following_plugins() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let plan = PluginPlan::prepare(vec![
            PluginRegistration::new(DropPanickingReadyPlugin { log: log.clone() }),
            PluginRegistration::new(ReadyPlugin::<4> {
                id: "following-drop-panic",
                dependency: Some("drop-panicking-ready"),
                log: log.clone(),
                stalls: false,
            }),
        ])
        .expect("valid callback plan")
        .expect("non-empty callback plan");
        let host = PluginHost::new_with_callback_timeout(plan, None, Duration::from_millis(10));
        let client = complete_builder()
            .await
            .with_lifecycle_arc(host.clone())
            .build()
            .await
            .expect("callback cancellation client")
            .into_client();

        let result = host.on_ready(ConnectionScope::new(93)).await;
        assert!(result.is_err());
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec!["ready:drop-panicking-ready", "ready:following-drop-panic"]
        );
        let stats = host.stats();
        let panicking = stats
            .plugins
            .iter()
            .find(|plugin| plugin.plugin_id == "drop-panicking-ready")
            .expect("drop-panicking plugin stats");
        assert_eq!(panicking.health, PluginHealth::Degraded);
        assert_eq!(panicking.callback_timeouts, 1);
        assert_eq!(panicking.callback_failures, 1);
        let following = stats
            .plugins
            .iter()
            .find(|plugin| plugin.plugin_id == "following-drop-panic")
            .expect("following plugin stats");
        assert_eq!(following.health, PluginHealth::Healthy);
        assert_eq!(following.callbacks_completed, 1);
        let _ = client.shutdown().await;
    }

    #[tokio::test]
    async fn composes_existing_lifecycle_outside_plugin_lifo_order() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let build = complete_builder()
            .await
            .with_lifecycle(UpstreamLifecycle { log: log.clone() })
            .with_plugin(FoundationPlugin { log: log.clone() })
            .build()
            .await
            .expect("composed lifecycle");
        let client = build.into_client();
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec!["install:upstream", "install:foundation"]
        );

        let _ = client.shutdown().await;
        assert_eq!(
            *log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![
                "install:upstream",
                "install:foundation",
                "shutdown:foundation",
                "shutdown:upstream"
            ]
        );
    }

    struct NoopEventHandler;

    impl EventHandler for NoopEventHandler {
        fn handle_event(&self, _event: Arc<wacore::types::events::Event>) {}
    }

    struct EventSubscriptionPlugin;

    struct PanickingDropEventHandler;

    impl EventHandler for PanickingDropEventHandler {
        fn handle_event(&self, _event: Arc<wacore::types::events::Event>) {}
    }

    impl Drop for PanickingDropEventHandler {
        fn drop(&mut self) {
            panic!("injected event handler drop panic");
        }
    }

    struct PanickingCoreEventHandler;

    impl EventHandler for PanickingCoreEventHandler {
        fn handle_event(&self, _event: Arc<wacore::types::events::Event>) {
            panic!("injected core-event handler panic");
        }
    }

    struct PanickingCoreEventPlugin;

    impl ClientPlugin for PanickingCoreEventPlugin {
        type Api = PluginCoreEventSubscription;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("panicking-core-event", "0.1.0")
                .with_capability(PluginCapability::CoreEvents)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async move {
                let subscription = context
                    .core_events()
                    .ok_or("core events capability missing")?
                    .subscribe(
                        EventInterest::of(&[EventKind::Connected]),
                        Arc::new(PanickingCoreEventHandler),
                    )?;
                Ok(Arc::new(subscription))
            })
        }
    }

    struct PanickingSubscriptionPlugin;

    impl ClientPlugin for PanickingSubscriptionPlugin {
        type Api = PluginCoreEventSubscription;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("panicking-subscription", "0.1.0")
                .with_capability(PluginCapability::CoreEvents)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async move {
                let subscription = context
                    .core_events()
                    .ok_or("core events capability missing")?
                    .subscribe(
                        EventInterest::of(&[EventKind::Connected]),
                        Arc::new(PanickingDropEventHandler),
                    )?;
                Ok(Arc::new(subscription))
            })
        }
    }

    struct ShutdownSignalPlugin;

    impl ClientPlugin for ShutdownSignalPlugin {
        type Api = ShutdownSignal;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("shutdown-signal", "0.1.0").with_capability(PluginCapability::Tasks)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async move {
                context
                    .tasks()
                    .map(PluginTasks::shutdown_signal)
                    .map(Arc::new)
                    .ok_or_else(|| -> PluginError { "tasks capability missing".into() })
            })
        }
    }

    struct ShutdownSignalLifecycle(Arc<AtomicBool>);

    impl ClientLifecycle for ShutdownSignalLifecycle {
        fn signal_shutdown(&self) {
            self.0.store(true, Ordering::Release);
        }
    }

    impl ClientPlugin for EventSubscriptionPlugin {
        type Api = PluginCoreEventSubscription;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("event-subscription", "0.1.0")
                .with_capability(PluginCapability::CoreEvents)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async move {
                let subscription = context
                    .core_events()
                    .ok_or("core events capability missing")?
                    .subscribe(
                        EventInterest::of(&[EventKind::Connected, EventKind::RawNode]),
                        Arc::new(NoopEventHandler),
                    )?;
                Ok(Arc::new(subscription))
            })
        }
    }

    struct ReentrantSubscriptionHandler {
        events: PluginCoreEvents,
    }

    impl EventHandler for ReentrantSubscriptionHandler {
        fn handle_event(&self, _event: Arc<wacore::types::events::Event>) {}
    }

    impl Drop for ReentrantSubscriptionHandler {
        fn drop(&mut self) {
            let _ = self.events.subscribe(
                EventInterest::of(&[EventKind::Connected]),
                Arc::new(NoopEventHandler),
            );
        }
    }

    struct ReentrantSubscriptionPlugin;

    struct ReentrantSubscriptionApi {
        events: PluginCoreEvents,
        _subscription: PluginCoreEventSubscription,
    }

    impl ClientPlugin for ReentrantSubscriptionPlugin {
        type Api = ReentrantSubscriptionApi;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("reentrant-subscription", "0.1.0")
                .with_capability(PluginCapability::CoreEvents)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async move {
                let events = context
                    .core_events()
                    .cloned()
                    .ok_or("core events capability missing")?;
                let subscription = events.subscribe(
                    EventInterest::of(&[EventKind::Connected]),
                    Arc::new(ReentrantSubscriptionHandler {
                        events: events.clone(),
                    }),
                )?;
                Ok(Arc::new(ReentrantSubscriptionApi {
                    events,
                    _subscription: subscription,
                }))
            })
        }
    }

    #[tokio::test]
    async fn shutdown_removes_plugin_event_subscriptions_and_raw_lease() {
        let build = complete_builder()
            .await
            .with_plugin(EventSubscriptionPlugin)
            .build()
            .await
            .expect("event subscription plugin");
        let client = build.into_client();
        assert!(client.core.event_bus.has_handler_for(EventKind::Connected));
        assert!(client.raw_node_forwarding_enabled());

        let _ = client.shutdown().await;
        assert!(!client.core.event_bus.has_handler_for(EventKind::Connected));
        assert!(!client.raw_node_forwarding_enabled());
    }

    // --- stanza interception ---------------------------------------------

    /// Claims `<vendor:thing>` and records what it was offered.
    struct RecordingInterceptor {
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl StanzaInterceptor for RecordingInterceptor {
        fn intercept(&self, node: &OwnedNodeRef) -> Interception {
            self.seen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(node.tag().to_string());
            if node.tag() == "vendor:thing" || node.tag() == "receipt" {
                Interception::Handled
            } else {
                Interception::Pass
            }
        }
    }

    struct InterceptingPlugin;

    struct InterceptingApi {
        seen: Arc<Mutex<Vec<String>>>,
        registration: PluginInterceptorRegistration,
        /// A cloned capability handle, which plugin APIs are meant to keep.
        interception: PluginStanzaInterception,
    }

    impl ClientPlugin for InterceptingPlugin {
        type Api = InterceptingApi;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("intercepting", "0.1.0")
                .with_capability(PluginCapability::StanzaInterception)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async move {
                let seen = Arc::new(Mutex::new(Vec::new()));
                let interception = context
                    .stanza_interception()
                    .ok_or("interception capability missing")?
                    .clone();
                let registration = interception.register(Arc::new(RecordingInterceptor {
                    seen: Arc::clone(&seen),
                }))?;
                Ok(Arc::new(InterceptingApi {
                    seen,
                    registration,
                    interception,
                }))
            })
        }
    }

    struct PanickingInterceptor;

    impl StanzaInterceptor for PanickingInterceptor {
        fn intercept(&self, _node: &OwnedNodeRef) -> Interception {
            panic!("injected stanza interceptor panic");
        }
    }

    struct PanickingInterceptorPlugin;

    impl ClientPlugin for PanickingInterceptorPlugin {
        type Api = PluginInterceptorRegistration;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("panicking-interceptor", "0.1.0")
                .with_capability(PluginCapability::StanzaInterception)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async move {
                let registration = context
                    .stanza_interception()
                    .ok_or("interception capability missing")?
                    .register(Arc::new(PanickingInterceptor))?;
                Ok(Arc::new(registration))
            })
        }
    }

    fn stanza(tag: &'static str) -> Arc<OwnedNodeRef> {
        crate::test_utils::node_to_owned_ref(&wacore_binary::builder::NodeBuilder::new(tag).build())
    }

    #[tokio::test]
    async fn a_plugin_without_the_capability_gets_no_handle() {
        let client = complete_builder()
            .await
            .with_plugin(EventSubscriptionPlugin)
            .build()
            .await
            .expect("event subscription plugin")
            .into_client();
        assert!(
            !client.has_stanza_interceptors(),
            "a plugin that did not ask cannot intercept"
        );
    }

    #[tokio::test]
    async fn a_plugin_interceptor_claims_the_stanzas_it_recognizes() {
        let client = complete_builder()
            .await
            .with_plugin(InterceptingPlugin)
            .build()
            .await
            .expect("intercepting plugin")
            .into_client();
        let api = client
            .plugin::<InterceptingPlugin>()
            .expect("interception API");
        assert!(client.has_stanza_interceptors());
        assert!(api.registration.is_active());

        for tag in ["ib", "vendor:thing"] {
            client.process_node(stanza(tag)).await;
        }
        assert_eq!(
            *api.seen.lock().expect("recorder lock"),
            ["ib", "vendor:thing"],
            "offered both; only the second was claimed"
        );

        let stats = client.plugin_stats().expect("plugin stats");
        let plugin = stats.plugins.first().expect("plugin stats entry");
        assert_eq!(plugin.stanza_interceptors, 1);
        assert_eq!(plugin.stanza_interception_panics, 0);
        assert_eq!(plugin.health, PluginHealth::Healthy);
        assert_eq!(
            client.memory_report().await.plugin_stanza_interceptors,
            1,
            "a retained registration is attributable, like every other one"
        );
    }

    #[tokio::test]
    async fn a_plugin_claim_actually_suppresses_the_built_in_handler() {
        // The claim has to reach the client, not just be recorded. A <receipt>
        // is modelled by the built-in pipeline and dispatches an event, so the
        // absence of that event is what proves the decision was honoured.
        use wacore::types::events::ChannelEventHandler;
        let client = complete_builder()
            .await
            .with_plugin(InterceptingPlugin)
            .build()
            .await
            .expect("intercepting plugin")
            .into_client();
        let api = client
            .plugin::<InterceptingPlugin>()
            .expect("interception API");
        let (handler, events) = ChannelEventHandler::new();
        client.subscribe_handler(handler).detach();

        client
            .process_node(crate::test_utils::node_to_owned_ref(
                &wacore_binary::builder::NodeBuilder::new("receipt")
                    .attr("from", "5511999998888@s.whatsapp.net")
                    .attr("id", "RCPT-PLUGIN")
                    .build(),
            ))
            .await;

        assert_eq!(api.seen.lock().expect("recorder lock").len(), 1, "it ran");
        assert!(
            events.try_recv().is_err(),
            "the built-in receipt handler must not have dispatched"
        );

        // Unclaimed, the same stanza still reaches the built-in handler, so the
        // assertion above is about the claim and not about the harness.
        api.registration.unregister();
        client
            .process_node(crate::test_utils::node_to_owned_ref(
                &wacore_binary::builder::NodeBuilder::new("receipt")
                    .attr("from", "5511999998888@s.whatsapp.net")
                    .attr("id", "RCPT-PLUGIN-2")
                    .build(),
            ))
            .await;
        assert!(events.try_recv().is_ok(), "dispatched without the claim");
    }

    #[tokio::test]
    async fn a_panicking_plugin_interceptor_passes_instead_of_unwinding() {
        // The read loop calls this directly, so an unwind would take the
        // connection with it. Passing leaves the stanza with the client, which
        // is what would have happened without the plugin at all.
        let client = complete_builder()
            .await
            .with_plugin(PanickingInterceptorPlugin)
            .build()
            .await
            .expect("panicking interceptor plugin")
            .into_client();

        client.process_node(stanza("receipt")).await;

        let stats = client.plugin_stats().expect("plugin stats");
        let plugin = stats.plugins.first().expect("plugin stats entry");
        assert_eq!(plugin.stanza_interception_panics, 1);
        assert_eq!(
            plugin.health,
            PluginHealth::Degraded,
            "a panicking interceptor is not a healthy plugin"
        );
    }

    #[tokio::test]
    async fn dropping_the_registration_unregisters_the_interceptor() {
        let client = complete_builder()
            .await
            .with_plugin(InterceptingPlugin)
            .build()
            .await
            .expect("intercepting plugin")
            .into_client();
        let api = client
            .plugin::<InterceptingPlugin>()
            .expect("interception API");

        assert!(api.registration.unregister());
        assert!(!api.registration.is_active());
        assert!(!api.registration.unregister(), "idempotent");
        assert!(!client.has_stanza_interceptors());

        client.process_node(stanza("vendor:thing")).await;
        assert!(
            api.seen.lock().expect("recorder lock").is_empty(),
            "an unregistered interceptor is offered nothing"
        );
        assert_eq!(
            client
                .plugin_stats()
                .expect("plugin stats")
                .plugins
                .first()
                .expect("plugin stats entry")
                .stanza_interceptors,
            0
        );
    }

    #[tokio::test]
    async fn dropping_a_second_registration_removes_only_that_one() {
        // `unregister()` is the explicit path; `Drop` is the one a plugin gets
        // by forgetting the token, and it is the one that has to work.
        let client = complete_builder()
            .await
            .with_plugin(InterceptingPlugin)
            .build()
            .await
            .expect("intercepting plugin")
            .into_client();
        let api = client
            .plugin::<InterceptingPlugin>()
            .expect("interception API");

        let extra = api
            .interception
            .register(Arc::new(RecordingInterceptor {
                seen: Arc::new(Mutex::new(Vec::new())),
            }))
            .expect("a second interceptor");
        assert_eq!(active_interceptors(&client), 2);

        drop(extra);
        assert_eq!(
            active_interceptors(&client),
            1,
            "dropping the token removed its own registration and no other"
        );
        assert!(api.registration.is_active());
        assert!(client.has_stanza_interceptors());
    }

    fn active_interceptors(client: &Arc<Client>) -> u64 {
        client
            .plugin_stats()
            .expect("plugin stats")
            .plugins
            .first()
            .expect("plugin stats entry")
            .stanza_interceptors
    }

    #[tokio::test]
    async fn shutdown_invalidates_a_retained_registration() {
        // The plugin API holds the token, so nothing else would drop it. A
        // client that is shutting down must not still be asking a plugin what
        // to do with its stanzas.
        let client = complete_builder()
            .await
            .with_plugin(InterceptingPlugin)
            .build()
            .await
            .expect("intercepting plugin")
            .into_client();
        let api = client
            .plugin::<InterceptingPlugin>()
            .expect("interception API");

        let _ = client.shutdown().await;
        assert!(!api.registration.is_active());
        assert!(!client.has_stanza_interceptors());
    }

    #[tokio::test]
    async fn registering_after_shutdown_is_refused() {
        let client = complete_builder()
            .await
            .with_plugin(InterceptingPlugin)
            .build()
            .await
            .expect("intercepting plugin")
            .into_client();
        let api = client
            .plugin::<InterceptingPlugin>()
            .expect("interception API");

        let _ = client.shutdown().await;
        assert!(matches!(
            api.interception.register(Arc::new(PanickingInterceptor)),
            Err(PluginResourceError::ShuttingDown)
        ));
        assert!(!client.has_stanza_interceptors());
    }

    #[tokio::test]
    async fn each_gated_kind_holds_its_own_lease() {
        // Subscribing to a gated kind is not enough on its own: the client only
        // produces those events while a lease is held, so a subscription that
        // acquired the wrong one would deliver nothing and look correct.
        let client = complete_builder()
            .await
            .with_plugin(EventSubscriptionPlugin)
            .build()
            .await
            .expect("event subscription plugin")
            .into_client();
        let subscription = client
            .plugin::<EventSubscriptionPlugin>()
            .expect("subscription API");

        assert!(
            subscription
                .update_interest(EventInterest::of(&[EventKind::DecryptedPayload]))
                .expect("interest update")
        );
        assert!(client.decrypted_payload_forwarding_enabled());
        assert!(
            !client.raw_node_forwarding_enabled(),
            "the kind that is no longer wanted releases its own lease"
        );
        assert!(
            !client.enc_decrypt_failed_forwarding_enabled(),
            "the success half of a decrypt must not turn on the failure half"
        );

        // All at once, then each removed on its own.
        assert!(
            subscription
                .update_interest(EventInterest::of(&[
                    EventKind::RawNode,
                    EventKind::DecryptedPayload,
                    EventKind::SentFrame,
                    EventKind::EncDecryptFailed,
                ]))
                .expect("interest update")
        );
        assert!(client.raw_node_forwarding_enabled());
        assert!(client.decrypted_payload_forwarding_enabled());
        assert!(client.sent_frame_forwarding_enabled());
        assert!(client.enc_decrypt_failed_forwarding_enabled());

        assert!(
            subscription
                .update_interest(EventInterest::of(&[EventKind::RawNode]))
                .expect("interest update")
        );
        assert!(client.raw_node_forwarding_enabled(), "kept");
        assert!(!client.decrypted_payload_forwarding_enabled(), "released");
        assert!(!client.sent_frame_forwarding_enabled(), "released");
        assert!(!client.enc_decrypt_failed_forwarding_enabled(), "released");

        assert!(
            subscription
                .update_interest(EventInterest::of(&[EventKind::SentFrame]))
                .expect("interest update")
        );
        assert!(client.sent_frame_forwarding_enabled());
        assert!(!client.raw_node_forwarding_enabled(), "released");

        assert!(
            subscription
                .update_interest(EventInterest::of(&[EventKind::EncDecryptFailed]))
                .expect("interest update")
        );
        assert!(client.enc_decrypt_failed_forwarding_enabled());
        assert!(!client.sent_frame_forwarding_enabled(), "released");
        assert!(
            !client.decrypted_payload_forwarding_enabled(),
            "and the failure half must not drag the success half back in"
        );

        assert!(subscription.unsubscribe());
        assert!(!client.raw_node_forwarding_enabled());
        assert!(!client.decrypted_payload_forwarding_enabled());
        assert!(!client.sent_frame_forwarding_enabled());
        assert!(!client.enc_decrypt_failed_forwarding_enabled());
    }

    #[tokio::test]
    async fn plugin_subscription_updates_interest_and_can_unsubscribe_early() {
        let client = complete_builder()
            .await
            .with_plugin(EventSubscriptionPlugin)
            .build()
            .await
            .expect("event subscription plugin")
            .into_client();
        let subscription = client
            .plugin::<EventSubscriptionPlugin>()
            .expect("subscription API");

        assert!(subscription.is_active());
        assert!(subscription.interest().wants(EventKind::RawNode));
        assert!(client.raw_node_forwarding_enabled());
        assert!(
            subscription
                .update_interest(EventInterest::of(&[EventKind::Connected]))
                .expect("interest update")
        );
        assert!(!client.raw_node_forwarding_enabled());
        assert!(!subscription.interest().wants(EventKind::RawNode));
        assert!(client.core.event_bus.has_handler_for(EventKind::Connected));
        assert!(
            subscription
                .update_interest(EventInterest::of(&[EventKind::RawNode]))
                .expect("raw-node interest update")
        );
        assert!(client.raw_node_forwarding_enabled());
        assert!(!client.core.event_bus.has_handler_for(EventKind::Connected));

        assert!(subscription.unsubscribe());
        assert!(!subscription.is_active());
        assert!(!subscription.unsubscribe());
        assert!(!client.raw_node_forwarding_enabled());
        assert!(!client.core.event_bus.has_handler_for(EventKind::Connected));
        assert_eq!(
            client
                .plugin_stats()
                .expect("plugin stats")
                .plugins
                .first()
                .expect("plugin stats entry")
                .core_event_subscriptions,
            0
        );
        let _ = client.shutdown().await;
    }

    #[tokio::test]
    async fn dropped_plugin_subscriptions_leave_no_retained_registry_entries() {
        let client = complete_builder()
            .await
            .build()
            .await
            .expect("client")
            .into_client();
        let resources = PluginResources::new();
        resources.activate();
        let diagnostics = PluginDiagnostics::new();
        diagnostics.attach_resources(&resources);
        let events = PluginCoreEvents {
            client: Arc::downgrade(&client),
            resources: Arc::clone(&resources),
            plugin_id: Arc::from("subscription-churn"),
            diagnostics,
        };

        let subscriptions = (0..128)
            .map(|_| {
                events
                    .subscribe(
                        EventInterest::of(&[EventKind::Connected]),
                        Arc::new(NoopEventHandler),
                    )
                    .expect("subscription")
            })
            .collect::<Vec<_>>();
        let registrations = subscriptions
            .iter()
            .map(|subscription| Arc::downgrade(&subscription.inner))
            .collect::<Vec<_>>();
        assert_eq!(
            resources
                .subscriptions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len(),
            subscriptions.len()
        );

        drop(subscriptions);

        assert!(
            resources
                .subscriptions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty()
        );
        assert!(
            registrations
                .into_iter()
                .all(|registration| registration.upgrade().is_none())
        );
        assert_eq!(resources.stats().core_event_subscriptions, 0);
        let _ = client.shutdown().await;
    }

    #[tokio::test]
    async fn panicking_core_event_handler_is_isolated_and_degrades_only_its_plugin() {
        let client = complete_builder()
            .await
            .with_plugin(PanickingCoreEventPlugin)
            .with_plugin(ShutdownSignalPlugin)
            .build()
            .await
            .expect("panicking core-event client")
            .into_client();

        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            client
                .core
                .event_bus
                .dispatch(wacore::types::events::Event::Connected(
                    wacore::types::events::Connected::builder().build(),
                ));
        }));

        assert!(result.is_ok());
        let stats = client.plugin_stats().expect("plugin stats");
        assert_eq!(stats.health, PluginHealth::Degraded);
        let panicking = stats
            .plugins
            .iter()
            .find(|plugin| plugin.plugin_id == "panicking-core-event")
            .expect("panicking plugin stats");
        assert_eq!(panicking.health, PluginHealth::Degraded);
        assert_eq!(panicking.core_event_panics, 1);
        assert_eq!(panicking.core_events_delivered, 0);
        let unaffected = stats
            .plugins
            .iter()
            .find(|plugin| plugin.plugin_id == "shutdown-signal")
            .expect("unaffected plugin stats");
        assert_eq!(unaffected.health, PluginHealth::Healthy);
        let _ = client.shutdown().await;
    }

    #[test]
    fn delayed_plugin_handler_drop_is_isolated_and_counted() {
        let resources = PluginResources::new();
        let diagnostics = PluginDiagnostics::new();
        diagnostics.attach_resources(&resources);
        let handler = Arc::new(PluginCoreEventHandler {
            plugin_id: Arc::from("delayed-drop"),
            inner: Some(Arc::new(PanickingDropEventHandler)),
            resources: Arc::downgrade(&resources),
            diagnostics,
        });
        let delayed_snapshot = handler.clone();
        drop(handler);

        let result = std::panic::catch_unwind(AssertUnwindSafe(|| drop(delayed_snapshot)));

        assert!(result.is_ok());
        assert_eq!(resources.stats().teardown_panics, 1);
    }

    #[tokio::test]
    async fn panicking_handler_drop_does_not_strand_later_plugins_or_upstream() {
        let upstream_signalled = Arc::new(AtomicBool::new(false));
        let client = complete_builder()
            .await
            .with_lifecycle(ShutdownSignalLifecycle(upstream_signalled.clone()))
            .with_plugin(ShutdownSignalPlugin)
            .with_plugin(PanickingSubscriptionPlugin)
            .build()
            .await
            .expect("panicking subscription client")
            .into_client();
        let plugin_shutdown = client
            .plugin::<ShutdownSignalPlugin>()
            .expect("shutdown signal API");

        let result = std::panic::catch_unwind(AssertUnwindSafe(|| client.signal_shutdown_sync()));

        assert!(result.is_ok());
        assert!(plugin_shutdown.is_fired());
        assert!(upstream_signalled.load(Ordering::Acquire));
        let stats = client.plugin_stats().expect("plugin stats");
        let panicking = stats
            .plugins
            .iter()
            .find(|plugin| plugin.plugin_id == "panicking-subscription")
            .expect("panicking plugin stats");
        assert_eq!(panicking.health, PluginHealth::Degraded);
        assert_eq!(panicking.resource_teardown_panics, 1);
        let _ = client.shutdown().await;
    }

    #[tokio::test]
    async fn resource_close_drops_reentrant_handlers_outside_the_subscription_lock() {
        let client = complete_builder()
            .await
            .with_plugin(ReentrantSubscriptionPlugin)
            .build()
            .await
            .expect("reentrant subscription plugin")
            .into_client();
        let shutdown_client = client.clone();
        let (completed_tx, completed_rx) = std::sync::mpsc::sync_channel(1);
        let shutdown = std::thread::spawn(move || {
            shutdown_client.signal_shutdown_sync();
            let _ = completed_tx.send(());
        });

        completed_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("reentrant handler teardown must not deadlock");
        shutdown.join().expect("shutdown thread");
        let _ = client.shutdown().await;
    }

    #[tokio::test]
    async fn rejected_subscription_drops_reentrant_handler_outside_the_subscription_lock() {
        let client = complete_builder()
            .await
            .with_plugin(ReentrantSubscriptionPlugin)
            .build()
            .await
            .expect("reentrant subscription plugin")
            .into_client();
        let events = client
            .plugin::<ReentrantSubscriptionPlugin>()
            .expect("plugin event API");
        client.signal_shutdown_sync();

        let (completed_tx, completed_rx) = std::sync::mpsc::sync_channel(1);
        let subscribe_events = events.clone();
        let subscribe = std::thread::spawn(move || {
            let result = subscribe_events.events.subscribe(
                EventInterest::of(&[EventKind::Connected]),
                Arc::new(ReentrantSubscriptionHandler {
                    events: subscribe_events.events.clone(),
                }),
            );
            let _ = completed_tx.send(result);
        });

        let result = completed_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("rejected reentrant subscription must not deadlock");
        assert!(matches!(result, Err(PluginResourceError::ShuttingDown)));
        subscribe.join().expect("subscription thread");
        let _ = client.shutdown().await;
    }

    #[tokio::test]
    async fn synchronous_shutdown_closes_plugin_resources_with_live_client_refs() {
        let task_dropped = Arc::new(AtomicBool::new(false));
        let client = complete_builder()
            .await
            .with_plugin(RollbackPlugin {
                log: Arc::new(Mutex::new(Vec::new())),
                task_dropped: task_dropped.clone(),
                api_dropped: Arc::new(AtomicBool::new(false)),
            })
            .with_plugin(EventSubscriptionPlugin)
            .build()
            .await
            .expect("plugin resource client")
            .into_client();
        let retained_client = client.clone();

        client.signal_shutdown_sync();
        wait_for_flag(&task_dropped).await;

        assert!(!retained_client.raw_node_forwarding_enabled());
        assert!(
            !retained_client
                .core
                .event_bus
                .has_handler_for(EventKind::Connected)
        );
        let _ = retained_client.shutdown().await;
    }

    struct CapabilityProbe;

    impl ClientPlugin for CapabilityProbe {
        type Api = [bool; 5];

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("capability-probe", "0.1.0")
                .with_capability(PluginCapability::Messaging)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async move {
                Ok(Arc::new([
                    context.core_events().is_some(),
                    context.tasks().is_some(),
                    context.messaging().is_some(),
                    context.iq().is_some(),
                    context.plugin_events().is_some(),
                ]))
            })
        }
    }

    #[tokio::test]
    async fn context_exposes_only_declared_capabilities() {
        let build = complete_builder()
            .await
            .with_plugin(CapabilityProbe)
            .build()
            .await
            .expect("capability plugin");
        let client = build.into_client();
        assert_eq!(
            client.plugin::<CapabilityProbe>().as_deref(),
            Some(&[false, false, true, false, false])
        );
        assert!(client.plugin_event_router().is_none());
        let _ = client.shutdown().await;
    }

    struct PluginEventPublisher;

    impl ClientPlugin for PluginEventPublisher {
        type Api = PluginEvents;

        fn manifest(&self) -> PluginManifest {
            PluginManifest::new("event-publisher", "0.1.0")
                .with_capability(PluginCapability::PluginEvents)
        }

        fn install(&self, context: PluginContext) -> BoxFuture<'_, PluginResult<Arc<Self::Api>>> {
            Box::pin(async move {
                context
                    .plugin_events()
                    .cloned()
                    .map(Arc::new)
                    .ok_or_else(|| -> PluginError { "plugin events capability missing".into() })
            })
        }
    }

    #[tokio::test]
    async fn typed_plugin_api_publishes_only_to_exact_bounded_routes() {
        let client = complete_builder()
            .await
            .with_plugin(PluginEventPublisher)
            .with_plugin(CapabilityProbe)
            .build()
            .await
            .expect("plugin event publisher")
            .into_client();
        let publisher = client
            .plugin::<PluginEventPublisher>()
            .expect("typed publisher API");
        let router = client.plugin_event_router().expect("plugin event router");
        let tick = PluginEventTopic::new("tick").expect("valid topic");
        let silent_selector =
            PluginEventSelector::new("capability-probe", tick.clone()).expect("valid selector");
        assert!(matches!(
            router.subscribe(
                [silent_selector],
                PluginEventEndpointConfig::new(1, PluginEventOverflow::DropNewest),
            ),
            Err(PluginEventSubscribeError::UnknownPublisher { .. })
        ));
        let selector = publisher.selector(&tick);
        let subscription = router
            .subscribe(
                [selector.clone()],
                PluginEventEndpointConfig::new(1, PluginEventOverflow::DropNewest),
            )
            .expect("bounded event endpoint");

        assert!(publisher.has_subscribers(&tick));
        const TICK_PAYLOAD: &[u8] = br#"{"messages":1}"#;
        let generation = client.connection_generation.load(Ordering::Acquire);
        assert_eq!(
            publisher
                .publish(
                    &tick,
                    2,
                    PluginEventPayloadEncoding::Json,
                    Bytes::from_static(TICK_PAYLOAD),
                )
                .expect("publish tick"),
            PluginEventPublishReport {
                matched: 1,
                enqueued: 1,
                dropped: 0,
                closed: 0,
            }
        );
        let stats = client.plugin_stats().expect("plugin host stats");
        assert_eq!(stats.health, PluginHealth::Healthy);
        let publisher_stats = stats
            .plugins
            .iter()
            .find(|plugin| plugin.plugin_id == "event-publisher")
            .expect("publisher stats");
        assert_eq!(publisher_stats.state, PluginState::Active);
        assert_eq!(publisher_stats.events.expect("event stats").published, 1);
        let memory = client.memory_report().await;
        assert_eq!(memory.plugins, 2);
        assert_eq!(memory.plugin_event_endpoints, 1);
        assert_eq!(memory.plugin_event_endpoint_capacity, 1);
        assert_eq!(memory.plugin_event_queue.entries, 1);
        assert_eq!(
            memory.plugin_event_queue.bytes,
            u64::try_from(TICK_PAYLOAD.len()).expect("payload length")
        );
        assert!(memory.total_estimated_bytes() >= memory.plugin_event_queue.bytes);
        let event = subscription.recv().await.expect("routed tick");
        assert_eq!(&*event.plugin_id, "event-publisher");
        assert_eq!(event.topic, tick);
        assert_eq!(event.schema_version, 2);
        assert_eq!(event.payload_encoding, PluginEventPayloadEncoding::Json);
        assert_eq!(event.payload, Bytes::from_static(TICK_PAYLOAD));
        assert_eq!(event.connection_generation, generation);
        assert_eq!(event.sequence, 1);

        let next_generation = client.advance_generation_for_test(1, Ordering::SeqCst) + 1;
        publisher
            .publish(&tick, 2, PluginEventPayloadEncoding::Json, Bytes::new())
            .expect("publish after generation change");
        let event = subscription.recv().await.expect("next generation tick");
        assert_eq!(event.connection_generation, next_generation);
        assert_eq!(event.sequence, 2);

        let _ = client.shutdown().await;
        assert!(matches!(
            publisher.publish(&tick, 2, PluginEventPayloadEncoding::Json, Bytes::new(),),
            Err(PluginEventPublishError::Resource(
                PluginResourceError::ShuttingDown
            ))
        ));
        assert!(matches!(
            subscription.recv().await,
            Err(PluginEventReceiveError)
        ));
        assert!(matches!(
            router.subscribe(
                [selector],
                PluginEventEndpointConfig::new(1, PluginEventOverflow::DropNewest),
            ),
            Err(PluginEventSubscribeError::Closed)
        ));
        let stats = client.plugin_stats().expect("terminal plugin stats");
        assert_eq!(stats.health, PluginHealth::Degraded);
        let publisher_stats = stats
            .plugins
            .iter()
            .find(|plugin| plugin.plugin_id == "event-publisher")
            .expect("terminal publisher stats");
        assert_eq!(publisher_stats.state, PluginState::Stopped);
        assert_eq!(publisher_stats.health, PluginHealth::Degraded);
        assert_eq!(
            publisher_stats.events,
            Some(PluginEventPublisherStats {
                published: 2,
                publish_failures: 1,
                matched: 2,
                enqueued: 2,
                delivered: 2,
                dropped: 0,
                closed: 0,
            })
        );
        let router_stats = stats.event_router.expect("terminal router stats");
        assert_eq!(router_stats.active_endpoints, 0);
        assert_eq!(router_stats.queued_events, 0);
        assert_eq!(router_stats.delivered, 2);
    }
}
