//! The tool registry and what every tool call goes through
//! (docs/CEF_R2_AGENT_RUNTIME.md, 3.4 and 4).

pub mod diff;
pub mod guard;
pub mod list_dir;
pub mod mcp;
pub mod mcp_proxy;
#[cfg(windows)]
pub mod os_computer_use;
pub mod os_window;
pub mod pty_session;
pub mod run_command;
pub mod schema;

mod ask_user;
mod confirm;
mod edit_file;
mod get_time;
mod history;
mod notification;
mod notify_parent;
mod read_file;
pub(crate) mod routine_update;
pub(crate) mod subagent;
mod webfetch;
mod write_file;
mod write_todos;

use super::browser::TabStore;
use super::clock::{short_id, CancelToken, Clock, IdSource};
use super::gate::UserGate;
use super::permission::{FileOp, KnownFolders};
use super::provider::ToolSpec;
use super::session::{PermissionMode, TodoItem, TMP_DIR};
use super::transcript::ContentPart;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::sync::Arc;

pub use ask_user::{ANSWERS_HEADING, ASK_USER_QUESTION};
pub use os_window::{OsWindowTool, OS_WINDOW};
pub use pty_session::{PtySessionTool, PTY_SESSION};
pub use run_command::{RunProjectCommand, RUN_PROJECT_COMMAND};

/// Rebuild a user interaction result from the question on screen at shutdown.
/// This never opens a confirmation artifact or performs the proposed action.
pub(super) fn saved_interaction(
    call: &super::transcript::ToolCall,
    suspension: &super::session::Suspension,
) -> Option<ToolOutput> {
    use super::session::SuspensionKind;
    let response = super::gate::check_response(suspension, suspension.response.as_ref()?).ok()?;
    match (suspension.kind, call.name.as_str()) {
        (SuspensionKind::AskUserQuestion, ASK_USER_QUESTION) => {
            let questions = ask_user::questions(&call.arguments).ok()?;
            if suspension.request["questions"] != serde_json::json!(questions) {
                return None;
            }
            let answers = response["answers"].as_array()?;
            Some(ToolOutput::text(ask_user::answers_text(answers)).with_details(response))
        }
        (SuspensionKind::ActionConfirmation, REQUEST_ACTION_CONFIRMATION) => {
            let title = call.arguments["title"].as_str()?.trim();
            let message = call.arguments["message"].as_str()?.trim();
            if title.is_empty()
                || message.is_empty()
                || suspension.request["title"] != title
                || suspension.request["message"] != message
                || (response["verdict"] == "confirm"
                    && suspension.request["artifact"] != call.arguments["artifact"])
            {
                return None;
            }
            Some(
                ToolOutput::text(confirm::answer_text(title, &response))
                    .with_details(serde_json::json!({"verdict":response["verdict"]})),
            )
        }
        _ => None,
    }
}
pub use confirm::{
    CONFIRMED, INSTRUCTIONS_INSTEAD, MUST_BE_CALLED_ALONE, NOT_CONFIRMED,
    REQUEST_ACTION_CONFIRMATION,
};
pub use edit_file::{EditFile, MAX_EDIT_BYTES};
pub use history::{
    clean_text, clean_title, host_matches, HistoryError, HistoryHit, HistoryHost, HistoryQuery,
    HistorySearch, HISTORY_TIMEOUT, MAX_LIMIT as HISTORY_MAX_LIMIT,
    MAX_QUERIES as HISTORY_MAX_QUERIES,
};
pub use list_dir::{ListDir, LIST_DIR, MAX_DIR_ENTRIES};
pub use mcp_proxy::{
    canonical_args_sha256, ExternalMcpProxy, ProxiedMcpTool, ProxyCallError, ToolUseReceipt,
    APPROVAL_LEASE_TTL, CLAUDE_MCP_ALLOWED_PREFIX, CLAUDE_MCP_SERVER_NAME, EXT_MCP_PREFIX,
    MAX_BRIDGE_NAME_CHARS, MAX_CLAUDE_EXT_TOOLS, MAX_TOOL_ARGS_BYTES, UNTRUSTED_MCP_RESULT_HEADER,
};
pub use notification::{Notice, NoticeHost, NoticeOutcome, NOTIFICATION};
pub use notify_parent::{RoutineNotifyHost, NOTIFY_PARENT, PARENT_NOTIFIED};
pub use read_file::{ReadFile, DEFAULT_MAX_BYTES as READ_MAX_OUTPUT_BYTES, MAX_FILE_SIZE_BYTES};
pub use write_file::{WriteFile, MAX_WRITE_BYTES};

pub const TOOL_NOT_EXECUTED_AT_LENGTH: &str =
    "was not executed: the response hit the output token limit before the call was complete.";
pub const OPERATION_ABORTED: &str = "Operation aborted";
pub const EMPTY_FAILURE: &str = "Tool execution failed without an error message.";

/// How the calls of one assistant message that include this tool are run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionMode {
    /// Together with the other calls of the message.
    Parallel,
    /// One call after the other, for the whole message.
    Sequential,
}

/// What a tool returns.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolOutput {
    pub content: Vec<ContentPart>,
    pub details: Value,
    pub is_error: bool,
    /// When every result of a message says so, the loop does not call the
    /// model again for these results.
    pub terminate: bool,
}

impl ToolOutput {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ContentPart::text(text)],
            details: Value::Null,
            is_error: false,
            terminate: false,
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            content: vec![ContentPart::text(if text.trim().is_empty() {
                EMPTY_FAILURE.to_owned()
            } else {
                text
            })],
            details: Value::Null,
            is_error: true,
            terminate: false,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }

    /// Bytes of text in the result.
    pub fn text_bytes(&self) -> usize {
        self.content
            .iter()
            .map(|part| match part {
                ContentPart::Text { text } => text.len(),
                ContentPart::Image { .. } => 0,
            })
            .sum()
    }
}

/// The file a call touches, for the `file` permission check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileAccess {
    pub op: FileOp,
    /// The path as the model wrote it.
    pub path: String,
}

