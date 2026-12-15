//! The Streamable HTTP transport (the specification, 4.7 and 3.10).
//!
//! Every JSON-RPC message is a POST, answered with `application/json` or
//! with a `text/event-stream` that carries the answer. A stream that breaks
//! after an event with an id is taken up again with `Last-Event-ID`. The
//! session id the server hands out is kept and the session deleted at the
//! end. After `notifications/initialized` one more stream is opened with
//! GET, for what the server has to say on its own; a server that answers
//! 405 offers none.
//!
//! With an OAuth provider every request carries the stored access token. A
//! 401, or a 403 that says the token lacks a scope, is handled once per
//! request: the token is renewed, or the provider is left with the address
//! the user has to visit.

use super::{
    model::{is_loopback_host, secure_url, Values, HEADER_BAD, HTTPS_REQUIRED, URL_BAD},
    net::{BodyFault, Net, REDIRECT_REFUSED, UNREACHABLE, USER_AGENT},
    oauth::{self, merge_scopes, Challenge, Outcome, Provider, NEEDS_USER},
    protocol::{
        classify, clean, notification_frame, request_frame, server_request_reply, Incoming, Wire,
        BAD_RESPONSE, TOO_LARGE,
    },
    sse::SseParser,
    zeroize::SecretString,
    Failure, FailureKind,
};
use rand::RngCore;
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER},
    redirect::Policy,
    Client, Method, Response,
};
use serde_json::Value;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use url::Url;

/// Largest message, in a JSON body or as one event of a stream.
pub(super) const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
/// What is read of the body of an error, and what is shown of it.
const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;
const MAX_ERROR_BODY_CHARS: usize = 500;
const MAX_SESSION_ID_BYTES: usize = 1024;
/// How often a broken response stream is taken up again.
const MAX_RECONNECTS: u32 = 5;
/// Maximum HTTP 429 / 503 backoff retries for a single JSON-RPC POST.
const MAX_HTTP_RETRIES: u32 = 3;
const RETRY_AFTER_MIN: Duration = Duration::from_millis(100);
const RETRY_AFTER_MAX: Duration = Duration::from_secs(30);
const DEFAULT_BACKOFF_BASE: Duration = Duration::from_millis(500);
const DEFAULT_BACKOFF_MAX: Duration = Duration::from_secs(15);
/// Slice interval used to poll cancellation and deadlines while reading a
/// response body or SSE stream.
const READ_SLICE: Duration = Duration::from_millis(200);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(20);
const CLIENT_FAILED: &str = "네트워크 작업을 시작하지 못했습니다.";
const SESSION_HEADER: &str = "mcp-session-id";
const VERSION_HEADER: &str = "mcp-protocol-version";
const LAST_EVENT_HEADER: &str = "last-event-id";
const POST_ACCEPT: &str = "application/json, text/event-stream";
const EVENT_STREAM: &str = "text/event-stream";
const TOOLS_LIST_CHANGED_METHOD: &str = "notifications/tools/list_changed";
/// The headers of the connection itself: a stored header of these names is
/// not sent.
const FRAMING_HEADERS: [&str; 4] = ["host", "content-length", "transfer-encoding", "connection"];

pub(super) const SESSION_EXPIRED: &str = "MCP 세션이 만료되었습니다.";
pub(super) const UNSUPPORTED_CONTENT_TYPE: &str = "지원하지 않는 MCP 응답 형식입니다.";
pub(super) const NO_RESPONSE: &str = "MCP 서버가 요청에 응답을 싣지 않았습니다.";
const READ_FAILED: &str = "MCP 서버의 응답을 끝까지 읽지 못했습니다.";

fn stream_failed(reason: &str) -> Failure {
    Failure::other(format!("MCP 응답 스트림이 끊겼습니다: {reason}"))
}

/// HTTP status & transport retry classification model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HttpRetryDecision {
    /// Retryable HTTP 429 / 503 where the server explicitly declined to execute
    /// the request yet.
    RetryAfter {
        delay: Duration,
        reason: &'static str,
    },
    /// OAuth 401 or 403 `insufficient_scope` (handled once via single-flight).
    RefreshAuth {
        challenge: Challenge,
        insufficient_scope: bool,
    },
    /// HTTP 404 when `Mcp-Session-Id` is active. Idempotent methods may surface
    /// session expiry cleanly; non-idempotent `tools/call` must never re-run.
    SessionExpired,
    /// Non-retryable terminal error.
    Terminal(Failure),
}

/// SSE reconnection state machine (`Last-Event-ID`).
#[derive(Debug)]
struct SseResumeState {
    last_event_id: Option<String>,
    server_retry_hint: Option<Duration>,
    attempts: u32,
    max_attempts: u32,
}

impl SseResumeState {
    fn new(max_attempts: u32) -> Self {
        Self {
            last_event_id: None,
            server_retry_hint: None,
            attempts: 0,
            max_attempts,
        }
    }

    fn next_delay(&self, base: Reconnect) -> Duration {
        self.server_retry_hint
            .unwrap_or_else(|| base.delay(self.attempts))
    }
}

/// Hook notifying the upper layer of asynchronous server-initiated stream
/// events without mutating any in-flight turn snapshot.
pub(super) type ServerNoticeSink = Arc<dyn Fn(ServerNotice) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ServerNotice {
    ToolsListChanged,
    StreamClosed,
}

/// How long to wait before a broken stream is taken up again, when the
/// server did not say.
#[derive(Clone, Copy, Debug)]
pub(super) struct Reconnect {
    pub base: Duration,
    pub max: Duration,
}

impl Reconnect {
    fn delay(self, attempt: u32) -> Duration {
        self.base
            .saturating_mul(2u32.saturating_pow(attempt))
            .min(self.max)
    }

    fn jittered_http_backoff(self, attempt: u32) -> Duration {
        let base = self.base.min(DEFAULT_BACKOFF_BASE);
        let max = self.max.min(DEFAULT_BACKOFF_MAX).max(base);
        let raw = base
            .saturating_mul(2u32.saturating_pow(attempt))
            .min(max);
        let millis = raw.as_millis() as u64;
        if millis <= 4 {
            return raw;
        }
        // Apply 75%..=100% jitter to prevent synchronized thundering herds.
        let quarter = (millis / 4).max(1);
        let jitter = rand::rng().next_u64() % (quarter + 1);
        Duration::from_millis(millis.saturating_sub(quarter).saturating_add(jitter))
    }
}

/// Parses `Retry-After` (integer seconds or RFC 9110 IMF-fixdate HTTP-date)
/// and clamps the resulting wait to `[100ms, 30s]`.
pub(super) fn parse_retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(seconds) = raw.parse::<u64>() {
        return Some(Duration::from_secs(seconds).clamp(RETRY_AFTER_MIN, RETRY_AFTER_MAX));
    }
    let target = parse_imf_fixdate(raw)?;
    let wait = target.duration_since(now).unwrap_or(Duration::ZERO);
    Some(wait.clamp(RETRY_AFTER_MIN, RETRY_AFTER_MAX))
}

fn parse_imf_fixdate(value: &str) -> Option<SystemTime> {
    // RFC 9110 IMF-fixdate: "Sun, 06 Nov 1994 08:49:37 GMT"
    let (_, rest) = value.split_once(',')?;
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() != 5 || parts[4] != "GMT" {
        return None;
    }
    let day: u32 = parts[0].parse().ok()?;
    let month: u32 = match parts[1] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts[2].parse().ok()?;
    if year < 1970 || !(1..=31).contains(&day) {
        return None;
    }
    let mut hms = parts[3].split(':');
    let hour: u64 = hms.next()?.parse().ok()?;
    let min: u64 = hms.next()?.parse().ok()?;
    let sec: u64 = hms.next()?.parse().ok()?;
    if hms.next().is_some() || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    let total_secs = (days as u64)
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + min * 60 + sec.min(59))?;
    UNIX_EPOCH.checked_add(Duration::from_secs(total_secs))
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if leap { 29 } else { 28 }
        }
        _ => return None,
    };
    if day == 0 || day > max_day {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    (days >= 0).then_some(days)
}

fn is_idempotent_rpc(method: &str) -> bool {
    matches!(
        method,
        "initialize" | "tools/list" | "ping" | "resources/list" | "prompts/list"
    )
}

