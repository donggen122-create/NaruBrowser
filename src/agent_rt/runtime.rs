//! The runtime as its host sees it (docs/CEF_R2_AGENT_RUNTIME.md, 3.2 and
//! 8.2): sessions are made, opened and deleted, commands are sent, and the
//! state of a session is read back as a summary and as rows.
//!
//! Threads. Every call of this API returns without waiting for a model or a
//! tool: a run has a thread of its own, started by `prompt` or `continue`,
//! and the tool calls of one assistant message run on scoped threads of that
//! run. A session has one lock for its state, which is held only for short
//! steps (never across a provider call, a tool or the event sink), so a
//! long tool of one session does not hold up another session or the caller.

use super::attachments::{
    self, Attachment, AttachmentError, AttachmentInput, AttachmentSummary, DirectoryAttachment,
    FileAttachment, TabAttachment, MAX_ATTACHMENTS,
};
use super::branch::{self, BranchStep, CutError, FilesError};
use super::browser::{
    BrowserHost, MessageTab, ReplTool, SessionNotifier, StoredTabs, TabScope, TAB_LIFECYCLE,
};
use super::clock::{short_id, CancelReason, CancelToken, Clock, IdSource, SystemClock, UuidIds};
use super::context::{self, ConvertOptions};
use super::edit::{self, EditStep, PlanError};
use super::events::EventSink;
use super::feedback;
use super::fork_self::{self, ForkPrompt, ForkState};
use super::gate::{self, APPROVAL_STOPPED, INTERRUPTED_BY_USER, RESUME_GIVEN_UP, SESSION_ABORTED};
use super::model_options::{Declared, OptionsPatch, ThinkingLevel};
use super::paths::{is_within, real_path, without_verbatim};
use super::permission::{
    DenySource, FileOp, FileRoots, KnownFolders, PermissionConfig, PermissionEvaluator,
    PermissionRequest, Verdict,
};
use super::prompt::{self, ContextFile, RoutineContext};
use super::provider::{ModelMessage, ProviderFactory};
use super::runloop::{self, Initial, Run};
use super::session::{
    self, ModelRef, PermissionMode, SessionRecord, SessionStatus, SuspensionKind, TodoItem,
    ToolState, SESSION_SUBDIRS,
};
use super::settings::{AgentSettings, SettingsError, SettingsPatch, SettingsStore, SettingsView};
use super::side_chat;
pub use super::skills::SkillAdmin;
use super::skills::{self, SkillHost};
use super::tools::mcp::McpHost;
use super::tools::routine_update::RoutineUpdateHost;
use super::tools::subagent;
use super::tools::{HistoryHost, NoticeHost, RoutineNotifyHost, NOTIFY_PARENT, PARENT_NOTIFIED};
use super::tools::{ImageScaler, Tool};
use super::transcript::{
    self, joined_text, tool_calls, AssistantContent, ContentPart, LifecycleEvent, MessageNote,
    QueuedMessage, RoutineNotification, Row, SteeringAnchor, SteeringItem, StopReason, StoredRow,
    SystemMessageRow, ToolCall, ToolResultRow, Transcript, TurnLifecycleRow,
    UserMessageMetadataRow, UserMetadata, UserRow, ROUTINE_NOTIFICATION_KIND,
};
use crate::agent_url_policy as policy;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

/// Runs that may go on at the same time, over all sessions, unless the host
/// says otherwise.
pub const MAX_CONCURRENT_RUNS: usize = 200;
/// The most rows one call of [`Runtime::rows`] returns.
pub const MAX_ROWS_PER_PAGE: usize = 500;
/// The text of a tool result in a page of rows is cut after this many
/// characters; [`Runtime::row`] returns it whole.
pub const ROW_TEXT_LIMIT_CHARS: usize = 8_000;
/// The most characters of one user message.
pub const MAX_MESSAGE_CHARS: usize = 256_000;

pub const TURN_ENDED: &str = "This Turn has ended. Send the message again to start a new Turn.";
/// What a change of a waiting message is refused with when the message is
/// not waiting any more (Naru runtime specification, 1.4).
pub const QUEUE_CONFLICT: &str = "This queued message has already been sent, removed, or changed.";
/// What a move in the queue is refused with when the queue is not what the
/// screen saw (Naru runtime specification, 1.4).
pub const QUEUE_MOVE_CONFLICT: &str = "The queue changed. Please try moving the message again.";
/// The most messages that wait in one session, follow-ups and steering
/// messages together: it keeps `session.json` small.
pub const MAX_WAITING_MESSAGES: usize = 32;
/// The kind of the system message that tells the model about a request the
/// user stopped, which the next message replaces.
pub const INTERRUPTED_REQUEST_KIND: &str = "interrupted_request";
/// The most characters of the interrupted request that are given to the
/// model.
const MAX_INTERRUPTED_REQUEST_CHARS: usize = 8_000;

/// How a failed model call is tried again
/// (docs/CEF_R2_AGENT_RUNTIME.md, 3.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_retries: u32,
    /// The wait before the first retry; every further one waits twice as
    /// long as the one before.
    pub base_delay_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay_ms: 2_000,
        }
    }
}

impl RetryPolicy {
    /// `base × 2^(attempt − 1)` milliseconds.
    pub fn delay_ms(&self, attempt: u32) -> u64 {
        self.base_delay_ms
            .saturating_mul(1u64 << attempt.saturating_sub(1).min(32))
    }
}

pub(crate) type RecallHost = dyn Fn(&str, &str) -> Option<String> + Send + Sync;

/// What a runtime is made of. Everything it would otherwise read from the
/// computer by itself is handed in, so a test hands in its own.
pub struct RuntimeOptions {
    /// `<profile>\naru\ai`.
    pub account_root: PathBuf,
    /// The folder the account root is in (`<profile>\naru`). Naru keeps
    /// state of its own directly in it, which no session may write.
    pub data_dir: Option<PathBuf>,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdSource>,
    pub providers: Arc<dyn ProviderFactory>,
    pub sink: EventSink,
    pub known_folders: KnownFolders,
    pub image_scaler: Option<Arc<dyn ImageScaler>>,
    /// Tools of the host, added to every session.
    pub extra_tools: Vec<Arc<dyn Tool>>,
    /// The browser side of the sessions. With it every session has the
    /// `repl` tool (docs/CEF_R3_REPL.md).
    pub browser: Option<Arc<BrowserHost>>,
    /// The MCP servers of the user. With it a run gets their tools and
    /// `search_tools` (docs/CEF_R6_MCP_TOOLS.md).
    pub mcp: Option<Arc<dyn McpHost>>,
    /// The browsing history of the user. With it a run has the
    /// `history_search` tool (docs/CEF_R12_TOOLS.md, 3).
    pub history: Option<Arc<dyn HistoryHost>>,
    pub notice: Option<Arc<dyn NoticeHost>>,
    pub routine_notify: Option<Arc<RoutineNotifyHost>>,
    pub(crate) routine_update: Option<Arc<RoutineUpdateHost>>,
    pub(crate) subagent: Option<Arc<subagent::Host>>,
    /// The host checks current consent and builds a block for one model request.
    pub(crate) recall: Option<Arc<RecallHost>>,
    pub retry: RetryPolicy,
    /// Runs that may go on at the same time, over all sessions.
    pub max_concurrent_runs: usize,
    /// A steering message cuts the model call that is going on short
    /// (docs/CEF_R9_SESSIONS.md, 3). The product always does; a test that
    /// is about what waits turns it off, so a model call is a place where
    /// a message can wait.
    pub steer_preempts: bool,
}

impl RuntimeOptions {
    /// The options of the product: the clock, the folders and random ids of
    /// this computer.
    pub fn new(
        account_root: PathBuf,
        providers: Arc<dyn ProviderFactory>,
        sink: EventSink,
    ) -> Self {
        Self {
            data_dir: account_root.parent().map(Path::to_owned),
            account_root,
            clock: Arc::new(SystemClock),
            ids: Arc::new(UuidIds),
            providers,
            sink,
            known_folders: KnownFolders::system(),
            image_scaler: None,
            extra_tools: Vec::new(),
            browser: None,
            mcp: None,
            history: None,
            notice: None,
            routine_notify: None,
            routine_update: None,
            subagent: None,
            recall: None,
            retry: RetryPolicy::default(),
            max_concurrent_runs: MAX_CONCURRENT_RUNS,
            steer_preempts: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeError {
    /// No session with this id.
    NotFound,
    /// A run is going on.
    Busy,
    /// A steer named a turn that is over.
    TurnEnded,
    /// Too many runs are going on.
    RunLimit,
    /// `continue` without anything to go on from.
    NothingToContinue,
    /// An answer to something the session does not wait for (any more).
    NotWaiting,
    /// This provider can return a saved decision but cannot execute the proposed tool.
    ToolApprovalUnavailable,
    /// A waiting message that was to be changed or removed is not waiting
    /// any more.
    QueueConflict,
    /// A move in the queue named a message that is not waiting (or the one
    /// to go before).
    QueueMoveConflict,
    /// The session already has [`MAX_WAITING_MESSAGES`] waiting messages.
    QueueFull,
    /// The runtime is shutting down.
    Closing,
    /// A message whose attachments cannot be taken.
    Attachment(AttachmentError),
    /// An edit of a user message that was refused.
    Edit(EditError),
    /// A branch from an answer that was refused.
    Branch(BranchError),
    /// The request itself is wrong.
    Invalid(String),
    Io(String),
}

/// Why a user message was not edited (docs/CEF_R9_SESSIONS.md, 1.1 and
/// 1.3). Nothing was changed, unless the text of the error says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditError {
    /// The row is not a message of the user.
    NotUserMessage,
    /// The row is not in the transcript (any more).
    RowGone,
    /// No text, and nothing attached that could be sent alone.
    Empty,
    /// The text is longer than a message may be.
    TooLong,
    /// The transcript of this session is being rewritten.
    InProgress,
    /// The run did not end in time.
    StopTimeout,
}

impl EditError {
    /// The sentence for the user.
    pub fn text(self) -> &'static str {
        match self {
            Self::NotUserMessage => "사용자 메시지만 고칠 수 있습니다.",
            Self::RowGone => "고칠 메시지를 찾을 수 없습니다. 대화를 다시 불러온 뒤 시도해 주세요.",
            Self::Empty => "메시지가 비어 있습니다. 글을 입력하거나 첨부를 남겨 두세요.",
            Self::TooLong => "메시지가 너무 깁니다.",
            Self::InProgress => "이 대화의 메시지를 이미 고치는 중입니다. 잠시 뒤 다시 시도해 주세요.",
            Self::StopTimeout => {
                "진행 중인 응답이 제때 멈추지 않아 메시지를 고치지 못했습니다. 기록은 그대로입니다. 잠시 뒤 다시 시도해 주세요."
            }
        }
    }
}

/// Why a session was not branched (docs/CEF_R9_SESSIONS.md, 2). Nothing was
/// created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchError {
    /// The row is not an answer of the assistant.
    NotAssistant,
    /// Branching is not available in side chats.
    SideChat,
    /// The row is not in the transcript (any more).
    RowGone,
    /// The transcript of this session is being rewritten.
    InProgress,
    /// The files to copy are more than a branch takes: how many, and how
    /// many bytes.
    TooLarge { files: u64, bytes: u64 },
}

impl BranchError {
    /// The sentence for the user.
    pub fn text(self) -> String {
        match self {
            Self::SideChat => "사이드 대화에서는 분기할 수 없습니다.".into(),
            Self::NotAssistant => "답변에서만 분기할 수 있습니다.".into(),
            Self::RowGone => {
                "분기할 답변을 찾을 수 없습니다. 대화를 다시 불러온 뒤 시도해 주세요.".into()
            }
            Self::InProgress => {
                "이 대화의 메시지를 고치는 중입니다. 잠시 뒤 다시 시도해 주세요.".into()
            }
            Self::TooLarge { files, bytes } => format!(
                "이 대화의 파일이 너무 많거나 커서 분기할 수 없습니다(파일 {files}개, {} MiB).",
                bytes.div_ceil(1024 * 1024)
            ),
        }
    }
}

/// What the host says of the session a branch makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BranchRequest<'a> {
    /// The id of the new session: the id of its conversation.
    pub new_id: &'a str,
    /// The project of the new conversation: its working folder is the one
    /// a new session of that project gets, the `home` folder without one.
    pub project_id: Option<&'a str>,
    /// The title of the source conversation, for the row of the branch.
    pub parent_title: &'a str,
}

/// Why the steps of a branch stopped.
enum BuildError {
    TooLarge(branch::Totals),
    Io(io::Error),
    Invalid(String),
}

impl From<io::Error> for BuildError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// What an edit of a user message did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditedMessage {
    /// The id of the new user row.
    pub row_id: u64,
    /// The revision of the transcript after the edit.
    pub transcript_revision: u64,
    /// The turns that were removed, the one of the message included.
    pub removed_turns: usize,
}

/// How long an edit waits for the run of the session to end.
#[cfg(not(test))]
const EDIT_STOP_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(test)]
const EDIT_STOP_TIMEOUT: Duration = Duration::from_millis(1_500);

impl fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => write!(formatter, "The session was not found."),
            Self::Busy => write!(formatter, "The session is running."),
            Self::TurnEnded => write!(formatter, "{TURN_ENDED}"),
            Self::RunLimit => write!(
                formatter,
                "Too many runs are in progress. Try again when one has finished."
            ),
            Self::NothingToContinue => write!(formatter, "There is nothing to continue from."),
            Self::NotWaiting => write!(formatter, "The session does not wait for this answer."),
            Self::ToolApprovalUnavailable => write!(
                formatter,
                "This provider cannot execute the tool awaiting approval."
            ),
            Self::QueueConflict => write!(formatter, "{QUEUE_CONFLICT}"),
            Self::QueueMoveConflict => write!(formatter, "{QUEUE_MOVE_CONFLICT}"),
            Self::QueueFull => write!(
                formatter,
                "A session holds at most {MAX_WAITING_MESSAGES} waiting messages."
            ),
            Self::Closing => write!(formatter, "The application is closing."),
            Self::Attachment(error) => write!(formatter, "{error}"),
            Self::Edit(error) => write!(formatter, "{}", error.text()),
            Self::Branch(error) => write!(formatter, "{}", error.text()),
            Self::Invalid(message) | Self::Io(message) => write!(formatter, "{message}"),
        }
    }
}

impl From<io::Error> for RuntimeError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

type DirectCeilingFn = Arc<dyn Fn(Verdict, &PermissionRequest<'_>) -> Verdict + Send + Sync>;
type ParentCeilingFn =
    Arc<dyn Fn(&PermissionEvaluator, Verdict, &PermissionRequest<'_>) -> Verdict + Send + Sync>;

#[derive(Clone)]
enum CeilingCallback {
    Direct(DirectCeilingFn),
    WithParent {
        parent_session_id: String,
        clamp: ParentCeilingFn,
    },
}

/// Real-time non-amplifying permission ceiling attached to a child session.
///
/// Evaluated across every tool, file, browser, and network permission check in
/// `runloop`. Regardless of what the callback returns, the effective verdict
/// is intersected with `child_verdict` so a child can never amplify `Deny` or
/// `Ask` into `Allow`.
#[derive(Clone)]
pub struct ChildPermissionCeiling {
    callback: CeilingCallback,
}

impl fmt::Debug for ChildPermissionCeiling {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.callback {
            CeilingCallback::Direct(_) => formatter
                .debug_struct("ChildPermissionCeiling::Direct")
                .finish_non_exhaustive(),
            CeilingCallback::WithParent {
                parent_session_id, ..
            } => formatter
                .debug_struct("ChildPermissionCeiling::WithParent")
                .field("parent_session_id", parent_session_id)
                .finish_non_exhaustive(),
        }
    }
}

impl PartialEq for ChildPermissionCeiling {
    fn eq(&self, other: &Self) -> bool {
        match (&self.callback, &other.callback) {
            (CeilingCallback::Direct(left), CeilingCallback::Direct(right)) => {
                Arc::ptr_eq(left, right)
            }
            (
                CeilingCallback::WithParent {
                    parent_session_id: left_id,
                    clamp: left_fn,
                },
                CeilingCallback::WithParent {
                    parent_session_id: right_id,
                    clamp: right_fn,
                },
            ) => left_id == right_id && Arc::ptr_eq(left_fn, right_fn),
            _ => false,
        }
    }
}

impl Eq for ChildPermissionCeiling {}

fn intersect_ceiling_verdict(child_verdict: Verdict, ceiling_verdict: Verdict) -> Verdict {
    match (ceiling_verdict, child_verdict) {
        (Verdict::Deny { source: DenySource::Policy }, _)
        | (_, Verdict::Deny { source: DenySource::Policy }) => Verdict::Deny {
            source: DenySource::Policy,
        },
        (Verdict::Deny { source }, _) | (_, Verdict::Deny { source }) => Verdict::Deny { source },
        (Verdict::Ask, _) | (_, Verdict::Ask) => Verdict::Ask,
        (Verdict::Allow, Verdict::Allow) => Verdict::Allow,
    }
}

impl ChildPermissionCeiling {
    /// Creates a ceiling hook from a direct `(child_verdict, request) -> Verdict` closure.
    pub fn new(
        clamp: impl Fn(Verdict, &PermissionRequest<'_>) -> Verdict + Send + Sync + 'static,
    ) -> Self {
        Self {
            callback: CeilingCallback::Direct(Arc::new(clamp)),
        }
    }

    /// Creates a ceiling hook that resolves `parent_session_id`'s live
    /// [`PermissionEvaluator`] at check time and invokes `clamp` with it.
    /// Fails closed (`DenySource::Policy`) if the parent session no longer exists.
    pub fn from_parent(
        parent_session_id: impl Into<String>,
        clamp: impl Fn(&PermissionEvaluator, Verdict, &PermissionRequest<'_>) -> Verdict
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            callback: CeilingCallback::WithParent {
                parent_session_id: parent_session_id.into(),
                clamp: Arc::new(clamp),
            },
        }
    }

    pub fn parent_session_id(&self) -> Option<&str> {
        match &self.callback {
            CeilingCallback::Direct(_) => None,
            CeilingCallback::WithParent {
                parent_session_id, ..
            } => Some(parent_session_id.as_str()),
        }
    }

    /// Evaluates the ceiling without ever amplifying `child_verdict`.
    pub fn clamp_verdict(
        &self,
        parent_live_eval: Option<&PermissionEvaluator>,
        child_verdict: Verdict,
        request: &PermissionRequest<'_>,
    ) -> Verdict {
        let clamped = match &self.callback {
            CeilingCallback::Direct(clamp) => clamp(child_verdict, request),
            CeilingCallback::WithParent { clamp, .. } => match parent_live_eval {
                Some(eval) => clamp(eval, child_verdict, request),
                None => Verdict::Deny {
                    source: DenySource::Policy,
                },
            },
        };
        intersect_ceiling_verdict(child_verdict, clamped)
    }
}

/// What the host tells a session that is not kept in `session.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSettings {
    /// The texts of `<contexts>` of the prompt, in their order: at this
    /// stage the instructions of the project.
    pub contexts: Vec<ContextFile>,
    /// Somebody can answer questions from the session. When the host has
    /// disabled asking, requests that need an answer are refused by policy
    /// and the tools that ask are not registered.
    pub can_ask: bool,
    /// What the model list of the backend says about the model of the
    /// session (levels, default, fast tier); `None` when it says nothing.
    /// Together with the table of `model_options` it tells what the model
    /// supports.
    pub model_info: Option<Declared>,
    /// The routine this session is one run of, with what the run is told
    /// about it (docs/CEF_R10_ROUTINES.md, 2). The run may write the memory
    /// folder of the routine, whatever its permission mode. `None` for
    /// every other session.
    pub routine: Option<RoutineContext>,
    pub subagent_read_only: bool,
}

impl SessionSettings {
    /// Configures `session_id` with `self` and simultaneously binds (or clears)
    /// the real-time [`ChildPermissionCeiling`] hook on the session.
    pub fn configure_with_ceiling(
        self,
        runtime: &Runtime,
        session_id: &str,
        model: ModelRef,
        ceiling: Option<ChildPermissionCeiling>,
    ) -> Result<(), RuntimeError> {
        runtime.configure(session_id, model, self)?;
        runtime.set_child_permission_ceiling(session_id, ceiling)
    }
}

impl Default for SessionSettings {
    fn default() -> Self {
        Self {
            contexts: Vec::new(),
            can_ask: true,
            model_info: None,
            routine: None,
            subagent_read_only: false,
        }
    }
}

enum RunStart {
    Standard(Initial),
    QueuedNow {
        position: usize,
        context: Option<SessionSettings>,
    },
    UserText {
        message: PreparedMessage,
        context: SessionSettings,
    },
}

impl From<Initial> for RunStart {
    fn from(initial: Initial) -> Self {
        Self::Standard(initial)
    }
}

struct RunStartRollback {
    previous_settings: Option<SessionSettings>,
    transcript: transcript::Checkpoint,
    row_count: usize,
    last_stamp: i64,
    last_visible: Option<u64>,
    status: SessionStatus,
    updated_at_ms: i64,
    resume_attempts: u32,
    tabs: StoredTabs,
    sent_skill_signatures: Vec<String>,
}

impl RunStartRollback {
    fn capture(state: &mut State, context: Option<SessionSettings>) -> Self {
        let previous_settings = context.map(|context| {
            let previous = state.settings.clone();
            refresh_queue_context(state, context);
            previous
        });
        Self {
            previous_settings,
            transcript: state.transcript.checkpoint(),
            row_count: state.rows.len(),
            last_stamp: state.last_stamp,
            last_visible: state.last_visible,
            status: state.record.status,
            updated_at_ms: state.record.updated_at_ms,
            resume_attempts: state.record.resume_attempts,
            tabs: StoredTabs {
                tabs: state.record.tabs.clone(),
                active: state.record.active_tab.clone(),
            },
            sent_skill_signatures: state.record.tool_state.sent_skill_signatures.clone(),
        }
    }

    fn restore(self, state: &mut State) -> io::Result<()> {
        state.record.status = self.status;
        state.record.updated_at_ms = self.updated_at_ms;
        state.record.resume_attempts = self.resume_attempts;
        state.record.tabs = self.tabs.tabs;
        state.record.active_tab = self.tabs.active;
        state.record.tool_state.sent_skill_signatures = self.sent_skill_signatures;
        if let Some(settings) = self.previous_settings {
            state.settings = settings;
        }
        state.transcript.rollback(self.transcript)?;
        state.rows.truncate(self.row_count);
        state.last_stamp = self.last_stamp;
        state.last_visible = self.last_visible;
        Ok(())
    }
}

struct RemovedQueuedMessage {
    position: usize,
    item: QueuedMessage,
    was_live: bool,
}

impl RemovedQueuedMessage {
    fn restore(self, state: &mut State) {
        if self.was_live {
            state.live_queue.insert(self.item.timestamp);
        }
        state
            .record
            .queued_messages
            .insert(self.position, self.item);
    }
}

fn refresh_queue_context(state: &mut State, context: SessionSettings) {
    state.settings.contexts = context.contexts;
    state.settings.model_info = context.model_info;
}

fn record_failed_start(
    dir: &Path,
    state: &mut State,
    now: i64,
    turn_id: &str,
    run_id: &str,
    message: String,
) {
    let timestamp = state.stamp(now);
    let _ = state.append(Row::TurnLifecycle(TurnLifecycleRow {
        timestamp,
        event: LifecycleEvent::End,
        turn_id: turn_id.to_owned(),
        run_id: run_id.to_owned(),
        status: Some(SessionStatus::Errored),
    }));
    state.record.status = SessionStatus::Errored;
    state.error = Some(message);
    state.retry = None;
    state.live = None;
    let _ = state.save(dir, now);
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewSession {
    pub id: String,
    /// The working directory is the folder of this project; without one it
    /// is the account root.
    pub project_id: Option<String>,
    pub model: ModelRef,
    /// Without one the session gets the default mode of the account
    /// settings.
    pub permission_mode: Option<PermissionMode>,
    pub final_confirm: bool,
    /// The routine this session is one run of. Nobody watches such a
    /// session: what it would ask is refused by policy and the tools that
    /// ask are not registered (docs/CEF_R4_PERMISSIONS.md, 3).
    pub routine_id: Option<String>,
    /// The permission rules the session begins with: the layer "do not ask
    /// again" adds to later.
    pub permission: PermissionConfig,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: String,
    /// The name of the session folder below `sessions`.
    pub folder: String,
    pub dir: PathBuf,
}

/// A message of the user as a command hands it in: its text, what is
/// attached to it (docs/CEF_R5_CONTEXT.md, 9.3) and what the host adds for
/// the model (docs/CEF_CUTOVER.md, 2.2). The text may be empty when
/// something other than a tab is attached.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageInput {
    pub text: String,
    pub attachments: Vec<AttachmentInput>,
    /// Written as `system-message` rows right after the user row, before
    /// the model is called with the message. A message that waits (queue,
    /// steer) keeps its notes until it is written.
    pub notes: Vec<MessageNote>,
}

impl From<String> for MessageInput {
    fn from(text: String) -> Self {
        Self {
            text,
            attachments: Vec::new(),
            notes: Vec::new(),
        }
    }
}

impl From<&str> for MessageInput {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// The commands of a session (Naru runtime specification, 1.1) and `abort`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Starts a run with this message. Refused while one is going on.
    Prompt { message: MessageInput },
    /// While a run is going on: the message waits and is sent when the run
    /// has nothing else to do. Otherwise the same as `Prompt`.
    Queue { message: MessageInput },
    /// While a run is going on: the message goes to the model at the end of
    /// the turn. Otherwise the same as `Prompt`. With `expected_turn_id` it
    /// is refused unless that turn is the one going on.
    Steer {
        message: MessageInput,
        expected_turn_id: Option<String>,
    },
    /// Starts a run without a new message.
    Continue,
    /// Stops the run: the session becomes `interrupted`. A question the
    /// session waits with is refused.
    Interrupt,
    /// Stops the run because the conversation goes away: `aborted`.
    Abort,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Accepted {
    Started {
        run_id: String,
        turn_id: String,
    },
    Queued,
    Steered {
        id: String,
    },
    /// The run was told to stop.
    Stopping,
    /// There was no run to stop.
    NotRunning,
}

/// 디스크 fsync 완료를 보장하는 접수 확인 응답.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IntakeAck {
    pub accepted: Accepted,
    pub intake_id: String,
    pub session_seq: u64,
    pub last_row_id: Option<u64>,
    pub transcript_revision: u64,
}

/// 클라이언트가 `session_seq` 갭이나 `transcript_revision` 불일치를 감지했을 때
/// 전체 상태를 결정적으로 복구하는 스냅샷 응답.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ResyncSnapshot {
    pub summary: SessionSummary,
    pub session_seq: u64,
    pub rows: RowsPage,
    pub full_reset: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct RetryInfo {
    pub attempt: u32,
    pub max_attempts: u32,
    pub delay_ms: u64,
}

/// A part of the assistant message that is being streamed.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type")]
pub enum LivePart {
    #[serde(rename = "text")]
    Text { text: String, phase: Option<String> },
    #[serde(rename = "thinking")]
    Thinking { text: String },
    #[serde(rename = "toolCall")]
    ToolCall {
        id: String,
        name: String,
        /// The JSON text of the arguments as far as it has arrived.
        arguments: String,
        /// The arguments once the call is complete.
        #[serde(skip)]
        complete: Option<Value>,
    },
}

/// The assistant message that is being streamed. `timestamp` is the one its
/// row will have.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LiveMessage {
    pub timestamp: i64,
    pub parts: Vec<LivePart>,
    /// The positions of the parts the provider said are finished.
    #[serde(skip)]
    pub finished: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct QueuedView {
    pub timestamp: i64,
    pub text: String,
    /// The kind and the name of everything attached to the message.
    pub attachments: Vec<AttachmentSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SteeringView {
    pub timestamp: i64,
    pub id: String,
    pub text: String,
    pub after: Option<SteeringAnchor>,
    pub state: &'static str,
    pub attachments: Vec<AttachmentSummary>,
}

/// The state of a session for a screen (docs/CEF_R2_AGENT_RUNTIME.md, 8.2).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub status: SessionStatus,
    pub permission_mode: PermissionMode,
    pub final_confirm: bool,
    /// The level the user chose for the session; `None` when none was
    /// chosen (docs/CEF_R9_SESSIONS.md, 4).
    pub thinking_level: Option<ThinkingLevel>,
    /// Whether the user chose the faster tier; `None` when nothing was
    /// chosen.
    pub fast_mode: Option<bool>,
    /// What the level amounts to for the model of the session: the chosen
    /// one as it is sent (a level the model does not have goes down), else
    /// the default of the model when it is known. The runtime does not know
    /// the model list: the core fills it in.
    pub effective_thinking_level: Option<ThinkingLevel>,
    /// What the session waits for the user with
    /// (docs/CEF_R4_PERMISSIONS.md, 8); `None` when it waits for nothing.
    pub suspension: Option<Value>,
    pub run_id: Option<String>,
    /// The id of the last row [`Runtime::rows`] returns; `None` without one.
    pub last_row_id: Option<u64>,
    pub live: Option<LiveMessage>,
    pub todos: Vec<TodoItem>,
    pub queued: Vec<QueuedView>,
    pub steering: Vec<SteeringView>,
    /// The turn that is open: the one a run is going on in, or one that was
    /// left open (waiting for an answer, or cut short by a restart). A
    /// screen names it as `expected_turn_id` when it steers. `None` when
    /// the last turn has ended.
    pub open_turn_id: Option<String>,
    /// The session was stopped by the user and messages still wait: they
    /// are not sent by themselves, `continue` sends them all together.
    pub queue_paused: bool,
    pub retry: Option<RetryInfo>,
    pub error: Option<String>,
    /// Goes up whenever the transcript was rewritten by an edit of a user
    /// message: a screen that has rows of an earlier revision reads them
    /// again from the start. `0` for a session that was never edited.
    pub transcript_revision: u64,
    /// Changes whenever a private mark of an answer was changed (a number
    /// that is never used twice): a screen that has read the marks reads
    /// them again when it moves, so two views show the same marks.
    pub feedback_revision: u64,
    /// 세션 수명 동안 단조 증가하는 authoritative 이벤트/상태 순번 (S5-E4).
    pub session_seq: u64,
    pub(crate) subagents: Vec<subagent::Summary>,
}

/// A session that waits for an answer of the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub session_id: String,
    pub suspension_id: String,
    pub kind: SuspensionKind,
    pub created_at_ms: i64,
}