/// The todo list of the session, as `write_todos` reads and replaces it.
pub trait TodoStore: Send + Sync {
    fn todos(&self) -> Vec<TodoItem>;
    fn set_todos(&self, todos: Vec<TodoItem>) -> Result<(), String>;
}

/// How large an image may be when a model gets it
/// (docs/CEF_R5_CONTEXT.md, 2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageLimits {
    pub max_width: u32,
    pub max_height: u32,
    pub max_bytes: usize,
    /// The quality an image that is made smaller is encoded with, 1 to 100.
    pub jpeg_quality: u8,
}

impl ImageLimits {
    /// The one example the model capability matrix shows
    /// (Naru runtime specification, 3.2). Naru has no catalogue of
    /// its own, so every model gets these.
    pub const MODEL: Self = Self {
        max_width: 2_000,
        max_height: 2_000,
        max_bytes: 4_718_592,
        jpeg_quality: 80,
    };

    /// Whether an image of this size goes to a model as it is.
    pub fn fits(&self, width: u32, height: u32, bytes: usize) -> bool {
        width <= self.max_width && height <= self.max_height && bytes <= self.max_bytes
    }
}

/// An image that was made smaller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScaledImage {
    pub bytes: Vec<u8>,
    /// `image/jpeg`, `image/png` or `image/webp`.
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    /// The size the image had as a viewer shows it: after the turn its
    /// camera recorded, which the file header does not tell.
    pub original_width: u32,
    pub original_height: u32,
}

/// The largest image a scaler is handed, in bytes and in pixels. The bytes
/// are what a message may attach; the pixels are the largest canvas the
/// browser makes, which is also the largest image the scaler was measured
/// with (docs/CEF_R5_CONTEXT.md, 14.3).
pub const MAX_SCALED_INPUT_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_SCALED_INPUT_PIXELS: u64 = 16_384 * 16_384;

/// Makes an image small enough for a model: decoded, scaled down with its
/// proportions kept, and encoded again. Nothing in this crate can decode an
/// image, so the host hands a scaler in when it has a way to do it (the
/// canvas of a hidden browser); without one an image stays as it is, and
/// one over the limit of the provider is an error.
pub trait ImageScaler: Send + Sync {
    /// The image within `limits`. An `Err` says why it could not be made.
    fn scale(
        &self,
        bytes: &[u8],
        mime_type: &str,
        limits: &ImageLimits,
        cancel: &CancelToken,
    ) -> Result<ScaledImage, String>;
}

/// What a tool may use while it runs.
pub struct ToolContext<'a> {
    pub session_id: &'a str,
    pub call_id: &'a str,
    pub session_dir: &'a Path,
    pub cwd: &'a Path,
    pub clock: &'a dyn Clock,
    pub ids: &'a dyn IdSource,
    pub cancel: &'a CancelToken,
    pub todos: &'a dyn TodoStore,
    pub image_scaler: Option<&'a dyn ImageScaler>,
    /// The way to the user of the session, for a tool that has more to ask
    /// than the one check before it runs (the `repl` tool asks for every
    /// operation in a page) and for the tools that ask the user something.
    pub gate: &'a dyn UserGate,
    /// The tab table of the session.
    pub tabs: &'a dyn TabStore,
    /// The folders of the Windows user `~` stands for in a path.
    pub home: &'a KnownFolders,
}

pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    /// What the model is told about the tool.
    fn description(&self) -> &str;
    /// The JSON schema of the arguments.
    fn parameters(&self) -> Value;

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Parallel
    }

    /// One line for the user about this call: the tool's own title when it
    /// has one, otherwise what the call is about (`read_file`: the path).
    fn title(&self, _arguments: &Value) -> Option<String> {
        None
    }

    /// Whether the runtime checks the arguments against `parameters()`
    /// before the call. A tool whose arguments belong to somebody else's
    /// schema (an MCP tool) leaves that to its owner.
    fn validates_arguments(&self) -> bool {
        true
    }

    /// The file this call reads or writes, when it is a file tool.
    fn file_access(&self, _arguments: &Value) -> Option<FileAccess> {
        None
    }

    /// Runs the call. An `Err` becomes an error result with that text.
    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String>;
}

/// What decides which tools a session gets (Naru runtime specification,
/// 2.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolConditions {
    pub permission_mode: PermissionMode,
    /// This provider connection handles text conversations only.
    pub text_only: bool,
    /// The session has a parent (a subagent or a routine run).
    pub has_parent: bool,
    pub is_routine: bool,
    pub has_routine_home: bool,
    pub incognito: bool,
    pub side_chat: bool,
    /// A subagent that may only look.
    pub read_only_subagent: bool,
    /// Nobody can answer approval requests for the run.
    pub headless: bool,
    /// The session asks before an action that cannot be taken back.
    pub final_confirm: bool,
    /// The session may write a folder of its own whatever its mode (the
    /// memory of a routine run), so it gets the tools that write even when
    /// it is read-only. What the file table lets it write is the folder
    /// alone.
    pub own_folder: bool,
}

impl ToolConditions {
    pub fn top_level(permission_mode: PermissionMode) -> Self {
        Self {
            permission_mode,
            text_only: false,
            has_parent: false,
            is_routine: false,
            has_routine_home: false,
            incognito: false,
            side_chat: false,
            read_only_subagent: false,
            headless: false,
            final_confirm: false,
            own_folder: false,
        }
    }

    /// Whether the session can put a question to its user: a conversation
    /// of its own or a side chat, with somebody watching and a mode that
    /// lets the routine ask if this is a routine run.
    pub fn can_ask_user(&self) -> bool {
        self.can_ask_for_permission() && (!self.has_parent || self.side_chat)
    }

    pub fn can_ask_for_permission(&self) -> bool {
        !self.text_only
            && !self.headless
            && !(self.is_routine && self.permission_mode == PermissionMode::ReadOnly)
    }

