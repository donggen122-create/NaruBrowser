//! Moves the conversations of the old structure into sessions of the new
//! agent runtime (docs/CEF_CUTOVER.md, 3).
//!
//! A conversation of the old structure keeps its messages in the workspace
//! store; one of the new runtime keeps them as rows of a
//! session folder. Moving a conversation writes its messages as rows of a
//! session folder, reads the folder back and compares it with the messages,
//! and only then takes the messages out of the workspace. That last step
//! is one atomic catalog update for every conversation in the run: the
//! commit. Before it the messages in the workspace are the ones that
//! count and a session folder is a copy that may be set aside; after it the
//! session folder counts. A death at any moment leaves every conversation
//! whole on one of the two sides.
//!
//! The work is three steps, so a host does the long one off the thread that
//! owns the workspace: [`prepare`] (the backup, the session folders and
//! their check), [`commit`] (the save) and [`finish`] (the record in
//! `ai\migration\state.json`). [`run`] does all three.
//!
//! Nothing is deleted here, and nothing that holds text of the user is
//! written over. A session folder that is in the way or failed its check is
//! moved to `ai\migration\replaced\`, and so is a temporary file that could
//! not be finished. The run journals, `queue.json` and the site rules of
//! the old structure are not touched at all.

use crate::agent_rt::clock::{Clock, IdSource};
use crate::agent_rt::permission::PermissionConfig;
use crate::agent_rt::session::{
    self, Imported, ModelRef, PermissionMode, SessionRecord, SessionStatus, ToolState,
    IMPORTED_FROM_WORKSPACE, SESSION_FILE, SESSION_SUBDIRS,
};
use crate::agent_rt::transcript::{
    self, AssistantContent, AssistantRow, ContentPart, LifecycleEvent, Row, StopReason, StoredRow,
    TurnLifecycleRow, UserRow,
};
use crate::ai_workspace::{
    self, move_new, replace_file, Conversation, StoredMessage, Workspace, RUNTIME_V1,
};
use crate::page_context::ContextKind;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

/// The folder of the move below the account root.
pub const MIGRATION_DIR: &str = "migration";
/// A portable workspace snapshot from before the first conversation was
/// moved. It is made once and never written again.
pub const BACKUP_FILE: &str = "workspace.pre-cutover.json";
/// Where a session folder goes that is in the way or failed its check.
pub const REPLACED_DIR: &str = "replaced";
pub const STATE_FILE: &str = "state.json";
pub const STATE_VERSION: u32 = 1;

/// Far above any real `state.json`: its largest part is the texts of the
/// five messages a queue holds.
const MAX_STATE_BYTES: u64 = 16 * 1024 * 1024;
/// The size a backup can have: the size a workspace file can have.
const MAX_BACKUP_BYTES: u64 = 32 * 1024 * 1024;
/// The last millisecond of the year 9999. A conversation that says it was
/// made later has no date a folder could be named with.
const MAX_CREATED_MS: u64 = 253_402_300_799_999;
/// The names tried for one thing in `replaced\`.
const MAX_REPLACED_NAMES: u32 = 10_000;

/// The error text of an answer that was stopped, as a run of the runtime
/// writes it.
pub const ABORTED_MESSAGE: &str = "Request was aborted";
/// The error text of an answer the old structure stored as failed. It kept
/// no text of the error.
pub const OLD_ERROR_MESSAGE: &str = "이전 구조에서 오류로 끝난 답입니다.";

// Why a conversation was not moved. A screen shows the text after "이
// 대화는 새 구조로 옮기지 못했습니다." (docs/CEF_CUTOVER.md, 3.5).
pub const FOLDER_EXISTS: &str = "세션 폴더가 이미 있습니다";
const FOLDER_UNREADABLE: &str = "세션 폴더가 이미 있는데 그 session.json을 읽을 수 없습니다";
const FOLDER_DIVERGED: &str =
    "세션 폴더가 이미 있고 옮긴 뒤에 이어졌는데, 거기 옮겨 둔 기록이 지금 대화의 메시지와 다릅니다";
const FOLDERS_CONTINUED: &str = "옮긴 뒤에 이어진 세션 폴더가 둘 이상 있습니다";
const NOT_VERIFIED: &str = "세션 폴더를 다시 읽으니 원래 메시지와 다릅니다";
const CHANGED: &str = "옮기는 동안 대화가 바뀌었습니다";
const GONE: &str = "옮기는 동안 대화가 없어졌습니다";
const BAD_FOLDER_NAME: &str = "대화의 id와 만든 시각으로 세션 폴더 이름을 만들 수 없습니다";
const NO_STORED_WORKSPACE: &str = "workspace.json이 없어 옮길 원본을 확인할 수 없습니다";
const STORED_DIFFERS: &str =
    "저장된 workspace.json의 메시지가 지금 대화와 달라 시작하지 않았습니다";
const BACKUP_NOT_A_FILE: &str = "백업 자리에 파일이 아닌 것이 있어 시작하지 않았습니다";
const BACKUP_UNREADABLE: &str = "이전에 만든 백업 파일을 읽을 수 없어 시작하지 않았습니다";

/// `<data dir>\ai`, spelled the way the runtime spells its account root.
pub fn account_root(data_dir: &Path) -> PathBuf {
    let root = data_dir.join("ai");
    std::path::absolute(&root).unwrap_or(root)
}

pub fn migration_dir(account_root: &Path) -> PathBuf {
    account_root.join(MIGRATION_DIR)
}

pub fn backup_path(account_root: &Path) -> PathBuf {
    migration_dir(account_root).join(BACKUP_FILE)
}

pub fn replaced_dir(account_root: &Path) -> PathBuf {
    migration_dir(account_root).join(REPLACED_DIR)
}

pub fn state_path(account_root: &Path) -> PathBuf {
    migration_dir(account_root).join(STATE_FILE)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Nothing was ever moved.
    #[default]
    None,
    /// A run began and its end was not recorded: it is going on, or the
    /// application stopped in it.
    Running,
    Done,
    DoneWithErrors,
}

/// A conversation that could not be moved. It is as it was.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub id: String,
    pub title: String,
    pub reason: String,
}