fn content_type(headers: &HeaderMap) -> String {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

enum PollStep<T> {
    Ready(T),
    TimedOut,
    Cancelled,
}

struct HttpWire<'a, 'p> {
    net: &'a Net,
    runtime: tokio::runtime::Runtime,
    client: Client,
    url: Url,
    /// The headers the user stored.
    headers: HeaderMap,
    auth: Option<&'a mut Provider<'p>>,
    shared_token: Arc<RwLock<Option<SecretString>>>,
    notice_sink: Option<ServerNoticeSink>,
    session: Option<HeaderValue>,
    version: Option<HeaderValue>,
    cancel: &'a AtomicBool,
    reconnect: Reconnect,
    /// Set when an in-flight POST was aborted mid-flight before receiving headers,
    /// retiring this connection after best-effort `notifications/cancelled` so
    /// `McpSession` opens a clean session for subsequent calls.
    aborted_inflight_post: bool,
    /// The stream of the server's own, while it is open.
    listener: Option<ServerStream>,
}

impl HttpWire<'_, '_> {
    /// Constructs and drives a future produced by `make_fut` inside this
    /// connection's single-threaded Tokio runtime in `READ_SLICE` (200ms)
    /// intervals without spawning any OS thread. Constructing the future inside
    /// `block_on` guarantees an active Tokio reactor for hyper/reqwest timers,
    /// and dropping `fut` (and any `reqwest::Response` owned by the caller) on
    /// cancel or deadline expiry closes the underlying socket immediately.
    fn poll_future<M, F, T>(&self, deadline: Instant, make_fut: M) -> PollStep<T>
    where
        M: FnOnce() -> F,
        F: std::future::Future<Output = T>,
    {
        let cancel = self.cancel;
        self.runtime.block_on(async move {
            if cancel.load(Ordering::Acquire) {
                return PollStep::Cancelled;
            }
            if Instant::now() >= deadline {
                return PollStep::TimedOut;
            }
            let fut = make_fut();
            tokio::pin!(fut);
            loop {
                if cancel.load(Ordering::Acquire) {
                    return PollStep::Cancelled;
                }
                let now = Instant::now();
                if now >= deadline {
                    return PollStep::TimedOut;
                }
                let slice = READ_SLICE.min(deadline.saturating_duration_since(now));
                if let Ok(output) = tokio::time::timeout(slice, &mut fut).await {
                    return PollStep::Ready(output);
                }
            }
        })
    }

    fn read_error_prefix(&self, mut response: Response) -> String {
        let deadline = Instant::now() + REPLY_TIMEOUT;
        let mut body = Vec::new();
        while body.len() < MAX_ERROR_BODY_BYTES {
            match self.poll_future(deadline, || response.chunk()) {
                PollStep::Ready(Ok(Some(chunk))) => {
                    let take = (MAX_ERROR_BODY_BYTES - body.len()).min(chunk.len());
                    body.extend_from_slice(&chunk[..take]);
                    if chunk.len() > take {
                        break;
                    }
                }
                _ => break,
            }
        }
        String::from_utf8_lossy(&body).into_owned()
    }

    fn sync_shared_token(&self, token: Option<SecretString>) {
        let mut guard = self
            .shared_token
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = token;
    }

    /// The headers of a request: the stored ones, and on top of them what
    /// the transport itself says.
    fn request_headers(
        &self,
        accept: &'static str,
        json_body: bool,
        last_event: Option<&str>,
        token: Option<&str>,
    ) -> HeaderMap {
        let mut headers = self.headers.clone();
        headers.insert(ACCEPT, HeaderValue::from_static(accept));
        if json_body {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        if let Some(session) = &self.session {
            headers.insert(SESSION_HEADER, session.clone());
        }
        if let Some(version) = &self.version {
            headers.insert(VERSION_HEADER, version.clone());
        }
        if let Some(id) = last_event.and_then(|id| HeaderValue::from_str(id).ok()) {
            headers.insert(LAST_EVENT_HEADER, id);
        }
        if let Some(token) = token {
            let bearer_text = SecretString::new(format!("Bearer {token}"));
            if let Ok(mut bearer) = HeaderValue::from_str(bearer_text.expose()) {
                bearer.set_sensitive(true);
                headers.insert(AUTHORIZATION, bearer);
            }
        }
        headers
    }

    fn classify_auth_challenge(status: u16, headers: &HeaderMap) -> Option<HttpRetryDecision> {
        let challenge = Challenge::of(headers);
        let insufficient_scope =
            status == 403 && challenge.error.as_deref() == Some("insufficient_scope");
        if status == 401 || insufficient_scope {
            Some(HttpRetryDecision::RefreshAuth {
                challenge,
                insufficient_scope,
            })
        } else {
            None
        }
    }

    fn classify_non_success(
        &self,
        response: Response,
        attempt: u32,
        allow_backoff: bool,
    ) -> HttpRetryDecision {
        let status = response.status().as_u16();
        if allow_backoff && attempt < MAX_HTTP_RETRIES && matches!(status, 429 | 503) {
            let delay = parse_retry_after(response.headers(), SystemTime::now())
                .unwrap_or_else(|| self.reconnect.jittered_http_backoff(attempt));
            let reason = if status == 429 {
                "rate_limited"
            } else {
                "service_unavailable"
            };
            return HttpRetryDecision::RetryAfter { delay, reason };
        }
        if matches!(status, 401 | 403) {
            return HttpRetryDecision::Terminal(Failure::new(
                FailureKind::AuthRequired,
                format!("MCP 서버가 인증을 요구합니다(HTTP {status})."),
            ));
        }
        if status == 404 && self.session.is_some() {
            return HttpRetryDecision::SessionExpired;
        }
        let body = clean(&self.read_error_prefix(response), MAX_ERROR_BODY_CHARS);
        HttpRetryDecision::Terminal(Failure::other(format!(
            "MCP HTTP 요청이 실패했습니다(상태 {status}): {body}"
        )))
    }

    /// One request, with the authorization handled once via per-server
    /// single-flight locking inside [`oauth::authorize`] (the specification,
    /// 3.10). The response comes back whatever its status.
    fn send(
        &mut self,
        method: Method,
        body: Option<&str>,
        accept: &'static str,
        last_event: Option<&str>,
        deadline: Instant,
    ) -> Result<Response, Failure> {
        let mut handled = false;
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(Failure::cancelled());
            }
            if !secure_url(&self.url) {
                return Err(Failure::other(HTTPS_REQUIRED));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Failure::timeout());
            }
            let token = self
                .auth
                .as_ref()
                .and_then(|provider| provider.access_token_secret());
            self.sync_shared_token(token.clone());
            let headers = self.request_headers(
                accept,
                body.is_some(),
                last_event,
                token.as_ref().map(SecretString::expose),
            );
            let client = self.client.clone();
            let url = self.url.clone();
            let req_method = method.clone();
            let req_body = body.map(str::to_owned);
            let is_post = method == Method::POST;
            let response = match self.poll_future(deadline, move || {
                let mut req = client.request(req_method, url).timeout(left).headers(headers);
                if let Some(payload) = req_body {
                    req = req.body(payload);
                }
                req.send()
            }) {
                PollStep::Cancelled => {
                    if is_post {
                        self.aborted_inflight_post = true;
                    }
                    return Err(Failure::cancelled());
                }
                PollStep::TimedOut => return Err(Failure::timeout()),
                PollStep::Ready(Err(error)) => {
                    return Err(if error.is_timeout() {
                        Failure::timeout()
                    } else {
                        Failure::new(FailureKind::Network, UNREACHABLE)
                    });
                }
                PollStep::Ready(Ok(response)) => response,
            };
            if response.status().is_redirection() {
                return Err(Failure::other(REDIRECT_REFUSED));
            }
            let status = response.status().as_u16();
            if handled || self.auth.is_none() {
                return Ok(response);
            }
            let Some(HttpRetryDecision::RefreshAuth {
                challenge,
                insufficient_scope,
            }) = Self::classify_auth_challenge(status, response.headers())
            else {
                return Ok(response);
            };
            handled = true;
            let Some(provider) = self.auth.as_deref_mut() else {
                return Ok(response);
            };
            drop(response);
            provider.set_stale_access_token(if insufficient_scope {
                None
            } else {
                token.clone()
            });
            let scope = if insufficient_scope {
                // More is asked for than the token has: a step up.
                let granted = provider.credential().token("scope").map(str::to_owned);
                merge_scopes(granted.as_deref(), challenge.scope.as_deref())
            } else {
                challenge.scope.clone()
            };
            let request = oauth::Request {
                code: None,
                scope,
                resource_metadata_url: challenge.resource_metadata.clone(),
                skip_refresh: insufficient_scope,
            };
            match oauth::authorize(self.net, provider, &request) {
                Ok(Outcome::Authorized) => {
                    let refreshed = provider.access_token_secret();
                    self.sync_shared_token(refreshed);
                }
                Ok(Outcome::Redirect) => {
                    return Err(Failure::new(FailureKind::AuthRequired, NEEDS_USER))
                }
                Err(error) => return Err(error.into_failure()),
            }
        }
    }

    fn capture_session(&mut self, response: &Response) {
        if self.session.is_none() {
            self.session = response
                .headers()
                .get(SESSION_HEADER)
                .filter(|id| !id.is_empty() && id.len() <= MAX_SESSION_ID_BYTES)
                .cloned();
        }
    }

    /// The response of a request that worked, or what its status means.
    fn accepted(&mut self, response: Response, idempotent: bool) -> Result<Response, Failure> {
        if response.status().is_success() {
            self.capture_session(&response);
            return Ok(response);
        }
        match self.classify_non_success(response, MAX_HTTP_RETRIES, false) {
            HttpRetryDecision::SessionExpired => Err(if idempotent {
                Failure::other(SESSION_EXPIRED)
            } else {
                Failure::unknown_effect(SESSION_EXPIRED)
            }),
            HttpRetryDecision::Terminal(failure) => Err(failure),
            HttpRetryDecision::RetryAfter { .. } | HttpRetryDecision::RefreshAuth { .. } => {
                Err(Failure::other(READ_FAILED))
            }
        }
    }

    /// Sends a JSON-RPC POST, backing off on HTTP 429 / 503 up to
    /// `MAX_HTTP_RETRIES` within `deadline`, while never auto-retrying
    /// non-idempotent requests on transport drops or HTTP 404 session expiry.
    fn post_rpc(
        &mut self,
        frame: &str,
        idempotent: bool,
        deadline: Instant,
    ) -> Result<Response, Failure> {
        let mut attempt = 0;
        loop {
            let response = self
                .send(Method::POST, Some(frame), POST_ACCEPT, None, deadline)
                .map_err(|failure| {
                    if !idempotent
                        && matches!(failure.kind, FailureKind::Network | FailureKind::Timeout)
                    {
                        failure.with_unknown_effect()
                    } else {
                        failure
                    }
                })?;
            if response.status().is_success() {
                self.capture_session(&response);
                return Ok(response);
            }
            match self.classify_non_success(response, attempt, true) {
                HttpRetryDecision::RetryAfter { delay, reason: _ } => {
                    self.wait(delay, deadline)?;
                    attempt += 1;
                }
                HttpRetryDecision::SessionExpired => {
                    return Err(if idempotent {
                        Failure::other(SESSION_EXPIRED)
                    } else {
                        Failure::unknown_effect(SESSION_EXPIRED)
                    });
                }
                HttpRetryDecision::Terminal(failure) => return Err(failure),
                HttpRetryDecision::RefreshAuth { .. } => {
                    return Err(Failure::new(
                        FailureKind::AuthRequired,
                        "MCP 서버가 인증을 요구합니다.",
                    ));
                }
            }
        }
    }

    /// Waits before a stream is taken up again; the request's own limit and
    /// a cancellation end the wait.
    fn wait(&self, delay: Duration, deadline: Instant) -> Result<(), Failure> {
        let until = Instant::now() + delay;
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(Failure::cancelled());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(Failure::timeout());
            }
            if now >= until {
                return Ok(());
            }
            std::thread::sleep(POLL.min(until - now).min(deadline - now));
        }
    }

    /// Cancellation-responsive body reader checking `self.cancel` and
    /// `deadline` every `READ_SLICE` (200ms) on the connection's Tokio runtime
    /// without spawning reader threads.
    fn read_body_cancellable(
        &self,
        mut response: Response,
        limit: usize,
        deadline: Instant,
    ) -> Result<Vec<u8>, Result<BodyFault, Failure>> {
        let mut body = Vec::new();
        loop {
            match self.poll_future(deadline, || response.chunk()) {
                PollStep::Cancelled => return Err(Err(Failure::cancelled())),
                PollStep::TimedOut => return Err(Ok(BodyFault::Timeout)),
                PollStep::Ready(Ok(None)) => return Ok(body),
                PollStep::Ready(Ok(Some(chunk))) => {
                    body.extend_from_slice(&chunk);
                    if body.len() > limit {
                        return Err(Ok(BodyFault::TooLarge));
                    }
                }
                PollStep::Ready(Err(err)) => {
                    if err.is_timeout() || Instant::now() >= deadline {
                        return Err(Ok(BodyFault::Timeout));
                    }
                    return Err(Ok(BodyFault::Broken));
                }
            }
        }
    }

    /// Answers a request of the server's. Best effort: nothing depends on
    /// it.
    fn reply(&mut self, id: &Value, method: &str, deadline: Instant) {
        let frame = server_request_reply(id, method);
        let deadline = deadline.min(Instant::now() + REPLY_TIMEOUT);
        let _ = self.send(Method::POST, Some(&frame), POST_ACCEPT, None, deadline);
    }

    /// What a message of the server is to the request `id`: its answer, or
    /// nothing yet.
    fn take(
        &mut self,
        message: &Value,
        id: u64,
        method: &str,
        deadline: Instant,
    ) -> Result<Option<Value>, Failure> {
        if message.get("id").is_none()
            && message.get("method").and_then(Value::as_str) == Some(TOOLS_LIST_CHANGED_METHOD)
        {
            if let Some(sink) = &self.notice_sink {
                sink(ServerNotice::ToolsListChanged);
            }
        }
        match classify(message, id, method) {
            Incoming::Result(result) => Ok(Some(result)),
            Incoming::Error(error) => Err(Failure::new(FailureKind::Refused, error)),
            Incoming::Malformed => Err(Failure::other(BAD_RESPONSE)),
            Incoming::ServerRequest {
                id: theirs,
                method: asked,
            } => {
                self.reply(&theirs, &asked, deadline);
                Ok(None)
            }
            Incoming::Other => Ok(None),
        }
    }

    /// Reads an event stream in 200ms cancellation-responsive slices until the
    /// answer to `id` came. `None` when the stream ended without it; what was
    /// learned for taking it up again is left in `resume`.
    fn consume(
        &mut self,
        mut stream: Response,
        id: u64,
        method: &str,
        resume: &mut SseResumeState,
        deadline: Instant,
    ) -> Result<Option<Value>, Failure> {
        let mut parser = SseParser::new(MAX_MESSAGE_BYTES);
        let mut events = Vec::new();
        loop {
            let chunk = match self.poll_future(deadline, || stream.chunk()) {
                PollStep::Cancelled => return Err(Failure::cancelled()),
                PollStep::TimedOut => return Err(Failure::timeout()),
                PollStep::Ready(Ok(Some(chunk))) => Some(chunk),
                PollStep::Ready(Ok(None)) => None,
                PollStep::Ready(Err(err))
                    if err.is_timeout() || Instant::now() >= deadline =>
                {
                    return Err(Failure::timeout());
                }
                // Broken socket: treat like stream end so SseResumeState decides
                // whether `Last-Event-ID` resumption is possible.
                PollStep::Ready(Err(_)) => None,
            };
            let eof = chunk.is_none();
            if let Some(bytes) = chunk.as_deref() {
                parser
                    .push(bytes, &mut events)
                    .map_err(|_| Failure::other(TOO_LARGE))?;
            } else {
                parser.finish(&mut events);
            }
            for event in events.drain(..) {
                if event.id.is_some() {
                    resume.last_event_id = event.id;
                }
                if let Some(millis) = event.retry {
                    resume.server_retry_hint = Some(Duration::from_millis(millis));
                }
                if event.data.is_empty() {
                    continue;
                }
                let message: Value =
                    serde_json::from_str(&event.data).map_err(|_| Failure::other(BAD_RESPONSE))?;
                if let Some(answer) = self.take(&message, id, method, deadline)? {
                    return Ok(Some(answer));
                }
            }
            if eof {
                return Ok(None);
            }
        }
    }

    /// The answer to `id` from an event stream, taking the stream up again
    /// when it breaks after an event with an id.
    fn stream_answer(
        &mut self,
        stream: Response,
        id: u64,
        method: &str,
        idempotent: bool,
        deadline: Instant,
    ) -> Result<Value, Failure> {
        let mut stream = Some(stream);
        let mut resume = SseResumeState::new(MAX_RECONNECTS);
        let mut retry_after_override: Option<Duration> = None;
        loop {
            if let Some(stream) = stream.take() {
                if let Some(answer) = self.consume(stream, id, method, &mut resume, deadline)? {
                    return Ok(answer);
                }
            }
            let Some(event_id) = resume.last_event_id.clone() else {
                let failure = stream_failed("서버가 응답 없이 스트림을 닫았습니다.");
                return Err(if idempotent {
                    failure
                } else {
                    failure.with_unknown_effect()
                });
            };
            if resume.attempts >= resume.max_attempts {
                let failure = stream_failed("다시 연결하지 못했습니다.");
                return Err(if idempotent {
                    failure
                } else {
                    failure.with_unknown_effect()
                });
            }
            let delay = retry_after_override
                .take()
                .unwrap_or_else(|| resume.next_delay(self.reconnect));
            self.wait(delay, deadline)?;
            resume.attempts += 1;
            match self.send(Method::GET, None, EVENT_STREAM, Some(&event_id), deadline) {
                Ok(response)
                    if response.status().is_success()
                        && content_type(response.headers()) == EVENT_STREAM =>
                {
                    stream = Some(response);
                }
                Ok(response) if response.status().as_u16() == 404 && self.session.is_some() => {
                    return Err(if idempotent {
                        Failure::other(SESSION_EXPIRED)
                    } else {
                        Failure::unknown_effect(SESSION_EXPIRED)
                    });
                }
                Ok(response) if matches!(response.status().as_u16(), 429 | 503) => {
                    retry_after_override = parse_retry_after(response.headers(), SystemTime::now());
                }
                Ok(_) => {}
                Err(failure)
                    if matches!(
                        failure.kind,
                        FailureKind::Timeout | FailureKind::Cancelled | FailureKind::AuthRequired
                    ) =>
                {
                    return Err(failure)
                }
                Err(_) => {}
            }
        }
    }

    fn request_with_idempotency(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        timeout: Duration,
        idempotent: bool,
    ) -> Result<Value, Failure> {
        let deadline = Instant::now() + timeout;
        let frame = request_frame(id, method, &params);
        let response = self.post_rpc(&frame, idempotent, deadline)?;
        if matches!(response.status().as_u16(), 202 | 204) {
            return Err(Failure::other(NO_RESPONSE));
        }
        match content_type(response.headers()).as_str() {
            "application/json" => {
                let body = self
                    .read_body_cancellable(response, MAX_MESSAGE_BYTES, deadline)
                    .map_err(|fault| match fault {
                        Ok(BodyFault::TooLarge) => Failure::other(TOO_LARGE),
                        Ok(BodyFault::Timeout) => {
                            let err = Failure::timeout();
                            if idempotent {
                                err
                            } else {
                                err.with_unknown_effect()
                            }
                        }
                        Ok(BodyFault::Broken) => {
                            if idempotent {
                                Failure::other(READ_FAILED)
                            } else {
                                Failure::unknown_effect(READ_FAILED)
                            }
                        }
                        Err(cancelled) => cancelled,
                    })?;
                let message: Value =
                    serde_json::from_slice(&body).map_err(|_| Failure::other(BAD_RESPONSE))?;
                // The message itself, or one of a batch.
                let messages = match message {
                    Value::Array(messages) => messages,
                    message => vec![message],
                };
                let mut answer = None;
                for message in &messages {
                    if let Some(result) = self.take(message, id, method, deadline)? {
                        answer.get_or_insert(result);
                    }
                }
                answer.ok_or_else(|| Failure::other(BAD_RESPONSE))
            }
            EVENT_STREAM => self.stream_answer(response, id, method, idempotent, deadline),
            _ => Err(Failure::other(UNSUPPORTED_CONTENT_TYPE)),
        }
    }

    /// Ends the stream of the server's own and the session. Best effort: a
    /// server may answer 405 to say that it does not end sessions this way.
    fn close(&mut self) {
        self.listener = None;
        if self.session.is_none() || self.cancel.load(Ordering::Acquire) {
            return;
        }
        let deadline = Instant::now() + CLOSE_TIMEOUT;
        let _ = self.send(Method::DELETE, None, POST_ACCEPT, None, deadline);
    }
}