/// One session as a list of every session shows it
/// (docs/CEF_CUTOVER.md, 2.2).
#[derive(Clone, Debug, PartialEq)]
pub struct SessionOverview {
    pub id: String,
    pub status: SessionStatus,
    /// What the session waits for the user with, as [`SessionSummary`]
    /// has it; `None` when it waits for nothing.
    pub suspension: Option<Value>,
    pub updated_at_ms: i64,
    /// The routine the session is a run of.
    pub routine_id: Option<String>,
    /// The messages that wait in `session.json` to be sent: follow-ups and
    /// steering messages.
    pub waiting: usize,
}

fn session_suspension_view(record: &SessionRecord, live_cli_approval: bool) -> Option<Value> {
    let wait = record.suspension.as_ref()?;
    let mut view = gate::suspension_view(wait)?;
    if record.model.provider == super::provider::CLAUDE_CLI_ID
        && wait.kind == SuspensionKind::Approval
    {
        view["can_allow"] = Value::Bool(live_cli_approval);
        view["can_remember"] = Value::Bool(false);
    }
    Some(view)
}

impl SessionOverview {
    fn of(record: &SessionRecord) -> Self {
        Self {
            id: record.id.clone(),
            status: record.status,
            suspension: if record.status == SessionStatus::Suspended {
                session_suspension_view(record, false)
            } else {
                None
            },
            updated_at_ms: record.updated_at_ms,
            routine_id: record.routine_id.clone(),
            waiting: record.queued_messages.len() + record.steering_messages.len(),
        }
    }
}

/// How much a session was used, as its transcript tells it. A row does not
/// say who wrote it: the first message of a session that a routine started
/// is the question of the routine, and so is its first turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionUse {
    /// The messages that were sent to the session: its `user` rows. A
    /// steering message and a message that waited are such rows once they
    /// are sent.
    pub messages: usize,
    /// The turns that were begun in it: one for every message that started
    /// a run, and one for every time a run was told to go on.
    pub turns: usize,
}

