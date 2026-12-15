//! The session folder and `session.json` (docs/CEF_R2_AGENT_RUNTIME.md, 2.2).
//!
//! The account root is `<profile>\naru\ai\`. A session lives in
//! `<account root>\sessions\<YYYY-MM-DD>_<session id>\`; the date is the
//! local date of the day it was made.

use super::model_options::ThinkingLevel;
use super::permission::PermissionConfig;
use super::transcript::{self, QueuedMessage, SteeringItem};
use crate::ai_workspace::replace_file;
use crate::local_time::{civil_from_days, DAY_MS};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const VERSION: u32 = 1;
pub const SESSION_FILE: &str = "session.json";
pub const SESSION_SEQ_FILE: &str = "session_seq";
pub const PENDING_EXECUTIONS_FILE: &str = "pending_executions.json";
pub const SESSIONS_DIR: &str = "sessions";
pub const PROJECTS_DIR: &str = "projects";
/// The working directory of a conversation without a project.
pub const HOME_DIR: &str = "home";
pub const ATTACHMENTS_DIR: &str = "attachments";
pub const ARTIFACTS_DIR: &str = "artifacts";
pub const TMP_DIR: &str = "tmp";
/// The three folders of a session a relative tool path may start with.
pub const SESSION_SUBDIRS: [&str; 3] = [ARTIFACTS_DIR, ATTACHMENTS_DIR, TMP_DIR];

/// How many times a run is taken up again after a restart of the
/// application before the session is given up as `errored`
/// (docs/CEF_R9_SESSIONS.md, 5). The count is `resume_attempts`.
pub const MAX_RESUME_ATTEMPTS: u32 = 3;

/// A session left `running` is taken up at the start of the application
/// only when it was written to within this time. A run that was cut long
/// ago (a crash weeks back, found by a newer build) does not start by
/// itself: it is `interrupted` like before, and the user goes on with it.
/// Naru's own rule; the service the behaviour is taken from restarts at
/// once and has no such case.
pub const RESUME_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;

/// Far above any real `session.json`; the stored prompt is its largest part.
const MAX_SESSION_FILE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Idle,
    Running,
    Suspended,
    Errored,
    Interrupted,
    Aborted,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Suspended => "suspended",
            Self::Errored => "errored",
            Self::Interrupted => "interrupted",
            Self::Aborted => "aborted",
        }
    }

    /// `idle`, `errored`, `interrupted` and `aborted`: no run is going on.
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Running | Self::Suspended)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PermissionMode {
    #[serde(rename = "read-only")]
    ReadOnly,
    #[default]
    #[serde(rename = "guard")]
    Guard,
    #[serde(rename = "full-access")]
    FullAccess,
}

impl PermissionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Guard => "guard",
            Self::FullAccess => "full-access",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "read-only" => Some(Self::ReadOnly),
            "guard" => Some(Self::Guard),
            "full-access" => Some(Self::FullAccess),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider: String,
    pub id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolState {
    #[serde(default)]
    pub loaded_mcp_tools: Vec<String>,
    /// The `SKILL.md` files the model has read, as `skill_store::path_key`
    /// writes them (docs/CEF_R7_SKILLS.md, 3).
    #[serde(default)]
    pub read_skills: Vec<String>,
    /// The signatures of the skill notices already sent, so the same set is
    /// not announced twice. Absent from the file while there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sent_skill_signatures: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

impl TodoStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: String,
    pub content: String,
    pub status: TodoStatus,
}

/// Whether the agent opened a tab or was lent one of the user's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabOwnership {
    /// Opened with `openTab`, or a popup of such a tab. Closed with the
    /// session.
    Owned,
    /// A tab of the user that was attached. Only ever detached.
    Borrowed,
}

impl TabOwnership {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owned => "owned",
            Self::Borrowed => "borrowed",
        }
    }
}

/// How a tab came into the tab table of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabSource {
    OpenTab,
    Attachment,
    Popup,
}

impl TabSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenTab => "open_tab",
            Self::Attachment => "attachment",
            Self::Popup => "popup",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

/// The viewport a tab is taken to have when its own is unknown or too small
/// to be the real one (Naru runtime specification, 3.7).
pub const DEFAULT_VIEWPORT: Viewport = Viewport {
    width: 1440,
    height: 900,
};
pub const MIN_VIEWPORT: Viewport = Viewport {
    width: 960,
    height: 540,
};

/// The last snapshot of a tab: what the next one is compared with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRecord {
    /// The options the snapshot was taken with.
    pub key: String,
    pub url: String,
    pub tree: String,
}

