//! The MCP servers behind the commands of the shell core (the
//! specification, 1.5, 3.2, 3.7 and 3.12).
//!
//! [`Mcp`] lives on the owner thread of the shell core and never waits for
//! a server: a command either is done at once or starts a *job* on a
//! thread of its own, whose end arrives as an [`McpEvent`]. What the jobs,
//! the callback page and the owner thread share is behind one lock that is
//! never held while a server or an authorization server is talked to:
//!
//! - the stored servers and their cached tools ([`super::store`]),
//! - the status of each connection, in memory only,
//! - the authorizations in progress (`state` → flow), in memory only,
//! - an *epoch* per server, renewed whenever its settings change, so that
//!   work that began with other settings changes nothing any more.
//!
//! The work on one server is done one after the other.
//!
//! The connections the conversations keep ([`super::session`]) are not
//! such work: a call of a tool never waits for an inspection, nor the
//! other way round. The manager only knows which of them are open, so
//! that it can end them: all of them with Naru, those of one server when
//! that server is switched off, changed or deleted.

use super::{
    callback::{self, Answer, Callback, Page},
    connection::{
        self, auth_status, connected_status, default_status, failure_status, AuthStatus,
        Connection, Env, Limits, Status, Target, AUTH_CANCELLED, AUTH_EXPIRED, AUTH_FAILED,
        AUTH_FAILED_RETRY, OAUTH_SETUP_FAILED,
    },
    credentials::{Credentials, Scope},
    http::{ServerNotice, ServerNoticeSink},
    model::{
        clean_client_secret, unique_name, valid_name, Auth, Secret, Server, ServerInput, Transport,
        NAME_BAD,
    },
    net::Net,
    oauth::{self, Code, Outcome, Provider},
    protocol::Wire,
    session::{Catalog, CatalogServer, McpSession, Signals},
    store::{Store, NOT_FOUND},
    unix_millis, Failure, FailureKind, Tool,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
        Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};
use url::Url;

/// Jobs that may run or wait at the same time.
const MAX_JOBS: usize = 32;
/// Callback requests that may be answered at the same time.
const MAX_CALLBACKS: usize = 16;
/// Connections of conversations that may be open at the same time. Each
/// stdio one is a process of its own.
pub(super) const MAX_SESSIONS: usize = 64;
/// How long shutdown waits for the jobs to end their processes.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);
const LISTEN_POLL: Duration = Duration::from_millis(20);

const TOO_MANY_JOBS: &str = "MCP 작업이 너무 많이 밀려 있습니다. 잠시 뒤 다시 시도하세요.";
const NOT_STARTED: &str = "MCP 작업을 시작하지 못했습니다.";
const CLOSING: &str = "나루를 종료하고 있습니다.";
const SERVER_CHANGED: &str = "MCP 서버 설정이 그 사이 바뀌었습니다. 다시 시도해 주세요.";
const SAVE_CREDENTIAL_ERROR: &str = "서버는 저장했지만 OAuth 인증 정보를 갱신하지 못했습니다.";
const DELETE_CREDENTIAL_ERROR: &str = "서버는 삭제했지만 OAuth 인증 정보를 지우지 못했습니다.";

fn cannot_start(port: u16) -> String {
    format!("인증을 시작하지 못했습니다. 콜백 포트({port})를 열 수 없습니다.")
}

fn tools_not_loaded(name: &str) -> String {
    format!("'{name}'의 도구를 불러오지 못했습니다.")
}

/// Something the state shows has changed. `done` is the job a command
/// started and what it answers: the fields of the command's response, or
/// the text of its refusal.
#[derive(Debug)]
pub struct McpEvent {
    pub done: Option<(u64, Result<Value, String>)>,
}

/// Where the events go. It only enqueues.
pub type McpSink = Arc<dyn Fn(McpEvent) + Send + Sync>;

/// What a command began.
#[derive(Debug)]
pub enum Started {
    /// Done; the fields of the command's response.
    Done(Value),
    /// A job; its [`McpEvent`] answers the command.
    Job(u64),
}

#[derive(Clone, Debug)]
pub struct Config {
    /// The port of the OAuth callback on 127.0.0.1.
    pub callback_port: u16,
    pub limits: Limits,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            callback_port: callback::CALLBACK_PORT,
            limits: Limits::default(),
        }
    }
}

// ---------------------------------------------------------------- view

/// How Naru authenticates to an HTTP server, as the settings page reads
/// it: the same three fields whatever the kind. Only an `auto` server has
/// a client id or a client secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AuthUi {
    /// `auto`, `none` or `headers`.
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub client_id: Option<String>,
    pub has_client_secret: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind")]
pub enum TransportUi {
    #[serde(rename = "stdio")]
    Stdio {
        command_line: String,
        env_names: Vec<String>,
    },
    #[serde(rename = "streamable-http")]
    Http { url: String, auth: AuthUi },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ServerUi {
    pub name: String,
    pub enabled: bool,
    pub transport: TransportUi,
    pub connection: Connection,
    pub tools_cached: usize,
    pub refreshed_at_ms: Option<u64>,
}

/// `ai.mcp` of the published state. No secret value is part of it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct McpUi {
    /// In the order they were added.
    pub servers: Vec<ServerUi>,
    pub error: Option<String>,
}

// ---------------------------------------------------------------- shared

/// An authorization the user is busy with.
struct Flow {
    name: String,
    /// The epoch of the server when the flow began.
    epoch: u64,
    /// The generation of its credential when the flow began.
    generation: u64,
    deadline: Instant,
    /// The scope that was asked for.
    scope: Option<String>,
    resource_metadata_url: Option<String>,
}

struct Job {
    name: String,
    cancel: Arc<AtomicBool>,
    /// Disconnects when the job has ended.
    ended: Receiver<()>,
}

/// The connection of a session, as far as the manager knows it.
struct Link {
    name: String,
    signals: Arc<Signals>,
    /// Disconnects when the connection has ended and its server is gone.
    ended: Receiver<()>,
}

