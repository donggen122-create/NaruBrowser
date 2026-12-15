//! The boundary to the browser engine for the `repl` tool
//! (docs/CEF_R3_REPL.md, 2; cef-host/repl/OPS.md).
//!
//! The engine does three things for this runtime: it keeps one hidden REPL
//! context per session, it carries raw CDP messages to that context and to
//! tabs, and it does what CDP cannot do in this application (listing the
//! tabs of the profile, opening a tab in the background, closing one, putting
//! one into the tab group of the agent).
//!
//! Every request carries an id and is answered by exactly one
//! [`EngineEvent::Reply`] with that id, from any thread. No method blocks,
//! and the sink may be called while a method is still running. What a
//! request means, who may make it and how long it may take is decided by the
//! caller ([`super::BrowserHost`]); the engine only carries it out.

use crate::agent_rt::clock::CancelToken;
use serde_json::Value;
use std::sync::Arc;

pub type RequestId = u64;

/// Private staging owned by both the caller and the native print callback.
/// A timeout can release the caller before Chromium finishes writing.
pub struct PdfOutput(std::path::PathBuf);

impl PdfOutput {
    pub(crate) fn create() -> std::io::Result<Arc<Self>> {
        let dir = std::env::temp_dir().join(format!("naru-print-{}", uuid::Uuid::new_v4()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir(&dir)?;
        Ok(Arc::new(Self(dir.join("page.pdf"))))
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for PdfOutput {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Where a CDP message goes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Endpoint {
    /// The hidden REPL context with this key (the session id).
    Context(String),
    /// The tab with this CDP target id.
    Tab(String),
}

/// A request that failed. `code` is the CDP error code, or 0 when the
/// failure is the engine's own (the endpoint is gone, nothing was sent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineError {
    pub code: i64,
    pub message: String,
}

impl EngineError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            code: 0,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// What the engine reports for an endpoint that does not exist (any more).
pub const ERROR_NO_ENDPOINT: &str = "no such tab or context";
/// What the engine reports when the browser takes no work (starting up or
/// shutting down).
pub const ERROR_UNAVAILABLE: &str = "browser is not running";
pub const ERROR_STALE_ATTACHED_TAB: &str = "attached tab changed";
pub const ERROR_ATTACHED_TAB_LOADING: &str = "attached tab is loading";

/// Native metadata or a fixed host snapshot command for one attached tab.
pub enum AttachedTabRead {
    Metadata,
    Snapshot(AttachedTabSnapshotCommand),
}

pub struct AttachedTabSnapshotCommand((&'static str, Value));

impl AttachedTabSnapshotCommand {
    pub(super) fn new(step: &super::snapshot::SnapshotStep) -> Self {
        Self(step.request())
    }

    pub fn into_command(self) -> (&'static str, Value) {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EngineEvent {
    /// The answer to the request with this id.
    Reply {
        id: RequestId,
        result: Result<Value, EngineError>,
    },
    /// A CDP event of a context or of a watched tab. `session` is the CDP
    /// `sessionId` of a child target (a cross-site iframe) the event came
    /// from.
    Cdp {
        endpoint: Endpoint,
        session: Option<String>,
        method: String,
        params: Value,
    },
    /// A native item awaiting authorization on its owning REPL run.
    DownloadRequested {
        target: String,
        run: u64,
        id: u32,
        original: String,
        url: String,
        name: String,
    },
    DownloadFinished {
        target: String,
        run: u64,
        result: Result<
            (
                std::sync::Arc<super::download::DownloadFile>,
                std::path::PathBuf,
            ),
            String,
        >,
    },
    /// A context is gone without having been closed by `close_context`: its
    /// renderer died or the browser closed it.
    ContextGone { context: String },
    /// A watched tab opened a new tab or window.
    Popup { opener: String, tab: Value },
    /// A tab that had a target id closed.
    TabClosed { target_id: String },
    /// The title of a watched tab changed.
    TabTitle { target_id: String, title: String },
    /// A main-frame navigation or a popup of a guarded tab was cancelled
    /// because its address is not allowed for the agent.
    NavigationBlocked { target_id: String, url: String },
}

pub trait EngineSink: Send + Sync {
    /// Called from any thread, in the order the engine saw things. Must not
    /// block.
    fn send(&self, event: EngineEvent);
}

/// How a session uses a tab it tracks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Watch {
    /// CDP events of the tab are passed on, and so are its popups, its
    /// title and its closing.
    pub events: bool,
    /// Main-frame navigations and popups of the tab are checked against the
    /// address policy of the agent.
    pub guard: bool,
    /// The agent is at work in a session that tracks the tab: what the tab
    /// opens now was opened by the agent and must not change what the user
    /// has in front of them.
    pub working: bool,
    /// None for user tabs; zero for an idle owned tab; otherwise its unique active run.
    pub download_run: Option<u64>,
}

/// The answers are JSON:
///
/// | request | answer |
/// | --- | --- |
/// | `create_context` | `{}` once the internal document has loaded |
/// | `send` | the `result` object of the CDP answer |
/// | `list_tabs` | `{"tabs": [{"targetId", "url", "title", "active", "windowId"}]}` |
/// | `open_tab` | `{"tab": {...}}`, the new tab, not active, at `about:blank` |
/// | `group_tab` | `{}` when the tab is in the tab group of the agent |
pub trait BrowserEngine: Send + Sync {
    /// Sets where events go. Called once, before anything else.
    fn attach(&self, sink: Arc<dyn EngineSink>);

    /// Makes the hidden REPL context `context`: its own in-memory profile,
    /// no network, no navigation (docs/CEF_R3_REPL.md, 2.2).
    fn create_context(&self, id: RequestId, context: &str);

    /// Closes a context. Not answered and not reported as `ContextGone`.
    fn close_context(&self, context: &str);

    /// Sends one CDP command. `session` addresses a child target of a tab.
    fn send(
        &self,
        id: RequestId,
        endpoint: &Endpoint,
        session: Option<&str>,
        method: &str,
        params: Value,
    );

    /// Print on the native tab. The callback holds the output until printing ends.
    fn print_pdf(&self, id: RequestId, target: &str, options: Value, output: Arc<PdfOutput>);

    /// The open tabs of the profile. Hidden contexts are not among them.
    fn list_tabs(&self, id: RequestId);

    /// Read one user-attached tab. Validate its committed URL, loading state
    /// and, once bound, its native epoch on the engine thread before dispatch.
    /// Metadata returns `{ "epoch": ..., "title": ... }` from the native tab.
    fn read_attached_tab(
        &self,
        id: RequestId,
        target_id: &str,
        url: &str,
        epoch: Option<u64>,
        read: AttachedTabRead,
        cancel: &CancelToken,
    );

    /// Opens a tab next to `anchor` (or the tab the user is on) without
    /// showing it and without taking the focus.
    fn open_tab(&self, id: RequestId, anchor: Option<&str>);

    /// Closes a tab. Not answered; `TabClosed` follows.
    fn close_tab(&self, target_id: &str);

    /// Sets what is passed on about a tab.
    fn watch_tab(&self, target_id: &str, watch: Watch);

    /// Settle the native callback for this exact tab, item and run.
    fn decide_download(
        &self,
        target: &str,
        run: u64,
        id: u32,
        file: Option<super::download::DownloadFile>,
    );

    /// Puts a tab `open_tab` made into the tab group of the agent.
    fn group_tab(&self, id: RequestId, target_id: &str);
}