/// One row of the tab table of a session (docs/CEF_R3_REPL.md, 5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabRecord {
    /// The CDP target id. It names the tab only while the browser runs.
    pub target_id: String,
    pub url: String,
    pub title: String,
    pub ownership: TabOwnership,
    pub source: TabSource,
    pub viewport: Viewport,
    #[serde(default)]
    pub icon_url: Option<String>,
    #[serde(default)]
    pub last_snapshot: Option<SnapshotRecord>,
}

/// What a session waits for the user with (docs/CEF_R4_PERMISSIONS.md, 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SuspensionKind {
    /// May the agent do this? Asked by the permission check.
    #[serde(rename = "approval")]
    Approval,
    /// The final confirmation of an action (`request_action_confirmation`).
    #[serde(rename = "action-confirmation")]
    ActionConfirmation,
    /// Questions of the model (`ask_user_question`).
    #[serde(rename = "ask-user-question")]
    AskUserQuestion,
}

impl SuspensionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::ActionConfirmation => "action-confirmation",
            Self::AskUserQuestion => "ask-user-question",
        }
    }
}

/// A request of a tool call the user has answered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answered {
    pub kind: SuspensionKind,
    pub request: Value,
    pub response: Value,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionEffect {
    Read,
    #[default]
    Mutating,
}

/// Pre-exec 2-phase idempotency journal record committed immediately before
/// dispatching a mutating host/CLI tool so crash recovery never replays it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingExecution {
    pub run_id: String,
    pub call_id: String,
    pub provider_call_id: String,
    pub tool_name: String,
    pub args_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_digest: Option<String>,
    pub assistant_row: u64,
    pub committed_at_ms: i64,
}

impl PendingExecution {
    pub fn effect(&self) -> ExecutionEffect {
        ExecutionEffect::Mutating
    }

    pub fn for_host_tool(
        run_id: String,
        call_id: String,
        tool_name: String,
        args_digest: String,
        assistant_row: u64,
        committed_at_ms: i64,
    ) -> Self {
        Self {
            run_id,
            provider_call_id: call_id.clone(),
            call_id,
            tool_name,
            args_digest,
            approval_digest: None,
            assistant_row,
            committed_at_ms,
        }
    }
}

/// The one thing a session waits for the user with. It stays in
/// `session.json` after it was answered, so the tool call that asked gets
/// the same answer when it asks the same thing again (after a restart the
/// call is run once more).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Suspension {
    pub id: String,
    pub kind: SuspensionKind,
    /// The tool call that waits.
    pub tool_call_id: String,
    /// What is asked: the request of an approval, the title, message and
    /// artifact of a confirmation, or the questions.
    pub request: Value,
    pub created_at_ms: i64,
    /// Deadline after which an unanswered approval lease has expired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    /// True until an approved tool crosses its durable dispatch boundary.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pre_execution: bool,
    /// The assistant transcript row that requested this call. Older records
    /// without it cannot prove that an answered approval is safe to replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_row: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at_ms: Option<i64>,
    /// What the same tool call asked before this, with the answers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<Answered>,
}

impl Suspension {
    pub fn is_resolved(&self) -> bool {
        self.response.is_some()
    }

    /// The answer this tool call already has to this request.
    pub fn answer_to(&self, kind: SuspensionKind, request: &Value) -> Option<&Value> {
        if self.kind == kind && self.request == *request {
            if let Some(response) = &self.response {
                return Some(response);
            }
        }
        self.earlier
            .iter()
            .find(|answered| answered.kind == kind && answered.request == *request)
            .map(|answered| &answered.response)
    }
}

/// The value of [`Imported::from`] for the messages of a conversation of
/// `workspace.json`.
pub const IMPORTED_FROM_WORKSPACE: &str = "workspace-v2";

/// The first rows of the transcript were not written by a run: they are
/// messages that were moved here from somewhere else
/// (docs/CEF_CUTOVER.md, 3.2). Their timestamps are not the times the
/// messages were written at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Imported {
    /// Where the rows came from: [`IMPORTED_FROM_WORKSPACE`].
    pub from: String,
    /// When they were moved.
    pub at_ms: i64,
    /// The turns among them: a question with its answer.
    pub turns: u64,
    /// The length of `messages.jsonl` when they had been written. A
    /// transcript that is longer has rows of runs after them.
    pub bytes: u64,
}