struct State {
    store: Store,
    epochs: HashMap<String, u64>,
    next_epoch: u64,
    /// What is known of each connection; nothing after a start.
    status: HashMap<String, Connection>,
    /// `state` → flow.
    flows: HashMap<String, Flow>,
    /// Server → the `state` of its flow.
    flow_of: HashMap<String, String>,
    /// The callback address is open.
    listening: bool,
    jobs: HashMap<u64, Job>,
    next_job: u64,
    /// The connections of the sessions that are open.
    links: HashMap<u64, Link>,
    next_link: u64,
}

pub(super) struct Shared {
    state: Mutex<State>,
    creds: Credentials,
    net: Net,
    config: Config,
    redirect_url: String,
    sink: Mutex<McpSink>,
    /// One lock per server: its work is done one after the other.
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Per-server single-flight mutex serializing concurrent OAuth token
    /// refresh exchanges across parallel sessions and inspections.
    refresh_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Servers that emitted `notifications/tools/list_changed` since their
    /// last inspection (kept out-of-band so active turn snapshots stay frozen).
    list_changed_servers: Mutex<HashSet<String>>,
    closing: AtomicBool,
    callbacks: AtomicUsize,
    /// What the clock of the sessions is ahead of the real one, in
    /// milliseconds. Only a test moves it.
    clock_ahead_ms: AtomicU64,
}

/// Why a session gets no connection to a server, or may not use the one it
/// has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    /// The server is not the one the caller saw any more: switched off,
    /// deleted or changed.
    Gone,
    /// Naru is closing.
    Closing,
    /// An OAuth server the user has not authorized Naru for.
    Auth,
    TooMany,
}

/// The identity the credential of an OAuth server is bound to.
fn identity_of(server: &Server) -> Option<(Url, String)> {
    let url = Url::parse(server.url()?).ok()?;
    let identity = oauth::identity(&url, server.client_id());
    Some((url, identity))
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn emit(&self, event: McpEvent) {
        let sink = self
            .sink
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        sink(event);
    }

    fn changed(&self) {
        self.emit(McpEvent { done: None });
    }

    fn server_lock(&self, name: &str) -> Arc<Mutex<()>> {
        self.locks
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(name.to_owned())
            .or_default()
            .clone()
    }

    pub(super) fn refresh_lock(&self, name: &str) -> Arc<Mutex<()>> {
        self.refresh_locks
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(name.to_owned())
            .or_default()
            .clone()
    }

    pub(super) fn mark_tools_list_changed(&self, name: &str) {
        let inserted = self
            .list_changed_servers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(name.to_owned());
        if inserted {
            self.changed();
        }
    }

    pub(super) fn clear_tools_list_changed(&self, name: &str) {
        self.list_changed_servers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(name);
    }

    pub(super) fn has_tools_list_changed(&self, name: &str) -> bool {
        self.list_changed_servers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains(name)
    }

    fn has_tokens(&self, name: &str, server: &Server) -> bool {
        server.is_oauth()
            && identity_of(server)
                .is_some_and(|(_, identity)| self.creds.read(name, &identity).tokens.is_some())
    }

    fn env<'a>(&'a self, cancel: &'a Arc<AtomicBool>) -> Env<'a> {
        Env {
            net: &self.net,
            limits: &self.config.limits,
            cancel,
        }
    }

    /// The OAuth side of a server, for work that cannot send the user
    /// anywhere.
    fn provider<'a>(&'a self, name: &str, server: &Server) -> Option<Provider<'a>> {
        if !server.is_oauth() {
            return None;
        }
        let (url, _) = identity_of(server)?;
        Some(
            Provider::new(
                &self.creds,
                name,
                &url,
                server.client_id(),
                &self.redirect_url,
                self.config.limits.oauth_request,
            )
            .with_refresh_lock(self.refresh_lock(name)),
        )
    }
}

/// What a session needs of the manager. Nothing here takes the lock of a
/// server: a call never waits behind an inspection.
impl Shared {
    pub(super) fn limits(&self) -> &Limits {
        &self.config.limits
    }

    /// The time the idle limit of a session is measured with.
    pub(super) fn now(&self) -> Instant {
        Instant::now() + Duration::from_millis(self.clock_ahead_ms.load(Ordering::Acquire))
    }

    /// The servers that are switched on and whose tools are cached, as they
    /// are now. Nothing is connected to.
    pub(super) fn catalog(&self) -> Catalog {
        let state = self.lock();
        let servers = state
            .store
            .servers()
            .iter()
            .filter(|(_, server)| server.enabled)
            .filter_map(|(name, _)| {
                Some(CatalogServer {
                    name: name.clone(),
                    epoch: state.epoch(name)?,
                    tools: state.store.inventory(name)?.tools.clone(),
                })
            })
            .collect();
        Catalog { servers }
    }

    fn check(&self, state: &State, name: &str, epoch: u64) -> Result<(), Refusal> {
        if self.closing.load(Ordering::Acquire) {
            return Err(Refusal::Closing);
        }
        let current = state.store.get(name).is_some_and(|server| server.enabled)
            && state.epoch(name) == Some(epoch);
        if current {
            Ok(())
        } else {
            Err(Refusal::Gone)
        }
    }

    /// Whether the server `name` is still switched on and the one that had
    /// `epoch`.
    pub(super) fn usable(&self, name: &str, epoch: u64) -> Result<(), Refusal> {
        self.check(&self.lock(), name, epoch)
    }

    /// Registers the connection a session is about to open and hands out
    /// what it connects with. From here on the manager ends the connection
    /// with its server's settings and with Naru; [`Shared::retire`] takes
    /// it out again.
    pub(super) fn admit(
        &self,
        name: &str,
        epoch: u64,
        signals: &Arc<Signals>,
        ended: Receiver<()>,
    ) -> Result<(u64, Target), Refusal> {
        let mut state = self.lock();
        self.check(&state, name, epoch)?;
        let server = state.store.get(name).ok_or(Refusal::Gone)?.clone();
        // A tool of an OAuth server does not run without a token; nobody
        // is sent to the authorization server from a conversation.
        if server.is_oauth() && !self.has_tokens(name, &server) {
            return Err(Refusal::Auth);
        }
        state
            .links
            .retain(|_, link| !matches!(link.ended.try_recv(), Err(TryRecvError::Disconnected)));
        if state.links.len() >= MAX_SESSIONS {
            return Err(Refusal::TooMany);
        }
        let id = state.next_link;
        state.next_link += 1;
        state.links.insert(
            id,
            Link {
                name: name.to_owned(),
                signals: signals.clone(),
                ended,
            },
        );
        let target = Target {
            name: name.to_owned(),
            values: state.store.values(name),
            server,
        };
        Ok((id, target))
    }

