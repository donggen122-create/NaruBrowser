//! The connection a conversation keeps to one server, and the calls of its
//! tools (`docs/CEF_R6_MCP_TOOLS.md`, 1.3, 1.4, 1.8 and 3.1).
//!
//! An [`McpSession`] connects with its first call and keeps the connection
//! for the calls after it. The connection lives on a thread of its own,
//! the *worker*: it runs inside [`connection::with_connection`],
//! initializes, and then takes the calls one at a time. Whenever the worker
//! leaves, the connection ends the way every connection of the MCP client
//! ends: the session of an HTTP server is deleted and the process tree of
//! a stdio server is gone.
//!
//! The caller waits for the worker and never for the server: every few
//! milliseconds it looks at its own cancellation and at the clock, and it
//! returns at once when either says so.
//!
//! What ends a connection, and what the next call does then:
//!
//! - the session is closed or dropped (a panic of its owner drops it), or
//!   no tool was called for [`Limits::session_idle`]: the next call
//!   connects again;
//! - a call ran out of time, or the connection broke during it: the same;
//! - the server was switched off, changed or deleted: every call is
//!   refused as [`CallError::Gone`] until the caller comes with the epoch
//!   of the server as it is then;
//! - Naru closes: no call connects any more.
//!
//! A call that the caller cancels does not end the connection: the server
//! is told with `notifications/cancelled` and an answer that still comes is
//! dropped. A connection that cannot be told (an HTTP request that waits
//! for its response is not interrupted) is replaced with the next call.
//!
//! [`Limits::session_idle`]: super::Limits

use super::{
    connection::{mask, Target, TIMED_OUT},
    manager::{Refusal, Shared, MAX_SESSIONS},
    protocol::{self, clean, Wire},
    Failure, FailureKind, Tool,
};
use serde_json::{Map, Value};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(20);
/// What a caller waits longer than a limit, for the worker to say itself
/// what became of the connection.
const SLACK: Duration = Duration::from_secs(2);
/// How long the next call waits for the worker to come back from a call
/// that was given up, before it takes a new connection. A stdio server is
/// done with it within milliseconds.
const SETTLE: Duration = Duration::from_millis(250);
/// The kinds of items a tool result has (the MCP specification).
const KNOWN_KINDS: [&str; 5] = ["text", "image", "audio", "resource_link", "resource"];
const MAX_KIND_CHARS: usize = 64;
const MAX_MEDIA_TYPE_BYTES: usize = 127;

pub(super) const ENDED: &str = "MCP 서버와의 연결이 끊겼습니다.";
const NOT_STARTED: &str = "MCP 연결을 시작하지 못했습니다.";

fn too_many() -> String {
    format!("열려 있는 MCP 연결이 너무 많습니다(최대 {MAX_SESSIONS}개). 잠시 뒤 다시 시도하세요.")
}

// ---------------------------------------------------------------- catalog

/// The servers whose tools a conversation may use, as they were when this
/// was taken.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    /// In the order the servers were added.
    pub servers: Vec<CatalogServer>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CatalogServer {
    pub name: String,
    /// Renewed whenever the settings of the server change. A call names
    /// the epoch it was planned with; see [`CallError::Gone`].
    pub epoch: u64,
    /// The cached tools, whole, in the order the server listed them.
    pub tools: Vec<Tool>,
}

// ---------------------------------------------------------------- a call

/// One call of a tool.
pub struct Call<'a> {
    /// The epoch of the server in the catalog the caller works from.
    pub epoch: u64,
    /// The name of the tool as the server listed it.
    pub tool: &'a str,
    pub arguments: &'a Map<String, Value>,
    /// The limit of the call itself; `None` is [`Limits::call`]. Connecting
    /// before the call has a limit of its own.
    ///
    /// [`Limits::call`]: super::Limits
    pub timeout: Option<Duration>,
    /// Asked every few milliseconds while the call waits; `true` gives the
    /// call up.
    pub cancelled: &'a dyn Fn() -> bool,
}

