//! What the browser host keeps for one session: the tab table, the frames of
//! each tab and where the hidden REPL context stands
//! (docs/CEF_R3_REPL.md, 5; cef-host/repl/OPS.md, 6).

use crate::agent_rt::permission::PermissionEvaluator;
use crate::agent_rt::session::{TabOwnership, TabRecord, DEFAULT_VIEWPORT};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Instant;

use super::engine::EngineError;
use super::TabScope;

/// The most console messages kept for one tab.
pub const CONSOLE_MAX: usize = 1_000;
/// The most events kept for the next run while no run is going on.
pub const PENDING_EVENTS_MAX: usize = 200;
/// The most file choosers of one tab kept for `chooser.setFiles` in a run.
pub const CHOOSERS_MAX: usize = 16;

pub const CONTEXT_RESTARTED: &str =
    "[system] The REPL context was restarted; variables from earlier calls are gone.";

/// One frame of a tab the REPL has a key for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub frame_id: String,
    /// The CDP session the frame is reached through: `None` for the session
    /// of the page, the `sessionId` of a cross-site iframe otherwise.
    pub cdp_session: Option<String>,
    /// The isolated world with the page helper in it, once it is made.
    pub context: Option<i64>,
    /// The key of the frame the `<iframe>` element is in.
    pub parent: String,
}

/// A file chooser the page opened while it was intercepted
/// (`Page.fileChooserOpened`). Chromium did not show its picker; the model
/// may choose session files for its input once, in the same run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chooser {
    pub run: u64,
    pub frame_id: String,
    /// The CDP session of the frame: `None` for the page itself.
    pub cdp_session: Option<String>,
    /// The `<input type=file>`; none for pickers without an input.
    pub backend_node_id: Option<i64>,
    pub multiple: bool,
    /// The main document the chooser opened in.
    pub loader_id: Option<String>,
}

pub struct TabEntry {
    pub record: TabRecord,
    /// The domains this host needs are enabled on the tab.
    pub prepared: bool,
    /// By key: `""` is the main frame, `f1`... its descendants.
    pub frames: HashMap<String, Frame>,
    /// The key of a frame id.
    pub keys: HashMap<String, String>,
    pub next_frame: u32,
    pub loader_id: Option<String>,
    /// Focus emulation is switched on.
    pub focus_on: bool,
    /// The main document changed since focus emulation was switched on:
    /// input reaches the page only after it is switched off and on again.
    pub focus_stale: bool,
    pub console: VecDeque<Value>,
    /// Cross-site iframes that are attached: frame id -> CDP session id.
    pub children: HashMap<String, String>,
    /// The native file chooser of the tab is intercepted for a
    /// `filechooser` listener of the running REPL call.
    pub chooser: bool,
    /// File choosers opened while intercepted, by id.
    pub choosers: HashMap<u32, Chooser>,
}

impl TabEntry {
    pub fn new(record: TabRecord) -> Self {
        Self {
            record,
            prepared: false,
            frames: HashMap::new(),
            keys: HashMap::new(),
            next_frame: 1,
            loader_id: None,
            focus_on: false,
            focus_stale: false,
            console: VecDeque::new(),
            children: HashMap::new(),
            chooser: false,
            choosers: HashMap::new(),
        }
    }

    /// The tab as the REPL prelude is told about it.
    pub fn to_prelude(&self) -> Value {
        let record = &self.record;
        json!({
            "targetId": record.target_id,
            "url": record.url,
            "title": record.title,
            "ownership": record.ownership.as_str(),
            "source": record.source.as_str(),
            "viewport": {"width": record.viewport.width, "height": record.viewport.height},
        })
    }

    /// The main document was replaced: every frame key and isolated world
    /// of the tab is gone.
    pub fn document_changed(&mut self) {
        self.frames.clear();
        self.keys.clear();
        // A chooser of the old document has no input any more.
        self.choosers.clear();
        // A Frame kept in the REPL must never point at a different document's child.
        if self.focus_on {
            self.focus_stale = true;
        }
    }