    pub(super) fn retire(&self, id: u64) {
        self.lock().links.remove(&id);
    }

    /// Connects to the server and lets `exchange` talk to it, for as long
    /// as it likes; `cancel` ends whatever it waits for. An OAuth server is
    /// talked to with its stored tokens, renewed when they are refused.
    pub(super) fn connect<T>(
        self: &Arc<Self>,
        target: &Target,
        cancel: &Arc<AtomicBool>,
        exchange: impl FnOnce(&mut dyn Wire) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let mut provider = self.provider(&target.name, &target.server);
        let owner = Arc::downgrade(self);
        let server_name = target.name.clone();
        let notice_sink: ServerNoticeSink = Arc::new(move |notice| {
            if notice == ServerNotice::ToolsListChanged {
                if let Some(shared) = owner.upgrade() {
                    shared.mark_tools_list_changed(&server_name);
                }
            }
        });
        connection::with_connection_and_notice(
            &self.env(cancel),
            target,
            provider.as_mut(),
            Some(notice_sink),
            exchange,
        )
    }

    /// The secret values of a server as they are now: a token may have
    /// been renewed since its connection began.
    pub(super) fn secrets(&self, target: &Target) -> Vec<String> {
        let credential = identity_of(&target.server)
            .filter(|_| target.server.is_oauth())
            .map(|(_, identity)| self.creds.read(&target.name, &identity));
        connection::secret_values(&target.values, credential.as_ref())
    }
}

impl State {
    fn epoch(&self, name: &str) -> Option<u64> {
        self.epochs.get(name).copied()
    }

    fn renew_epoch(&mut self, name: &str) {
        self.next_epoch += 1;
        self.epochs.insert(name.to_owned(), self.next_epoch);
    }

    /// The status of a server: what is known, or what its cache says.
    fn connection(&self, shared: &Shared, name: &str, server: &Server) -> Connection {
        self.status.get(name).cloned().unwrap_or_else(|| {
            default_status(
                server.is_oauth(),
                shared.has_tokens(name, server),
                self.store.inventory(name).is_some(),
            )
        })
    }

    /// Ends the authorization of a server that is in progress: its `state`
    /// is worth nothing any more and its verifier is deleted. A server that
    /// was waiting for the user is back to "connect".
    fn drop_flow(&mut self, shared: &Shared, name: &str) {
        let Some(flow) = self
            .flow_of
            .remove(name)
            .and_then(|key| self.flows.remove(&key))
        else {
            return;
        };
        if let Some(server) = self.store.get(name) {
            if let Some((_, identity)) = identity_of(server) {
                let _ = shared
                    .creds
                    .invalidate(name, &identity, flow.generation, Scope::Verifier);
            }
            if self
                .status
                .get(name)
                .is_some_and(|connection| connection.status == Status::Connecting)
            {
                let auth = auth_status(server.is_oauth(), shared.has_tokens(name, server));
                self.status.insert(
                    name.to_owned(),
                    Connection::new(Status::Connect, auth, None),
                );
            }
        }
    }

    fn cancel_jobs(&self, name: &str) {
        for job in self.jobs.values().filter(|job| job.name == name) {
            job.cancel.store(true, Ordering::Release);
        }
    }

    /// Ends the connections the conversations have to a server, at once.
    fn end_links(&self, name: &str) {
        for link in self.links.values().filter(|link| link.name == name) {
            link.signals.end();
        }
    }

    /// Everything that is only known of a server of this name and these
    /// settings.
    fn forget(&mut self, shared: &Shared, name: &str) {
        self.drop_flow(shared, name);
        self.status.remove(name);
        self.epochs.remove(name);
        self.cancel_jobs(name);
        self.end_links(name);
        shared.clear_tools_list_changed(name);
        shared
            .refresh_locks
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(name);
    }

    fn server_ui(&self, shared: &Shared, name: &str, server: &Server) -> ServerUi {
        let transport = match &server.transport {
            Transport::Stdio { env_names, .. } => TransportUi::Stdio {
                command_line: server.command_line().unwrap_or_default(),
                env_names: env_names.clone(),
            },
            Transport::Http { url, auth } => TransportUi::Http {
                url: url.clone(),
                auth: match auth {
                    Auth::Auto { client_id } => AuthUi {
                        kind: "auto",
                        client_id: client_id.clone(),
                        has_client_secret: identity_of(server).is_some_and(|(_, identity)| {
                            shared.creds.read(name, &identity).client_secret.is_some()
                        }),
                    },
                    Auth::None => AuthUi {
                        kind: "none",
                        client_id: None,
                        has_client_secret: false,
                    },
                    // The names of the headers come with their values, to
                    // the edit form only (`ai_mcp_server_get`).
                    Auth::Headers { .. } => AuthUi {
                        kind: "headers",
                        client_id: None,
                        has_client_secret: false,
                    },
                },
            },
        };
        let inventory = self.store.inventory(name);
        ServerUi {
            name: name.to_owned(),
            enabled: server.enabled,
            transport,
            connection: self.connection(shared, name, server),
            tools_cached: inventory.map_or(0, |inventory| inventory.tools.len()),
            refreshed_at_ms: inventory.map(|inventory| inventory.refreshed_at_ms),
        }
    }
}

/// A server as a job found it, with the epoch it had.
struct Snapshot {
    target: Target,
    epoch: u64,
}

/// The stored server of `name`. With `epoch`, only when its settings are
/// still those the command saw.
fn snapshot(shared: &Shared, name: &str, epoch: Option<u64>) -> Result<Snapshot, String> {
    let state = shared.lock();
    let server = state.store.get(name).ok_or(NOT_FOUND)?;
    let current = state.epoch(name).ok_or(NOT_FOUND)?;
    if epoch.is_some_and(|epoch| epoch != current) {
        return Err(SERVER_CHANGED.into());
    }
    Ok(Snapshot {
        target: Target {
            name: name.to_owned(),
            server: server.clone(),
            values: state.store.values(name),
        },
        epoch: current,
    })
}