/// One item of a tool result as the server sent it. Which fields are set
/// goes with `kind`; nothing is converted, cut or decoded here. Every text
/// is without the secret values of the server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallItem {
    /// `text`, `image`, `audio`, `resource_link` or `resource`, or what
    /// else the server wrote (cut to 64 characters); empty when it wrote
    /// none.
    pub kind: String,
    /// The text of a `text` item or of an embedded text resource.
    pub text: Option<String>,
    /// Base64: the data of an image or of a sound, or the blob of an
    /// embedded resource.
    pub data: Option<String>,
    /// Lower-case, without parameters; `None` when the server wrote none,
    /// something that is no media type, or one that holds a secret value.
    pub mime_type: Option<String>,
    /// The address of a linked or embedded resource.
    pub uri: Option<String>,
    pub name: Option<String>,
    pub title: Option<String>,
}

/// What a tool answered.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CallOutput {
    pub content: Vec<CallItem>,
    pub structured_content: Option<Value>,
    /// The tool itself says that it failed; `content` says why.
    pub is_error: bool,
}

/// Why a call has no result. The texts are ready to show: they hold no
/// address and no secret value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallError {
    /// The server wants an authorization: it answered 401 or 403, or it is
    /// an OAuth server the user has not authorized Naru for (then nothing
    /// was sent).
    Auth,
    /// The server was not reached, the connection could not be set up, or
    /// it broke during the call. The call may have run all the same.
    Unreachable { reason: String },
    /// The command of a stdio server did not start or left before the
    /// connection was set up. `stderr` is the end of what it wrote.
    Start { reason: String, stderr: String },
    /// The server did not answer the call within its limit. The call may
    /// have run all the same.
    Timeout,
    /// The caller gave the call up, the session was closed during it, or
    /// Naru closes.
    Cancelled,
    /// The server is not the one of the caller's epoch any more: switched
    /// off, changed or deleted. Nothing was sent.
    Gone,
    /// The server answered the call with an error of the protocol.
    Protocol(String),
}

fn unreachable(reason: &str) -> CallError {
    CallError::Unreachable {
        reason: reason.to_owned(),
    }
}

fn refused(refusal: Refusal) -> CallError {
    match refusal {
        Refusal::Gone => CallError::Gone,
        Refusal::Closing => CallError::Cancelled,
        Refusal::Auth => CallError::Auth,
        Refusal::TooMany => CallError::Unreachable { reason: too_many() },
    }
}

// ---------------------------------------------------------------- result

/// A media type is a token, not a text: it is kept as one or not at all.
fn media_type(text: &str) -> Option<String> {
    let essence = text.split(';').next().unwrap_or("").trim();
    let token = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "!#$&-^_.+".contains(c))
    };
    let (kind, subtype) = essence.split_once('/')?;
    (essence.len() <= MAX_MEDIA_TYPE_BYTES && token(kind) && token(subtype))
        .then(|| essence.to_ascii_lowercase())
}

fn call_item(item: &Value, secrets: &[&str]) -> CallItem {
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
    // An embedded resource has its fields one level down.
    let body = match item.get("resource") {
        Some(resource) if kind == "resource" && resource.is_object() => resource,
        _ => item,
    };
    let plain = |key: &str| body.get(key).and_then(Value::as_str);
    let hidden = |key: &str| plain(key).map(|text| mask(text, secrets));
    CallItem {
        kind: if KNOWN_KINDS.contains(&kind) {
            kind.to_owned()
        } else {
            clean(&mask(kind, secrets), MAX_KIND_CHARS)
        },
        text: hidden("text"),
        // Not looked through: a value of a few characters would be found
        // in any picture by chance.
        data: plain("data").or_else(|| plain("blob")).map(str::to_owned),
        // A token with a hole in it says nothing: one that holds a secret
        // value is left out.
        mime_type: plain("mimeType")
            .and_then(media_type)
            .filter(|kind| mask(kind, secrets) == *kind),
        uri: hidden("uri"),
        name: hidden("name"),
        title: hidden("title"),
    }
}

/// `value` without the secret values of the server, in its texts, its
/// names and its numbers.
fn masked_value(value: &Value, secrets: &[&str]) -> Value {
    match value {
        Value::String(text) => Value::String(mask(text, secrets)),
        Value::Number(number) => {
            let text = number.to_string();
            let masked = mask(&text, secrets);
            if masked == text {
                value.clone()
            } else {
                Value::String(masked)
            }
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| masked_value(item, secrets))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, value)| (mask(name, secrets), masked_value(value, secrets)))
                .collect(),
        ),
        Value::Null | Value::Bool(_) => value.clone(),
    }
}

/// The shortest value that is hidden in a result.
const MIN_RESULT_SECRET_BYTES: usize = 12;