impl SessionUse {
    fn of(rows: &[StoredRow]) -> Self {
        let mut found = Self::default();
        for stored in rows {
            match &stored.row {
                Row::User(_) => found.messages += 1,
                Row::TurnLifecycle(row) if row.event == LifecycleEvent::Start => found.turns += 1,
                _ => {}
            }
        }
        found
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RowsPage {
    pub rows: Vec<Value>,
    /// There are rows after the last one of this page.
    pub more: bool,
    /// The private marks of the finished answers on this page:
    /// `{"<row id>": "helpful"|"improve"}`, no entry for an answer without
    /// one or whose mark was left on another answer.
    pub feedback: Value,
}

/// What a change of a private mark did: see [`Runtime::set_feedback`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeedbackChange {
    /// The mark the answer has now (`None`: none, or the answer is gone).
    pub mark: Option<&'static str>,
    /// `false`: the screen had seen an older state and nothing was changed.
    pub applied: bool,
}

pub(super) struct ActiveRun {
    pub run_id: String,
    pub turn_id: String,
    pub cancel: CancelToken,
    /// The final answer of the turn has begun and no tool call came since.
    pub final_started: bool,
    /// The provider is being asked right now: a steering message that
    /// comes cuts this call short (docs/CEF_R9_SESSIONS.md, 3).
    pub streaming: bool,
}

/// A steering message has come. A model call that is going on is cut short,
/// so the message goes in at once instead of after an answer nobody waits
/// for any more; what a tool is doing is never cut.
fn preempt_model_call(shared: &Shared, state: &State) {
    if !shared.steer_preempts {
        return;
    }
    if let Some(run) = state.run.as_ref().filter(|run| run.streaming) {
        run.cancel.preempt();
    }
}

/// Everything of a session that changes, behind its one lock.
pub(super) struct State {
    pub record: SessionRecord,
    pub transcript: Transcript,
    pub rows: Vec<StoredRow>,
    answer_preview: Option<String>,
    /// The timestamp of the newest row or queue entry: every new one is
    /// later, so a timestamp names one message.
    pub last_stamp: i64,
    /// The id of the last row a screen is given.
    pub last_visible: Option<u64>,
    /// The tool names the transcript has declared so far.
    pub declared_tools: Option<Vec<String>>,
    /// The request that produced the assistant row of the current spawn.
    pub fork_prompt: Option<(u64, ForkPrompt)>,
    pub settings: SessionSettings,
    /// Optional real-time parent permission ceiling enforced on every child permission check.
    pub child_permission_ceiling: Option<ChildPermissionCeiling>,
    pub run: Option<ActiveRun>,
    /// The assistant row and transport lease of the pending native tool call.
    /// Only the original process can own this authority.
    pub cli_approval: Option<(u64, Arc<AtomicBool>)>,
    pub live: Option<LiveMessage>,
    pub retry: Option<RetryInfo>,
    pub error: Option<String>,
    /// The tool calls of a subagent that are going on, in the order they
    /// began: the id of the call, the name of the tool and its title.
    pub subagent_tools: Vec<(String, String, Option<String>)>,
    /// The entries of the two stored queues the loop will take: an
    /// interrupt empties these, the stored queues stay.
    pub live_queue: HashSet<i64>,
    pub live_steering: HashSet<String>,
    /// The session was deleted while it ran: the run removes the folder
    /// when it has ended.
    pub delete_on_end: bool,
    /// System messages of the host that wait for the model: (kind,
    /// content). They are written as rows where steering messages are.
    pub system_messages: Vec<(String, String)>,
    /// Goes up whenever the permission mode or the permission settings of
    /// the session change: an evaluator built before is out of date.
    pub permission_version: u64,
    /// The application is closing: the run ends without writing its end,
    /// so the session is as it was at the next start, with its question
    /// still open or `running` (taken up again, `resume_after_restart`).
    pub detach: bool,
    /// The uploaded files this runtime moved into `attachments`: the id of
    /// the upload and the path it got. A message that was refused after
    /// its files were moved is sent again with the same ids.
    pub stored_files: HashMap<String, String>,
    /// The transcript of the session is being rewritten by an edit of a
    /// user message: no run starts and no message is taken meanwhile.
    pub editing: bool,
    /// See [`SessionSummary::feedback_revision`]. A rewrite of the
    /// transcript keeps it.
    pub feedback_revision: u64,
    /// Shared monotonic sequence counter persisted across session reopens.
    pub session_seq: Arc<AtomicU64>,
}

/// Whether the session is an ordinary conversation of the user.
pub(super) fn is_ordinary_conversation(record: &SessionRecord) -> bool {
    record.side_chat_parent_id.is_none()
        && record.routine_id.is_none()
        && record.parent_id.is_none()
}

const MEMORY_SOURCE_GONE: &str = "기억할 메시지를 찾을 수 없습니다. 대화를 새로 고쳐 주세요.";

fn collapse_white_space(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text a screen shows for an answer: the text parts without the
/// protocol marks, blank parts left out, joined by an empty line (the same
/// rules as `cleanText` of the session model).
pub fn visible_answer_text(content: &[AssistantContent]) -> String {
    let mut parts = Vec::new();
    for part in content {
        let AssistantContent::Text { text, .. } = part else {
            continue;
        };
        let unmarked = text.replace("<has_function_call>", "");
        let mut rest = unmarked.as_str();
        let mut cleaned = String::new();
        while let Some((before, after_open)) = rest.split_once("<system-message>") {
            let Some((_, after_close)) = after_open.split_once("</system-message>") else {
                break;
            };
            cleaned.push_str(before);
            rest = after_close;
        }
        cleaned.push_str(rest);
        if !cleaned.trim().is_empty() {
            parts.push(cleaned);
        }
    }
    parts.join("\n\n")
}

fn plan_error(error: PlanError) -> RuntimeError {
    RuntimeError::Edit(match error {
        PlanError::RowGone => EditError::RowGone,
        PlanError::NotUserMessage => EditError::NotUserMessage,
    })
}

fn row_timestamp(row: &Row) -> i64 {
    match row {
        Row::System(row) => row.timestamp,
        Row::User(row) => row.timestamp,
        Row::UserMessageMetadata(row) => row.timestamp,
        Row::Assistant(row) => row.timestamp,
        Row::ToolResult(row) => row.timestamp,
        Row::SystemMessage(row) => row.timestamp,
        Row::TurnLifecycle(row) => row.timestamp,
        Row::TurnArtifacts(row) => row.timestamp,
        Row::Steering(row) => row.timestamp,
        Row::SessionBranch(row) => row.timestamp,
    }
}

impl State {
    fn check_provider_change(&self, provider: &str) -> Result<(), RuntimeError> {
        let record = &self.record;
        if record.model.provider == provider {
            return Ok(());
        }
        let outstanding = pending_calls(&self.rows);
        if !is_ordinary_conversation(record)
            || record.fork.is_some()
            || self.run.is_some()
            || self.editing
            || !record.status.is_terminal()
            || record.suspension.is_some()
            || !record.queued_messages.is_empty()
            || !record.steering_messages.is_empty()
            || !record.pending_subagent_events.is_empty()
            || outstanding.ambiguous_ids
            || !outstanding.calls.is_empty()
        {
            return Err(RuntimeError::Invalid(
                "진행 중인 요청이 없는 일반 대화에서 공급자를 변경하세요.".into(),
            ));
        }
        Ok(())
    }
    fn default_tab_scope(&self, call_provider: Option<&str>) -> TabScope {
        if self.record.model.provider == "claude-code"
            || call_provider == Some("claude-code")
            || (self.record.parent_id.is_some() && self.record.routine_id.is_none())
        {
            TabScope::Attached(HashSet::new())
        } else {
            TabScope::Unrestricted
        }
    }

    /// Only metadata for accepted user rows can authorize a borrowed tab.
    /// Steering adds to the current request; a new question starts its own
    /// scope. A retry or restart can recover the same scope from the transcript.
    pub(super) fn tab_scope(&self, call_provider: Option<&str>) -> TabScope {
        let is_claude = self.record.model.provider == "claude-code"
            || call_provider == Some("claude-code");
        let mut rows = self.rows.iter().rev().peekable();
        let mut targets = HashSet::new();
        let inherited_history =
            self.record.fork.is_some() || self.record.side_chat_parent_id.is_some();
        if is_claude {
            while let Some(stored) = rows.next() {
                match &stored.row {
                    Row::User(row) => {
                        if let Some(Row::UserMessageMetadata(metadata)) =
                            rows.peek().map(|row| &row.row)
                        {
                            let has_tab = metadata
                                .attachments
                                .iter()
                                .any(|a| matches!(a.known(), Some(Attachment::Tab(_))));
                            if has_tab {
                                targets.extend(metadata.attachments.iter().filter_map(
                                    |attachment| {
                                        attachment
                                            .known()
                                            .and_then(tab_attachment)
                                            .filter(|tab| !tab.current)
                                            .map(|tab| tab.target_id.clone())
                                    },
                                ));
                                rows.next();
                                break;
                            }
                            rows.next();
                        }
                        if !row.is_steer() {
                            break;
                        }
                    }
                    Row::TurnLifecycle(row)
                        if matches!(row.event, LifecycleEvent::Start | LifecycleEvent::End) =>
                    {
                        break;
                    }
                    _ => {}
                }
            }
            return TabScope::Attached(targets);
        }
        while let Some(stored) = rows.next() {
            match &stored.row {
                Row::User(row) => {
                    if let Some(Row::UserMessageMetadata(metadata)) =
                        rows.peek().map(|row| &row.row)
                    {
                        targets.extend(metadata.attachments.iter().filter_map(|attachment| {
                            attachment
                                .known()
                                .and_then(tab_attachment)
                                .map(|tab| tab.target_id.clone())
                        }));
                        rows.next();
                    }
                    if !row.is_steer() {
                        break;
                    }
                }
                Row::TurnLifecycle(row)
                    if row.event == LifecycleEvent::Start && inherited_history =>
                {
                    break
                }
                _ => {}
            }
        }
        if targets.is_empty() {
            self.default_tab_scope(call_provider)
        } else {
            TabScope::Attached(targets)
        }
    }

    pub(super) fn tab_scope_for_call(&self) -> TabScope {
        let provider = self.rows.iter().rev().find_map(|stored| match &stored.row {
            Row::Assistant(row) => Some(row.provider.as_str()),
            _ => None,
        });
        self.tab_scope(provider)
    }

    fn new(record: SessionRecord, transcript: Transcript, rows: Vec<StoredRow>) -> Self {
        let mut declared: Option<Vec<String>> = None;
        for stored in &rows {
            if let Row::System(row) = &stored.row {
                let names = declared.get_or_insert_with(Vec::new);
                names.retain(|name| {
                    !row.tools_removed
                        .as_ref()
                        .is_some_and(|removed| removed.contains(name))
                });
                for name in row.tools_added.iter().flatten() {
                    if !names.contains(name) {
                        names.push(name.clone());
                    }
                }
            }
        }
        let last_stamp = rows
            .iter()
            .map(|stored| row_timestamp(&stored.row))
            .chain(record.queued_messages.iter().map(|item| item.timestamp))
            .chain(record.steering_messages.iter().map(|item| item.timestamp))
            .max()
            .unwrap_or(0);
        let last_visible = rows
            .iter()
            .rev()
            .find(|stored| !matches!(stored.row, Row::System(_)))
            .map(|stored| stored.id);
        // What the session failed with is the error of its last answer.
        let error = if record.status == SessionStatus::Errored {
            rows.iter()
                .rev()
                .find_map(|stored| match &stored.row {
                    Row::Assistant(row) => Some(row),
                    _ => None,
                })
                .filter(|row| row.stop_reason == StopReason::Error)
                .and_then(|row| row.error_message.clone())
        } else {
            None
        };
        // After a stop by the user nothing of the stored queues is sent by
        // itself; otherwise steering messages are, follow-ups never
        // (Naru runtime specification, 1.5).
        let live_steering = if record.status == SessionStatus::Interrupted {
            HashSet::new()
        } else {
            record
                .steering_messages
                .iter()
                .map(|item| item.id.clone())
                .collect()
        };
        let answer_preview = last_assistant_content(&rows).map(answer_preview);
        // A routine needs the host to opt in before it can ask the user.
        let settings = SessionSettings {
            can_ask: record.routine_id.is_none() && record.parent_id.is_none(),
            ..SessionSettings::default()
        };
        Self {
            record,
            transcript,
            rows,
            answer_preview,
            last_stamp,
            last_visible,
            declared_tools: declared,
            fork_prompt: None,
            settings,
            child_permission_ceiling: None,
            run: None,
            cli_approval: None,
            live: None,
            retry: None,
            error,
            subagent_tools: Vec::new(),
            live_queue: HashSet::new(),
            live_steering,
            delete_on_end: false,
            system_messages: Vec::new(),
            permission_version: 0,
            detach: false,
            stored_files: HashMap::new(),
            editing: false,
            feedback_revision: 0,
            session_seq: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Takes over everything of a session that comes from its files, from a
    /// state that was built from them again after a rewrite. What the host
    /// told the session and what only lives in memory stays.
    fn adopt(&mut self, fresh: State) {
        self.record = fresh.record;
        self.transcript = fresh.transcript;
        self.rows = fresh.rows;
        self.answer_preview = fresh.answer_preview;
        self.last_stamp = fresh.last_stamp;
        self.last_visible = fresh.last_visible;
        self.declared_tools = fresh.declared_tools;
        self.fork_prompt = None;
        self.error = fresh.error;
        self.live = None;
        self.retry = None;
        self.live_queue.clear();
        self.live_steering = fresh.live_steering;
        self.system_messages.clear();
    }

    /// A timestamp for a new row or queue entry: the clock, but later than
    /// every one before it.
    pub fn stamp(&mut self, now_ms: i64) -> i64 {
        self.last_stamp = now_ms.max(self.last_stamp + 1);
        self.last_stamp
    }

    pub(super) fn last_assistant_row_id(&self) -> Option<u64> {
        active_tool_message(&self.rows).map(|index| self.rows[index].id)
    }

    pub(super) fn current_suspension(&self) -> Option<&session::Suspension> {
        self.record.suspension.as_ref().filter(|approval| {
            approval.assistant_row.is_some()
                && approval.assistant_row == self.last_assistant_row_id()
        })
    }

    fn live_cli_approval(&self) -> bool {
        self.cli_approval.as_ref().is_some_and(|(row, lease)| {
            !self.detach
                && lease.load(Ordering::Acquire)
                && self
                    .run
                    .as_ref()
                    .is_some_and(|run| !run.cancel.is_cancelled())
                && self
                    .current_suspension()
                    .is_some_and(|s| s.assistant_row == Some(*row))
        })
    }

    fn overview(&self) -> SessionOverview {
        let mut view = SessionOverview::of(&self.record);
        view.suspension = session_suspension_view(&self.record, self.live_cli_approval());
        view
    }

    pub fn append(&mut self, row: Row) -> io::Result<u64> {
        let id = self.transcript.append(&row)?;
        if let Row::Assistant(answer) = &row {
            self.answer_preview = Some(answer_preview(&answer.content));
        }
        if !matches!(row, Row::System(_)) {
            self.last_visible = Some(id);
        }
        self.rows.push(StoredRow { id, row });
        Ok(id)
    }

    pub fn save(&mut self, dir: &Path, now_ms: i64) -> io::Result<()> {
        self.record.updated_at_ms = now_ms;
        session::save(dir, &self.record)?;
        session::save_session_seq(dir, self.session_seq.load(Ordering::Acquire));
        Ok(())
    }

    /// Each event stays in the saved queue until its transcript append
    /// succeeds. On reopen the row is the receipt if the process died
    /// before the shortened queue was saved.
    pub(super) fn write_subagent_events(&mut self, dir: &Path, now: i64) -> io::Result<usize> {
        if self.detach
            || self
                .run
                .as_ref()
                .is_some_and(|run| run.cancel.is_cancelled())
        {
            return Ok(0);
        }
        let count = self.record.pending_subagent_events.len();
        while let Some(event) = self.record.pending_subagent_events.first().cloned() {
            let timestamp = self.stamp(now);
            self.append(Row::SystemMessage(SystemMessageRow {
                timestamp,
                kind: transcript::SUBAGENT_DONE_KIND.into(),
                content: event.text,
                subagent_done: Some(Box::new(event.done)),
                routine_notification: None,
            }))?;
            self.record.pending_subagent_events.remove(0);
        }
        if count > 0 {
            self.save(dir, now)?;
        }
        Ok(count)
    }

    /// Where a steering message that arrives now belongs.
    fn steering_anchor(&self) -> Option<SteeringAnchor> {
        if let Some(live) = &self.live {
            return Some(SteeringAnchor {
                timestamp: live.timestamp,
                content_index: live.parts.len() as i64 - 1,
            });
        }
        self.rows.iter().rev().find_map(|stored| match &stored.row {
            Row::Assistant(row) => Some(SteeringAnchor {
                timestamp: row.timestamp,
                content_index: row.content.len() as i64 - 1,
            }),
            _ => None,
        })
    }

    fn summary(&self, id: &str, session_seq: u64) -> SessionSummary {
        SessionSummary {
            id: id.to_owned(),
            status: self.record.status,
            permission_mode: self.record.permission_mode,
            final_confirm: self.record.final_confirm,
            thinking_level: self.record.thinking_level,
            fast_mode: self.record.fast_mode,
            effective_thinking_level: None,
            suspension: session_suspension_view(&self.record, self.live_cli_approval()),
            run_id: self.run.as_ref().map(|run| run.run_id.clone()),
            last_row_id: self.last_visible,
            live: self.live.clone(),
            todos: self.record.todos.clone(),
            queued: self
                .record
                .queued_messages
                .iter()
                .filter(|item| item.routine_notification.is_none())
                .map(|item| QueuedView {
                    timestamp: item.timestamp,
                    text: joined_text(&item.content),
                    attachments: item.attachments.iter().map(Attachment::summary).collect(),
                })
                .collect(),
            steering: self
                .record
                .steering_messages
                .iter()
                .map(|item| SteeringView {
                    timestamp: item.timestamp,
                    id: item.id.clone(),
                    text: item.content.clone(),
                    after: item.after,
                    state: "pending",
                    attachments: item.attachments.iter().map(Attachment::summary).collect(),
                })
                .collect(),
            open_turn_id: match &self.run {
                Some(run) => Some(run.turn_id.clone()),
                None => open_turn(&self.rows).map(|(turn_id, _)| turn_id),
            },
            queue_paused: self.record.status == SessionStatus::Interrupted
                && (!self.record.steering_messages.is_empty()
                    || self
                        .record
                        .queued_messages
                        .iter()
                        .any(|item| item.routine_notification.is_none())),
            retry: self.retry,
            error: self.error.clone(),
            transcript_revision: self.record.transcript_revision,
            feedback_revision: self.feedback_revision,
            session_seq,
            subagents: Vec::new(),
        }
    }
}

pub(super) struct Session {
    pub id: String,
    pub dir: PathBuf,
    pub state: Mutex<State>,
    /// 세션 수명 동안 단조 증가하는 authoritative 이벤트/전이 순번 (S5-E4).
    pub session_seq: Arc<AtomicU64>,
    /// A run is going on or still closing: its last event has not been
    /// delivered yet.
    /// The next run may start after the previous one publishes its idle
    /// state, while the previous worker is still delivering its last event.
    open_runs: Mutex<usize>,
    ended: Condvar,
    /// Signalled, with `state` held, when the user has answered what the
    /// session waits with.
    pub answered: Condvar,
}

impl Session {
    fn new(id: &str, dir: PathBuf, state: State) -> Arc<Self> {
        let session_seq = Arc::clone(&state.session_seq);
        Arc::new(Self {
            id: id.to_owned(),
            dir,
            state: Mutex::new(state),
            session_seq,
            open_runs: Mutex::new(0),
            ended: Condvar::new(),
            answered: Condvar::new(),
        })
    }

    pub fn next_session_seq(&self) -> u64 {
        self.session_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn next_session_seq_persisted(&self) -> u64 {
        let next = self.next_session_seq();
        session::save_session_seq(&self.dir, next);
        next
    }

    pub fn current_session_seq(&self) -> u64 {
        self.session_seq.load(Ordering::Acquire)
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn run_started(&self) {
        *self
            .open_runs
            .lock()
            .unwrap_or_else(|error| error.into_inner()) += 1;
    }

    /// Waits until no run is going on and the last one has closed; `false`
    /// when `timeout` passed first.
    fn wait_closed(&self, timeout: Duration) -> bool {
        let guard = self.open_runs.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = self
            .ended
            .wait_timeout_while(guard, timeout, |open| *open != 0)
            .unwrap_or_else(|e| e.into_inner());
        *guard == 0
    }

    /// The run thread calls this as its very last step.
    pub fn run_closed(&self) {
        session::save_session_seq(&self.dir, self.current_session_seq());
        *self
            .open_runs
            .lock()
            .unwrap_or_else(|error| error.into_inner()) -= 1;
        self.ended.notify_all();
    }
}

fn new_intake_id() -> String {
    format!("in-{}", uuid::Uuid::new_v4().simple())
}

pub(super) struct Shared {
    pub account_root: PathBuf,
    pub data_dir: Option<PathBuf>,
    /// The agent settings of the account, and a number that goes up with
    /// every change of them.
    settings: Mutex<SettingsStore>,
    pub settings_version: AtomicU64,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdSource>,
    pub providers: Arc<dyn ProviderFactory>,
    pub sink: EventSink,
    pub known_folders: KnownFolders,
    pub image_scaler: Option<Arc<dyn ImageScaler>>,
    pub extra_tools: Vec<Arc<dyn Tool>>,
    pub(super) browser: Option<Arc<BrowserHost>>,
    pub mcp: Option<Arc<dyn McpHost>>,
    pub history: Option<Arc<dyn HistoryHost>>,
    pub notice: Option<Arc<dyn NoticeHost>>,
    pub routine_notify: Option<Arc<RoutineNotifyHost>>,
    pub routine_update: Option<Arc<RoutineUpdateHost>>,
    pub subagent: Option<Arc<subagent::Host>>,
    pub(crate) recall: Option<Arc<RecallHost>>,
    pub retry: RetryPolicy,
    /// Where the skills are and the list of them
    /// (docs/CEF_R7_SKILLS.md, 3).
    pub(super) skills: SkillHost,
    max_concurrent_runs: usize,
    pub(super) steer_preempts: bool,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// What `session.json` says of the sessions that were not read: filled
    /// by the first [`Runtime::overview`]. Such a session does not change
    /// until it is read, and from then on its state in memory counts.
    unread: Mutex<Option<HashMap<String, SessionOverview>>>,
    /// What the transcripts of sessions that were not read say of their use,
    /// as far as somebody asked ([`Runtime::session_use`]). Like `unread` it
    /// is true of a session until that session is read.
    unread_use: Mutex<HashMap<String, SessionUse>>,
    /// Task previews of unopened sessions, filled when their items are shown.
    unread_previews: Mutex<HashMap<String, Option<String>>>,
    /// Serializes reading a session from the disk, so one session is never
    /// loaded twice at the same time.
    loading: Mutex<()>,
    pub active_runs: AtomicUsize,
    /// A step of the next edit of a user message that fails, for the tests.
    #[cfg(test)]
    edit_fault: Mutex<Option<EditStep>>,
    /// A step of the next branch that fails, for the tests.
    #[cfg(test)]
    branch_fault: Mutex<Option<BranchStep>>,
    /// Injects a single `session.json` save failure during `Command::Steer` in tests.
    #[cfg(test)]
    steer_save_fault: AtomicBool,
    /// Simulates a crash right after `take_follow_up` appends `Row::User` to `messages.jsonl`
    /// and before `session.json` is saved.
    #[cfg(test)]
    pub(super) follow_up_save_fault: AtomicBool,
    workers: Mutex<Vec<JoinHandle<()>>>,
    closing: AtomicBool,
}

/// The agent runtime of one account root.
pub struct Runtime {
    pub(super) shared: Arc<Shared>,
}

/// How the browser host tells the model of a running session something.
struct RunNotifier(Weak<Shared>);

impl SessionNotifier for RunNotifier {
    fn active_tab_closed(&self, session_id: &str, tab: &session::TabRecord) {
        if let Some(shared) = self.0.upgrade() {
            shared.post_system_message(
                session_id,
                TAB_LIFECYCLE,
                format!(
                    "The active browser tab for this session just closed. Closed tab: {} ({})",
                    tab.title, tab.url
                ),
                Some(tab),
            );
        }
    }
}

impl Shared {
    /// Hands a system message to the model of a session whose run is going
    /// on: it is written as a row at the end of the turn and goes into the
    /// next request, the way a steering message does. `false`, and nothing
    /// happens, when no run is going on.
    fn post_system_message(
        &self,
        session_id: &str,
        kind: &str,
        content: String,
        closed_tab: Option<&session::TabRecord>,
    ) -> bool {
        let session = self
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(session_id)
            .cloned();
        let Some(session) = session else {
            return false;
        };
        let mut state = session.lock();
        if state.run.is_none()
            || (closed_tab.is_some()
                && state.record.model.provider == super::provider::CLAUDE_CLI_ID)
            || closed_tab.is_some_and(|tab| {
                !state.tab_scope_for_call().allows(
                    &tab.target_id,
                    tab.ownership == session::TabOwnership::Owned,
                )
            })
        {
            return false;
        }
        state.system_messages.push((kind.to_owned(), content));
        true
    }

    /// The agent settings of the account as they are now.
    pub fn agent_settings(&self) -> AgentSettings {
        self.settings
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get()
            .clone()
    }

    pub(super) fn turn_token_budget(&self) -> Option<std::num::NonZeroU32> {
        self.settings
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get()
            .turn_token_budget
    }

    /// The account layer of the permission settings.
    pub fn account_permission(&self) -> PermissionConfig {
        self.agent_settings().permission
    }

    /// Builds a fresh [`PermissionEvaluator`] reflecting the current live state
    /// of `session_id` if that session is loaded in memory.
    pub(super) fn live_permission_evaluator(
        &self,
        session_id: &str,
    ) -> Option<Arc<PermissionEvaluator>> {
        let session = self
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(session_id)
            .cloned()?;
        let (mode, cwd, session_layer, own_folder, parent_folder) = {
            let state = session.lock();
            let own_folder = state
                .settings
                .routine
                .as_ref()
                .and_then(|routine| prompt::routine_memory_dir(&self.account_root, &routine.id));
            let parent_folder = state
                .record
                .fork
                .as_ref()
                .zip(state.record.parent_id.as_deref())
                .and_then(|(fork, parent_id)| fork.parent_dir(&self.account_root, parent_id));
            (
                state.record.permission_mode,
                PathBuf::from(&state.record.cwd),
                state.record.permission.clone(),
                own_folder,
                parent_folder,
            )
        };
        let account_layer = self.account_permission();
        let mut evaluator = PermissionEvaluator::layered(
            mode,
            &FileRoots {
                account_root: self.account_root.clone(),
                data_dir: self.data_dir.clone(),
                session_dir: session.dir.clone(),
                cwd,
                downloads: self.known_folders.downloads.clone(),
                documents: self.known_folders.documents.clone(),
                own_folder,
            },
            &[&account_layer, &session_layer],
        );
        if let Some(parent_folder) = parent_folder {
            evaluator.protect_parent_folder(&parent_folder);
        }
        Some(Arc::new(evaluator))
    }

    /// Takes the tabs of a message into the tab table of its session
    /// (docs/CEF_R5_CONTEXT.md, 4.3): a tab that is not in the table joins
    /// it as a borrowed one, and a session without an active tab gets the
    /// tab as its `page`. With a browser host the table in its memory is
    /// the one that counts, and `session.json` follows it.
    pub(super) fn attach_tabs(&self, session_id: &str, state: &mut State, attached: &[Attachment]) {
        if state.record.model.provider == super::provider::CLAUDE_CLI_ID {
            // This transport binds the current input directly. Session-wide tab
            // watchers can report a title and URL outside the per-read approval.
            return;
        }
        let tabs: Vec<MessageTab> = attached
            .iter()
            .filter_map(|attachment| match attachment {
                Attachment::Tab(tab) => Some(MessageTab {
                    target_id: tab.target_id.clone(),
                    url: tab.url.clone(),
                    title: tab.name.clone(),
                }),
                _ => None,
            })
            .collect();
        if tabs.is_empty() {
            return;
        }
        let mut stored = StoredTabs {
            tabs: std::mem::take(&mut state.record.tabs),
            active: state.record.active_tab.take(),
        };
        match &self.browser {
            Some(browser) => stored = browser.attach_message_tabs(session_id, stored, &tabs),
            None => {
                stored.attach(&tabs);
            }
        }
        state.record.tabs = stored.tabs;
        state.record.active_tab = stored.active;
    }

    pub(super) fn sync_browser_tab_scope(&self, session_id: &str, state: &State) {
        if let Some(browser) = &self.browser {
            browser.sync_tab_scope(session_id, state.tab_scope(None));
        }
    }
}

fn tab_attachment(attachment: &Attachment) -> Option<&TabAttachment> {
    match attachment {
        Attachment::Tab(tab)
            if !tab.target_id.is_empty() && policy::allowed_agent_url(&tab.url) =>
        {
            Some(tab)
        }
        _ => None,
    }
}

/// Writes a user message as rows: what is attached to it in a
/// `user-message-metadata` row right before the user row
/// (docs/CEF_R5_CONTEXT.md, 1.1), and what the host added for the model as
/// `system-message` rows right after it (docs/CEF_CUTOVER.md, 2.2). Returns
/// the id of the user row.
pub(super) fn append_user_message(
    shared: &Shared,
    state: &mut State,
    now_ms: i64,
    content: Vec<ContentPart>,
    attached: Vec<Attachment>,
    mut notes: Vec<MessageNote>,
    metadata: Option<UserMetadata>,
) -> io::Result<u64> {
    // Skills the message or the open tab calls for are named to the model
    // right after it (docs/CEF_R7_SKILLS.md, 3).
    let skills = shared.skills.skills(Path::new(&state.record.cwd));
    let attached_tabs: Vec<_> = attached.iter().filter_map(tab_attachment).collect();
    let scope = if !attached_tabs.is_empty() {
        TabScope::Attached(
            attached_tabs
                .iter()
                .map(|tab| tab.target_id.clone())
                .collect(),
        )
    } else if metadata.as_ref().is_some_and(|metadata| metadata.steer) {
        state.tab_scope(None)
    } else {
        state.default_tab_scope(None)
    };
    let active = state
        .record
        .active_tab
        .as_ref()
        .and_then(|id| state.record.tabs.iter().find(|tab| &tab.target_id == id));
    let url = active
        .filter(|tab| {
            scope.allows(
                &tab.target_id,
                tab.ownership == session::TabOwnership::Owned,
            )
        })
        .and_then(|_| skills::current_url(state))
        .or_else(|| attached_tabs.first().map(|tab| tab.url.clone()));
    let text = skills::text_of(&content);
    notes.extend(skills::notice(&skills, &text, url.as_deref(), state));
    if !attached.is_empty() {
        let timestamp = state.stamp(now_ms);
        state.append(Row::UserMessageMetadata(UserMessageMetadataRow {
            timestamp,
            attachments: attached.into_iter().map(Into::into).collect(),
        }))?;
    }
    let timestamp = state.stamp(now_ms);
    let user_row = state.append(Row::User(UserRow {
        timestamp,
        content,
        metadata,
    }))?;
    for note in notes {
        let timestamp = state.stamp(now_ms);
        state.append(Row::SystemMessage(SystemMessageRow {
            subagent_done: None,
            routine_notification: None,
            timestamp,
            kind: note.kind,
            content: note.content,
        }))?;
    }
    Ok(user_row)
}

/// Writes an entry from the follow-up queue as either a user message or a
/// result from a routine. Only user messages can invoke skills.
pub(super) fn append_follow_up(
    shared: &Shared,
    session_id: &str,
    state: &mut State,
    now: i64,
    item: QueuedMessage,
) -> io::Result<u64> {
    if let Some(mark) = item.routine_notification {
        let timestamp = state.stamp(now);
        let row_id = state.append(Row::SystemMessage(SystemMessageRow {
            subagent_done: None,
            timestamp,
            kind: ROUTINE_NOTIFICATION_KIND.into(),
            content: joined_text(&item.content),
            routine_notification: Some(mark),
        }))?;
        state.transcript.sync()?;
        return Ok(row_id);
    }
    shared.attach_tabs(session_id, state, &item.attachments);
    let metadata = (!item.intake_id.is_empty()).then_some(UserMetadata {
        steer: false,
        steering_message_id: None,
        queued_intake_id: Some(item.intake_id),
    });
    let row_id = append_user_message(
        shared,
        state,
        now,
        item.content,
        item.attachments,
        item.notes,
        metadata,
    )?;
    state.transcript.sync()?;
    Ok(row_id)
}

/// The turn the transcript left open: the turn id and the run id of the
/// last lifecycle row, unless that row is an `end`.
fn open_turn(rows: &[StoredRow]) -> Option<(String, String)> {
    let last = rows.iter().rev().find_map(|stored| match &stored.row {
        Row::TurnLifecycle(row) => Some(row),
        _ => None,
    })?;
    (last.event != LifecycleEvent::End).then(|| (last.turn_id.clone(), last.run_id.clone()))
}

/// The text of the request the user stopped, when a new message comes to a
/// session whose last turn ended with a stopped answer or with none
/// (Naru runtime specification, 1.2, "interrupt steer"): the text of the
/// user messages of that turn, or of the nearest turn before it that has
/// one. `None` for any other session. What is returned cannot close the
/// tag it is put in, and is at most [`MAX_INTERRUPTED_REQUEST_CHARS`] long.
fn interrupted_request(state: &State) -> Option<String> {
    if state.record.status != SessionStatus::Interrupted {
        return None;
    }
    let is_start = |stored: &StoredRow| matches!(&stored.row, Row::TurnLifecycle(row) if row.event == LifecycleEvent::Start);
    let mut start = state.rows.iter().rposition(is_start)?;
    // Only the last turn says whether its answer was stopped: the answers
    // after its last user message.
    let last_turn = &state.rows[start..];
    let after_user = last_turn
        .iter()
        .rposition(|stored| matches!(stored.row, Row::User(_)))
        .map_or(0, |position| position + 1);
    let answer = last_turn[after_user..]
        .iter()
        .rev()
        .find_map(|stored| match &stored.row {
            Row::Assistant(row) => Some(row.stop_reason),
            _ => None,
        });
    if answer.is_some_and(|reason| reason != StopReason::Aborted) {
        return None;
    }
    let texts = loop {
        let end = state.rows[start..]
            .iter()
            .skip(1)
            .position(is_start)
            .map_or(state.rows.len(), |position| start + 1 + position);
        let texts: Vec<String> = state.rows[start..end]
            .iter()
            .filter_map(|stored| match &stored.row {
                Row::User(row) => Some(joined_text(&row.content)),
                _ => None,
            })
            .filter(|text| !text.trim().is_empty())
            .collect();
        if !texts.is_empty() {
            break texts;
        }
        start = state.rows[..start].iter().rposition(is_start)?;
    };
    let text = defuse_closing_tag(&texts.join("\n\n"));
    Some(text.chars().take(MAX_INTERRUPTED_REQUEST_CHARS).collect())
}

/// The text with every `</interrupted_request` (in any letter case) broken
/// up, so it cannot close the tag it is put in.
fn defuse_closing_tag(text: &str) -> String {
    const CLOSING: &str = "</interrupted_request";
    // ASCII lowercasing keeps every byte offset.
    let lower = text.to_ascii_lowercase();
    let mut cleaned = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = lower[at..].find(CLOSING) {
        let start = at + found;
        cleaned.push_str(&text[at..start]);
        cleaned.push_str("< /interrupted_request");
        at = start + CLOSING.len();
    }
    cleaned.push_str(&text[at..]);
    cleaned
}

/// What the model is told with a message that replaces a request the user
/// stopped.
fn interrupted_request_note(request: &str) -> String {
    format!(
        "This message replaces the request the user interrupted. The interrupted request is \
         given below only as context for understanding this message. Do not answer both \
         requests, neither separately nor merged: answer this message only.\n\
         <interrupted_request>\n{request}\n</interrupted_request>"
    )
}

fn add_interrupted_request_note(state: &State, message: &mut PreparedMessage) {
    if let Some(request) = interrupted_request(state) {
        message.notes.push(MessageNote {
            kind: INTERRUPTED_REQUEST_KIND.to_owned(),
            content: interrupted_request_note(&request),
        });
    }
}

#[derive(Default)]
pub(super) struct PendingCalls {
    pub calls: Vec<ToolCall>,
    pub hit_output_limit: bool,
    pub ambiguous_ids: bool,
}

// Only the current question can supply work to an interrupted run.
fn active_tool_message(rows: &[StoredRow]) -> Option<usize> {
    let last = rows.iter().rposition(|stored| match &stored.row {
        Row::Assistant(_) => true,
        Row::User(user) => !user.is_steer(),
        Row::TurnLifecycle(row) => matches!(row.event, LifecycleEvent::Start | LifecycleEvent::End),
        _ => false,
    })?;
    matches!(rows[last].row, Row::Assistant(_)).then_some(last)
}

pub(super) fn ambiguous_tool_call_ids(calls: &[ToolCall]) -> bool {
    let mut seen = HashSet::new();
    calls
        .iter()
        .any(|call| call.id.trim().is_empty() || !seen.insert(call.id.as_str()))
}

/// Unanswered calls and the finish reason that determines whether they
/// can execute. A complete-looking JSON argument can still be truncated.
pub(super) fn pending_calls(rows: &[StoredRow]) -> PendingCalls {
    let Some(position) = active_tool_message(rows) else {
        return PendingCalls::default();
    };
    let Row::Assistant(message) = &rows[position].row else {
        return PendingCalls::default();
    };
    if matches!(message.stop_reason, StopReason::Aborted | StopReason::Error) {
        return PendingCalls::default();
    }
    let calls = tool_calls(&message.content);
    if ambiguous_tool_call_ids(&calls) {
        return PendingCalls {
            ambiguous_ids: true,
            ..Default::default()
        };
    }
    let declared: HashMap<_, _> = calls
        .iter()
        .map(|c| (c.id.as_str(), c.name.as_str()))
        .collect();
    let mut answered = HashSet::new();
    for stored in &rows[position + 1..] {
        let Row::ToolResult(row) = &stored.row else {
            continue;
        };
        if declared.get(row.tool_call_id.as_str()).copied() != Some(row.tool_name.as_str())
            || !answered.insert(row.tool_call_id.as_str())
        {
            return PendingCalls {
                ambiguous_ids: true,
                ..Default::default()
            };
        }
    }
    PendingCalls {
        calls: calls
            .into_iter()
            .filter(|call| !answered.contains(call.id.as_str()))
            .collect(),
        hit_output_limit: message.stop_reason == StopReason::Length,
        ambiguous_ids: false,
    }
}

pub(super) fn take_owned_tab_targets(record: &mut session::SessionRecord) -> Vec<String> {
    let mut owned = Vec::new();
    record.tabs.retain(|tab| {
        if tab.ownership == session::TabOwnership::Owned {
            if !tab.target_id.is_empty() && !owned.contains(&tab.target_id) {
                owned.push(tab.target_id.clone());
            }
            false
        } else {
            true
        }
    });
    if record
        .active_tab
        .as_ref()
        .is_some_and(|id| !record.tabs.iter().any(|t| &t.target_id == id))
    {
        record.active_tab = record.tabs.first().map(|t| t.target_id.clone());
    }
    owned
}

/// Ends a session that waits for an answer while no run of it is going on
/// (the application was restarted since it asked): the question is
/// refused, the tool call that asked gets that as its result and the turn
/// is closed (docs/CEF_R4_PERMISSIONS.md, 3).
fn reject_waiting(state: &mut State, dir: &Path, reason: CancelReason, now_ms: i64) -> Option<Vec<String>> {
    if state.run.is_some() || state.record.status != SessionStatus::Suspended {
        return None;
    }
    let suspension = state.record.suspension.take()?;
    let (status, refusal) = match reason {
        CancelReason::Interrupt => (SessionStatus::Interrupted, INTERRUPTED_BY_USER),
        CancelReason::Abort => (SessionStatus::Aborted, SESSION_ABORTED),
    };
    let forwarded =
        suspension.kind == SuspensionKind::Approval && suspension.request.get("subagent").is_some();
    let text = if forwarded {
        gate::NOT_RUN_AFTER_RESTART
    } else if suspension.kind == SuspensionKind::Approval {
        APPROVAL_STOPPED
    } else {
        refusal
    };
    for call in pending_calls(&state.rows)
        .calls
        .into_iter()
        .filter(|call| forwarded || call.id == suspension.tool_call_id)
    {
        let timestamp = state.stamp(now_ms);
        let _ = state.append(Row::ToolResult(ToolResultRow {
            timestamp,
            tool_call_id: call.id,
            tool_name: call.name,
            content: vec![ContentPart::text(text)],
            details: Value::Null,
            is_error: true,
            timing: None,
        }));
    }
    if let Some((turn_id, run_id)) = open_turn(&state.rows) {
        let timestamp = state.stamp(now_ms);
        let _ = state.append(Row::TurnLifecycle(TurnLifecycleRow {
            timestamp,
            event: LifecycleEvent::End,
            turn_id,
            run_id,
            status: Some(status),
        }));
    }
    state.record.status = status;
    state.record.todos.clear();
    state.live_queue.clear();
    state.live_steering.clear();
    let owned_targets = take_owned_tab_targets(&mut state.record);
    let _ = state.save(dir, now_ms);
    Some(owned_targets)
}

/// Tells the run of a session to stop. What waits in memory for the loop is
/// dropped; what is stored in `session.json` stays.
fn stop_run(state: &mut State, reason: CancelReason) -> Accepted {
    let Some(run) = &state.run else {
        return Accepted::NotRunning;
    };
    run.cancel.cancel(reason);
    state.live_queue.clear();
    state.live_steering.clear();
    state.system_messages.clear();
    Accepted::Stopping
}

/// Stops what a session is doing: its run, or its wait for an answer when
/// no run is going on (the application was restarted since it asked).
fn stop_session(
    shared: &Shared,
    session: &Session,
    mut state: MutexGuard<'_, State>,
    reason: CancelReason,
    now_ms: i64,
) -> Accepted {
    let stopped = stop_run(&mut state, reason);
    let mut cleanup = None;
    if stopped == Accepted::NotRunning {
        if state.record.status == SessionStatus::Idle
            && !state.record.pending_subagent_events.is_empty()
        {
            // A delivery may be waiting for a free run slot. An explicit stop
            // postpones it until the user continues, including after restart.
            state.record.status = match reason {
                CancelReason::Interrupt => SessionStatus::Interrupted,
                CancelReason::Abort => SessionStatus::Aborted,
            };
            let _ = state.save(&session.dir, now_ms);
        } else {
            cleanup = reject_waiting(&mut state, &session.dir, reason, now_ms);
        }
    }
    drop(state);
    if let Some(owned_targets) = cleanup {
        if let Some(browser) = &shared.browser {
            browser.cleanup_owned_tabs(&session.id, owned_targets);
        }
    }
    // A call that waits for an answer wakes up at once.
    session.answered.notify_all();
    stopped
}

/// The text of a message as it is kept, when the message may be sent at
/// all: a message without text needs an attachment that is more than a tab.
fn clean_message(message: &MessageInput) -> Result<String, RuntimeError> {
    let text = message.text.trim();
    let carried = message
        .attachments
        .iter()
        .any(AttachmentInput::carries_a_message);
    if text.is_empty() && !carried {
        return Err(RuntimeError::Invalid("The message is empty.".into()));
    }
    if text.chars().count() > MAX_MESSAGE_CHARS {
        return Err(RuntimeError::Invalid(format!(
            "The message is longer than {MAX_MESSAGE_CHARS} characters."
        )));
    }
    if message.attachments.len() > MAX_ATTACHMENTS {
        return Err(RuntimeError::Attachment(AttachmentError::TooMany));
    }
    Ok(text.to_owned())
}

/// What `session.json` of every session folder says, by session id. A
/// folder whose file cannot be read is left out.
fn scan_sessions(account_root: &Path, now_ms: i64) -> HashMap<String, SessionOverview> {
    let mut found = HashMap::new();
    let Ok(entries) = std::fs::read_dir(session::sessions_root(account_root)) else {
        return found;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(session::id_of_folder) else {
            continue;
        };
        let Ok(mut record) = session::load(&entry.path()) else {
            continue;
        };
        if record.id != id {
            continue;
        }
        // The status reading the session would give it; the time of its
        // last change stays the stored one.
        let updated_at_ms = record.updated_at_ms;
        session::mark_interrupted_if_stale(&mut record, now_ms);
        record.updated_at_ms = updated_at_ms;
        found.insert(id.to_owned(), SessionOverview::of(&record));
    }
    found
}

/// The texts of the user and of the answers of a transcript, in lower
/// case, one to a line: what a search looks through.
fn searchable(rows: &[StoredRow]) -> String {
    let mut text = String::new();
    let mut line = |part: &str| {
        let part = part.trim();
        if !part.is_empty() {
            text.push_str(&part.to_lowercase());
            text.push('\n');
        }
    };
    for stored in rows {
        match &stored.row {
            Row::User(row) => {
                for part in &row.content {
                    if let ContentPart::Text { text } = part {
                        line(text);
                    }
                }
            }
            Row::Assistant(row) => {
                for part in &row.content {
                    if let AssistantContent::Text { text, .. } = part {
                        line(text);
                    }
                }
            }
            _ => {}
        }
    }
    text
}

fn last_assistant_content(rows: &[StoredRow]) -> Option<&[AssistantContent]> {
    rows.iter().rev().find_map(|stored| match &stored.row {
        Row::Assistant(row) => Some(row.content.as_slice()),
        _ => None,
    })
}

fn answer_parts(content: &[AssistantContent]) -> impl Iterator<Item = &str> {
    content.iter().filter_map(|part| match part {
        AssistantContent::Text { text, .. } => Some(text.as_str()),
        _ => None,
    })
}

/// The text parts of the last assistant message of a transcript, joined
/// with a blank line; `None` without text.
fn last_answer_text(rows: &[StoredRow]) -> Option<String> {
    let parts: Vec<&str> = answer_parts(last_assistant_content(rows)?)
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// The first 100 characters of the answer after whitespace is folded.
fn answer_preview(content: &[AssistantContent]) -> String {
    answer_parts(content)
        .flat_map(str::split_whitespace)
        .flat_map(|word| std::iter::once(' ').chain(word.chars()))
        .skip(1)
        .take(100)
        .collect()
}

/// The notes of a message as they are kept: one without a kind or without
/// a content says nothing and is left out.
fn clean_notes(notes: Vec<MessageNote>) -> Vec<MessageNote> {
    notes
        .into_iter()
        .filter(|note| !note.kind.trim().is_empty() && !note.content.trim().is_empty())
        .collect()
}

/// A user message that went through the preparation of its attachments.
pub(super) struct PreparedMessage {
    pub intake_id: String,
    pub from_queue: bool,
    pub text: String,
    pub attachments: Vec<Attachment>,
    pub notes: Vec<MessageNote>,
}

impl Runtime {
    /// Resolves a model provider adapter from the runtime's configured factory
    /// for single-turn host utilities (such as lossless full-page translation).
    pub(crate) fn provider_for(
        &self,
        model: &ModelRef,
    ) -> Result<Arc<dyn super::provider::Provider>, String> {
        self.shared.providers.provider(model)
    }
}

impl Runtime {
    pub fn new(options: RuntimeOptions) -> Self {
        let skills_root = options.account_root.clone();
        let mut extra_tools = options.extra_tools;
        if let Some(browser) = &options.browser {
            extra_tools.push(Arc::new(ReplTool::new(Arc::clone(browser))));
        }
        let runtime = Self {
            shared: Arc::new(Shared {
                settings: Mutex::new(SettingsStore::load(
                    &options.account_root,
                    options.clock.now_ms(),
                )),
                settings_version: AtomicU64::new(0),
                data_dir: options.data_dir,
                account_root: options.account_root,
                clock: options.clock,
                ids: options.ids,
                providers: options.providers,
                sink: options.sink,
                known_folders: options.known_folders,
                image_scaler: options.image_scaler,
                extra_tools,
                browser: options.browser,
                mcp: options.mcp,
                history: options.history,
                notice: options.notice,
                routine_notify: options.routine_notify,
                routine_update: options.routine_update,
                subagent: options.subagent,
                recall: options.recall,
                retry: options.retry,
                skills: SkillHost::new(&skills_root),
                max_concurrent_runs: options.max_concurrent_runs,
                steer_preempts: options.steer_preempts,
                sessions: Mutex::new(HashMap::new()),
                unread: Mutex::new(None),
                unread_use: Mutex::new(HashMap::new()),
                unread_previews: Mutex::new(HashMap::new()),
                loading: Mutex::new(()),
                active_runs: AtomicUsize::new(0),
                #[cfg(test)]
                edit_fault: Mutex::new(None),
                #[cfg(test)]
                branch_fault: Mutex::new(None),
                #[cfg(test)]
                steer_save_fault: AtomicBool::new(false),
                #[cfg(test)]
                follow_up_save_fault: AtomicBool::new(false),
                workers: Mutex::new(Vec::new()),
                closing: AtomicBool::new(false),
            }),
        };
        if let Some(browser) = &runtime.shared.browser {
            browser.set_notifier(Arc::new(RunNotifier(Arc::downgrade(&runtime.shared))));
        }
        runtime
    }

    pub fn account_root(&self) -> &Path {
        &self.shared.account_root
    }

    fn sessions(&self) -> MutexGuard<'_, HashMap<String, Arc<Session>>> {
        self.shared
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Makes the folder of a new session and its `session.json`.
    pub fn create_session(&self, new: NewSession) -> Result<SessionInfo, RuntimeError> {
        self.create_session_with_parent(new, None)
    }

    pub(crate) fn create_session_with_parent(
        &self,
        new: NewSession,
        parent: Option<(String, String)>,
    ) -> Result<SessionInfo, RuntimeError> {
        if !session::valid_id(&new.id) {
            return Err(RuntimeError::Invalid(
                "The session id is not a valid folder name.".into(),
            ));
        }
        let shared = &self.shared;
        let now = shared.clock.now_ms();
        let (parent_id, cwd) = match parent {
            Some((id, cwd)) => (Some(id), cwd),
            None => {
                let cwd = session::cwd_for(&shared.account_root, new.project_id.as_deref())?;
                (None, cwd.to_string_lossy().into_owned())
            }
        };
        // The mode that was asked for, else the default of the account
        // (docs/CEF_R4_PERMISSIONS.md, 1).
        let defaults = shared.agent_settings();
        let permission_mode = new
            .permission_mode
            .unwrap_or(defaults.default_permission_mode);
        let record = SessionRecord {
            version: session::VERSION,
            id: new.id.clone(),
            status: SessionStatus::Idle,
            permission_mode,
            cwd,
            parent_id,
            side_chat_parent_id: None,
            side_chat_system_shared: None,
            routine_id: new.routine_id,
            final_confirm: new.final_confirm,
            permission: new.permission,
            model: new.model,
            // A new conversation starts from the account default.
            thinking_level: defaults.default_thinking_level,
            fast_mode: defaults.default_fast_mode,
            tool_state: ToolState::default(),
            system_prompt: String::new(),
            prompt_signature: String::new(),
            fork: None,
            todos: Vec::new(),
            queued_messages: Vec::new(),
            steering_messages: Vec::new(),
            pending_subagent_events: Vec::new(),
            tabs: Vec::new(),
            active_tab: None,
            suspension: None,
            pending_execution: None,
            resume_attempts: 0,
            imported: None,
            transcript_revision: 0,
            branched_from: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        let date = session::local_date(now, shared.clock.zone(now).offset_ms);
        let _loading = shared.loading.lock().unwrap_or_else(|e| e.into_inner());
        if self.sessions().contains_key(&new.id)
            || session::find_dir(&shared.account_root, &new.id)?.is_some()
        {
            return Err(RuntimeError::Invalid(
                "A session with this id exists already.".into(),
            ));
        }
        let dir = session::create_dir(&shared.account_root, &date, &record)?;
        let loaded = Transcript::open(&dir.join(transcript::FILE_NAME))?;
        let state = State::new(record, loaded.transcript, loaded.rows);
        let session = Session::new(&new.id, dir.clone(), state);
        self.sessions().insert(new.id.clone(), session);
        Ok(SessionInfo {
            folder: session::folder_name(&date, &new.id),
            id: new.id,
            dir,
        })
    }

    /// Copies the context of an in-flight spawn into its freshly made child.
    pub(crate) fn seed_subagent_fork(
        &self,
        parent_id: &str,
        child_id: &str,
        call_id: &str,
    ) -> Result<(), RuntimeError> {
        if parent_id == child_id {
            return Err(RuntimeError::Invalid(
                "A session cannot fork into itself.".into(),
            ));
        }
        let parent = self.session(parent_id, None)?;
        let child = self.session(child_id, None)?;
        let invalid_call =
            || RuntimeError::Invalid("The parent is not making this subagent call.".into());
        let parent_folder = parent
            .dir
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| session::id_of_folder(name) == Some(parent_id))
            .ok_or_else(invalid_call)?
            .to_owned();

        let now = self.shared.clock.now_ms();
        let (prompt, prefix, timestamp, scope) = {
            let state = parent.lock();
            if state.editing
                || state.delete_on_end
                || state
                    .run
                    .as_ref()
                    .is_none_or(|run| run.cancel.is_cancelled())
                || (state.record.parent_id.is_some() && state.record.routine_id.is_none())
            {
                return Err(invalid_call());
            }
            let pending = pending_calls(&state.rows);
            if pending.hit_output_limit
                || !pending
                    .calls
                    .iter()
                    .any(|call| call.id == call_id && call.name == subagent::NAME)
            {
                return Err(invalid_call());
            }
            let (row_id, prompt) = state.fork_prompt.as_ref().ok_or_else(invalid_call)?;
            let at = state
                .rows
                .binary_search_by_key(row_id, |stored| stored.id)
                .map_err(|_| invalid_call())?;
            if !matches!(&state.rows[at].row, Row::Assistant(row) if row.content.iter().any(
                |part| matches!(part, AssistantContent::ToolCall { id, name, .. }
                    if id == call_id && name == subagent::NAME)
            )) {
                return Err(invalid_call());
            }
            let scope = (
                state.record.cwd.clone(),
                state.record.permission_mode,
                state.record.permission.clone(),
                state.record.final_confirm,
                state.record.tool_state.loaded_mcp_tools.clone(),
            );
            (
                prompt.clone(),
                state.rows[..at].to_vec(),
                now.max(state.last_stamp.saturating_add(1)),
                scope,
            )
        };
        let history = fork_self::history(
            &prefix,
            timestamp,
            fork_self::INSTRUCTIONS_KIND,
            fork_self::INSTRUCTIONS,
        )?;
        let mut state = child.lock();
        if state.record.parent_id.as_deref() != Some(parent_id)
            || state.record.routine_id.is_some()
            || state.record.status != SessionStatus::Idle
            || state.record.fork.is_some()
            || state.run.is_some()
            || state.editing
            || state.transcript.end() != 0
            || !state.record.queued_messages.is_empty()
            || !state.record.steering_messages.is_empty()
        {
            return Err(RuntimeError::Invalid(
                "Only a new child of the parent can inherit a fork.".into(),
            ));
        }

        let (cwd, permission_mode, permission, final_confirm, loaded) = scope;
        let mut record = state.record.clone();
        record.cwd = cwd;
        record.permission_mode = permission_mode;
        record.permission = permission;
        record.final_confirm = final_confirm;
        record.model = prompt.model.clone();
        record.tool_state.loaded_mcp_tools = loaded
            .into_iter()
            .filter(|name| prompt.tool(name).is_some())
            .collect();
        record.fork = Some(ForkState {
            parent_folder,
            prompt,
        });
        record.updated_at_ms = now;

        let loaded = history.install(&parent.dir, &child.dir, &state.record, &record)?;
        state.adopt(State::new(record, loaded.transcript, loaded.rows));
        Ok(())
    }

    /// Gives a new side chat its own copy of the parent's settled context.
    /// The snapshot is taken just before the host sends the first message.
    pub(crate) fn seed_side_chat(
        &self,
        parent_id: &str,
        child_id: &str,
    ) -> Result<(), RuntimeError> {
        if parent_id == child_id {
            return Err(RuntimeError::Invalid(
                "A side chat must be a separate session.".into(),
            ));
        }
        let parent = self.session(parent_id, None)?;
        let child = self.session(child_id, None)?;
        let now = self.shared.clock.now_ms();
        let (rows, timestamp, origin) = {
            let state = parent.lock();
            if state.editing {
                return Err(RuntimeError::Busy);
            }
            if state.delete_on_end
                || state.record.parent_id.is_some()
                || state.record.routine_id.is_some()
                || state.record.side_chat_parent_id.is_some()
            {
                return Err(RuntimeError::Invalid(
                    "Only a regular conversation can start a side chat.".into(),
                ));
            }
            (
                state.rows.clone(),
                now.max(state.last_stamp.saturating_add(1)),
                state.record.clone(),
            )
        };
        let history = fork_self::history(
            &side_chat::settled_history(&rows),
            timestamp,
            side_chat::INSTRUCTIONS_KIND,
            side_chat::INSTRUCTIONS,
        )?;
        let mut state = child.lock();
        if state.record.parent_id.is_some()
            || state.record.routine_id.is_some()
            || state.record.side_chat_parent_id.is_some()
            || state.record.status != SessionStatus::Idle
            || state.run.is_some()
            || state.editing
            || state.transcript.end() != 0
            || !state.record.queued_messages.is_empty()
            || !state.record.steering_messages.is_empty()
        {
            return Err(RuntimeError::Invalid(
                "Only a new session can become a side chat.".into(),
            ));
        }

        let mut record = state.record.clone();
        record.cwd = origin.cwd;
        record.model = origin.model;
        record.thinking_level = origin.thinking_level;
        record.fast_mode = origin.fast_mode;
        record.permission_mode = origin.permission_mode;
        record.permission = origin.permission;
        record.final_confirm = origin.final_confirm;
        record.tool_state.loaded_mcp_tools = origin.tool_state.loaded_mcp_tools;
        record.side_chat_parent_id = Some(parent_id.to_owned());
        let (shared, _) = super::prompt::split(&origin.system_prompt);
        record.side_chat_system_shared = (!shared.is_empty()).then(|| shared.to_owned());
        record.updated_at_ms = now;

        let loaded = history.install(&parent.dir, &child.dir, &state.record, &record)?;
        state.adopt(State::new(record, loaded.transcript, loaded.rows));
        Ok(())
    }

    /// The session, read from the disk when this is its first use. A
    /// session that was running when the application last stopped is
    /// `interrupted` from then on; one that waits for an answer of the
    /// user goes on waiting.
    pub(super) fn session(
        &self,
        id: &str,
        folder: Option<&str>,
    ) -> Result<Arc<Session>, RuntimeError> {
        self.load_session(id, folder, false)
    }

    /// [`Self::session`]. With `keep_running` a session that was `running`
    /// stays so: the start of the application takes it up again.
    fn load_session(
        &self,
        id: &str,
        folder: Option<&str>,
        keep_running: bool,
    ) -> Result<Arc<Session>, RuntimeError> {
        if let Some(session) = self.sessions().get(id) {
            return Ok(Arc::clone(session));
        }
        let shared = &self.shared;
        let _loading = shared.loading.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = self.sessions().get(id) {
            return Ok(Arc::clone(session));
        }
        let named = folder
            .filter(|name| session::id_of_folder(name) == Some(id))
            .map(|name| session::sessions_root(&shared.account_root).join(name))
            .filter(|dir| dir.is_dir());
        let dir = match named {
            Some(dir) => dir,
            None => session::find_dir(&shared.account_root, id)?.ok_or(RuntimeError::NotFound)?,
        };
        let mut record = session::load(&dir)?;
        if record.id != id {
            return Err(RuntimeError::Invalid(
                "The session folder belongs to another session.".into(),
            ));
        }
        let loaded = Transcript::open(&dir.join(transcript::FILE_NAME))?;
        let now = shared.clock.now_ms();
        let keep = keep_running && record.status == SessionStatus::Running;
        let mut changed = !keep && session::mark_interrupted_if_stale(&mut record, now);
        if changed {
            // A session that ends has no todo list left.
            record.todos.clear();
        }
        // A steering message whose row was written before the application
        // stopped is not sent again.
        let written: HashSet<&str> = loaded
            .rows
            .iter()
            .filter_map(|stored| match &stored.row {
                Row::Steering(row) => Some(row.steering_id.as_str()),
                _ => None,
            })
            .collect();
        let before = record.steering_messages.len();
        record
            .steering_messages
            .retain(|item| !written.contains(item.id.as_str()));
        changed |= record.steering_messages.len() != before;
        // S5-E1: A queued follow-up or routine notification whose row reached
        // `messages.jsonl` before `session.json` was updated must not replay.
        let written_intakes: HashSet<&str> = loaded
            .rows
            .iter()
            .filter_map(|stored| match &stored.row {
                Row::User(row) => row
                    .metadata
                    .as_ref()
                    .and_then(|meta| meta.queued_intake_id.as_deref()),
                _ => None,
            })
            .collect();
        let written_routines: HashSet<&str> = loaded
            .rows
            .iter()
            .filter_map(|stored| match &stored.row {
                Row::SystemMessage(row) => row
                    .routine_notification
                    .as_ref()
                    .map(|mark| mark.run_conversation_id.as_str()),
                _ => None,
            })
            .collect();
        let mut legacy_users: HashMap<(i64, String), usize> = HashMap::new();
        for stored in &loaded.rows {
            if let Row::User(row) = &stored.row {
                let has_intake = row
                    .metadata
                    .as_ref()
                    .and_then(|meta| meta.queued_intake_id.as_deref())
                    .is_some();
                if !row.is_steer() && !has_intake {
                    *legacy_users
                        .entry((row.timestamp, joined_text(&row.content)))
                        .or_insert(0) += 1;
                }
            }
        }
        let before = record.queued_messages.len();
        record.queued_messages.retain(|item| {
            if let Some(mark) = &item.routine_notification {
                return !written_routines.contains(mark.run_conversation_id.as_str());
            }
            if !item.intake_id.is_empty() {
                return !written_intakes.contains(item.intake_id.as_str());
            }
            let key = (item.timestamp, joined_text(&item.content));
            if let Some(remaining) = legacy_users.get_mut(&key) {
                if *remaining > 0 {
                    *remaining -= 1;
                    return false;
                }
            }
            true
        });
        changed |= record.queued_messages.len() != before;
        // The JSONL append can reach disk before the queue removal does.
        let before = record.pending_subagent_events.len();
        record.pending_subagent_events.retain(|event| {
            !loaded.rows.iter().any(|stored| {
                matches!(&stored.row, Row::SystemMessage(row)
                    if row.subagent_done.as_ref().is_some_and(|done| done.same_event(&event.done)))
            })
        });
        changed |= record.pending_subagent_events.len() != before;
        if changed {
            session::save(&dir, &record)?;
        }
        let state = State::new(record, loaded.transcript, loaded.rows);
        state
            .session_seq
            .store(session::load_session_seq(&dir), Ordering::Release);
        let session = Session::new(id, dir, state);
        self.sessions().insert(id.to_owned(), Arc::clone(&session));
        self.forget_unread(id);
        Ok(session)
    }

    /// Reads a session that exists. `folder` is the name of its folder when
    /// the host knows it; otherwise the folder is looked for.
    pub fn open_session(
        &self,
        id: &str,
        folder: Option<&str>,
    ) -> Result<SessionInfo, RuntimeError> {
        let session = self.session(id, folder)?;
        Ok(SessionInfo {
            id: id.to_owned(),
            folder: session
                .dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            dir: session.dir.clone(),
        })
    }

    /// Takes up the sessions that were `running` when the application last
    /// closed (docs/CEF_R9_SESSIONS.md, 5): each goes on in its open turn,
    /// the oldest first, within the limit of runs; one that cannot start
    /// because of the limit is `interrupted`. A session that was resumed
    /// three times already is `errored` instead. Only `session.json` of
    /// the sessions on the disk is read; a transcript is read for the
    /// sessions that go on. Sessions the host does not want (`settings_for`
    /// gives `None`: it knows nothing of them) and
    /// sessions that wait for an answer are left as they are; so are all
    /// when the setting `resume_after_restart` is off, and a session that
    /// was not written to for a day ([`session::RESUME_WINDOW_MS`]).
    /// Returns the ids of the sessions whose run was started.
    pub fn resume_after_restart(
        &self,
        settings_for: &dyn Fn(&str) -> Option<SessionSettings>,
    ) -> Vec<String> {
        let shared = &self.shared;
        if shared.closing.load(Ordering::Acquire) || !shared.agent_settings().resume_after_restart {
            return Vec::new();
        }
        let Ok(entries) = fs::read_dir(session::sessions_root(&shared.account_root)) else {
            return Vec::new();
        };
        let now = shared.clock.now_ms();
        let mut found: Vec<(i64, String, String)> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(id) = session::id_of_folder(name) else {
                continue;
            };
            let Ok(record) = session::load(&entry.path()) else {
                continue;
            };
            if record.id == id
                && (record.parent_id.is_none() || record.routine_id.is_some())
                && (record.status == SessionStatus::Running
                    || (record.status == SessionStatus::Idle
                        && !record.pending_subagent_events.is_empty()))
                && now.saturating_sub(record.updated_at_ms) <= session::RESUME_WINDOW_MS
            {
                found.push((record.created_at_ms, id.to_owned(), name.to_owned()));
            }
        }
        found.sort();
        let mut started = Vec::new();
        for (_, id, folder) in found {
            if shared.closing.load(Ordering::Acquire) {
                break;
            }
            let Some(settings) = settings_for(&id) else {
                continue;
            };
            let Ok(session) = self.load_session(&id, Some(&folder), true) else {
                continue;
            };
            if self.take_up(&session, settings) {
                started.push(id);
            }
        }
        started
    }

    pub(crate) fn has_recent_subagent_wake(&self, record: &SessionRecord) -> bool {
        record.status == SessionStatus::Idle
            && !record.pending_subagent_events.is_empty()
            && self
                .shared
                .clock
                .now_ms()
                .saturating_sub(record.updated_at_ms)
                <= session::RESUME_WINDOW_MS
    }

    /// One session of [`Self::resume_after_restart`]. Whether its run
    /// started.
    fn take_up(&self, session: &Arc<Session>, settings: SessionSettings) -> bool {
        let now = self.shared.clock.now_ms();
        let mut state = session.lock();
        if state.run.is_some() {
            return false;
        }
        if state.record.status == SessionStatus::Idle
            && !state.record.pending_subagent_events.is_empty()
        {
            state.settings = settings;
            return self.start_run(session, state, Initial::Continue).is_ok();
        }
        if state.record.status != SessionStatus::Running {
            return false;
        }
        if state.record.resume_attempts >= session::MAX_RESUME_ATTEMPTS {
            let owned_targets = self.give_up(&mut state, &session.dir, now);
            drop(state);
            if let Some(browser) = &self.shared.browser {
                browser.cleanup_owned_tabs(&session.id, owned_targets);
            }
            return false;
        }
        state.settings = settings;
        state.record.resume_attempts += 1;
        // The messages that waited are sent when the run is done, as they
        // are in any run.
        let stamps: Vec<i64> = state
            .record
            .queued_messages
            .iter()
            .map(|item| item.timestamp)
            .collect();
        state.live_queue.extend(stamps);
        if self.start_run(session, state, Initial::Restart).is_ok() {
            return true;
        }
        // Not taken up (the limit of runs, say): it is stopped as it
        // would have been before.
        let mut state = session.lock();
        if state.run.is_none() && state.record.status == SessionStatus::Running {
            state.record.resume_attempts = state.record.resume_attempts.saturating_sub(1);
            state.live_queue.clear();
            state.live_steering.clear();
            session::mark_interrupted_if_stale(&mut state.record, now);
            state.record.todos.clear();
            let _ = state.save(&session.dir, now);
        }
        false
    }

    /// The session was taken up three times and did not get anywhere: it
    /// is `errored`, its turn is closed.
    fn give_up(&self, state: &mut State, dir: &Path, now_ms: i64) -> Vec<String> {
        if let Some((turn_id, run_id)) = open_turn(&state.rows) {
            let timestamp = state.stamp(now_ms);
            let _ = state.append(Row::TurnLifecycle(TurnLifecycleRow {
                timestamp,
                event: LifecycleEvent::End,
                turn_id,
                run_id,
                status: Some(SessionStatus::Errored),
            }));
        }
        state.record.status = SessionStatus::Errored;
        state.record.todos.clear();
        state.record.suspension = None;
        state.error = Some(RESUME_GIVEN_UP.to_owned());
        state.live_queue.clear();
        let owned_targets = take_owned_tab_targets(&mut state.record);
        let _ = state.save(dir, now_ms);
        owned_targets
    }

    /// Deletes a session with its folder. A run that is going on is
    /// aborted first and removes the folder when it has ended. Nothing but
    /// the folder of this session directly below `sessions` is deleted.
    pub fn delete_session(&self, id: &str, folder: Option<&str>) -> Result<(), RuntimeError> {
        let shared = &self.shared;
        // The hidden context goes away and the tabs the agent opened close.
        if let Some(browser) = &shared.browser {
            browser.close_session(id, true);
        }
        // The connections to the MCP servers of the conversation close.
        if let Some(mcp) = &shared.mcp {
            mcp.close_conversation(id);
        }
        let loaded = self.sessions().remove(id);
        self.forget_unread(id);
        let dir = match loaded {
            Some(session) => {
                let mut state = session.lock();
                if stop_run(&mut state, CancelReason::Abort) == Accepted::Stopping {
                    state.delete_on_end = true;
                    drop(state);
                    // A call that waits for an answer of the user ends now.
                    session.answered.notify_all();
                    return Ok(());
                }
                session.dir.clone()
            }
            None => {
                let named = folder
                    .filter(|name| session::id_of_folder(name) == Some(id))
                    .map(|name| session::sessions_root(&shared.account_root).join(name));
                match named {
                    Some(dir) => dir,
                    None => match session::find_dir(&shared.account_root, id)? {
                        Some(dir) => dir,
                        None => return Ok(()),
                    },
                }
            }
        };
        session::delete_dir(&shared.account_root, &dir, id)?;
        Ok(())
    }

    /// Checks the session before the shell saves a new provider selection.
    #[cfg(windows)]
    pub(crate) fn check_provider_change(
        &self,
        id: &str,
        provider: &str,
    ) -> Result<(), RuntimeError> {
        self.session(id, None)?
            .lock()
            .check_provider_change(provider)
    }

    /// Sets the model of the next model call and what the prompt is told
    /// about the project.
    pub fn configure(
        &self,
        id: &str,
        model: ModelRef,
        settings: SessionSettings,
    ) -> Result<(), RuntimeError> {
        let session = self.session(id, None)?;
        let mut state = session.lock();
        if state.record.model.provider == super::provider::CLAUDE_CLI_ID
            || model.provider == super::provider::CLAUDE_CLI_ID
        {
            state.check_provider_change(&model.provider)?;
        }
        if state.record.fork.is_none() && state.record.model != model {
            let previous = std::mem::replace(&mut state.record.model, model);
            let previous_time = state.record.updated_at_ms;
            let now = self.shared.clock.now_ms();
            if let Err(error) = state.save(&session.dir, now) {
                state.record.model = previous;
                state.record.updated_at_ms = previous_time;
                return Err(error.into());
            }
        }
        // The folder a routine run may write is part of what the evaluator
        // was built from.
        if state.settings.routine != settings.routine {
            state.permission_version += 1;
        }
        state.settings = settings;
        Ok(())
    }

    /// Attaches or clears the real-time [`ChildPermissionCeiling`] hook for a
    /// child session. Survives subsequent [`Runtime::configure`] updates.
    pub fn set_child_permission_ceiling(
        &self,
        id: &str,
        ceiling: Option<ChildPermissionCeiling>,
    ) -> Result<(), RuntimeError> {
        let session = self.session(id, None)?;
        let mut state = session.lock();
        state.child_permission_ceiling = ceiling;
        state.permission_version = state.permission_version.saturating_add(1);
        Ok(())
    }

    /// Returns the currently bound [`ChildPermissionCeiling`] of `id`, if any.
    pub fn child_permission_ceiling(&self, id: &str) -> Option<ChildPermissionCeiling> {
        let session = self.session(id, None).ok()?;
        let state = session.lock();
        state.child_permission_ceiling.clone()
    }

    /// Builds and returns the current live [`PermissionEvaluator`] of `id`
    /// (loading the session from disk if needed).
    pub fn live_permission_evaluator(&self, id: &str) -> Option<Arc<PermissionEvaluator>> {
        let _ = self.session(id, None).ok()?;
        self.shared.live_permission_evaluator(id)
    }

    /// Changes the permission mode. Only while no run is going on.
    pub fn set_permission_mode(&self, id: &str, mode: PermissionMode) -> Result<(), RuntimeError> {
        self.update_session(id, Some(mode), None)
    }

    /// Changes the permission mode and whether the session asks before an
    /// action that cannot be taken back; what is not given stays. Only
    /// while the session is idle: not during a run and not while it waits
    /// for an answer.
    pub fn update_session(
        &self,
        id: &str,
        permission_mode: Option<PermissionMode>,
        final_confirm: Option<bool>,
    ) -> Result<(), RuntimeError> {
        let session = self.session(id, None)?;
        let mut state = session.lock();
        if state.run.is_some() || !state.record.status.is_terminal() {
            return Err(RuntimeError::Busy);
        }
        let mode = permission_mode.unwrap_or(state.record.permission_mode);
        let confirm = final_confirm.unwrap_or(state.record.final_confirm);
        if state.record.permission_mode != mode || state.record.final_confirm != confirm {
            state.record.permission_mode = mode;
            state.record.final_confirm = confirm;
            state.permission_version += 1;
            let now = self.shared.clock.now_ms();
            state.save(&session.dir, now)?;
        }
        Ok(())
    }

    /// Changes the options of the model of the session (the level of
    /// thinking, the faster tier); what is not given stays. Also while a
    /// run goes on: the run is not restarted, the next model call has the
    /// new values.
    pub fn update_model_options(&self, id: &str, patch: OptionsPatch) -> Result<(), RuntimeError> {
        let session = self.session(id, None)?;
        let mut state = session.lock();
        let level = patch.thinking_level.unwrap_or(state.record.thinking_level);
        let fast = patch.fast_mode.unwrap_or(state.record.fast_mode);
        if state.record.thinking_level != level || state.record.fast_mode != fast {
            state.record.thinking_level = level;
            state.record.fast_mode = fast;
            let now = self.shared.clock.now_ms();
            state.save(&session.dir, now)?;
        }
        Ok(())
    }

    /// The answer of the user to what a session waits with
    /// (docs/CEF_R4_PERMISSIONS.md, 3 and 8). It is stored with the
    /// suspension, "do not ask again" is put into the permission settings
    /// of the session, and the tool call that asked goes on. When no call
    /// waits in memory (the application was restarted since), a run takes
    /// the call up again.
    pub fn resolve_suspension(
        &self,
        id: &str,
        suspension_id: &str,
        response: &Value,
    ) -> Result<(), RuntimeError> {
        let session = self.session(id, None)?;
        let shared = &self.shared;
        if shared.closing.load(Ordering::Acquire) {
            return Err(RuntimeError::Closing);
        }
        let mut state = session.lock();
        let now = shared.clock.now_ms();
        let waiting = state
            .record
            .suspension
            .as_ref()
            .filter(|suspension| !suspension.is_resolved() && suspension.id == suspension_id);
        let Some(waiting) = waiting else {
            return Err(RuntimeError::NotWaiting);
        };
        let mut response =
            gate::check_response(waiting, response).map_err(RuntimeError::Invalid)?;
        let mut may_remember = true;
        if state.record.model.provider == super::provider::CLAUDE_CLI_ID
            && waiting.kind == SuspensionKind::Approval
        {
            if state.run.is_some() && response["verdict"] == "allow" && !state.live_cli_approval() {
                return Err(RuntimeError::ToolApprovalUnavailable);
            }
            may_remember = false;
            response["always"] = Value::Bool(false);
        }
        if state.run.is_none() {
            let index = active_tool_message(&state.rows).ok_or(RuntimeError::NotWaiting)?;
            let stored = &state.rows[index];
            let Row::Assistant(message) = &stored.row else {
                return Err(RuntimeError::NotWaiting);
            };
            let pending = pending_calls(&state.rows);
            if waiting.assistant_row.is_some_and(|row| row != stored.id)
                || message.provider != state.record.model.provider
                || !matches!(
                    message.stop_reason,
                    StopReason::ToolUse | StopReason::Length
                )
                || pending.ambiguous_ids
                || !tool_calls(&message.content)
                    .iter()
                    .any(|call| call.id == waiting.tool_call_id)
            {
                return Err(RuntimeError::NotWaiting);
            }
            let unanswered = pending
                .calls
                .iter()
                .any(|call| call.id == waiting.tool_call_id);
            let text_only = state.record.model.provider == super::provider::CLAUDE_CLI_ID;
            may_remember = unanswered && !pending.hit_output_limit && !text_only;
            if text_only
                && unanswered
                && !pending.hit_output_limit
                && waiting.kind == SuspensionKind::Approval
                && response["verdict"] == "allow"
            {
                return Err(RuntimeError::ToolApprovalUnavailable);
            }
        }
        let before = (
            state.record.suspension.clone(),
            state.record.permission.clone(),
        );
        let waiting = waiting.clone();
        if may_remember && gate::remember(&mut state.record.permission, &waiting, &response) {
            state.permission_version += 1;
        }
        let assistant_row = state.last_assistant_row_id();
        if let Some(suspension) = state.record.suspension.as_mut() {
            // An unanswered question from an older version is still awaiting
            // its first decision. Bind that decision to the current message.
            if suspension.assistant_row.is_none() {
                suspension.assistant_row = assistant_row;
            }
            suspension.response = Some(response);
            suspension.resolved_at_ms = Some(now);
        }
        if state.run.is_some() {
            state.record.status = SessionStatus::Running;
            if let Err(error) = state.save(&session.dir, now) {
                (state.record.suspension, state.record.permission) = before;
                state.record.status = SessionStatus::Suspended;
                return Err(error.into());
            }
            let _ = session.next_session_seq_persisted();
            drop(state);
            session.answered.notify_all();
            return Ok(());
        }
        // Nothing waits in memory: a run goes on from the stored call.
        match self.start_run(&session, state, Initial::Resume) {
            Ok(_) => Ok(()),
            Err(error) => {
                let mut state = session.lock();
                if state.run.is_none() && state.record.status == SessionStatus::Suspended {
                    (state.record.suspension, state.record.permission) = before;
                    let _ = state.save(&session.dir, now);
                }
                Err(error)
            }
        }
    }

    /// Whether a session waits for an answer of the user, by `session.json`
    /// alone when the session was not read yet: a host asks this at its
    /// start, to read the sessions that still have a question open (their
    /// transcripts are not read for the others).
    pub fn waits_for_answer(&self, id: &str, folder: Option<&str>) -> bool {
        self.session_record(id, folder).is_some_and(|record| {
            record.status == SessionStatus::Suspended
                && record
                    .suspension
                    .as_ref()
                    .is_some_and(|suspension| !suspension.is_resolved())
        })
    }

    /// A child inherits the live permission gate of the session that starts it.
    pub(crate) fn can_ask_for_permission(&self, id: &str) -> bool {
        let loaded = self.sessions().get(id).cloned();
        loaded.is_some_and(|session| {
            runloop::tool_conditions(&session.lock()).can_ask_for_permission()
        })
    }

    /// Only a live child waiting in this exact approval can receive a forwarded answer.
    pub(crate) fn pending_child_approval(
        &self,
        id: &str,
        request_id: &str,
    ) -> Option<(String, session::Suspension)> {
        let session = self.sessions().get(id).cloned()?;
        let state = session.lock();
        let run = state.run.as_ref()?;
        let pending = state.record.suspension.as_ref()?;
        (state.record.parent_id.is_some()
            && state.record.status == SessionStatus::Suspended
            && !run.cancel.is_cancelled()
            && pending.kind == SuspensionKind::Approval
            && pending.id == request_id
            && !pending.is_resolved())
        .then(|| (run.run_id.clone(), pending.clone()))
    }

    /// Reads session metadata without opening its transcript or changing its status.
    pub(crate) fn session_record(&self, id: &str, folder: Option<&str>) -> Option<SessionRecord> {
        if let Some(session) = self.sessions().get(id) {
            return Some(session.lock().record.clone());
        }
        let root = session::sessions_root(&self.shared.account_root);
        let dir = folder
            .filter(|name| session::id_of_folder(name) == Some(id))
            .map(|name| root.join(name))
            .filter(|dir| dir.is_dir())
            .or_else(|| {
                session::find_dir(&self.shared.account_root, id)
                    .ok()
                    .flatten()
            });
        dir.and_then(|dir| session::load(&dir).ok())
            .filter(|record| record.id == id)
    }

    /// The sessions in memory that wait for an answer of the user, the one
    /// that waits longest first.
    pub fn waiting(&self) -> Vec<Waiting> {
        let sessions: Vec<Arc<Session>> = self.sessions().values().cloned().collect();
        let mut waiting: Vec<Waiting> = sessions
            .iter()
            .filter_map(|session| {
                let state = session.lock();
                let suspension = state.record.suspension.as_ref()?;
                (state.record.status == SessionStatus::Suspended && !suspension.is_resolved()).then(
                    || Waiting {
                        session_id: session.id.clone(),
                        suspension_id: suspension.id.clone(),
                        kind: suspension.kind,
                        created_at_ms: suspension.created_at_ms,
                    },
                )
            })
            .collect();
        waiting.sort_by(|left, right| {
            (left.created_at_ms, &left.session_id).cmp(&(right.created_at_ms, &right.session_id))
        });
        waiting
    }

    /// Every session of the account: its status, what it waits for the
    /// user with and when it last changed (docs/CEF_CUTOVER.md, 2.2), in
    /// the order of their ids. A session that was not read yet is taken
    /// from its `session.json` alone, which is read once: such a session
    /// does not change before it is read, and its transcript is not
    /// touched for this. One that was `running` when the application last
    /// stopped counts as `interrupted`, as reading it would make it.
    pub fn overview(&self) -> Vec<SessionOverview> {
        let shared = &self.shared;
        // What was not read first: a session that is read in between is
        // then in both, and its state in memory is the one that counts.
        let mut all = shared
            .unread
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_or_insert_with(|| scan_sessions(&shared.account_root, shared.clock.now_ms()))
            .clone();
        let loaded: Vec<Arc<Session>> = self.sessions().values().cloned().collect();
        for session in loaded {
            let overview = session.lock().overview();
            all.insert(session.id.clone(), overview);
        }
        let mut list: Vec<SessionOverview> = all.into_values().collect();
        list.sort_by(|left, right| left.id.cmp(&right.id));
        list
    }

    pub(crate) fn session_overview(&self, id: &str) -> Option<SessionOverview> {
        let loaded = self.sessions().get(id).cloned();
        if let Some(session) = loaded {
            return Some(session.lock().overview());
        }
        let shared = &self.shared;
        shared
            .unread
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_or_insert_with(|| scan_sessions(&shared.account_root, shared.clock.now_ms()))
            .get(id)
            .cloned()
    }

    /// Forgets what was read of the sessions that are not in memory, so
    /// the next [`Self::overview`] looks through the session folders again.
    /// A host calls this after session folders were made or moved away
    /// without the runtime (docs/CEF_CUTOVER.md, 3.4): until then a folder
    /// that was made that way is not listed, and one that was moved away
    /// still is.
    pub fn forget_unread_sessions(&self) {
        *self
            .shared
            .unread
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        self.shared
            .unread_use
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
        self.shared
            .unread_previews
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }

    /// A session that is in memory now is not looked up among the unread
    /// ones any more, and neither is one that was deleted.
    fn forget_unread(&self, id: &str) {
        if let Some(unread) = self
            .shared
            .unread
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_mut()
        {
            unread.remove(id);
        }
        self.shared
            .unread_use
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(id);
        self.shared
            .unread_previews
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(id);
    }

    /// How much a session was used, by its transcript ([`SessionUse`]). A
    /// host tells by this whether anybody did something in the session of a
    /// routine after the routine asked its question
    /// (docs/CEF_CUTOVER.md, 2.2). A session that was not read stays that
    /// way: its transcript is read for this once and dropped, and the
    /// answer is kept until the session is read.
    pub fn session_use(&self, id: &str, folder: Option<&str>) -> Result<SessionUse, RuntimeError> {
        let loaded = self.sessions().get(id).cloned();
        if let Some(session) = loaded {
            return Ok(SessionUse::of(&session.lock().rows));
        }
        let shared = &self.shared;
        let known = shared
            .unread_use
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(id)
            .copied();
        if let Some(known) = known {
            return Ok(known);
        }
        let named = folder
            .filter(|name| session::id_of_folder(name) == Some(id))
            .map(|name| session::sessions_root(&shared.account_root).join(name))
            .filter(|dir| dir.is_dir());
        let dir = match named {
            Some(dir) => dir,
            None => session::find_dir(&shared.account_root, id)?.ok_or(RuntimeError::NotFound)?,
        };
        let found = SessionUse::of(&Transcript::open(&dir.join(transcript::FILE_NAME))?.rows);
        shared
            .unread_use
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(id.to_owned(), found);
        Ok(found)
    }

    /// The skills of the account: what the settings page manages
    /// (docs/CEF_R7_SKILLS.md, 4). Every change drops the list the prompts
    /// are made from, so the next message sees it.
    pub fn skills(&self) -> SkillAdmin<'_> {
        SkillAdmin::new(&self.shared.skills)
    }

    /// How far the transcript of a session in memory has been written: the
    /// id its next row gets. `None` for a session that was not read, whose
    /// transcript does not grow. A host keeps what it derived from the rows
    /// of a session for as long as this stays the same.
    pub fn transcript_mark(&self, id: &str) -> Option<u64> {
        let session = self.sessions().get(id).cloned()?;
        let end = session.lock().transcript.end();
        Some(end)
    }

    /// Stable identifier of the session's current turn: the row id of the latest
    /// `TurnLifecycle::Start` row (or, before one is written, the latest non-steer
    /// `Row::User` row, or `0`). Unlike [`Self::transcript_mark`], this stays constant
    /// across assistant/tool rows appended within the same multi-step turn.
    pub fn active_turn_mark(&self, id: &str) -> Option<u64> {
        let session = self.sessions().get(id).cloned()?;
        let state = session.lock();
        let mark = state
            .rows
            .iter()
            .rev()
            .find_map(|stored| match &stored.row {
                Row::TurnLifecycle(row) if row.event == LifecycleEvent::Start => Some(stored.id),
                _ => None,
            })
            .or_else(|| {
                state.rows.iter().rev().find_map(|stored| match &stored.row {
                    Row::User(user) if !user.is_steer() => Some(stored.id),
                    _ => None,
                })
            })
            .unwrap_or(0);
        Some(mark)
    }

    /// What a search of the conversations looks through for a session
    /// (docs/CEF_CUTOVER.md, 2.2): the texts of the user and the texts of
    /// the answers, in lower case, one to a line. A session that was not
    /// read stays that way: its transcript is read for this and dropped.
    pub fn search_text(&self, id: &str, folder: Option<&str>) -> Result<String, RuntimeError> {
        let loaded = self.sessions().get(id).cloned();
        if let Some(session) = loaded {
            return Ok(searchable(&session.lock().rows));
        }
        let shared = &self.shared;
        let named = folder
            .filter(|name| session::id_of_folder(name) == Some(id))
            .map(|name| session::sessions_root(&shared.account_root).join(name))
            .filter(|dir| dir.is_dir());
        let dir = match named {
            Some(dir) => dir,
            None => session::find_dir(&shared.account_root, id)?.ok_or(RuntimeError::NotFound)?,
        };
        let loaded = Transcript::open(&dir.join(transcript::FILE_NAME))?;
        Ok(searchable(&loaded.rows))
    }

    /// The text of the last answer of a session: the text parts of its last
    /// assistant message, `None` when that message has none or there is no
    /// such message (docs/CEF_R10_ROUTINES.md, 2: what a routine run is told
    /// about the run before it). A session that was not read stays that way:
    /// its transcript is read for this and dropped.
    pub fn last_answer(
        &self,
        id: &str,
        folder: Option<&str>,
    ) -> Result<Option<String>, RuntimeError> {
        let loaded = self.sessions().get(id).cloned();
        if let Some(session) = loaded {
            return Ok(last_answer_text(&session.lock().rows));
        }
        let loaded = self.unopened_transcript(id, folder)?;
        Ok(last_answer_text(&loaded.rows))
    }

    /// A one-line preview of the last stored answer.
    pub fn answer_preview(&self, id: &str, folder: Option<&str>) -> String {
        self.task_answer_preview(id, folder).unwrap_or_default()
    }

    /// An empty preview can still represent an assistant row, for instance
    /// a message with tool calls. Unopened transcripts are cached on demand.
    pub(crate) fn task_answer_preview(&self, id: &str, folder: Option<&str>) -> Option<String> {
        let loaded = self.sessions().get(id).cloned();
        if let Some(session) = loaded {
            return session.lock().answer_preview.clone();
        }
        self.shared
            .unread_previews
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(id.to_owned())
            .or_insert_with(|| {
                self.unopened_transcript(id, folder)
                    .ok()
                    .and_then(|loaded| last_assistant_content(&loaded.rows).map(answer_preview))
            })
            .clone()
    }

    fn unopened_transcript(
        &self,
        id: &str,
        folder: Option<&str>,
    ) -> Result<transcript::Loaded, RuntimeError> {
        let shared = &self.shared;
        let named = folder
            .filter(|name| session::id_of_folder(name) == Some(id))
            .map(|name| session::sessions_root(&shared.account_root).join(name))
            .filter(|dir| dir.is_dir());
        let dir = match named {
            Some(dir) => dir,
            None => session::find_dir(&shared.account_root, id)?.ok_or(RuntimeError::NotFound)?,
        };
        Ok(Transcript::open(&dir.join(transcript::FILE_NAME))?)
    }

    /// Store before waking the parent. Retries recognize an event in the
    /// pending list or in the transcript, under the same session lock.
    pub(crate) fn deliver_subagent_event(
        &self,
        parent: &str,
        child_run_id: &str,
        mark: transcript::SubagentDone,
        text: String,
    ) -> Result<(), RuntimeError> {
        if !self
            .session_record(&mark.task_id, None)
            .is_some_and(|child| {
                child.parent_id.as_deref() == Some(parent) && child.routine_id.is_none()
            })
        {
            return Err(RuntimeError::Invalid(
                "The task does not belong to this session.".into(),
            ));
        }
        let session = self.load_session(parent, None, true)?;
        let mut state = session.lock();
        if state.editing {
            return Err(RuntimeError::Edit(EditError::InProgress));
        }
        if (state.record.parent_id.is_some() && state.record.routine_id.is_none())
            || state.delete_on_end
        {
            return Err(RuntimeError::NotFound);
        }
        let done = transcript::StoredSubagentDone {
            child_run_id: child_run_id.to_owned(),
            mark,
        };
        let queued = state
            .record
            .pending_subagent_events
            .iter()
            .any(|event| event.done.same_event(&done));
        if !queued {
            if state.rows.iter().any(|stored| {
                matches!(&stored.row, Row::SystemMessage(row)
                    if row.subagent_done.as_ref().is_some_and(|written| written.same_event(&done)))
            }) {
                return Ok(());
            }
            state
                .record
                .pending_subagent_events
                .push(transcript::PendingSubagentEvent { done, text });
            if let Err(error) = state.save(&session.dir, self.shared.clock.now_ms()) {
                state.record.pending_subagent_events.pop();
                return Err(error.into());
            }
        }
        if state.record.status == SessionStatus::Idle && state.run.is_none() {
            self.start_run(&session, state, Initial::Continue)?;
        }
        Ok(())
    }

    /// A wait can claim an event while it is queued for the parent's next
    /// model call. A notice already in the transcript remains part of history.
    pub(crate) fn claim_subagent_events(
        &self,
        parent: &str,
        receipts: &[(String, String)],
    ) -> Result<(), RuntimeError> {
        let session = self.session(parent, None)?;
        let mut state = session.lock();
        if state.record.pending_subagent_events.is_empty() {
            return Ok(());
        }
        let original = state.record.pending_subagent_events.clone();
        state.record.pending_subagent_events.retain(|event| {
            !receipts
                .iter()
                .any(|(id, key)| event.done.mark.task_id == *id && event.done.child_run_id == *key)
        });
        if original.len() != state.record.pending_subagent_events.len() {
            if let Err(error) = state.save(&session.dir, self.shared.clock.now_ms()) {
                state.record.pending_subagent_events = original;
                return Err(error.into());
            }
        }
        Ok(())
    }

    /// A delivery can race the last check of a run before it becomes idle.
    pub(crate) fn start_pending_subagent_events(&self, id: &str) -> Result<(), RuntimeError> {
        let session = self.load_session(id, None, true)?;
        let state = session.lock();
        if state.record.status == SessionStatus::Idle
            && state.run.is_none()
            && !state.record.pending_subagent_events.is_empty()
        {
            self.start_run(&session, state, Initial::Continue)?;
        }
        Ok(())
    }

    /// A routine result follows the same queue as user follow-ups. A
    /// stopped or suspended session retains the entry until it continues.
    pub(crate) fn queue_routine_notification(
        &self,
        id: &str,
        mark: RoutineNotification,
        text: String,
    ) -> Result<(), RuntimeError> {
        let session = self.session(id, None)?;
        let mut state = session.lock();
        if state.editing {
            return Err(RuntimeError::Edit(EditError::InProgress));
        }
        Self::waiting_room(&state)?;
        let now = self.shared.clock.now_ms();
        let timestamp = state.stamp(now);
        let item = QueuedMessage {
            intake_id: new_intake_id(),
            timestamp,
            content: vec![ContentPart::text(text)],
            routine_notification: Some(mark),
            attachments: Vec::new(),
            notes: Vec::new(),
        };
        state.record.queued_messages.push(item);
        if let Err(error) = state.save(&session.dir, now) {
            state.record.queued_messages.pop();
            return Err(error.into());
        }
        if state.run.is_some() {
            state.live_queue.insert(timestamp);
        } else if state.record.status == SessionStatus::Idle {
            drop(state);
            // The queue is saved. If a run cannot start now, the entry is
            // still available when the home next becomes idle.
            let _ = self.start_queued_routine_notification(id);
        }
        Ok(())
    }

    /// A result can have arrived between the last queue check of a run
    /// and its transition to idle.
    pub(crate) fn start_queued_routine_notification(&self, id: &str) -> Result<(), RuntimeError> {
        let session = self.session(id, None)?;
        let mut state = session.lock();
        if state.record.status == SessionStatus::Idle
            && state
                .record
                .queued_messages
                .iter()
                .any(|item| item.routine_notification.is_some())
        {
            let stamps: Vec<_> = state
                .record
                .queued_messages
                .iter()
                .map(|item| item.timestamp)
                .collect();
            state.live_queue.extend(stamps);
            self.start_run(&session, state, Initial::QueuedFollowUp)?;
        }
        Ok(())
    }

    pub(crate) fn routine_result(&self, id: &str) -> Result<(bool, Option<String>), RuntimeError> {
        let session = self.session(id, None)?;
        let state = session.lock();
        // The standalone run is always the first lifecycle. It may have
        // resumed, which does not add a second start.
        let rows = state.rows.iter().take_while({
            let mut started = false;
            move |stored| {
                if matches!(&stored.row, Row::TurnLifecycle(row) if row.event == LifecycleEvent::Start) {
                    return !std::mem::replace(&mut started, true);
                }
                true
            }
        });
        let mut notified = false;
        let mut answer = None;
        for stored in rows {
            match &stored.row {
                Row::Assistant(row) => answer = Some(row),
                Row::ToolResult(row)
                    if !row.is_error
                        && row.tool_name == NOTIFY_PARENT
                        && joined_text(&row.content) == PARENT_NOTIFIED =>
                {
                    notified = true
                }
                _ => {}
            }
        }
        let text = answer
            .filter(|row| row.stop_reason == StopReason::Stop)
            .and_then(|row| {
                let parts: Vec<_> = answer_parts(&row.content)
                    .filter(|text| !text.trim().is_empty())
                    .collect();
                (!parts.is_empty()).then(|| parts.join("\n\n"))
            });
        Ok((notified, text))
    }

    pub(crate) fn has_routine_notification(
        &self,
        id: &str,
        run_id: &str,
    ) -> Result<bool, RuntimeError> {
        let session = self.session(id, None)?;
        let state = session.lock();
        let matches = |mark: &RoutineNotification| mark.run_conversation_id == run_id;
        Ok(state
            .record
            .queued_messages
            .iter()
            .any(|item| item.routine_notification.as_ref().is_some_and(matches))
            || state.rows.iter().any(|stored| {
                matches!(&stored.row, Row::SystemMessage(row)
                if row.routine_notification.as_ref().is_some_and(matches))
            }))
    }

    pub(crate) fn remove_routine_notifications(
        &self,
        id: &str,
        routine_id: &str,
    ) -> Result<(), RuntimeError> {
        let session = self.session(id, None)?;
        let mut state = session.lock();
        let mut queue = state.record.queued_messages.clone();
        let mut removed = Vec::new();
        queue.retain(|item| {
            if item
                .routine_notification
                .as_ref()
                .is_some_and(|mark| mark.routine_id == routine_id)
            {
                removed.push(item.timestamp);
                false
            } else {
                true
            }
        });
        if removed.is_empty() {
            return Ok(());
        }
        let before = std::mem::replace(&mut state.record.queued_messages, queue);
        if let Err(error) = state.save(&session.dir, self.shared.clock.now_ms()) {
            state.record.queued_messages = before;
            return Err(error.into());
        }
        for stamp in removed {
            state.live_queue.remove(&stamp);
        }
        Ok(())
    }

    /// Takes a message out of the follow-up queue of a session
    /// (Naru runtime specification, 1.4). `timestamp` names the message.
    /// One that is not waiting any more (it was sent or removed) is a
    /// conflict.
    pub fn remove_queued(&self, id: &str, timestamp: i64) -> Result<(), RuntimeError> {
        let session = self.session(id, None)?;
        let mut state = session.lock();
        let position = state
            .record
            .queued_messages
            .iter()
            .position(|item| item.timestamp == timestamp && item.routine_notification.is_none())
            .ok_or(RuntimeError::QueueConflict)?;
        let removed = state.record.queued_messages.remove(position);
        let now = self.shared.clock.now_ms();
        if let Err(error) = state.save(&session.dir, now) {
            state.record.queued_messages.insert(position, removed);
            return Err(error.into());
        }
        state.live_queue.remove(&timestamp);
        Ok(())
    }

    /// Replaces the text of a message that waits in the follow-up queue
    /// (Naru runtime specification, 1.4): only the text. What is attached
    /// to the message stays, and so does its place in the queue. `notes` is
    /// what the host adds to the new text for the model; it replaces what
    /// the old text had. A text that is empty once it is trimmed is
    /// refused, and a message that is not waiting any more is a conflict.
    pub fn update_queued(
        &self,
        id: &str,
        timestamp: i64,
        text: &str,
        notes: Vec<MessageNote>,
    ) -> Result<(), RuntimeError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(RuntimeError::Invalid("The message is empty.".into()));
        }
        if text.chars().count() > MAX_MESSAGE_CHARS {
            return Err(RuntimeError::Invalid(format!(
                "The message is longer than {MAX_MESSAGE_CHARS} characters."
            )));
        }
        let session = self.session(id, None)?;
        let mut state = session.lock();
        let position = state
            .record
            .queued_messages
            .iter()
            .position(|item| item.timestamp == timestamp && item.routine_notification.is_none())
            .ok_or(RuntimeError::QueueConflict)?;
        let before = state.record.queued_messages[position].clone();
        let item = &mut state.record.queued_messages[position];
        // The new text takes the place of the first text part; a part that
        // is not text stays where it is.
        let mut placed = false;
        item.content.retain_mut(|part| match part {
            ContentPart::Text { text: old } if !placed => {
                placed = true;
                text.clone_into(old);
                true
            }
            ContentPart::Text { .. } => false,
            ContentPart::Image { .. } => true,
        });
        if !placed {
            item.content.insert(0, ContentPart::text(text));
        }
        item.notes = clean_notes(notes);
        let now = self.shared.clock.now_ms();
        if let Err(error) = state.save(&session.dir, now) {
            state.record.queued_messages[position] = before;
            return Err(error.into());
        }
        Ok(())
    }

    /// The agent settings of the account.
    pub fn agent_settings(&self) -> AgentSettings {
        self.shared.agent_settings()
    }

    /// The agent settings as the settings screen shows them.
    pub fn settings_view(&self) -> SettingsView {
        self.shared.agent_settings().view()
    }

    #[cfg(windows)]
    pub(crate) fn routine_timezone(&self) -> Option<String> {
        self.shared
            .settings
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get()
            .routine_timezone
            .clone()
    }

    /// Applies a change of the settings screen and stores it. The new
    /// settings count from the next permission check of every session.
    pub fn update_agent_settings(
        &self,
        patch: SettingsPatch,
    ) -> Result<SettingsView, SettingsError> {
        let mut store = self
            .shared
            .settings
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let next = store.get().with(patch)?;
        store.replace(next)?;
        self.shared.settings_version.fetch_add(1, Ordering::AcqRel);
        Ok(store.get().view())
    }

    /// What may refuse a new run before anything of its message is
    /// prepared: the same checks `start_run` begins with.
    fn startable(&self, state: &State) -> Result<(), RuntimeError> {
        if self.shared.closing.load(Ordering::Acquire) {
            return Err(RuntimeError::Closing);
        }
        if state.run.is_some() || !state.record.status.is_terminal() {
            return Err(RuntimeError::Busy);
        }
        Ok(())
    }

    /// The preparation of a message with its attachments, before a row is
    /// written or the message is put into a queue
    /// (docs/CEF_R5_CONTEXT.md, 1.4): the uploaded files are moved into
    /// `attachments`, the tabs join the tab table of the session, and a
    /// folder becomes one the session may read. Everything that can refuse
    /// the message is looked at first, so a refused message has moved
    /// nothing. A file that was moved for a message that failed afterwards
    /// stays where it is and is used again when the same id comes back.
    fn prepare_message(
        &self,
        session: &Session,
        state: &mut State,
        text: String,
        message: MessageInput,
    ) -> Result<PreparedMessage, RuntimeError> {
        let inputs = message.attachments;
        let stored = |state: &State, id: &str| -> Option<(String, u64)> {
            let path = state.stored_files.get(id)?;
            let file = attachments::stored_file(&session.dir, path)?;
            Some((path.clone(), std::fs::metadata(file).ok()?.len()))
        };
        for input in &inputs {
            let refused = match input {
                AttachmentInput::File { id, staged, .. } => (!staged.is_file()
                    && stored(state, id).is_none())
                .then_some(AttachmentError::FileMissing),
                AttachmentInput::Directory { path, .. } => (!path.is_absolute() || !path.is_dir())
                    .then_some(AttachmentError::FolderMissing),
                // The agent does not work on a page of Naru or of the
                // browser itself (docs/CEF_R3_REPL.md, 7).
                AttachmentInput::Tab { url, target_id, .. } => (target_id.trim().is_empty()
                    || !policy::allowed_agent_url(url))
                .then_some(AttachmentError::TabForbidden),
                AttachmentInput::Selection(_) => None,
            };
            if let Some(error) = refused {
                return Err(RuntimeError::Attachment(error));
            }
        }
        let ids = self.shared.ids.as_ref();
        let mut prepared = Vec::with_capacity(inputs.len());
        let mut folders = Vec::new();
        for input in inputs {
            prepared.push(match input {
                AttachmentInput::File {
                    id,
                    name,
                    mime_type,
                    staged,
                    pasted_text,
                    claude_text_digest,
                    claude_image_provenance,
                } => {
                    let (path, size) = match stored(state, &id) {
                        Some(known) => known,
                        None => {
                            let moved = attachments::store_staged(
                                &session.dir,
                                &id,
                                &name,
                                &mime_type,
                                &staged,
                            )?;
                            state.stored_files.insert(id.clone(), moved.0.clone());
                            moved
                        }
                    };
                    let is_claude = state.record.model.provider == super::provider::CLAUDE_CLI_ID;
                    Attachment::File(FileAttachment {
                        id,
                        name,
                        mime_type,
                        path,
                        size,
                        pasted_text,
                        claude_text_digest: claude_text_digest.filter(|_| is_claude),
                        claude_image_provenance: claude_image_provenance.filter(|_| is_claude),
                    })
                }
                AttachmentInput::Directory { id, name, path } => {
                    let real = without_verbatim(&real_path(&path));
                    let name = if name.trim().is_empty() {
                        real.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| real.to_string_lossy().into_owned())
                    } else {
                        name
                    };
                    folders.push(real.clone());
                    Attachment::Directory(DirectoryAttachment {
                        id,
                        name,
                        path: real.to_string_lossy().into_owned(),
                    })
                }
                AttachmentInput::Tab {
                    name,
                    url,
                    target_id,
                    current,
                } => Attachment::Tab(TabAttachment {
                    id: short_id(ids),
                    name,
                    url,
                    target_id,
                    current,
                }),
                AttachmentInput::Selection(selection) => {
                    Attachment::Selection(selection.into_stored(short_id(ids)))
                }
            });
        }
        self.shared.attach_tabs(&session.id, state, &prepared);
        // The place of the `chat.message` hook: a folder of the message is
        // one the session may read from now on (docs/CEF_R5_CONTEXT.md, 7).
        // Reading only; the rules of the session are stored with it.
        let mut granted = false;
        for folder in &folders {
            granted |= state
                .record
                .permission
                .remember_folder(FileOp::Read, folder);
        }
        if granted {
            state.permission_version += 1;
        }
        Ok(PreparedMessage {
            intake_id: new_intake_id(),
            from_queue: false,
            text,
            attachments: prepared,
            notes: clean_notes(message.notes),
        })
    }

    pub fn command(&self, id: &str, command: Command) -> Result<Accepted, RuntimeError> {
        self.run_command(id, command, false)
            .map(|ack| ack.accepted)
    }

    /// 기존 `command`의 내구 ACK 확장형: `transcript.jsonl` + `session.json` sync_all 후 반환.
    pub fn command_with_ack(
        &self,
        id: &str,
        command: Command,
        clear_queue: bool,
    ) -> Result<IntakeAck, RuntimeError> {
        self.run_command(id, command, clear_queue)
    }

    /// Accepts a user's text for an existing session using its current model and permissions.
    pub(crate) fn submit_user_text(
        &self,
        id: &str,
        text: String,
        context: SessionSettings,
    ) -> Result<Accepted, RuntimeError> {
        let input = MessageInput {
            text,
            attachments: Vec::new(),
            notes: Vec::new(),
        };
        let text = clean_message(&input)?;
        let session = self.session(id, None)?;
        let mut state = session.lock();
        if self.shared.closing.load(Ordering::Acquire) {
            return Err(RuntimeError::Closing);
        }
        if state.editing {
            return Err(RuntimeError::Edit(EditError::InProgress));
        }
        let mut message = PreparedMessage {
            intake_id: new_intake_id(),
            from_queue: false,
            text,
            attachments: Vec::new(),
            notes: input.notes,
        };
        if state.run.is_some() {
            Self::waiting_room(&state)?;
            self.enqueue_follow_up(&session, &mut state, message)?;
            refresh_queue_context(&mut state, context);
            let _ = session.next_session_seq_persisted();
            return Ok(Accepted::Queued);
        }
        add_interrupted_request_note(&state, &mut message);
        self.start_run(&session, state, RunStart::UserText { message, context })
    }

    fn enqueue_follow_up(
        &self,
        session: &Session,
        state: &mut State,
        message: PreparedMessage,
    ) -> Result<String, RuntimeError> {
        let now = self.shared.clock.now_ms();
        let (last_stamp, updated_at_ms) = (state.last_stamp, state.record.updated_at_ms);
        let timestamp = state.stamp(now);
        let intake_id = if message.intake_id.is_empty() {
            new_intake_id()
        } else {
            message.intake_id
        };
        state.record.queued_messages.push(QueuedMessage {
            intake_id: intake_id.clone(),
            routine_notification: None,
            timestamp,
            content: vec![ContentPart::text(message.text)],
            attachments: message.attachments,
            notes: message.notes,
        });
        let saved = state
            .transcript
            .sync()
            .and_then(|()| state.save(&session.dir, now));
        if let Err(error) = saved {
            state.record.queued_messages.pop();
            state.record.updated_at_ms = updated_at_ms;
            state.last_stamp = last_stamp;
            return Err(error.into());
        }
        state.live_queue.insert(timestamp);
        Ok(intake_id)
    }

    /// Interrupts a live run or an unanswered suspension. Unlike the general
    /// stop command, this leaves an idle session and its pending deliveries alone.
    pub(crate) fn interrupt_active(
        &self,
        id: &str,
        folder: Option<&str>,
    ) -> Result<bool, RuntimeError> {
        let loaded = self.sessions().get(id).cloned();
        let session = match loaded {
            Some(session) => session,
            None if self.waits_for_answer(id, folder) => self.session(id, folder)?,
            None => return Ok(false),
        };
        let state = session.lock();
        let active = match &state.run {
            Some(run) => run.cancel.reason().is_none(),
            None => {
                state.record.status == SessionStatus::Suspended
                    && state
                        .record
                        .suspension
                        .as_ref()
                        .is_some_and(|suspension| !suspension.is_resolved())
            }
        };
        if !active {
            return Ok(false);
        }
        stop_session(
            &self.shared,
            &session,
            state,
            CancelReason::Interrupt,
            self.shared.clock.now_ms(),
        );
        Ok(true)
    }

    /// [`Runtime::command`] for the message of a user who was asked what to
    /// do with the messages that wait (Naru runtime specification, 1.5):
    /// a message that starts a run removes them first, follow-ups and
    /// steering messages alike. A message that only waits behind a run
    /// leaves them alone.
    pub fn command_clearing_queue(
        &self,
        id: &str,
        command: Command,
    ) -> Result<Accepted, RuntimeError> {
        self.run_command(id, command, true)
            .map(|ack| ack.accepted)
    }

    /// The part of a message that starts a run: it is looked at, prepared,
    /// replaces what waits when it is asked to, carries the note about the
    /// request that was stopped, and begins the run.
    fn begin_with_message(
        &self,
        session: &Arc<Session>,
        mut state: MutexGuard<'_, State>,
        text: String,
        message: MessageInput,
        clear_queue: bool,
        recall: bool,
    ) -> Result<IntakeAck, RuntimeError> {
        self.startable(&state)?;
        let mut message = self.prepare_message(session, &mut state, text, message)?;
        if clear_queue {
            let queued = std::mem::take(&mut state.record.queued_messages);
            let steering = std::mem::take(&mut state.record.steering_messages);
            if !queued.is_empty() || !steering.is_empty() {
                let now = self.shared.clock.now_ms();
                if let Err(error) = state.save(&session.dir, now) {
                    state.record.queued_messages = queued;
                    state.record.steering_messages = steering;
                    return Err(error.into());
                }
                state.live_queue.clear();
                state.live_steering.clear();
            }
        }
        add_interrupted_request_note(&state, &mut message);
        self.start_run_with_ack(session, state, Initial::Message { message, recall })
    }

    /// A message may wait only while the session has room for it.
    fn waiting_room(state: &State) -> Result<(), RuntimeError> {
        if state.record.queued_messages.len() + state.record.steering_messages.len()
            >= MAX_WAITING_MESSAGES
        {
            return Err(RuntimeError::QueueFull);
        }
        Ok(())
    }

    /// Takes a message out of the queue and sends it as a steering message
    /// at once (docs/CEF_R9_SESSIONS.md, 3, "send now"): while a run is
    /// going on it goes in at the end of the turn, with what was attached
    /// to it; otherwise (a session that was stopped) it starts a run alone,
    /// and what else waits stays. A message that is not waiting any more
    /// is a conflict.
    pub fn send_queued_now(&self, id: &str, timestamp: i64) -> Result<Accepted, RuntimeError> {
        self.send_queued_now_inner(id, timestamp, None)
    }

    /// Refreshes the target's prompt context only after the queued item has been accepted.
    /// The stored model and session permissions remain the source of truth.
    pub(crate) fn send_queued_now_with_context(
        &self,
        id: &str,
        timestamp: i64,
        context: SessionSettings,
    ) -> Result<Accepted, RuntimeError> {
        self.send_queued_now_inner(id, timestamp, Some(context))
    }

    fn send_queued_now_inner(
        &self,
        id: &str,
        timestamp: i64,
        context: Option<SessionSettings>,
    ) -> Result<Accepted, RuntimeError> {
        let session = self.session(id, None)?;
        let shared = &self.shared;
        let mut state = session.lock();
        if state.editing {
            return Err(RuntimeError::Edit(EditError::InProgress));
        }
        let position = state
            .record
            .queued_messages
            .iter()
            .position(|item| item.timestamp == timestamp && item.routine_notification.is_none())
            .ok_or(RuntimeError::QueueConflict)?;
        if state.run.is_none() {
            return self.start_run(&session, state, RunStart::QueuedNow { position, context });
        }
        let now = shared.clock.now_ms();
        let before_stamp = state.last_stamp;
        let before_updated = state.record.updated_at_ms;
        let item = state.record.queued_messages.remove(position);
        let steering = SteeringItem {
            id: shared.ids.new_id(),
            timestamp: state.stamp(now),
            content: joined_text(&item.content),
            after: state.steering_anchor(),
            attachments: item.attachments.clone(),
            notes: item.notes.clone(),
        };
        let steering_id = steering.id.clone();
        state.record.steering_messages.push(steering);
        if let Err(error) = state.save(&session.dir, now) {
            state.record.steering_messages.pop();
            state.record.queued_messages.insert(position, item);
            state.last_stamp = before_stamp;
            state.record.updated_at_ms = before_updated;
            return Err(error.into());
        }
        if let Some(context) = context {
            refresh_queue_context(&mut state, context);
        }
        state.live_queue.remove(&timestamp);
        state.live_steering.insert(steering_id.clone());
        let _ = session.next_session_seq_persisted();
        preempt_model_call(&self.shared, &state);
        Ok(Accepted::Steered { id: steering_id })
    }

    /// Puts a message of the queue before another one; `before` of `None`
    /// puts it at the end (Naru runtime specification, 1.4). A message
    /// that is not waiting, or a `before` that is not, is a conflict.
    pub fn move_queued(
        &self,
        id: &str,
        timestamp: i64,
        before: Option<i64>,
    ) -> Result<(), RuntimeError> {
        let session = self.session(id, None)?;
        let mut state = session.lock();
        let queue = &state.record.queued_messages;
        let from = queue
            .iter()
            .position(|item| item.timestamp == timestamp && item.routine_notification.is_none())
            .ok_or(RuntimeError::QueueMoveConflict)?;
        let target = match before {
            Some(before) => Some(
                queue
                    .iter()
                    .position(|item| {
                        item.timestamp == before && item.routine_notification.is_none()
                    })
                    .ok_or(RuntimeError::QueueMoveConflict)?,
            ),
            None => None,
        };
        let mut moved = queue.clone();
        let item = moved.remove(from);
        // The index of `before` once the message is taken out.
        let to = match target {
            Some(target) if target > from => target - 1,
            Some(target) => target,
            None => moved.len(),
        };
        moved.insert(to, item);
        if moved == state.record.queued_messages {
            return Ok(());
        }
        let now = self.shared.clock.now_ms();
        let before_move = std::mem::replace(&mut state.record.queued_messages, moved);
        if let Err(error) = state.save(&session.dir, now) {
            state.record.queued_messages = before_move;
            return Err(error.into());
        }
        Ok(())
    }

    fn run_command(
        &self,
        id: &str,
        command: Command,
        clear_queue: bool,
    ) -> Result<IntakeAck, RuntimeError> {
        let session = self.session(id, None)?;
        let shared = &self.shared;
        let mut state = session.lock();
        let now = shared.clock.now_ms();
        // The transcript is being rewritten: only a stop gets through.
        if state.editing && !matches!(command, Command::Interrupt | Command::Abort) {
            return Err(RuntimeError::Edit(EditError::InProgress));
        }
        match command {
            Command::Prompt { message } => {
                let text = clean_message(&message)?;
                self.begin_with_message(&session, state, text, message, clear_queue, true)
            }
            Command::Queue { message } => {
                let text = clean_message(&message)?;
                if state.run.is_none() {
                    return self.begin_with_message(
                        &session,
                        state,
                        text,
                        message,
                        clear_queue,
                        true,
                    );
                }
                Self::waiting_room(&state)?;
                let message = self.prepare_message(&session, &mut state, text, message)?;
                let intake_id = self.enqueue_follow_up(&session, &mut state, message)?;
                let session_seq = session.next_session_seq_persisted();
                Ok(IntakeAck {
                    accepted: Accepted::Queued,
                    intake_id,
                    session_seq,
                    last_row_id: state.last_visible,
                    transcript_revision: state.record.transcript_revision,
                })
            }
            Command::Steer {
                message,
                expected_turn_id,
            } => {
                let text = clean_message(&message)?;
                let running_turn = state.run.as_ref().map(|run| run.turn_id.clone());
                let Some(running_turn) = running_turn else {
                    // A steer that names a turn belongs to that turn only:
                    // the newest one, and only while it is open.
                    if let Some(expected) = &expected_turn_id {
                        let open = open_turn(&state.rows).map(|(turn_id, _)| turn_id);
                        if open.as_ref() != Some(expected) {
                            return Err(RuntimeError::TurnEnded);
                        }
                    }
                    return self.begin_with_message(
                        &session,
                        state,
                        text,
                        message,
                        clear_queue,
                        false,
                    );
                };
                if expected_turn_id.is_some_and(|expected| expected != running_turn) {
                    return Err(RuntimeError::TurnEnded);
                }
                Self::waiting_room(&state)?;
                let message = self.prepare_message(&session, &mut state, text, message)?;
                let before_stamp = state.last_stamp;
                let before_updated = state.record.updated_at_ms;
                let item = SteeringItem {
                    id: shared.ids.new_id(),
                    timestamp: state.stamp(now),
                    content: message.text,
                    after: state.steering_anchor(),
                    attachments: message.attachments,
                    notes: message.notes,
                };
                let narrowed_claude_tabs = (state.record.model.provider
                    == super::provider::CLAUDE_CLI_ID
                    && item
                        .attachments
                        .iter()
                        .any(|a| matches!(a, Attachment::Tab(_))))
                .then(|| {
                    item.attachments
                        .iter()
                        .filter_map(tab_attachment)
                        .filter(|tab| !tab.current)
                        .map(|tab| tab.target_id.clone())
                        .collect::<HashSet<String>>()
                });
                let id = item.id.clone();
                state.live_steering.insert(id.clone());
                state.record.steering_messages.push(item);
                let saved = self
                    .check_steer_save_fault()
                    .and_then(|()| state.transcript.sync())
                    .and_then(|()| state.save(&session.dir, now));
                if let Err(error) = saved {
                    state.record.steering_messages.pop();
                    state.live_steering.remove(&id);
                    state.last_stamp = before_stamp;
                    state.record.updated_at_ms = before_updated;
                    return Err(error.into());
                }
                if let (Some(browser), Some(narrowed)) = (&shared.browser, narrowed_claude_tabs) {
                    browser.sync_tab_scope(&session.id, TabScope::Attached(narrowed));
                }
                let session_seq = session.next_session_seq_persisted();
                let last_row_id = state.last_visible;
                let transcript_revision = state.record.transcript_revision;
                preempt_model_call(&self.shared, &state);
                Ok(IntakeAck {
                    accepted: Accepted::Steered { id: id.clone() },
                    intake_id: id,
                    session_seq,
                    last_row_id,
                    transcript_revision,
                })
            }
            Command::Continue => {
                if state.run.is_some() {
                    return Err(RuntimeError::Busy);
                }
                // After a stop by the user the messages that still wait are
                // all sent together (Naru runtime specification, 1.5).
                let waiting = state.record.status == SessionStatus::Interrupted
                    && (!state.record.steering_messages.is_empty()
                        || !state.record.queued_messages.is_empty());
                if waiting {
                    return self.start_run_with_ack(&session, state, Initial::Waiting);
                }
                if !state.record.pending_subagent_events.is_empty() {
                    return self.start_run_with_ack(&session, state, Initial::Continue);
                }
                let messages = context::to_model_messages(
                    &state.rows,
                    &ConvertOptions {
                        session_dir: &session.dir,
                        guard_tool_output: false,
                    },
                );
                if matches!(messages.last(), None | Some(ModelMessage::Assistant { .. })) {
                    return Err(RuntimeError::NothingToContinue);
                }
                // The retry of a run that failed: when it ends normally the
                // queue goes on, also after a restart (which forgot that
                // the loop was to take them).
                if state.record.status == SessionStatus::Errored {
                    let stamps: Vec<i64> = state
                        .record
                        .queued_messages
                        .iter()
                        .map(|item| item.timestamp)
                        .collect();
                    state.live_queue.extend(stamps);
                }
                self.start_run_with_ack(&session, state, Initial::Continue)
            }
            Command::Interrupt => {
                let accepted = stop_session(&self.shared, &session, state, CancelReason::Interrupt, now);
                let state = session.lock();
                let _ = state.transcript.sync();
                Ok(IntakeAck {
                    accepted,
                    intake_id: new_intake_id(),
                    session_seq: session.next_session_seq_persisted(),
                    last_row_id: state.last_visible,
                    transcript_revision: state.record.transcript_revision,
                })
            }
            Command::Abort => {
                let accepted = stop_session(&self.shared, &session, state, CancelReason::Abort, now);
                let state = session.lock();
                let _ = state.transcript.sync();
                Ok(IntakeAck {
                    accepted,
                    intake_id: new_intake_id(),
                    session_seq: session.next_session_seq_persisted(),
                    last_row_id: state.last_visible,
                    transcript_revision: state.record.transcript_revision,
                })
            }
        }
    }

    /// Writes the rows a run begins with, makes the session `running` and
    /// starts the thread of the run. This is step 1 of the loop
    /// (docs/CEF_R2_AGENT_RUNTIME.md, 3.2); the attachments of its messages
    /// were prepared before (`prepare_message`).
    fn start_run(
        &self,
        session: &Arc<Session>,
        state: MutexGuard<'_, State>,
        start: impl Into<RunStart>,
    ) -> Result<Accepted, RuntimeError> {
        self.start_run_with_ack(session, state, start)
            .map(|ack| ack.accepted)
    }

    fn start_run_with_ack(
        &self,
        session: &Arc<Session>,
        mut state: MutexGuard<'_, State>,
        start: impl Into<RunStart>,
    ) -> Result<IntakeAck, RuntimeError> {
        let start = start.into();
        let shared = &self.shared;
        if shared.closing.load(Ordering::Acquire) {
            return Err(RuntimeError::Closing);
        }
        if state.editing {
            return Err(RuntimeError::Edit(EditError::InProgress));
        }
        // A session that waits for an answer is taken up again only by
        // that answer.
        let resumes = matches!(start, RunStart::Standard(Initial::Resume))
            && state.record.status == SessionStatus::Suspended;
        // The start of the application takes up a session that was `running`.
        let restarts = matches!(start, RunStart::Standard(Initial::Restart))
            && state.record.status == SessionStatus::Running;
        if state.run.is_some() || !(state.record.status.is_terminal() || resumes || restarts) {
            return Err(RuntimeError::Busy);
        }
        // One more run, unless the limit is reached.
        let mut count = shared.active_runs.load(Ordering::Acquire);
        loop {
            if count >= shared.max_concurrent_runs {
                return Err(RuntimeError::RunLimit);
            }
            match shared.active_runs.compare_exchange(
                count,
                count + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(current) => count = current,
            }
        }
        let release = || {
            shared.active_runs.fetch_sub(1, Ordering::AcqRel);
        };
        let run_id = shared.ids.new_id();
        let entry = if resumes {
            runloop::Entry::Answered
        } else if restarts {
            runloop::Entry::Restarted
        } else {
            runloop::Entry::Fresh
        };
        // A run that takes up a waiting tool call goes on in the turn that
        // call belongs to.
        let open = Some(())
            .filter(|()| resumes || restarts)
            .and_then(|()| open_turn(&state.rows));
        let turn_id = match &open {
            Some((turn_id, _)) => turn_id.clone(),
            None => shared.ids.new_id(),
        };
        let now = shared.clock.now_ms();
        let status_before = state.record.status;
        let is_user_text = matches!(start, RunStart::UserText { .. });
        let (initial, rollback, removed, mut intake_id) = match start {
            RunStart::Standard(initial) => {
                let intake_id = match &initial {
                    Initial::Message { message, .. } if !message.intake_id.is_empty() => {
                        message.intake_id.clone()
                    }
                    _ => new_intake_id(),
                };
                (initial, None, None, intake_id)
            }
            RunStart::QueuedNow { position, context } => {
                let item = state.record.queued_messages.remove(position);
                let was_live = state.live_queue.remove(&item.timestamp);
                let intake_id = if item.intake_id.is_empty() {
                    new_intake_id()
                } else {
                    item.intake_id.clone()
                };
                let message = PreparedMessage {
                    intake_id: intake_id.clone(),
                    from_queue: !item.intake_id.is_empty(),
                    text: joined_text(&item.content),
                    attachments: item.attachments.clone(),
                    notes: item.notes.clone(),
                };
                let removed = RemovedQueuedMessage {
                    position,
                    item,
                    was_live,
                };
                let rollback = RunStartRollback::capture(&mut state, context);
                // Attached tabs may have left the session's table while the message waited.
                shared.attach_tabs(&session.id, &mut state, &message.attachments);
                (
                    Initial::Message {
                        message,
                        recall: true,
                    },
                    Some(rollback),
                    Some(removed),
                    intake_id,
                )
            }
            RunStart::UserText { message, context } => {
                let intake_id = if message.intake_id.is_empty() {
                    new_intake_id()
                } else {
                    message.intake_id.clone()
                };
                (
                    Initial::Message {
                        message,
                        recall: true,
                    },
                    Some(RunStartRollback::capture(&mut state, Some(context))),
                    None,
                    intake_id,
                )
            }
        };
        // A run of its own begins: what was counted of restarts is over.
        let new_run = !matches!(initial, Initial::Restart | Initial::Resume);
        let written: io::Result<_> = (|| {
            if open.is_none() {
                let timestamp = state.stamp(now);
                state.append(Row::TurnLifecycle(TurnLifecycleRow {
                    timestamp,
                    event: LifecycleEvent::Start,
                    turn_id: turn_id.clone(),
                    run_id: run_id.clone(),
                    status: None,
                }))?;
            }
            let mut user_rows = Vec::new();
            let mut recall_row = None;
            match initial {
                Initial::QueuedFollowUp => {
                    let item = state.record.queued_messages.remove(0);
                    if !item.intake_id.is_empty() {
                        intake_id = item.intake_id.clone();
                    }
                    state.live_queue.remove(&item.timestamp);
                    user_rows.push(append_follow_up(
                        shared,
                        &session.id,
                        &mut state,
                        now,
                        item,
                    )?);
                }
                Initial::Message { message, recall } => {
                    let metadata = message.from_queue.then_some(UserMetadata {
                        steer: false,
                        steering_message_id: None,
                        queued_intake_id: Some(message.intake_id),
                    });
                    let row_id = append_user_message(
                        shared,
                        &mut state,
                        now,
                        vec![ContentPart::text(message.text)],
                        message.attachments,
                        message.notes,
                        metadata,
                    )?;
                    user_rows.push(row_id);
                    recall_row = recall.then_some(row_id);
                }
                Initial::Waiting => {
                    user_rows.extend(runloop::write_steering(
                        shared,
                        &session.id,
                        &mut state,
                        now,
                        false,
                    )?);
                    for item in std::mem::take(&mut state.record.queued_messages) {
                        user_rows.push(append_follow_up(
                            shared,
                            &session.id,
                            &mut state,
                            now,
                            item,
                        )?);
                    }
                    state.live_queue.clear();
                }
                Initial::Restart => {
                    // A line for the screen; the model never sees it.
                    let timestamp = state.stamp(now);
                    state.append(Row::TurnLifecycle(TurnLifecycleRow {
                        timestamp,
                        event: LifecycleEvent::Restarted,
                        turn_id: turn_id.clone(),
                        run_id: run_id.clone(),
                        status: None,
                    }))?;
                }
                Initial::Continue | Initial::Resume => {}
                Initial::EditedUserRow(row_id) => recall_row = Some(row_id),
            }
            if new_run {
                state.record.resume_attempts = 0;
            }
            state.record.status = SessionStatus::Running;
            state.transcript.sync()?;
            state.save(&session.dir, now)?;
            Ok((user_rows, recall_row))
        })();
        let (user_rows, recall_row) = match written {
            Ok(rows) => rows,
            Err(error) => {
                state.record.status = status_before;
                release();
                if let Some(removed) = removed {
                    removed.restore(&mut state);
                }
                let Some(rollback) = rollback else {
                    return Err(error.into());
                };
                let row_count = rollback.row_count;
                let Err(restore_error) = rollback.restore(&mut state) else {
                    return Err(error.into());
                };
                let message =
                    format!("{error}\nThe transcript could not be restored: {restore_error}");
                if is_user_text
                    && state.rows[row_count..]
                        .iter()
                        .any(|row| matches!(row.row, Row::User(_)))
                {
                    // The user row is in the transcript even though its run failed.
                    record_failed_start(&session.dir, &mut state, now, &turn_id, &run_id, message);
                    let _ = state.transcript.sync();
                    return Ok(IntakeAck {
                        accepted: Accepted::Started { run_id, turn_id },
                        intake_id,
                        session_seq: session.next_session_seq_persisted(),
                        last_row_id: state.last_visible,
                        transcript_revision: state.record.transcript_revision,
                    });
                }
                return Err(RuntimeError::Io(message));
            }
        };
        let cancel = CancelToken::new();
        state.run = Some(ActiveRun {
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            cancel: cancel.clone(),
            final_started: false,
            streaming: false,
        });
        let run = Run::new(
            Arc::clone(shared),
            Arc::clone(session),
            run_id.clone(),
            turn_id.clone(),
            cancel,
        );
        session.run_started();
        // Reserve `IntakeAck.session_seq` BEFORE spawning the worker thread so
        // `AgentStart` and `TurnStart` emitted on the worker strictly follow it.
        let ack_session_seq = session.next_session_seq_persisted();
        let spawned = std::thread::Builder::new()
            .name("naru-agent-run".into())
            .spawn(move || runloop::run(run, user_rows, recall_row, entry));
        match spawned {
            Ok(handle) => {
                shared.sync_browser_tab_scope(&session.id, &state);
                state.error = None;
                state.retry = None;
                state.live = None;
                let mut workers = shared.workers.lock().unwrap_or_else(|e| e.into_inner());
                workers.retain(|worker| !worker.is_finished());
                workers.push(handle);
            }
            Err(error) => {
                let message = format!("The run could not be started: {error}");
                state.run = None;
                if let (Some(rollback), Some(removed)) = (rollback, removed) {
                    removed.restore(&mut state);
                    let mut message = message;
                    if let Err(error) = rollback.restore(&mut state) {
                        message
                            .push_str(&format!("\nThe transcript could not be restored: {error}"));
                    }
                    if let Err(error) = session::save(&session.dir, &state.record) {
                        message
                            .push_str(&format!("\nThe saved queue could not be restored: {error}"));
                    }
                    drop(state);
                    session.run_closed();
                    release();
                    return Err(RuntimeError::Io(message));
                }
                // A standard start keeps the attempted turn and marks it as failed.
                record_failed_start(
                    &session.dir,
                    &mut state,
                    now,
                    &turn_id,
                    &run_id,
                    message.clone(),
                );
                let _ = state.transcript.sync();
                let last_row_id = state.last_visible;
                let transcript_revision = state.record.transcript_revision;
                let session_seq = session.next_session_seq_persisted();
                drop(state);
                session.run_closed();
                release();
                if !is_user_text {
                    return Err(RuntimeError::Io(message));
                }
                return Ok(IntakeAck {
                    accepted: Accepted::Started { run_id, turn_id },
                    intake_id,
                    session_seq,
                    last_row_id,
                    transcript_revision,
                });
            }
        }
        let last_row_id = state.last_visible;
        let transcript_revision = state.record.transcript_revision;
        Ok(IntakeAck {
            accepted: Accepted::Started { run_id, turn_id },
            intake_id,
            session_seq: ack_session_seq,
            last_row_id,
            transcript_revision,
        })
    }

    /// Edits a message of the user in place (docs/CEF_R9_SESSIONS.md, 1.3):
    /// the turn of the message and everything after it is removed from the
    /// transcript (the rows go to `.internal\edits` first), the message
    /// with its new text is written in the place of that turn, and a run
    /// starts from it, as `continue` does.
    ///
    /// A run of the session is stopped first and waited for. While the
    /// rewrite is going on `editing` is set under the lock of the session:
    /// the run that was stopped has ended (`busy` is false), no other run
    /// can start (`start_run` refuses) and the rewrite itself holds the
    /// lock, so no thread appends to the transcript before the new file is
    /// in place and the state in memory was built from it.
    pub fn edit_user_message(
        &self,
        id: &str,
        row_id: u64,
        text: &str,
    ) -> Result<EditedMessage, RuntimeError> {
        let shared = &self.shared;
        if shared.closing.load(Ordering::Acquire) {
            return Err(RuntimeError::Closing);
        }
        let text = text.trim();
        if text.chars().count() > MAX_MESSAGE_CHARS {
            return Err(RuntimeError::Edit(EditError::TooLong));
        }
        let session = self.session(id, None)?;
        let mut state = session.lock();
        if state.editing {
            return Err(RuntimeError::Edit(EditError::InProgress));
        }
        // Everything that can be refused is looked at before a run is
        // stopped.
        let plan = edit::plan(&state.rows, row_id).map_err(plan_error)?;
        if text.is_empty() && !plan.carries_attachment() {
            return Err(RuntimeError::Edit(EditError::Empty));
        }
        state.editing = true;
        let now = shared.clock.now_ms();
        stop_session(shared, &session, state, CancelReason::Interrupt, now);
        if !session.wait_closed(EDIT_STOP_TIMEOUT) {
            session.lock().editing = false;
            return Err(RuntimeError::Edit(EditError::StopTimeout));
        }
        let mut state = session.lock();
        let rewritten = if state.run.is_some() {
            Err(RuntimeError::Edit(EditError::StopTimeout))
        } else if shared.closing.load(Ordering::Acquire) {
            Err(RuntimeError::Closing)
        } else {
            self.rewrite(&session, &mut state, row_id, text)
        };
        state.editing = false;
        let rewritten = rewritten?;
        self.edit_fault(EditStep::Start)?;
        self.start_run(&session, state, Initial::EditedUserRow(rewritten.row_id))?;
        Ok(rewritten)
    }

    /// Steps 2 to 6 of the rewrite, with the lock of the session held and
    /// no run going on. An error before the new transcript is in place
    /// changes nothing. After that the state in memory is built from the
    /// files whatever else fails, and the error says what did.
    fn rewrite(
        &self,
        session: &Session,
        state: &mut State,
        row_id: u64,
        text: &str,
    ) -> Result<EditedMessage, RuntimeError> {
        let dir = &session.dir;
        let path = state.transcript.path().to_owned();
        let old = fs::read(&path)?;
        let scanned = transcript::scan(&old);
        let plan = edit::plan(&scanned.rows, row_id).map_err(plan_error)?;
        if text.is_empty() && !plan.carries_attachment() {
            return Err(RuntimeError::Edit(EditError::Empty));
        }
        let now = self.shared.clock.now_ms();
        let cut = usize::try_from(plan.cut)
            .unwrap_or(usize::MAX)
            .min(old.len());
        // Step 3: what is removed is kept first.
        self.edit_fault(EditStep::Backup)?;
        edit::write_backup(dir, &old[cut..], now)?;
        // Step 4: the new transcript, beside the old one, then in its place.
        let metadata_timestamp = state.stamp(now);
        let user = edit::edited_row(&plan.user, text, state.stamp(now));
        let (bytes, user_row) = edit::new_transcript(&old, &plan, &user, metadata_timestamp)?;
        self.edit_fault(EditStep::NewFile)?;
        let temporary = edit::write_new_transcript(&path, &bytes)?;
        if let Err(error) = self.edit_fault(EditStep::Swap) {
            let _ = fs::remove_file(&temporary);
            return Err(error.into());
        }
        edit::swap_in(&temporary, &path)?;
        // From here on the transcript is the new one. The private marks of
        // the removed answers go: new rows reuse their ids.
        feedback::prune_from(dir, plan.cut);
        let mut record = state.record.clone();
        edit::update_record(&mut record, &plan);
        record.updated_at_ms = now;
        let revision = record.transcript_revision;
        // Step 5, then step 6 whether or not it worked.
        let saved = self
            .edit_fault(EditStep::Record)
            .and_then(|()| session::save(dir, &record));
        let rebuilt = self
            .edit_fault(EditStep::Rebuild)
            .and_then(|()| Transcript::open(&path));
        let mut unread = None;
        match rebuilt {
            Ok(loaded) => state.adopt(State::new(record, loaded.transcript, loaded.rows)),
            // The state in memory is out of date and cannot be mended: the
            // next call reads the session from its files.
            Err(error) => {
                self.sessions().remove(&session.id);
                unread = Some(error);
            }
        }
        edit::prune_backups(dir);
        saved?;
        if let Some(error) = unread {
            return Err(error.into());
        }
        let _ = session.next_session_seq_persisted();
        Ok(EditedMessage {
            row_id: user_row,
            transcript_revision: revision,
            removed_turns: plan.removed_turns,
        })
    }

    /// Branches a session from one of its answers (docs/CEF_R9_SESSIONS.md,
    /// 2): a new session whose transcript is the one of the source up to
    /// and including that answer, byte for byte. The source is not touched
    /// and may be running; its lock is held only while its transcript and
    /// settings are read.
    ///
    /// The folder of the new session is made under a temporary name and
    /// takes its name when it is whole: folder, files, transcript,
    /// `session.json`, rename, then the session is taken into memory. A
    /// failure before the rename removes the temporary folder; one after
    /// it removes the new folder. Either way nothing is left.
    pub fn branch_session(
        &self,
        source_id: &str,
        row_id: u64,
        request: BranchRequest<'_>,
    ) -> Result<SessionInfo, RuntimeError> {
        let shared = &self.shared;
        if shared.closing.load(Ordering::Acquire) {
            return Err(RuntimeError::Closing);
        }
        if !session::valid_id(request.new_id) {
            return Err(RuntimeError::Invalid(
                "The session id is not a valid folder name.".into(),
            ));
        }
        let source = self.session(source_id, None)?;
        let (cut, record, settings) = {
            let state = source.lock();
            if state.record.side_chat_parent_id.is_some() {
                return Err(RuntimeError::Branch(BranchError::SideChat));
            }
            if state.editing {
                return Err(RuntimeError::Branch(BranchError::InProgress));
            }
            let old = fs::read(state.transcript.path())?;
            let cut = branch::cut(&old, row_id).map_err(|error| {
                RuntimeError::Branch(match error {
                    CutError::RowGone => BranchError::RowGone,
                    CutError::NotAssistant => BranchError::NotAssistant,
                })
            })?;
            (cut, state.record.clone(), state.settings.clone())
        };
        let too_large = |totals: branch::Totals| {
            RuntimeError::Branch(BranchError::TooLarge {
                files: totals.files,
                bytes: totals.bytes,
            })
        };
        // Nothing is made when the files are too many.
        if let Err(error) = branch::measure(&source.dir) {
            return Err(match error {
                FilesError::TooLarge(totals) => too_large(totals),
                FilesError::Io(error) => error.into(),
            });
        }
        let now = shared.clock.now_ms();
        let temporary = session::sessions_root(&shared.account_root)
            .join(format!(".branch-{}", edit::short_unique()));
        self.build_branch(
            &source.dir,
            &temporary,
            (&record, settings),
            &cut,
            request,
            now,
        )
        .map_err(|error| {
            let _ = fs::remove_dir_all(&temporary);
            match error {
                BuildError::TooLarge(totals) => too_large(totals),
                BuildError::Io(error) => error.into(),
                BuildError::Invalid(message) => RuntimeError::Invalid(message),
            }
        })
    }

    /// The steps of [`Self::branch_session`] after the checks.
    fn build_branch(
        &self,
        source_dir: &Path,
        temporary: &Path,
        (source, settings): (&SessionRecord, SessionSettings),
        cut: &branch::Cut,
        request: BranchRequest<'_>,
        now: i64,
    ) -> Result<SessionInfo, BuildError> {
        let shared = &self.shared;
        let parent = transcript::ParentSession {
            id: source.id.clone(),
            title: request.parent_title.to_owned(),
        };
        self.branch_fault(BranchStep::Folder)?;
        let cwd = session::cwd_for(&shared.account_root, request.project_id)?;
        fs::create_dir(temporary)?;
        branch::make_subfolders(temporary)?;
        self.branch_fault(BranchStep::Files)?;
        branch::copy_files(source_dir, temporary).map_err(|error| match error {
            FilesError::TooLarge(totals) => BuildError::TooLarge(totals),
            FilesError::Io(error) => BuildError::Io(error),
        })?;
        self.branch_fault(BranchStep::Transcript)?;
        let bytes = branch::new_transcript(cut, &parent, now)?;
        edit::write_new(&temporary.join(transcript::FILE_NAME), &bytes)?;
        self.branch_fault(BranchStep::Record)?;
        let record = branch::new_record(source, request.new_id, &cwd, parent, cut, now);
        session::save(temporary, &record)?;
        self.branch_fault(BranchStep::Rename)?;
        let date = session::local_date(now, shared.clock.zone(now).offset_ms);
        let folder = session::folder_name(&date, request.new_id);
        let dir = session::sessions_root(&shared.account_root).join(&folder);
        let _loading = shared.loading.lock().unwrap_or_else(|e| e.into_inner());
        if self.sessions().contains_key(request.new_id)
            || session::find_dir(&shared.account_root, request.new_id)?.is_some()
        {
            return Err(BuildError::Invalid(
                "A session with this id exists already.".into(),
            ));
        }
        fs::rename(temporary, &dir)?;
        let registered = self
            .branch_fault(BranchStep::Register)
            .and_then(|()| Transcript::open(&dir.join(transcript::FILE_NAME)))
            .map(|loaded| {
                let mut state = State::new(record, loaded.transcript, loaded.rows);
                state.settings = settings;
                let session = Session::new(request.new_id, dir.clone(), state);
                let _ = session.next_session_seq_persisted();
                self.sessions().insert(request.new_id.to_owned(), session);
            });
        match registered {
            Ok(()) => Ok(SessionInfo {
                id: request.new_id.to_owned(),
                folder,
                dir,
            }),
            Err(error) => {
                let _ = session::delete_dir(&shared.account_root, &dir, request.new_id);
                Err(error.into())
            }
        }
    }

    /// The injected failure of a test, once.
    #[cfg(test)]
    fn branch_fault(&self, step: BranchStep) -> io::Result<()> {
        let mut fault = self
            .shared
            .branch_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *fault == Some(step) {
            *fault = None;
            return Err(io::Error::other(format!("injected failure at {step:?}")));
        }
        Ok(())
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_self)]
    fn branch_fault(&self, _step: BranchStep) -> io::Result<()> {
        Ok(())
    }

    /// Makes the next branch fail right before `step`.
    #[cfg(test)]
    pub(super) fn fail_branch_at(&self, step: BranchStep) {
        *self
            .shared
            .branch_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(step);
    }

    /// The injected failure of a test, once.
    #[cfg(test)]
    fn edit_fault(&self, step: EditStep) -> io::Result<()> {
        let mut fault = self
            .shared
            .edit_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *fault == Some(step) {
            *fault = None;
            return Err(io::Error::other(format!("injected failure at {step:?}")));
        }
        Ok(())
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_self)]
    fn edit_fault(&self, _step: EditStep) -> io::Result<()> {
        Ok(())
    }