impl Wire for HttpWire<'_, '_> {
    fn request(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let idempotent = is_idempotent_rpc(method);
        self.request_with_idempotency(id, method, params, timeout, idempotent)
    }

    fn notify(&mut self, method: &str, params: Option<Value>) -> Result<(), Failure> {
        let frame = notification_frame(method, params.as_ref());
        let deadline = Instant::now() + REPLY_TIMEOUT;
        let response = self.send(Method::POST, Some(&frame), POST_ACCEPT, None, deadline)?;
        // 202 Accepted without a body; the body of another answer is not read.
        self.accepted(response, true)?;
        if self.aborted_inflight_post {
            return Err(Failure::cancelled());
        }
        Ok(())
    }

    fn negotiated(&mut self, version: &str) {
        self.version = HeaderValue::from_str(version).ok();
    }

    fn initialized(&mut self) {
        let token = self
            .auth
            .as_ref()
            .and_then(|provider| provider.access_token_secret());
        self.sync_shared_token(token.clone());
        let headers = self.request_headers(
            EVENT_STREAM,
            false,
            None,
            token.as_ref().map(SecretString::expose),
        );
        self.listener = ServerStream::open(
            self.url.clone(),
            headers,
            Arc::clone(&self.shared_token),
            self.notice_sink.clone(),
        );
    }
}