/// The session row: what is stored in the local session index.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub version: u32,
    pub id: String,
    pub status: SessionStatus,
    pub permission_mode: PermissionMode,
    pub cwd: String,
    pub parent_id: Option<String>,
    /// The conversation whose context seeded this independently run side chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) side_chat_parent_id: Option<String>,
    /// The parent's shared prompt segment at the time of creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) side_chat_system_shared: Option<String>,
    pub routine_id: Option<String>,
    /// The model is told to ask before an action that cannot be taken back
    /// and is given `request_action_confirmation` for it.
    pub final_confirm: bool,
    /// The permission settings of this session: what "do not ask again"
    /// remembered. They are laid over those of the account.
    #[serde(default, skip_serializing_if = "PermissionConfig::is_empty")]
    pub permission: PermissionConfig,
    pub model: ModelRef,
    /// How hard the model thinks, when the user chose a level for this
    /// session (docs/CEF_R9_SESSIONS.md, 4). Absent, and left out, when
    /// nothing was chosen: the requests are then as they were before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<ThinkingLevel>,
    /// The faster tier, when the user chose it (or its absence) for this
    /// session. Absent, and left out, when nothing was chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_mode: Option<bool>,
    #[serde(default)]
    pub tool_state: ToolState,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default)]
    pub prompt_signature: String,
    /// The parent prompt and tool specs a fork keeps for all of its runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fork: Option<super::fork_self::ForkState>,
    #[serde(default)]
    pub todos: Vec<TodoItem>,
    /// Follow-up messages that wait for the run to finish.
    #[serde(default)]
    pub queued_messages: Vec<QueuedMessage>,
    /// Steering messages that wait for the end of the turn.
    #[serde(default)]
    pub steering_messages: Vec<SteeringItem>,
    /// Host deliveries are kept apart from the editable user queues.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_subagent_events: Vec<transcript::PendingSubagentEvent>,
    /// The tabs the `repl` tool of this session works with, in the order of
    /// `tabs` in the REPL, and the one that is `page` when nothing else
    /// says so.
    #[serde(default)]
    pub tabs: Vec<TabRecord>,
    #[serde(default)]
    pub active_tab: Option<String>,
    /// What the session waits for the user with, or what it last waited
    /// for.
    #[serde(default)]
    pub suspension: Option<Suspension>,
    /// Pre-exec 2-phase idempotency record written before running a mutating tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_execution: Option<PendingExecution>,
    /// The runs taken up again after a restart so far; set back to 0 when a
    /// run ends by itself (completed, failed or stopped by the user).
    #[serde(default)]
    pub resume_attempts: u32,
    /// Set when the first rows of the transcript were moved here from the
    /// old structure. Absent in every other session and left out then, so
    /// such a session is stored as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported: Option<Imported>,
    /// How many times the transcript was rewritten by an edit of a user
    /// message (docs/CEF_R9_SESSIONS.md, 1.3). Absent, and left out, in a
    /// session that was never edited.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub transcript_revision: u64,
    /// The session this one was branched from (docs/CEF_R9_SESSIONS.md, 2),
    /// with its title at that time. Absent, and left out, in every other
    /// session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branched_from: Option<transcript::ParentSession>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// A name that is safe as one path component: letters, digits, `-` and `_`.
pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// `YYYY-MM-DD` of the local day `utc_ms` falls on.
pub fn local_date(utc_ms: i64, offset_ms: i64) -> String {
    let (year, month, day) = civil_from_days((utc_ms + offset_ms).div_euclid(DAY_MS));
    format!("{year:04}-{month:02}-{day:02}")
}

pub fn sessions_root(account_root: &Path) -> PathBuf {
    account_root.join(SESSIONS_DIR)
}

pub fn folder_name(date: &str, id: &str) -> String {
    format!("{date}_{id}")
}

fn is_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// The session id of a folder name `<YYYY-MM-DD>_<id>`.
pub fn id_of_folder(name: &str) -> Option<&str> {
    let (date, id) = name.split_at_checked(10)?;
    let id = id.strip_prefix('_')?;
    (is_date(date) && valid_id(id)).then_some(id)
}

