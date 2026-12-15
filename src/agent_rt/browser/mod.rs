//! The host side of the `repl` browser tool (docs/CEF_R3_REPL.md;
//! cef-host/repl/OPS.md).
//!
//! Three layers work together. The model's JavaScript runs in a hidden
//! browser context of its own, next to the REPL prelude
//! (`cef-host/repl/prelude.js`). The prelude turns `page`, `tabs` and the
//! locators into requests to this host. The host decides whether a request
//! is allowed, carries it out over CDP on the tab it names (with the page
//! helper, `cef-host/repl/page-helper.js`, in an isolated world of every
//! frame) and answers. **The security boundary is here**: the prelude shares
//! a context with the model's code, so whatever it sends is treated as sent
//! by the model.
//!
//! Threads. A run of the tool blocks the thread of the agent run that
//! called it; operations of the prelude are handled on that thread, one
//! after the other. Events of the engine arrive on the engine's thread and
//! are handled there without waiting for anything: a dialog is accepted, a
//! closed tab leaves the table, and what the model should hear about is
//! handed to the prelude at once or kept for the next run. The state of a
//! session has one lock, never held while an answer of the engine is waited
//! for.

pub mod download;
pub mod engine;
pub mod ops;
pub mod output;
pub mod queries;
pub mod scaler;

mod claude_browser;
#[cfg(windows)]
mod cli_repl;
pub(crate) mod snapshot;
pub mod tab_registry;
mod events;
mod handlers;
mod run;
mod session_files;
pub(crate) use session_files::{
    hold_chain as hold_session_directories, open_for_read as open_session_file,
    Held as HeldSessionDirectories,
};
#[cfg(windows)]
pub(crate) use session_files::open_for_shared_read as open_shared_session_file;
mod session_ops;
mod state;
mod tool;
mod upload;

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;

pub use claude_browser::{ClaudeBrowserScope, ClaudeReadScope, PreApprovalPlan, PreparedExecution};
pub use run::{ReplEnv, MODULES_UNAVAILABLE};
pub use scaler::CanvasScaler;
pub use tool::ReplTool;

use crate::agent_rt::clock::CancelToken;
use crate::agent_rt::session::{TabOwnership, TabRecord, TabSource};
use engine::{BrowserEngine, Endpoint, EngineError, EngineEvent, EngineSink, RequestId, Watch};
use serde_json::{json, Value};
use state::{new_record, RunMessage, SessionState, TabEntry};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, Weak};
use std::time::{Duration, Instant};

/// The times of Naru runtime specification, 3.8 that the host keeps
/// (cef-host/repl/OPS.md, 7). A test makes them short.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrowserOptions {
    /// One run of the tool.
    pub run_timeout: Duration,
    /// How long the answer of a stopped evaluation is waited for.
    pub terminate_wait: Duration,
    /// One CDP command.
    pub command_timeout: Duration,
    /// Making the hidden context.
    pub context_timeout: Duration,
    /// After a run, a popup of a session tab is still attached this long.
    pub popup_grace: Duration,
    /// Putting the page helper into a frame again after its document
    /// changed: how often and how far apart.
    pub inject_retries: u32,
    pub inject_retry_delay: Duration,
    /// How long the tab group of the agent is waited for.
    pub group_timeout: Duration,
}

impl Default for BrowserOptions {
    fn default() -> Self {
        Self {
            run_timeout: Duration::from_secs(120),
            terminate_wait: Duration::from_secs(2),
            command_timeout: Duration::from_secs(30),
            context_timeout: Duration::from_secs(15),
            popup_grace: Duration::from_secs(2),
            inject_retries: 10,
            inject_retry_delay: Duration::from_millis(200),
            group_timeout: Duration::from_secs(3),
        }
    }
}

/// The tab table of a session as `session.json` keeps it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredTabs {
    pub tabs: Vec<TabRecord>,
    pub active: Option<String>,
}

/// Which existing browser tabs this input lets the REPL borrow.
/// Tabs opened by this session are always available to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TabScope {
    #[default]
    Unrestricted,
    Attached(std::collections::HashSet<String>),
}