/// Connects to the server at `url`, lets `exchange` talk to it and ends the
/// session.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn run<T>(
    net: &Net,
    url: &str,
    headers: &Values,
    auth: Option<&mut Provider>,
    cancel: &AtomicBool,
    reconnect: Reconnect,
    exchange: impl FnOnce(&mut dyn Wire) -> Result<T, Failure>,
) -> Result<T, Failure> {
    run_with_notice(net, url, headers, auth, cancel, reconnect, None, exchange)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_with_notice<T>(
    net: &Net,
    url: &str,
    headers: &Values,
    auth: Option<&mut Provider>,
    cancel: &AtomicBool,
    reconnect: Reconnect,
    notice_sink: Option<ServerNoticeSink>,
    exchange: impl FnOnce(&mut dyn Wire) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let url = Url::parse(url).map_err(|_| Failure::other(URL_BAD))?;
    let mut stored = HeaderMap::new();
    for (name, value) in headers {
        if FRAMING_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            continue;
        }
        let (Ok(name), Ok(mut value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) else {
            return Err(Failure::other(HEADER_BAD));
        };
        value.set_sensitive(true);
        stored.insert(name, value);
    }
    let initial_token = auth
        .as_ref()
        .and_then(|provider| provider.access_token_secret());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Failure::other(CLIENT_FAILED))?;
    let client = {
        let _enter = runtime.enter();
        let mut builder = Client::builder()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .user_agent(USER_AGENT);
        if url.host_str().is_some_and(is_loopback_host) {
            builder = builder.no_proxy();
        }
        builder
            .build()
            .map_err(|_| Failure::other(CLIENT_FAILED))?
    };
    let mut wire = HttpWire {
        net,
        runtime,
        client,
        url,
        headers: stored,
        auth,
        shared_token: Arc::new(RwLock::new(initial_token)),
        notice_sink,
        session: None,
        version: None,
        cancel,
        reconnect,
        aborted_inflight_post: false,
        listener: None,
    };
    let result = exchange(&mut wire);
    wire.close();
    let HttpWire {
        runtime,
        client,
        listener,
        ..
    } = wire;
    drop(listener);
    {
        let _enter = runtime.enter();
        drop(client);
    }
    runtime.shutdown_background();
    result
}

// ---------------------------------------------------------------- server stream