/// A message that waited in the queue of the old structure. The queue is
/// not moved; the text is kept in the record so it can be shown once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItem {
    pub conversation_id: String,
    pub title: String,
    pub prompt: String,
}

/// `ai\migration\state.json`. It holds no text of a conversation; the
/// texts of the waiting messages are the one exception.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    pub status: Status,
    pub started_at_ms: i64,
    /// `null` while the status is `running`.
    pub finished_at_ms: Option<i64>,
    /// The conversations that were moved, over all runs.
    pub migrated: usize,
    /// The conversations the last try of each could not move.
    pub failed: Vec<Failure>,
    /// The messages of moved conversations that had no partner: a question
    /// without an answer or an answer without a question.
    pub odd_messages: usize,
    pub queue_items: Vec<QueueItem>,
}

/// What `state.json` says; `None` without the file. An error is a file
/// that cannot be read or understood.
pub fn read_state(account_root: &Path) -> Result<Option<State>, String> {
    let path = state_path(account_root);
    let unreadable = |error: &dyn std::fmt::Display| {
        format!(
            "옮기기 기록을 읽을 수 없습니다 ({}): {error}",
            path.display()
        )
    };
    let length = match fs::metadata(&path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(unreadable(&error)),
    };
    if length > MAX_STATE_BYTES {
        return Err(unreadable(&"파일이 너무 큽니다"));
    }
    let bytes = fs::read(&path).map_err(|error| unreadable(&error))?;
    let state: State = serde_json::from_slice(&bytes).map_err(|error| unreadable(&error))?;
    if state.version != STATE_VERSION {
        return Err(unreadable(&format!(
            "지원하지 않는 버전입니다 ({})",
            state.version
        )));
    }
    Ok(Some(state))
}

/// The failures of `state` whose conversation is still there in the old
/// shape: the conversations a screen shows as not moved.
pub fn unmoved(state: &State, workspace: &Workspace) -> Vec<Failure> {
    let old: HashSet<&str> = workspace
        .conversations
        .iter()
        .filter(|conversation| !conversation.is_v1())
        .map(|conversation| conversation.id.as_str())
        .collect();
    state
        .failed
        .iter()
        .filter(|failure| old.contains(failure.id.as_str()))
        .cloned()
        .collect()
}

/// A conversation a run would move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planned {
    pub id: String,
    pub title: String,
    pub messages: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// The conversations that are still in the old shape, in the order of
    /// the workspace.
    pub conversations: Vec<Planned>,
    /// The conversations that run on the new runtime already.
    pub moved_already: usize,
}

/// What a run would move: every conversation of the old shape, or with
/// `only` that one conversation when it is of the old shape.
pub fn plan(workspace: &Workspace, only: Option<&str>) -> Plan {
    let mut plan = Plan::default();
    for conversation in &workspace.conversations {
        if conversation.is_v1() {
            plan.moved_already += 1;
        } else if only.is_none_or(|id| conversation.id == id) {
            plan.conversations.push(Planned {
                id: conversation.id.clone(),
                title: conversation.title.clone(),
                messages: conversation.messages.len(),
            });
        }
    }
    plan
}

/// What a run is given. Everything it would otherwise read from the
/// computer by itself is handed in.
pub struct Options<'a> {
    /// `<profile>\naru`: the folder `ai_workspace::load` and `save` take.
    pub data_dir: &'a Path,
    pub clock: &'a dyn Clock,
    /// Run ids for the turns the old structure gave none.
    pub ids: &'a dyn IdSource,
    /// The permission mode a moved session gets: the default of the
    /// account.
    pub permission_mode: PermissionMode,
    /// Only this conversation. Without it every conversation that is still
    /// in the old shape.
    pub only: Option<&'a str>,
    /// What waits in the queue of the old structure, for the record.
    pub queue: &'a [QueueItem],
}

/// What is called with a conversation id and its session folder.
type FolderHook<'a> = &'a dyn Fn(&str, &Path);

/// What a test does between the steps of one conversation.
#[derive(Default)]
struct Hooks<'a> {
    /// Called after the folder was written and before it is read back.
    after_write: Option<FolderHook<'a>>,
}

/// How an answer of the old structure ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Complete,
    /// `cancelled`, and `streaming`: an answer that was being written when
    /// the file was saved is read as one that was stopped.
    Stopped,
    Failed,
}

impl End {
    fn of_status(status: &str) -> Self {
        match status {
            "complete" => Self::Complete,
            "error" => Self::Failed,
            _ => Self::Stopped,
        }
    }

    fn of_stop(reason: StopReason) -> Option<Self> {
        match reason {
            StopReason::Stop => Some(Self::Complete),
            StopReason::Aborted => Some(Self::Stopped),
            StopReason::Error => Some(Self::Failed),
            StopReason::ToolUse | StopReason::Length => None,
        }
    }

    fn stop(self) -> (StopReason, Option<&'static str>, SessionStatus) {
        match self {
            Self::Complete => (StopReason::Stop, None, SessionStatus::Idle),
            Self::Stopped => (
                StopReason::Aborted,
                Some(ABORTED_MESSAGE),
                SessionStatus::Interrupted,
            ),
            Self::Failed => (
                StopReason::Error,
                Some(OLD_ERROR_MESSAGE),
                SessionStatus::Errored,
            ),
        }
    }
}

/// What the messages of a conversation and the rows written from them must
/// agree in: how many questions, how many answers, and a hash over the
/// role, the ending and the text of each, in their order.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mark {
    users: usize,
    answers: usize,
    digest: [u8; 32],
}

struct Marker {
    users: usize,
    answers: usize,
    hasher: Sha256,
}

impl Marker {
    fn new() -> Self {
        Self {
            users: 0,
            answers: 0,
            hasher: Sha256::new(),
        }
    }

    fn add(&mut self, tag: [u8; 2], text: &str) {
        self.hasher.update(tag);
        // The length keeps two texts from being read as one.
        self.hasher.update((text.len() as u64).to_le_bytes());
        self.hasher.update(text.as_bytes());
    }

