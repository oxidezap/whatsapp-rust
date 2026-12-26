//! A link preview fetcher over a dedicated ureq agent.
//!
//! This is deliberately not an `HttpClient` method: a consumer-supplied
//! client is held erased (`Arc<dyn HttpClient>`), so a method there would
//! retain this code in every binary through the vtable. As a concrete type
//! consumed generically by `Client::generate_link_preview_with`, it is linked
//! only by callers who construct it.
//!
//! Fetching arbitrary URLs is an SSRF surface, so the guard is structural
//! rather than a check after the fact. The agent resolves names through a
//! resolver that returns only public addresses, with the hostname left in
//! the URI for Host and TLS, so what is validated is what is dialed and a
//! rebinding answer cannot slip a private address past it. Redirects are
//! followed manually, one revalidated hop at a time, no proxy from the
//! environment is consulted, and bodies are capped while streaming. There
//! is no opt-out switch: a caller who needs a private host runs their own
//! [`LinkPreviewGenerator`].

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::task::{Context, Poll};

use async_trait::async_trait;
use ureq::http::Uri;
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};
use wacore::types::link_preview::{
    FetchOptions, HqThumbnail, LinkPreview, LinkPreviewError, LinkPreviewGenerator, LinkPreviewType,
};

/// Inline JPEG thumbnails are attached verbatim only up to this size.
/// Anything larger goes through the HQ upload path instead.
const SMALL_JPEG_MAX_BYTES: usize = 64 * 1024;
const MAX_REDIRECTS: usize = 5;
/// Header bytes are capped by ureq itself; 64 KiB matches its default and
/// is named here so the bound is a decision, not an accident.
const MAX_RESPONSE_HEADER_BYTES: usize = 64 * 1024;

/// Fetches link previews with its own ureq agent and SSRF guard. Build one
/// only when local fetching is wanted: constructing it is what links this
/// code into a binary.
///
/// Requires a current Tokio runtime. Generation runs on
/// `tokio::task::spawn_blocking`, and without a runtime in context it
/// returns a typed error instead of panicking. The wait deadline is
/// enforced by a shared timer thread owned by this crate, so the runtime
/// needs no timer driver. Hosts driving previews from a non-Tokio
/// executor need their own `LinkPreviewGenerator`.
#[derive(Clone)]
pub struct UreqLinkPreviewFetcher {
    agent: ureq::Agent,
}

impl std::fmt::Debug for UreqLinkPreviewFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UreqLinkPreviewFetcher")
            .finish_non_exhaustive()
    }
}

impl Default for UreqLinkPreviewFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl UreqLinkPreviewFetcher {
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .max_response_header_size(MAX_RESPONSE_HEADER_BYTES)
            .input_buffer_size(16 * 1024)
            .output_buffer_size(16 * 1024)
            .max_idle_connections(2)
            .max_idle_connections_per_host(1)
            .tls_config(crate::UreqHttpClient::tls_config_builder().build())
            .build();
        Self {
            agent: ureq::Agent::with_parts(
                config,
                DefaultConnector::default(),
                GuardedResolver::default(),
            ),
        }
    }
}

#[async_trait]
impl LinkPreviewGenerator for UreqLinkPreviewFetcher {
    async fn generate_link_preview(
        &self,
        url: &str,
        options: &FetchOptions,
    ) -> Result<LinkPreview, LinkPreviewError> {
        // spawn_blocking panics without a current Tokio runtime. Report
        // that instead: this fetcher is blocking by construction, and a
        // host driving it from a non-Tokio executor needs its own
        // LinkPreviewGenerator.
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(LinkPreviewError::Failed(
                "UreqLinkPreviewFetcher requires a Tokio runtime".into(),
            ));
        }
        let agent = self.agent.clone();
        let url = url.to_string();
        let options = options.clone();
        // The deadline starts at this async boundary, before the blocking
        // task is submitted, so time queued behind a busy blocking pool
        // counts against the caller's budget instead of restarting the
        // clock inside the task. ureq is blocking, and the SSRF resolver,
        // redirect walk and body reads all run on that one task under
        // this deadline.
        let deadline = wacore::time::Instant::now() + options.timeout;
        let Some(timer) = shared_timer() else {
            return Err(LinkPreviewError::Failed(
                "link preview deadline timer is unavailable".into(),
            ));
        };
        // Reserve the timer slot before submitting work. Admission is
        // the one moment the cap can refuse cleanly: once a wait is
        // queued, losing the registration race would leave its deadline
        // with no wakeup while the task sits in the blocking pool queue.
        let Some(registration) = timer.reserve(deadline) else {
            return Err(LinkPreviewError::Failed(
                "link preview deadline timer is saturated".into(),
            ));
        };
        let task =
            tokio::task::spawn_blocking(move || fetch_preview(&agent, &url, &options, deadline));
        // The deadline also bounds the wait for a worker. A saturated
        // blocking pool would otherwise hold the caller past the budget
        // even though the task itself checks the same deadline once it
        // starts. On timeout the wait aborts the task handle, which
        // removes work that has not started yet from the pool queue. Work
        // already running keeps its internal deadline and its result is
        // discarded.
        DeadlineWait {
            task,
            deadline,
            timer,
            registration: Some(registration),
        }
        .await
    }
}

/// One timer thread per process, started on first fetch. Waiting fetches
/// register a waker against their deadline and cancel the registration
/// when they settle or are dropped, so a finished fetch leaves nothing
/// behind and an idle timer sleeps on a condvar. A shared thread keeps
/// the deadline enforcement off the Tokio timer driver, whose timeout
/// constructor panics on a runtime built without timers and aborts the
/// process outright under the release profile's `panic = "abort"`.
struct SharedTimer {
    inner: std::sync::Mutex<TimerInner>,
    changed: std::sync::Condvar,
}

struct TimerInner {
    registrations: BTreeMap<(wacore::time::Instant, u64), Option<std::task::Waker>>,
    next_id: u64,
}

/// Upper bound on simultaneous deadline registrations. One registration
/// exists per in-flight wait and leaves on settle, drop, or firing, so
/// the map drains by itself. The cap only guards against accumulation
/// from callers holding many waits open at once.
const MAX_TIMER_REGISTRATIONS: usize = 256;

type TimerRegistration = (wacore::time::Instant, u64);

static SHARED_TIMER: std::sync::Mutex<Option<std::sync::Arc<SharedTimer>>> =
    std::sync::Mutex::new(None);

fn shared_timer() -> Option<std::sync::Arc<SharedTimer>> {
    let mut slot = SHARED_TIMER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if slot.is_none() {
        *slot = SharedTimer::start();
    }
    slot.clone()
}

impl SharedTimer {
    fn start() -> Option<std::sync::Arc<Self>> {
        let timer = std::sync::Arc::new(Self {
            inner: std::sync::Mutex::new(TimerInner {
                registrations: BTreeMap::new(),
                next_id: 1,
            }),
            changed: std::sync::Condvar::new(),
        });
        let thread_timer = std::sync::Arc::clone(&timer);
        std::thread::Builder::new()
            .name("wa-link-preview-deadline".to_string())
            .spawn(move || timer_thread(thread_timer))
            .ok()?;
        Some(timer)
    }

    /// Claim a registration slot for a deadline the caller is about to
    /// submit work under. The slot starts without a waker and `arm`
    /// fills it in at poll time. Refusing here is the only cap check:
    /// it runs under the registration lock at admission, so concurrent
    /// callers cannot race past it the way a separate capacity probe
    /// followed by a later insert could.
    fn reserve(&self, deadline: wacore::time::Instant) -> Option<TimerRegistration> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.registrations.len() >= MAX_TIMER_REGISTRATIONS {
            return None;
        }
        let id = inner.next_id;
        inner.next_id = inner.next_id.wrapping_add(1);
        let key = (deadline, id);
        inner.registrations.insert(key, None);
        drop(inner);
        self.changed.notify_one();
        Some(key)
    }

    /// Fill the waker into a reserved slot. Returns false when the slot
    /// is gone, which happens only when the timer already fired the
    /// entry between the caller's deadline check and this lock. Callers
    /// treat that as the deadline arriving. Nothing is ever inserted
    /// here, so the cap enforced at reserve time cannot be bypassed by
    /// a late arm racing other callers into freed slots.
    fn arm(&self, key: TimerRegistration, waker: &std::task::Waker) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match inner.registrations.get_mut(&key) {
            Some(slot) => {
                *slot = Some(waker.clone());
                true
            }
            None => false,
        }
    }

    fn cancel(&self, key: TimerRegistration) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.registrations.remove(&key);
        drop(inner);
        self.changed.notify_one();
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .registrations
            .is_empty()
    }
}

fn timer_thread(timer: std::sync::Arc<SharedTimer>) {
    let mut inner = timer
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    loop {
        let Some((&(earliest, _), _)) = inner.registrations.first_key_value() else {
            inner = timer
                .changed
                .wait(inner)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            continue;
        };
        let now = wacore::time::Instant::now();
        if earliest > now {
            let wait = earliest.saturating_duration_since(now);
            inner = timer
                .changed
                .wait_timeout(inner, wait)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
            continue;
        }
        let mut due = Vec::new();
        while let Some((&(due_at, _), _)) = inner.registrations.first_key_value() {
            if due_at > now {
                break;
            }
            if let Some((_, waker)) = inner.registrations.pop_first()
                && let Some(waker) = waker
            {
                due.push(waker);
            }
        }
        drop(inner);
        for waker in due {
            waker.wake();
        }
        inner = timer
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
}

/// Bounds the wait for a blocking fetch task by a deadline registered
/// with the shared timer. Cancelling the wait, by timeout or by drop,
/// aborts the task handle. For a blocking task that has not started yet
/// the abort removes it from the pool queue so it never runs. A task
/// already running cannot be interrupted this way; it keeps the
/// internal work deadline and its result is discarded.
struct DeadlineWait {
    task: tokio::task::JoinHandle<Result<LinkPreview, LinkPreviewError>>,
    deadline: wacore::time::Instant,
    timer: std::sync::Arc<SharedTimer>,
    registration: Option<TimerRegistration>,
}

impl DeadlineWait {
    fn cancel_registration(&mut self) {
        if let Some(key) = self.registration.take() {
            self.timer.cancel(key);
        }
    }
}

impl Future for DeadlineWait {
    type Output = Result<LinkPreview, LinkPreviewError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match Pin::new(&mut this.task).poll(cx) {
            Poll::Ready(Ok(result)) => {
                this.cancel_registration();
                Poll::Ready(result)
            }
            Poll::Ready(Err(error)) => {
                this.cancel_registration();
                Poll::Ready(Err(LinkPreviewError::Failed(error.to_string())))
            }
            Poll::Pending => {
                if this
                    .deadline
                    .saturating_duration_since(wacore::time::Instant::now())
                    .is_zero()
                {
                    this.cancel_registration();
                    this.task.abort();
                    return Poll::Ready(Err(LinkPreviewError::Timeout));
                }
                let armed = this
                    .registration
                    .is_some_and(|key| this.timer.arm(key, cx.waker()));
                if !armed {
                    // The reserved slot is gone, so the timer already
                    // fired this deadline. Settle as a timeout instead
                    // of waiting unregistered for a task that may sit
                    // in the blocking pool queue.
                    this.cancel_registration();
                    this.task.abort();
                    return Poll::Ready(Err(LinkPreviewError::Timeout));
                }
                Poll::Pending
            }
        }
    }
}