/// The stream a server speaks on by itself, opened with GET after the
/// session was initialized. It lives on a thread of its own and ends as
/// soon as this is dropped.
struct ServerStream {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ServerStream {
    fn open(
        url: Url,
        headers: HeaderMap,
        shared_token: Arc<RwLock<Option<SecretString>>>,
        notice_sink: Option<ServerNoticeSink>,
    ) -> Option<Self> {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("naru-mcp-stream".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                runtime.block_on(async {
                    tokio::select! {
                        _ = stopped => {}
                        () = listen(url, headers, shared_token, notice_sink) => {}
                    }
                });
                // A system DNS lookup may still be on its way.
                runtime.shutdown_background();
            })
            .ok()?;
        Some(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for ServerStream {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn apply_latest_bearer(
    headers: &mut HeaderMap,
    shared_token: &RwLock<Option<SecretString>>,
) {
    let guard = shared_token
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(token) = guard.as_ref() {
        let bearer_text = SecretString::new(format!("Bearer {}", token.expose()));
        if let Ok(mut bearer) = HeaderValue::from_str(bearer_text.expose()) {
            bearer.set_sensitive(true);
            headers.insert(AUTHORIZATION, bearer);
        }
    }
}

/// Reads the stream until it ends. A server that offers none (405), or
/// answers with anything but a stream, is left alone without a word.
async fn listen(
    url: Url,
    mut headers: HeaderMap,
    shared_token: Arc<RwLock<Option<SecretString>>>,
    notice_sink: Option<ServerNoticeSink>,
) {
    apply_latest_bearer(&mut headers, &shared_token);
    let mut builder = reqwest::Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .user_agent(USER_AGENT);
    if url.host_str().is_some_and(is_loopback_host) {
        builder = builder.no_proxy();
    }
    let Ok(client) = builder.build() else {
        return;
    };
    let Ok(mut response) = client
        .get(url.clone())
        .headers(headers.clone())
        .send()
        .await
    else {
        return;
    };
    if !response.status().is_success() || content_type(response.headers()) != EVENT_STREAM {
        return;
    };
    let mut parser = SseParser::new(MAX_MESSAGE_BYTES);
    let mut events = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if parser.push(&chunk, &mut events).is_err() {
            break;
        }
        for event in events.drain(..) {
            let Ok(message) = serde_json::from_str::<Value>(&event.data) else {
                continue;
            };
            if message.get("id").is_none()
                && message.get("method").and_then(Value::as_str) == Some(TOOLS_LIST_CHANGED_METHOD)
            {
                if let Some(sink) = &notice_sink {
                    sink(ServerNotice::ToolsListChanged);
                }
                continue;
            }
            // Nothing is waited for here: only a request of the server's
            // own is answered, using the latest shared OAuth token if renewed.
            if let Incoming::ServerRequest { id, method } = classify(&message, 0, "") {
                let mut reply_headers = headers.clone();
                apply_latest_bearer(&mut reply_headers, &shared_token);
                reply_headers.insert(ACCEPT, HeaderValue::from_static(POST_ACCEPT));
                reply_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                let _ = client
                    .post(url.clone())
                    .headers(reply_headers)
                    .timeout(REPLY_TIMEOUT)
                    .body(server_request_reply(&id, &method))
                    .send()
                    .await;
            }
        }
    }
    if let Some(sink) = &notice_sink {
        sink(ServerNotice::StreamClosed);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        net::REDIRECT_REFUSED,
        protocol::{self, ListLimits},
        test_support::fake_remote::{HttpServer, Reply, Request},
        Tool,
    };
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    const RECONNECT: Reconnect = Reconnect {
        base: Duration::from_millis(20),
        max: Duration::from_millis(80),
    };
    const LIMITS: ListLimits = ListLimits {
        total: Duration::from_secs(30),
        max_pages: 100,
        max_tools: 1000,
    };

    /// A server that answers with `respond` and remembers what it saw.
    struct Server {
        http: HttpServer,
        seen: Arc<Mutex<Vec<Request>>>,
    }

    impl Server {
        fn start(respond: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Self {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let log = seen.clone();
            let http = HttpServer::start(0, move |request| {
                log.lock().unwrap().push(request.clone());
                respond(request)
            })
            .unwrap();
            Self { http, seen }
        }

        fn url(&self) -> String {
            format!("{}/mcp", self.http.origin())
        }

        fn seen(&self) -> Vec<Request> {
            self.seen.lock().unwrap().clone()
        }

        /// The method and the JSON-RPC method of every request, in order.
        fn order(&self) -> Vec<(String, String)> {
            self.seen()
                .iter()
                .map(|request| (request.method.clone(), request.rpc()))
                .collect()
        }
    }

    fn answer(request: &Request, result: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": request.json()["id"], "result": result})
    }

    fn initialize_result() -> Value {
        json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
            "serverInfo": {"name": "http-fake", "version": "0.1"}})
    }

    fn tool(name: &str) -> Value {
        json!({"name": name, "inputSchema": {"type": "object"}})
    }

    /// The whole inspection: initialize, then every tool.
    fn inspect(url: &str, headers: &[(&str, &str)]) -> Result<Vec<Tool>, Failure> {
        inspect_with(
            url,
            headers,
            &AtomicBool::new(false),
            Duration::from_secs(10),
        )
    }

    fn inspect_with(
        url: &str,
        headers: &[(&str, &str)],
        cancel: &AtomicBool,
        startup: Duration,
    ) -> Result<Vec<Tool>, Failure> {
        let headers: Values = headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        run(
            &Net::default(),
            url,
            &headers,
            None,
            cancel,
            RECONNECT,
            |wire| {
                protocol::initialize(wire, startup)?;
                protocol::list_tools(wire, &LIMITS)
            },
        )
    }

    fn names(tools: &[Tool]) -> Vec<&str> {
        tools.iter().map(|tool| tool.name.as_str()).collect()
    }

    #[test]
    fn json_answers_keep_the_session_and_the_session_is_deleted() {
        let server =
            Server::start(
                |request| match (request.method.as_str(), request.rpc().as_str()) {
                    ("POST", "initialize") => Reply::text(
                        200,
                        "application/json; charset=utf-8",
                        answer(request, initialize_result()).to_string(),
                    )
                    .with("Mcp-Session-Id", "session-1"),
                    ("POST", "notifications/initialized") => Reply::status(202),
                    ("POST", "tools/list") if request.json()["params"]["cursor"].is_null() => {
                        Reply::json(
                            200,
                            answer(
                                request,
                                json!({"tools": [tool("one")], "nextCursor": "next"}),
                            ),
                        )
                    }
                    ("POST", "tools/list") => {
                        Reply::json(200, answer(request, json!({"tools": [tool("two")]})))
                    }
                    ("GET", _) => Reply::status(405),
                    ("DELETE", _) => Reply::status(204),
                    _ => Reply::status(400),
                },
            );
        let tools = inspect(
            &server.url(),
            &[
                ("Authorization", "Bearer test-key"),
                // The transport's own headers win over a stored one, and a
                // header of the connection itself is not sent at all.
                ("Accept", "text/plain"),
                ("Host", "evil.example"),
            ],
        )
        .unwrap();
        assert_eq!(names(&tools), ["one", "two"]);

        let seen = server.seen();
        let order: Vec<(&str, String)> = seen
            .iter()
            .map(|request| (request.method.as_str(), request.rpc()))
            .collect();
        // The stream of the server's own is asked for on another thread.
        let posts: Vec<&(&str, String)> = order
            .iter()
            .filter(|(method, _)| *method != "GET")
            .collect();
        assert_eq!(
            posts,
            [
                &("POST", "initialize".to_owned()),
                &("POST", "notifications/initialized".to_owned()),
                &("POST", "tools/list".to_owned()),
                &("POST", "tools/list".to_owned()),
                &("DELETE", String::new()),
            ]
        );
        // It may not have got as far as the server before the end.
        assert!(order.iter().filter(|(method, _)| *method == "GET").count() <= 1);
        for request in &seen {
            assert_eq!(request.path, "/mcp");
            assert_eq!(request.header("authorization"), Some("Bearer test-key"));
            assert!(request.header("host").unwrap().starts_with("127.0.0.1:"));
        }
        // The first request has neither a session nor an agreed version.
        assert_eq!(seen[0].header("mcp-session-id"), None);
        assert_eq!(seen[0].header("mcp-protocol-version"), None);
        assert_eq!(seen[0].header("accept"), Some(POST_ACCEPT));
        assert_eq!(seen[0].header("content-type"), Some("application/json"));
        assert_eq!(seen[0].json()["params"]["protocolVersion"], "2025-11-25");
        for request in &seen[1..] {
            assert_eq!(request.header("mcp-session-id"), Some("session-1"));
            assert_eq!(request.header("mcp-protocol-version"), Some("2025-06-18"));
        }
        let second_page = seen
            .iter()
            .filter(|request| request.rpc() == "tools/list")
            .nth(1)
            .unwrap();
        assert_eq!(second_page.json()["params"]["cursor"], "next");
    }

    #[test]
    fn event_stream_answers_are_read_and_the_requests_of_a_server_answered() {
        let server = Server::start(|request| match request.rpc().as_str() {
            // A comment, a notification and a request of the server come
            // first; the answer is split over two data lines.
            "initialize" => {
                let text = answer(request, initialize_result()).to_string();
                let (head, rest) = text.split_at(text.find(',').unwrap() + 1);
                let (head, rest) = (head.to_owned(), rest.to_owned());
                Reply::stream(move |stream| {
                    stream.raw(": keep-alive\r\n\r\n");
                    stream.raw(&format!(
                        "event: message\r\ndata: {}\r\n\r\n",
                        json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {}})
                    ));
                    stream.event(
                        None,
                        &json!({"jsonrpc": "2.0", "id": 99, "method": "ping"}).to_string(),
                    );
                    stream.event(
                        None,
                        &json!({"jsonrpc": "2.0", "id": "r1", "method": "roots/list"}).to_string(),
                    );
                    stream.raw(&format!("id: 3\r\ndata: {head}\r\ndata: {rest}\r\n\r\n"));
                })
            }
            "notifications/initialized" => Reply::status(202),
            // No blank line after the last event.
            "tools/list" => {
                let text = answer(request, json!({"tools": [tool("streamed")]})).to_string();
                Reply::stream(move |stream| {
                    stream.raw(&format!("data:{text}"));
                })
            }
            // The answers to the server's own requests.
            "" if request.method == "POST" => Reply::status(202),
            _ => Reply::status(405),
        });
        let tools = inspect(&server.url(), &[]).unwrap();
        assert_eq!(names(&tools), ["streamed"]);
        let seen = server.seen();
        // No session was handed out: nothing is deleted.
        assert!(seen.iter().all(|request| request.method != "DELETE"));
        assert!(seen
            .iter()
            .all(|request| request.header("mcp-session-id").is_none()));
        // `ping` is answered, anything else is not offered.
        let replies: Vec<Value> = seen
            .iter()
            .filter(|request| request.method == "POST" && request.rpc().is_empty())
            .map(Request::json)
            .collect();
        assert_eq!(
            replies,
            [
                json!({"jsonrpc": "2.0", "id": 99, "result": {}}),
                json!({"jsonrpc": "2.0", "id": "r1",
                    "error": {"code": -32601, "message": "Method not found"}}),
            ]
        );
    }

