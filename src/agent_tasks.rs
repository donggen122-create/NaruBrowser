//! The agent task list (docs/CEF_C6_TASKS.md): one entry per run journal.
//!
//! The list lives on the shell core's owner thread. The journal folder is
//! read when the list is loaded or refreshed and once when a run ends; a
//! state request never touches the disk. Journals are only ever read here.

use crate::{
    agent_contract::{is_id, AgentMode, AgentProvider, CallName},
    agent_journal::{
        journal_path, recover, recover_from_file, ApprovalDecision, JournalEvent, JournalRecord,
        RecoveredRun, RunHeader, RunStatus, ToolSummary, MAX_JOURNAL_LINE_BYTES,
    },
    agent_rt::{
        browser::{hold_session_directories, open_shared_session_file},
        session, transcript,
    },
    ai_workspace::{Conversation, Workspace},
};
use serde::{ser::SerializeStruct, Deserialize, Serialize, Serializer};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// Most entries the list holds; older journals stay on disk.
pub(crate) const MAX_TASKS: usize = 100;
const DELETED_TITLE: &str = "삭제된 대화";
const UNREADABLE_TITLE: &str = "손상된 기록";
const HISTORY_PAGE_ROWS: usize = 40;
const MIGRATED_HISTORY_UNREADABLE: &str = "이관된 브라우저 작업 기록을 읽을 수 없습니다.";
// A migrated row holds one legacy message and its attachment notes. JSON
// escaping can take six bytes per character.
const MAX_MIGRATED_ROW_BYTES: u64 = 6 * crate::ai_workspace::MAX_MESSAGE_CHARS as u64 + 512 * 1024;

#[derive(Default, Serialize)]
pub(crate) struct MigratedHistoryPage {
    runs: Vec<MigratedRun>,
    next: Option<u64>,
    unreadable: usize,
}

#[derive(Serialize)]
struct MigratedRun {
    run_id: String,
    started_at_ms: u64,
    status: RunStatus,
    calls: Vec<MigratedCall>,
}

#[derive(Serialize)]
struct MigratedCall {
    tool: CallName,
    approval_requested: bool,
    decision: Option<ApprovalDecision>,
    approval_expired: bool,
    effect_uncertain: bool,
    result: Option<ToolSummary>,
}

#[derive(Deserialize)]
struct MigratedRow<'a> {
    role: &'a str,
    event: Option<transcript::LifecycleEvent>,
    #[serde(rename = "runId")]
    run_id: Option<&'a str>,
}

/// Looks up only the runs referenced by the imported part of this session.
/// Native turns appended after migration are outside that byte range.
pub(crate) fn migrated_history(
    profile: &Path,
    conversation: &Conversation,
    after: Option<u64>,
) -> Result<MigratedHistoryPage, String> {
    read_migrated_history(profile, conversation, after)
        .map_err(|_| MIGRATED_HISTORY_UNREADABLE.into())
}