/// Sets what a piece of work found out about a server, unless its settings
/// changed since: then nothing is touched and its status of now comes back.
fn conclude(
    shared: &Shared,
    snapshot: &Snapshot,
    tools: Option<Vec<Tool>>,
    connection: impl FnOnce(bool) -> Connection,
) -> Connection {
    let name = &snapshot.target.name;
    let server = &snapshot.target.server;
    let mut state = shared.lock();
    if state.epoch(name) != Some(snapshot.epoch) {
        return match state.store.get(name) {
            Some(server) => state.connection(shared, name, server),
            None => default_status(server.is_oauth(), false, false),
        };
    }
    if let Some(tools) = tools {
        state.store.set_inventory(name, tools, unix_millis());
        shared.clear_tools_list_changed(name);
    }
    let connection = connection(shared.has_tokens(name, server));
    state.status.insert(name.clone(), connection.clone());
    connection
}

/// An inspection of a stored server and what it leaves: the tools cached
/// when it worked, and the status either way. This is what saving,
/// switching on and refreshing a server do; it cannot send the user to an
/// authorization.
fn inspect_stored(shared: &Shared, snapshot: &Snapshot, cancel: &Arc<AtomicBool>) -> Connection {
    let server = &snapshot.target.server;
    let mut provider = shared.provider(&snapshot.target.name, server);
    let result = connection::inspect(&shared.env(cancel), &snapshot.target, provider.as_mut());
    let oauth = server.is_oauth();
    match result {
        Ok(tools) => conclude(shared, snapshot, Some(tools), |tokens| {
            connected_status(oauth, tokens)
        }),
        Err(failure) => conclude(shared, snapshot, None, |tokens| {
            failure_status(&failure, oauth, tokens)
        }),
    }
}

// ---------------------------------------------------------------- connect

/// Registers the flow of an authorization request that is ready and opens
/// the callback address for it.
fn begin_flow(
    shared: &Arc<Shared>,
    snapshot: &Snapshot,
    provider: &mut Provider,
) -> Result<Connection, String> {
    let name = &snapshot.target.name;
    let interactive = provider.interactive.take().unwrap_or_default();
    let mut state = shared.lock();
    let ready = if state.epoch(name) != Some(snapshot.epoch) {
        Err(SERVER_CHANGED.to_owned())
    } else if shared.closing.load(Ordering::Acquire) {
        Err(CLOSING.to_owned())
    } else {
        ensure_listening(shared, &mut state)
    };
    let (Ok(()), Some(url)) = (&ready, interactive.authorization_url) else {
        // Nobody will come back with this verifier.
        let _ = provider.invalidate(Scope::Verifier);
        return Err(ready.err().unwrap_or_else(|| NOT_STARTED.to_owned()));
    };
    state.flows.insert(
        interactive.state.clone(),
        Flow {
            name: name.clone(),
            epoch: snapshot.epoch,
            generation: provider.generation(),
            deadline: Instant::now() + shared.config.limits.flow_ttl,
            scope: interactive.scope,
            resource_metadata_url: interactive.resource_metadata_url,
        },
    );
    state.flow_of.insert(name.clone(), interactive.state);
    let connection = Connection {
        status: Status::Connecting,
        auth_status: AuthStatus::Required,
        message: None,
        authorization_url: Some(url),
    };
    state.status.insert(name.clone(), connection.clone());
    Ok(connection)
}

/// The connect command (the specification, 3.2).
fn connect(
    shared: &Arc<Shared>,
    name: &str,
    cancel: &Arc<AtomicBool>,
) -> Result<Connection, String> {
    let snapshot = snapshot(shared, name, None)?;
    // An authorization that was in progress is over.
    shared.lock().drop_flow(shared, name);
    let server = &snapshot.target.server;
    let Some(provider) = shared.provider(name, server) else {
        return Ok(inspect_stored(shared, &snapshot, cancel));
    };
    let mut provider = provider.interactive(oauth::generate_state());
    let invalid = |text: &str| {
        conclude(shared, &snapshot, None, |_| {
            Connection::new(Status::InvalidServer, AuthStatus::Required, Some(text))
        })
    };
    if !provider.has_tokens() {
        match oauth::authorize(&shared.net, &mut provider, &oauth::Request::default()) {
            Ok(Outcome::Redirect) => return begin_flow(shared, &snapshot, &mut provider),
            Ok(Outcome::Authorized) => {}
            Err(error) => {
                let failure = error.into_failure();
                return Ok(match failure.kind {
                    // An address that does not answer is told as that.
                    FailureKind::Timeout | FailureKind::Network | FailureKind::AuthRequired => {
                        conclude(shared, &snapshot, None, |tokens| {
                            failure_status(&failure, true, tokens)
                        })
                    }
                    // Why the setup failed is shown as it is.
                    _ => invalid(&failure.text),
                });
            }
        }
    }
    let result = connection::inspect(&shared.env(cancel), &snapshot.target, Some(&mut provider));
    let has_address = provider
        .interactive
        .as_ref()
        .is_some_and(|interactive| interactive.authorization_url.is_some());
    Ok(match result {
        Ok(tools) => conclude(shared, &snapshot, Some(tools), |tokens| {
            connected_status(true, tokens)
        }),
        // The server refused the tokens and they could not be renewed:
        // the user has to authorize Naru again.
        Err(failure) if oauth::needs_user(&failure) && has_address => {
            begin_flow(shared, &snapshot, &mut provider)?
        }
        Err(failure) if oauth::needs_user(&failure) => {
            conclude(shared, &snapshot, None, |tokens| {
                Connection::new(
                    Status::InvalidServer,
                    auth_status(true, tokens),
                    Some(OAUTH_SETUP_FAILED),
                )
            })
        }
        // Anything else by the table, a token the server still refuses
        // after its renewal included.
        Err(failure) => conclude(shared, &snapshot, None, |tokens| {
            failure_status(&failure, true, tokens)
        }),
    })
}

// ---------------------------------------------------------------- callback