    #[test]
    fn the_stream_of_the_server_is_opened_after_initialized_and_closed_at_the_end() {
        // Streams opened, streams closed, answers to the server's ping.
        let counts = Arc::new(Mutex::new((0u32, 0u32, 0u32)));
        let shared = counts.clone();
        let server = Server::start(move |request| {
            match (request.method.as_str(), request.rpc().as_str()) {
                ("POST", "initialize") => Reply::json(200, answer(request, initialize_result()))
                    .with("Mcp-Session-Id", "s"),
                ("POST", "notifications/initialized") => Reply::status(202),
                ("POST", "tools/list") => {
                    // The list is answered only once the stream is open and
                    // the ping on it was answered.
                    let limit = Instant::now() + Duration::from_secs(5);
                    while shared.lock().unwrap().2 == 0 && Instant::now() < limit {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Reply::json(
                        200,
                        answer(request, json!({"tools": [tool("after-stream")]})),
                    )
                }
                ("POST", _) => {
                    if request.json() == json!({"jsonrpc": "2.0", "id": "p1", "result": {}}) {
                        shared.lock().unwrap().2 += 1;
                    }
                    Reply::status(202)
                }
                ("GET", _) => {
                    let shared = shared.clone();
                    Reply::stream(move |stream| {
                        shared.lock().unwrap().0 += 1;
                        // The server asks something on its own stream.
                        stream.event(
                            None,
                            &json!({"jsonrpc": "2.0", "id": "p1", "method": "ping"}).to_string(),
                        );
                        stream.hold();
                        shared.lock().unwrap().1 += 1;
                    })
                }
                ("DELETE", _) => Reply::status(204),
                _ => Reply::status(400),
            }
        });
        let tools = inspect(&server.url(), &[]).unwrap();
        assert_eq!(names(&tools), ["after-stream"]);
        // The stream was opened once, its ping answered with a POST, and it
        // is closed when the connection ends.
        let limit = Instant::now() + Duration::from_secs(5);
        while counts.lock().unwrap().1 == 0 && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*counts.lock().unwrap(), (1, 1, 1));
        let seen = server.seen();
        let get = seen.iter().find(|request| request.method == "GET").unwrap();
        assert_eq!(get.header("accept"), Some(EVENT_STREAM));
        assert_eq!(get.header("mcp-session-id"), Some("s"));
        assert_eq!(get.header("mcp-protocol-version"), Some("2025-06-18"));
        let initialized = seen
            .iter()
            .position(|request| request.rpc() == "notifications/initialized")
            .unwrap();
        let opened = seen
            .iter()
            .position(|request| request.method == "GET")
            .unwrap();
        assert!(opened > initialized);
        assert_eq!(seen.last().unwrap().method, "DELETE");
    }

    #[test]
    fn a_broken_response_stream_is_taken_up_again_from_its_last_event() {
        let server = Server::start(|request| {
            match (request.method.as_str(), request.rpc().as_str()) {
                ("POST", "initialize") => Reply::json(200, answer(request, initialize_result())),
                ("POST", "notifications/initialized") => Reply::status(202),
                // The stream breaks after two events; the server says how long
                // to wait.
                ("POST", "tools/list") => Reply::stream(|stream| {
                    stream.raw("retry: 15\nid: e1\ndata:\n\n");
                    stream.event(
                        Some("e2"),
                        &json!({"jsonrpc": "2.0", "method": "notifications/progress"}).to_string(),
                    );
                }),
                ("GET", _) => {
                    match request.header("last-event-id") {
                        // The first try to take it up fails, the second breaks
                        // again, the third brings the answer.
                        Some("e2") if request.header("x-try").is_none() => {
                            static TRIES: std::sync::atomic::AtomicU32 =
                                std::sync::atomic::AtomicU32::new(0);
                            match TRIES.fetch_add(1, Ordering::SeqCst) {
                                0 => Reply::status(503),
                                _ => Reply::stream(|stream| {
                                    stream.event(Some("e3"), &json!({"jsonrpc": "2.0", "method": "notifications/progress"}).to_string());
                                }),
                            }
                        }
                        Some("e3") => Reply::stream(|stream| {
                            stream.event(
                                Some("e4"),
                                &json!({"jsonrpc": "2.0", "id": 2, "result": {"tools": [
                            {"name": "resumed", "inputSchema": {}}]}})
                                .to_string(),
                            );
                        }),
                        // The stream of the server's own.
                        _ => Reply::status(405),
                    }
                }
                _ => Reply::status(400),
            }
        });
        let started = Instant::now();
        let tools = inspect(&server.url(), &[]).unwrap();
        assert_eq!(names(&tools), ["resumed"]);
        assert!(started.elapsed() < Duration::from_secs(5));
        let resumed: Vec<String> = server
            .seen()
            .iter()
            .filter_map(|request| request.header("last-event-id").map(str::to_owned))
            .collect();
        assert_eq!(resumed, ["e2", "e2", "e3"]);
    }

    #[test]
    fn a_stream_that_cannot_be_taken_up_fails_the_request() {
        // No event had an id: there is nothing to take up.
        let server = Server::start(|request| match request.rpc().as_str() {
            "initialize" => Reply::stream(|stream| {
                stream.raw("data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}\n\n");
            }),
            _ => Reply::status(405),
        });
        let failure = inspect(&server.url(), &[]).unwrap_err();
        assert_eq!(failure.kind, FailureKind::Other);
        assert_eq!(
            failure.text,
            "MCP 응답 스트림이 끊겼습니다: 서버가 응답 없이 스트림을 닫았습니다."
        );
        assert_eq!(server.seen().len(), 1);

        // Five tries, each a little later than the one before, then the end.
        let server = Server::start(|request| match request.method.as_str() {
            "POST" => Reply::stream(|stream| {
                stream.raw("id: only\ndata:\n\n");
            }),
            _ => Reply::status(405),
        });
        let failure = inspect(&server.url(), &[]).unwrap_err();
        assert_eq!(
            failure.text,
            "MCP 응답 스트림이 끊겼습니다: 다시 연결하지 못했습니다."
        );
        let seen = server.seen();
        assert_eq!(
            seen.iter()
                .filter(|request| request.method == "GET")
                .count(),
            5
        );
        assert!(seen[1..]
            .iter()
            .all(|request| request.header("last-event-id") == Some("only")));
        assert_eq!(RECONNECT.delay(0), Duration::from_millis(20));
        assert_eq!(RECONNECT.delay(1), Duration::from_millis(40));
        assert_eq!(RECONNECT.delay(5), Duration::from_millis(80));
        let spec = Reconnect {
            base: Duration::from_secs(1),
            max: Duration::from_secs(30),
        };
        assert_eq!(
            (0..7)
                .map(|attempt| spec.delay(attempt).as_secs())
                .collect::<Vec<_>>(),
            [1, 2, 4, 8, 16, 30, 30]
        );
    }

    #[test]
    fn a_session_the_server_forgot_is_reported_as_expired() {
        let server = Server::start(|request| match request.rpc().as_str() {
            "initialize" => Reply::json(200, answer(request, initialize_result()))
                .with("Mcp-Session-Id", "gone-soon"),
            "notifications/initialized" => Reply::status(202),
            _ => Reply::text(404, "text/plain", "no such session"),
        });
        let failure = inspect(&server.url(), &[]).unwrap_err();
        assert_eq!(failure.text, SESSION_EXPIRED);
        assert_eq!(failure.kind, FailureKind::Other);
        // Without a session a 404 is only a failed request.
        let server = Server::start(|_| Reply::text(404, "text/plain", "nothing\nhere"));
        assert_eq!(
            inspect(&server.url(), &[]).unwrap_err().text,
            "MCP HTTP 요청이 실패했습니다(상태 404): nothing here"
        );
    }