/// The folder of a session by its id, when it exists.
pub fn find_dir(account_root: &Path, id: &str) -> io::Result<Option<PathBuf>> {
    if !valid_id(id) {
        return Ok(None);
    }
    let entries = match fs::read_dir(sessions_root(account_root)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_str().and_then(id_of_folder) == Some(id) && entry.file_type()?.is_dir() {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

/// The working directory of a session: the folder of its project, or
/// `home` below the account root. It is created when it is missing. The
/// account root itself is not a working directory: Naru keeps its own state
/// files directly in it (docs/CEF_R2_AGENT_RUNTIME.md, 7).
pub fn cwd_for(account_root: &Path, project_id: Option<&str>) -> io::Result<PathBuf> {
    let cwd = match project_id {
        Some(id) if valid_id(id) => account_root.join(PROJECTS_DIR).join(id),
        Some(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the project id is not a valid folder name",
            ))
        }
        None => account_root.join(HOME_DIR),
    };
    fs::create_dir_all(&cwd)?;
    Ok(cwd)
}

/// Makes the folder of a new session with its three subfolders, an empty
/// transcript and `session.json`.
pub fn create_dir(account_root: &Path, date: &str, record: &SessionRecord) -> io::Result<PathBuf> {
    if !valid_id(&record.id) || !is_date(date) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the session id is not a valid folder name",
        ));
    }
    let root = sessions_root(account_root);
    fs::create_dir_all(&root)?;
    let dir = root.join(folder_name(date, &record.id));
    fs::create_dir(&dir)?;
    for name in SESSION_SUBDIRS {
        fs::create_dir(dir.join(name))?;
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(transcript::FILE_NAME))?;
    save(&dir, record)?;
    Ok(dir)
}

pub fn load(dir: &Path) -> io::Result<SessionRecord> {
    load_from_file(File::open(dir.join(SESSION_FILE))?)
}

pub(crate) fn load_from_file(file: File) -> io::Result<SessionRecord> {
    let too_large = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "session.json is larger than a session file can be",
        )
    };
    let length = file.metadata()?.len();
    if length > MAX_SESSION_FILE_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(length as usize);
    file.take(MAX_SESSION_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SESSION_FILE_BYTES {
        return Err(too_large());
    }
    let record: SessionRecord = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if record.version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported session.json version {}", record.version),
        ));
    }
    Ok(record)
}

static SESSION_SEQ_LOCK: Mutex<()> = Mutex::new(());
static PENDING_EXECUTIONS_LOCK: Mutex<()> = Mutex::new(());

fn load_session_seq_unlocked(dir: &Path) -> u64 {
    fs::read_to_string(dir.join(SESSION_SEQ_FILE))
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

pub(super) fn load_session_seq(dir: &Path) -> u64 {
    let _guard = SESSION_SEQ_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    load_session_seq_unlocked(dir)
}

pub(super) fn save_session_seq(dir: &Path, seq: u64) {
    if seq == 0 || !dir.is_dir() {
        return;
    }
    let _guard = SESSION_SEQ_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let current = load_session_seq_unlocked(dir);
    if seq <= current {
        return;
    }
    let path = dir.join(SESSION_SEQ_FILE);
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let temporary = dir.join(format!("{SESSION_SEQ_FILE}.swp-{}", &unique[..12]));
    let text = seq.to_string();
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| file.write_all(text.as_bytes()).and_then(|()| file.sync_all()))
        .and_then(|()| replace_file(&temporary, &path));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
}