impl Drop for DeadlineWait {
    fn drop(&mut self) {
        self.cancel_registration();
        self.task.abort();
    }
}

/// A resolver that only ever hands ureq public addresses. If any address
/// in the answer is not public, the whole resolution fails as "host not
/// found": handing back the public subset would let a mixed answer steer
/// the dial to whichever family ureq tries first, and failing closed says
/// nothing about why beyond the usual shape of a DNS failure.
type Lookup = dyn Fn(&str, u16) -> std::io::Result<Vec<SocketAddr>> + Send + Sync;

struct GuardedResolver {
    lookup: std::sync::Arc<Lookup>,
}

impl std::fmt::Debug for GuardedResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GuardedResolver")
    }
}

impl Default for GuardedResolver {
    fn default() -> Self {
        Self {
            lookup: std::sync::Arc::new(|host, port| {
                (host, port).to_socket_addrs().map(Vec::from_iter)
            }),
        }
    }
}

impl Resolver for GuardedResolver {
    fn resolve(
        &self,
        uri: &Uri,
        _config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let authority = uri.authority().ok_or(ureq::Error::HostNotFound)?;
        let host = authority
            .host()
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or_else(|| authority.host());
        let port = authority.port_u16().unwrap_or(match uri.scheme_str() {
            Some("https") => 443,
            _ => 80,
        });
        let resolved: Vec<SocketAddr> = match host.parse::<IpAddr>() {
            Ok(ip) => vec![SocketAddr::new(ip, port)],
            Err(_) if timeout.after.is_not_happening() => {
                (self.lookup)(host, port).map_err(|_| ureq::Error::HostNotFound)?
            }
            Err(_) => {
                // The system resolver has no cancellable call, so run it on
                // a detached thread and stop waiting when the budget ends,
                // the same trade ureq's own resolver makes. The lookup
                // itself finishes whenever the OS answers, but the caller
                // does not wait for it.
                let lookup = std::sync::Arc::clone(&self.lookup);
                let host_owned = host.to_string();
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                std::thread::spawn(move || {
                    let _ = tx.send(lookup(&host_owned, port));
                });
                match rx.recv_timeout(*timeout.after) {
                    Ok(result) => result.map_err(|_| ureq::Error::HostNotFound)?,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        return Err(ureq::Error::Timeout(timeout.reason));
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(ureq::Error::HostNotFound);
                    }
                }
            }
        };
        if resolved.is_empty() || resolved.iter().any(|addr| !is_public_ip(addr.ip())) {
            return Err(ureq::Error::HostNotFound);
        }
        let mut addrs = self.empty();
        for addr in resolved {
            if addrs.len() >= 16 {
                break;
            }
            addrs.push(addr);
        }
        Ok(addrs)
    }
}

/// Only globally routable unicast addresses may be dialed. The embedded
/// IPv4 forms (v4-mapped, NAT64, 6to4) are judged by the address inside
/// them, and Teredo is refused outright because the IPv4 it embeds is
/// obfuscated. Ranges outside 2000::/3, the IETF special block
/// 2001::/23 and the documentation prefix never serve a web page, so
/// refusing them costs nothing.
fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(o[0] == 0
        || o[0] == 10
        || o[0] == 127
        || (o[0] == 100 && (64..128).contains(&o[1]))
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 192 && o[1] == 88 && o[2] == 99)
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || o[0] >= 224)
}

fn embedded_ipv4(bytes: [u8; 4]) -> Ipv4Addr {
    Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3])
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    let s = ip.segments();
    // NAT64 well-known prefix 64:ff9b::/96 carries the IPv4 in the last
    // 32 bits. The local-use /48 is refused outright.
    if s[0] == 0x0064 && s[1] == 0xff9b {
        if s[2] == 0x0001 {
            return false;
        }
        if s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 {
            return is_public_ipv4(embedded_ipv4([
                (s[6] >> 8) as u8,
                s[6] as u8,
                (s[7] >> 8) as u8,
                s[7] as u8,
            ]));
        }
        return false;
    }
    // 6to4 2002::/16 carries the IPv4 in segments 1 and 2.
    if s[0] == 0x2002 {
        return is_public_ipv4(embedded_ipv4([
            (s[1] >> 8) as u8,
            s[1] as u8,
            (s[2] >> 8) as u8,
            s[2] as u8,
        ]));
    }
    // Teredo 2001::/32, the IETF special /23 below 2001:0200, documentation
    // 2001:db8::/32 (RFC 3849) and 3fff::/20 (RFC 9637), and the discard
    // prefix 100::/64 are not web servers.
    if s[0] == 0x2001 && (s[1] < 0x0200 || s[1] == 0x0db8) {
        return false;
    }
    if s[0] == 0x3fff && s[1] < 0x1000 {
        return false;
    }
    if s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0 {
        return false;
    }
    s[0] & 0xe000 == 0x2000
}

fn parse_http_url(url: &str) -> Result<Uri, LinkPreviewError> {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let uri = Uri::try_from(without_fragment)
        .map_err(|_| LinkPreviewError::InvalidUrl(url.to_string()))?;
    if !uri
        .scheme_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
    {
        return Err(LinkPreviewError::InvalidUrl(url.to_string()));
    }
    let authority = uri
        .authority()
        .ok_or_else(|| LinkPreviewError::InvalidUrl(url.to_string()))?;
    if authority.as_str().contains('@') || authority.host().is_empty() {
        return Err(LinkPreviewError::InvalidUrl(url.to_string()));
    }
    Ok(uri)
}

struct Fetched {
    final_url: String,
    body: Vec<u8>,
    /// The body ran past the caller's cap, so `body` is a prefix. HTML is
    /// still parsed from a prefix by design. An image prefix is never
    /// attached or uploaded as if it were the whole image.
    truncated: bool,
}

/// A body read timeout surfaces as an `io::Error` wrapping the ureq
/// timeout, not as a typed io kind, so walk the source chain for it.
fn map_body_error(error: std::io::Error) -> LinkPreviewError {
    let ureq_timed_out = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ureq::Error>())
        .is_some_and(|inner| matches!(inner, ureq::Error::Timeout(_)));
    if error.kind() == std::io::ErrorKind::TimedOut || ureq_timed_out {
        LinkPreviewError::Timeout
    } else {
        LinkPreviewError::Failed(error.to_string())
    }
}

fn map_ureq_error(error: ureq::Error) -> LinkPreviewError {
    match error {
        ureq::Error::Timeout(_) => LinkPreviewError::Timeout,
        ureq::Error::Io(cause) if cause.kind() == std::io::ErrorKind::TimedOut => {
            LinkPreviewError::Timeout
        }
        other => LinkPreviewError::Failed(other.to_string()),
    }
}

fn remaining(deadline: wacore::time::Instant) -> Result<std::time::Duration, LinkPreviewError> {
    let left = deadline.saturating_duration_since(wacore::time::Instant::now());
    if left.is_zero() {
        Err(LinkPreviewError::Timeout)
    } else {
        Ok(left)
    }
}

/// One GET with a manual redirect walk. Every hop is revalidated as a URL
/// and re-resolved through the guarded resolver, and no header this fetch
/// sends carries authority, so there is nothing sensitive to strip on a
/// cross-origin hop: the user agent is rebuilt per hop and that is all.
fn fetch_bytes(
    agent: &ureq::Agent,
    url: &str,
    options: &FetchOptions,
    deadline: wacore::time::Instant,
    accept: &str,
    max_bytes: usize,
) -> Result<Fetched, LinkPreviewError> {
    let mut current = url.to_string();
    for hop in 0..=MAX_REDIRECTS {
        parse_http_url(&current)?;
        let mut request = agent.get(&current);
        request = request
            .config()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(remaining(deadline)?))
            .build();
        let response = request
            .header("User-Agent", &options.user_agent)
            .header("Accept", accept)
            .header("Accept-Encoding", "gzip")
            .call()
            .map_err(map_ureq_error)?;
        let status = response.status().as_u16();
        if [301, 302, 303, 307, 308].contains(&status) {
            if hop == MAX_REDIRECTS {
                return Err(LinkPreviewError::Failed("too many redirects".into()));
            }
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| LinkPreviewError::Failed("redirect without location".into()))?;
            current = resolve_location(&current, location)?;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(LinkPreviewError::Failed(format!("HTTP status {status}")));
        }
        let gzipped = response
            .headers()
            .get("content-encoding")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("gzip"))
            });
        let reader: Box<dyn Read + Send> = Box::new(response.into_body().into_reader());
        let mut limited: Box<dyn Read + Send> = if gzipped {
            // Multi-member streams are legal gzip. A single-member decoder
            // would stop at the first member and silently drop the rest.
            Box::new(flate2::read::MultiGzDecoder::new(reader))
        } else {
            reader
        };
        let mut body = Vec::new();
        Read::take(&mut limited, (max_bytes as u64).saturating_add(1))
            .read_to_end(&mut body)
            .map_err(map_body_error)?;
        let truncated = body.len() > max_bytes;
        body.truncate(max_bytes);
        return Ok(Fetched {
            final_url: current,
            body,
            truncated,
        });
    }
    Err(LinkPreviewError::Failed("too many redirects".into()))
}

/// Resolve a `Location` value against the URL that produced it. Covers the
/// shapes real servers send: absolute, scheme-relative, root-relative,
/// query-only and plain relative paths with dot segments.
fn resolve_location(current: &str, location: &str) -> Result<String, LinkPreviewError> {
    let location = location.trim();
    if location.is_empty() {
        return Err(LinkPreviewError::Failed("empty redirect location".into()));
    }
    let current_uri = parse_http_url(current)?;
    if let Some(hash) = location.find('#')
        && hash == 0
    {
        return Ok(current.to_string());
    }
    if let Some(scheme) = scheme_prefix(location) {
        // A scheme-relative or path-relative reference never reaches here.
        // Anything else with a scheme (mailto:, data:, javascript:) is not
        // a fetch target, and rewriting it onto this origin would fetch
        // the wrong resource entirely.
        if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
            return Ok(location.to_string());
        }
        return Err(LinkPreviewError::InvalidUrl(location.to_string()));
    }
    let scheme = current_uri.scheme_str().unwrap_or("http");
    let authority = current_uri
        .authority()
        .map(|a| a.as_str())
        .unwrap_or_default();
    if let Some(rest) = location.strip_prefix("//") {
        return Ok(format!("{scheme}://{rest}"));
    }
    let origin = format!("{scheme}://{authority}");
    if let Some(query) = location.strip_prefix('?') {
        return Ok(format!(
            "{origin}{path}?{query}",
            path = with_query_prefix(current_uri.path())
        ));
    }
    let (path_part, suffix) = split_suffix(location);
    if path_part.starts_with('/') {
        return Ok(format!("{origin}{}{suffix}", normalize_path(path_part)));
    }
    let base = current_uri.path();
    let dir = match base.rfind('/') {
        Some(at) => &base[..=at],
        None => "/",
    };
    Ok(format!(
        "{origin}{}{suffix}",
        normalize_path(&format!("{dir}{path_part}"))
    ))
}