    #[test]
    fn failures_of_the_server_are_told_apart() {
        for status in [401, 403] {
            let server = Server::start(move |_| Reply::text(status, "application/json", "{}"));
            let failure = inspect(&server.url(), &[]).unwrap_err();
            assert_eq!(failure.kind, FailureKind::AuthRequired, "{status}");
            assert!(!oauth::needs_user(&failure));
            // Without an OAuth provider nothing is tried a second time.
            assert_eq!(server.seen().len(), 1);
        }
        // Only the start of an error's body is shown.
        let server = Server::start(|_| Reply::text(500, "text/plain", "x".repeat(20_000)));
        let failure = inspect(&server.url(), &[]).unwrap_err();
        assert_eq!(failure.kind, FailureKind::Other);
        assert_eq!(
            failure.text,
            format!(
                "MCP HTTP 요청이 실패했습니다(상태 500): {}",
                "x".repeat(500)
            )
        );
        let cases: [(u16, &str, &str); 4] = [
            (200, "text/html", UNSUPPORTED_CONTENT_TYPE),
            (200, "application/json", BAD_RESPONSE),
            (202, "application/json", NO_RESPONSE),
            (204, "text/plain", NO_RESPONSE),
        ];
        for (status, kind, expected) in cases {
            let server = Server::start(move |_| Reply::text(status, kind, "not json"));
            assert_eq!(
                inspect(&server.url(), &[]).unwrap_err().text,
                expected,
                "{status} {kind}"
            );
        }
        // A JSON-RPC error is the server's own message.
        let server = Server::start(|request| {
            Reply::json(
                200,
                json!({"jsonrpc": "2.0", "id": request.json()["id"],
                "error": {"code": -32000, "message": "닫힘"}}),
            )
        });
        assert_eq!(
            inspect(&server.url(), &[]).unwrap_err().text,
            "MCP 서버가 initialize 요청을 거절했습니다(-32000): 닫힘"
        );
        // Nothing listens there.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/mcp", free.local_addr().unwrap().port());
        drop(free);
        assert_eq!(inspect(&url, &[]).unwrap_err().kind, FailureKind::Network);
    }

    #[test]
    fn redirects_are_refused_and_only_https_or_this_computer_is_asked() {
        let target =
            Server::start(|request| Reply::json(200, answer(request, initialize_result())));
        let location = target.url();
        let server = Server::start(move |_| Reply::status(307).with("Location", &location));
        let failure = inspect(&server.url(), &[]).unwrap_err();
        assert_eq!(failure.text, REDIRECT_REFUSED);
        assert_eq!(failure.kind, FailureKind::Other);
        assert_eq!(server.seen().len(), 1);
        assert!(target.seen().is_empty());
        // An address outside the rule is refused before anything is sent.
        for url in ["http://example.com/mcp", "http://192.168.0.5:9/mcp"] {
            assert_eq!(
                inspect(url, &[]).unwrap_err().text,
                super::super::model::HTTPS_REQUIRED
            );
        }
        assert_eq!(inspect("not a url", &[]).unwrap_err().text, URL_BAD);
        assert_eq!(
            inspect(&target.url(), &[("bad name", "x")])
                .unwrap_err()
                .text,
            HEADER_BAD
        );
    }

    #[test]
    fn a_message_over_16_mib_is_refused_in_both_forms() {
        for stream in [false, true] {
            let server = Server::start(move |request| {
                let filler = "가".repeat(MAX_MESSAGE_BYTES / 3 + 16);
                let text = answer(
                    request,
                    json!({"protocolVersion": "2025-06-18", "x": filler}),
                )
                .to_string();
                assert!(text.len() > MAX_MESSAGE_BYTES);
                if stream {
                    Reply::stream(move |stream| {
                        stream.raw(&format!("data: {text}\n\n"));
                    })
                } else {
                    Reply::json(200, serde_json::from_str(&text).unwrap())
                }
            });
            assert_eq!(
                inspect(&server.url(), &[]).unwrap_err().text,
                TOO_LARGE,
                "{stream}"
            );
        }
    }