/// The values that are hidden in a result: the long ones. A value of a few
/// characters ("true", "8080", "json") is a word of ordinary answers too,
/// and hiding it there would change what the tool said; a token is never
/// that short. An error text hides every value: nothing is lost there.
fn result_secrets<'a>(secrets: &[&'a str]) -> Vec<&'a str> {
    secrets
        .iter()
        .copied()
        .filter(|value| value.len() >= MIN_RESULT_SECRET_BYTES)
        .collect()
}

/// The result of `tools/call`, item by item. A result without a content
/// list has no items.
fn output(result: &Value, secrets: &[&str]) -> CallOutput {
    CallOutput {
        content: result
            .get("content")
            .and_then(Value::as_array)
            .map(|items| items.iter().map(|item| call_item(item, secrets)).collect())
            .unwrap_or_default(),
        structured_content: result
            .get("structuredContent")
            .filter(|value| !value.is_null())
            .map(|value| masked_value(value, secrets)),
        is_error: result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

// ---------------------------------------------------------------- worker

/// What ends a connection or the request that is on its way. The worker,
/// its session and the manager share it.
pub(super) struct Signals {
    /// The connection has to end.
    stop: AtomicBool,
    /// ... and its server gets no time to leave by itself.
    hard: AtomicBool,
    /// The worker waits for the server: the connection is being set up, or
    /// a request is on its way.
    busy: AtomicBool,
    /// The worker takes no more calls.
    left: AtomicBool,
    /// The cancel flag of the connection: it ends the request that is on
    /// its way.
    wire: Arc<AtomicBool>,
}

impl Signals {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            stop: AtomicBool::new(false),
            hard: AtomicBool::new(false),
            busy: AtomicBool::new(true),
            left: AtomicBool::new(false),
            wire: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Ends the connection at once, whatever it is doing.
    pub(super) fn end(&self) {
        self.hard.store(true, SeqCst);
        self.stop.store(true, SeqCst);
        self.wire.store(true, SeqCst);
    }

    /// Ends the connection. A server that is asked nothing gets the time
    /// to leave by itself; what the worker waits for is given up.
    fn close(&self) {
        self.stop.store(true, SeqCst);
        // The worker says that it is busy before it looks at `stop`: one
        // of the two sees the other.
        if self.busy.load(SeqCst) {
            self.wire.store(true, SeqCst);
        }
    }

    pub(super) fn stopped(&self) -> bool {
        self.stop.load(SeqCst)
    }

    /// No call can be handed to the connection any more.
    fn gone(&self) -> bool {
        self.stopped() || self.left.load(SeqCst)
    }
}

#[derive(Default)]
struct JobFlags {
    /// Nobody waits for the answer any more.
    abandoned: AtomicBool,
    /// The worker has taken the call: it may have reached the server.
    started: AtomicBool,
}

type Answer = Result<CallOutput, Failure>;

struct Job {
    tool: String,
    arguments: Map<String, Value>,
    timeout: Duration,
    flags: Arc<JobFlags>,
    reply: Sender<Answer>,
}

/// Takes the connection out of the manager when its worker leaves, however
/// it leaves.
struct Retire {
    shared: Arc<Shared>,
    id: u64,
    signals: Arc<Signals>,
}

impl Drop for Retire {
    fn drop(&mut self) {
        self.signals.left.store(true, SeqCst);
        self.shared.retire(self.id);
    }
}

/// The life of one connection: connect, initialize, serve the calls, end.
fn work(
    shared: Arc<Shared>,
    id: u64,
    target: Target,
    signals: Arc<Signals>,
    jobs: Receiver<Job>,
    ready: Sender<Result<(), Failure>>,
    ended: Sender<()>,
) {
    // Dropped last: whoever waits for the end waits for all of this.
    let _ended = ended;
    let _retire = Retire {
        shared: shared.clone(),
        id,
        signals: signals.clone(),
    };
    let mut ready = Some(ready);
    let result = shared.connect(&target, &signals.wire, |wire| {
        protocol::initialize(wire, shared.limits().startup)?;
        signals.busy.store(false, SeqCst);
        if let Some(ready) = ready.take() {
            let _ = ready.send(Ok(()));
        }
        let result = serve(&shared, &target, &signals, &jobs, wire);
        signals.left.store(true, SeqCst);
        // A connection that is ended at once does not wait for its server
        // to leave.
        if signals.hard.load(SeqCst) {
            signals.wire.store(true, SeqCst);
        }
        result
    });
    // The connection was never set up. This is told once it has ended: a
    // stdio server has written its last words by then.
    if let (Some(ready), Err(failure)) = (ready, result) {
        let _ = ready.send(Err(failure));
    }
}

/// Takes the calls of the session until the connection is to end. `Ok`
/// and `Err` end it alike.
fn serve(
    shared: &Shared,
    target: &Target,
    signals: &Signals,
    jobs: &Receiver<Job>,
    wire: &mut dyn Wire,
) -> Result<(), Failure> {
    let idle = shared.limits().session_idle;
    // `initialize` was 1.
    let mut next_id = 2u64;
    let mut used = shared.now();
    loop {
        if signals.stopped() {
            return Ok(());
        }
        let job = match jobs.recv_timeout(POLL) {
            Ok(job) => job,
            Err(RecvTimeoutError::Timeout) => {
                if shared.now().saturating_duration_since(used) >= idle {
                    return Ok(());
                }
                continue;
            }
            // The session is gone.
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        // What a call that was given up left behind when it had ended
        // already.
        signals.wire.store(false, SeqCst);
        signals.busy.store(true, SeqCst);
        if signals.stopped() {
            let _ = job.reply.send(Err(Failure::cancelled()));
            return Ok(());
        }
        // The caller sets `abandoned` before the cancel flag, and the flag
        // was cleared before this look: a call that is given up from here
        // on finds its flag standing.
        if job.flags.abandoned.load(SeqCst) {
            signals.busy.store(false, SeqCst);
            continue;
        }
        job.flags.started.store(true, SeqCst);
        let id = next_id;
        next_id += 1;
        // A token may be renewed during the call: both are secret.
        let mut secrets = shared.secrets(target);
        let result = protocol::call_tool(wire, id, &job.tool, &job.arguments, job.timeout);
        signals.busy.store(false, SeqCst);
        secrets.extend(shared.secrets(target));
        let secrets: Vec<&str> = secrets.iter().map(String::as_str).collect();
        let mut failure = match result {
            Ok(result) => {
                used = shared.now();
                // An answer nobody waits for any more is dropped.
                if !job.flags.abandoned.load(SeqCst) {
                    let _ = job
                        .reply
                        .send(Ok(output(&result, &result_secrets(&secrets))));
                }
                continue;
            }
            Err(failure) => failure,
        };
        failure.text = mask(&failure.text, &secrets);
        match failure.kind {
            // The server refused the call; the connection is what it was.
            FailureKind::Refused => {
                used = shared.now();
                let _ = job.reply.send(Err(failure));
            }
            // The caller gave the call up: the server is told, and the
            // connection stays. The flag would refuse the notification.
            FailureKind::Cancelled if !signals.stopped() => {
                signals.wire.store(false, SeqCst);
                protocol::cancel_request(wire, id, &failure.text)?;
                used = shared.now();
            }
            _ => {
                let timed_out = failure.kind == FailureKind::Timeout;
                // The caller first: it does not wait for the notification.
                let _ = job.reply.send(Err(failure.clone()));
                if timed_out && !signals.hard.load(SeqCst) {
                    let _ = protocol::cancel_request(wire, id, &failure.text);
                }
                return Err(failure);
            }
        }
    }
}

// ---------------------------------------------------------------- session

/// The connection there is, as its session knows it.
struct Link {
    /// The epoch of the server it was made for.
    epoch: u64,
    signals: Arc<Signals>,
    /// The worker leaves when this is dropped.
    jobs: Sender<Job>,
    /// The answer to a call that was given up, for as long as the worker
    /// is not known to be back from it.
    unsettled: Option<Receiver<Answer>>,
}

impl Link {
    /// Whether the next call can be handed to this connection.
    fn takes_calls(&mut self, epoch: u64) -> bool {
        if self.epoch != epoch {
            return false;
        }
        if let Some(answer) = self.unsettled.take() {
            match answer.recv_timeout(SETTLE) {
                // The connection ended with that call.
                Ok(Err(failure)) if failure.kind != FailureKind::Refused => return false,
                Ok(_) | Err(RecvTimeoutError::Disconnected) => {}
                // The worker is still held by it.
                Err(RecvTimeoutError::Timeout) => return false,
            }
        }
        !self.signals.gone()
    }
}

#[derive(Default)]
struct State {
    link: Option<Link>,
    /// A call is on its way. It still says so when the thread of that call
    /// panicked: nobody knows then what the worker is busy with.
    calling: bool,
}

/// What became of a call that was handed to a connection.
enum Exchange {
    Done(Result<CallOutput, CallError>),
    /// The connection ended before it took the call: nothing was sent.
    NotTaken,
}

/// The connection of one conversation to one server. Nothing is connected
/// before the first call. Dropping the session ends the connection.
pub struct McpSession {
    shared: Arc<Shared>,
    name: String,
    /// Held for the length of a call: a session makes one call at a time.
    state: Mutex<State>,
    /// The signals of the connection there is, for whoever closes the
    /// session while a call is on its way.
    current: Mutex<Option<Arc<Signals>>>,
}

impl McpSession {
    pub(super) fn new(shared: Arc<Shared>, server: &str) -> Self {
        Self {
            shared,
            name: server.to_owned(),
            state: Mutex::new(State::default()),
            current: Mutex::new(None),
        }
    }

    /// The name of the server.
    pub fn server(&self) -> &str {
        &self.name
    }

    /// Calls a tool and waits for its result: at most for the limit of
    /// connecting (when there is no connection yet) and the limit of the
    /// call, and no longer than `call.cancelled` allows. One call at a
    /// time; another thread's call waits for this one.
    ///
    /// Nothing is sent when the call is already cancelled or when the server
    /// is switched off, changed since `call.epoch`, or awaiting OAuth tokens.
    pub fn call(&self, call: &Call<'_>) -> Result<CallOutput, CallError> {
        if (call.cancelled)() {
            return Err(CallError::Cancelled);
        }
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if (call.cancelled)() {
            return Err(CallError::Cancelled);
        }
        if state.calling {
            self.drop_link(&mut state, true);
        }
        state.calling = true;
        let result = self.call_once(&mut state, call);
        state.calling = false;
        result
    }

    fn call_once(&self, state: &mut State, call: &Call<'_>) -> Result<CallOutput, CallError> {
        let timeout = call.timeout.unwrap_or(self.shared.limits().call);
        // A connection that left by itself just when the call was handed
        // to it (its idle limit) is replaced, once.
        for _ in 0..2 {
            self.connected(state, call)?;
            match self.exchange(state, call, timeout) {
                Exchange::Done(result) => return result,
                Exchange::NotTaken => self.drop_link(state, false),
            }
        }
        Err(unreachable(ENDED))
    }

    /// Ends the connection without waiting for its end. A call that is on
    /// its way ends as [`CallError::Cancelled`]; the next call connects
    /// again.
    pub fn close(&self) {
        let current = self
            .current
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(signals) = current {
            signals.close();
        }
    }

    fn drop_link(&self, state: &mut State, at_once: bool) {
        *self
            .current
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        // Without its sender the worker leaves by itself.
        if let Some(link) = state.link.take() {
            if at_once {
                link.signals.end();
            }
        }
    }

    /// Why a connection that was ended from outside is gone.
    fn stopped(&self, call: &Call<'_>) -> CallError {
        match self.shared.usable(&self.name, call.epoch) {
            Err(Refusal::Gone) => CallError::Gone,
            _ => CallError::Cancelled,
        }
    }

    /// A failure before the connection was set up.
    fn connect_error(&self, failure: Failure, call: &Call<'_>) -> CallError {
        match failure.kind {
            FailureKind::AuthRequired => CallError::Auth,
            FailureKind::StdioStart => CallError::Start {
                reason: failure.text,
                stderr: failure.stderr,
            },
            FailureKind::Cancelled => self.stopped(call),
            FailureKind::Timeout
            | FailureKind::Network
            | FailureKind::Refused
            | FailureKind::Other => CallError::Unreachable {
                reason: failure.text,
            },
        }
    }

    /// A failure of the call itself.
    fn call_error(&self, failure: Failure, call: &Call<'_>) -> CallError {
        match failure.kind {
            FailureKind::Refused => CallError::Protocol(failure.text),
            FailureKind::Timeout => CallError::Timeout,
            FailureKind::AuthRequired => CallError::Auth,
            FailureKind::Cancelled => self.stopped(call),
            FailureKind::StdioStart | FailureKind::Network | FailureKind::Other => {
                CallError::Unreachable {
                    reason: failure.text,
                }
            }
        }
    }

    /// Makes sure there is a connection the call can be handed to.
    fn connected(&self, state: &mut State, call: &Call<'_>) -> Result<(), CallError> {
        // Nothing is ended here when the call is refused: the manager has
        // ended the connections of the server as it was, and one there is
        // may have been made for the server as it is now.
        self.shared
            .usable(&self.name, call.epoch)
            .map_err(refused)?;
        if let Some(link) = state.link.as_mut() {
            if link.takes_calls(call.epoch) {
                return Ok(());
            }
            self.drop_link(state, true);
        }

        let signals = Signals::new();
        let (ended_sender, ended) = mpsc::channel::<()>();
        let (id, target) = self
            .shared
            .admit(&self.name, call.epoch, &signals, ended)
            .map_err(refused)?;
        let (job_sender, jobs) = mpsc::channel::<Job>();
        let (ready_sender, ready) = mpsc::channel();
        *self
            .current
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(signals.clone());
        state.link = Some(Link {
            epoch: call.epoch,
            signals: signals.clone(),
            jobs: job_sender,
            unsettled: None,
        });
        let worker = (self.shared.clone(), signals.clone());
        let spawned = std::thread::Builder::new()
            .name("naru-mcp-session".into())
            .spawn(move || {
                let (shared, signals) = worker;
                work(
                    shared,
                    id,
                    target,
                    signals,
                    jobs,
                    ready_sender,
                    ended_sender,
                );
            });
        if spawned.is_err() {
            self.shared.retire(id);
            self.drop_link(state, true);
            return Err(unreachable(NOT_STARTED));
        }

        // The worker gives up at the limit itself and says why once its
        // server is gone.
        let limits = self.shared.limits();
        let deadline = Instant::now() + limits.startup + limits.close_grace + SLACK;
        loop {
            match ready.recv_timeout(POLL) {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(failure)) => {
                    self.drop_link(state, false);
                    return Err(self.connect_error(failure, call));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.drop_link(state, false);
                    return Err(unreachable(ENDED));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if (call.cancelled)() {
                self.drop_link(state, true);
                return Err(CallError::Cancelled);
            }
            if signals.stopped() {
                self.drop_link(state, false);
                return Err(self.stopped(call));
            }
            if Instant::now() >= deadline {
                self.drop_link(state, true);
                return Err(unreachable(TIMED_OUT));
            }
        }
    }

    /// Hands the call to the connection and waits for what becomes of it.
    fn exchange(&self, state: &mut State, call: &Call<'_>, timeout: Duration) -> Exchange {
        let Some(link) = state.link.as_ref() else {
            return Exchange::NotTaken;
        };
        let signals = link.signals.clone();
        let flags = Arc::new(JobFlags::default());
        let (reply, answer) = mpsc::channel();
        let job = Job {
            tool: call.tool.to_owned(),
            arguments: call.arguments.clone(),
            timeout,
            flags: flags.clone(),
            reply,
        };
        if (call.cancelled)() {
            return Exchange::Done(Err(CallError::Cancelled));
        }
        if link.jobs.send(job).is_err() {
            return Exchange::NotTaken;
        }
        // The worker gives up at the limit itself; this is for a worker
        // that cannot say so.
        let deadline = Instant::now() + timeout + SLACK;
        loop {
            match answer.recv_timeout(POLL) {
                Ok(Ok(output)) => return Exchange::Done(Ok(output)),
                Ok(Err(failure)) => {
                    // Any failure but a refused call ended the connection.
                    if failure.kind != FailureKind::Refused {
                        self.drop_link(state, false);
                    }
                    return Exchange::Done(Err(self.call_error(failure, call)));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.drop_link(state, false);
                    return if flags.started.load(SeqCst) {
                        Exchange::Done(Err(unreachable(ENDED)))
                    } else {
                        Exchange::NotTaken
                    };
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if (call.cancelled)() {
                // In this order; see the worker.
                flags.abandoned.store(true, SeqCst);
                signals.wire.store(true, SeqCst);
                if let Some(link) = state.link.as_mut() {
                    link.unsettled = Some(answer);
                }
                return Exchange::Done(Err(CallError::Cancelled));
            }
            if signals.stopped() {
                self.drop_link(state, false);
                return Exchange::Done(Err(self.stopped(call)));
            }
            if Instant::now() >= deadline {
                self.drop_link(state, true);
                return Exchange::Done(Err(CallError::Timeout));
            }
        }
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_result_is_read_item_by_item() {
        let result = json!({
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "image", "data": "aW1hZ2U=", "mimeType": "image/PNG; q=1"},
                {"type": "audio", "data": "c291bmQ=", "mimeType": "audio/wav"},
                {"type": "resource_link", "uri": "file:///a.txt", "name": "a.txt",
                 "title": "A", "mimeType": "text/plain"},
                {"type": "resource", "resource": {"uri": "file:///b.md",
                    "mimeType": "text/markdown", "text": "# b"}},
                {"type": "resource", "resource": {"uri": "file:///c.bin", "blob": "AAEC"}},
                {"type": "video", "text": "?", "mimeType": "not a media type"},
                {"text": "no kind"},
                "not an object",
            ],
            "structuredContent": {"n": 1},
            "isError": true,
        });
        let item = |kind: &str| CallItem {
            kind: kind.into(),
            ..CallItem::default()
        };
        let text = |text: &str| Some(text.to_owned());
        assert_eq!(
            output(&result, &[]),
            CallOutput {
                content: vec![
                    CallItem {
                        text: text("hello"),
                        ..item("text")
                    },
                    CallItem {
                        data: text("aW1hZ2U="),
                        mime_type: text("image/png"),
                        ..item("image")
                    },
                    CallItem {
                        data: text("c291bmQ="),
                        mime_type: text("audio/wav"),
                        ..item("audio")
                    },
                    CallItem {
                        uri: text("file:///a.txt"),
                        name: text("a.txt"),
                        title: text("A"),
                        mime_type: text("text/plain"),
                        ..item("resource_link")
                    },
                    CallItem {
                        uri: text("file:///b.md"),
                        mime_type: text("text/markdown"),
                        text: text("# b"),
                        ..item("resource")
                    },
                    CallItem {
                        uri: text("file:///c.bin"),
                        data: text("AAEC"),
                        ..item("resource")
                    },
                    CallItem {
                        text: text("?"),
                        ..item("video")
                    },
                    CallItem {
                        text: text("no kind"),
                        ..item("")
                    },
                    item(""),
                ],
                structured_content: Some(json!({"n": 1})),
                is_error: true,
            }
        );
        // What a server leaves out is not there.
        for empty in [
            json!({}),
            json!({"content": "text"}),
            json!({"structuredContent": null}),
        ] {
            assert_eq!(output(&empty, &[]), CallOutput::default(), "{empty}");
        }
        assert_eq!(
            output(&json!({"content": [], "structuredContent": [1, "a"]}), &[]),
            CallOutput {
                structured_content: Some(json!([1, "a"])),
                ..CallOutput::default()
            }
        );
        // The kind of an item is one line of at most 64 characters.
        let long = output(
            &json!({"content": [{"type": format!("a\nb{}", "x".repeat(100))}]}),
            &[],
        );
        assert_eq!(long.content[0].kind, format!("a b{}", "x".repeat(61)));
    }

    #[test]
    fn only_a_value_as_long_as_a_token_is_hidden_in_a_result() {
        let secrets = [
            "true",
            "8080",
            "json",
            "short-11chr",
            "tok-secret-12",
            "sk-live-0123456789abcdef",
        ];
        assert_eq!(
            result_secrets(&secrets),
            ["tok-secret-12", "sk-live-0123456789abcdef"]
        );
        let shown = output(
            &json!({"content": [{"type": "text",
                "text": "ok: true, port 8080, json, key sk-live-0123456789abcdef"}]}),
            &result_secrets(&secrets),
        );
        assert_eq!(
            shown.content[0].text.as_deref(),
            Some("ok: true, port 8080, json, key [가림]")
        );
    }

    #[test]
    fn the_secrets_of_the_server_are_hidden_in_every_text_of_a_result() {
        let secrets = ["tok-secret-1", "8080", "text", "image"];
        let result = json!({
            "content": [
                {"type": "text", "text": "the key is tok-secret-1, the port 8080"},
                {"type": "image", "data": "tok-secret-1/8080+text", "mimeType": "image/png"},
                {"type": "audio", "data": "c291bmQ=", "mimeType": "audio/wav"},
                {"type": "resource_link", "uri": "https://example.test/?k=tok-secret-1",
                 "name": "tok-secret-1.txt", "title": "port 8080"},
                {"type": "resource", "resource": {"uri": "file:///tok-secret-1",
                    "text": "tok-secret-1", "mimeType": "tok-secret-1/8080"}},
                {"type": "tok-secret-1"},
            ],
            "structuredContent": {
                "tok-secret-1": ["tok-secret-1", 8080, 80801, 80, true, null,
                    {"deep": "x tok-secret-1 y"}],
            },
        });
        let shown = output(&result, &secrets);
        let content = &shown.content;
        assert_eq!(
            content[0].text.as_deref(),
            Some("the key is [가림], the port [가림]")
        );
        // The five kinds of the protocol stay what they are, whatever a
        // server was given as a value.
        assert_eq!(
            (content[0].kind.as_str(), content[1].kind.as_str()),
            ("text", "image")
        );
        // A media type that holds a value is left out; base64 is not
        // looked through.
        assert_eq!(content[1].mime_type, None);
        assert_eq!(content[1].data.as_deref(), Some("tok-secret-1/8080+text"));
        assert_eq!(content[2].mime_type.as_deref(), Some("audio/wav"));
        assert_eq!(
            content[3],
            CallItem {
                kind: "resource_link".into(),
                uri: Some("https://example.test/?k=[가림]".into()),
                name: Some("[가림].txt".into()),
                title: Some("port [가림]".into()),
                ..CallItem::default()
            }
        );
        assert_eq!(content[4].uri.as_deref(), Some("file:///[가림]"));
        assert_eq!(content[4].text.as_deref(), Some("[가림]"));
        assert_eq!(content[4].mime_type, None);
        assert_eq!(content[5].kind, "[가림]");
        assert_eq!(
            shown.structured_content,
            Some(
                json!({"[가림]": ["[가림]", "[가림]", "[가림]1", 80, true, null,
                {"deep": "x [가림] y"}]})
            )
        );
        let text = serde_json::to_string(&shown.structured_content).unwrap();
        assert!(!text.contains("tok-secret-1") && !text.contains("8080"));
    }

    #[test]
    fn a_media_type_is_a_token_or_nothing() {
        assert_eq!(media_type("image/png").as_deref(), Some("image/png"));
        assert_eq!(
            media_type(" Text/Plain ; charset=utf-8").as_deref(),
            Some("text/plain")
        );
        assert_eq!(
            media_type("application/vnd.api+json").as_deref(),
            Some("application/vnd.api+json")
        );
        for bad in [
            "",
            "png",
            "image/",
            "/png",
            "image/p ng",
            "a/b/c",
            "이미지/png",
        ] {
            assert_eq!(media_type(bad), None, "{bad}");
        }
        assert_eq!(media_type(&format!("a/{}", "b".repeat(126))), None);
    }

    #[test]
    fn a_connection_is_ended_at_once_or_left_the_time_to_leave() {
        // Asked nothing: the server may leave by itself.
        let signals = Signals::new();
        signals.busy.store(false, SeqCst);
        signals.close();
        assert!(signals.stopped() && signals.gone());
        assert!(!signals.wire.load(SeqCst) && !signals.hard.load(SeqCst));
        // A request on its way is given up.
        let signals = Signals::new();
        signals.busy.store(true, SeqCst);
        signals.close();
        assert!(signals.stopped() && signals.wire.load(SeqCst));
        assert!(!signals.hard.load(SeqCst));
        // At once: whatever it is doing.
        let signals = Signals::new();
        signals.end();
        assert!(signals.stopped() && signals.wire.load(SeqCst) && signals.hard.load(SeqCst));
        // A worker that left takes no more calls.
        let signals = Signals::new();
        assert!(!signals.gone());
        signals.left.store(true, SeqCst);
        assert!(signals.gone() && !signals.stopped());
    }

    #[test]
    fn what_a_session_is_refused_becomes_an_error_of_the_call() {
        assert_eq!(refused(Refusal::Gone), CallError::Gone);
        assert_eq!(refused(Refusal::Closing), CallError::Cancelled);
        assert_eq!(refused(Refusal::Auth), CallError::Auth);
        assert_eq!(
            refused(Refusal::TooMany),
            CallError::Unreachable {
                reason: "열려 있는 MCP 연결이 너무 많습니다(최대 64개). 잠시 뒤 다시 시도하세요."
                    .into()
            }
        );
    }
}