    /// Marks the session as being rewritten, or not, as an edit does.
    #[cfg(test)]
    pub(super) fn set_editing(&self, id: &str, editing: bool) {
        self.session(id, None)
            .expect("the session exists")
            .lock()
            .editing = editing;
    }

    /// Makes the next edit of a user message fail right before `step`.
    #[cfg(test)]
    pub(super) fn fail_edit_at(&self, step: EditStep) {
        *self
            .shared
            .edit_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(step);
    }

    #[cfg(test)]
    pub(super) fn fail_next_steer_save(&self) {
        self.shared.steer_save_fault.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn fail_next_follow_up_save(&self) {
        self.shared
            .follow_up_save_fault
            .store(true, Ordering::Release);
    }

    #[cfg(test)]
    fn check_steer_save_fault(&self) -> io::Result<()> {
        if self.shared.steer_save_fault.swap(false, Ordering::AcqRel) {
            return Err(io::Error::other("injected steer session.json save failure"));
        }
        Ok(())
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_self)]
    fn check_steer_save_fault(&self) -> io::Result<()> {
        Ok(())
    }

    /// The state of a session for a screen.
    pub fn summary(&self, id: &str) -> Result<SessionSummary, RuntimeError> {
        let session = self.session(id, None)?;
        let state = session.lock();
        Ok(state.summary(id, session.current_session_seq()))
    }