fn with_query_prefix(path: &str) -> String {
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

fn split_suffix(value: &str) -> (&str, String) {
    let path_end = value.find(['?', '#']).unwrap_or(value.len());
    let suffix = value[path_end..].split('#').next().unwrap_or("");
    (&value[..path_end], suffix.to_string())
}

/// The scheme of an absolute reference, when a valid scheme name ends at
/// the first colon before any path, query or fragment delimiter. A colon
/// later in the path ("a/b:c") is not a scheme.
fn scheme_prefix(value: &str) -> Option<&str> {
    let colon = value.find(':')?;
    let scheme = &value[..colon];
    if scheme.is_empty()
        || !scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        || scheme.contains(['/', '?', '#'])
    {
        return None;
    }
    Some(scheme)
}

fn normalize_path(path: &str) -> String {
    // Dot segments are removed without collapsing empty ones. Consecutive
    // slashes can be a different resource than the collapsed path, so a
    // redirect or image reference keeps them.
    let absolute = path.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for segment in path.split('/').skip(usize::from(absolute)) {
        match segment {
            "." => {}
            ".." => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    let mut normalized = String::new();
    if absolute {
        normalized.push('/');
    }
    normalized.push_str(&out.join("/"));
    if (path.ends_with("/.") || path.ends_with("/..")) && !normalized.ends_with('/') {
        normalized.push('/');
    }
    if normalized.is_empty() {
        normalized.push('/');
    }
    normalized
}

#[derive(Default)]
struct OpenGraph {
    title: Option<String>,
    description: Option<String>,
    image: Option<String>,
    kind: Option<String>,
    document_title: Option<String>,
    // Precedence of the value currently held: og: beats twitter:, which
    // beats a plain meta description. A later tag replaces only a
    // lower-priority holder, so document order does not decide.
    title_priority: u8,
    description_priority: u8,
    image_priority: u8,
}

impl OpenGraph {
    fn absorb_meta(&mut self, key: &str, content: String) {
        match key {
            "og:title" if self.title_priority < 2 => {
                self.title = Some(content);
                self.title_priority = 2;
            }
            "twitter:title" if self.title_priority < 1 => {
                self.title = Some(content);
                self.title_priority = 1;
            }
            "og:description" if self.description_priority < 3 => {
                self.description = Some(content);
                self.description_priority = 3;
            }
            "twitter:description" if self.description_priority < 2 => {
                self.description = Some(content);
                self.description_priority = 2;
            }
            "description" if self.description_priority < 1 => {
                self.description = Some(content);
                self.description_priority = 1;
            }
            "og:image" if self.image_priority < 2 => {
                self.image = Some(content);
                self.image_priority = 2;
            }
            "twitter:image" if self.image_priority < 1 => {
                self.image = Some(content);
                self.image_priority = 1;
            }
            "og:type" if self.kind.is_none() => {
                self.kind = Some(content);
            }
            _ => {}
        }
    }
}

fn parse_open_graph(bytes: &[u8]) -> OpenGraph {
    let text = String::from_utf8_lossy(bytes);
    let lower = text.to_ascii_lowercase();
    let mut graph = OpenGraph::default();
    let mut pos = 0usize;
    while pos < lower.len() {
        let Some(rel) = lower[pos..].find('<') else {
            break;
        };
        let lt = pos + rel;
        let rest = &lower[lt..];
        if rest.starts_with("<!--") {
            match lower[lt + 4..].find("-->") {
                Some(end) => pos = lt + 4 + end + 3,
                None => break,
            }
            continue;
        }
        if rest.starts_with("</head") && tag_boundary(lower.as_bytes(), lt + 6) {
            break;
        }
        let skip_until = if rest.starts_with("<script") && tag_boundary(lower.as_bytes(), lt + 7) {
            Some("</script")
        } else if rest.starts_with("<style") && tag_boundary(lower.as_bytes(), lt + 6) {
            Some("</style")
        } else {
            None
        };
        if let Some(close) = skip_until {
            let Some(open_end) = find_tag_close(&lower, lt) else {
                break;
            };
            match find_closing_tag(&lower, open_end + 1, close) {
                Some((_, after_close)) => pos = after_close,
                None => break,
            }
            continue;
        }
        if rest.starts_with("<meta") && tag_boundary(lower.as_bytes(), lt + 5) {
            let Some(end) = find_tag_close(&lower, lt) else {
                break;
            };
            let attrs = parse_attributes(&text[lt + 5..end]);
            let key = attr(&attrs, "property").or_else(|| attr(&attrs, "name"));
            if let (Some(key), Some(content)) = (key, attr(&attrs, "content")) {
                graph.absorb_meta(&key.to_ascii_lowercase(), decode_entities(content));
            }
            pos = end + 1;
            continue;
        }
        if rest.starts_with("<title") && tag_boundary(lower.as_bytes(), lt + 6) {
            if let Some(open_end) = find_tag_close(&lower, lt)
                && let Some((close_start, after_close)) =
                    find_closing_tag(&lower, open_end + 1, "</title")
            {
                let start = open_end + 1;
                let value = decode_entities(text[start..close_start].trim());
                if !value.is_empty() && graph.document_title.is_none() {
                    graph.document_title = Some(value);
                }
                pos = after_close;
                continue;
            }
            break;
        }
        // Skip a whole unrecognized tag quote-aware, so markup-looking
        // text inside its attributes is never scanned as elements. A '<'
        // that does not start a tag name is ordinary text and advances
        // one byte, which keeps a stray '<' from hiding the next element.
        let bytes = lower.as_bytes();
        let tag_name_at = match bytes.get(lt + 1) {
            Some(b) if b.is_ascii_alphabetic() => Some(lt + 1),
            Some(b'/') if bytes.get(lt + 2).is_some_and(|b| b.is_ascii_alphabetic()) => {
                Some(lt + 2)
            }
            _ => None,
        };
        if tag_name_at.is_some() {
            match find_tag_close(&lower, lt) {
                Some(end) => {
                    pos = end + 1;
                    continue;
                }
                None => break,
            }
        }
        pos = lt + 1;
    }
    graph
}

fn tag_boundary(bytes: &[u8], at: usize) -> bool {
    matches!(
        bytes.get(at),
        None | Some(b'>')
            | Some(b'/')
            | Some(b' ')
            | Some(b'\t')
            | Some(b'\n')
            | Some(b'\r')
            | Some(b'\x0c')
    )
}

/// Find the `>` ending the tag at `lt`. A quote opens only at the
/// start of an attribute value, where the WHATWG tokenizer enters
/// its quoted-value states. Inside an unquoted value a quote is
/// ordinary text, so it cannot hide the closing `>`. An equals sign
/// where a new attribute name is expected starts that name, as in
/// `=x=...`, instead of arming a value. A quote that opens at a
/// value start and never closes scans to EOF here, and callers stop
/// instead of rewinding to a plain `>`.
fn find_tag_close(lower: &str, lt: usize) -> Option<usize> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        TagName,
        BeforeAttrName,
        AttrName,
        AfterAttrName,
        BeforeValue,
        Unquoted,
    }

    let bytes = lower.as_bytes();
    let mut quote: Option<u8> = None;
    let mut state = State::TagName;
    let mut i = lt;
    while i < bytes.len() {
        let byte = bytes[i];
        match quote {
            Some(q) if byte == q => {
                quote = None;
                state = State::BeforeAttrName;
            }
            Some(_) => {}
            None if byte == b'>' => return Some(i),
            None => {
                if state == State::BeforeValue && (byte == b'"' || byte == b'\'') {
                    quote = Some(byte);
                } else {
                    state = match state {
                        State::TagName => {
                            if byte.is_ascii_whitespace() || (byte == b'/' && i > lt + 1) {
                                State::BeforeAttrName
                            } else {
                                State::TagName
                            }
                        }
                        State::BeforeAttrName => {
                            if byte.is_ascii_whitespace() || byte == b'/' {
                                State::BeforeAttrName
                            } else {
                                State::AttrName
                            }
                        }
                        State::AttrName => {
                            if byte.is_ascii_whitespace() {
                                State::AfterAttrName
                            } else if byte == b'/' {
                                State::BeforeAttrName
                            } else if byte == b'=' {
                                State::BeforeValue
                            } else {
                                State::AttrName
                            }
                        }
                        State::AfterAttrName => {
                            if byte.is_ascii_whitespace() {
                                State::AfterAttrName
                            } else if byte == b'/' {
                                State::BeforeAttrName
                            } else if byte == b'=' {
                                State::BeforeValue
                            } else {
                                State::AttrName
                            }
                        }
                        State::BeforeValue => {
                            if byte.is_ascii_whitespace() {
                                State::BeforeValue
                            } else {
                                State::Unquoted
                            }
                        }
                        State::Unquoted => {
                            if byte.is_ascii_whitespace() {
                                State::BeforeAttrName
                            } else {
                                State::Unquoted
                            }
                        }
                    };
                }
            }
        }
        i += 1;
    }
    None
}

fn find_closing_tag(lower: &str, mut from: usize, close: &str) -> Option<(usize, usize)> {
    let bytes = lower.as_bytes();
    while let Some(rel) = lower[from..].find(close) {
        let start = from + rel;
        let after_name = start + close.len();
        if tag_boundary(bytes, after_name) {
            let after_close = find_tag_close(lower, start).map_or(lower.len(), |end| end + 1);
            return Some((start, after_close));
        }
        from = after_name;
    }
    None
}

fn parse_attributes(input: &str) -> Vec<(String, String)> {
    let bytes = input.as_bytes();
    let mut attrs = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        // Every iteration must advance. A delimiter the tag scanner kept
        // inside quotes can stop both scans here, and re-entering the same
        // byte forever would spin past the fetch timeout on a page that
        // has already been read.
        let iteration_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        let name = &input[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = "";
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let value_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                value = &input[value_start..i];
                i = (i + 1).min(bytes.len());
            } else {
                let value_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                value = &input[value_start..i];
            }
        }
        if !name.is_empty() {
            attrs.push((name.to_ascii_lowercase(), value.to_string()));
        }
        if i == iteration_start {
            i += 1;
        }
    }
    attrs
}

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        // Only the bounded prefix can hold a valid entity, and the search
        // stops at the next '&' as well as ';'. Searching the whole suffix
        // for ';' would rescan it for every '&' in hostile text with no
        // semicolon in reach, which is quadratic in the cap. Stopping at
        // '&' also decodes `&&amp;` as a literal '&' plus the entity.
        // Numeric references get a wider window, because a long run of
        // leading zeros is valid and parses to the same value, while the
        // longest named entity in the table needs only the narrow window.
        let bytes = rest.as_bytes();
        let semi = if bytes.len() > 1 {
            let cap = if bytes.get(1) == Some(&b'#') { 64 } else { 13 };
            let window = &bytes[1..=bytes.len().saturating_sub(1).min(cap)];
            match window
                .iter()
                .position(|byte| *byte == b';' || *byte == b'&')
            {
                Some(rel) if window[rel] == b';' => Some(rel + 1),
                _ => None,
            }
        } else {
            None
        };
        let Some(semi) = semi else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..semi];
        match decode_entity(entity) {
            Some(decoded) => out.push_str(&decoded),
            None => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &rest[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<String> {
    if let Some(hex) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return u32::from_str_radix(hex, 16)
            .ok()
            .filter(|&cp| cp != 0)
            .and_then(char::from_u32)
            .map(|c| c.to_string());
    }
    if let Some(dec) = entity.strip_prefix('#') {
        if dec.is_empty() || !dec.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return dec
            .parse::<u32>()
            .ok()
            .filter(|&cp| cp != 0)
            .and_then(char::from_u32)
            .map(|c| c.to_string());
    }
    let named = match entity {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{00A0}",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "hellip" => "…",
        "mdash" => "—",
        "ndash" => "–",
        "laquo" => "«",
        "raquo" => "»",
        "deg" => "°",
        "plusmn" => "±",
        "middot" => "·",
        "bull" => "•",
        "dagger" => "†",
        "Dagger" => "‡",
        "permil" => "‰",
        "prime" => "′",
        "Prime" => "″",
        "lsaquo" => "‹",
        "rsaquo" => "›",
        "euro" => "€",
        "pound" => "£",
        "yen" => "¥",
        "cent" => "¢",
        "curren" => "¤",
        "brvbar" => "¦",
        "sect" => "§",
        "uml" => "¨",
        "ordf" => "ª",
        "ordm" => "º",
        "sup1" => "¹",
        "sup2" => "²",
        "sup3" => "³",
        "frac14" => "¼",
        "frac12" => "½",
        "frac34" => "¾",
        "iquest" => "¿",
        "iexcl" => "¡",
        "times" => "×",
        "divide" => "÷",
        "minus" => "−",
        "lowast" => "∗",
        "radic" => "√",
        "infin" => "∞",
        "ne" => "≠",
        "le" => "≤",
        "ge" => "≥",
        "larr" => "←",
        "uarr" => "↑",
        "rarr" => "→",
        "darr" => "↓",
        "harr" => "↔",
        "spades" => "♠",
        "clubs" => "♣",
        "hearts" => "♥",
        "diams" => "♦",
        _ => return None,
    };
    Some(named.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageKind {
    Jpeg,
    Png,
    Gif,
    WebP,
}

fn sniff_image(bytes: &[u8]) -> Option<(ImageKind, Option<(u32, u32)>)> {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return Some((ImageKind::Jpeg, jpeg_dimensions(bytes)));
    }
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        let dims = if bytes.len() >= 24
            && &bytes[12..16] == b"IHDR"
            && u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) == 13
        {
            let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
            positive_dims(width, height)
        } else {
            None
        };
        return Some((ImageKind::Png, dims));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let dims = if bytes.len() >= 10 {
            let width = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
            let height = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
            positive_dims(width, height)
        } else {
            None
        };
        return Some((ImageKind::Gif, dims));
    }
    if bytes.len() >= 21 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some((ImageKind::WebP, webp_dimensions(bytes)));
    }
    None
}