impl TabScope {
    pub fn allows(&self, target_id: &str, owned: bool) -> bool {
        owned
            || match self {
                Self::Unrestricted => true,
                Self::Attached(targets) => targets.contains(target_id),
            }
    }

    fn revokes(&self, previous: &Self) -> bool {
        match (self, previous) {
            (Self::Attached(_), Self::Unrestricted) => true,
            (Self::Attached(next), Self::Attached(previous)) => !previous.is_subset(next),
            _ => false,
        }
    }
}

/// A tab a message of the user names: the tab the side panel is beside, or
/// one the user pointed at (docs/CEF_R5_CONTEXT.md, 4.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageTab {
    pub target_id: String,
    pub url: String,
    pub title: String,
}

impl MessageTab {
    /// The row of the tab table for it: a tab of the user, never closed by
    /// the agent, only let go.
    fn record(&self) -> Option<TabRecord> {
        new_record(
            &json!({"targetId": self.target_id, "url": self.url, "title": self.title}),
            TabOwnership::Borrowed,
            TabSource::Attachment,
        )
    }
}

impl StoredTabs {
    /// Takes the tabs of a message into the table: one that is not in it
    /// joins it, and while the session has no active tab the tab becomes
    /// that one, which is why the first tab of the first message is `page`.
    /// A tab that is in the table stays as it is. Returns the target ids
    /// that were added.
    pub fn attach(&mut self, tabs: &[MessageTab]) -> Vec<String> {
        let mut added = Vec::new();
        for tab in tabs {
            let known = self
                .tabs
                .iter()
                .any(|record| record.target_id == tab.target_id);
            if !known {
                let Some(record) = tab.record() else {
                    continue;
                };
                self.tabs.push(record);
                added.push(tab.target_id.clone());
            }
            if self.active.is_none() {
                self.active = Some(tab.target_id.clone());
            }
        }
        added
    }
}

/// Where the tab table of a session is kept between runs.
pub trait TabStore: Send + Sync {
    fn load(&self) -> StoredTabs;
    fn save(&self, tabs: &StoredTabs) -> Result<(), String>;

    fn scope(&self) -> TabScope {
        TabScope::Unrestricted
    }
}

/// How the browser host reaches the agent run of a session.
pub trait SessionNotifier: Send + Sync {
    /// Tells the running session which active tab closed.
    fn active_tab_closed(&self, session_id: &str, tab: &TabRecord);
}

/// The kind of the system message about a closed tab.
pub const TAB_LIFECYCLE: &str = "tab_lifecycle";

/// An operation that failed, as the prelude is told: `name` is what it
/// tells errors apart by (cef-host/repl/OPS.md, 2.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpError {
    pub name: &'static str,
    pub message: String,
}

pub const PERMISSION_DENIED: &str = "PermissionDeniedError";
pub const TIMEOUT: &str = "TimeoutError";
pub const TAB_CLOSED: &str = "TabClosedError";
pub const ABORTED: &str = "AbortError";

impl OpError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            name: "Error",
            message: message.into(),
        }
    }

    pub fn named(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            message: message.into(),
        }
    }

    pub fn timeout(method: &str) -> Self {
        Self::named(TIMEOUT, format!("CDP command timeout: {method}"))
    }

    pub fn aborted() -> Self {
        Self::named(ABORTED, "The run was stopped.")
    }

    pub fn not_tracked(target_id: &str) -> Self {
        Self::new(format!("Tab {target_id} is not tracked in this session."))
    }
}

impl From<EngineError> for OpError {
    fn from(error: EngineError) -> Self {
        let closed = error.code == 0
            && (error.message == engine::ERROR_NO_ENDPOINT || error.message.contains("closed"));
        Self {
            name: if closed { TAB_CLOSED } else { "Error" },
            message: error.message,
        }
    }
}

pub const NO_BROWSER: &str = "The browser is not available to this session yet.";

enum Waiter {
    Slot(SyncSender<Result<Value, EngineError>>),
    /// The evaluation of the model's code of the run of this session.
    Run(String),
}

/// A request that was sent and is not answered yet.
pub(crate) struct Sent {
    id: RequestId,
    method: String,
    answer: Receiver<Result<Value, EngineError>>,
}