fn load_pending_executions_unlocked(dir: &Path, record: &SessionRecord) -> Vec<PendingExecution> {
    let mut items: Vec<PendingExecution> = fs::read(dir.join(PENDING_EXECUTIONS_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    if let Some(single) = &record.pending_execution {
        if !items.iter().any(|item| item.call_id == single.call_id) {
            items.push(single.clone());
        }
    }
    items
}

fn write_pending_executions_unlocked(dir: &Path, items: &[PendingExecution]) -> io::Result<()> {
    let path = dir.join(PENDING_EXECUTIONS_FILE);
    if items.is_empty() {
        return match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        };
    }
    let bytes = serde_json::to_vec(items).map_err(io::Error::other)?;
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let temporary = dir.join(format!("{PENDING_EXECUTIONS_FILE}.swp-{}", &unique[..12]));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| file.write_all(&bytes).and_then(|()| file.sync_all()))
        .and_then(|()| replace_file(&temporary, &path));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

pub(super) fn load_pending_executions(dir: &Path, record: &SessionRecord) -> Vec<PendingExecution> {
    let _guard = PENDING_EXECUTIONS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    load_pending_executions_unlocked(dir, record)
}

#[cfg(test)]
pub(super) fn save_pending_executions(dir: &Path, items: &[PendingExecution]) -> io::Result<()> {
    let _guard = PENDING_EXECUTIONS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    write_pending_executions_unlocked(dir, items)
}

pub(super) fn record_pending_execution(
    dir: &Path,
    record: &mut SessionRecord,
    entry: PendingExecution,
) -> io::Result<()> {
    let _guard = PENDING_EXECUTIONS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut items = load_pending_executions_unlocked(dir, record);
    if let Some(existing) = items.iter_mut().find(|item| item.call_id == entry.call_id) {
        *existing = entry.clone();
    } else {
        items.push(entry.clone());
    }
    write_pending_executions_unlocked(dir, &items)?;
    record.pending_execution = Some(entry);
    Ok(())
}

pub(super) fn remove_pending_execution(
    dir: &Path,
    record: &mut SessionRecord,
    call_id: &str,
) -> io::Result<bool> {
    let _guard = PENDING_EXECUTIONS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut items = load_pending_executions_unlocked(dir, record);
    let before_len = items.len();
    items.retain(|item| item.call_id != call_id);
    let record_matched = record
        .pending_execution
        .as_ref()
        .is_some_and(|pe| pe.call_id == call_id);
    if items.len() == before_len && !record_matched {
        return Ok(false);
    }
    write_pending_executions_unlocked(dir, &items)?;
    record.pending_execution = items.last().cloned();
    Ok(true)
}

pub(super) fn clear_all_pending_executions(
    dir: &Path,
    record: &mut SessionRecord,
) -> io::Result<()> {
    let _guard = PENDING_EXECUTIONS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    write_pending_executions_unlocked(dir, &[])?;
    record.pending_execution = None;
    Ok(())
}

/// Writes `session.json` beside the old one and puts it in its place in one
/// step, so a reader sees the old file or the new one, never half of one.
pub fn save(dir: &Path, record: &SessionRecord) -> io::Result<()> {
    let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
    let path = dir.join(SESSION_FILE);
    // A short name: the folder of a session is deep already, and Windows
    // limits the length of a path.
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let temporary = dir.join(format!("{SESSION_FILE}.tmp-{}", &unique[..12]));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| file.write_all(&bytes).and_then(|()| file.sync_all()))
        .and_then(|()| replace_file(&temporary, &path));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// A session that was `running` when the application last stopped becomes
/// `interrupted`. One that waits for an answer of the user stays
/// `suspended`: the answer is still wanted, and when it comes the tool call
/// that asked is taken up again (docs/CEF_R4_PERMISSIONS.md, 3). Returns
/// whether the record changed.
pub fn mark_interrupted_if_stale(record: &mut SessionRecord, now_ms: i64) -> bool {
    if record.status.is_terminal() {
        return false;
    }
    let waiting = record.status == SessionStatus::Suspended
        && record.suspension.as_ref().is_some_and(|suspension| {
            !suspension.is_resolved()
                && suspension
                    .expires_at_ms
                    .is_none_or(|deadline| now_ms < deadline)
        });
    if waiting {
        return false;
    }
    record.status = SessionStatus::Interrupted;
    record.suspension = None;
    record.updated_at_ms = now_ms;
    true
}

/// Deletes the folder of a session. Nothing is deleted unless `dir` is a
/// real folder directly below `<account root>\sessions\` whose name is the
/// folder name of `id`.
pub fn delete_dir(account_root: &Path, dir: &Path, id: &str) -> io::Result<()> {
    let refuse = |reason: &str| {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing to delete {}: {reason}", dir.display()),
        ))
    };
    let Some(name) = dir.file_name().and_then(|name| name.to_str()) else {
        return refuse("it has no folder name");
    };
    if id_of_folder(name) != Some(id) {
        return refuse("its name is not the folder name of this session");
    }
    let metadata = match fs::symlink_metadata(dir) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
        return refuse("it is not a plain folder");
    }
    // A junction or a link anywhere on the way would make the real location
    // differ from `sessions\<name>`.
    let root = fs::canonicalize(sessions_root(account_root))?;
    if fs::canonicalize(dir)? != root.join(name) {
        return refuse("it is not directly below the sessions folder");
    }
    fs::remove_dir_all(dir)
}