fn read_migrated_history(
    profile: &Path,
    conversation: &Conversation,
    after: Option<u64>,
) -> io::Result<MigratedHistoryPage> {
    let profile_root = profile.canonicalize()?;
    let account_root = profile_root.join("ai");
    let sessions = session::sessions_root(&account_root);
    let _held_sessions =
        hold_session_directories(&profile_root, &sessions).map_err(io::Error::other)?;
    let fallback = || session::find_dir(&account_root, &conversation.id);
    let dir = match conversation.session_dir.as_deref() {
        Some(name) if session::id_of_folder(name) == Some(conversation.id.as_str()) => {
            let dir = sessions.join(name);
            match fs::symlink_metadata(&dir) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => fallback()?,
                _ => Some(dir),
            }
        }
        _ => fallback()?,
    };
    let dir = dir.ok_or(io::ErrorKind::NotFound)?;
    let _held_session = hold_session_directories(&profile_root, &dir).map_err(io::Error::other)?;
    let record_file =
        open_shared_session_file(&dir.join(session::SESSION_FILE)).map_err(io::Error::other)?;
    let record = session::load_from_file(record_file)?;
    if record.id != conversation.id {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut page = MigratedHistoryPage::default();
    let Some(imported) = record
        .imported
        .filter(|mark| mark.from == session::IMPORTED_FROM_WORKSPACE)
    else {
        return Ok(page);
    };
    let mut file =
        open_shared_session_file(&dir.join(transcript::FILE_NAME)).map_err(io::Error::other)?;
    if file.metadata()?.len() < imported.bytes {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let mut offset = after.unwrap_or(0);
    if offset >= imported.bytes {
        return Ok(page);
    }
    if offset > 0 {
        file.seek(SeekFrom::Start(offset - 1))?;
        let mut previous = [0];
        file.read_exact(&mut previous)?;
        if previous[0] != b'\n' {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    let runs = account_root.join("runs");
    let _held_runs = match fs::symlink_metadata(&runs) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(page),
        _ => hold_session_directories(&profile_root, &runs).map_err(io::Error::other)?,
    };
    let mut reader = BufReader::new(file.take(imported.bytes - offset));
    let mut line = Vec::new();
    for _ in 0..HISTORY_PAGE_ROWS {
        if offset == imported.bytes {
            break;
        }
        line.clear();
        let read = reader
            .by_ref()
            .take(MAX_MIGRATED_ROW_BYTES)
            .read_until(b'\n', &mut line)?;
        if read == 0 || !line.ends_with(b"\n") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        offset += read as u64;
        let row = serde_json::from_slice::<MigratedRow<'_>>(&line).map_err(io::Error::other)?;
        if row.role != "turn-lifecycle" || row.event != Some(transcript::LifecycleEvent::Start) {
            continue;
        }
        let run = row
            .run_id
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
            .and_then(|id| read_migrated_run(&profile_root, &conversation.id, id));
        match run {
            Ok(Some(run)) => page.runs.push(run),
            Ok(None) => {}
            Err(_) => page.unreadable += 1,
        }
    }
    page.next = (offset < imported.bytes).then_some(offset);
    Ok(page)
}

fn read_migrated_run(
    profile_root: &Path,
    conversation_id: &str,
    run_id: &str,
) -> io::Result<Option<MigratedRun>> {
    let path = journal_path(profile_root, run_id).map_err(io::Error::other)?;
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        _ => {}
    }
    let file = open_shared_session_file(&path).map_err(io::Error::other)?;
    let run = recover_from_file(file, run_id).map_err(io::Error::other)?;
    if run.header.conversation_id != conversation_id {
        return Ok(None);
    }
    Ok(Some(migrated_run(run)))
}

fn migrated_run(run: RecoveredRun) -> MigratedRun {
    let mut calls: Vec<MigratedCall> = Vec::new();
    for record in run.records {
        match record.event {
            JournalEvent::ToolProposed { call_id, tool, .. } => calls.push(MigratedCall {
                tool,
                approval_requested: false,
                decision: None,
                approval_expired: run
                    .expired_approval
                    .as_ref()
                    .is_some_and(|approval| approval.call_id == call_id),
                effect_uncertain: run.uncertain_calls.contains(&call_id),
                result: None,
            }),
            // Recovery validates that these events all refer to the last
            // proposed call, with a single proposal in flight at a time.
            event => {
                if let Some(call) = calls.last_mut() {
                    match event {
                        JournalEvent::ApprovalRequested { .. } => call.approval_requested = true,
                        JournalEvent::ApprovalDecided { decision, .. } => {
                            call.decision = Some(decision)
                        }
                        JournalEvent::ToolFinished { summary, .. } => call.result = Some(summary),
                        _ => {}
                    }
                }
            }
        }
    }
    MigratedRun {
        run_id: run.header.run.run_id,
        started_at_ms: run.header.started_at_unix_ms,
        status: run.status,
        calls,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskStatus {
    #[allow(dead_code)]
    Running,
    #[allow(dead_code)]
    WaitingApproval,
    Completed,
    Failed,
    Cancelled,
    LimitReached,
    Refused,
    /// The journal has no terminal record: the app closed during the run.
    Interrupted,
    /// The journal cannot be read as a run.
    Unknown,
}

impl TaskStatus {
    /// The statuses `ai_task_retry` accepts.
    pub(crate) const fn retryable(self) -> bool {
        matches!(
            self,
            Self::Interrupted | Self::Failed | Self::Cancelled | Self::LimitReached
        )
    }
}

impl From<RunStatus> for TaskStatus {
    fn from(status: RunStatus) -> Self {
        match status {
            RunStatus::Completed => Self::Completed,
            RunStatus::Refused => Self::Refused,
            RunStatus::Failed => Self::Failed,
            RunStatus::Cancelled => Self::Cancelled,
            RunStatus::Interrupted => Self::Interrupted,
            RunStatus::LimitReached => Self::LimitReached,
        }
    }
}

/// One run as the list keeps it. The ids are empty when not even the journal
/// header could be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Task {
    pub run_id: String,
    pub conversation_id: String,
    pub user_message_id: String,
    pub status: TaskStatus,
    pub started_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    pub tools: usize,
    pub writes: usize,
    pub provider: &'static str,
    pub model: String,
    pub mode: AgentMode,
}

impl Task {
    /// The entry of a run that has just started; `ai_send` knows its mode.
    #[cfg(test)]
    pub(crate) fn running(header: &RunHeader, mode: AgentMode) -> Self {
        Self {
            mode,
            ..Self::from_header(header, TaskStatus::Running)
        }
    }

    fn from_header(header: &RunHeader, status: TaskStatus) -> Self {
        Self {
            run_id: header.run.run_id.clone(),
            conversation_id: header.conversation_id.clone(),
            user_message_id: header.user_message_id.clone(),
            status,
            started_at_ms: header.started_at_unix_ms,
            finished_at_ms: None,
            tools: 0,
            writes: 0,
            provider: provider_key(header.provider),
            model: header.model.clone(),
            mode: AgentMode::Read,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct TaskItem {
    pub run_id: String,
    pub conversation_id: String,
    pub title: String,
    pub status: TaskStatus,
    pub started_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    pub tools: usize,
    pub writes: usize,
    pub provider: &'static str,
    pub model: String,
    pub mode: AgentMode,
    pub can_retry: bool,
}

/// Whether something is waiting for the user, and for which run. `approval`
/// is true for an approval card of the old agent structure (then `run_id`
/// names its run) and for a session of the new agent runtime that waits
/// for an answer. Then `conversation_id`, `kind` and `text` say which
/// conversation waits, with what (`approval`, `action-confirmation` or
/// `ask-user-question`) and for what in one line (docs/CEF_CUTOVER.md, 2.2
/// and 7), and `session` names the suspension.
#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct Attention {
    pub approval: bool,
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionAttention>,
}

/// The conversation of the new agent runtime that waits for the user
/// longest (docs/CEF_R4_PERMISSIONS.md, 3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct SessionAttention {
    pub conversation_id: String,
    pub suspension_id: String,
    /// `approval`, `action-confirmation` or `ask-user-question`.
    pub kind: &'static str,
}

/// The run that ended last since the core started. A run of the new agent
/// runtime names its conversation; its status is `completed`, `failed` or
/// `cancelled` (docs/CEF_CUTOVER.md, 2.2).
#[derive(Clone, Debug, Serialize)]
pub(crate) struct LastFinished {
    pub run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    pub status: TaskStatus,
    pub title: String,
    pub finished_at_ms: u64,
}

/// A conversation of the new agent runtime as the task list shows it: the
/// status of its session (docs/CEF_CUTOVER.md, 2.2 and 7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct SessionTask {
    pub conversation_id: String,
    pub title: String,
    pub preview: String,
    pub project_id: Option<String>,
    /// The project the routine of a run is filed under, for the list only:
    /// the conversation itself is in no project. Left out otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routine_project_id: Option<String>,
    pub routine: bool,
    pub unread: bool,
    /// `running`, `suspended`, `errored`, `interrupted` or `idle`.
    pub status: &'static str,
    pub updated_at_ms: u64,
    pub provider: String,
    pub model: String,
}

/// `ai.tasks` of the state JSON. `items` is the list of the runs with a
/// journal; while new conversations run on the new agent runtime it is the
/// list of their sessions instead (`sessions`).
#[derive(Clone, Debug, Default)]
pub(crate) struct TasksUi {
    pub items: Vec<TaskItem>,
    /// Filled in by the shell core before each publication, only while the
    /// new agent runtime is what new conversations run on.
    pub sessions: Option<Vec<SessionTask>>,
    pub attention: Attention,
    pub last_finished: Option<LastFinished>,
}

impl Serialize for TasksUi {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut fields = serializer.serialize_struct("TasksUi", 3)?;
        match &self.sessions {
            Some(sessions) => fields.serialize_field("items", sessions)?,
            None => fields.serialize_field("items", &self.items)?,
        }
        fields.serialize_field("attention", &self.attention)?;
        fields.serialize_field("last_finished", &self.last_finished)?;
        fields.end()
    }
}

struct Finished {
    run_id: String,
    conversation_id: String,
    status: TaskStatus,
    finished_at_ms: u64,
}

pub(crate) struct Tasks {
    /// The folder the journals live below (`<dir>\ai\runs`).
    dir: PathBuf,
    /// Newest first, at most [`MAX_TASKS`].
    items: Vec<Task>,
    /// The journal does not record the tool mode: the runs started since the
    /// core started keep theirs here, the others get it from their tools.
    modes: HashMap<String, AgentMode>,
    active: Option<String>,
    last_finished: Option<Finished>,
}

impl Tasks {
    /// Reads the journal folder once. A missing folder is an empty list.
    pub(crate) fn load(dir: &Path) -> Self {
        let mut tasks = Self {
            dir: dir.to_owned(),
            items: Vec::new(),
            modes: HashMap::new(),
            active: None,
            last_finished: None,
        };
        tasks.refresh();
        tasks
    }

    /// Reads the journal folder again. The running run stays as it is in
    /// memory: its journal has no terminal record yet.
    pub(crate) fn refresh(&mut self) {
        let active = self.active_task().cloned();
        let skip = active.as_ref().map(|task| task.run_id.as_str());
        let mut items = scan(&self.dir, &self.modes, skip);
        items.extend(active);
        sort(&mut items);
        items.truncate(MAX_TASKS);
        self.items = items;
    }

    pub(crate) fn get(&self, run_id: &str) -> Option<&Task> {
        self.items.iter().find(|task| task.run_id == run_id)
    }

    /// The run in progress, if any.
    #[cfg(test)]
    pub(crate) fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    fn active_task(&self) -> Option<&Task> {
        self.active.as_deref().and_then(|run_id| self.get(run_id))
    }

    #[cfg(test)]
    pub(crate) fn started(&mut self, task: Task) {
        self.modes.insert(task.run_id.clone(), task.mode);
        self.active = Some(task.run_id.clone());
        self.items.insert(0, task);
        sort(&mut self.items);
        self.items.truncate(MAX_TASKS);
    }

    /// The run in progress is over: its journal says how it ended. A run
    /// whose journal was never created leaves the list.
    #[cfg(test)]
    pub(crate) fn finished(&mut self, now_ms: u64) {
        let Some(run_id) = self.active.take() else {
            return;
        };
        let Some(index) = self.items.iter().position(|task| task.run_id == run_id) else {
            return;
        };
        if !journal_path(&self.dir, &run_id).is_ok_and(|path| path.is_file()) {
            self.items.remove(index);
            return;
        }
        let task = read_task(&self.dir, &run_id, now_ms, self.modes.get(&run_id).copied());
        self.last_finished = Some(Finished {
            run_id,
            conversation_id: task.conversation_id.clone(),
            status: task.status,
            finished_at_ms: now_ms,
        });
        self.items[index] = task;
    }

    /// The list with what the workspace knows: the conversation titles and
    /// whether the original user message is still there.
    pub(crate) fn view(&self, workspace: &Workspace) -> (Vec<TaskItem>, Option<LastFinished>) {
        let title = |conversation_id: &str| {
            if conversation_id.is_empty() {
                return UNREADABLE_TITLE.to_owned();
            }
            workspace
                .conversations
                .iter()
                .find(|conversation| conversation.id == conversation_id)
                .map_or_else(
                    || DELETED_TITLE.to_owned(),
                    |conversation| conversation.title.clone(),
                )
        };
        let items = self
            .items
            .iter()
            .map(|task| TaskItem {
                run_id: task.run_id.clone(),
                conversation_id: task.conversation_id.clone(),
                title: title(&task.conversation_id),
                status: task.status,
                started_at_ms: task.started_at_ms,
                finished_at_ms: task.finished_at_ms,
                tools: task.tools,
                writes: task.writes,
                provider: task.provider,
                model: task.model.clone(),
                mode: task.mode,
                can_retry: task.status.retryable() && original_prompt(workspace, task).is_some(),
            })
            .collect();
        let last_finished = self.last_finished.as_ref().map(|last| LastFinished {
            run_id: last.run_id.clone(),
            conversation_id: None,
            status: last.status,
            title: title(&last.conversation_id),
            finished_at_ms: last.finished_at_ms,
        });
        (items, last_finished)
    }
}

/// The text of the user message the run answered, while its conversation
/// still holds it.
pub(crate) fn original_prompt<'a>(workspace: &'a Workspace, task: &Task) -> Option<&'a str> {
    workspace
        .conversations
        .iter()
        .find(|conversation| conversation.id == task.conversation_id)?
        .messages
        .iter()
        .find(|message| message.id == task.user_message_id && message.role == "user")
        .map(|message| message.text.as_str())
}