    /// The tool call of a subagent that began last and is still going on:
    /// the name of the tool and the title of the call.
    pub(crate) fn subagent_activity(&self, id: &str) -> Option<(String, Option<String>)> {
        let session = self.sessions().get(id).cloned()?;
        let state = session.lock();
        state
            .subagent_tools
            .last()
            .map(|(_, name, title)| (name.clone(), title.clone()))
    }

    /// The rows after the row `after` (from the first row without one), at
    /// most `limit` and never more than [`MAX_ROWS_PER_PAGE`]. `system` rows
    /// are left out, and so is what only a provider needs; the text of a
    /// tool result is cut at [`ROW_TEXT_LIMIT_CHARS`].
    pub fn rows(
        &self,
        id: &str,
        after: Option<u64>,
        limit: usize,
    ) -> Result<RowsPage, RuntimeError> {
        let session = self.session(id, None)?;
        let state = session.lock();
        Ok(rows_locked(&session.dir, &state, after, limit))
    }

    /// `seen_revision` / `after_row_id` 기준 증분 또는 전체 재동기화 (S5-E4).
    pub fn resync_since(
        &self,
        id: &str,
        seen_revision: u64,
        after_row_id: Option<u64>,
        limit: usize,
    ) -> Result<ResyncSnapshot, RuntimeError> {
        let session = self.session(id, None)?;
        let state = session.lock();
        let session_seq = session.current_session_seq();
        let summary = state.summary(id, session_seq);
        let anchor_valid = after_row_id.is_none_or(|after| {
            state
                .rows
                .binary_search_by_key(&after, |stored| stored.id)
                .is_ok()
        });
        let full_reset = state.record.transcript_revision != seen_revision || !anchor_valid;
        let effective_after = if full_reset { None } else { after_row_id };
        let rows = rows_locked(&session.dir, &state, effective_after, limit);
        Ok(ResyncSnapshot {
            summary,
            session_seq,
            rows,
            full_reset,
        })
    }