fn positive_dims(width: u32, height: u32) -> Option<(u32, u32)> {
    if width > 0 && height > 0 {
        Some((width, height))
    } else {
        None
    }
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut pos = 2usize;
    while pos + 4 <= bytes.len() {
        if bytes[pos] != 0xFF {
            return None;
        }
        let mut marker_at = pos + 1;
        while marker_at < bytes.len() && bytes[marker_at] == 0xFF {
            marker_at += 1;
        }
        if marker_at >= bytes.len() {
            return None;
        }
        let marker = bytes[marker_at];
        let segment = marker_at + 1;
        if marker == 0xDA || marker == 0xD9 {
            return None;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            pos = segment;
            continue;
        }
        if segment + 2 > bytes.len() {
            return None;
        }
        let len = u16::from_be_bytes([bytes[segment], bytes[segment + 1]]) as usize;
        if len < 2 {
            return None;
        }
        let is_sof = matches!(
            marker,
            0xC0 | 0xC1
                | 0xC2
                | 0xC3
                | 0xC5
                | 0xC6
                | 0xC7
                | 0xC9
                | 0xCA
                | 0xCB
                | 0xCD
                | 0xCE
                | 0xCF
        );
        if is_sof {
            if len < 7 || segment + 7 > bytes.len() {
                return None;
            }
            let height = u16::from_be_bytes([bytes[segment + 3], bytes[segment + 4]]) as u32;
            let width = u16::from_be_bytes([bytes[segment + 5], bytes[segment + 6]]) as u32;
            return positive_dims(width, height);
        }
        pos = segment.checked_add(len)?;
    }
    None
}

/// Copy a JPEG dropping APP1 segments, where EXIF metadata lives that a
/// preview thumbnail has no business carrying. Entropy data after the SOS
/// marker is copied untouched, and a truncated walk keeps the prefix read
/// so far rather than failing the whole image.
fn strip_jpeg_exif(bytes: &[u8]) -> Vec<u8> {
    if bytes.len() < 2 {
        return bytes.to_vec();
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..2]);
    let mut pos = 2usize;
    while pos + 2 <= bytes.len() {
        if bytes[pos] != 0xFF {
            break;
        }
        let mut marker_at = pos + 1;
        while marker_at < bytes.len() && bytes[marker_at] == 0xFF {
            marker_at += 1;
        }
        if marker_at >= bytes.len() {
            break;
        }
        let marker = bytes[marker_at];
        let segment = marker_at + 1;
        if marker == 0xDA {
            out.extend_from_slice(&bytes[pos..]);
            return out;
        }
        if marker == 0xD9 {
            out.extend_from_slice(&bytes[pos..segment]);
            return out;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            out.extend_from_slice(&bytes[pos..segment]);
            pos = segment;
            continue;
        }
        if segment + 2 > bytes.len() {
            break;
        }
        let len = u16::from_be_bytes([bytes[segment], bytes[segment + 1]]) as usize;
        if len < 2 {
            break;
        }
        let next = segment.saturating_add(len);
        let end = next.min(bytes.len());
        if marker != 0xE1 {
            out.extend_from_slice(&bytes[pos..end]);
        }
        pos = end;
        if end < next {
            break;
        }
    }
    // A walk that stops early on malformed framing keeps the copied prefix
    // rather than guessing at the unread tail.
    out
}

fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // RIFF header is 12 bytes, then a chunk fourcc and its LE size.
    if bytes.len() < 21 {
        return None;
    }
    let fourcc = &bytes[12..16];
    let chunk_size = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    let chunk_len = chunk_size.min(bytes.len() - 20);
    let data = &bytes[20..20 + chunk_len];
    match fourcc {
        b"VP8 " if data.len() >= 10 && data[0] & 0x01 == 0 && data[3..6] == [0x9D, 0x01, 0x2A] => {
            let width = u16::from_le_bytes([data[6], data[7]]) as u32 & 0x3FFF;
            let height = u16::from_le_bytes([data[8], data[9]]) as u32 & 0x3FFF;
            positive_dims(width, height)
        }
        b"VP8L" if data.len() >= 5 && data[0] == 0x2F => {
            let packed = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
            positive_dims((packed & 0x3FFF) + 1, ((packed >> 14) & 0x3FFF) + 1)
        }
        b"VP8X" if data.len() >= 10 => {
            let width = u32::from_le_bytes([data[4], data[5], data[6], 0]) + 1;
            let height = u32::from_le_bytes([data[7], data[8], data[9], 0]) + 1;
            positive_dims(width, height)
        }
        _ => None,
    }
}