    /// The five conditions of the final confirmation: it is switched on,
    /// the session is not read-only, it is no read-only subagent, somebody
    /// watches, and it is a conversation of its own or a side chat.
    pub fn confirms_actions(&self) -> bool {
        self.final_confirm
            && self.permission_mode != PermissionMode::ReadOnly
            && !self.read_only_subagent
            && self.can_ask_user()
    }
}

/// The tools of one session, in the order a provider is told about them.
#[derive(Clone, Default)]
pub struct Registry {
    tools: Vec<Arc<dyn Tool>>,
}

impl Registry {
    pub fn get(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools.iter().find(|tool| tool.name() == name)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    pub fn names(&self) -> Vec<String> {
        self.tools
            .iter()
            .map(|tool| tool.name().to_owned())
            .collect()
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools
            .iter()
            .map(|tool| ToolSpec {
                name: tool.name().to_owned(),
                description: tool.description().to_owned(),
                parameters: tool.parameters(),
            })
            .collect()
    }
}

/// The four WorkspaceFs tools (`read_file`, `list_dir`, and when `writable` is
/// true, `write_file` and `edit_file`) for MCP / `WorkspaceFsExecutor` wiring.
pub fn workspace_fs_tools(writable: bool) -> Vec<Arc<dyn Tool>> {
    let mut tools: Vec<Arc<dyn Tool>> =
        vec![Arc::new(read_file::ReadFile), Arc::new(list_dir::ListDir)];
    if writable {
        tools.push(Arc::new(write_file::WriteFile));
        tools.push(Arc::new(edit_file::EditFile));
    }
    tools
}

/// Puts the tool set of a session together. The provider plays no part in
/// it. `extra` are tools the host adds; one with the name of a built-in tool
/// is left out.
pub fn assemble(conditions: &ToolConditions, extra: &[Arc<dyn Tool>]) -> Registry {
    assemble_with_mcp(conditions, extra, None, &[])
}

/// [`assemble`] with the tools of the MCP servers of the run and the skills
/// of the session: `search_tools` while there is a tool or a skill to find,
/// and the tools that were loaded. A tool with the name of another that is
/// there is left out.
pub fn assemble_with_mcp(
    conditions: &ToolConditions,
    extra: &[Arc<dyn Tool>],
    mcp: Option<&Arc<mcp::McpToolSet>>,
    skills: &[mcp::SkillEntry],
) -> Registry {
    assemble_with_history(conditions, extra, mcp, skills, None)
}

/// [`assemble_with_mcp`] with the host of the browsing history: with one,
/// `history_search` is there, except in a session that is incognito.
pub fn assemble_with_history(
    conditions: &ToolConditions,
    extra: &[Arc<dyn Tool>],
    mcp: Option<&Arc<mcp::McpToolSet>>,
    skills: &[mcp::SkillEntry],
    history: Option<&Arc<dyn HistoryHost>>,
) -> Registry {
    assemble_with_hosts(
        conditions,
        extra,
        mcp,
        skills,
        ToolHosts {
            history,
            ..ToolHosts::default()
        },
    )
}

#[derive(Default)]
pub(super) struct ToolHosts<'a> {
    pub history: Option<&'a Arc<dyn HistoryHost>>,
    pub notice: Option<&'a Arc<dyn NoticeHost>>,
    pub routine_notify: Option<&'a Arc<RoutineNotifyHost>>,
    pub routine_update: Option<&'a Arc<routine_update::RoutineUpdateHost>>,
    pub subagent: Option<&'a Arc<subagent::Host>>,
}

pub(super) fn assemble_with_hosts(
    conditions: &ToolConditions,
    extra: &[Arc<dyn Tool>],
    mcp: Option<&Arc<mcp::McpToolSet>>,
    skills: &[mcp::SkillEntry],
    hosts: ToolHosts<'_>,
) -> Registry {
    if conditions.text_only {
        return Registry::default();
    }
    let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(read_file::ReadFile)];
    // A read-only session is not given the tools that write, unless it has
    // a folder of its own to write.
    if !conditions.read_only_subagent
        && (conditions.permission_mode != PermissionMode::ReadOnly || conditions.own_folder)
    {
        tools.push(Arc::new(write_file::WriteFile));
        tools.push(Arc::new(edit_file::EditFile));
    }
    tools.push(Arc::new(get_time::GetTime));
    tools.push(Arc::new(write_todos::WriteTodos));
    if conditions.can_ask_user() {
        tools.push(Arc::new(ask_user::AskUserQuestion));
    }
    if let Some(host) = hosts
        .notice
        .filter(|_| !conditions.is_routine && conditions.can_ask_user())
    {
        tools.push(Arc::new(notification::Notification(Arc::clone(host))));
    }
    if let Some(host) = hosts
        .routine_notify
        .filter(|_| conditions.is_routine && conditions.has_routine_home)
    {
        tools.push(Arc::new(notify_parent::NotifyParent(Arc::clone(host))));
    }
    if let Some(host) = hosts
        .routine_update
        .filter(|_| !conditions.is_routine && !conditions.incognito && conditions.can_ask_user())
    {
        tools.push(Arc::new(routine_update::RoutineUpdate(Arc::clone(host))));
    }
    if conditions.confirms_actions() {
        tools.push(Arc::new(confirm::RequestActionConfirmation));
    }
    if !conditions.read_only_subagent
        && !conditions.is_routine
        && conditions.permission_mode != PermissionMode::ReadOnly
        && conditions.can_ask_user()
    {
        tools.push(Arc::new(run_command::RunProjectCommand));
    }
    let allows_pty = conditions.permission_mode == PermissionMode::Guard
        && !conditions.is_routine
        && !conditions.has_parent
        && !conditions.read_only_subagent
        && conditions.can_ask_user();
    if allows_pty {
        tools.push(Arc::new(pty_session::PtySessionTool::new()));
    }
    let allows_os_window = allows_pty && !conditions.incognito;
    if allows_os_window {
        tools.push(Arc::new(os_window::OsWindowTool::new()));
    }
    if let Some(host) = hosts
        .subagent
        .filter(|_| (!conditions.has_parent || conditions.is_routine) && !conditions.side_chat)
    {
        tools.push(Arc::new(subagent::Subagent(Arc::clone(host))));
        tools.push(Arc::new(subagent::SubagentWait(Arc::clone(host))));
    }
    // Every session may read the public web, a read-only one too.
    tools.push(Arc::new(webfetch::WebFetch::new()));
    if let Some(host) = hosts.history.filter(|_| !conditions.incognito) {
        tools.push(Arc::new(HistorySearch::new(Arc::clone(host))));
    }
    for tool in extra {
        match tool.name() {
            NOTIFY_PARENT
            | routine_update::ROUTINE_UPDATE
            | subagent::NAME
            | subagent::WAIT_NAME => {
                continue;
            }
            "repl" | "write_file" | "edit_file" if conditions.read_only_subagent => continue,
            run_command::RUN_PROJECT_COMMAND
                if conditions.read_only_subagent
                    || conditions.is_routine
                    || conditions.permission_mode == PermissionMode::ReadOnly
                    || !conditions.can_ask_user() =>
            {
                continue;
            }
            pty_session::PTY_SESSION if !allows_pty => {
                continue;
            }
            os_window::OS_WINDOW if !allows_os_window => {
                continue;
            }
            ASK_USER_QUESTION | REQUEST_ACTION_CONFIRMATION | NOTIFICATION
                if conditions.has_parent && !conditions.is_routine && !conditions.side_chat =>
            {
                continue;
            }
            _ => {}
        }
        if !tools.iter().any(|known| known.name() == tool.name()) {
            tools.push(Arc::clone(tool));
        }
    }
    if let Some(search) = mcp::search_tool(mcp, skills) {
        if !tools.iter().any(|known| known.name() == search.name()) {
            tools.push(search);
        }
    }
    if let Some(mcp) = mcp {
        for tool in mcp.tools() {
            if !tools.iter().any(|known| known.name() == tool.name()) {
                tools.push(tool);
            }
        }
    }
    Registry { tools }
}