/// Opens the callback address, unless it is open. The lock of the state is
/// held: whoever closes it does so under the same lock.
fn ensure_listening(shared: &Arc<Shared>, state: &mut State) -> Result<(), String> {
    if state.listening {
        return Ok(());
    }
    let port = shared.config.callback_port;
    let listener = TcpListener::bind(("127.0.0.1", port))
        .and_then(|listener| listener.set_nonblocking(true).map(|()| listener))
        .map_err(|_| cannot_start(port))?;
    let owner = shared.clone();
    std::thread::Builder::new()
        .name("naru-mcp-callback".into())
        .spawn(move || listen(owner, listener))
        .map_err(|_| cannot_start(port))?;
    state.listening = true;
    Ok(())
}

/// Serves the callback address while a flow waits, ends the flows whose
/// time is up, and closes the address with the last of them.
fn listen(shared: Arc<Shared>, listener: TcpListener) {
    loop {
        match listener.accept() {
            Ok((stream, peer)) => {
                if shared.callbacks.fetch_add(1, Ordering::AcqRel) < MAX_CALLBACKS {
                    let owner = shared.clone();
                    let spawned = std::thread::Builder::new()
                        .name("naru-mcp-callback".into())
                        .spawn(move || {
                            serve(&owner, stream, peer);
                            owner.callbacks.fetch_sub(1, Ordering::AcqRel);
                        });
                    if spawned.is_ok() {
                        continue;
                    }
                }
                shared.callbacks.fetch_sub(1, Ordering::AcqRel);
            }
            Err(_) => std::thread::sleep(LISTEN_POLL),
        }
        let mut expired = false;
        let mut state = shared.lock();
        let now = Instant::now();
        let due: Vec<String> = state
            .flows
            .iter()
            .filter(|(_, flow)| flow.deadline <= now)
            .map(|(key, _)| key.clone())
            .collect();
        for key in due {
            let Some(flow) = state.flows.remove(&key) else {
                continue;
            };
            state.flow_of.remove(&flow.name);
            expired = true;
            let Some(server) = state.store.get(&flow.name).cloned() else {
                continue;
            };
            if let Some((_, identity)) = identity_of(&server) {
                let _ = shared.creds.invalidate(
                    &flow.name,
                    &identity,
                    flow.generation,
                    Scope::Verifier,
                );
            }
            if state.epoch(&flow.name) == Some(flow.epoch) {
                let auth = auth_status(true, shared.has_tokens(&flow.name, &server));
                state.status.insert(
                    flow.name.clone(),
                    Connection::new(Status::Connect, auth, Some(AUTH_EXPIRED)),
                );
            }
        }
        let close = state.flows.is_empty() || shared.closing.load(Ordering::Acquire);
        if close {
            state.listening = false;
            // The port is free before anyone can ask for it again.
            drop(listener);
            drop(state);
            if expired {
                shared.changed();
            }
            return;
        }
        drop(state);
        if expired {
            shared.changed();
        }
    }
}

fn serve(shared: &Arc<Shared>, mut stream: TcpStream, peer: SocketAddr) {
    // A connection of a listener that does not block would not block either.
    let _ = stream.set_nonblocking(false);
    let Some(request) = callback::read_request(&mut stream) else {
        return;
    };
    let answer = match callback::check_for_port(&peer, Some(shared.config.callback_port), &request)
    {
        Ok(callback) => Answer::Page(finish_flow(shared, callback)),
        Err(answer) => answer,
    };
    callback::respond(&mut stream, answer);
}

/// The user came back from the authorization server (the specification,
/// 3.7). A `state` is good for one callback, verified in constant time.
fn finish_flow(shared: &Arc<Shared>, callback: Callback) -> Page {
    let now = Instant::now();
    let flow = {
        let mut state = shared.lock();
        // Scan all active flows using constant-time state comparison without
        // short-circuiting so attackers cannot probe active state prefixes.
        let mut matched_key: Option<String> = None;
        for key in state.flows.keys() {
            if oauth::state_matches(key, &callback.state) && matched_key.is_none() {
                matched_key = Some(key.clone());
            }
        }
        // Unknown, used, cancelled or run out.
        let Some(key) = matched_key else {
            return Page::Failed;
        };
        let Some(flow) = state.flows.remove(&key) else {
            return Page::Failed;
        };
        state.flow_of.remove(&flow.name);
        flow
    };
    let name = flow.name.clone();
    if flow.deadline <= now {
        let mut state = shared.lock();
        if let Some(server) = state.store.get(&name).cloned() {
            if let Some((_, identity)) = identity_of(&server) {
                let _ = shared
                    .creds
                    .invalidate(&name, &identity, flow.generation, Scope::Verifier);
            }
            if state.epoch(&name) == Some(flow.epoch) {
                let auth = auth_status(true, shared.has_tokens(&name, &server));
                state.status.insert(
                    name.clone(),
                    Connection::new(Status::Connect, auth, Some(AUTH_EXPIRED)),
                );
            }
        }
        drop(state);
        shared.changed();
        return Page::Failed;
    }
    let current = |shared: &Shared| {
        let state = shared.lock();
        let unchanged = state.epoch(&name) == Some(flow.epoch);
        state.store.get(&name).filter(|_| unchanged).cloned()
    };
    let set = |status: Status, message: &str| {
        let mut state = shared.lock();
        if state.epoch(&name) != Some(flow.epoch) {
            return;
        }
        if let Some(server) = state.store.get(&name).cloned() {
            let auth = auth_status(true, shared.has_tokens(&name, &server));
            state
                .status
                .insert(name.clone(), Connection::new(status, auth, Some(message)));
        }
    };
    let page = match callback.code.filter(|_| callback.error.is_none()) {
        None => {
            let denied = callback.error.as_deref() == Some("access_denied");
            set(
                Status::Connect,
                if denied { AUTH_CANCELLED } else { AUTH_FAILED },
            );
            if denied {
                Page::Cancelled
            } else {
                Page::Failed
            }
        }
        Some(code) => {
            // Behind the other work on this server.
            let lock = shared.server_lock(&name);
            let _guard = lock.lock().unwrap_or_else(|error| error.into_inner());
            let code = Code {
                code,
                iss: callback.iss,
            };
            match complete_flow(shared, &flow, code) {
                Ok(()) => Page::Success,
                Err(()) => {
                    set(Status::Reconnect, AUTH_FAILED_RETRY);
                    Page::Failed
                }
            }
        }
    };
    // The verifier has done its work, whatever came of it.
    if let Some((_, identity)) = current(shared).as_ref().and_then(identity_of) {
        let _ = shared
            .creds
            .invalidate(&name, &identity, flow.generation, Scope::Verifier);
    }
    shared.changed();
    page
}