    fn user(&mut self, text: &str) {
        self.users += 1;
        self.add([b'u', 0], text);
    }

    fn answer(&mut self, end: End, text: &str) {
        self.answers += 1;
        let end = match end {
            End::Complete => 1,
            End::Stopped => 2,
            End::Failed => 3,
        };
        self.add([b'a', end], text);
    }

    fn finish(self) -> Mark {
        Mark {
            users: self.users,
            answers: self.answers,
            digest: self.hasher.finalize().into(),
        }
    }
}

fn mark_of_messages(messages: &[StoredMessage]) -> Mark {
    let mut marker = Marker::new();
    for message in messages {
        if message.role == "user" {
            marker.user(&message.text);
        } else {
            marker.answer(End::of_status(&message.status), &message.text);
        }
    }
    marker.finish()
}

/// The mark of rows that were written by [`rows_of`]; `None` when a row is
/// there that it never writes.
fn mark_of_rows(rows: &[StoredRow]) -> Option<Mark> {
    let mut marker = Marker::new();
    for stored in rows {
        match &stored.row {
            Row::TurnLifecycle(_) => {}
            Row::User(row) => {
                // The first part is what the user wrote; a second one says
                // what was attached then.
                let ContentPart::Text { text } = row.content.first()? else {
                    return None;
                };
                marker.user(text);
            }
            Row::Assistant(row) => {
                let end = End::of_stop(row.stop_reason)?;
                let mut text = String::new();
                for part in &row.content {
                    let AssistantContent::Text { text: part, .. } = part else {
                        return None;
                    };
                    text.push_str(part);
                }
                marker.answer(end, &text);
            }
            _ => return None,
        }
    }
    Some(marker.finish())
}