fn fetch_preview(
    agent: &ureq::Agent,
    url: &str,
    options: &FetchOptions,
    deadline: wacore::time::Instant,
) -> Result<LinkPreview, LinkPreviewError> {
    parse_http_url(url)?;
    let page = fetch_bytes(
        agent,
        url,
        options,
        deadline,
        "text/html,application/xhtml+xml",
        options.max_html_bytes,
    )?;
    let graph = parse_open_graph(&page.body);

    let preview_type = match graph.kind.as_deref() {
        Some(kind) if kind.to_ascii_lowercase().starts_with("video") => LinkPreviewType::Video,
        _ => LinkPreviewType::None,
    };

    let mut jpeg_thumbnail: Option<wacore::types::byte_roles::JpegThumbnail> = None;
    let mut hq_thumbnail_bytes: Option<Vec<u8>> = None;
    let mut hq_thumbnail: Option<HqThumbnail> = None;
    if let Some(image) = graph.image.as_deref()
        && let Ok(absolute) = resolve_location(&page.final_url, image)
        && parse_http_url(&absolute).is_ok()
        && let Ok(fetched) = fetch_bytes(
            agent,
            &absolute,
            options,
            deadline,
            "image/*",
            options.max_image_bytes,
        )
        && !fetched.truncated
        && let Some((kind, dims)) = sniff_image(&fetched.body)
    {
        let jpeg = (kind == ImageKind::Jpeg).then(|| strip_jpeg_exif(&fetched.body));
        let small_jpeg = dims.is_some().then(|| {
            jpeg.as_ref()
                .filter(|bytes| bytes.len() <= SMALL_JPEG_MAX_BYTES)
        });
        if let Some(Some(bytes)) = small_jpeg {
            jpeg_thumbnail = Some(wacore::types::byte_roles::JpegThumbnail::from_vec(
                bytes.clone(),
            ));
        } else if options.include_hq_thumbnail {
            let (width, height) = dims.unzip();
            hq_thumbnail_bytes = Some(jpeg.unwrap_or(fetched.body));
            hq_thumbnail = Some(
                HqThumbnail::builder()
                    .maybe_width(width)
                    .maybe_height(height)
                    .build(),
            );
        }
    }

    Ok(LinkPreview::builder()
        .url(url.to_string())
        .maybe_title(graph.title.or(graph.document_title))
        .maybe_description(graph.description)
        .preview_type(preview_type)
        .maybe_jpeg_thumbnail(jpeg_thumbnail)
        .maybe_hq_thumbnail(hq_thumbnail)
        .maybe_hq_thumbnail_bytes(hq_thumbnail_bytes)
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::thread;

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    #[test]
    fn public_ip_classification_rejects_private_and_special_ranges() {
        for ip in [
            v4(10, 0, 0, 1),
            v4(172, 16, 5, 4),
            v4(192, 168, 1, 1),
            v4(127, 0, 0, 1),
            v4(169, 254, 1, 1),
            v4(100, 64, 0, 1),
            v4(100, 127, 255, 254),
            v4(0, 1, 2, 3),
            v4(192, 0, 2, 1),
            v4(192, 88, 99, 1),
            v4(198, 51, 100, 1),
            v4(203, 0, 113, 1),
            v4(198, 18, 0, 1),
            v4(224, 0, 0, 1),
            v4(240, 0, 0, 1),
            v4(255, 255, 255, 255),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            "fe80::1".parse().unwrap(),
            "fc00::1".parse().unwrap(),
            "fd12::1".parse().unwrap(),
            "ff02::1".parse().unwrap(),
            "2001:db8::1".parse().unwrap(),
            "3fff::1".parse().unwrap(),
            "3fff:0fff:ffff:ffff:ffff:ffff:ffff:ffff".parse().unwrap(),
            "::ffff:192.88.99.1".parse().unwrap(),
            "100::1".parse().unwrap(),
            "2001::1".parse().unwrap(),
            "::ffff:10.0.0.1".parse().unwrap(),
            "64:ff9b::a00:1".parse().unwrap(),
            "64:ff9b:1::808:808".parse().unwrap(),
            "2002:0a00:0001::1".parse().unwrap(),
            "2001:0:4137:9e76::1".parse().unwrap(),
        ] {
            assert!(!is_public_ip(ip), "{ip} must be refused");
        }
        for ip in [
            v4(8, 8, 8, 8),
            v4(1, 1, 1, 1),
            "2606:4700:4700::1111".parse().unwrap(),
            "2001:4860:4860::8888".parse().unwrap(),
            "::ffff:808:808".parse().unwrap(),
            "64:ff9b::808:808".parse().unwrap(),
            "2002:0808:0808::1".parse().unwrap(),
            "3fff:1000::1".parse().unwrap(),
            v4(192, 88, 98, 1),
            v4(192, 88, 100, 1),
        ] {
            assert!(is_public_ip(ip), "{ip} must be public");
        }
    }

    #[test]
    fn resolver_rejects_any_private_answer_and_ip_literals() {
        let resolver = |addrs: Vec<SocketAddr>| GuardedResolver {
            lookup: std::sync::Arc::new(move |_, _| Ok(addrs.clone())),
        };
        let resolve = |resolver: &GuardedResolver, uri: &str| {
            resolver.resolve(
                &Uri::try_from(uri).unwrap(),
                &ureq::Agent::config_builder().build(),
                NextTimeout::default(),
            )
        };
        let public: SocketAddr = "8.8.8.8:443".parse().unwrap();
        let private: SocketAddr = "10.0.0.1:443".parse().unwrap();

        assert!(resolve(&resolver(vec![public]), "https://example.com/").is_ok());
        assert!(resolve(&resolver(vec![public, private]), "https://example.com/").is_err());
        assert!(resolve(&resolver(vec![private]), "https://example.com/").is_err());
        assert!(resolve(&resolver(vec![]), "https://example.com/").is_err());
        // IP literals are judged without a lookup at all.
        assert!(resolve(&resolver(vec![public]), "http://127.0.0.1/").is_err());
        assert!(resolve(&resolver(vec![public]), "http://[::1]/").is_err());
        assert!(resolve(&resolver(vec![public]), "http://8.8.4.4/").is_ok());
    }

    #[test]
    fn fetcher_without_timers_still_bounds_the_wait() {
        // A current-thread runtime built without enable_time has no timer
        // driver, and constructing a Tokio timeout there would panic. The
        // shared timer thread enforces the deadline instead, so a fetch
        // queued behind a busy blocking worker still settles as Timeout
        // at the deadline, with queue time counted.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .expect("runtime without timers");
        let fetcher = UreqLinkPreviewFetcher::new();
        let mut options = FetchOptions::default();
        options.timeout = std::time::Duration::from_millis(30);
        let (result, elapsed) = runtime.block_on(async {
            let occupier = tokio::task::spawn_blocking(|| {
                thread::sleep(std::time::Duration::from_millis(300));
            });
            let started = wacore::time::Instant::now();
            let result = fetcher
                .generate_link_preview("https://example.com/", &options)
                .await;
            let elapsed = started.elapsed();
            let _ = occupier.await;
            (result, elapsed)
        });
        assert!(
            matches!(result, Err(LinkPreviewError::Timeout)),
            "queued fetch must time out at the deadline without timers, got {result:?}"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(250),
            "caller must not wait for the queued worker, took {elapsed:?}"
        );
    }

    #[test]
    fn deadline_wait_timeout_aborts_queued_work_before_it_starts() {
        // The single blocking worker stays busy past the deadline, so the
        // dummy job is still queued when the wait times out. Aborting the
        // handle must remove it from the queue instead of letting it run
        // after the caller already gave up.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .expect("runtime");
        let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let result = runtime.block_on({
            let started = std::sync::Arc::clone(&started);
            async move {
                let occupier = tokio::task::spawn_blocking(|| {
                    thread::sleep(std::time::Duration::from_millis(300));
                });
                let job_started = std::sync::Arc::clone(&started);
                let task = tokio::task::spawn_blocking(move || {
                    job_started.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(LinkPreview::builder().url("https://example.com/").build())
                });
                let timer = shared_timer().expect("shared timer starts");
                let deadline = wacore::time::Instant::now() + std::time::Duration::from_millis(30);
                let registration = timer
                    .reserve(deadline)
                    .expect("slot available below the cap");
                let wait = DeadlineWait {
                    task,
                    deadline,
                    timer,
                    registration: Some(registration),
                };
                let result = wait.await;
                let _ = occupier.await;
                result
            }
        });
        assert!(
            matches!(result, Err(LinkPreviewError::Timeout)),
            "queued wait must time out, got {result:?}"
        );
        thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            !started.load(std::sync::atomic::Ordering::SeqCst),
            "aborted queued work must never start"
        );
    }

    #[test]
    fn deadline_wait_drop_aborts_and_deregisters() {
        struct CountWake(std::sync::Arc<std::sync::atomic::AtomicUsize>);
        impl std::task::Wake for CountWake {
            fn wake(self: std::sync::Arc<Self>) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .expect("runtime");
        let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        runtime.block_on({
            let started = std::sync::Arc::clone(&started);
            async move {
                let occupier = tokio::task::spawn_blocking(|| {
                    thread::sleep(std::time::Duration::from_millis(300));
                });
                let job_started = std::sync::Arc::clone(&started);
                let task = tokio::task::spawn_blocking(move || {
                    job_started.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(LinkPreview::builder().url("https://example.com/").build())
                });
                // A dedicated timer instance keeps this assertion about
                // this wait only, unaffected by registrations that other
                // tests hold on the process-wide timer in parallel.
                let timer = SharedTimer::start().expect("timer thread starts");
                let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let waker = std::task::Waker::from(std::sync::Arc::new(CountWake(wakes)));
                let deadline = wacore::time::Instant::now() + std::time::Duration::from_secs(60);
                let reservation = timer
                    .reserve(deadline)
                    .expect("slot available below the cap");
                assert!(
                    timer.arm(reservation, &waker),
                    "arm fills the reserved slot"
                );
                let registration = reservation;
                let wait = DeadlineWait {
                    task,
                    deadline,
                    timer: std::sync::Arc::clone(&timer),
                    registration: Some(registration),
                };
                drop(wait);
                assert!(timer.is_empty(), "drop must deregister synchronously");
                let _ = occupier.await;
            }
        });
        thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            !started.load(std::sync::atomic::Ordering::SeqCst),
            "work aborted on drop must never start"
        );
    }

    #[test]
    fn shared_timer_registration_count_is_capped() {
        let timer = SharedTimer::start().expect("timer thread starts");
        let deadline = wacore::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut keys = Vec::new();
        for _ in 0..MAX_TIMER_REGISTRATIONS {
            keys.push(
                timer
                    .reserve(deadline)
                    .expect("slot available below the cap"),
            );
        }
        assert!(
            timer.reserve(deadline).is_none(),
            "reserve refuses a new slot at the cap"
        );
        let first = keys.pop().expect("one reservation");
        timer.cancel(first);
        let extra = timer
            .reserve(deadline)
            .expect("reserve accepts a slot after a cancellation");
        timer.cancel(extra);
        for key in keys {
            timer.cancel(key);
        }
    }

    #[test]
    fn arm_after_reservation_removed_times_out_without_growing_the_map() {
        struct CountWake(std::sync::Arc<std::sync::atomic::AtomicUsize>);
        impl std::task::Wake for CountWake {
            fn wake(self: std::sync::Arc<Self>) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let timer = SharedTimer::start().expect("timer thread starts");
        let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let waker = std::task::Waker::from(std::sync::Arc::new(CountWake(wakes)));
        let deadline = wacore::time::Instant::now() + std::time::Duration::from_secs(60);
        let key = timer
            .reserve(deadline)
            .expect("slot available below the cap");
        // Simulate the timer firing the reservation between the poll
        // deadline check and the arm lock.
        timer.cancel(key);
        assert!(
            !timer.arm(key, &waker),
            "arm reports the reserved slot is gone"
        );
        assert!(
            timer.is_empty(),
            "arm must not reinsert past the reserved slot"
        );

        // A wait holding the removed reservation settles as Timeout on
        // its first poll instead of staying pending. The single blocking
        // worker stays occupied behind a channel gate for the whole
        // poll, so the dummy job is still queued whenever the wait
        // settles and the outcome depends on poll order, not elapsed
        // time.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .expect("runtime");
        let job_started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        runtime.block_on({
            let timer = std::sync::Arc::clone(&timer);
            let job_started = std::sync::Arc::clone(&job_started);
            async move {
                let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
                let occupier = tokio::task::spawn_blocking(move || {
                    let _ = release_rx.recv();
                });
                let task = tokio::task::spawn_blocking({
                    let job_started = std::sync::Arc::clone(&job_started);
                    move || {
                        job_started.store(true, std::sync::atomic::Ordering::SeqCst);
                        Ok(LinkPreview::builder().url("https://example.com/").build())
                    }
                });
                let mut wait = std::pin::pin!(DeadlineWait {
                    task,
                    deadline,
                    timer,
                    registration: Some(key),
                });
                let mut cx = Context::from_waker(&waker);
                let polled = wait.as_mut().poll(&mut cx);
                assert!(
                    matches!(polled, Poll::Ready(Err(LinkPreviewError::Timeout))),
                    "missing reservation settles as timeout on first poll, got {polled:?}"
                );
                let _ = release_tx.send(());
                let _ = occupier.await;
            }
        });
        assert!(timer.is_empty(), "timed-out wait leaves no registration");
        thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            !job_started.load(std::sync::atomic::Ordering::SeqCst),
            "aborted queued work must never start"
        );
    }

    #[test]
    fn shared_timer_cancel_and_fire_leave_no_registration() {
        struct CountWake(std::sync::Arc<std::sync::atomic::AtomicUsize>);
        impl std::task::Wake for CountWake {
            fn wake(self: std::sync::Arc<Self>) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let timer = SharedTimer::start().expect("timer thread starts");
        let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let waker = std::task::Waker::from(std::sync::Arc::new(CountWake(wakes.clone())));
        let now = wacore::time::Instant::now();

        let key = timer
            .reserve(now + std::time::Duration::from_secs(60))
            .expect("slot available below the cap");
        assert!(timer.arm(key, &waker), "arm fills the reserved slot");
        timer.cancel(key);
        assert!(timer.is_empty(), "cancel removes the registration");

        // Reserve with a near deadline and arm immediately, so the
        // timer thread cannot fire the slot before the waker lands.
        let due_key = timer
            .reserve(now + std::time::Duration::from_millis(250))
            .expect("slot available below the cap");
        assert!(timer.arm(due_key, &waker), "arm fills the reserved slot");
        let deadline = wacore::time::Instant::now() + std::time::Duration::from_secs(2);
        while wakes.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(
                wacore::time::Instant::now() < deadline,
                "due registration must fire"
            );
            thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(timer.is_empty(), "firing removes the registration");
    }

    #[test]
    fn resolver_bounds_slow_lookups_by_the_caller_timeout() {
        let slow = GuardedResolver {
            lookup: std::sync::Arc::new(|_, _| {
                thread::sleep(std::time::Duration::from_millis(250));
                Ok(vec!["8.8.8.8:443".parse().unwrap()])
            }),
        };
        let config = ureq::Agent::config_builder().build();
        let uri = Uri::try_from("https://example.com/").unwrap();
        let timeout = NextTimeout {
            after: ureq::unversioned::transport::time::Duration::from_millis(10),
            reason: ureq::Timeout::Global,
            per_read: None,
            per_write: None,
        };
        let started = wacore::time::Instant::now();
        let error = slow
            .resolve(&uri, &config, timeout)
            .expect_err("slow lookup must time out");
        let elapsed = started.elapsed();
        assert!(
            matches!(error, ureq::Error::Timeout(ureq::Timeout::Global)),
            "{error:?}"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(200),
            "lookup must not outwait the caller budget, took {elapsed:?}"
        );
    }

    #[test]
    fn url_validation_requires_http_and_rejects_credentials() {
        assert!(parse_http_url("https://example.com/a?b=1").is_ok());
        assert!(parse_http_url("http://example.com").is_ok());
        assert!(parse_http_url("HTTPS://example.com/a?b=1").is_ok());
        assert!(parse_http_url("Http://example.com").is_ok());
        for bad in [
            "ftp://example.com/",
            "https://user:pw@example.com/",
            "https://user@example.com/",
            "example.com/no-scheme",
            "//example.com/scheme-relative",
            "",
        ] {
            assert!(parse_http_url(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn fetcher_without_tokio_runtime_errors_instead_of_panicking() {
        use std::future::Future as _;
        let fetcher = UreqLinkPreviewFetcher::new();
        let options = FetchOptions::default();
        let mut future =
            std::pin::pin!(fetcher.generate_link_preview("https://example.com/", &options));
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        let matched = matches!(
            future.as_mut().poll(&mut cx),
            Poll::Ready(Err(LinkPreviewError::Failed(message)))
                if message.contains("Tokio")
        );
        assert!(
            matched,
            "missing runtime must be a typed error, not a panic"
        );
    }

    #[test]
    fn redirect_resolution_covers_relative_shapes() {
        let base = "https://example.com/a/b/page.html?x=1";
        let cases = [
            ("https://other.example/x", "https://other.example/x"),
            ("//cdn.example/i.jpg", "https://cdn.example/i.jpg"),
            ("/rooted", "https://example.com/rooted"),
            ("?y=2", "https://example.com/a/b/page.html?y=2"),
            ("sibling", "https://example.com/a/b/sibling"),
            ("../up", "https://example.com/a/up"),
            ("./here", "https://example.com/a/b/here"),
            ("../../escape", "https://example.com/escape"),
        ];
        for (location, expected) in cases {
            assert_eq!(
                resolve_location(base, location).unwrap(),
                expected,
                "{location}"
            );
        }
        // Empty segments are preserved, and non-HTTP schemes are refused
        // instead of being rewritten onto this origin.
        assert_eq!(
            resolve_location(base, "/articles//latest").unwrap(),
            "https://example.com/articles//latest"
        );
        assert_eq!(
            resolve_location(base, "a//b").unwrap(),
            "https://example.com/a/b/a//b"
        );
        for location in [
            "mailto:editor@example.org",
            "data:text/html,hi",
            "javascript:alert(1)",
        ] {
            assert!(
                resolve_location(base, location).is_err(),
                "{location} must be refused"
            );
        }
    }

    #[test]
    fn fetch_preview_accepts_uppercase_schemes_and_redirects() {
        let html = b"<html><head><meta property=\"og:title\" content=\"Upper\"></head></html>";
        let (final_port, final_server) = serve_script(vec![(
            "/final".into(),
            http_response("200 OK", &[("Content-Type", "text/html")], html),
        )]);
        let redirect_target = format!("HTTP://preview.test:{final_port}/final");
        let (start_port, start_server) = serve_script(vec![(
            "/start".into(),
            http_response("302 Found", &[("Location", &redirect_target)], b""),
        )]);
        let agent = test_agent(SocketAddr::from(([127, 0, 0, 1], start_port)));
        let deadline = wacore::time::Instant::now() + std::time::Duration::from_secs(5);
        let start_url = format!("HTTP://preview.test:{start_port}/start");
        let preview = fetch_preview(&agent, &start_url, &FetchOptions::default(), deadline)
            .expect("uppercase HTTP scheme and redirect must succeed");
        start_server.join().expect("start server thread");
        final_server.join().expect("final server thread");
        assert_eq!(preview.title.as_deref(), Some("Upper"));
        assert_eq!(preview.url, start_url);
    }

    #[test]
    fn open_graph_parsing_handles_order_quotes_and_skips() {
        let html = r#"<html><head>
            <script>var s = "<meta property='og:title' content='scripted'>";</script>
            <!-- <meta property="og:title" content="commented"> -->
            <META CONTENT="Reversed &amp; Co" PROPERTY="og:title">
            <meta property='og:description' content='It&#8217;s fine &#x1F600;'>
            <meta name="twitter:title" content="Twitter loses">
            <meta content="/img/hero.jpg" property="og:image">
            <style>.x{content:"<meta property=og:title content=styled>"}</style>
            </head><body><meta property="og:title" content="too late"></body></html>"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("Reversed & Co"));
        assert_eq!(graph.description.as_deref(), Some("It’s fine 😀"));
        assert_eq!(graph.image.as_deref(), Some("/img/hero.jpg"));
    }

    #[test]
    fn parser_skips_quoted_markup_inside_unrecognized_tags() {
        let html = "<link data-x=\"<meta property='og:title' content='fake'>\">\
                    <meta property=\"og:title\" content=\"real\">";
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("real"));
    }

    #[test]
    fn parser_terminates_on_malformed_meta_attributes() {
        // The quote-aware tag scan and the attribute scanner disagree on
        // this input. Either way the parser must finish.
        let html = "<meta property=\"og:title\" content=a\"b>\
                    <meta property=\"og:description\" content=\"ok\">";
        let _graph = parse_open_graph(html.as_bytes());

        // Directly: an unquoted value stops at '>', and the next scan must
        // not stall on that delimiter.
        let attrs = parse_attributes(" property=\"og:title\" content=a>b");
        assert_eq!(attr(&attrs, "property"), Some("og:title"));
        assert_eq!(attr(&attrs, "content"), Some("a"));
    }

    #[test]
    fn open_graph_falls_back_to_twitter_and_title_tag() {
        let html = "<head><title> Doc &lt;Title&gt; </title><meta name=\"twitter:description\" content=\"TD\"></head>";
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title, None);
        assert_eq!(graph.document_title.as_deref(), Some("Doc <Title>"));
        assert_eq!(graph.description.as_deref(), Some("TD"));
    }

    #[test]
    fn open_graph_title_handles_quoted_gt_and_closing_tag_boundaries() {
        let html = r#"<head>
            <title data-label="a>b">Real Title</title>
            <meta property="og:description" content="After title">
        </head>"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.document_title.as_deref(), Some("Real Title"));
        assert_eq!(graph.description.as_deref(), Some("After title"));

        let html = "<head><title>About </titlebar></title></head>";
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.document_title.as_deref(), Some("About </titlebar>"));
    }

    #[test]
    fn open_graph_requires_tag_boundaries_on_head_script_and_style_closes() {
        let html = r#"<head>
            <header>banner</header>
            <meta property="og:title" content="After header">
        </head>"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("After header"));

        let html = r#"<head>
            <script>var a = "</scripture>"; var b = "<meta property='og:title' content='fake'>";</script>
            <meta property="og:title" content="Real script">
        </head>"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("Real script"));

        let html = r#"<head>
            <script data-x="</script>">var b = "<meta property='og:title' content='fake'>";</script>
            <meta property="og:title" content="Real quoted script">
        </head>"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("Real quoted script"));

        let html = r#"<head>
            <style>.a{content:"</stylesheet>"}/*<meta property="og:title" content="fake">*/</style>
            <meta property="og:title" content="Real style">
        </head>"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("Real style"));
    }

    #[test]
    fn open_graph_keeps_quoted_closing_tag_attributes_out_of_scanning() {
        let html = r#"<title>Doc</title data-x="><meta property='og:title' content='Fake'>"><meta property="og:title" content="Real">"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.document_title.as_deref(), Some("Doc"));
        assert_eq!(graph.title.as_deref(), Some("Real"));

        let html = r#"<title>T</title data-x="></head>"><meta property="og:title" content="Real">"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.document_title.as_deref(), Some("T"));
        assert_eq!(graph.title.as_deref(), Some("Real"));

        let html = r#"<script>var a = 1;</script data-x="><meta property='og:title' content='Fake'>"><meta property="og:title" content="Real">"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("Real"));
    }

    #[test]
    fn open_graph_does_not_open_quoted_values_inside_unquoted_values() {
        let html =
            r#"<script></script data-x=don't><meta property="og:title" content="Real"><!-- ' -->"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("Real"));

        let html = r#"<div data-x=don't><meta property="og:title" content="Real">"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("Real"));

        let html = r#"<title data-x=a"b>Doc</title><meta property="og:title" content="Real">"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.document_title.as_deref(), Some("Doc"));
        assert_eq!(graph.title.as_deref(), Some("Real"));

        let html =
            r#"<meta property="og:title" content=a"b><meta name="description" content="Desc">"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("a\"b"));
        assert_eq!(graph.description.as_deref(), Some("Desc"));
    }

    #[test]
    fn open_graph_scans_values_after_equals_prefixed_attribute_names() {
        let html = r#"<div =x="><meta property='og:title' content='fake'>"><meta property="og:title" content="Real">"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("Real"));

        let html = r#"<meta =x="><meta property='og:title' content='fake'>"><meta property="og:title" content="Real">"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("Real"));

        let html = r#"<title =x="a>b">Doc</title><meta property="og:title" content="Real">"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.document_title.as_deref(), Some("Doc"));
        assert_eq!(graph.title.as_deref(), Some("Real"));

        let html = r#"<script></script =x="><meta property='og:title' content='fake'>"><meta property="og:title" content="Real">"#;
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.title.as_deref(), Some("Real"));
    }

    #[test]
    fn description_priority_is_og_then_twitter_then_plain_regardless_of_order() {
        let html = "<head>\
            <meta name=\"description\" content=\"plain first\">\
            <meta name=\"twitter:description\" content=\"twitter second\">\
            </head>";
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.description.as_deref(), Some("twitter second"));

        let html = "<head>\
            <meta name=\"description\" content=\"plain first\">\
            <meta name=\"twitter:description\" content=\"twitter second\">\
            <meta property=\"og:description\" content=\"og third\">\
            </head>";
        let graph = parse_open_graph(html.as_bytes());
        assert_eq!(graph.description.as_deref(), Some("og third"));
    }

    #[test]
    fn entities_decode_named_and_numeric() {
        assert_eq!(decode_entities("a &amp; b"), "a & b");
        assert_eq!(decode_entities("&#233;&#xE9;"), "éé");
        // Long leading zero runs stay inside the numeric window and parse
        // to the same value.
        assert_eq!(decode_entities("&#0000000000233;"), "é");
        assert_eq!(decode_entities("&#x0000000000E9;"), "é");
        // Signed numeric references and NUL code points are not valid HTML
        // character references and stay literal rather than decoding.
        assert_eq!(decode_entities("&#+65;"), "&#+65;");
        assert_eq!(decode_entities("&#x+41;"), "&#x+41;");
        assert_eq!(decode_entities("&#X+41;"), "&#X+41;");
        assert_eq!(decode_entities("&#0;"), "&#0;");
        assert_eq!(decode_entities("&#x0;"), "&#x0;");
        assert_eq!(decode_entities("&#x0000;"), "&#x0000;");
        assert_eq!(decode_entities("&unknown; kept"), "&unknown; kept");
        assert_eq!(decode_entities("no semi &amp"), "no semi &amp");
        assert_eq!(decode_entities("plain"), "plain");
        // A second '&' ends the candidate: the first is literal, the
        // second entity still decodes.
        assert_eq!(decode_entities("&&amp;"), "&&");
        assert_eq!(decode_entities("&bogus;&amp;"), "&bogus;&");
        // A hostile run of ampersands with one distant semicolon stays
        // literal and scans linearly, not quadratically.
        let hostile = format!("{};", "&".repeat(50_000));
        assert_eq!(decode_entities(&hostile), hostile);
        let hostile = format!("&{};", "a".repeat(50_000));
        assert_eq!(decode_entities(&hostile), hostile);
    }

    fn minimal_jpeg() -> Vec<u8> {
        // SOI, APP0, APP1 (fake EXIF), SOF0 2x3, SOS + entropy bytes.
        let mut bytes = vec![0xFF, 0xD8];
        let app0: [u8; 4] = [0xFF, 0xE0, 0x00, 0x04];
        bytes.extend_from_slice(&app0);
        bytes.extend_from_slice(b"AB");
        let app1_payload = b"Exif\0\0secret-padding";
        bytes.extend_from_slice(&[0xFF, 0xE1]);
        bytes.extend_from_slice(&((app1_payload.len() + 2) as u16).to_be_bytes());
        bytes.extend_from_slice(app1_payload);
        bytes.extend_from_slice(&[0xFF, 0xC0]);
        bytes.extend_from_slice(&[0x00, 0x08, 0x08, 0x00, 0x03, 0x00, 0x02]);
        bytes.extend_from_slice(&[0x01]);
        bytes.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0x11, 0x22]);
        bytes
    }

    #[test]
    fn jpeg_dimensions_and_exif_strip() {
        let jpeg = minimal_jpeg();
        assert_eq!(jpeg_dimensions(&jpeg), Some((2, 3)));
        let stripped = strip_jpeg_exif(&jpeg);
        assert!(!stripped.windows(4).any(|w| w == b"Exif"));
        assert!(stripped.starts_with(&[0xFF, 0xD8, 0xFF, 0xE0]));
        assert_eq!(jpeg_dimensions(&stripped), Some((2, 3)));
        assert!(stripped.ends_with(&[0x11, 0x22]));
    }

    #[test]
    fn image_sniffing_reads_dimensions_without_decoding() {
        let mut png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&[0, 0, 0, 13]);
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(sniff_image(&png), Some((ImageKind::Png, Some((640, 480)))));

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&320u16.to_le_bytes());
        gif.extend_from_slice(&200u16.to_le_bytes());
        assert_eq!(sniff_image(&gif), Some((ImageKind::Gif, Some((320, 200)))));

        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&[0u8; 4]);
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(b"VP8X");
        webp.extend_from_slice(&10u32.to_le_bytes());
        webp.extend_from_slice(&[0u8; 4]);
        webp.extend_from_slice(&799u32.to_le_bytes()[..3]);
        webp.extend_from_slice(&599u32.to_le_bytes()[..3]);
        assert_eq!(
            sniff_image(&webp),
            Some((ImageKind::WebP, Some((800, 600))))
        );

        let mut webp_lossless = b"RIFF".to_vec();
        webp_lossless.extend_from_slice(&[0u8; 4]);
        webp_lossless.extend_from_slice(b"WEBPVP8L");
        webp_lossless.extend_from_slice(&5u32.to_le_bytes());
        webp_lossless.push(0x2F);
        // width-1 = 319 in 14 bits, height-1 = 199 in the next 14 bits.
        let packed: u32 = 319 | (199 << 14);
        webp_lossless.extend_from_slice(&packed.to_le_bytes());
        assert_eq!(
            sniff_image(&webp_lossless),
            Some((ImageKind::WebP, Some((320, 200))))
        );
        assert_eq!(sniff_image(b"not an image"), None);
    }

    struct LoopbackResolver(SocketAddr);

    impl std::fmt::Debug for LoopbackResolver {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("LoopbackResolver")
        }
    }

    impl Resolver for LoopbackResolver {
        fn resolve(
            &self,
            uri: &Uri,
            _config: &ureq::config::Config,
            _timeout: NextTimeout,
        ) -> Result<ResolvedSocketAddrs, ureq::Error> {
            let mut addrs = self.empty();
            let port = uri.authority().and_then(|a| a.port_u16()).unwrap_or(80);
            addrs.push(SocketAddr::new(self.0.ip(), port));
            Ok(addrs)
        }
    }

    fn test_agent(loopback: SocketAddr) -> ureq::Agent {
        let config = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .build();
        ureq::Agent::with_parts(
            config,
            DefaultConnector::default(),
            LoopbackResolver(loopback),
        )
    }

    fn http_response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        )
        .into_bytes();
        for (key, value) in headers {
            out.extend_from_slice(format!("{key}: {value}\r\n").as_bytes());
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(body);
        out
    }

    fn serve_script(script: Vec<(String, Vec<u8>)>) -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for (expected_path, response) in script {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let request = String::from_utf8_lossy(&buf);
                assert!(
                    request.contains(&format!("GET {expected_path} ")),
                    "expected GET {expected_path}, got: {}",
                    request.lines().next().unwrap_or_default()
                );
                stream.write_all(&response).unwrap();
            }
        });
        (port, handle)
    }

    #[test]
    fn fetch_preview_walks_redirects_and_attaches_small_jpeg() {
        let jpeg = minimal_jpeg();
        let html = "<html><head><title>Doc</title><meta property=\"og:title\" content=\"OG Title\">\
             <meta property=\"og:image\" content=\"/img.jpg\"></head></html>";
        let (port, server) = serve_script(vec![
            (
                "/start".into(),
                http_response("302 Found", &[("Location", "/page")], b""),
            ),
            (
                "/page".into(),
                http_response("200 OK", &[("Content-Type", "text/html")], html.as_bytes()),
            ),
            (
                "/img.jpg".into(),
                http_response("200 OK", &[("Content-Type", "image/jpeg")], &jpeg),
            ),
        ]);
        let agent = test_agent("127.0.0.1:0".parse().unwrap());
        let url = format!("http://127.0.0.1:{port}/start");
        // LoopbackResolver drives every host to the listener port taken
        // from the URI authority, so the port in the URL is what matters.
        let preview = fetch_preview(
            &agent,
            &url,
            &FetchOptions::default(),
            wacore::time::Instant::now() + std::time::Duration::from_secs(10),
        )
        .expect("preview fetch");
        server.join().expect("server");
        assert_eq!(preview.title.as_deref(), Some("OG Title"));
        let thumb = preview
            .jpeg_thumbnail
            .expect("small jpeg attached verbatim");
        assert!(
            !thumb.as_slice().windows(4).any(|w| w == b"Exif"),
            "EXIF stripped"
        );
        assert!(preview.hq_thumbnail_bytes.is_none());
    }

    #[test]
    fn fetch_preview_html_cap_truncates_before_meta_tags() {
        let html = "<head><meta property=\"og:title\" content=\"T\">\
                    <meta property=\"og:image\" content=\"big.jpg\"></head>";
        // One scripted response only: with the meta tags truncated away the
        // client must not go looking for an image.
        let (port, server) = serve_script(vec![(
            "/page".into(),
            http_response("200 OK", &[("Content-Type", "text/html")], html.as_bytes()),
        )]);
        let agent = test_agent("127.0.0.1:0".parse().unwrap());
        let mut options = FetchOptions::default();
        options.max_html_bytes = 16;
        // A 16-byte HTML cap truncates before the meta tags. The fetch
        // still completes and degrades to an empty preview.
        let preview = fetch_preview(
            &agent,
            &format!("http://127.0.0.1:{port}/page"),
            &options,
            wacore::time::Instant::now() + std::time::Duration::from_secs(10),
        )
        .expect("capped fetch completes");
        server.join().expect("server");
        assert_eq!(preview.title, None);
    }

    #[test]
    fn fetch_preview_never_attaches_a_truncated_image() {
        let jpeg = minimal_jpeg();
        let html = "<head><meta property=\"og:title\" content=\"T\">\
                    <meta property=\"og:image\" content=\"img.jpg\"></head>";
        let (port, server) = serve_script(vec![
            (
                "/page".into(),
                http_response("200 OK", &[("Content-Type", "text/html")], html.as_bytes()),
            ),
            (
                "/img.jpg".into(),
                http_response("200 OK", &[("Content-Type", "image/jpeg")], &jpeg),
            ),
        ]);
        let agent = test_agent("127.0.0.1:0".parse().unwrap());
        let mut options = FetchOptions::default();
        // Below the JPEG size, so the download proves truncated. The
        // sniffable header prefix must not become a thumbnail.
        options.max_image_bytes = 10;
        let preview = fetch_preview(
            &agent,
            &format!("http://127.0.0.1:{port}/page"),
            &options,
            wacore::time::Instant::now() + std::time::Duration::from_secs(10),
        )
        .expect("preview fetch still succeeds without a thumbnail");
        server.join().expect("server");
        assert_eq!(preview.title.as_deref(), Some("T"));
        assert!(preview.jpeg_thumbnail.is_none());
        assert!(preview.hq_thumbnail.is_none());
        assert!(preview.hq_thumbnail_bytes.is_none());
    }

    #[test]
    fn fetch_preview_returns_hq_bytes_for_large_jpeg_within_caps() {
        let mut big_jpeg = minimal_jpeg();
        big_jpeg.extend(std::iter::repeat_n(0xAB, SMALL_JPEG_MAX_BYTES + 16));
        let html = "<head><meta property=\"og:title\" content=\"T\">\
                    <meta property=\"og:image\" content=\"big.jpg\"></head>";
        let (port, server) = serve_script(vec![
            (
                "/page".into(),
                http_response("200 OK", &[("Content-Type", "text/html")], html.as_bytes()),
            ),
            (
                "/big.jpg".into(),
                http_response("200 OK", &[("Content-Type", "image/jpeg")], &big_jpeg),
            ),
        ]);
        let agent = test_agent("127.0.0.1:0".parse().unwrap());
        let preview = fetch_preview(
            &agent,
            &format!("http://127.0.0.1:{port}/page"),
            &FetchOptions::default(),
            wacore::time::Instant::now() + std::time::Duration::from_secs(10),
        )
        .expect("preview fetch");
        server.join().expect("server");
        assert!(preview.jpeg_thumbnail.is_none());
        let bytes = preview.hq_thumbnail_bytes.expect("hq bytes returned");
        assert!(!bytes.windows(4).any(|w| w == b"Exif"), "EXIF stripped");
        let hq = preview.hq_thumbnail.expect("hq skeleton");
        assert_eq!(hq.width, Some(2));
        assert_eq!(hq.height, Some(3));
    }

    fn gzip_bytes(parts: &[&str]) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        let mut out = Vec::new();
        for part in parts {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(part.as_bytes()).unwrap();
            out.extend_from_slice(&encoder.finish().unwrap());
        }
        out
    }

    #[test]
    fn fetcher_times_out_while_waiting_for_a_blocking_worker() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .expect("runtime");
        let fetcher = UreqLinkPreviewFetcher::new();
        let mut options = FetchOptions::default();
        options.timeout = std::time::Duration::from_millis(30);
        let (result, elapsed) = runtime.block_on(async {
            // Occupy the single blocking worker so the fetch task queues.
            let occupier = tokio::task::spawn_blocking(|| {
                thread::sleep(std::time::Duration::from_millis(300));
            });
            let started = wacore::time::Instant::now();
            let result = fetcher
                .generate_link_preview("https://example.com/", &options)
                .await;
            let elapsed = started.elapsed();
            let _ = occupier.await;
            (result, elapsed)
        });
        assert!(
            matches!(result, Err(LinkPreviewError::Timeout)),
            "queued fetch must time out at the deadline, got {result:?}"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(250),
            "caller must not wait for the queued worker, took {elapsed:?}"
        );
    }

    #[test]
    fn fetch_preview_reads_multi_member_gzip() {
        let body = gzip_bytes(&[
            "<head><meta property=\"og:title\" content=\"First\">",
            "<meta property=\"og:description\" content=\"Second member\"></head>",
        ]);
        let (port, server) = serve_script(vec![(
            "/page".into(),
            http_response(
                "200 OK",
                &[("Content-Type", "text/html"), ("Content-Encoding", "gzip")],
                &body,
            ),
        )]);
        let agent = test_agent("127.0.0.1:0".parse().unwrap());
        let preview = fetch_preview(
            &agent,
            &format!("http://127.0.0.1:{port}/page"),
            &FetchOptions::default(),
            wacore::time::Instant::now() + std::time::Duration::from_secs(10),
        )
        .expect("multi-member gzip fetch");
        server.join().expect("server");
        assert_eq!(preview.title.as_deref(), Some("First"));
        assert_eq!(preview.description.as_deref(), Some("Second member"));
    }

    #[test]
    fn fetch_preview_reports_body_timeouts_as_timeouts() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 64\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            thread::sleep(std::time::Duration::from_millis(300));
            let _ = stream.write_all(b"<head></head>");
        });
        let agent = test_agent("127.0.0.1:0".parse().unwrap());
        let mut options = FetchOptions::default();
        options.timeout = std::time::Duration::from_millis(30);
        let deadline = wacore::time::Instant::now() + options.timeout;
        let error = fetch_preview(
            &agent,
            &format!("http://127.0.0.1:{port}/page"),
            &options,
            deadline,
        )
        .expect_err("body stall must fail");
        server.join().expect("server");
        assert!(
            matches!(error, LinkPreviewError::Timeout),
            "body timeout must stay a Timeout, got {error:?}"
        );
    }

    #[test]
    fn jpeg_dimensions_rejects_truncated_sof_and_stops_at_eoi() {
        // SOF0 claiming len=4 (too short for height/width) followed by trailing bytes
        // that would otherwise be misread as dimensions.
        let mut short_sof = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x04, 0x08, 0x00];
        short_sof.extend_from_slice(&[0x01, 0x02, 0x03, 0x04]);
        assert_eq!(jpeg_dimensions(&short_sof), None);

        // EOI before any SOF must stop scanning instead of reading trailing data.
        let mut after_eoi = vec![0xFF, 0xD8, 0xFF, 0xD9];
        after_eoi.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x08, 0x08, 0x00, 0x03, 0x00, 0x02, 0x01]);
        assert_eq!(jpeg_dimensions(&after_eoi), None);
    }

    #[test]
    fn strip_jpeg_exif_stops_on_invalid_length_and_preserves_eoi() {
        // Segment length < 2 is invalid in JPEG; must not emit a truncated marker.
        let bad_len = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x02];
        assert_eq!(strip_jpeg_exif(&bad_len), vec![0xFF, 0xD8]);

        let bad_len_one = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x01, 0xFF, 0xDA, 0x00, 0x02];
        assert_eq!(strip_jpeg_exif(&bad_len_one), vec![0xFF, 0xD8]);

        // Trailing 2-byte EOI marker must be preserved instead of dropped.
        let metadata_only_with_eoi = vec![
            0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x06, b'E', b'x', b'i', b'f', 0xFF, 0xD9,
        ];
        assert_eq!(
            strip_jpeg_exif(&metadata_only_with_eoi),
            vec![0xFF, 0xD8, 0xFF, 0xD9]
        );
    }

    #[test]
    fn sniff_image_validates_png_ihdr_and_webp_chunk_framing() {
        // PNG whose first chunk is not IHDR must not fabricate dimensions.
        let mut wrong_chunk = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        wrong_chunk.extend_from_slice(&13u32.to_be_bytes());
        wrong_chunk.extend_from_slice(b"tEXt");
        wrong_chunk.extend_from_slice(&640u32.to_be_bytes());
        wrong_chunk.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(sniff_image(&wrong_chunk), Some((ImageKind::Png, None)));

        // PNG with invalid IHDR length (!= 13) must not report dimensions.
        let mut short_ihdr = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        short_ihdr.extend_from_slice(&4u32.to_be_bytes());
        short_ihdr.extend_from_slice(b"IHDR");
        short_ihdr.extend_from_slice(&640u32.to_be_bytes());
        short_ihdr.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(sniff_image(&short_ihdr), Some((ImageKind::Png, None)));

        // WebP VP8X declaring chunk_size < 10 must not read past the chunk.
        let mut short_vp8x = b"RIFF".to_vec();
        short_vp8x.extend_from_slice(&[0u8; 4]);
        short_vp8x.extend_from_slice(b"WEBPVP8X");
        short_vp8x.extend_from_slice(&4u32.to_le_bytes());
        short_vp8x.extend_from_slice(&[0u8; 4]);
        short_vp8x.extend_from_slice(&799u32.to_le_bytes()[..3]);
        short_vp8x.extend_from_slice(&599u32.to_le_bytes()[..3]);
        assert_eq!(sniff_image(&short_vp8x), Some((ImageKind::WebP, None)));

        // WebP lossy VP8 without the 0x9D 0x01 0x2A keyframe start code must be rejected,
        // while a valid VP8 keyframe parses its dimensions.
        let mut bad_vp8 = b"RIFF".to_vec();
        bad_vp8.extend_from_slice(&[0u8; 4]);
        bad_vp8.extend_from_slice(b"WEBPVP8 ");
        bad_vp8.extend_from_slice(&10u32.to_le_bytes());
        bad_vp8.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0x01, 0xF0, 0x00]);
        assert_eq!(sniff_image(&bad_vp8), Some((ImageKind::WebP, None)));

        let mut good_vp8 = b"RIFF".to_vec();
        good_vp8.extend_from_slice(&[0u8; 4]);
        good_vp8.extend_from_slice(b"WEBPVP8 ");
        good_vp8.extend_from_slice(&10u32.to_le_bytes());
        good_vp8.extend_from_slice(&[0x00, 0x00, 0x00, 0x9D, 0x01, 0x2A]);
        good_vp8.extend_from_slice(&320u16.to_le_bytes());
        good_vp8.extend_from_slice(&240u16.to_le_bytes());
        assert_eq!(
            sniff_image(&good_vp8),
            Some((ImageKind::WebP, Some((320, 240))))
        );

        // An interframe VP8 (frame-tag low bit set) must not yield
        // dimensions even with a valid start code, so only keyframes parse.
        let mut interframe_vp8 = b"RIFF".to_vec();
        interframe_vp8.extend_from_slice(&[0u8; 4]);
        interframe_vp8.extend_from_slice(b"WEBPVP8 ");
        interframe_vp8.extend_from_slice(&10u32.to_le_bytes());
        interframe_vp8.extend_from_slice(&[0x01, 0x00, 0x00, 0x9D, 0x01, 0x2A]);
        interframe_vp8.extend_from_slice(&320u16.to_le_bytes());
        interframe_vp8.extend_from_slice(&240u16.to_le_bytes());
        assert_eq!(sniff_image(&interframe_vp8), Some((ImageKind::WebP, None)));
    }
}