    pub fn push_console(&mut self, entry: Value) {
        if self.console.len() == CONSOLE_MAX {
            self.console.pop_front();
        }
        self.console.push_back(entry);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextState {
    /// There is no hidden context.
    None,
    /// The context exists but the prelude is not in it (it was just made,
    /// or its document was replaced).
    Bare,
    Ready,
}

/// What reaches the thread of a run while the model's code runs.
pub enum RunMessage {
    /// The prelude called the host: the payload of `Runtime.bindingCalled`.
    Binding(String),
    DownloadFinished {
        target: String,
        result: Result<
            (
                std::sync::Arc<super::download::DownloadFile>,
                std::path::PathBuf,
            ),
            String,
        >,
    },
    Download {
        target: String,
        run: u64,
        id: u32,
        original: String,
        url: String,
        name: String,
    },
    /// The answer to the evaluation of the model's code.
    Evaluated(Result<Value, EngineError>),
    /// The hidden context is gone or lost its document.
    ContextLost,
    /// A tab of the session opened a new tab at an address the permission
    /// evaluator asks about: the thread of the run asks the user and takes
    /// the tab in when it is allowed.
    PopupAsk { opener: String, tab: Value },
}

pub struct SessionState {
    /// The tab table was read from `session.json`.
    pub loaded: bool,
    /// In the order of `tabs` in the REPL.
    pub tabs: Vec<TabEntry>,
    pub active: Option<String>,
    pub tab_scope: TabScope,
    /// The table differs from what was last stored.
    pub dirty: bool,
    pub context: ContextState,
    /// The next run is told that the variables are gone.
    pub restarted: bool,
    /// Events that arrived while no run was going on, for the next run.
    pub pending_events: Vec<Value>,
    pub running: bool,
    pub runs: u64,
    pub download_run: u64,
    /// The id of the last file chooser handed to the prelude.
    pub next_chooser: u32,
    pub run_tx: Option<Sender<RunMessage>>,
    pub last_run_end: Option<Instant>,
    /// The permission evaluator of the last run, for popups that arrive
    /// shortly after it.
    pub evaluator: Option<Arc<PermissionEvaluator>>,
    /// The last navigation the guard cancelled, per tab.
    pub blocked: HashMap<String, (String, Instant)>,
}

impl SessionState {
    pub fn new() -> Self {
        Self {
            loaded: false,
            tabs: Vec::new(),
            active: None,
            tab_scope: TabScope::default(),
            dirty: false,
            context: ContextState::None,
            restarted: false,
            pending_events: Vec::new(),
            running: false,
            runs: 0,
            download_run: 0,
            next_chooser: 0,
            run_tx: None,
            last_run_end: None,
            evaluator: None,
            blocked: HashMap::new(),
        }
    }

    pub fn tab(&self, target_id: &str) -> Option<&TabEntry> {
        self.tabs
            .iter()
            .find(|tab| tab.record.target_id == target_id)
    }

    pub fn tab_mut(&mut self, target_id: &str) -> Option<&mut TabEntry> {
        self.tabs
            .iter_mut()
            .find(|tab| tab.record.target_id == target_id)
    }

    pub fn tracks(&self, target_id: &str) -> bool {
        self.tab(target_id).is_some()
    }

    pub fn allows_tab(&self, target_id: &str) -> bool {
        self.tab_scope.allows(
            target_id,
            self.tab(target_id)
                .is_some_and(|tab| tab.record.ownership == TabOwnership::Owned),
        )
    }

    pub fn visible_tab(&self, target_id: &str) -> bool {
        self.tab(target_id).is_some_and(|tab| {
            self.tab_scope
                .allows(target_id, tab.record.ownership == TabOwnership::Owned)
        })
    }

    /// Takes a tab out of the table. The active tab becomes the last one
    /// that is left.
    pub fn remove_tab(&mut self, target_id: &str) -> Option<TabEntry> {
        let index = self
            .tabs
            .iter()
            .position(|tab| tab.record.target_id == target_id)?;
        let removed = self.tabs.remove(index);
        self.blocked.remove(target_id);
        if self.active.as_deref() == Some(target_id) {
            self.active = self.tabs.iter().rev().find_map(|tab| {
                let record = &tab.record;
                self.tab_scope
                    .allows(&record.target_id, record.ownership == TabOwnership::Owned)
                    .then(|| record.target_id.clone())
            });
        }
        self.dirty = true;
        Some(removed)
    }

    pub fn records(&self) -> Vec<TabRecord> {
        self.tabs.iter().map(|tab| tab.record.clone()).collect()
    }

    pub fn queue_event(&mut self, event: Value) {
        if self.pending_events.len() == PENDING_EVENTS_MAX {
            self.pending_events.remove(0);
        }
        self.pending_events.push(event);
    }
}

/// A tab record for a tab that was just opened or attached.
pub fn new_record(
    tab: &Value,
    ownership: crate::agent_rt::session::TabOwnership,
    source: crate::agent_rt::session::TabSource,
) -> Option<TabRecord> {
    let text = |name: &str| tab.get(name).and_then(Value::as_str).unwrap_or_default();
    let target_id = text("targetId");
    if target_id.is_empty() {
        return None;
    }
    Some(TabRecord {
        target_id: target_id.to_owned(),
        url: text("url").to_owned(),
        title: text("title").to_owned(),
        ownership,
        source,
        viewport: DEFAULT_VIEWPORT,
        icon_url: None,
        last_snapshot: None,
    })
}