/// A text as part of one line: a line break or another control character
/// becomes a space.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// What a user message of the old structure showed beside its text and a
/// row has no place for: where its attachments came from (their content
/// was never stored) and the routine that sent it. One line each, in
/// English like every other text the host writes for the model.
fn note_of(message: &StoredMessage) -> Option<String> {
    let mut lines = Vec::new();
    if !message.attachments.is_empty() {
        let items: Vec<String> = message
            .attachments
            .iter()
            .map(|attachment| {
                let title = one_line(&attachment.title);
                let from_tab = |kind: &str| {
                    let url = one_line(&attachment.url);
                    if url.is_empty() {
                        format!("{kind} \"{title}\"")
                    } else {
                        format!("{kind} \"{title}\" {url}")
                    }
                };
                match attachment.kind {
                    ContextKind::Page => from_tab("page"),
                    ContextKind::Selection => from_tab("selection"),
                    ContextKind::File => format!("file \"{title}\""),
                    ContextKind::Image => format!(
                        "image \"{title}\" {}x{}",
                        attachment.width, attachment.height
                    ),
                }
            })
            .collect();
        lines.push(format!(
            "[Attached then, content not kept: {}]",
            items.join("; ")
        ));
    }
    if let Some(routine) = &message.routine {
        lines.push(format!("[Sent by routine \"{}\"]", one_line(&routine.name)));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn user_row(timestamp: i64, message: &StoredMessage) -> Row {
    let mut content = vec![ContentPart::text(message.text.clone())];
    if let Some(note) = note_of(message) {
        content.push(ContentPart::text(note));
    }
    Row::User(UserRow {
        timestamp,
        content,
        metadata: None,
    })
}

/// The answer as a row, and the status its turn ended with.
fn answer_row(
    timestamp: i64,
    message: &StoredMessage,
    conversation: &Conversation,
) -> (Row, SessionStatus) {
    let (stop_reason, error_message, status) = End::of_status(&message.status).stop();
    // An answer that came up from a version 1 file names no author: it was
    // written by what the conversation names.
    let (provider, model) = match &message.author {
        Some(author) => (author.provider.clone(), author.model.clone()),
        None => (conversation.provider.clone(), conversation.model.clone()),
    };
    let row = Row::Assistant(AssistantRow {
        timestamp,
        // An answer without text has no text part: a screen leaves an
        // empty one out.
        content: if message.text.is_empty() {
            Vec::new()
        } else {
            vec![AssistantContent::text(message.text.clone())]
        },
        stop_reason,
        error_message: error_message.map(str::to_owned),
        provider,
        model,
        usage: None,
        provider_data: None,
    });
    (row, status)
}

/// The rows of one conversation with what they are checked by.
struct Built {
    rows: Vec<Row>,
    /// The turns: a question with its answer.
    turns: u64,
    mark: Mark,
}

/// Writes the messages of a conversation as rows (docs/CEF_CUTOVER.md,
/// 3.2). A question followed by an answer is a turn: `start`, the question,
/// the answer, `end`. A message without a partner is one row of its role.
///
/// The old messages have no time. The first row gets the time the
/// conversation was made at, which is real, and every further row one
/// millisecond more: the rows stay in order, and no time is made up that a
/// screen would show as the time of a message.
fn rows_of(conversation: &Conversation, ids: &dyn IdSource) -> Built {
    let messages = &conversation.messages;
    let mut rows = Vec::with_capacity(messages.len() * 2);
    let mut stamp = i64::try_from(conversation.created_at).unwrap_or(i64::MAX);
    let mut next = move || {
        let now = stamp;
        stamp = stamp.saturating_add(1);
        now
    };
    let mut turns = 0;
    let mut index = 0;
    while index < messages.len() {
        let message = &messages[index];
        let answer = messages
            .get(index + 1)
            .filter(|answer| message.role == "user" && answer.role == "assistant");
        let Some(answer) = answer else {
            rows.push(if message.role == "user" {
                user_row(next(), message)
            } else {
                answer_row(next(), message, conversation).0
            });
            index += 1;
            continue;
        };
        // The ids the old structure gave the turn are kept, so the journal
        // of its run (`ai\runs\<run id>.jsonl`) still belongs to it.
        let turn_id = message
            .turn_id
            .clone()
            .or_else(|| answer.turn_id.clone())
            .unwrap_or_else(|| message.id.clone());
        let run_id = message
            .run_id
            .clone()
            .or_else(|| answer.run_id.clone())
            .unwrap_or_else(|| ids.new_id());
        let lifecycle = |timestamp, event, status| {
            Row::TurnLifecycle(TurnLifecycleRow {
                timestamp,
                event,
                turn_id: turn_id.clone(),
                run_id: run_id.clone(),
                status,
            })
        };
        rows.push(lifecycle(next(), LifecycleEvent::Start, None));
        rows.push(user_row(next(), message));
        let (row, status) = answer_row(next(), answer, conversation);
        rows.push(row);
        rows.push(lifecycle(next(), LifecycleEvent::End, Some(status)));
        turns += 1;
        index += 2;
    }
    Built {
        rows,
        turns,
        mark: mark_of_messages(messages),
    }
}

/// A session folder that was there before the conversation of its id was
/// moved (docs/CEF_CUTOVER.md, 3.4, step 3).
enum Existing {
    /// What a run that did not reach its commit left behind: no
    /// `session.json`, or the moved rows and nothing after them. The
    /// messages in the workspace are whole, so it is set aside and made
    /// again.
    Leftover,
    /// The moved rows and rows of later runs: the conversation was moved,
    /// went on, and the workspace was put back from the backup. The folder
    /// is taken as it is.
    Continued,
    /// Not a folder this move made, or one it cannot tell: nothing is
    /// touched and the conversation is not moved.
    Foreign(String),
}

fn classify(dir: &Path, id: &str, source: &Mark) -> Existing {
    match fs::symlink_metadata(dir.join(SESSION_FILE)) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Existing::Leftover,
        Err(error) => return Existing::Foreign(format!("{FOLDER_UNREADABLE}: {error}")),
    }
    let record = match session::load(dir) {
        Ok(record) => record,
        Err(error) => return Existing::Foreign(format!("{FOLDER_UNREADABLE}: {error}")),
    };
    let imported = match record.imported {
        Some(imported) if record.id == id && imported.from == IMPORTED_FROM_WORKSPACE => imported,
        _ => return Existing::Foreign(FOLDER_EXISTS.into()),
    };
    let bytes = match fs::read(dir.join(transcript::FILE_NAME)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Existing::Foreign(format!("{FOLDER_UNREADABLE}: {error}")),
    };
    // Nothing was written after the moved rows (a transcript that is
    // shorter lost part of them): the folder holds nothing the workspace
    // does not.
    if bytes.len() as u64 <= imported.bytes {
        return Existing::Leftover;
    }
    // The folder is taken as it is only when what was moved into it is
    // what the conversation holds now. If the conversation went on in the
    // old structure too, taking the folder would drop those messages.
    let moved = &bytes[..imported.bytes as usize];
    let scanned = transcript::scan(moved);
    let same = moved.last().is_none_or(|byte| *byte == b'\n')
        && scanned.skipped == 0
        && !scanned.dropped_tail
        && mark_of_rows(&scanned.rows).as_ref() == Some(source);
    if same {
        Existing::Continued
    } else {
        Existing::Foreign(FOLDER_DIVERGED.into())
    }
}

/// The session folders that exist, by the session id of their name.
fn session_folders(account_root: &Path) -> io::Result<HashMap<String, Vec<PathBuf>>> {
    let mut found: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let entries = match fs::read_dir(session::sessions_root(account_root)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(found),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(id) = name.to_str().and_then(session::id_of_folder) {
            found.entry(id.to_owned()).or_default().push(entry.path());
        }
    }
    Ok(found)
}

/// Moves a file or a folder into `ai\migration\replaced\` under its own
/// name, or under that name with a number when the name is taken. Nothing
/// that is there already is replaced. Returns where it is now.
fn set_aside(account_root: &Path, path: &Path) -> io::Result<PathBuf> {
    let replaced = replaced_dir(account_root);
    fs::create_dir_all(&replaced)?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no name"))?
        .to_string_lossy()
        .into_owned();
    for number in 1..=MAX_REPLACED_NAMES {
        let target = if number == 1 {
            replaced.join(&name)
        } else {
            replaced.join(format!("{name}.{number}"))
        };
        if fs::symlink_metadata(&target).is_ok() {
            continue;
        }
        match move_new(path, &target) {
            Ok(()) => return Ok(target),
            // The name was taken in between.
            Err(_) if fs::symlink_metadata(&target).is_ok() => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name is left in the folder of replaced sessions",
    ))
}

/// A file name beside `name` that nothing has.
fn temporary_name(name: &str) -> String {
    let unique = uuid::Uuid::new_v4().simple().to_string();
    format!("{name}.tmp-{}", &unique[..12])
}

/// Writes a new file in full and to the disk.
fn write_new_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Temporary files a run left in `ai\migration\` when the application
/// stopped in it. They are not removed: they go where the other things go
/// that were set aside.
fn sweep_temporaries(account_root: &Path, replaced: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(migration_dir(account_root)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let temporary = name.to_str().is_some_and(|name| {
            name.starts_with(&format!("{BACKUP_FILE}.tmp-"))
                || name.starts_with(&format!("{STATE_FILE}.tmp-"))
        });
        if temporary {
            if let Ok(target) = set_aside(account_root, &entry.path()) {
                replaced.push(target);
            }
        }
    }
}

/// Step 2: the copy of `workspace.json` from before any conversation was
/// moved. It is made once. A backup that is there is never written again,
/// whatever the workspace holds by now; it only has to be a workspace file
/// that can be read, or there would be no way back and nothing is moved.
///
/// The copy is written under a temporary name and gets its name by a move
/// that fails when the name is taken, so a file of that name is always a
/// whole one.
fn ensure_backup(
    account_root: &Path,
    stored: &[u8],
    replaced: &mut Vec<PathBuf>,
) -> Result<PathBuf, String> {
    let path = backup_path(account_root);
    let failed = |error: &dyn std::fmt::Display| {
        format!(
            "백업을 저장하지 못해 시작하지 않았습니다 ({}): {error}",
            path.display()
        )
    };
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if !metadata.is_file() {
                return Err(format!("{BACKUP_NOT_A_FILE} ({})", path.display()));
            }
            let unreadable =
                |error: &dyn std::fmt::Display| format!("{BACKUP_UNREADABLE}: {error}");
            if metadata.len() > MAX_BACKUP_BYTES {
                return Err(unreadable(&path.display()));
            }
            let bytes = fs::read(&path).map_err(|error| unreadable(&error))?;
            ai_workspace::parse(&bytes, &path).map_err(|error| unreadable(&error))?;
            return Ok(path);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(failed(&error)),
    }
    let temporary = path.with_file_name(temporary_name(BACKUP_FILE));
    let written = write_new_file(&temporary, stored)
        .and_then(|()| fs::read(&temporary))
        .and_then(|bytes| {
            if bytes == stored {
                Ok(())
            } else {
                Err(io::Error::other("the copy differs from the file"))
            }
        })
        .and_then(|()| move_new(&temporary, &path));
    if let Err(error) = written {
        if fs::symlink_metadata(&temporary).is_ok() {
            if let Ok(target) = set_aside(account_root, &temporary) {
                replaced.push(target);
            }
        }
        return Err(failed(&error));
    }
    Ok(path)
}

/// Writes `state.json` beside the old one and puts it in its place in one
/// step.
fn write_state(
    account_root: &Path,
    state: &State,
    replaced: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let path = state_path(account_root);
    let failed = |error: &dyn std::fmt::Display| {
        format!(
            "옮기기 기록을 저장하지 못했습니다 ({}): {error}",
            path.display()
        )
    };
    let bytes = serde_json::to_vec(state).map_err(|error| failed(&error))?;
    fs::create_dir_all(migration_dir(account_root)).map_err(|error| failed(&error))?;
    let temporary = path.with_file_name(temporary_name(STATE_FILE));
    let written = write_new_file(&temporary, &bytes).and_then(|()| replace_file(&temporary, &path));
    if let Err(error) = written {
        if fs::symlink_metadata(&temporary).is_ok() {
            if let Ok(target) = set_aside(account_root, &temporary) {
                replaced.push(target);
            }
        }
        return Err(failed(&error));
    }
    Ok(())
}

/// The waiting messages a record names: the ones it named before and the
/// ones that wait now, each once.
fn merged_queue(before: &[QueueItem], now: &[QueueItem]) -> Vec<QueueItem> {
    let mut merged = before.to_vec();
    for item in now {
        if !merged.contains(item) {
            merged.push(item.clone());
        }
    }
    merged
}

/// A conversation whose session folder is written and checked. Nothing of
/// the workspace has changed for it yet.
#[derive(Debug)]
struct Ready {
    id: String,
    title: String,
    /// The name of its session folder below `sessions`.
    folder: String,
    /// The messages the folder was checked against. The commit takes them
    /// out of the workspace only when they are still these.
    source: Conversation,
    /// The folder was there and was taken as it is.
    adopted: bool,
}

/// A conversation the commit moved.
#[derive(Debug)]
struct Moved {
    id: String,
    adopted: bool,
}

/// What [`prepare`] did, for [`commit`] and [`finish`].
#[derive(Debug)]
pub struct Prepared {
    account_root: PathBuf,
    started_at_ms: i64,
    /// What `state.json` said before this run.
    prior: State,
    /// A `state.json` that cannot be understood is still in its place. It
    /// may hold texts of waiting messages, so no record is written over it.
    state_in_the_way: bool,
    total: usize,
    done: usize,
    ready: Vec<Ready>,
    moved: Vec<Moved>,
    failed: Vec<Failure>,
    replaced: Vec<PathBuf>,
    backup: Option<PathBuf>,
    queue: Vec<QueueItem>,
    stopped: bool,
}

impl Prepared {
    /// The conversations this run set out to move.
    pub fn total(&self) -> usize {
        self.total
    }
}

/// Steps 2 and 3 (docs/CEF_CUTOVER.md, 3.4): the backup, then for every
/// conversation of the old shape its session folder, written and read
/// back. `snapshot` is the workspace as it is on the disk. Nothing of
/// `workspace.json` changes here, so whatever happens in or after this
/// step every conversation is still whole in the old shape.
///
/// `progress` is told how many conversations are done of how many. When
/// `stop` says so the run ends before the next conversation; what was
/// prepared until then can still be committed.
pub fn prepare(
    options: &Options<'_>,
    snapshot: Workspace,
    progress: &dyn Fn(usize, usize),
    stop: &dyn Fn() -> bool,
) -> Prepared {
    prepare_with(options, snapshot, progress, stop, &Hooks::default())
}

fn prepare_with(
    options: &Options<'_>,
    snapshot: Workspace,
    progress: &dyn Fn(usize, usize),
    stop: &dyn Fn() -> bool,
    hooks: &Hooks<'_>,
) -> Prepared {
    let account_root = account_root(options.data_dir);
    let stored_state = read_state(&account_root);
    let state_unreadable = stored_state.is_err();
    let prior = stored_state.ok().flatten().unwrap_or_default();
    let planned: Vec<Conversation> = snapshot
        .conversations
        .into_iter()
        .filter(|conversation| {
            !conversation.is_v1() && options.only.is_none_or(|id| conversation.id == id)
        })
        .collect();
    let total = planned.len();
    let mut prepared = Prepared {
        started_at_ms: options.clock.now_ms(),
        state_in_the_way: state_unreadable,
        prior,
        total,
        done: 0,
        ready: Vec::new(),
        moved: Vec::new(),
        failed: Vec::new(),
        replaced: Vec::new(),
        backup: None,
        queue: options.queue.to_vec(),
        stopped: false,
        account_root,
    };
    if total == 0 {
        return prepared;
    }
    let mut existing = match preflight(options, &planned, &mut prepared) {
        Ok(existing) => existing,
        // Nothing was touched: no conversation is moved, each for this
        // reason.
        Err(reason) => {
            prepared.failed = planned
                .into_iter()
                .map(|conversation| Failure {
                    id: conversation.id.clone(),
                    title: conversation.title.clone(),
                    reason: reason.clone(),
                })
                .collect();
            prepared.done = total;
            progress(total, total);
            return prepared;
        }
    };
    for conversation in planned {
        if stop() {
            prepared.stopped = true;
            break;
        }
        let folders = existing.remove(&conversation.id).unwrap_or_default();
        let (id, title) = (conversation.id.clone(), conversation.title.clone());
        let moved = move_one(
            options,
            &prepared.account_root,
            conversation,
            folders,
            &mut prepared.replaced,
            hooks,
        );
        match moved {
            Ok(ready) => prepared.ready.push(ready),
            Err(reason) => prepared.failed.push(Failure { id, title, reason }),
        }
        prepared.done += 1;
        progress(prepared.done, total);
    }
    prepared
}

/// What has to stand before the first conversation is touched: the file
/// on the disk holds the messages that are about to be moved, the backup
/// is there, and the record says a run is going on. Returns the session
/// folders that exist.
fn preflight(
    options: &Options<'_>,
    planned: &[Conversation],
    prepared: &mut Prepared,
) -> Result<HashMap<String, Vec<PathBuf>>, String> {
    let root = prepared.account_root.clone();
    let directory = migration_dir(&root);
    fs::create_dir_all(&directory).map_err(|error| {
        format!(
            "옮기기 폴더를 만들지 못해 시작하지 않았습니다 ({}): {error}",
            directory.display()
        )
    })?;
    sweep_temporaries(&root, &mut prepared.replaced);
    if prepared.state_in_the_way {
        // It may hold the texts of waiting messages: it is kept, under
        // another name.
        let target = set_aside(&root, &state_path(&root)).map_err(|error| {
            format!("읽을 수 없는 옮기기 기록을 옮겨 두지 못해 시작하지 않았습니다: {error}")
        })?;
        prepared.replaced.push(target);
        prepared.state_in_the_way = false;
    }
    // The backup describes the workspace on disk, which has to hold what
    // is moved. A file of version 1 holds the same messages without their
    // ids, which are made up when it is read: the texts are compared.
    let stored = ai_workspace::read_stored(options.data_dir)?.ok_or(NO_STORED_WORKSPACE)?;
    let on_disk = ai_workspace::parse(&stored, &options.data_dir.join("ai/workspace.json"))?;
    let by_id: HashMap<&str, &Conversation> = on_disk
        .conversations
        .iter()
        .map(|conversation| (conversation.id.as_str(), conversation))
        .collect();
    let same = planned.iter().all(|conversation| {
        by_id.get(conversation.id.as_str()).is_some_and(|stored| {
            !stored.is_v1()
                && mark_of_messages(&stored.messages) == mark_of_messages(&conversation.messages)
        })
    });
    if !same {
        return Err(STORED_DIFFERS.into());
    }
    prepared.backup = Some(ensure_backup(&root, &stored, &mut prepared.replaced)?);
    let running = State {
        version: STATE_VERSION,
        status: Status::Running,
        started_at_ms: prepared.started_at_ms,
        finished_at_ms: None,
        migrated: prepared.prior.migrated,
        failed: prepared.prior.failed.clone(),
        odd_messages: prepared.prior.odd_messages,
        queue_items: merged_queue(&prepared.prior.queue_items, &prepared.queue),
    };
    write_state(&root, &running, &mut prepared.replaced)?;
    session_folders(&root)
        .map_err(|error| format!("세션 폴더 목록을 읽지 못해 시작하지 않았습니다: {error}"))
}

/// Step 3 for one conversation. An error is the reason it was not moved;
/// the conversation is as it was.
fn move_one(
    options: &Options<'_>,
    account_root: &Path,
    conversation: Conversation,
    folders: Vec<PathBuf>,
    replaced: &mut Vec<PathBuf>,
    hooks: &Hooks<'_>,
) -> Result<Ready, String> {
    if conversation.created_at > MAX_CREATED_MS || !session::valid_id(&conversation.id) {
        return Err(BAD_FOLDER_NAME.into());
    }
    let built = rows_of(&conversation, options.ids);
    // Every folder of this id is looked at before one is moved: when one
    // of them stops the conversation nothing is touched.
    let mut continued = None;
    let mut leftovers = Vec::new();
    for dir in folders {
        match classify(&dir, &conversation.id, &built.mark) {
            Existing::Leftover => leftovers.push(dir),
            Existing::Continued if continued.is_some() => return Err(FOLDERS_CONTINUED.into()),
            Existing::Continued => continued = Some(dir),
            Existing::Foreign(reason) => return Err(reason),
        }
    }
    for dir in leftovers {
        let target = set_aside(account_root, &dir).map_err(|error| {
            format!(
                "하다 만 세션 폴더를 옮겨 두지 못했습니다 ({}): {error}",
                dir.display()
            )
        })?;
        replaced.push(target);
    }
    let (folder, adopted) = match continued {
        Some(dir) => (
            dir.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            true,
        ),
        None => (
            write_new(
                options,
                account_root,
                &conversation,
                &built,
                replaced,
                hooks,
            )?,
            false,
        ),
    };
    Ok(Ready {
        id: conversation.id.clone(),
        title: conversation.title.clone(),
        folder,
        source: conversation,
        adopted,
    })
}

/// Makes the session folder of a conversation and checks it. Returns the
/// name of the folder. A folder that was made and did not pass is moved to
/// `replaced\`, never removed.
fn write_new(
    options: &Options<'_>,
    account_root: &Path,
    conversation: &Conversation,
    built: &Built,
    replaced: &mut Vec<PathBuf>,
    hooks: &Hooks<'_>,
) -> Result<String, String> {
    let created = conversation.created_at as i64;
    // The date of the folder is the local date of the day the
    // conversation was made.
    let date = session::local_date(created, options.clock.zone(created).offset_ms);
    let folder = session::folder_name(&date, &conversation.id);
    if session::id_of_folder(&folder) != Some(conversation.id.as_str()) {
        return Err(BAD_FOLDER_NAME.into());
    }
    let failed = |error: io::Error| format!("세션 폴더를 쓰지 못했습니다: {error}");
    let cwd = session::cwd_for(account_root, conversation.project_id.as_deref())
        .map_err(|error| format!("작업 폴더를 만들지 못했습니다: {error}"))?;
    let record = SessionRecord {
        version: session::VERSION,
        id: conversation.id.clone(),
        status: SessionStatus::Idle,
        permission_mode: options.permission_mode,
        cwd: cwd.to_string_lossy().into_owned(),
        parent_id: None,
        side_chat_parent_id: None,
        side_chat_system_shared: None,
        routine_id: None,
        final_confirm: false,
        permission: PermissionConfig::default(),
        model: ModelRef {
            provider: conversation.provider.clone(),
            id: conversation.model.clone(),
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
        created_at_ms: created,
        // When the conversation was last used, which is real too.
        updated_at_ms: i64::try_from(conversation.updated_at)
            .unwrap_or(created)
            .max(created),
    };
    let root = session::sessions_root(account_root);
    fs::create_dir_all(&root).map_err(failed)?;
    let dir = root.join(&folder);
    // A folder of this name that is there is not this run's to touch.
    fs::create_dir(&dir).map_err(failed)?;
    let written = fill_session(&dir, record, built, options.clock.now_ms());
    if let Some(after_write) = hooks.after_write {
        after_write(&conversation.id, &dir);
    }
    let checked = written
        .map_err(failed)
        .and_then(|bytes| verify(&dir, &conversation.id, built, bytes));
    if let Err(reason) = checked {
        if let Ok(target) = set_aside(account_root, &dir) {
            replaced.push(target);
        }
        return Err(reason);
    }
    Ok(folder)
}

/// Fills a new session folder: the three subfolders, then every row of
/// `messages.jsonl`, and `session.json` last, which says how long the
/// transcript was when it was written. A folder without `session.json` is
/// one that was not finished. Returns the length of the transcript.
fn fill_session(
    dir: &Path,
    mut record: SessionRecord,
    built: &Built,
    now_ms: i64,
) -> io::Result<u64> {
    for name in SESSION_SUBDIRS {
        fs::create_dir(dir.join(name))?;
    }
    // One row a line, as `Transcript::append` writes them.
    let mut bytes = Vec::new();
    for row in &built.rows {
        serde_json::to_writer(&mut bytes, row).map_err(io::Error::other)?;
        bytes.push(b'\n');
    }
    write_new_file(&dir.join(transcript::FILE_NAME), &bytes)?;
    record.imported = Some(Imported {
        from: IMPORTED_FROM_WORKSPACE.into(),
        at_ms: now_ms,
        turns: built.turns,
        bytes: bytes.len() as u64,
    });
    session::save(dir, &record)?;
    Ok(bytes.len() as u64)
}

/// Reads a session folder back the way the runtime reads it and compares
/// it with the messages it was written from: as many questions, as many
/// answers, and the same hash over their texts.
fn verify(dir: &Path, id: &str, built: &Built, written: u64) -> Result<(), String> {
    let unread = |error: io::Error| format!("{NOT_VERIFIED}: {error}");
    let bytes = fs::read(dir.join(transcript::FILE_NAME)).map_err(unread)?;
    let scanned = transcript::scan(&bytes);
    let rows = bytes.len() as u64 == written
        && scanned.skipped == 0
        && !scanned.dropped_tail
        && mark_of_rows(&scanned.rows).as_ref() == Some(&built.mark);
    let record = session::load(dir).map_err(unread)?;
    let session = record.id == id
        && record.imported.is_some_and(|imported| {
            imported.from == IMPORTED_FROM_WORKSPACE
                && imported.bytes == written
                && imported.turns == built.turns
        });
    if rows && session {
        Ok(())
    } else {
        Err(NOT_VERIFIED.into())
    }
}

/// Step 4, the commit (docs/CEF_CUTOVER.md, 3.4): the conversations whose
/// session folder passed its check get `runtime` and `session_dir` and
/// lose their messages, in one atomic save of `workspace.json`. Until that
/// save has replaced the file every one of them is whole in the old shape,
/// and from then on whole in its session folder.
///
/// `workspace` is the workspace as it is now. A conversation that is not
/// what was prepared any more is left as it is and counts as not moved.
/// `workspace` changes only when the save succeeded. Returns whether the
/// file was saved; an error is a save that failed, and then nothing has
/// changed.
pub fn commit(
    data_dir: &Path,
    workspace: &mut Workspace,
    prepared: &mut Prepared,
) -> Result<bool, String> {
    let mut next = workspace.clone();
    let mut taken = Vec::new();
    for ready in std::mem::take(&mut prepared.ready) {
        match take_out(&mut next, &ready) {
            Ok(()) => taken.push(ready),
            Err(reason) => prepared.failed.push(Failure {
                id: ready.id,
                title: ready.title,
                reason: reason.into(),
            }),
        }
    }
    if taken.is_empty() {
        return Ok(false);
    }
    match ai_workspace::save(data_dir, &next) {
        Ok(()) => {
            *workspace = next;
            prepared.moved = taken
                .into_iter()
                .map(|ready| Moved {
                    id: ready.id,
                    adopted: ready.adopted,
                })
                .collect();
            Ok(true)
        }
        Err(error) => {
            // The session folders stay where they are: the next run finds
            // them as what a run without a commit left behind.
            prepared
                .failed
                .extend(taken.into_iter().map(|ready| Failure {
                    id: ready.id,
                    title: ready.title,
                    reason: format!("작업 공간을 저장하지 못했습니다: {error}"),
                }));
            Err(error)
        }
    }
}

/// Makes one conversation of `workspace` one of the new runtime.
fn take_out(workspace: &mut Workspace, ready: &Ready) -> Result<(), &'static str> {
    let conversation = workspace
        .conversations
        .iter_mut()
        .find(|conversation| conversation.id == ready.id)
        .ok_or(GONE)?;
    if conversation.is_v1()
        || conversation.messages != ready.source.messages
        || session::id_of_folder(&ready.folder) != Some(ready.id.as_str())
    {
        return Err(CHANGED);
    }
    // The shape `ai_workspace` asks of a conversation of the new runtime.
    // The title, the project, the times and whether it is put away stay.
    conversation.messages.clear();
    conversation.runtime = Some(RUNTIME_V1.into());
    conversation.session_dir = Some(ready.folder.clone());
    Ok(())
}

/// What a run did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// What `state.json` says now.
    pub state: State,
    /// The conversations this run set out to move, and how many of them
    /// it got to.
    pub total: usize,
    pub done: usize,
    /// The conversations this run moved.
    pub moved: Vec<String>,
    /// The ones among them whose session folder was there and was taken
    /// as it is.
    pub adopted: Vec<String>,
    /// What this run moved to `ai\migration\replaced\`, where it is now.
    pub replaced: Vec<PathBuf>,
    /// The backup, when it is there.
    pub backup: Option<PathBuf>,
    /// The run was told to stop before it got to every conversation.
    pub stopped: bool,
    /// `state.json` could not be written. `state` is still what the run
    /// did; the file says less.
    pub state_error: Option<String>,
}

/// How many conversations of the workspace were moved, and how many of
/// their messages had no partner, as the session folders say it: the
/// conversations of the new runtime whose `session.json` says the first
/// rows were moved there, and among those rows the questions and answers
/// that are not part of a turn.
///
/// The record is counted from what is there, never added up from run to
/// run: a run that died after its commit, a record that was lost and a
/// workspace that was put back from the backup and moved again all leave
/// the same numbers.
fn count_moved(account_root: &Path, workspace: &Workspace) -> (usize, usize) {
    let root = session::sessions_root(account_root);
    let (mut moved, mut odd) = (0, 0);
    for conversation in &workspace.conversations {
        let Some(folder) = conversation
            .session_dir
            .as_deref()
            .filter(|_| conversation.is_v1())
        else {
            continue;
        };
        let dir = root.join(folder);
        let Some(imported) = session::load(&dir).ok().and_then(|record| record.imported) else {
            continue;
        };
        moved += 1;
        let Ok(bytes) = fs::read(dir.join(transcript::FILE_NAME)) else {
            continue;
        };
        let end = bytes.len().min(imported.bytes as usize);
        if let Some(mark) = mark_of_rows(&transcript::scan(&bytes[..end]).rows) {
            let in_turns = usize::try_from(imported.turns)
                .unwrap_or(usize::MAX)
                .saturating_mul(2);
            odd += (mark.users + mark.answers).saturating_sub(in_turns);
        }
    }
    (moved, odd)
}

/// Step 6: the record of the run in `ai\migration\state.json`. `workspace`
/// is the workspace after [`commit`].
///
/// A run that was told to stop leaves the status `running`: what it
/// prepared is committed and the rest is still to do. A run with nothing
/// to move writes nothing, unless the record still says `running` for a
/// run that in fact came to its commit.
pub fn finish(clock: &dyn Clock, workspace: &Workspace, prepared: Prepared) -> Report {
    let Prepared {
        account_root,
        started_at_ms,
        prior,
        state_in_the_way,
        total,
        done,
        ready,
        moved,
        mut failed,
        mut replaced,
        backup,
        queue,
        stopped,
    } = prepared;
    // Without a commit what was prepared was not moved.
    failed.extend(ready.into_iter().map(|ready| Failure {
        id: ready.id,
        title: ready.title,
        reason: "확정 저장을 하지 않았습니다".into(),
    }));
    let backup = backup.or_else(|| Some(backup_path(&account_root)).filter(|path| path.is_file()));
    let report = |state: State, replaced: Vec<PathBuf>, state_error: Option<String>| Report {
        state,
        total,
        done,
        moved: moved.iter().map(|moved| moved.id.clone()).collect(),
        adopted: moved
            .iter()
            .filter(|moved| moved.adopted)
            .map(|moved| moved.id.clone())
            .collect(),
        replaced,
        backup: backup.clone(),
        stopped,
        state_error,
    };
    // Nothing was to be moved and the record does not wait for an end.
    if total == 0 && prior.status != Status::Running {
        return report(prior, replaced, None);
    }
    // The last try of a conversation is the one that counts.
    let tried: HashSet<&str> = moved
        .iter()
        .map(|moved| moved.id.as_str())
        .chain(failed.iter().map(|failure| failure.id.as_str()))
        .collect();
    let mut all_failed: Vec<Failure> = prior
        .failed
        .iter()
        .filter(|failure| !tried.contains(failure.id.as_str()))
        .cloned()
        .collect();
    all_failed.append(&mut failed);
    let (migrated, odd_messages) = count_moved(&account_root, workspace);
    let mut state = State {
        version: STATE_VERSION,
        status: Status::Running,
        started_at_ms: if total == 0 {
            prior.started_at_ms
        } else {
            started_at_ms
        },
        finished_at_ms: None,
        migrated,
        failed: all_failed,
        odd_messages,
        queue_items: merged_queue(&prior.queue_items, &queue),
    };
    // A conversation that was deleted since, or is moved by now, is not
    // one that could not be moved.
    state.failed = unmoved(&state, workspace);
    if !stopped {
        state.status = if state.failed.is_empty() {
            Status::Done
        } else {
            Status::DoneWithErrors
        };
        state.finished_at_ms = Some(clock.now_ms());
    }
    let state_error = if state_in_the_way {
        Some(format!(
            "읽을 수 없는 옮기기 기록이 자리에 있어 새 기록을 쓰지 않았습니다 ({})",
            state_path(&account_root).display()
        ))
    } else {
        write_state(&account_root, &state, &mut replaced).err()
    };
    report(state, replaced, state_error)
}

/// Steps 2 to 6 in one call: [`prepare`], [`commit`] and [`finish`].
/// `workspace` is the workspace as it is in `workspace.json`; it is the
/// workspace after the commit when this returns. Running it again moves
/// what is left: a conversation that was moved is passed over.
pub fn run(options: &Options<'_>, workspace: &mut Workspace) -> Report {
    let mut prepared = prepare(options, workspace.clone(), &|_, _| {}, &|| false);
    // A save that failed is in the report: every conversation it was to
    // move is named there with the reason.
    let _ = commit(options.data_dir, workspace, &mut prepared);
    finish(options.clock, workspace, prepared)
}