pub(crate) struct BrowserSession {
    pub id: String,
    state: Mutex<SessionState>,
    /// One run at a time.
    running: Mutex<()>,
}

impl BrowserSession {
    pub(crate) fn lock(&self) -> MutexGuard<'_, SessionState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// The browser side of every session of one runtime.
pub struct BrowserHost {
    options: BrowserOptions,
    engine: RwLock<Option<Arc<dyn BrowserEngine>>>,
    notifier: RwLock<Option<Arc<dyn SessionNotifier>>>,
    next_id: AtomicU64,
    waiters: Mutex<HashMap<RequestId, Waiter>>,
    sessions: Mutex<HashMap<String, Arc<BrowserSession>>>,
    #[cfg(windows)]
    cli_repls: Mutex<HashMap<String, Arc<cli_repl::CliReplSlot>>>,
    /// Held while an image is made smaller: one at a time (`scaler`).
    scaling: Mutex<()>,
}

struct HostSink(Weak<BrowserHost>);

impl EngineSink for HostSink {
    fn send(&self, event: EngineEvent) {
        if let Some(host) = self.0.upgrade() {
            host.on_event(event);
        }
    }
}

impl BrowserHost {
    pub fn new(options: BrowserOptions) -> Arc<Self> {
        Arc::new(Self {
            options,
            engine: RwLock::new(None),
            notifier: RwLock::new(None),
            next_id: AtomicU64::new(0),
            waiters: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            #[cfg(windows)]
            cli_repls: cli_repl::new_cli_repl_map(),
            scaling: Mutex::new(()),
        })
    }

    pub fn options(&self) -> &BrowserOptions {
        &self.options
    }

    /// Gives the host its engine. Until then the tool answers that the
    /// browser is not available.
    pub fn attach_engine(self: &Arc<Self>, engine: Arc<dyn BrowserEngine>) {
        engine.attach(Arc::new(HostSink(Arc::downgrade(self))));
        *self.engine.write().unwrap_or_else(|e| e.into_inner()) = Some(engine);
    }

    pub fn set_notifier(&self, notifier: Arc<dyn SessionNotifier>) {
        *self.notifier.write().unwrap_or_else(|e| e.into_inner()) = Some(notifier);
    }

    pub(crate) fn engine(&self) -> Result<Arc<dyn BrowserEngine>, OpError> {
        self.engine
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| OpError::new(NO_BROWSER))
    }