/// The text budget of the tool results of one assistant message.
pub const BATCH_TEXT_BUDGET_BYTES: usize = 40_960;
const PREVIEW_MAX_BYTES: usize = 4_096;
const PREVIEW_MIN_BYTES: usize = 1_024;
const LAST_LINE_MAX_BYTES: usize = 512;

/// `512 bytes`, `57.3 KiB`, `2.1 MiB`.
pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} bytes")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// The longest prefix of `text` of at most `max` bytes that ends between
/// two characters.
pub fn prefix_at_boundary(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn file_safe(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect()
}

/// Keeps the tool results of one assistant message within the text budget.
/// A result that would go over it is saved to `tmp\<tool>-result-<id>.txt`
/// in full and replaced by a note, the beginning of the text and its last
/// line. Images stay.
#[derive(Default)]
pub struct BatchBudget {
    used: usize,
}

impl BatchBudget {
    pub fn apply(
        &mut self,
        tool: &str,
        output: &mut ToolOutput,
        session_dir: &Path,
        ids: &dyn IdSource,
    ) {
        let size = output.text_bytes();
        if self.used + size <= BATCH_TEXT_BUDGET_BYTES {
            self.used += size;
            return;
        }
        let full = super::transcript::joined_text(&output.content);
        let relative = format!("{TMP_DIR}/{}-result-{}.txt", file_safe(tool), short_id(ids));
        let saved = fs::create_dir_all(session_dir.join(TMP_DIR))
            .and_then(|()| fs::write(session_dir.join(&relative), full.as_bytes()));
        let mut text = match &saved {
            Ok(()) => format!(
                "[Output too large ({}). Full output saved to: {relative} — read it with \
                 read_file(\"{relative}\", offset, limit)]",
                format_size(full.len() as u64)
            ),
            Err(error) => format!(
                "[Output too large ({}). The full output could not be saved: {error}]",
                format_size(full.len() as u64)
            ),
        };
        let room = BATCH_TEXT_BUDGET_BYTES.saturating_sub(self.used);
        let preview = prefix_at_boundary(&full, room.clamp(PREVIEW_MIN_BYTES, PREVIEW_MAX_BYTES));
        text.push_str("\n\n");
        text.push_str(preview);
        let last_line = full.trim_end().rsplit('\n').next().unwrap_or_default();
        let last_start = full.trim_end().len() - last_line.len();
        if !last_line.is_empty()
            && last_line.len() <= LAST_LINE_MAX_BYTES
            && last_start >= preview.len()
        {
            text.push_str("\n…\n");
            text.push_str(last_line);
        }
        self.used += text.len();

        let mut replaced = Vec::with_capacity(output.content.len());
        let mut note = Some(text);
        for part in output.content.drain(..) {
            match part {
                ContentPart::Text { .. } => {
                    if let Some(text) = note.take() {
                        replaced.push(ContentPart::Text { text });
                    }
                }
                image => replaced.push(image),
            }
        }
        output.content = replaced;
        if saved.is_ok() {
            let details = json!({"fullOutputPath": relative, "fullOutputBytes": full.len()});
            match &mut output.details {
                Value::Object(fields) => {
                    fields.insert("truncation".into(), details);
                }
                other => *other = json!({"truncation": details}),
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::agent_rt::browser::StoredTabs;
    use crate::agent_rt::gate::ClosedGate;
    use crate::agent_rt::permission::{FileRoots, PermissionEvaluator, PermissionRules};
    use crate::agent_rt::test_support::{FakeClock, SeqIds, TestDir};
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// A tab table that is kept in memory.
    #[derive(Default)]
    pub(crate) struct MemoryTabs(pub Mutex<StoredTabs>);

    impl TabStore for MemoryTabs {
        fn load(&self) -> StoredTabs {
            self.0.lock().unwrap().clone()
        }

        fn save(&self, tabs: &StoredTabs) -> Result<(), String> {
            *self.0.lock().unwrap() = tabs.clone();
            Ok(())
        }
    }

    #[derive(Default)]
    pub(crate) struct MemoryTodos(pub Mutex<Vec<TodoItem>>);

    impl TodoStore for MemoryTodos {
        fn todos(&self) -> Vec<TodoItem> {
            self.0.lock().unwrap().clone()
        }

        fn set_todos(&self, todos: Vec<TodoItem>) -> Result<(), String> {
            *self.0.lock().unwrap() = todos;
            Ok(())
        }
    }

    /// A session folder and a working directory for the test of one tool.
    pub(crate) struct Bench {
        pub _root: TestDir,
        pub session: PathBuf,
        pub cwd: PathBuf,
        pub clock: FakeClock,
        pub ids: SeqIds,
        pub cancel: CancelToken,
        pub todos: MemoryTodos,
        /// Guard mode without rules and nobody to ask, unless a test says
        /// otherwise.
        pub gate: Arc<dyn UserGate>,
        pub tabs: MemoryTabs,
        /// Nothing, unless a test names the folders of its user.
        pub home: KnownFolders,
    }

    impl Bench {
        pub(crate) fn new() -> Self {
            let root = TestDir::new();
            let session = root.path().join("sessions").join("2026-11-13_s");
            let cwd = root.path().join("work");
            for dir in ["artifacts", "attachments", "tmp"] {
                fs::create_dir_all(session.join(dir)).unwrap();
            }
            fs::create_dir_all(&cwd).unwrap();
            let mut bench = Self {
                _root: root,
                session,
                cwd,
                clock: FakeClock::new(),
                ids: SeqIds::default(),
                cancel: CancelToken::new(),
                todos: MemoryTodos::default(),
                gate: Arc::new(ClosedGate(Arc::new(PermissionEvaluator::new(
                    PermissionMode::FullAccess,
                    &FileRoots::default(),
                    PermissionRules::default(),
                )))),
                tabs: MemoryTabs::default(),
                home: KnownFolders::default(),
            };
            bench.set_permission(PermissionMode::Guard, PermissionRules::default());
            bench
        }

        /// The evaluator of these folders for a mode and rules.
        pub(crate) fn evaluator(
            &self,
            mode: PermissionMode,
            rules: PermissionRules,
        ) -> PermissionEvaluator {
            let roots = FileRoots {
                account_root: self._root.path().to_owned(),
                data_dir: None,
                session_dir: self.session.clone(),
                cwd: self.cwd.clone(),
                downloads: None,
                documents: None,
                own_folder: None,
            };
            PermissionEvaluator::new(mode, &roots, rules)
        }

        /// The same folders judged with another mode or with rules, still
        /// with nobody to ask.
        pub(crate) fn set_permission(&mut self, mode: PermissionMode, rules: PermissionRules) {
            self.gate = Arc::new(ClosedGate(Arc::new(self.evaluator(mode, rules))));
        }

        pub(crate) fn context(&self) -> ToolContext<'_> {
            ToolContext {
                call_id: "test-call",
                session_id: "s",
                session_dir: &self.session,
                cwd: &self.cwd,
                clock: &self.clock,
                ids: &self.ids,
                cancel: &self.cancel,
                todos: &self.todos,
                image_scaler: None,
                gate: self.gate.as_ref(),
                tabs: &self.tabs,
                home: &self.home,
            }
        }

        pub(crate) fn run(&self, tool: &dyn Tool, arguments: Value) -> Result<ToolOutput, String> {
            schema::validate(tool.name(), &tool.parameters(), &arguments)?;
            tool.execute(&arguments, &self.context())
        }
    }

    pub(crate) fn text_of(output: &ToolOutput) -> String {
        crate::agent_rt::transcript::joined_text(&output.content)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn restored_claude_interaction_uses_only_the_question_or_confirmation_shown() {
        use crate::agent_rt::{session::Suspension, transcript::ToolCall};
        use serde_json::json;
        let saved = |kind, request, response| -> Suspension {
            serde_json::from_value(json!({"id":"wait","tool_call_id":"c","created_at_ms":1,
                "assistant_row":10, "kind":kind, "request":request, "response":response}))
            .unwrap()
        };
        let mut call = ToolCall {
            id: "c".into(),
            name: super::ASK_USER_QUESTION.into(),
            arguments: json!({"questions":[{"header":"종류","question":"무엇을 읽을까요?"}]}),
        };
        let question = saved(
            "ask-user-question",
            json!({"questions":super::ask_user::questions(&call.arguments).unwrap()}),
            json!({"answers":[{"header":"종류","answer":"보고서"}]}),
        );
        assert_eq!(
            super::saved_interaction(&call, &question).unwrap().details["answers"][0]["answer"],
            "보고서"
        );
        call.arguments["questions"][0]["question"] = json!("다른 질문");
        assert!(super::saved_interaction(&call, &question).is_none());
        call.name = super::REQUEST_ACTION_CONFIRMATION.into();
        call.arguments =
            json!({"title":"초안","message":"확인할까요?","artifact":{"type":"draft","data":"A"}});
        let confirmation = saved(
            "action-confirmation",
            call.arguments.clone(),
            json!({"verdict":"confirm"}),
        );
        assert_eq!(
            super::saved_interaction(&call, &confirmation)
                .unwrap()
                .details["verdict"],
            "confirm"
        );
        call.arguments["artifact"]["data"] = json!("B");
        assert!(super::saved_interaction(&call, &confirmation).is_none());
    }

    use super::testing::Bench;
    use super::*;

    fn names(mode: PermissionMode) -> Vec<String> {
        assemble(&ToolConditions::top_level(mode), &[]).names()
    }

    #[test]
    fn a_read_only_session_has_no_tool_that_writes() {
        assert_eq!(
            names(PermissionMode::ReadOnly),
            [
                "read_file",
                "get_time",
                "write_todos",
                "ask_user_question",
                "webfetch"
            ]
        );
        assert_eq!(
            names(PermissionMode::Guard),
            [
                "read_file",
                "write_file",
                "edit_file",
                "get_time",
                "write_todos",
                "ask_user_question",
                "run_project_command",
                "pty_session",
                "os_window",
                "webfetch"
            ]
        );
        assert_eq!(
            names(PermissionMode::FullAccess),
            [
                "read_file",
                "write_file",
                "edit_file",
                "get_time",
                "write_todos",
                "ask_user_question",
                "run_project_command",
                "webfetch"
            ]
        );
        // Incognito Guard excludes `os_window`, and extra injection cannot bypass guards.
        let incog_guard = ToolConditions {
            incognito: true,
            ..ToolConditions::top_level(PermissionMode::Guard)
        };
        let extra: Vec<Arc<dyn Tool>> = vec![
            Arc::new(PtySessionTool::new()),
            Arc::new(OsWindowTool::new()),
        ];
        assert!(!assemble(&incog_guard, &extra).contains(OS_WINDOW));
        assert!(assemble(&incog_guard, &extra).contains(PTY_SESSION));
        for blocked in [
            ToolConditions::top_level(PermissionMode::ReadOnly),
            ToolConditions::top_level(PermissionMode::FullAccess),
            ToolConditions {
                is_routine: true,
                ..ToolConditions::top_level(PermissionMode::Guard)
            },
            ToolConditions {
                has_parent: true,
                ..ToolConditions::top_level(PermissionMode::Guard)
            },
            ToolConditions {
                headless: true,
                ..ToolConditions::top_level(PermissionMode::Guard)
            },
        ] {
            let reg = assemble(&blocked, &extra);
            assert!(!reg.contains(PTY_SESSION), "{blocked:?}");
            assert!(!reg.contains(OS_WINDOW), "{blocked:?}");
        }
    }

    #[test]
    fn subagent_registry_keeps_routine_tools_and_limits_children() {
        struct Notices;
        impl NoticeHost for Notices {
            fn show(
                &self,
                _: &str,
                _: Notice,
                _: std::time::Duration,
                _: &CancelToken,
            ) -> NoticeOutcome {
                unreachable!()
            }
        }
        let notice: Arc<dyn NoticeHost> = Arc::new(Notices);
        let notify: Arc<RoutineNotifyHost> = Arc::new(|_, _, _| unreachable!());
        let update: Arc<routine_update::RoutineUpdateHost> = Arc::new(|_, _, _, _| unreachable!());
        let subagent: Arc<subagent::Host> = Arc::new(|_, _, _, _| unreachable!());
        let browser = super::super::browser::BrowserHost::new(Default::default());
        let extra: Vec<Arc<dyn Tool>> =
            vec![Arc::new(super::super::browser::ReplTool::new(browser))];
        let registry = |conditions: ToolConditions, delegated: bool| {
            assemble_with_hosts(
                &conditions,
                &extra,
                None,
                &[],
                ToolHosts {
                    notice: Some(&notice),
                    routine_notify: Some(&notify),
                    routine_update: Some(&update),
                    subagent: delegated.then_some(&subagent),
                    ..Default::default()
                },
            )
        };
        let parent = ToolConditions {
            final_confirm: true,
            ..ToolConditions::top_level(PermissionMode::Guard)
        };
        let parent_tools = registry(parent, true);
        for name in [
            subagent::NAME,
            subagent::WAIT_NAME,
            ASK_USER_QUESTION,
            REQUEST_ACTION_CONFIRMATION,
            NOTIFICATION,
            routine_update::ROUTINE_UPDATE,
            "write_file",
            "edit_file",
            "repl",
        ] {
            assert!(parent_tools.contains(name), "{name}");
        }
        let routine = ToolConditions {
            is_routine: true,
            has_routine_home: true,
            ..parent
        };
        let routine_tools = registry(routine, true);
        assert!(routine_tools.contains(NOTIFY_PARENT));
        assert!(routine_tools.contains(subagent::NAME));
        assert!(routine_tools.contains(subagent::WAIT_NAME));
        assert_eq!(
            routine_tools
                .names()
                .into_iter()
                .filter(|name| name != subagent::NAME && name != subagent::WAIT_NAME)
                .collect::<Vec<_>>(),
            registry(routine, false).names()
        );
        let child = ToolConditions {
            has_parent: true,
            ..parent
        };
        for conditions in [
            child,
            ToolConditions {
                read_only_subagent: true,
                own_folder: true,
                permission_mode: PermissionMode::ReadOnly,
                ..child
            },
        ] {
            assert!(conditions.can_ask_for_permission());
            let headless_child = ToolConditions {
                headless: true,
                ..conditions
            };
            assert!(!headless_child.can_ask_for_permission());
            let tools = registry(conditions, true);
            for name in [
                subagent::NAME,
                subagent::WAIT_NAME,
                ASK_USER_QUESTION,
                REQUEST_ACTION_CONFIRMATION,
                NOTIFICATION,
                routine_update::ROUTINE_UPDATE,
                NOTIFY_PARENT,
            ] {
                assert!(!tools.contains(name), "{name}");
            }
            for name in ["write_file", "edit_file", "repl"] {
                assert_eq!(
                    tools.contains(name),
                    !conditions.read_only_subagent,
                    "{name}"
                );
            }
            assert!(tools.contains("get_time"));
        }
    }

    #[test]
    fn webfetch_is_in_every_session_and_search_tools_needs_a_tool_or_a_skill() {
        for mode in [
            PermissionMode::ReadOnly,
            PermissionMode::Guard,
            PermissionMode::FullAccess,
        ] {
            assert!(names(mode).contains(&"webfetch".to_owned()), "{mode:?}");
        }
        let top = ToolConditions::top_level(PermissionMode::Guard);
        assert!(!assemble(&top, &[]).contains("search_tools"));
        let skill = mcp::SkillEntry {
            name: "s".into(),
            description: "d".into(),
            keywords: Vec::new(),
            path: "C:\\skills\\s\\SKILL.md".into(),
        };
        let with = assemble_with_mcp(&top, &[], None, &[skill]);
        let names = with.names();
        assert_eq!(&names[names.len() - 2..], ["webfetch", "search_tools"]);
    }

    #[test]
    fn the_question_tool_is_for_a_session_somebody_watches() {
        let has =
            |conditions: ToolConditions| assemble(&conditions, &[]).contains(ASK_USER_QUESTION);
        let top = ToolConditions::top_level(PermissionMode::Guard);
        assert!(has(top));
        // A side chat asks its user as well.
        assert!(has(ToolConditions {
            has_parent: true,
            side_chat: true,
            ..top
        }));
        assert!(has(ToolConditions {
            is_routine: true,
            ..top
        }));
        // A subagent, a read-only routine and a headless run cannot ask.
        for conditions in [
            ToolConditions {
                has_parent: true,
                ..top
            },
            ToolConditions {
                has_parent: true,
                is_routine: true,
                ..top
            },
            ToolConditions {
                is_routine: true,
                permission_mode: PermissionMode::ReadOnly,
                ..top
            },
            ToolConditions {
                headless: true,
                ..top
            },
        ] {
            assert!(!has(conditions), "{conditions:?}");
        }
    }

    #[test]
    fn the_confirmation_tool_needs_all_five_of_its_conditions() {
        let has = |conditions: ToolConditions| {
            assemble(&conditions, &[]).contains(REQUEST_ACTION_CONFIRMATION)
        };
        let on = ToolConditions {
            final_confirm: true,
            ..ToolConditions::top_level(PermissionMode::Guard)
        };
        assert!(has(on));
        assert!(has(ToolConditions {
            permission_mode: PermissionMode::FullAccess,
            ..on
        }));
        assert!(has(ToolConditions {
            has_parent: true,
            side_chat: true,
            ..on
        }));
        // It comes right after the question tool, before the tools of the host.
        assert_eq!(
            assemble(&on, &[]).names()[5..],
            [
                "ask_user_question",
                "request_action_confirmation",
                "run_project_command",
                "pty_session",
                "os_window",
                "webfetch"
            ]
        );
        for (missing, conditions) in [
            // 1. the final confirmation is switched on
            (
                "final confirm",
                ToolConditions {
                    final_confirm: false,
                    ..on
                },
            ),
            // 2. the session is not read-only
            (
                "read-only",
                ToolConditions {
                    permission_mode: PermissionMode::ReadOnly,
                    ..on
                },
            ),
            // 3. it is no read-only subagent
            (
                "read-only subagent",
                ToolConditions {
                    read_only_subagent: true,
                    ..on
                },
            ),
            // 4. somebody watches the run
            (
                "headless",
                ToolConditions {
                    headless: true,
                    ..on
                },
            ),
            // 5. a conversation of its own or a side chat
            (
                "subagent",
                ToolConditions {
                    has_parent: true,
                    ..on
                },
            ),
            (
                "routine",
                ToolConditions {
                    is_routine: true,
                    has_parent: true,
                    ..on
                },
            ),
        ] {
            assert!(!has(conditions), "{missing}");
            assert!(!conditions.confirms_actions(), "{missing}");
        }
    }

    #[test]
    fn every_tool_has_a_description_and_an_object_schema_and_runs_in_parallel() {
        let conditions = ToolConditions {
            final_confirm: true,
            ..ToolConditions::top_level(PermissionMode::Guard)
        };
        let registry = assemble(&conditions, &[]);
        for spec in registry.specs() {
            assert!(spec.description.len() > 40, "{}", spec.name);
            assert!(spec.description.is_ascii(), "{}", spec.name);
            assert_eq!(spec.parameters["type"], "object", "{}", spec.name);
            assert_eq!(
                spec.parameters["additionalProperties"], false,
                "{}",
                spec.name
            );
            let tool = registry.get(&spec.name).unwrap();
            // The tools that wait for the user run alone.
            let waits = [
                ASK_USER_QUESTION,
                REQUEST_ACTION_CONFIRMATION,
                RUN_PROJECT_COMMAND,
                PTY_SESSION,
                OS_WINDOW,
            ]
            .contains(&tool.name());
            assert_eq!(
                tool.execution_mode(),
                if waits {
                    ExecutionMode::Sequential
                } else {
                    ExecutionMode::Parallel
                },
                "{}",
                spec.name
            );
        }
        assert!(registry.contains("read_file"));
        assert!(!registry.contains("repl"));
        // The file tools name the file a call touches.
        let access = |tool: &str, arguments: Value| {
            registry.get(tool).unwrap().file_access(&arguments).unwrap()
        };
        assert_eq!(
            access("read_file", json!({"path": "a.txt"})),
            FileAccess {
                op: FileOp::Read,
                path: "a.txt".into()
            }
        );
        assert_eq!(
            access("write_file", json!({"file_path": "b.txt", "content": ""})).op,
            FileOp::Write
        );
        assert_eq!(
            access("edit_file", json!({"path": "c.txt", "edits": []})).path,
            "c.txt"
        );
        assert_eq!(
            registry.get("get_time").unwrap().file_access(&json!({})),
            None
        );
        assert_eq!(
            registry
                .get("read_file")
                .unwrap()
                .title(&json!({"path": "docs/a.md"})),
            Some("docs/a.md".into())
        );
    }

    struct Named(&'static str);

    impl Tool for Named {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "A tool of the host."
        }
        fn parameters(&self) -> Value {
            json!({"type": "object", "properties": {}, "additionalProperties": false})
        }
        fn execute(&self, _: &Value, _: &ToolContext<'_>) -> Result<ToolOutput, String> {
            Ok(ToolOutput::text("host"))
        }
    }

    #[test]
    fn host_tools_are_added_but_cannot_replace_a_built_in_tool() {
        let extra: Vec<Arc<dyn Tool>> = vec![Arc::new(Named("repl")), Arc::new(Named("read_file"))];
        let registry = assemble(&ToolConditions::top_level(PermissionMode::ReadOnly), &extra);
        assert_eq!(
            registry.names(),
            [
                "read_file",
                "get_time",
                "write_todos",
                "ask_user_question",
                "webfetch",
                "repl"
            ]
        );
        assert_ne!(
            registry.get("read_file").unwrap().description(),
            "A tool of the host."
        );

        // `ListDir` mounts cleanly via `extra` and `workspace_fs_tools` while keeping
        // the default tool set backward-compatible.
        let with_list = assemble(
            &ToolConditions::top_level(PermissionMode::Guard),
            &[Arc::new(ListDir)],
        );
        assert!(with_list.contains(LIST_DIR));
        let list_spec = with_list
            .specs()
            .into_iter()
            .find(|s| s.name == LIST_DIR)
            .unwrap();
        assert!(list_spec.description.len() > 40 && list_spec.description.is_ascii());
        assert_eq!(list_spec.parameters["type"], "object");
        assert_eq!(list_spec.parameters["additionalProperties"], false);
        assert_eq!(
            with_list
                .get(LIST_DIR)
                .unwrap()
                .file_access(&json!({}))
                .unwrap(),
            FileAccess {
                op: FileOp::Read,
                path: ".".into(),
            }
        );

        let ro_fs: Vec<String> = workspace_fs_tools(false)
            .iter()
            .map(|t| t.name().to_owned())
            .collect();
        assert_eq!(ro_fs, ["read_file", "list_dir"]);
        let rw_fs: Vec<String> = workspace_fs_tools(true)
            .iter()
            .map(|t| t.name().to_owned())
            .collect();
        assert_eq!(rw_fs, ["read_file", "list_dir", "write_file", "edit_file"]);
    }

    #[test]
    fn results_within_the_budget_of_one_message_are_left_alone() {
        let bench = Bench::new();
        let mut budget = BatchBudget::default();
        let mut first = ToolOutput::text("a".repeat(20_000));
        let mut second = ToolOutput::text("b".repeat(20_960));
        budget.apply("read_file", &mut first, &bench.session, &bench.ids);
        budget.apply("read_file", &mut second, &bench.session, &bench.ids);
        assert_eq!(first.text_bytes(), 20_000);
        assert_eq!(second.text_bytes(), 20_960);
        assert_eq!(fs::read_dir(bench.session.join("tmp")).unwrap().count(), 0);
        // The budget is used up: one more byte goes over it.
        let mut third = ToolOutput::text("c");
        budget.apply("get_time", &mut third, &bench.session, &bench.ids);
        assert!(testing::text_of(&third).starts_with("[Output too large (1 bytes)."));
    }

    #[test]
    fn a_result_over_the_budget_is_saved_and_replaced_by_a_preview() {
        let bench = Bench::new();
        let mut budget = BatchBudget::default();
        let mut small = ToolOutput::text("s".repeat(36_000));
        budget.apply("read_file", &mut small, &bench.session, &bench.ids);

        let body: String = (0..2_000).map(|n| format!("line {n:05} 한글\n")).collect();
        let full = format!("{body}the last line");
        let mut large = ToolOutput {
            content: vec![
                ContentPart::text(full.clone()),
                ContentPart::Image {
                    path: "tmp/shot.png".into(),
                    mime_type: "image/png".into(),
                },
            ],
            details: json!({"lines": 2001}),
            is_error: false,
            terminate: false,
        };
        budget.apply("mcp__docs__search", &mut large, &bench.session, &bench.ids);

        let saved = bench
            .session
            .join("tmp")
            .join("mcp__docs__search-result-id1.txt");
        assert_eq!(fs::read_to_string(&saved).unwrap(), full);
        let text = testing::text_of(&large);
        let relative = "tmp/mcp__docs__search-result-id1.txt";
        let head = format!(
            "[Output too large ({}). Full output saved to: {relative} — read it with \
             read_file(\"{relative}\", offset, limit)]\n\n",
            format_size(full.len() as u64)
        );
        assert!(text.starts_with(&head), "{text}");
        let rest = &text[head.len()..];
        let (preview, last) = rest.split_once("\n…\n").unwrap();
        assert_eq!(last, "the last line");
        // 4,960 bytes of the budget were left, so the preview is the most a
        // preview may be.
        assert!(
            preview.len() <= 4_096 && preview.len() > 4_090,
            "{}",
            preview.len()
        );
        assert!(full.starts_with(preview));
        // The image is untouched and the details name the saved file.
        assert_eq!(large.content.len(), 2);
        assert!(matches!(large.content[1], ContentPart::Image { .. }));
        assert_eq!(large.details["lines"], 2001);
        assert_eq!(large.details["truncation"]["fullOutputPath"], relative);
        assert_eq!(large.details["truncation"]["fullOutputBytes"], full.len());

        // Nothing is left of the budget: the next preview is the least one.
        let mut next = ToolOutput::text("x".repeat(40_000));
        budget.apply("read_file", &mut next, &bench.session, &bench.ids);
        let text = testing::text_of(&next);
        let preview = text.split_once("\n\n").unwrap().1;
        let preview = preview
            .split_once("\n…\n")
            .map_or(preview, |(head, _)| head);
        assert_eq!(preview.len(), 1_024);
        assert!(bench
            .session
            .join("tmp")
            .join("read_file-result-id2.txt")
            .is_file());
    }

    #[test]
    fn sizes_and_prefixes_are_cut_between_characters() {
        assert_eq!(format_size(0), "0 bytes");
        assert_eq!(format_size(1023), "1023 bytes");
        assert_eq!(format_size(1024), "1.0 KiB");
        assert_eq!(format_size(58_675), "57.3 KiB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(prefix_at_boundary("가나다", 4), "가");
        assert_eq!(prefix_at_boundary("가나다", 9), "가나다");
        assert_eq!(prefix_at_boundary("abc", 0), "");
        assert_eq!(
            ToolOutput::error("  ").content,
            [ContentPart::text(EMPTY_FAILURE)]
        );
    }
}