const fn provider_key(provider: AgentProvider) -> &'static str {
    match provider {
        AgentProvider::OpenAiCodex => "openai-codex",
        AgentProvider::ClaudeCode => "claude-code",
    }
}

fn sort(items: &mut [Task]) {
    items.sort_by(|a, b| (b.started_at_ms, &b.run_id).cmp(&(a.started_at_ms, &a.run_id)));
}

/// The newest [`MAX_TASKS`] journals by modification time, read in full.
fn scan(dir: &Path, modes: &HashMap<String, AgentMode>, skip: Option<&str>) -> Vec<Task> {
    let Ok(entries) = fs::read_dir(dir.join("ai").join("runs")) else {
        return Vec::new();
    };
    let mut files: Vec<(u64, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let run_id = name.strip_suffix(".jsonl")?;
            if !is_id(run_id) || skip == Some(run_id) {
                return None;
            }
            let metadata = entry.metadata().ok().filter(fs::Metadata::is_file)?;
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |since| since.as_millis() as u64);
            Some((modified, run_id.to_owned()))
        })
        .collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    files.truncate(MAX_TASKS);
    files
        .into_iter()
        .map(|(modified, run_id)| read_task(dir, &run_id, modified, modes.get(&run_id).copied()))
        .collect()
}

/// `ended_ms` is when the journal was last written (or now, for a run that
/// has just ended): the journal records carry no time of their own.
fn read_task(dir: &Path, run_id: &str, ended_ms: u64, mode: Option<AgentMode>) -> Task {
    match recover(dir, run_id) {
        Ok(run) => {
            let status = TaskStatus::from(run.status);
            let (tools, writes, used) = tool_use(&run.records);
            Task {
                finished_at_ms: (status != TaskStatus::Interrupted)
                    .then_some(ended_ms.max(run.header.started_at_unix_ms)),
                tools,
                writes,
                mode: mode.unwrap_or(used),
                ..Task::from_header(&run.header, status)
            }
        }
        // Corrupt. The header alone may still say which conversation it was.
        Err(_) => match read_header(dir, run_id) {
            Some(header) => Task::from_header(&header, TaskStatus::Unknown),
            None => Task {
                run_id: run_id.to_owned(),
                conversation_id: String::new(),
                user_message_id: String::new(),
                status: TaskStatus::Unknown,
                started_at_ms: ended_ms,
                finished_at_ms: None,
                tools: 0,
                writes: 0,
                provider: "",
                model: String::new(),
                mode: AgentMode::Read,
            },
        },
    }
}