    fn notifier(&self) -> Option<Arc<dyn SessionNotifier>> {
        self.notifier
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn sessions(&self) -> MutexGuard<'_, HashMap<String, Arc<BrowserSession>>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn waiters(&self) -> MutexGuard<'_, HashMap<RequestId, Waiter>> {
        self.waiters.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn session(&self, id: &str) -> Arc<BrowserSession> {
        Arc::clone(self.sessions().entry(id.to_owned()).or_insert_with(|| {
            Arc::new(BrowserSession {
                id: id.to_owned(),
                state: Mutex::new(SessionState::new()),
                running: Mutex::new(()),
            })
        }))
    }

    fn known_session(&self, id: &str) -> Option<Arc<BrowserSession>> {
        self.sessions().get(id).cloned()
    }

    fn all_sessions(&self) -> Vec<Arc<BrowserSession>> {
        self.sessions().values().cloned().collect()
    }

    fn new_id(&self) -> RequestId {
        self.next_id.fetch_add(1, Ordering::AcqRel) + 1
    }

    // ------------------------------------------------------------ requests

    fn register(&self, method: &str) -> (RequestId, Sent) {
        let id = self.new_id();
        let (sender, answer) = sync_channel(1);
        self.waiters().insert(id, Waiter::Slot(sender));
        (
            id,
            Sent {
                id,
                method: method.to_owned(),
                answer,
            },
        )
    }

    /// Sends a CDP command; the answer is taken with [`Self::wait`].
    pub(crate) fn start(
        &self,
        engine: &dyn BrowserEngine,
        endpoint: &Endpoint,
        cdp_session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Sent {
        let (id, sent) = self.register(method);
        engine.send(id, endpoint, cdp_session, method, params);
        sent
    }

    /// Sends a CDP command nobody waits for.
    pub(crate) fn post(
        &self,
        engine: &dyn BrowserEngine,
        endpoint: &Endpoint,
        cdp_session: Option<&str>,
        method: &str,
        params: Value,
    ) {
        engine.send(self.new_id(), endpoint, cdp_session, method, params);
    }

    /// Sends the evaluation of the model's code: its answer goes to the
    /// thread of the run as a [`RunMessage`].
    pub(crate) fn start_evaluation(
        &self,
        engine: &dyn BrowserEngine,
        session_id: &str,
        params: Value,
    ) -> RequestId {
        let id = self.new_id();
        self.waiters()
            .insert(id, Waiter::Run(session_id.to_owned()));
        engine.send(
            id,
            &Endpoint::Context(session_id.to_owned()),
            None,
            "Runtime.evaluate",
            params,
        );
        id
    }

    pub(crate) fn forget(&self, id: RequestId) {
        self.waiters().remove(&id);
    }

    /// Waits for the answer of a request, at most `timeout` and no longer
    /// than `cancel` allows.
    pub(crate) fn wait(
        &self,
        sent: Sent,
        timeout: Duration,
        cancel: Option<&CancelToken>,
    ) -> Result<Value, OpError> {
        self.wait_while(sent, timeout, cancel, &|| true)
    }

    fn wait_while(
        &self,
        sent: Sent,
        timeout: Duration,
        cancel: Option<&CancelToken>,
        live: &dyn Fn() -> bool,
    ) -> Result<Value, OpError> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            // Short slices, so a stop of the run is noticed.
            let slice = left.min(Duration::from_millis(50));
            match sent.answer.recv_timeout(slice) {
                Ok(result) => return result.map_err(OpError::from),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(OpError::new(engine::ERROR_UNAVAILABLE));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if cancel.is_some_and(CancelToken::is_cancelled) || !live() {
                self.forget(sent.id);
                return Err(OpError::aborted());
            }
            if left.is_zero() {
                self.forget(sent.id);
                return Err(OpError::timeout(&sent.method));
            }
        }
    }

    /// A request to the engine itself (`list_tabs`, `open_tab`, ...).
    pub(crate) fn ask(
        &self,
        what: &str,
        timeout: Duration,
        cancel: Option<&CancelToken>,
        send: impl FnOnce(RequestId),
    ) -> Result<Value, OpError> {
        let (id, sent) = self.register(what);
        send(id);
        self.wait(sent, timeout, cancel)
    }

    // ------------------------------------------------------------ events

    fn on_event(&self, event: EngineEvent) {
        match event {
            EngineEvent::Reply { id, result } => {
                let waiter = self.waiters().remove(&id);
                match waiter {
                    Some(Waiter::Slot(sender)) => {
                        let _ = sender.try_send(result);
                    }
                    Some(Waiter::Run(session_id)) => {
                        if let Some(session) = self.known_session(&session_id) {
                            let state = session.lock();
                            if let Some(sender) = &state.run_tx {
                                let _ = sender.send(RunMessage::Evaluated(result));
                            }
                        }
                    }
                    None => {}
                }
            }
            EngineEvent::Cdp {
                endpoint: Endpoint::Context(context),
                method,
                params,
                ..
            } => self.on_context_event(&context, &method, &params),
            EngineEvent::Cdp {
                endpoint: Endpoint::Tab(target_id),
                session,
                method,
                params,
            } => {
                for tracked in self.tracking(&target_id) {
                    events::tab_event(
                        self,
                        &tracked,
                        &target_id,
                        session.as_deref(),
                        &method,
                        &params,
                    );
                }
            }
            EngineEvent::ContextGone { context } => {
                #[cfg(windows)]
                self.mark_cli_repl_context_gone(&context);
                if let Some(session) = self.known_session(&context) {
                    let mut state = session.lock();
                    if state.context != state::ContextState::None {
                        state.context = state::ContextState::None;
                        state.restarted = true;
                    }
                    if let Some(sender) = &state.run_tx {
                        let _ = sender.send(RunMessage::ContextLost);
                    }
                }
            }
            EngineEvent::DownloadRequested {
                target,
                run,
                id,
                original,
                url,
                name,
            } => {
                for session in self.tracking(&target) {
                    let state = session.lock();
                    if state.running && state.download_run == run {
                        if let Some(tx) = &state.run_tx {
                            if tx
                                .send(RunMessage::Download {
                                    target: target.clone(),
                                    run,
                                    id,
                                    original,
                                    url,
                                    name,
                                })
                                .is_ok()
                            {
                                return;
                            }
                        }
                        break;
                    }
                }
                if let Ok(engine) = self.engine() {
                    engine.decide_download(&target, run, id, None);
                }
            }
            EngineEvent::DownloadFinished {
                target,
                run,
                result,
            } => {
                for session in self.tracking(&target) {
                    let state = session.lock();
                    if state.running && state.download_run == run {
                        if let Some(tx) = &state.run_tx {
                            let _ = tx.send(RunMessage::DownloadFinished { target, result });
                        }
                        break;
                    }
                }
            }
            EngineEvent::Popup { opener, tab } => {
                for tracked in self.tracking(&opener) {
                    events::popup(self, &tracked, &opener, &tab);
                }
            }
            EngineEvent::TabClosed { target_id } => {
                for tracked in self.tracking(&target_id) {
                    events::tab_closed(self, &tracked, &target_id);
                }
            }
            EngineEvent::TabTitle { target_id, title } => {
                for tracked in self.tracking(&target_id) {
                    events::tab_title(self, &tracked, &target_id, &title);
                }
            }
            EngineEvent::NavigationBlocked { target_id, url } => {
                for tracked in self.tracking(&target_id) {
                    events::navigation_blocked(self, &tracked, &target_id, &url);
                }
            }
        }
    }

    /// The sessions whose tab table has this tab.
    fn tracking(&self, target_id: &str) -> Vec<Arc<BrowserSession>> {
        self.all_sessions()
            .into_iter()
            .filter(|session| session.lock().tracks(target_id))
            .collect()
    }

    fn on_context_event(&self, context: &str, method: &str, params: &Value) {
        let Some(session) = self.known_session(context) else {
            return;
        };
        let mut state = session.lock();
        match method {
            "Runtime.bindingCalled" => {
                if params["name"] != "__naru" {
                    return;
                }
                // A call outside of a run is not taken.
                if let (Some(sender), Some(payload)) = (&state.run_tx, params["payload"].as_str()) {
                    let _ = sender.send(RunMessage::Binding(payload.to_owned()));
                }
            }
            // The document of the context was replaced: the prelude and
            // every variable are gone.
            "Runtime.executionContextsCleared" if state.context == state::ContextState::Ready => {
                state.context = state::ContextState::Bare;
                state.restarted = true;
                if let Some(sender) = &state.run_tx {
                    let _ = sender.send(RunMessage::ContextLost);
                }
            }
            _ => {}
        }
    }

    /// Hands an event to the prelude of a session: at once while a run is
    /// going on, with the next run otherwise.
    pub(crate) fn deliver(&self, session_id: &str, state: &mut SessionState, event: Value) {
        if state.running {
            if let Ok(engine) = self.engine() {
                self.post(
                    engine.as_ref(),
                    &Endpoint::Context(session_id.to_owned()),
                    None,
                    "Runtime.evaluate",
                    json!({"expression": prelude_call("__naruEvent", &event.to_string())}),
                );
                return;
            }
        }
        state.queue_event(event);
    }

    /// Sets what the engine passes on about a tab from what every session
    /// that tracks it needs.
    pub(crate) fn refresh_watch(&self, target_id: &str) {
        let Ok(engine) = self.engine() else {
            return;
        };
        let mut watch = Watch::default();
        for session in self.all_sessions() {
            let state = session.lock();
            if let Some(tab) = state.tab(target_id) {
                watch.events = true;
                // A tab of the agent is always guarded; a tab of the user
                // only while the agent works with it.
                let working = state.running && state.allows_tab(target_id);
                watch.guard |= tab.record.ownership == TabOwnership::Owned || working;
                watch.working |= working;
                if tab.record.ownership == crate::agent_rt::session::TabOwnership::Owned {
                    watch.download_run = Some(if state.running { state.download_run } else { 0 });
                }
            }
        }
        engine.watch_tab(target_id, watch);
    }

    // ------------------------------------------------------------ message tabs

    pub(crate) fn sync_tab_scope(&self, session_id: &str, scope: TabScope) {
        if let Some(session) = self.known_session(session_id) {
            self.set_tab_scope(&session, scope);
        }
    }

    fn set_tab_scope(&self, session: &BrowserSession, scope: TabScope) {
        let mut state = session.lock();
        let revoked = scope.revokes(&state.tab_scope);
        state.tab_scope = scope;
        if !revoked {
            return;
        }
        state.pending_events.clear();
        // Previous JavaScript variables can hold Page objects and copies of
        // their metadata. Replace that context when a tab is no longer allowed.
        if state.context != state::ContextState::None {
            state.context = state::ContextState::None;
            state.restarted = true;
            if let Ok(engine) = self.engine() {
                engine.close_context(&session.id);
            }
        }
    }

    /// Closes any live hidden REPL context owned by `session_id` even when its
    /// attached tab set did not shrink (for example, dropping a 0-tab pure REPL scope).
    pub fn close_session_repl(&self, session_id: &str) {
        let Some(session) = self.known_session(session_id) else {
            return;
        };
        let mut state = session.lock();
        state.pending_events.clear();
        if state.context != state::ContextState::None {
            state.context = state::ContextState::None;
            state.restarted = true;
            if let Ok(engine) = self.engine() {
                engine.close_context(&session.id);
            }
        }
    }

    /// Takes the tabs of a message of the user into the tab table of a
    /// session (docs/CEF_R5_CONTEXT.md, 4.3) and returns the table as
    /// `session.json` is to keep it. `stored` is what `session.json` has
    /// now. Once a run of the `repl` tool has read the table, the one in
    /// memory is the table: the tabs are added there, so the next run finds
    /// them. Nothing is asked of the engine and nothing waits.
    pub fn attach_message_tabs(
        &self,
        session_id: &str,
        mut stored: StoredTabs,
        tabs: &[MessageTab],
    ) -> StoredTabs {
        let session = self.session(session_id);
        let (table, added) = {
            let mut state = session.lock();
            if !state.loaded {
                // The first run reads `session.json` and drops what is not
                // open any more.
                stored.attach(tabs);
                return stored;
            }
            let mut added = Vec::new();
            for tab in tabs {
                if !state.tracks(&tab.target_id) {
                    let Some(record) = tab.record() else {
                        continue;
                    };
                    state.tabs.push(TabEntry::new(record));
                    state.dirty = true;
                    added.push(tab.target_id.clone());
                }
                if state.active.is_none() {
                    state.active = Some(tab.target_id.clone());
                    state.dirty = true;
                }
            }
            let table = StoredTabs {
                tabs: state.records(),
                active: state.active.clone(),
            };
            (table, added)
        };
        // What the tab reports from now on is followed.
        for target_id in &added {
            self.refresh_watch(target_id);
        }
        table
    }

    // ------------------------------------------------------------ closing

    /// Closes every agent-owned (`TabOwnership::Owned`) tab of `session_id`
    /// (both live tabs tracked in `BrowserSession` and any extra target ids
    /// stored on the session record), leaving user-attached (`Borrowed`) tabs
    /// untouched. Returns the number of tabs requested to close.
    pub fn cleanup_owned_tabs(&self, session_id: &str, extra_owned_targets: Vec<String>) -> usize {
        let mut targets: Vec<(String, bool)> = Vec::new();
        if let Some(session) = self.known_session(session_id) {
            let mut state = session.lock();
            let prev_len = state.tabs.len();
            let mut kept = Vec::with_capacity(prev_len);
            for tab in std::mem::take(&mut state.tabs) {
                if tab.record.ownership == crate::agent_rt::session::TabOwnership::Owned {
                    if !tab.record.target_id.is_empty()
                        && !targets.iter().any(|(id, _)| id == &tab.record.target_id)
                    {
                        targets.push((tab.record.target_id.clone(), tab.focus_on));
                    }
                } else {
                    kept.push(tab);
                }
            }
            state.tabs = kept;
            if state.tabs.len() != prev_len {
                if state
                    .active
                    .as_ref()
                    .is_some_and(|id| !state.tabs.iter().any(|t| &t.record.target_id == id))
                {
                    state.active = state.tabs.first().map(|t| t.record.target_id.clone());
                }
                state.dirty = true;
            }
        }
        for target_id in extra_owned_targets {
            if !target_id.is_empty() && !targets.iter().any(|(id, _)| id == &target_id) {
                targets.push((target_id, false));
            }
        }
        if targets.is_empty() {
            return 0;
        }
        let Ok(engine) = self.engine() else {
            return 0;
        };
        let count = targets.len();
        for (target_id, focus_on) in targets {
            if focus_on {
                self.post(
                    engine.as_ref(),
                    &Endpoint::Tab(target_id.clone()),
                    None,
                    "Emulation.setFocusEmulationEnabled",
                    json!({"enabled": false}),
                );
            }
            self.refresh_watch(&target_id);
            engine.close_tab(&target_id);
        }
        count
    }

    /// Closes the hidden context of a session and forgets the session. With
    /// `discard` the tabs the agent opened are closed as well, except one
    /// the user is looking at; borrowed tabs are only let go.
    pub fn close_session(self: &Arc<Self>, session_id: &str, discard: bool) {
        let Some(session) = self.sessions().remove(session_id) else {
            return;
        };
        let Ok(engine) = self.engine() else {
            return;
        };
        let (had_context, tabs) = {
            let mut state = session.lock();
            let had = state.context != state::ContextState::None;
            state.context = state::ContextState::None;
            (had, std::mem::take(&mut state.tabs))
        };
        if had_context {
            engine.close_context(session_id);
        }
        let targets: Vec<(String, bool, bool)> = tabs
            .iter()
            .map(|tab| {
                (
                    tab.record.target_id.clone(),
                    tab.record.ownership == crate::agent_rt::session::TabOwnership::Owned,
                    tab.focus_on,
                )
            })
            .collect();
        drop(tabs);
        if targets.is_empty() {
            return;
        }
        // Asking which tab the user looks at waits for the engine: not on
        // the thread that closes the session.
        let host = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("naru-agent-tabs".into())
            .spawn(move || {
                let Ok(engine) = host.engine() else {
                    return;
                };
                let visible: Vec<String> = if discard {
                    host.ask("list_tabs", Duration::from_secs(5), None, |id| {
                        engine.list_tabs(id)
                    })
                    .ok()
                    .and_then(|value| value.get("tabs").and_then(Value::as_array).cloned())
                    .unwrap_or_default()
                    .iter()
                    .filter(|tab| tab["active"] == true)
                    .filter_map(|tab| tab["targetId"].as_str().map(str::to_owned))
                    .collect()
                } else {
                    Vec::new()
                };
                for (target_id, owned, focus_on) in targets {
                    if focus_on {
                        host.post(
                            engine.as_ref(),
                            &Endpoint::Tab(target_id.clone()),
                            None,
                            "Emulation.setFocusEmulationEnabled",
                            json!({"enabled": false}),
                        );
                    }
                    host.refresh_watch(&target_id);
                    if discard && owned && !visible.contains(&target_id) {
                        engine.close_tab(&target_id);
                    }
                }
            });
        drop(spawned);
    }

    /// Closes every hidden context. The tabs stay as they are.
    pub fn shutdown(&self) {
        let sessions: Vec<Arc<BrowserSession>> = self
            .sessions()
            .drain()
            .map(|(_, session)| session)
            .collect();
        let engine = self.engine().ok();
        for session in sessions {
            let mut state = session.lock();
            if state.context != state::ContextState::None {
                state.context = state::ContextState::None;
                if let Some(engine) = &engine {
                    engine.close_context(&session.id);
                }
            }
            if let Some(sender) = &state.run_tx {
                let _ = sender.send(RunMessage::ContextLost);
            }
        }
    }
}

/// `globalThis.<function>(<text as a JavaScript string literal>)`.
pub(crate) fn prelude_call(function: &str, text: &str) -> String {
    format!("globalThis.{function}({})", js_string(text))
}

/// A JavaScript string literal with this text. A JSON string is one, but
/// for the two line separators JSON leaves as they are.
pub(crate) fn js_string(text: &str) -> String {
    Value::String(text.to_owned())
        .to_string()
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}