#[cfg(test)]
pub(crate) fn sample_record(id: &str, cwd: &Path) -> SessionRecord {
    SessionRecord {
        version: VERSION,
        id: id.into(),
        status: SessionStatus::Idle,
        permission_mode: PermissionMode::Guard,
        cwd: cwd.to_string_lossy().into_owned(),
        parent_id: None,
        side_chat_parent_id: None,
        side_chat_system_shared: None,
        routine_id: None,
        final_confirm: false,
        permission: PermissionConfig::default(),
        model: ModelRef {
            provider: "scripted".into(),
            id: "test-model".into(),
        },
        thinking_level: None,
        fast_mode: None,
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
        created_at_ms: 10,
        updated_at_ms: 10,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;
    use crate::agent_rt::transcript::ContentPart;
    use serde_json::json;

    #[test]
    fn session_json_has_the_fields_of_the_contract() {
        let dir = TestDir::new();
        let mut record = sample_record("s-1", dir.path());
        record.todos.push(TodoItem {
            id: "1".into(),
            content: "할 일".into(),
            status: TodoStatus::InProgress,
        });
        record.queued_messages.push(QueuedMessage {
            intake_id: String::new(),
            routine_notification: None,
            timestamp: 5,
            content: vec![ContentPart::text("나중에")],
            attachments: Vec::new(),
            notes: Vec::new(),
        });
        let value = serde_json::to_value(&record).unwrap();
        assert_eq!(
            value,
            json!({
                "version": 1, "id": "s-1", "status": "idle", "permission_mode": "guard",
                "cwd": dir.path().to_string_lossy(), "parent_id": null, "routine_id": null,
                "final_confirm": false,
                "model": {"provider": "scripted", "id": "test-model"},
                "tool_state": {"loaded_mcp_tools": [], "read_skills": []},
                "system_prompt": "", "prompt_signature": "",
                "todos": [{"id": "1", "content": "할 일", "status": "in_progress"}],
                "queued_messages": [{"timestamp": 5, "content": [{"type": "text", "text": "나중에"}]}],
                "steering_messages": [],
                "tabs": [], "active_tab": null,
                "suspension": null, "resume_attempts": 0,
                "created_at_ms": 10, "updated_at_ms": 10
            })
        );
        for (mode, text) in [
            (PermissionMode::ReadOnly, "read-only"),
            (PermissionMode::Guard, "guard"),
            (PermissionMode::FullAccess, "full-access"),
        ] {
            assert_eq!(serde_json::to_value(mode).unwrap(), json!(text));
            assert_eq!(PermissionMode::parse(text), Some(mode));
            assert_eq!(mode.as_str(), text);
        }
        assert_eq!(PermissionMode::parse("Guard"), None);
        assert_eq!(PermissionMode::default(), PermissionMode::Guard);
    }

    #[test]
    fn a_new_session_gets_its_folder_and_is_read_back() {
        let root = TestDir::new();
        let record = sample_record("0b9c0d7e-6f1a-4d55-9d0e-3f6f6b1f0a11", root.path());
        let dir = create_dir(root.path(), "2026-11-13", &record).unwrap();
        assert_eq!(
            dir,
            root.path()
                .join("sessions")
                .join("2026-11-13_0b9c0d7e-6f1a-4d55-9d0e-3f6f6b1f0a11")
        );
        for name in ["attachments", "artifacts", "tmp"] {
            assert!(dir.join(name).is_dir());
        }
        assert_eq!(fs::read(dir.join("messages.jsonl")).unwrap(), b"");
        assert_eq!(load(&dir).unwrap(), record);
        assert_eq!(
            find_dir(root.path(), &record.id).unwrap().as_deref(),
            Some(dir.as_path())
        );
        assert_eq!(find_dir(root.path(), "other").unwrap(), None);
        assert_eq!(find_dir(root.path(), "../x").unwrap(), None);
        // The same session cannot be made twice.
        assert!(create_dir(root.path(), "2026-11-13", &record).is_err());
        // An id that is not one path component is refused.
        let mut bad = record.clone();
        bad.id = "..\\escape".into();
        assert!(create_dir(root.path(), "2026-11-13", &bad).is_err());
    }

    #[test]
    fn saving_replaces_the_file_and_leaves_no_temporary_file() {
        let root = TestDir::new();
        let mut record = sample_record("s-2", root.path());
        let dir = create_dir(root.path(), "2026-11-13", &record).unwrap();
        record.status = SessionStatus::Running;
        record.system_prompt = "x".repeat(100_000);
        save(&dir, &record).unwrap();
        assert_eq!(load(&dir).unwrap(), record);
        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().all(|name| !name.contains(".tmp-")),
            "{names:?}"
        );
        // A file of another version is not read as this one.
        fs::write(
            dir.join(SESSION_FILE),
            serde_json::to_vec(&json!({"version": 2})).unwrap(),
        )
        .unwrap();
        assert!(load(&dir).is_err());
    }

    fn waiting(resolved: bool) -> Suspension {
        Suspension {
            id: "w1".into(),
            kind: SuspensionKind::Approval,
            tool_call_id: "c1".into(),
            request: json!({"type": "tool", "name": "bash", "title": "bash", "args": "{}"}),
            created_at_ms: 20,
            expires_at_ms: None,
            pre_execution: true,
            assistant_row: None,
            response: resolved.then(|| json!({"verdict": "allow", "always": false})),
            resolved_at_ms: resolved.then_some(30),
            earlier: Vec::new(),
        }
    }

    #[test]
    fn a_session_left_running_becomes_interrupted_and_one_that_waits_for_an_answer_stays() {
        let root = TestDir::new();
        // (status, suspension, becomes interrupted)
        for (status, suspension, changes) in [
            (SessionStatus::Running, None, true),
            (SessionStatus::Running, Some(waiting(true)), true),
            // The user has not answered yet: the question stays open.
            (SessionStatus::Suspended, Some(waiting(false)), false),
            // Nothing to answer, or answered already: nobody would go on.
            (SessionStatus::Suspended, None, true),
            (SessionStatus::Suspended, Some(waiting(true)), true),
            (SessionStatus::Idle, None, false),
            (SessionStatus::Errored, None, false),
            (SessionStatus::Interrupted, None, false),
            (SessionStatus::Aborted, None, false),
        ] {
            let mut record = sample_record("s-3", root.path());
            record.status = status;
            record.suspension.clone_from(&suspension);
            assert_eq!(mark_interrupted_if_stale(&mut record, 99), changes);
            if changes {
                assert_eq!(record.status, SessionStatus::Interrupted);
                assert_eq!(record.suspension, None);
                assert_eq!(record.updated_at_ms, 99);
            } else {
                assert_eq!(record.status, status);
                assert_eq!(record.suspension, suspension);
                assert_eq!(record.updated_at_ms, 10);
            }
        }
    }

    #[test]
    fn a_suspension_is_stored_with_the_fields_of_the_contract() {
        let mut suspension = waiting(false);
        assert_eq!(
            serde_json::to_value(&suspension).unwrap(),
            json!({"id": "w1", "kind": "approval", "tool_call_id": "c1",
                "request": {"type": "tool", "name": "bash", "title": "bash", "args": "{}"},
                "created_at_ms": 20, "pre_execution": true})
        );
        assert!(!suspension.is_resolved());
        let request = suspension.request.clone();
        assert_eq!(
            suspension.answer_to(SuspensionKind::Approval, &request),
            None
        );
        suspension.response = Some(json!({"verdict": "deny", "always": false}));
        suspension.resolved_at_ms = Some(40);
        suspension.pre_execution = false;
        let stored = serde_json::to_value(&suspension).unwrap();
        assert_eq!(
            stored["response"],
            json!({"verdict": "deny", "always": false})
        );
        assert_eq!(stored["resolved_at_ms"], 40);
        assert_eq!(stored.get("pre_execution"), None);
        assert_eq!(
            serde_json::from_value::<Suspension>(stored).unwrap(),
            suspension
        );
        // The answer belongs to this request of this kind only.
        assert_eq!(
            suspension.answer_to(SuspensionKind::Approval, &request),
            Some(&json!({"verdict": "deny", "always": false}))
        );
        assert_eq!(
            suspension.answer_to(SuspensionKind::AskUserQuestion, &request),
            None
        );
        assert_eq!(
            suspension.answer_to(SuspensionKind::Approval, &json!({"type": "network"})),
            None
        );
        // What the call asked before is answered from the list.
        suspension.earlier.push(Answered {
            kind: SuspensionKind::Approval,
            request: json!({"type": "network", "url": "https://a.example/"}),
            response: json!({"verdict": "allow", "always": true}),
        });
        assert_eq!(
            suspension.answer_to(
                SuspensionKind::Approval,
                &json!({"type": "network", "url": "https://a.example/"})
            ),
            Some(&json!({"verdict": "allow", "always": true}))
        );
        for (kind, text) in [
            (SuspensionKind::Approval, "approval"),
            (SuspensionKind::ActionConfirmation, "action-confirmation"),
            (SuspensionKind::AskUserQuestion, "ask-user-question"),
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), json!(text));
            assert_eq!(kind.as_str(), text);
        }
    }

    #[test]
    fn the_folder_date_is_the_local_date() {
        // 2026-11-12 23:30 UTC is the 13th in Seoul and the 12th in New York.
        let utc =
            crate::local_time::days_from_civil(2026, 11, 12) * DAY_MS + 23 * 3_600_000 + 1_800_000;
        assert_eq!(local_date(utc, 9 * 3_600_000), "2026-11-13");
        assert_eq!(local_date(utc, -5 * 3_600_000), "2026-11-12");
        assert_eq!(id_of_folder("2026-11-13_abc"), Some("abc"));
        assert_eq!(id_of_folder("2026-11-13-abc"), None);
        assert_eq!(id_of_folder("20261113_abc"), None);
        assert_eq!(id_of_folder("2026-11-13_a b"), None);
        assert_eq!(id_of_folder("짧음"), None);
    }

    #[test]
    fn the_working_directory_is_the_project_folder_or_home_below_the_account_root() {
        let root = TestDir::new();
        let home = cwd_for(root.path(), None).unwrap();
        assert_eq!(home, root.path().join("home"));
        assert!(home.is_dir());
        // Asking again finds the folder that exists.
        assert_eq!(cwd_for(root.path(), None).unwrap(), home);
        let project = cwd_for(root.path(), Some("p-1")).unwrap();
        assert_eq!(project, root.path().join("projects").join("p-1"));
        assert!(project.is_dir());
        assert!(cwd_for(root.path(), Some("../p")).is_err());
    }

    #[test]
    fn only_the_folder_of_the_session_below_sessions_is_deleted() {
        let root = TestDir::new();
        let record = sample_record("s-4", root.path());
        let dir = create_dir(root.path(), "2026-11-13", &record).unwrap();
        fs::write(dir.join("artifacts").join("note.txt"), b"x").unwrap();

        // Another id, a folder elsewhere and the sessions folder itself.
        assert!(delete_dir(root.path(), &dir, "s-5").is_err());
        let elsewhere = root.path().join("2026-11-13_s-4");
        fs::create_dir(&elsewhere).unwrap();
        assert!(delete_dir(root.path(), &elsewhere, "s-4").is_err());
        assert!(delete_dir(root.path(), &sessions_root(root.path()), "s-4").is_err());
        let nested = dir.join("2026-11-13_s-4");
        fs::create_dir(&nested).unwrap();
        assert!(delete_dir(root.path(), &nested, "s-4").is_err());
        assert!(dir.join("artifacts").join("note.txt").exists());
        assert!(elsewhere.exists());

        delete_dir(root.path(), &dir, "s-4").unwrap();
        assert!(!dir.exists());
        assert!(sessions_root(root.path()).is_dir());
        // A folder that is already gone is not an error.
        delete_dir(root.path(), &dir, "s-4").unwrap();
    }

    #[test]
    fn expired_suspension_becomes_interrupted_while_preserving_pending_execution() {
        let root = TestDir::new();
        let mut record = sample_record("s-5", root.path());
        let mut suspension = waiting(false);
        suspension.expires_at_ms = Some(100);
        let pending = PendingExecution {
            run_id: "r1".into(),
            call_id: "c1".into(),
            provider_call_id: "toolu_1".into(),
            tool_name: "click".into(),
            args_digest: "abc".into(),
            approval_digest: Some("def".into()),
            assistant_row: 7,
            committed_at_ms: 50,
        };
        record.status = SessionStatus::Suspended;
        record.suspension = Some(suspension);
        record.pending_execution = Some(pending.clone());

        assert!(!mark_interrupted_if_stale(&mut record, 99));
        assert_eq!(record.status, SessionStatus::Suspended);

        assert!(mark_interrupted_if_stale(&mut record, 100));
        assert_eq!(record.status, SessionStatus::Interrupted);
        assert_eq!(record.suspension, None);
        assert_eq!(record.pending_execution, Some(pending));
    }

    #[test]
    fn pending_execution_and_expiry_round_trip_through_session_save_load() {
        let root = TestDir::new();
        let mut record = sample_record("s-6", root.path());
        let dir = create_dir(root.path(), "2026-11-22", &record).unwrap();
        let mut suspension = waiting(false);
        suspension.expires_at_ms = Some(200_000);
        record.status = SessionStatus::Suspended;
        record.suspension = Some(suspension);
        record.pending_execution = Some(PendingExecution {
            run_id: "r2".into(),
            call_id: "c2".into(),
            provider_call_id: "toolu_2".into(),
            tool_name: "repl".into(),
            args_digest: "hash".into(),
            approval_digest: None,
            assistant_row: 12,
            committed_at_ms: 20_000,
        });
        save(&dir, &record).unwrap();
        assert_eq!(load(&dir).unwrap(), record);
    }
}