/// Exchanges the code for tokens and inspects the server with them.
fn complete_flow(shared: &Arc<Shared>, flow: &Flow, code: Code) -> Result<(), ()> {
    // The server the user authorized has to be the server of now.
    let snapshot = snapshot(shared, &flow.name, Some(flow.epoch)).map_err(|_| ())?;
    let mut provider = shared
        .provider(&flow.name, &snapshot.target.server)
        .ok_or(())?
        .with_generation(flow.generation);
    let request = oauth::Request {
        code: Some(code),
        scope: flow.scope.clone(),
        resource_metadata_url: flow.resource_metadata_url.clone(),
        skip_refresh: false,
    };
    match oauth::authorize(&shared.net, &mut provider, &request) {
        Ok(Outcome::Authorized) => {}
        _ => return Err(()),
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let tools = connection::inspect(&shared.env(&cancel), &snapshot.target, Some(&mut provider))
        .map_err(|_| ())?;
    let connection = conclude(shared, &snapshot, Some(tools), |tokens| {
        connected_status(true, tokens)
    });
    if connection.status == Status::Connected {
        Ok(())
    } else {
        Err(())
    }
}

// ---------------------------------------------------------------- commands

/// The MCP servers of a profile. Lives on the owner thread of the shell
/// core.
pub struct Mcp {
    shared: Arc<Shared>,
}

impl Mcp {
    /// Loads the servers below `data_dir` (`<profile>\naru`). Nothing is
    /// run or asked: a server is only talked to by a command.
    pub fn load(data_dir: &Path, config: Config) -> Self {
        let store = Store::load(data_dir);
        let mut state = State {
            store,
            epochs: HashMap::new(),
            next_epoch: 0,
            status: HashMap::new(),
            flows: HashMap::new(),
            flow_of: HashMap::new(),
            listening: false,
            jobs: HashMap::new(),
            next_job: 1,
            links: HashMap::new(),
            next_link: 1,
        };
        let names: Vec<String> = state
            .store
            .servers()
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        for name in names {
            state.renew_epoch(&name);
        }
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(state),
                creds: Credentials::open(data_dir),
                net: Net::default(),
                redirect_url: callback::redirect_url(config.callback_port),
                config,
                // The owner loop replaces it with its channel.
                sink: Mutex::new(Arc::new(|_| {})),
                locks: Mutex::new(HashMap::new()),
                refresh_locks: Mutex::new(HashMap::new()),
                list_changed_servers: Mutex::new(HashSet::new()),
                closing: AtomicBool::new(false),
                callbacks: AtomicUsize::new(0),
                clock_ahead_ms: AtomicU64::new(0),
            }),
        }
    }

    /// The servers as the tools of a conversation use them: a handle for
    /// any thread.
    pub fn handle(&self) -> McpHandle {
        McpHandle {
            shared: self.shared.clone(),
        }
    }

    /// See [`McpHandle::catalog`].
    pub fn catalog(&self) -> Catalog {
        self.shared.catalog()
    }

    /// See [`McpHandle::open_session`].
    pub fn open_session(&self, server: &str) -> McpSession {
        McpSession::new(self.shared.clone(), server)
    }

    /// Whether `server` emitted `notifications/tools/list_changed` since its
    /// last inspection (kept out-of-band so active turn snapshots stay frozen).
    pub fn has_tools_list_changed(&self, server: &str) -> bool {
        self.shared.has_tools_list_changed(server)
    }

    /// Moves the clock of the sessions ahead: their idle limit is half an
    /// hour.
    #[cfg(test)]
    pub(crate) fn advance_clock(&self, by: Duration) {
        self.shared
            .clock_ahead_ms
            .fetch_add(by.as_millis() as u64, Ordering::AcqRel);
    }

    /// Replaces where the events go.
    pub fn set_sink(&self, sink: McpSink) {
        *self
            .shared
            .sink
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = sink;
    }

    /// `ai.mcp`.
    pub fn view(&self) -> McpUi {
        let state = self.shared.lock();
        McpUi {
            servers: state
                .store
                .servers()
                .iter()
                .map(|(name, server)| state.server_ui(&self.shared, name, server))
                .collect(),
            error: state.store.error().map(str::to_owned),
        }
    }

    /// Starts `work` on a thread of its own; with `locked`, behind the
    /// other work on the same server.
    fn job(
        &self,
        name: &str,
        locked: bool,
        work: impl FnOnce(&Arc<Shared>, &Arc<AtomicBool>) -> Result<Value, String> + Send + 'static,
    ) -> Result<Started, String> {
        let shared = self.shared.clone();
        if shared.closing.load(Ordering::Acquire) {
            return Err(CLOSING.into());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (ended_sender, ended) = mpsc::channel::<()>();
        let id = {
            let mut state = shared.lock();
            state
                .jobs
                .retain(|_, job| !matches!(job.ended.try_recv(), Err(TryRecvError::Disconnected)));
            if state.jobs.len() >= MAX_JOBS {
                return Err(TOO_MANY_JOBS.into());
            }
            let id = state.next_job;
            state.next_job += 1;
            state.jobs.insert(
                id,
                Job {
                    name: name.to_owned(),
                    cancel: cancel.clone(),
                    ended,
                },
            );
            id
        };
        let lock = locked.then(|| shared.server_lock(name));
        let worker = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("naru-mcp-job".into())
            .spawn(move || {
                let result = {
                    let _guard = lock
                        .as_ref()
                        .map(|lock| lock.lock().unwrap_or_else(|error| error.into_inner()));
                    work(&worker, &cancel)
                };
                // The processes are gone: shutdown need not wait any longer.
                drop(ended_sender);
                worker.lock().jobs.remove(&id);
                worker.emit(McpEvent {
                    done: Some((id, result)),
                });
            });
        if spawned.is_err() {
            shared.lock().jobs.remove(&id);
            return Err(NOT_STARTED.into());
        }
        Ok(Started::Job(id))
    }

    /// `ai_mcp_test`: connects with the settings of the command and
    /// initializes. Nothing stored changes.
    pub fn test(&self, name: &str, input: ServerInput) -> Result<Started, String> {
        let name = name.trim().to_owned();
        if !valid_name(&name) {
            return Err(NAME_BAD.into());
        }
        let (server, values) = input.normalize(true)?;
        let target = Target {
            name: name.clone(),
            server,
            values,
        };
        self.job(&name, false, move |shared, cancel| {
            let mut provider = shared.provider(&target.name, &target.server);
            connection::test(&shared.env(cancel), &target, provider.as_mut())
                .map(|()| json!({"status": "connected"}))
                .map_err(|failure| failure_text(&failure))
        })
    }

    /// `ai_mcp_save` (the specification, 1.5). The name is made unique
    /// among the other servers. A change of an existing server drops its
    /// cached tools and its credential. A server that is switched on and
    /// is no OAuth server is stored switched off, inspected at once and
    /// switched on only when that worked.
    pub fn save(
        &self,
        previous_name: Option<&str>,
        name: &str,
        input: ServerInput,
        client_secret: Option<&Secret>,
    ) -> Result<Started, String> {
        let shared = &self.shared;
        let name = name.trim();
        if !valid_name(name) {
            return Err(NAME_BAD.into());
        }
        let secret = client_secret.map(clean_client_secret).transpose()?;
        let previous = previous_name.map(str::trim).filter(|name| !name.is_empty());
        let mut state = shared.lock();
        let existing = match previous {
            Some(previous) => {
                let server = state.store.get(previous).ok_or(NOT_FOUND)?.clone();
                Some((server, state.store.values(previous)))
            }
            None => None,
        };
        let was_enabled = existing.as_ref().is_none_or(|(server, _)| server.enabled);
        let (server, values) = input.normalize(was_enabled)?;
        let name = unique_name(name, |candidate| {
            Some(candidate) != previous && state.store.contains(candidate)
        });
        let changed = existing.as_ref().is_some_and(|(old, old_values)| {
            previous != Some(name.as_str()) || *old != server || *old_values != values
        });
        let inspect = server.enabled && !server.is_oauth();
        let mut stored = server.clone();
        stored.enabled &= !inspect;
        state.store.put(previous, &name, stored, values, changed)?;

        let mut credential_failed = false;
        if let (true, Some(old)) = (changed, previous) {
            // Whoever was logged in to the server as it was is logged out.
            state.forget(shared, old);
            credential_failed |= shared.creds.remove(old).is_err();
        }
        // What was known of the connection is forgotten with every save.
        state.status.remove(&name);
        if changed || existing.is_none() {
            state.renew_epoch(&name);
        }
        // Only an OAuth server has a client secret.
        let oauth_identity = identity_of(&server).filter(|_| server.is_oauth());
        if let (Some(secret), Some((_, identity))) = (secret, oauth_identity) {
            credential_failed |= shared
                .creds
                .update(&name, &identity, None, |credential| {
                    credential.client_secret = secret;
                })
                .is_err();
        }
        let credential_error = credential_failed.then_some(SAVE_CREDENTIAL_ERROR);
        let answer_name = name.clone();
        let answer = move |enabled: bool, connection: Connection, error: Option<&str>| {
            json!({"name": answer_name, "enabled": enabled, "connection": connection,
                "credential_error": error})
        };
        let connection = state.connection(shared, &name, &server);
        if !inspect {
            return Ok(Started::Done(answer(
                server.enabled,
                connection,
                credential_error,
            )));
        }
        let epoch = state.epoch(&name);
        drop(state);
        // The server is saved, switched off, even when it cannot be
        // inspected now.
        let not_inspected = answer(false, connection, credential_error);
        let job_name = name.clone();
        let started = self.job(&name, true, move |shared, cancel| {
            let snapshot = snapshot(shared, &job_name, epoch)?;
            let connection = inspect_stored(shared, &snapshot, cancel);
            let mut state = shared.lock();
            let enabled = connection.status == Status::Connected
                && state.epoch(&job_name) == epoch
                && state.store.set_enabled(&job_name, true).is_ok();
            Ok(answer(enabled, connection, credential_error))
        });
        started.or(Ok(Started::Done(not_inspected)))
    }

    /// `ai_mcp_delete`: the server, its values, its cached tools, its
    /// credential, its authorization in progress and its status.
    pub fn delete(&self, name: &str) -> Result<Started, String> {
        let shared = &self.shared;
        let mut state = shared.lock();
        if !state.store.contains(name) {
            return Err(NOT_FOUND.into());
        }
        state.drop_flow(shared, name);
        state.store.remove(name)?;
        state.forget(shared, name);
        let failed = shared.creds.remove(name).is_err();
        Ok(Started::Done(json!({
            "credential_error": failed.then_some(DELETE_CREDENTIAL_ERROR)
        })))
    }

    /// `ai_mcp_enable`. Switching off ends an authorization in progress.
    /// Switching on a server whose tools are not cached inspects it first;
    /// it stays off unless that worked or all it lacks is an authorization.
    /// What was known of the connection is forgotten either way.
    pub fn enable(&self, name: &str, enabled: bool) -> Result<Started, String> {
        let shared = &self.shared;
        let mut state = shared.lock();
        let server = state.store.get(name).ok_or(NOT_FOUND)?.clone();
        if !enabled {
            state.drop_flow(shared, name);
            // No conversation goes on with a server that is switched off.
            state.end_links(name);
        }
        state.status.remove(name);
        if !enabled || state.store.inventory(name).is_some() {
            state.store.set_enabled(name, enabled)?;
            let connection = state.connection(shared, name, &server);
            return Ok(Started::Done(
                json!({"enabled": enabled, "connection": connection}),
            ));
        }
        let epoch = state.epoch(name);
        drop(state);
        let name = name.to_owned();
        self.job(&name.clone(), true, move |shared, cancel| {
            let snapshot = snapshot(shared, &name, epoch)?;
            let connection = inspect_stored(shared, &snapshot, cancel);
            if connection.status != Status::Connected
                && connection.auth_status != AuthStatus::Required
            {
                return Err(connection
                    .message
                    .unwrap_or_else(|| tools_not_loaded(&name)));
            }
            let mut state = shared.lock();
            if state.epoch(&name) != epoch {
                return Err(SERVER_CHANGED.into());
            }
            state.store.set_enabled(&name, true)?;
            Ok(json!({"enabled": true, "connection": connection}))
        })
    }

    /// `ai_mcp_connect`: an inspection, or for an OAuth server without
    /// usable tokens the start of an authorization. The answer carries the
    /// address the user has to visit.
    pub fn connect(&self, name: &str) -> Result<Started, String> {
        let name = self.known(name)?;
        self.job(&name.clone(), true, move |shared, cancel| {
            connect(shared, &name, cancel).map(|connection| json!({"connection": connection}))
        })
    }

    /// `ai_mcp_cancel`: ends an authorization in progress. A server that
    /// got connected in the meantime stays connected.
    pub fn cancel(&self, name: &str) -> Result<Started, String> {
        let name = self.known(name)?;
        self.job(&name.clone(), true, move |shared, _| {
            let mut state = shared.lock();
            let server = state.store.get(&name).ok_or(NOT_FOUND)?.clone();
            state.drop_flow(shared, &name);
            Ok(json!({"connection": state.connection(shared, &name, &server)}))
        })
    }

    /// `ai_mcp_refresh`: an inspection.
    pub fn refresh(&self, name: &str) -> Result<Started, String> {
        let name = self.known(name)?;
        self.job(&name.clone(), true, move |shared, cancel| {
            let snapshot = snapshot(shared, &name, None)?;
            Ok(json!({"connection": inspect_stored(shared, &snapshot, cancel)}))
        })
    }

    /// `ai_mcp_tools`: the cached tools of a server, without their input
    /// schemas.
    pub fn tools(&self, name: &str) -> Result<Started, String> {
        let state = self.shared.lock();
        if !state.store.contains(name) {
            return Err(NOT_FOUND.into());
        }
        let inventory = state.store.inventory(name);
        let tools: Vec<Value> = inventory
            .map(|inventory| {
                inventory
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({"name": tool.name, "title": tool.title,
                            "description": tool.description})
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Started::Done(json!({
            "tools": tools,
            "refreshed_at_ms": inventory.map(|inventory| inventory.refreshed_at_ms),
        })))
    }

    /// `ai_mcp_server_get`: the settings of a server with the values of
    /// its environment variables or headers, for the edit form. The client
    /// secret is never handed out.
    pub fn server_get(&self, name: &str) -> Result<Started, String> {
        let state = self.shared.lock();
        let server = state.store.get(name).ok_or(NOT_FOUND)?;
        let values = state.store.values(name);
        let transport = match &server.transport {
            Transport::Stdio { .. } => json!({"kind": "stdio",
                "command_line": server.command_line().unwrap_or_default(), "env": values}),
            Transport::Http { url, auth } => {
                let auth = match auth {
                    Auth::Auto {
                        client_id: Some(id),
                    } => json!({"type": "auto", "client_id": id}),
                    Auth::Auto { client_id: None } => json!({"type": "auto"}),
                    Auth::None => json!({"type": "none"}),
                    Auth::Headers { .. } => json!({"type": "headers", "headers": values}),
                };
                json!({"kind": "streamable-http", "url": url, "auth": auth})
            }
        };
        Ok(Started::Done(json!({
            "server": {"enabled": server.enabled, "transport": transport}
        })))
    }

    fn known(&self, name: &str) -> Result<String, String> {
        if self.shared.lock().store.contains(name) {
            Ok(name.to_owned())
        } else {
            Err(NOT_FOUND.into())
        }
    }

    /// No job starts any more and no session connects; what runs is told
    /// to end, the connections of the sessions with it, and the
    /// authorizations in progress are over.
    pub fn begin_shutdown(&self) {
        self.shared.closing.store(true, Ordering::Release);
        let mut state = self.shared.lock();
        for job in state.jobs.values() {
            job.cancel.store(true, Ordering::Release);
        }
        for link in state.links.values() {
            link.signals.end();
        }
        state.flows.clear();
        state.flow_of.clear();
    }

    /// Waits, for a bounded time, until the servers the jobs and the
    /// sessions started are gone. What is left after that ends with Naru:
    /// the job objects close with the process.
    pub fn shutdown(&self) {
        self.begin_shutdown();
        let ended: Vec<Receiver<()>> = {
            let mut state = self.shared.lock();
            let jobs: Vec<Job> = state.jobs.drain().map(|(_, job)| job).collect();
            let links: Vec<Link> = state.links.drain().map(|(_, link)| link).collect();
            jobs.into_iter()
                .map(|job| job.ended)
                .chain(links.into_iter().map(|link| link.ended))
                .collect()
        };
        let limit = Instant::now() + SHUTDOWN_WAIT;
        for ended in ended {
            loop {
                let left = limit.saturating_duration_since(Instant::now());
                match ended.recv_timeout(left) {
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => return,
                    Ok(()) => {}
                }
            }
        }
    }
}

/// The servers as the tools of a conversation use them
/// (`docs/CEF_R6_MCP_TOOLS.md`, 3.2). Unlike [`Mcp`] it is not bound to the
/// owner thread: a run asks from its own thread, and nothing here waits
/// for the owner or for the work of the settings page.
#[derive(Clone)]
pub struct McpHandle {
    shared: Arc<Shared>,
}

impl McpHandle {
    /// The servers that are switched on and their cached tools, as they
    /// are now. Nothing is connected to; a server whose tools were never
    /// listed is not part of it.
    pub fn catalog(&self) -> Catalog {
        self.shared.catalog()
    }

    /// The connection of one conversation to the server `server`. Nothing
    /// is connected before the first call, and whether there is such a
    /// server is found out then.
    pub fn open_session(&self, server: &str) -> McpSession {
        McpSession::new(self.shared.clone(), server)
    }

    /// Whether `server` emitted `notifications/tools/list_changed` since its
    /// last inspection.
    pub fn has_tools_list_changed(&self, server: &str) -> bool {
        self.shared.has_tools_list_changed(server)
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        self.begin_shutdown();
    }
}

/// The text of a failed connection test: what went wrong, and what a
/// command that did not start wrote.
fn failure_text(failure: &Failure) -> String {
    if failure.kind == FailureKind::StdioStart && !failure.stderr.is_empty() {
        format!("{}\n{}", failure.text, failure.stderr)
    } else {
        failure.text.clone()
    }
}

#[cfg(test)]
mod tests;