    /// 재시작 직후 `PendingExecution`이 남아 있는 모든 세션(Claude 포함)의
    /// 미완료 쓰기 도구를 부작용 재실행 없이 안전 마감한다 (S5-E6).
    pub fn reconcile_pending_executions(&self) -> Vec<(String, String)> {
        let shared = &self.shared;
        if shared.closing.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut candidates: Vec<(String, Option<String>)> = self
            .sessions()
            .values()
            .filter_map(|session| {
                let state = session.lock();
                let has_pending = !session::load_pending_executions(&session.dir, &state.record)
                    .is_empty();
                (state.run.is_none() && has_pending).then(|| (session.id.clone(), None))
            })
            .collect();
        if let Ok(entries) = fs::read_dir(session::sessions_root(&shared.account_root)) {
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                let Some(folder) = file_name.to_str() else {
                    continue;
                };
                let Some(id) = session::id_of_folder(folder) else {
                    continue;
                };
                if candidates.iter().any(|(known, _)| known == id) {
                    continue;
                }
                let entry_path = entry.path();
                let Ok(record) = session::load(&entry_path) else {
                    continue;
                };
                if record.id == id
                    && !session::load_pending_executions(&entry_path, &record).is_empty()
                {
                    candidates.push((id.to_owned(), Some(folder.to_owned())));
                }
            }
        }
        candidates.sort_by(|left, right| left.0.cmp(&right.0));
        let now = shared.clock.now_ms();
        let mut reconciled = Vec::new();
        for (id, folder) in candidates {
            let Ok(session) = self.load_session(&id, folder.as_deref(), false) else {
                continue;
            };
            let mut state = session.lock();
            if state.run.is_some() {
                continue;
            }
            let pendings = session::load_pending_executions(&session.dir, &state.record);
            if pendings.is_empty() {
                continue;
            }
            let is_claude = state.record.model.provider == super::provider::CLAUDE_CLI_ID;
            let unresolved = pending_calls(&state.rows).calls;
            let mut wrote_rows = false;
            if unresolved.is_empty() {
                for pending in &pendings {
                    let already_recorded = state.rows.iter().any(|stored| {
                        matches!(&stored.row, Row::ToolResult(row) if row.tool_call_id == pending.call_id)
                    });
                    if !already_recorded {
                        let text = if is_claude {
                            "원래 Claude 연결이 종료되어 도구 반영 여부를 확인할 수 없습니다(Effect::Unknown). 중복 부작용 방지를 위해 재실행하지 않았습니다."
                        } else {
                            gate::NOT_RUN_AFTER_RESTART
                        };
                        let timestamp = state.stamp(now);
                        if state
                            .append(Row::ToolResult(ToolResultRow {
                                timestamp,
                                tool_call_id: pending.call_id.clone(),
                                tool_name: pending.tool_name.clone(),
                                content: vec![ContentPart::text(text)],
                                details: Value::Null,
                                is_error: true,
                                timing: None,
                            }))
                            .is_ok()
                        {
                            wrote_rows = true;
                        }
                    }
                }
            } else {
                for call in unresolved {
                    let is_committed = pendings.iter().any(|pe| pe.call_id == call.id);
                    let text = if is_committed && is_claude {
                        "원래 Claude 연결이 종료되어 도구 반영 여부를 확인할 수 없습니다(Effect::Unknown). 중복 부작용 방지를 위해 재실행하지 않았습니다."
                    } else if is_claude {
                        "원래 Claude 연결이 종료되어 도구 결과를 확인할 수 없습니다. 재실행하지 않았습니다."
                    } else {
                        gate::NOT_RUN_AFTER_RESTART
                    };
                    let timestamp = state.stamp(now);
                    if state
                        .append(Row::ToolResult(ToolResultRow {
                            timestamp,
                            tool_call_id: call.id,
                            tool_name: call.name,
                            content: vec![ContentPart::text(text)],
                            details: Value::Null,
                            is_error: true,
                            timing: None,
                        }))
                        .is_ok()
                    {
                        wrote_rows = true;
                    }
                }
            }
            if let Some((turn_id, run_id)) = open_turn(&state.rows) {
                let timestamp = state.stamp(now);
                if state
                    .append(Row::TurnLifecycle(TurnLifecycleRow {
                        timestamp,
                        event: LifecycleEvent::End,
                        turn_id,
                        run_id,
                        status: Some(SessionStatus::Interrupted),
                    }))
                    .is_ok()
                {
                    wrote_rows = true;
                }
            }
            if wrote_rows && state.transcript.sync().is_err() {
                continue;
            }
            if session::clear_all_pending_executions(&session.dir, &mut state.record).is_err() {
                continue;
            }
            state.record.suspension = None;
            state.record.todos.clear();
            if !state.record.status.is_terminal() {
                state.record.status = SessionStatus::Interrupted;
            }
            if state.save(&session.dir, now).is_ok() {
                let _ = session.next_session_seq_persisted();
                for pending in pendings {
                    reconciled.push((id.clone(), pending.tool_name));
                }
            }
        }
        reconciled
    }

    /// Sets (`"helpful"` or `"improve"`) or takes away (`None`) the private
    /// mark of one finished answer of a session, and answers the mark the
    /// answer has now. The mark goes to one small file of the session folder
    /// and nowhere else: not to the transcript, a provider or a tool. It is
    /// written under the lock of the session, so two screens cannot
    /// interleave, and an edit that removes the answer cannot run meanwhile.
    ///
    /// The screen names the answer it saw (`row_id` and its timestamp
    /// `answer_at`) and the mark it saw on it (`seen`, `None`: none). When
    /// the row is another answer now (an edit reused its id) or the answer
    /// has another mark now (another screen changed it), nothing is changed
    /// and the mark the answer really has is answered with `applied: false`.
    /// A file of marks that is damaged or of an unknown version is not
    /// written over: the error says so.
    pub fn set_feedback(
        &self,
        id: &str,
        row_id: u64,
        answer_at: i64,
        seen: Option<&str>,
        word: Option<&str>,
    ) -> Result<FeedbackChange, RuntimeError> {
        let invalid_word =
            || RuntimeError::Invalid("평가는 '도움 됨'이나 '개선 필요'만 남길 수 있습니다.".into());
        let mark = word
            .map(|word| feedback::parse(word).ok_or_else(invalid_word))
            .transpose()?;
        let seen = seen
            .map(|word| feedback::parse(word).ok_or_else(invalid_word))
            .transpose()?;
        let session = self.session(id, None)?;
        let mut state = session.lock();
        if state.editing {
            return Err(RuntimeError::Edit(EditError::InProgress));
        }
        if state.record.side_chat_parent_id.is_some() {
            return Err(RuntimeError::Invalid(
                "곁대화의 답에는 평가를 남길 수 없습니다.".into(),
            ));
        }
        if !is_ordinary_conversation(&state.record) {
            return Err(RuntimeError::Invalid(
                "일반 대화의 답에만 평가를 남길 수 있습니다.".into(),
            ));
        }
        let found = state
            .rows
            .binary_search_by_key(&row_id, |stored| stored.id)
            .ok()
            .map(|index| &state.rows[index].row);
        // The row is gone or is another answer than the screen saw: the
        // screen is out of date, and the mark of that answer is none.
        let same_answer =
            matches!(found, Some(Row::Assistant(answer)) if answer.timestamp == answer_at);
        if !same_answer {
            return Ok(FeedbackChange {
                mark: None,
                applied: false,
            });
        }
        if !found.is_some_and(feedback::is_final_answer) {
            return Err(RuntimeError::Invalid(
                "완료된 답에만 평가를 남길 수 있습니다.".into(),
            ));
        }
        let change = feedback::change(&session.dir, row_id, answer_at, seen, mark)
            .map_err(|error| RuntimeError::Invalid(error.message()))?;
        if change.applied && change.mark != seen {
            state.feedback_revision = feedback::next_revision();
        }
        Ok(FeedbackChange {
            mark: change.mark,
            applied: change.applied,
        })
    }

    /// Checks, against the stored rows of an ordinary session, that a screen
    /// may name one row as the source of a memory item: a finished answer of
    /// the assistant (`role` "assistant") or a plain text message of the
    /// user (`role` "user": no image, no attachment, not a steering
    /// message). The row is named with its id and its timestamp (an edit
    /// reuses ids), and `shown_start` is the beginning of the text the
    /// screen showed for it; it must match the row, white space aside.
    /// Nothing is written and nothing leaves the process.
    pub fn check_memory_source(
        &self,
        id: &str,
        row_id: u64,
        row_at: i64,
        role: &str,
        shown_start: &str,
    ) -> Result<(), RuntimeError> {
        let gone = || RuntimeError::Invalid(MEMORY_SOURCE_GONE.into());
        let session = self.session(id, None)?;
        let state = session.lock();
        if state.editing {
            return Err(RuntimeError::Edit(EditError::InProgress));
        }
        if !is_ordinary_conversation(&state.record) {
            return Err(RuntimeError::Invalid(
                "일반 대화의 메시지만 기억할 수 있습니다.".into(),
            ));
        }
        let index = state
            .rows
            .binary_search_by_key(&row_id, |stored| stored.id)
            .map_err(|_| gone())?;
        if shown_start.chars().take(301).count() > 300 {
            return Err(gone());
        }
        let shown = collapse_white_space(shown_start);
        if shown.is_empty() {
            return Err(gone());
        }
        let visible = match (role, &state.rows[index].row) {
            ("assistant", row @ Row::Assistant(answer)) if answer.timestamp == row_at => {
                if !feedback::is_final_answer(row) {
                    return Err(RuntimeError::Invalid(
                        "완료된 답만 기억할 수 있습니다.".into(),
                    ));
                }
                visible_answer_text(&answer.content)
            }
            ("user", Row::User(user)) if user.timestamp == row_at => {
                let attached = index > 0
                    && matches!(
                        &state.rows[index - 1].row,
                        Row::UserMessageMetadata(meta) if !meta.attachments.is_empty()
                    );
                if user.is_steer()
                    || attached
                    || user
                        .content
                        .iter()
                        .any(|part| matches!(part, ContentPart::Image { .. }))
                {
                    return Err(RuntimeError::Invalid(
                        "첨부나 끼어들기 메시지는 기억할 수 없습니다.".into(),
                    ));
                }
                joined_text(&user.content)
            }
            _ => return Err(gone()),
        };
        if collapse_white_space(&visible).starts_with(&shown) {
            Ok(())
        } else {
            Err(gone())
        }
    }

    /// One row in full: the whole text of a tool result.
    pub fn row(&self, id: &str, row_id: u64) -> Result<Option<Value>, RuntimeError> {
        let session = self.session(id, None)?;
        let state = session.lock();
        Ok(state
            .rows
            .binary_search_by_key(&row_id, |stored| stored.id)
            .ok()
            .and_then(|index| project_row(&state.rows[index], true)))
    }

    /// The file a path relative to the session folder names; see
    /// [`resolve_session_file`].
    pub fn session_file(&self, id: &str, relative: &str) -> Result<PathBuf, RuntimeError> {
        let session = self.session(id, None)?;
        resolve_session_file(&session.dir, relative).map_err(RuntimeError::Invalid)
    }

    /// Waits until no run of the session is going on and the last event of
    /// the last one was delivered. Returns `false` when `timeout` passed
    /// first.
    pub fn wait_idle(&self, id: &str, timeout: Duration) -> bool {
        let Ok(session) = self.session(id, None) else {
            return true;
        };
        session.wait_closed(timeout)
    }

    /// Hands a system message of the host to the model of a running
    /// session; see [`SessionNotifier::system_message`].
    pub fn post_system_message(&self, id: &str, kind: &str, content: &str) -> bool {
        self.shared
            .post_system_message(id, kind, content.to_owned(), None)
    }

    /// The number of runs that are going on.
    pub fn active_runs(&self) -> usize {
        self.shared.active_runs.load(Ordering::Acquire)
    }

    /// Stops every run and waits for their threads. No run starts
    /// afterwards. A run that is going on is not ended in the record of its
    /// session: the session stays `running` (and what it was written down
    /// as stays in the transcript, nothing is added), and with the setting
    /// `resume_after_restart` the next start goes on with it
    /// (docs/CEF_R9_SESSIONS.md, 5). A session that waits for an answer of
    /// the user keeps waiting: its run ends, the question stays in
    /// `session.json` and is shown again at the next start. A run the user
    /// stopped before and, with the setting off, every run end as a stop
    /// by the user (`interrupted`).
    pub fn shutdown(&self) {
        self.shared.closing.store(true, Ordering::Release);
        let keep = self.shared.agent_settings().resume_after_restart;
        let sessions: Vec<Arc<Session>> = self.sessions().values().cloned().collect();
        for session in sessions {
            let mut state = session.lock();
            let waits = state.record.status == SessionStatus::Suspended
                && state
                    .record
                    .suspension
                    .as_ref()
                    .is_some_and(|suspension| !suspension.is_resolved());
            let goes_on = keep
                && state.record.status == SessionStatus::Running
                && state
                    .run
                    .as_ref()
                    .is_some_and(|run| !run.cancel.is_cancelled());
            if (waits || goes_on) && state.run.is_some() {
                state.detach = true;
            }
            stop_run(&mut state, CancelReason::Interrupt);
            drop(state);
            session.answered.notify_all();
        }
        let workers = std::mem::take(
            &mut *self
                .shared
                .workers
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        // The hidden contexts close first: a run that waits for one ends.
        if let Some(browser) = &self.shared.browser {
            browser.shutdown();
        }
        for worker in workers {
            let _ = worker.join();
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn rows_locked(dir: &Path, state: &State, after: Option<u64>, limit: usize) -> RowsPage {
    let limit = limit.clamp(1, MAX_ROWS_PER_PAGE);
    let start = match after {
        Some(after) => state.rows.partition_point(|stored| stored.id <= after),
        None => 0,
    };
    let mut rows = Vec::new();
    let mut answers = Vec::new();
    let mut more = false;
    for stored in &state.rows[start..] {
        let Some(row) = project_row(stored, false) else {
            continue;
        };
        if rows.len() == limit {
            more = true;
            break;
        }
        rows.push(row);
        if let (true, Row::Assistant(answer)) =
            (feedback::is_final_answer(&stored.row), &stored.row)
        {
            answers.push((stored.id, answer.timestamp));
        }
    }
    // One read of the small file for the whole page, and only when the
    // page has an answer a mark could belong to. A file that cannot be
    // used is no marks: the page still opens. A mark counts only for the
    // answer it was left on (its timestamp), not for a later row that
    // reuses the id.
    let mut marks = serde_json::Map::new();
    if !answers.is_empty() && is_ordinary_conversation(&state.record) {
        let stored_marks = feedback::shown(dir);
        for (row_id, at) in answers {
            if let Some(mark) = stored_marks.get(&row_id).filter(|mark| mark.at == at) {
                marks.insert(row_id.to_string(), json!(mark.word));
            }
        }
    }
    RowsPage {
        rows,
        more,
        feedback: Value::Object(marks),
    }
}

/// A row as a screen gets it: with its `id`, without `providerData`. `None`
/// for a `system` row. Unless `full`, the text of a tool result is cut and
/// the row then says `truncated: true`.
fn project_row(stored: &StoredRow, full: bool) -> Option<Value> {
    if matches!(stored.row, Row::System(_)) {
        return None;
    }
    if let Row::SystemMessage(row) = &stored.row {
        if let Some(done) = &row.subagent_done {
            return Some(json!({
                "id": stored.id, "role": "system-message", "timestamp": row.timestamp,
                "kind": row.kind, "subagent_done": done.mark,
            }));
        }
        if let Some(mark) = &row.routine_notification {
            return Some(json!({
                "id": stored.id, "role": "system-message", "timestamp": row.timestamp,
                "kind": row.kind, "routine_notification": mark,
            }));
        }
    }
    let mut value = serde_json::to_value(&stored.row).ok()?;
    let fields = value.as_object_mut()?;
    fields.insert("id".into(), json!(stored.id));
    fields.remove("providerData");
    if matches!(stored.row, Row::User(_)) {
        let empty_meta = fields
            .get_mut("metadata")
            .and_then(Value::as_object_mut)
            .is_some_and(|meta| {
                meta.remove("queuedIntakeId");
                meta.is_empty()
            });
        if empty_meta {
            fields.remove("metadata");
        }
    }
    if !full && matches!(stored.row, Row::ToolResult(_)) {
        let mut left = ROW_TEXT_LIMIT_CHARS;
        let mut truncated = false;
        if let Some(parts) = fields.get_mut("content").and_then(Value::as_array_mut) {
            for part in parts {
                let Some(text) = part.get("text").and_then(Value::as_str) else {
                    continue;
                };
                let count = text.chars().count();
                if count > left {
                    let cut: String = text.chars().take(left).collect();
                    part["text"] = json!(cut);
                    truncated = true;
                    left = 0;
                } else {
                    left -= count;
                }
            }
        }
        if truncated {
            fields.insert("truncated".into(), json!(true));
        }
    }
    Some(value)
}

/// The real path of a file of a session that a screen may be given. The
/// path is relative to the session folder, written with `/` or `\`, and must
/// lead into `artifacts`, `tmp` or `attachments`; the file it names must
/// exist and really lie inside the session folder (a link that leads out of
/// it is refused). The error is a text for a log, not for a user.
pub fn resolve_session_file(session_dir: &Path, relative: &str) -> Result<PathBuf, String> {
    let refuse = |reason: &str| Err(format!("not a session file ({reason}): {relative}"));
    if relative.is_empty() || relative.contains('\0') || relative.contains(':') {
        return refuse("the path is not a relative path");
    }
    let given = Path::new(relative);
    let mut names = Vec::new();
    for part in given.components() {
        match part {
            Component::Normal(name) => names.push(name),
            Component::CurDir => {}
            _ => return refuse("the path leaves the session folder"),
        }
    }
    let first = names
        .first()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let known = SESSION_SUBDIRS.iter().any(|name| {
        if cfg!(windows) {
            first.eq_ignore_ascii_case(name)
        } else {
            first == *name
        }
    });
    if !known || names.len() < 2 {
        return refuse("only files below artifacts, tmp and attachments are served");
    }
    let joined: PathBuf = names.iter().collect();
    let Ok(real) = std::fs::canonicalize(session_dir.join(joined)) else {
        return refuse("there is no such file");
    };
    if !real.is_file() {
        return refuse("it is not a file");
    }
    if !is_within(&real, &real_path(session_dir)) {
        return refuse("the file is outside of the session folder");
    }
    Ok(real)
}