    #[test]
    fn a_server_that_never_answers_is_given_up_at_the_limit() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://127.0.0.1:{}/mcp",
            listener.local_addr().unwrap().port()
        );
        let started = Instant::now();
        let failure = inspect_with(
            &url,
            &[],
            &AtomicBool::new(false),
            Duration::from_millis(600),
        )
        .unwrap_err();
        assert_eq!(failure.kind, FailureKind::Timeout);
        assert!(started.elapsed() < Duration::from_secs(5));
        // A cancelled connection sends nothing.
        let failure =
            inspect_with(&url, &[], &AtomicBool::new(true), Duration::from_secs(5)).unwrap_err();
        assert_eq!(failure.kind, FailureKind::Cancelled);
        drop(listener);

        // A stream that stays open without the answer ends at the limit too.
        let server = Server::start(|request| match request.method.as_str() {
            "POST" => Reply::stream(|stream| {
                stream.raw(": waiting\n\n");
                stream.hold();
            }),
            _ => Reply::status(405),
        });
        let started = Instant::now();
        let failure = inspect_with(
            &server.url(),
            &[],
            &AtomicBool::new(false),
            Duration::from_millis(500),
        )
        .unwrap_err();
        assert_eq!(failure.kind, FailureKind::Timeout);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            server.order(),
            [("POST".to_owned(), "initialize".to_owned())]
        );
    }

    #[test]
    fn retry_after_parses_seconds_and_http_date_with_clamping() {
        let now = UNIX_EPOCH + Duration::from_secs(1_795_338_300); // 2026-11-22 09:05:00 GMT
        let header = |val: &str| {
            let mut map = HeaderMap::new();
            map.insert(RETRY_AFTER, HeaderValue::from_str(val).unwrap());
            map
        };
        assert_eq!(
            parse_retry_after(&header("0"), now),
            Some(Duration::from_millis(100))
        );
        assert_eq!(
            parse_retry_after(&header("2"), now),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            parse_retry_after(&header("120"), now),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            parse_retry_after(&header("Sun, 22 Nov 2026 09:05:12 GMT"), now),
            Some(Duration::from_secs(12))
        );
        // Past HTTP-date clamps up to 100ms minimum.
        assert_eq!(
            parse_retry_after(&header("Sun, 22 Nov 2026 09:04:00 GMT"), now),
            Some(Duration::from_millis(100))
        );
        assert_eq!(parse_retry_after(&header("not-a-date"), now), None);
    }

    #[test]
    fn http_429_and_503_backoff_succeeds_within_limit() {
        let init_tries = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let list_tries = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let (init_c, list_c) = (init_tries.clone(), list_tries.clone());
        let server = Server::start(move |request| match (request.method.as_str(), request.rpc().as_str()) {
            ("POST", "initialize") => {
                if init_c.fetch_add(1, Ordering::SeqCst) == 0 {
                    Reply::status(429).with("Retry-After", "0")
                } else {
                    Reply::json(200, answer(request, initialize_result()))
                }
            }
            ("POST", "notifications/initialized") => Reply::status(202),
            ("POST", "tools/list") => {
                if list_c.fetch_add(1, Ordering::SeqCst) < 2 {
                    Reply::status(503)
                } else {
                    Reply::json(200, answer(request, json!({"tools": [tool("recovered")]})))
                }
            }
            _ => Reply::status(405),
        });
        let tools = inspect(&server.url(), &[]).unwrap();
        assert_eq!(names(&tools), ["recovered"]);
        assert_eq!(init_tries.load(Ordering::SeqCst), 2);
        assert_eq!(list_tries.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn non_idempotent_tools_call_never_reexecutes_on_404_or_broken_stream() {
        // Case 1: 404 SessionExpired on tools/call -> 0 automatic retries, unknown_effect = true.
        let calls_404 = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let calls_404_c = calls_404.clone();
        let server = Server::start(move |request| match (request.method.as_str(), request.rpc().as_str()) {
            ("POST", "initialize") => {
                Reply::json(200, answer(request, initialize_result())).with("Mcp-Session-Id", "s1")
            }
            ("POST", "notifications/initialized") => Reply::status(202),
            ("POST", "tools/call") => {
                calls_404_c.fetch_add(1, Ordering::SeqCst);
                Reply::text(404, "text/plain", "session gone")
            }
            ("DELETE", _) => Reply::status(204),
            _ => Reply::status(405),
        });
        let failure = run(
            &Net::default(),
            &server.url(),
            &Values::new(),
            None,
            &AtomicBool::new(false),
            RECONNECT,
            |wire| {
                protocol::initialize(wire, Duration::from_secs(5))?;
                protocol::call_tool(
                    wire,
                    2,
                    "mutate_db",
                    &serde_json::Map::new(),
                    Duration::from_secs(5),
                )
            },
        )
        .unwrap_err();
        assert_eq!(calls_404.load(Ordering::SeqCst), 1);
        assert_eq!(failure.text, SESSION_EXPIRED);
        assert!(failure.unknown_effect);

        // Case 2: SSE stream drops mid-call without Last-Event-ID -> 0 re-POSTs, unknown_effect = true.
        let calls_drop = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let calls_drop_c = calls_drop.clone();
        let server = Server::start(move |request| match (request.method.as_str(), request.rpc().as_str()) {
            ("POST", "initialize") => {
                Reply::json(200, answer(request, initialize_result())).with("Mcp-Session-Id", "s2")
            }
            ("POST", "notifications/initialized") => Reply::status(202),
            ("POST", "tools/call") => {
                calls_drop_c.fetch_add(1, Ordering::SeqCst);
                Reply::stream(|stream| {
                    stream.raw(": partial\n\n");
                })
            }
            ("DELETE", _) => Reply::status(204),
            _ => Reply::status(405),
        });
        let failure = run(
            &Net::default(),
            &server.url(),
            &Values::new(),
            None,
            &AtomicBool::new(false),
            RECONNECT,
            |wire| {
                protocol::initialize(wire, Duration::from_secs(5))?;
                protocol::call_tool(
                    wire,
                    2,
                    "mutate_db",
                    &serde_json::Map::new(),
                    Duration::from_secs(5),
                )
            },
        )
        .unwrap_err();
        assert_eq!(calls_drop.load(Ordering::SeqCst), 1);
        assert!(failure.unknown_effect);

        // Case 3: SSE reconnect GET gets 404 -> stops immediately (1 GET, not 5) with SESSION_EXPIRED.
        let server = Server::start(|request| match (request.method.as_str(), request.rpc().as_str()) {
            ("POST", "initialize") => {
                Reply::json(200, answer(request, initialize_result())).with("Mcp-Session-Id", "s3")
            }
            ("POST", "notifications/initialized") => Reply::status(202),
            ("POST", "tools/call") => Reply::stream(|stream| {
                stream.raw("id: ev1\ndata:\n\n");
            }),
            ("GET", _) if request.header("last-event-id") == Some("ev1") => Reply::status(404),
            ("DELETE", _) => Reply::status(204),
            _ => Reply::status(405),
        });
        let failure = run(
            &Net::default(),
            &server.url(),
            &Values::new(),
            None,
            &AtomicBool::new(false),
            RECONNECT,
            |wire| {
                protocol::initialize(wire, Duration::from_secs(5))?;
                protocol::call_tool(
                    wire,
                    2,
                    "mutate_db",
                    &serde_json::Map::new(),
                    Duration::from_secs(5),
                )
            },
        )
        .unwrap_err();
        assert_eq!(failure.text, SESSION_EXPIRED);
        assert!(failure.unknown_effect);
        assert_eq!(
            server
                .seen()
                .iter()
                .filter(|r| r.header("last-event-id") == Some("ev1"))
                .count(),
            1
        );
    }

    #[test]
    fn cancellation_aborts_open_sse_stream_within_read_slice() {
        let server = Server::start(|request| match request.method.as_str() {
            "POST" => Reply::stream(|stream| {
                stream.raw(": hold\n\n");
                stream.hold();
            }),
            _ => Reply::status(405),
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = cancel.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            trigger.store(true, Ordering::Release);
        });
        let started = Instant::now();
        let failure = inspect_with(&server.url(), &[], &cancel, Duration::from_secs(10)).unwrap_err();
        let elapsed = started.elapsed();
        canceller.join().unwrap();
        assert_eq!(failure.kind, FailureKind::Cancelled);
        // Cancelled at ~80ms + <= 200ms READ_SLICE => returns well under 600ms.
        assert!(elapsed < Duration::from_millis(600), "elapsed: {elapsed:?}");
    }

    #[test]
    fn cancelling_stalled_sse_stream_closes_server_socket_without_leaking_reader_threads() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (peer_closed_tx, peer_closed_rx) = std::sync::mpsc::channel::<()>();

        let server_thread = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.set_read_timeout(Some(Duration::from_secs(3)));
            let mut req_buf = [0u8; 2048];
            let _ = sock.read(&mut req_buf);
            // Send SSE headers + 1 comment chunk, then stall without sending
            // any more chunks so a leaked blocking reader would hang forever.
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n\
                  c\r\n: stalled\n\n\n\r\n",
            );
            let _ = sock.flush();
            // Wait for the client to close its TCP socket upon cancellation!
            let mut probe = [0u8; 64];
            loop {
                match sock.read(&mut probe) {
                    Ok(0) => {
                        let _ = peer_closed_tx.send(());
                        break;
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::Interrupted
                        ) =>
                    {
                        break;
                    }
                    Err(_) => {
                        let _ = peer_closed_tx.send(());
                        break;
                    }
                    Ok(_) => continue,
                }
            }
        });

        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = cancel.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            trigger.store(true, Ordering::Release);
        });

        let url = format!("http://127.0.0.1:{port}/mcp");
        let failure = inspect_with(&url, &[], &cancel, Duration::from_secs(10)).unwrap_err();
        canceller.join().unwrap();
        assert_eq!(failure.kind, FailureKind::Cancelled);

        // Because `HttpWire` drops the async `reqwest::Response` and `Client`
        // without spawning blocking reader threads, the server observes EOF/RST
        // almost immediately instead of leaking the socket until server timeout.
        assert!(
            peer_closed_rx
                .recv_timeout(Duration::from_millis(800))
                .is_ok(),
            "server socket was not closed promptly after client cancellation"
        );
        server_thread.join().unwrap();
    }

    #[test]
    fn server_stream_reports_tools_list_changed_and_stream_closed() {
        let notices = Arc::new(Mutex::new(Vec::<ServerNotice>::new()));
        let sink_log = notices.clone();
        let sink: ServerNoticeSink = Arc::new(move |notice| {
            sink_log.lock().unwrap().push(notice);
        });
        let server = Server::start(|request| match (request.method.as_str(), request.rpc().as_str()) {
            ("POST", "initialize") => {
                Reply::json(200, answer(request, initialize_result())).with("Mcp-Session-Id", "s")
            }
            ("POST", "notifications/initialized") => Reply::status(202),
            ("POST", "tools/list") => {
                Reply::json(200, answer(request, json!({"tools": [tool("alpha")]})))
            }
            ("GET", _) => Reply::stream(|stream| {
                stream.event(
                    None,
                    &json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
                        .to_string(),
                );
            }),
            ("DELETE", _) => Reply::status(204),
            _ => Reply::status(405),
        });
        let result = run_with_notice(
            &Net::default(),
            &server.url(),
            &Values::new(),
            None,
            &AtomicBool::new(false),
            RECONNECT,
            Some(sink),
            |wire| {
                protocol::initialize(wire, Duration::from_secs(5))?;
                let listed = protocol::list_tools(wire, &LIMITS)?;
                let limit = Instant::now() + Duration::from_secs(3);
                while notices.lock().unwrap().len() < 2 && Instant::now() < limit {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(listed)
            },
        )
        .unwrap();
        assert_eq!(names(&result), ["alpha"]);
        assert_eq!(
            *notices.lock().unwrap(),
            vec![ServerNotice::ToolsListChanged, ServerNotice::StreamClosed]
        );
    }

    #[test]
    fn cancelling_stalled_pre_header_request_returns_within_read_slice() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hold_server = std::thread::spawn(move || {
            if let Ok((sock, _)) = listener.accept() {
                // Hold accepted TCP connection without sending any HTTP response headers!
                std::thread::sleep(Duration::from_millis(600));
                drop(sock);
            }
        });

        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = cancel.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            trigger.store(true, Ordering::Release);
        });

        let started = Instant::now();
        let url = format!("http://127.0.0.1:{port}/mcp");
        let failure = inspect_with(&url, &[], &cancel, Duration::from_secs(10)).unwrap_err();
        let elapsed = started.elapsed();
        canceller.join().unwrap();
        assert_eq!(failure.kind, FailureKind::Cancelled);
        assert!(
            elapsed < Duration::from_millis(600),
            "pre-header cancellation must not wait for 10s startup timeout: {elapsed:?}"
        );
        hold_server.join().unwrap();
    }
}