fn read_header(dir: &Path, run_id: &str) -> Option<RunHeader> {
    let file = File::open(journal_path(dir, run_id).ok()?).ok()?;
    let mut line = Vec::new();
    BufReader::new(file.take(MAX_JOURNAL_LINE_BYTES as u64))
        .read_until(b'\n', &mut line)
        .ok()?;
    serde_json::from_slice::<RunHeader>(&line)
        .ok()
        .filter(|header| header.run.run_id == run_id)
}

/// Tool calls, those of them that need an approval, and the smallest tool
/// mode that offers every tool the run proposed.
fn tool_use(records: &[JournalRecord]) -> (usize, usize, AgentMode) {
    let mut tools = 0;
    let mut writes = 0;
    let mut mode = AgentMode::Read;
    for record in records {
        let JournalEvent::ToolProposed { tool, .. } = &record.event else {
            continue;
        };
        tools += 1;
        writes += usize::from(tool.requires_approval());
        match tool {
            CallName::Repl => mode = AgentMode::Repl,
            CallName::Click | CallName::Fill | CallName::Scroll if mode != AgentMode::Repl => {
                mode = AgentMode::Act;
            }
            CallName::OpenTab | CallName::Navigate if mode == AgentMode::Read => {
                mode = AgentMode::Navigate;
            }
            _ => {}
        }
    }
    (tools, writes, mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agent_contract::{
            new_id, AgentRequest, BrowserScope, Effect, ErrorCode, RunKey, ToolStatus,
        },
        agent_journal::{ApprovalDecision, RunJournal, ToolSummary},
        ai_workspace::StoredMessage,
    };
    use std::io::Write;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("naru-agent-tasks-test-{}", new_id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn append_raw(&self, run_id: &str, bytes: &[u8]) {
            fs::OpenOptions::new()
                .append(true)
                .open(journal_path(&self.0, run_id).unwrap())
                .unwrap()
                .write_all(bytes)
                .unwrap();
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn header(conversation_id: &str, user_message_id: &str, started: u64) -> RunHeader {
        RunHeader::new(
            RunKey::new(1),
            &AgentRequest {
                request_id: 1,
                conversation_id: conversation_id.into(),
                user_message_id: user_message_id.into(),
                assistant_message_id: new_id(),
                provider: AgentProvider::ClaudeCode,
                model: "model-1".into(),
                prompt: "p".into(),
                instructions: None,
                history: Vec::new(),
                scope: BrowserScope::default(),
            },
            started,
        )
    }

    /// Proposes `tool` and closes the call without an effect: a read is
    /// dispatched, a write is denied on its approval prompt.
    fn call(journal: &mut RunJournal, tool: CallName) {
        let call_id = new_id();
        journal
            .append(JournalEvent::ToolProposed {
                call_id: call_id.clone(),
                tool,
                args_digest: "0".repeat(64),
                provider_call_id_digest: None,
                fill_chars: (tool == CallName::Fill).then_some(3),
            })
            .unwrap();
        let summary = if tool.requires_approval() {
            let approval_id = new_id();
            journal
                .append(JournalEvent::ApprovalRequested {
                    call_id: call_id.clone(),
                    approval_id: approval_id.clone(),
                })
                .unwrap();
            journal
                .append(JournalEvent::ApprovalDecided {
                    call_id: call_id.clone(),
                    approval_id,
                    decision: ApprovalDecision::Deny,
                })
                .unwrap();
            ToolSummary {
                status: ToolStatus::Denied,
                effect: Effect::None,
                error_code: Some(ErrorCode::UserDenied),
            }
        } else {
            journal.dispatch_started(&call_id).unwrap();
            ToolSummary {
                status: ToolStatus::Ok,
                effect: Effect::None,
                error_code: None,
            }
        };
        journal
            .append(JournalEvent::ToolFinished { call_id, summary })
            .unwrap();
    }

    /// Writes a journal through the journal API and returns its run id.
    fn write_run(
        dir: &TestDir,
        header: RunHeader,
        tools: &[CallName],
        end: Option<RunStatus>,
    ) -> String {
        let run_id = header.run.run_id.clone();
        let mut journal = RunJournal::create(&dir.0, header).unwrap();
        for tool in tools {
            call(&mut journal, *tool);
        }
        if let Some(status) = end {
            journal
                .append(JournalEvent::RunFinished { status })
                .unwrap();
        }
        run_id
    }

    fn workspace_with(text: &str) -> (Workspace, String, String) {
        let mut workspace = Workspace::default();
        let conversation = workspace
            .create_conversation(None, "claude-code", "model-1")
            .unwrap();
        workspace
            .rename_conversation(&conversation, "제목")
            .unwrap();
        let message = StoredMessage::new("user", text.into(), "complete", None);
        let message_id = message.id.clone();
        workspace.push_message(&conversation, message).unwrap();
        (workspace, conversation, message_id)
    }

    #[test]
    fn a_missing_folder_is_an_empty_list() {
        let dir = TestDir::new();
        let tasks = Tasks::load(&dir.0);
        let (items, last) = tasks.view(&Workspace::default());
        assert!(items.is_empty() && last.is_none() && tasks.active().is_none());
        // Reading never creates the folder.
        assert!(!dir.0.join("ai").exists());
    }

    #[test]
    fn every_journal_status_is_reported_with_its_counts_and_mode() {
        use CallName::{Click, InspectTab, ListTabs, Navigate, OpenTab};
        use RunStatus::{Cancelled, Completed, Failed, Interrupted, LimitReached, Refused};
        let dir = TestDir::new();
        let (workspace, conversation, message) = workspace_with("원래 요청");
        // (terminal record, tools, status, mode from the tools, can_retry)
        type Case = (
            Option<RunStatus>,
            &'static [CallName],
            &'static str,
            AgentMode,
            bool,
        );
        let cases: [Case; 7] = [
            (
                Some(Completed),
                &[ListTabs, InspectTab],
                "completed",
                AgentMode::Read,
                false,
            ),
            (Some(Refused), &[], "refused", AgentMode::Read, false),
            (
                Some(Failed),
                &[ListTabs, Navigate],
                "failed",
                AgentMode::Navigate,
                true,
            ),
            (
                Some(Cancelled),
                &[OpenTab, Click, Navigate],
                "cancelled",
                AgentMode::Act,
                true,
            ),
            (
                Some(LimitReached),
                &[ListTabs],
                "limit_reached",
                AgentMode::Read,
                true,
            ),
            (
                Some(Interrupted),
                &[ListTabs],
                "interrupted",
                AgentMode::Read,
                true,
            ),
            // No terminal record: the app closed during the run.
            (
                None,
                &[ListTabs, Click],
                "interrupted",
                AgentMode::Act,
                true,
            ),
        ];
        let mut expected = Vec::new();
        for (index, (end, tools, status, mode, can_retry)) in cases.into_iter().enumerate() {
            let started = 1_000 + index as u64;
            let run_id = write_run(&dir, header(&conversation, &message, started), tools, end);
            let writes = tools.iter().filter(|tool| tool.requires_approval()).count();
            let ended = end.is_some_and(|status| status != Interrupted);
            expected.push((run_id, status, tools.len(), writes, mode, can_retry, ended));
        }
        // Newest first.
        expected.reverse();
        let (items, last) = Tasks::load(&dir.0).view(&workspace);
        assert!(last.is_none());
        assert_eq!(items.len(), expected.len());
        for (item, (run_id, status, tools, writes, mode, can_retry, ended)) in
            items.iter().zip(expected)
        {
            assert_eq!(item.run_id, run_id);
            assert_eq!(serde_json::to_value(item.status).unwrap(), status);
            assert_eq!((item.tools, item.writes), (tools, writes), "{status}");
            assert_eq!(item.mode, mode, "{status}");
            assert_eq!(item.can_retry, can_retry, "{status}");
            assert_eq!(item.finished_at_ms.is_some(), ended, "{status}");
            assert_eq!(item.title, "제목");
            assert_eq!(item.conversation_id, conversation);
            assert_eq!(
                (item.provider, item.model.as_str()),
                ("claude-code", "model-1")
            );
        }
    }

    #[test]
    fn a_torn_last_line_is_interrupted_and_a_bad_record_is_unknown() {
        let dir = TestDir::new();
        let (workspace, conversation, message) = workspace_with("원래 요청");
        // The app died in the middle of an append.
        let torn = write_run(
            &dir,
            header(&conversation, &message, 3),
            &[CallName::ListTabs],
            None,
        );
        dir.append_raw(&torn, br#"{"seq":5,"event_id":"#);
        // A complete line that is not a record; the header is still readable.
        let corrupt = write_run(
            &dir,
            header(&conversation, &message, 2),
            &[CallName::Navigate],
            None,
        );
        dir.append_raw(&corrupt, b"not a record\n");
        // Not even a header.
        let empty = new_id();
        fs::write(journal_path(&dir.0, &empty).unwrap(), b"").unwrap();
        // Files that are not journals are ignored.
        fs::write(dir.0.join("ai").join("runs").join("notes.txt"), b"x").unwrap();
        fs::write(dir.0.join("ai").join("runs").join("short.jsonl"), b"x").unwrap();

        let contents = || -> Vec<Vec<u8>> {
            [&torn, &corrupt, &empty]
                .iter()
                .map(|id| fs::read(journal_path(&dir.0, id).unwrap()).unwrap())
                .collect()
        };
        let before = contents();
        let tasks = Tasks::load(&dir.0);
        let (items, _) = tasks.view(&workspace);
        assert_eq!(items.len(), 3);
        let item = |run_id: &str| items.iter().find(|item| item.run_id == run_id).unwrap();

        assert_eq!(item(&torn).status, TaskStatus::Interrupted);
        assert!(item(&torn).can_retry);
        assert_eq!(item(&torn).tools, 1);

        assert_eq!(item(&corrupt).status, TaskStatus::Unknown);
        assert_eq!(
            serde_json::to_value(item(&corrupt).status).unwrap(),
            "unknown"
        );
        assert!(!item(&corrupt).can_retry);
        assert_eq!(item(&corrupt).title, "제목");
        assert_eq!(item(&corrupt).started_at_ms, 2);
        assert_eq!((item(&corrupt).tools, item(&corrupt).writes), (0, 0));

        assert_eq!(item(&empty).status, TaskStatus::Unknown);
        assert!(!item(&empty).can_retry);
        assert_eq!(item(&empty).title, "손상된 기록");
        assert_eq!(item(&empty).conversation_id, "");

        // The journals are an audit record: reading leaves them as they were.
        assert_eq!(before, contents());
    }

    #[test]
    fn a_deleted_conversation_or_message_cannot_be_retried() {
        let dir = TestDir::new();
        let (mut workspace, conversation, message) = workspace_with("원래 요청");
        let gone_message = write_run(&dir, header(&conversation, &new_id(), 2), &[], None);
        let kept = write_run(&dir, header(&conversation, &message, 1), &[], None);
        let tasks = Tasks::load(&dir.0);
        let (items, _) = tasks.view(&workspace);
        assert_eq!(items[0].run_id, gone_message);
        assert!(!items[0].can_retry && items[1].can_retry);
        assert_eq!(
            original_prompt(&workspace, tasks.get(&kept).unwrap()),
            Some("원래 요청")
        );

        workspace.delete_conversation(&conversation).unwrap();
        let (items, _) = tasks.view(&workspace);
        assert!(items
            .iter()
            .all(|item| item.title == "삭제된 대화" && !item.can_retry));
        assert_eq!(original_prompt(&workspace, tasks.get(&kept).unwrap()), None);
    }

    #[test]
    fn only_the_newest_hundred_are_listed_and_no_file_is_removed() {
        let dir = TestDir::new();
        let (conversation, message) = (new_id(), new_id());
        let count = MAX_TASKS + 5;
        // The folder is cut by modification time, the list is ordered by the
        // start time: here both orders agree.
        let runs: Vec<String> = (0..count as u64)
            .map(|index| {
                let run_id = write_run(
                    &dir,
                    header(&conversation, &message, 1_000 + index),
                    &[],
                    Some(RunStatus::Completed),
                );
                File::options()
                    .write(true)
                    .open(journal_path(&dir.0, &run_id).unwrap())
                    .unwrap()
                    .set_modified(
                        UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + index),
                    )
                    .unwrap();
                run_id
            })
            .collect();
        let tasks = Tasks::load(&dir.0);
        let (items, _) = tasks.view(&Workspace::default());
        assert_eq!(items.len(), MAX_TASKS);
        let listed: Vec<&str> = items.iter().map(|item| item.run_id.as_str()).collect();
        let newest: Vec<&str> = runs
            .iter()
            .rev()
            .take(MAX_TASKS)
            .map(String::as_str)
            .collect();
        assert_eq!(listed, newest);
        assert_eq!(
            items[0].finished_at_ms,
            Some((1_700_000_000 + count as u64 - 1) * 1_000)
        );
        assert_eq!(
            fs::read_dir(dir.0.join("ai").join("runs")).unwrap().count(),
            count
        );
    }

    #[test]
    fn a_run_is_listed_from_memory_while_it_runs_and_from_its_journal_after() {
        let dir = TestDir::new();
        let (workspace, conversation, message) = workspace_with("원래 요청");
        let old = write_run(
            &dir,
            header(&conversation, &message, 5),
            &[],
            Some(RunStatus::Completed),
        );
        let mut tasks = Tasks::load(&dir.0);

        // A run in act mode that only reads: the journal alone would say `read`.
        let started = header(&conversation, &message, 9);
        let run_id = started.run.run_id.clone();
        tasks.started(Task::running(&started, AgentMode::Act));
        assert_eq!(tasks.active(), Some(run_id.as_str()));
        let mut journal = RunJournal::create(&dir.0, started).unwrap();
        call(&mut journal, CallName::ListTabs);

        // A refresh during the run keeps the entry from memory.
        tasks.refresh();
        let (items, last) = tasks.view(&workspace);
        assert!(last.is_none());
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].run_id, run_id);
        assert_eq!(items[0].status, TaskStatus::Running);
        assert!(!items[0].can_retry);
        assert_eq!(items[1].run_id, old);

        journal
            .append(JournalEvent::RunFinished {
                status: RunStatus::Failed,
            })
            .unwrap();
        tasks.finished(77_000);
        assert_eq!(tasks.active(), None);
        let (items, last) = tasks.view(&workspace);
        assert_eq!(items[0].status, TaskStatus::Failed);
        assert_eq!((items[0].tools, items[0].writes), (1, 0));
        assert_eq!(items[0].finished_at_ms, Some(77_000));
        assert_eq!(items[0].mode, AgentMode::Act);
        assert!(items[0].can_retry);
        let last = last.unwrap();
        assert_eq!(last.run_id, run_id);
        assert_eq!(last.status, TaskStatus::Failed);
        assert_eq!((last.title.as_str(), last.finished_at_ms), ("제목", 77_000));

        // The mode of this session's run survives another scan of the folder.
        tasks.refresh();
        assert_eq!(tasks.get(&run_id).unwrap().mode, AgentMode::Act);
        // A fresh start has only the journal: the tools decide.
        assert_eq!(
            Tasks::load(&dir.0).get(&run_id).unwrap().mode,
            AgentMode::Read
        );

        // A run whose journal was never created leaves no entry.
        let lost = header(&conversation, &message, 10);
        tasks.started(Task::running(&lost, AgentMode::Read));
        tasks.finished(88_000);
        assert!(tasks.get(&lost.run.run_id).is_none());
        assert_eq!(tasks.view(&workspace).1.unwrap().run_id, run_id);
    }
}
