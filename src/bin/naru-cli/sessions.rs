//! Read-only catalog and text transcripts from the selected browser profile.

use naru_browser::{
    agent_rt::{
        runtime::visible_answer_text,
        session::{self, SessionRecord, SessionStatus},
        transcript::{self, AssistantContent, AssistantRow, LifecycleEvent, Row, StopReason},
    },
    ai_workspace::{self, Conversation, StoredMessage, Workspace},
    shell_core::DATA_DIR_NAME,
};
use serde_json::{json, Value};
use std::{
    cmp::Reverse,
    collections::HashSet,
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime},
};
use uuid::{Uuid, Version};

const WORKSPACE_FILE: &str = "workspace.json";
const ACCOUNT_FOLDERS: [&str; 2] = [DATA_DIR_NAME, "ai"];
const MAX_RECORD_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TRANSCRIPT_BYTES: u64 = 64 * 1024 * 1024;
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(250);
const WAIT_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const UNKNOWN: &str = "이 프로필에서 대화를 찾을 수 없습니다.";
const MISSING_FOLDER: &str = "대화의 세션 폴더 정보가 올바르지 않습니다.";
const MISSING_RECORD: &str = "대화의 세션 정보를 찾을 수 없습니다.";
const MISSING_TRANSCRIPT: &str = "대화 기록 파일을 찾을 수 없습니다.";

pub(super) fn list_projects(profile: &Path) -> Result<Vec<Value>, String> {
    let workspace = load_workspace(profile)?;
    Ok(workspace
        .projects
        .into_iter()
        .map(|project| json!({ "id": project.id, "name": project.name }))
        .collect())
}

pub(super) fn list(
    profile: &Path,
    project_id: Option<&str>,
    archived: bool,
    limit: usize,
    offset: usize,
) -> Result<Value, String> {
    let workspace = load_workspace(profile)?;
    let mut conversations: Vec<_> = workspace
        .conversations
        .iter()
        .filter(|conversation| conversation.is_listed())
        .filter(|conversation| conversation.is_ordinary() && conversation.archived == archived)
        .filter(|conversation| {
            project_id.is_none_or(|id| conversation.project_id.as_deref() == Some(id))
        })
        .collect();
    conversations.sort_by_key(|&conversation| (Reverse(conversation.updated_at), &conversation.id));
    let total = conversations.len();
    let sessions: Vec<_> = conversations
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(session_fields)
        .collect();
    let mut reply = json!({ "ok": true, "sessions": sessions, "total": total, "offset": offset });
    if let Some(id) = project_id {
        reply["project_id"] = json!(id);
    }
    Ok(reply)
}

pub(super) fn inspect(
    profile: &Path,
    id: &str,
    limit: usize,
    offset: usize,
) -> Result<Value, String> {
    let workspace = workspace_for_id(profile, id)?;
    let conversation = find_conversation(&workspace, id)?;
    let mut page = MessagePage::default();
    let state = if conversation.is_v1() {
        read_runtime(profile, conversation, |row| {
            page.push_runtime(row, limit, offset)
        })?
    } else {
        page.total = conversation.messages.len();
        page.messages = conversation
            .messages
            .iter()
            .skip(offset)
            .take(limit)
            .map(legacy_message)
            .collect();
        ReadState::default()
    };
    Ok(json!({
        "ok": true,
        "session": inspected_session(conversation, &state),
        "messages": page.messages,
        "total": page.total,
        "offset": offset,
        "skipped_rows": state.skipped_rows,
        "incomplete_tail": state.incomplete_tail,
    }))
}

pub(super) fn latest(profile: &Path, id: &str) -> Result<Value, String> {
    let workspace = workspace_for_id(profile, id)?;
    let conversation = find_conversation(&workspace, id)?;
    let (latest_answer, state) = if conversation.is_v1() {
        let mut latest = None;
        let state = read_runtime(profile, conversation, |row| {
            let Row::Assistant(answer) = row else {
                return;
            };
            if let Some(message) = completed_runtime_answer(&answer) {
                latest = Some(message);
            }
        })?;
        (latest, state)
    } else {
        let latest = conversation
            .messages
            .iter()
            .rev()
            .find_map(completed_legacy_answer);
        (latest, ReadState::default())
    };
    Ok(json!({
        "ok": true,
        "session": inspected_session(conversation, &state),
        "latest_answer": latest_answer,
        "skipped_rows": state.skipped_rows,
        "incomplete_tail": state.incomplete_tail,
    }))
}

pub(super) fn wait(profile: &Path, id: &str, timeout: Duration) -> Result<Value, String> {
    validate_id(id)?;
    let started = Instant::now();
    let mut observer = WaitObserver::default();
    let mut sample = observer.sample(profile, id)?;
    let mut open_turn = None;
    loop {
        let status = match sample {
            WaitSample::Finished { status, answer, ok } => {
                return Ok(wait_result(id, status, ok, false, answer));
            }
            WaitSample::Idle { folder, record } => {
                let folders = session_folders(&folder);
                let (transcript, path) =
                    open_profile_file(profile, &folders, transcript::FILE_NAME)?
                        .ok_or(MISSING_TRANSCRIPT)?;
                let version = file_version(&transcript, &path)?;
                if open_turn != Some(version) {
                    let len = snapshot_len(&transcript, &path, MAX_TRANSCRIPT_BYTES)?;
                    let mut final_turn = FinalTurn::default();
                    let scanned =
                        read_transcript_rows(&transcript, &path, len, |row| final_turn.push(row));
                    drop(transcript);

                    // The runtime appends Start before saving Running, and End
                    // before saving Idle. Recheck the catalog, record and transcript.
                    sample = observer.sample(profile, id)?;
                    if let WaitSample::Idle {
                        folder: current_folder,
                        record: current_record,
                    } = &sample
                    {
                        if current_folder == &folder && *current_record == record {
                            let (current_transcript, _) =
                                open_profile_file(profile, &folders, transcript::FILE_NAME)?
                                    .ok_or(MISSING_TRANSCRIPT)?;
                            if file_version(&current_transcript, &path)? == version {
                                let incomplete_tail = scanned?.incomplete_tail;
                                if final_turn.turn_id.is_none() {
                                    let answer = if incomplete_tail {
                                        None
                                    } else {
                                        final_turn.answer()
                                    };
                                    return Ok(wait_result(id, Some("idle"), true, false, answer));
                                }
                                open_turn = Some(version);
                            }
                        }
                    }
                } else {
                    sample = WaitSample::Idle { folder, record };
                }
                match sample {
                    WaitSample::Active(status) => status,
                    WaitSample::Idle { .. } => "idle",
                    WaitSample::Finished { .. } => continue,
                }
            }
            WaitSample::Active(status) => status,
        };
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(wait_result(id, Some(status), false, true, None));
        }
        thread::sleep(remaining.min(WAIT_POLL_INTERVAL));
        sample = observer.sample(profile, id)?;
    }
}

fn wait_result(
    id: &str,
    status: Option<&str>,
    ok: bool,
    timed_out: bool,
    answer: Option<Value>,
) -> Value {
    json!({
        "ok": ok,
        "id": id,
        "saved_status": status,
        "timed_out": timed_out,
        "latest_answer": answer,
    })
}

#[derive(Clone)]
enum WaitSample {
    Active(&'static str),
    Idle {
        folder: String,
        record: FileVersion,
    },
    Finished {
        status: Option<&'static str>,
        answer: Option<Value>,
        ok: bool,
    },
}

enum WaitTarget {
    Runtime(String),
    Legacy(WaitSample),
}

#[derive(Default)]
struct WaitObserver {
    catalog: Option<ObservedFile<WaitTarget>>,
    record: Option<ObservedFile<SessionStatus>>,
}

impl WaitObserver {
    fn sample(&mut self, profile: &Path, id: &str) -> Result<WaitSample, String> {
        let (file, path) =
            open_profile_file(profile, &ACCOUNT_FOLDERS, WORKSPACE_FILE)?.ok_or(UNKNOWN)?;
        let catalog = observe_file(&mut self.catalog, file, &path, |_| {
            let workspace = workspace_snapshot(profile)?.ok_or(UNKNOWN)?;
            let conversation = find_conversation(&workspace, id)?;
            if conversation.is_v1() {
                Ok(WaitTarget::Runtime(
                    runtime_folders(conversation)?[3].into(),
                ))
            } else {
                Ok(WaitTarget::Legacy(legacy_wait_sample(conversation)))
            }
        })?;
        let folder = match &catalog.value {
            WaitTarget::Runtime(folder) => folder,
            WaitTarget::Legacy(sample) => return Ok(sample.clone()),
        };
        let (file, path) =
            open_profile_file(profile, &session_folders(folder), session::SESSION_FILE)?
                .ok_or(MISSING_RECORD)?;
        let record = observe_file(&mut self.record, file, &path, |file| {
            read_record(file, &path, id).map(|record| record.status)
        })?;
        match record.value {
            SessionStatus::Idle => Ok(WaitSample::Idle {
                folder: folder.clone(),
                record: record.version,
            }),
            status if !status.is_terminal() => Ok(WaitSample::Active(status.as_str())),
            status => Ok(WaitSample::Finished {
                status: Some(status.as_str()),
                answer: None,
                ok: false,
            }),
        }
    }
}

struct ObservedFile<T> {
    version: FileVersion,
    value: T,
    read_at: Instant,
}

fn observe_file<'a, T>(
    observed: &'a mut Option<ObservedFile<T>>,
    file: File,
    path: &Path,
    read: impl FnOnce(File) -> Result<T, String>,
) -> Result<&'a ObservedFile<T>, String> {
    let version = file_version(&file, path)?;
    if observed
        .as_ref()
        .is_none_or(|old| old.version != version || old.read_at.elapsed() >= WAIT_REFRESH_INTERVAL)
    {
        let value = read(file)?;
        *observed = Some(ObservedFile {
            version,
            value,
            read_at: Instant::now(),
        });
    }
    Ok(observed.as_ref().expect("observed file version is set"))
}

fn legacy_wait_sample(conversation: &Conversation) -> WaitSample {
    let mut assistants = conversation
        .messages
        .iter()
        .rev()
        .filter(|message| !message.queued)
        .take_while(|message| message.role == "assistant");
    let Some(message) = assistants.next() else {
        return WaitSample::Finished {
            status: None,
            answer: None,
            ok: true,
        };
    };
    let (status, ok) = match message.status.as_str() {
        "complete" => ("complete", true),
        "error" => ("error", false),
        "streaming" => return WaitSample::Active("streaming"),
        _ => ("cancelled", false),
    };
    let answer = ok
        .then(|| {
            completed_legacy_answer(message)
                .or_else(|| assistants.find_map(completed_legacy_answer))
        })
        .flatten();
    WaitSample::Finished {
        status: Some(status),
        answer,
        ok,
    }
}

#[derive(Default)]
struct FinalTurn {
    turn_id: Option<String>,
    lifecycle: bool,
    ended: bool,
    candidate: Option<Value>,
}

impl FinalTurn {
    fn push(&mut self, row: Row) {
        match row {
            Row::TurnLifecycle(row) => {
                self.lifecycle = true;
                match row.event {
                    LifecycleEvent::Start => {
                        self.turn_id = Some(row.turn_id);
                        self.next_question();
                    }
                    LifecycleEvent::End => {
                        self.ended = self.turn_id.take().as_deref() == Some(row.turn_id.as_str())
                            && matches!(row.status, None | Some(SessionStatus::Idle));
                        if !self.ended {
                            self.candidate = None;
                        }
                    }
                    _ => {}
                }
            }
            Row::User(row) if !row.is_steer() => self.next_question(),
            Row::SystemMessage(row) if row.routine_notification.is_some() => self.next_question(),
            Row::Assistant(row) if !self.ended => {
                if let Some(answer) = completed_runtime_answer(&row) {
                    self.candidate = Some(answer);
                }
            }
            _ => {}
        }
    }

    fn next_question(&mut self) {
        // Queued follow-ups also start a question within a single run's
        // Start/End pair. Historical transcripts only have this boundary.
        self.candidate = None;
        self.ended = false;
    }

    fn answer(self) -> Option<Value> {
        if self.lifecycle && !self.ended {
            return None;
        }
        self.candidate
    }
}

pub(super) fn title(profile: &Path, id: &str) -> Result<String, String> {
    Ok(find_conversation(&workspace_for_id(profile, id)?, id)?
        .title
        .clone())
}

fn user_queue(record: &SessionRecord) -> impl Iterator<Item = &transcript::QueuedMessage> {
    record
        .queued_messages
        .iter()
        .filter(|message| message.routine_notification.is_none())
}

fn queue_record(profile: &Path, id: &str, sending: bool) -> Result<Option<SessionRecord>, String> {
    let workspace = workspace_for_id(profile, id)?;
    let conversation = find_conversation(&workspace, id)?;
    if sending && conversation.archived {
        return Err("보관된 대화에서 메시지를 보내려면 먼저 보관을 해제하세요.".into());
    }
    if !conversation.is_v1() {
        return Ok(None);
    }
    load_record(profile, &runtime_folders(conversation)?, id).map(Some)
}

pub(super) fn ensure_queued(
    profile: &Path,
    id: &str,
    timestamp: i64,
    before: Option<i64>,
    sending: bool,
) -> Result<(), String> {
    let record = queue_record(profile, id, sending)?;
    let contains = |stamp| {
        record
            .as_ref()
            .is_some_and(|record| user_queue(record).any(|item| item.timestamp == stamp))
    };
    if !contains(timestamp) {
        return Err("이 대기 메시지는 이미 보냈거나 지워졌거나 바뀌었습니다.".into());
    }
    if before.is_some_and(|stamp| !contains(stamp)) {
        return Err("대기열이 바뀌었습니다. 다시 옮겨 주세요.".into());
    }
    Ok(())
}

pub(super) fn queue(profile: &Path, id: &str) -> Result<Value, String> {
    let queued_messages: Vec<_> = if let Some(record) = queue_record(profile, id, false)? {
        user_queue(&record)
            .map(|message| {
                json!({
                    "timestamp": message.timestamp,
                    "text": transcript::joined_text(&message.content),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(json!({
        "ok": true,
        "id": id,
        "total": queued_messages.len(),
        "queued_messages": queued_messages,
    }))
}

/// Avoid starting a closed browser for an unknown or non-ordinary conversation.
pub(super) fn ensure_listed(profile: &Path, id: &str) -> Result<(), String> {
    find_conversation(&workspace_for_id(profile, id)?, id).map(|_| ())
}

pub(super) fn ensure_sendable(profile: &Path, id: &str) -> Result<(), String> {
    let workspace = workspace_for_id(profile, id)?;
    let conversation = find_conversation(&workspace, id)?;
    if conversation.archived {
        return Err("보관된 대화에서 메시지를 보내려면 먼저 보관을 해제하세요.".into());
    }
    if !conversation.is_v1() {
        return Err("이 대화의 실행 구조에서는 메시지를 전송할 수 없습니다.".into());
    }
    ensure_runtime_files(profile, conversation)
}

pub(super) fn openable(profile: &Path, id: &str) -> Result<(), String> {
    let workspace = workspace_for_id(profile, id)?;
    let conversation = find_conversation(&workspace, id)?;
    if conversation.archived {
        return Err("보관된 대화는 보관을 해제한 뒤 열 수 있습니다.".into());
    }
    if conversation.is_v1() {
        ensure_runtime_files(profile, conversation)?;
    }
    Ok(())
}

fn ensure_runtime_files(profile: &Path, conversation: &Conversation) -> Result<(), String> {
    let folders = runtime_folders(conversation)?;
    load_record(profile, &folders, &conversation.id)?;
    open_profile_file(profile, &folders, transcript::FILE_NAME)?.ok_or(MISSING_TRANSCRIPT)?;
    Ok(())
}

fn session_fields(conversation: &Conversation) -> Value {
    json!({
        "id": conversation.id,
        "title": conversation.title,
        "archived": conversation.archived,
        "project_id": conversation.project_id,
        "created_at": conversation.created_at,
        "updated_at": conversation.updated_at,
        "provider": conversation.provider,
        "model": conversation.model,
        "runtime": conversation.runtime,
    })
}

fn inspected_session(conversation: &Conversation, state: &ReadState) -> Value {
    let mut fields = session_fields(conversation);
    fields["saved_status"] = json!(state.saved_status.map(SessionStatus::as_str));
    fields["queued_messages"] = json!(state.queued_messages);
    fields
}

fn legacy_message(message: &StoredMessage) -> Value {
    json!({ "role": message.role, "text": message.text, "status": message.status })
}

fn runtime_message(role: &str, text: String, timestamp: i64) -> Value {
    json!({ "role": role, "text": text, "timestamp": timestamp })
}

fn completed_runtime_answer(answer: &AssistantRow) -> Option<Value> {
    if answer.stop_reason != StopReason::Stop
        || answer.error_message.is_some()
        || answer
            .content
            .iter()
            .any(|part| matches!(part, AssistantContent::ToolCall { .. }))
    {
        return None;
    }
    let text = visible_answer_text(&answer.content);
    (!text.is_empty()).then(|| runtime_message("assistant", text, answer.timestamp))
}

fn completed_legacy_answer(message: &StoredMessage) -> Option<Value> {
    (message.role == "assistant" && message.status == "complete" && !message.text.trim().is_empty())
        .then(|| legacy_message(message))
}

fn validate_id(id: &str) -> Result<(), String> {
    let valid = Uuid::parse_str(id).is_ok_and(|uuid| {
        uuid.get_version() == Some(Version::Random) && uuid.hyphenated().to_string() == id
    });
    if !valid {
        return Err("대화 ID가 올바르지 않습니다. sessions list에서 ID를 확인하세요.".into());
    }
    Ok(())
}

fn workspace_for_id(profile: &Path, id: &str) -> Result<Workspace, String> {
    validate_id(id)?;
    load_workspace(profile)
}

fn find_conversation<'a>(workspace: &'a Workspace, id: &str) -> Result<&'a Conversation, String> {
    workspace
        .conversations
        .iter()
        .find(|conversation| conversation.id == id && conversation.is_ordinary())
        .ok_or_else(|| UNKNOWN.into())
}

fn load_workspace(profile: &Path) -> Result<Workspace, String> {
    let mut workspace = workspace_snapshot(profile)?.unwrap_or_default();
    workspace.cancel_interrupted();
    Ok(workspace)
}

fn workspace_snapshot(profile: &Path) -> Result<Option<Workspace>, String> {
    ai_workspace::load_disk_snapshot(|folders, name| {
        let directories: Vec<_> = ACCOUNT_FOLDERS
            .into_iter()
            .chain(folders.iter().copied())
            .collect();
        open_profile_file(profile, &directories, name)
    })
}

fn runtime_folders(conversation: &Conversation) -> Result<[&str; 4], String> {
    let folder = conversation
        .session_dir
        .as_deref()
        .filter(|folder| session::id_of_folder(folder) == Some(conversation.id.as_str()))
        .ok_or(MISSING_FOLDER)?;
    Ok(session_folders(folder))
}

fn session_folders(folder: &str) -> [&str; 4] {
    [
        ACCOUNT_FOLDERS[0],
        ACCOUNT_FOLDERS[1],
        session::SESSIONS_DIR,
        folder,
    ]
}

fn load_record(profile: &Path, folders: &[&str], id: &str) -> Result<SessionRecord, String> {
    let (file, path) =
        open_profile_file(profile, folders, session::SESSION_FILE)?.ok_or(MISSING_RECORD)?;
    read_record(file, &path, id)
}

fn read_record(file: File, path: &Path, id: &str) -> Result<SessionRecord, String> {
    let invalid = || format!("대화의 세션 정보가 손상되었습니다 ({}).", path.display());
    let stored: Value = serde_json::from_slice(&read_snapshot(file, path, MAX_RECORD_BYTES)?)
        .map_err(|_| invalid())?;
    let Some(version) = stored["version"].as_u64() else {
        return Err(invalid());
    };
    if version != u64::from(session::VERSION) {
        return Err(format!(
            "지원하지 않는 대화 세션 정보 버전입니다 ({version})."
        ));
    }
    let side_chat = !stored["side_chat_parent_id"].is_null();
    let record: SessionRecord = serde_json::from_value(stored).map_err(|_| invalid())?;
    if record.id != id {
        return Err(invalid());
    }
    if side_chat || record.parent_id.is_some() || record.routine_id.is_some() {
        return Err(UNKNOWN.into());
    }
    Ok(record)
}

#[derive(Default)]
struct ReadState {
    saved_status: Option<SessionStatus>,
    queued_messages: Option<usize>,
    skipped_rows: usize,
    incomplete_tail: bool,
}

fn read_runtime(
    profile: &Path,
    conversation: &Conversation,
    visit: impl FnMut(Row),
) -> Result<ReadState, String> {
    let folders = runtime_folders(conversation)?;
    let record = load_record(profile, &folders, &conversation.id)?;
    let (file, path) =
        open_profile_file(profile, &folders, transcript::FILE_NAME)?.ok_or(MISSING_TRANSCRIPT)?;
    let len = snapshot_len(&file, &path, MAX_TRANSCRIPT_BYTES)?;
    let state = read_transcript_rows(&file, &path, len, visit)?;
    Ok(ReadState {
        saved_status: Some(record.status),
        queued_messages: Some(user_queue(&record).count()),
        ..state
    })
}

fn read_transcript_rows(
    file: &File,
    path: &Path,
    len: u64,
    mut visit: impl FnMut(Row),
) -> Result<ReadState, String> {
    let mut state = ReadState::default();
    let mut reader = BufReader::new(file.take(len));
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader
            .read_until(b'\n', &mut line)
            .map_err(|error| read_error(path, error))?
            == 0
        {
            break;
        }
        // A complete row or an incomplete write has the same meaning here as
        // in the runtime. The callback only keeps what the command returns.
        let scanned = transcript::scan(&line);
        state.skipped_rows += scanned.skipped;
        state.incomplete_tail |= scanned.dropped_tail;
        if let Some(stored) = scanned.rows.into_iter().next() {
            visit(stored.row);
        }
    }
    if reader.into_inner().limit() != 0 {
        return Err(changed_while_reading(path));
    }
    Ok(state)
}

#[derive(Default)]
struct MessagePage {
    messages: Vec<Value>,
    total: usize,
    steers: HashSet<String>,
}

impl MessagePage {
    fn push_runtime(&mut self, row: Row, limit: usize, offset: usize) {
        let (role, text, timestamp) = match row {
            Row::User(row) => {
                // A steering message is also stored as a user row for the model.
                let replay = row.metadata.is_some_and(|meta| {
                    meta.steer
                        && meta
                            .steering_message_id
                            .is_some_and(|id| self.steers.contains(&id))
                });
                if replay {
                    return;
                }
                ("user", transcript::joined_text(&row.content), row.timestamp)
            }
            Row::Steering(row) => {
                if !self.steers.insert(row.steering_id) {
                    return;
                }
                ("user", row.content, row.timestamp)
            }
            Row::Assistant(row) => {
                let text = visible_answer_text(&row.content);
                if text.is_empty() {
                    return;
                }
                ("assistant", text, row.timestamp)
            }
            _ => return,
        };
        if self.total >= offset && self.messages.len() < limit {
            self.messages.push(runtime_message(role, text, timestamp));
        }
        self.total += 1;
    }
}

fn read_error(path: &Path, error: io::Error) -> String {
    super::profile_file::read_error("대화 기록", path, error)
}

fn open_profile_file(
    profile: &Path,
    folders: &[&str],
    name: &str,
) -> Result<Option<(File, PathBuf)>, String> {
    super::profile_file::open(profile, folders, name, "대화 기록")
}

fn snapshot_len(file: &File, path: &Path, max_bytes: u64) -> Result<u64, String> {
    let len = file
        .metadata()
        .map_err(|error| read_error(path, error))?
        .len();
    if len > max_bytes {
        return Err(format!(
            "대화 기록 파일의 {} MiB 상한을 넘었습니다 ({}).",
            max_bytes / (1024 * 1024),
            path.display()
        ));
    }
    Ok(len)
}

fn changed_while_reading(path: &Path) -> String {
    format!(
        "읽는 동안 대화 기록 파일이 바뀌었습니다 ({}).",
        path.display()
    )
}

fn read_snapshot(file: File, path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let len = snapshot_len(&file, path, max_bytes)?;
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(len)
        .read_to_end(&mut bytes)
        .map_err(|error| read_error(path, error))?;
    if bytes.len() as u64 != len {
        return Err(changed_while_reading(path));
    }
    Ok(bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileVersion {
    identity: (u64, u64),
    len: u64,
    modified: SystemTime,
}

fn file_version(file: &File, path: &Path) -> Result<FileVersion, String> {
    let metadata = file.metadata().map_err(|error| read_error(path, error))?;
    Ok(FileVersion {
        identity: file_identity(file).map_err(|error| read_error(path, error))?,
        len: metadata.len(),
        modified: metadata
            .modified()
            .map_err(|error| read_error(path, error))?,
    })
}

#[cfg(windows)]
fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The file keeps the handle alive and the structure is writable for the call.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(io::Error::other)?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((u64::from(info.dwVolumeSerialNumber), index))
}

#[cfg(unix)]
fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsString,
        fs::{self, OpenOptions},
    };

    const ACTIVE: &str = "00000000-0000-4000-8000-000000000001";
    const ARCHIVED: &str = "00000000-0000-4000-8000-000000000002";
    const HIDDEN: &str = "00000000-0000-4000-8000-000000000003";
    const EXTRA: &str = "00000000-0000-4000-8000-000000000004";

    struct Profile(PathBuf);

    impl Profile {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("naru-sessions-cli-{}", Uuid::new_v4()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }

        fn account(&self) -> PathBuf {
            self.0.join(DATA_DIR_NAME).join("ai")
        }

        fn run_cli(&self, as_json: bool, words: &[&str]) -> String {
            let mut args = vec!["--profile", self.0.to_str().unwrap()];
            if as_json {
                args.push("--json");
            }
            args.extend_from_slice(words);
            let mut output = Vec::new();
            let mut errors = Vec::new();
            let code = super::super::command_exit(
                args.into_iter().map(OsString::from),
                &mut output,
                &mut errors,
            );
            assert_eq!(code, 0, "{}", String::from_utf8_lossy(&errors));
            assert!(errors.is_empty());
            String::from_utf8(output).unwrap()
        }

        fn catalog(&self, version: u32, conversations: Vec<Value>) -> PathBuf {
            let account = self.account();
            fs::create_dir_all(&account).unwrap();
            let path = account.join(WORKSPACE_FILE);
            let value = json!({
                "version": version, "projects": [], "conversations": conversations, "active_id": null
            });
            fs::write(&path, value.to_string()).unwrap();
            path
        }

        fn runtime(&self, folder: &str, id: &str) -> PathBuf {
            let dir = self.account().join(session::SESSIONS_DIR).join(folder);
            fs::create_dir_all(&dir).unwrap();
            let value = json!({
                "version": session::VERSION, "id": id, "status": "idle", "permission_mode": "guard",
                "cwd": "", "parent_id": null, "routine_id": null, "final_confirm": false,
                "model": { "provider": "openai-codex", "id": "example" },
                "created_at_ms": 10, "updated_at_ms": 11,
                "system_prompt": "private prompt"
            });
            fs::write(dir.join(session::SESSION_FILE), value.to_string()).unwrap();
            dir
        }
    }

    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn conversation(id: &str, title: &str, updated: u64, archived: bool) -> Value {
        json!({
            "id": id, "title": title, "project_id": null,
            "provider": "openai-codex", "model": "example", "messages": [],
            "archived": archived, "created_at": 10, "updated_at": updated,
        })
    }

    fn runtime_conversation(id: &str, folder: &str) -> Value {
        let mut value = conversation(id, "새 실행 구조", 11, false);
        value["runtime"] = json!("v1");
        value["session_dir"] = json!(folder);
        value
    }

    fn wait_runtime_profile() -> (Profile, PathBuf) {
        let profile = Profile::new();
        let folder = session::folder_name("2026-11-21", ACTIVE);
        profile.catalog(2, vec![runtime_conversation(ACTIVE, &folder)]);
        let dir = profile.runtime(&folder, ACTIVE);
        (profile, dir)
    }

    fn save_wait_status(dir: &Path, status: SessionStatus) {
        let mut record = session::load(dir).unwrap();
        record.status = status;
        session::save(dir, &record).unwrap();
    }

    fn wait_lifecycle(turn: &str, timestamp: i64, event: &str, status: Option<&str>) -> Value {
        json!({
            "role": "turn-lifecycle", "event": event, "timestamp": timestamp,
            "turnId": turn, "runId": turn, "status": status,
        })
    }

    fn wait_user(timestamp: i64) -> Value {
        json!({ "role": "user", "timestamp": timestamp, "content": [{ "type": "text", "text": "질문" }] })
    }

    fn wait_assistant(timestamp: i64, text: &str, stop_reason: &str) -> Value {
        json!({
            "role": "assistant", "timestamp": timestamp, "stopReason": stop_reason,
            "provider": "openai-codex", "model": "example", "content": [{ "type": "text", "text": text }],
        })
    }

    fn write_wait_rows(dir: &Path, rows: &[Value]) {
        let lines = rows.iter().map(Value::to_string).collect::<Vec<_>>();
        fs::write(dir.join(transcript::FILE_NAME), lines.join("\n") + "\n").unwrap();
    }

    #[test]
    fn wait_observes_running_to_idle_and_returns_the_visible_answer() {
        let (profile, dir) = wait_runtime_profile();
        save_wait_status(&dir, SessionStatus::Running);
        assert_eq!(
            wait(&profile.0, ACTIVE, Duration::ZERO).unwrap(),
            wait_result(ACTIVE, Some("running"), false, true, None)
        );

        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            write_wait_rows(
                &dir,
                &[
                    wait_lifecycle("turn", 1, "start", None),
                    wait_user(2),
                    wait_assistant(3, "<system-message>비공개</system-message>완료", "stop"),
                    wait_lifecycle("turn", 4, "end", Some("idle")),
                ],
            );
            save_wait_status(&dir, SessionStatus::Idle);
        });
        let completed = wait(&profile.0, ACTIVE, Duration::from_secs(3));
        writer.join().unwrap();
        assert_eq!(
            completed.unwrap(),
            json!({
                "ok": true, "id": ACTIVE, "saved_status": "idle", "timed_out": false,
                "latest_answer": { "role": "assistant", "text": "완료", "timestamp": 3 },
            })
        );
    }

    #[test]
    fn wait_never_returns_an_old_answer_on_timeout_or_non_idle_completion() {
        let (profile, dir) = wait_runtime_profile();
        write_wait_rows(&dir, &[wait_user(1), wait_assistant(2, "이전 답", "stop")]);
        for status in [SessionStatus::Running, SessionStatus::Suspended] {
            save_wait_status(&dir, status);
            assert_eq!(
                wait(&profile.0, ACTIVE, Duration::from_millis(10)).unwrap(),
                wait_result(ACTIVE, Some(status.as_str()), false, true, None)
            );
        }
        for status in [
            SessionStatus::Interrupted,
            SessionStatus::Errored,
            SessionStatus::Aborted,
        ] {
            save_wait_status(&dir, status);
            assert_eq!(
                wait(&profile.0, ACTIVE, Duration::ZERO).unwrap(),
                wait_result(ACTIVE, Some(status.as_str()), false, false, None)
            );
        }
    }

    #[test]
    fn wait_excludes_old_answers_after_a_new_question_or_turn_without_an_answer() {
        let (profile, dir) = wait_runtime_profile();
        let start = wait_lifecycle("first", 1, "start", None);
        let user = wait_user(2);
        let answer = wait_assistant(3, "이전 답", "stop");
        let end = wait_lifecycle("first", 4, "end", Some("idle"));
        let cases = [
            vec![
                start.clone(),
                user.clone(),
                answer.clone(),
                end.clone(),
                wait_lifecycle("second", 5, "start", None),
                wait_lifecycle("second", 6, "end", Some("idle")),
            ],
            vec![
                start,
                user,
                answer,
                wait_user(4),
                wait_assistant(5, "도구 실행", "toolUse"),
                wait_lifecycle("first", 6, "end", Some("idle")),
            ],
        ];
        for rows in cases {
            write_wait_rows(&dir, &rows);
            assert_eq!(
                wait(&profile.0, ACTIVE, Duration::ZERO).unwrap(),
                wait_result(ACTIVE, Some("idle"), true, false, None)
            );
        }
    }

    #[test]
    fn wait_rechecks_an_open_turn_before_returning_an_idle_answer() {
        let (profile, dir) = wait_runtime_profile();
        write_wait_rows(
            &dir,
            &[
                wait_lifecycle("first", 1, "start", None),
                wait_user(2),
                wait_assistant(3, "이전 답", "stop"),
                wait_lifecycle("first", 4, "end", Some("idle")),
                wait_lifecycle("next", 5, "start", None),
            ],
        );
        assert_eq!(
            wait(&profile.0, ACTIVE, Duration::ZERO).unwrap(),
            wait_result(ACTIVE, Some("idle"), false, true, None)
        );
        let writer = thread::spawn(move || {
            use std::io::Write;

            thread::sleep(Duration::from_millis(30));
            save_wait_status(&dir, SessionStatus::Running);
            let mut log = OpenOptions::new()
                .append(true)
                .open(dir.join(transcript::FILE_NAME))
                .unwrap();
            for row in [
                wait_user(6),
                wait_assistant(7, "새 답", "stop"),
                wait_lifecycle("next", 8, "end", Some("idle")),
            ] {
                writeln!(log, "{row}").unwrap();
            }
            save_wait_status(&dir, SessionStatus::Idle);
        });
        let completed = wait(&profile.0, ACTIVE, Duration::from_secs(3));
        writer.join().unwrap();
        assert_eq!(
            completed.unwrap(),
            wait_result(
                ACTIVE,
                Some("idle"),
                true,
                false,
                Some(json!({ "role": "assistant", "text": "새 답", "timestamp": 7 }))
            )
        );
    }

    #[test]
    fn wait_uses_user_boundaries_in_transcripts_without_lifecycle_rows() {
        let (profile, dir) = wait_runtime_profile();
        let mut rows = vec![
            wait_user(1),
            wait_assistant(2, "이전 답", "stop"),
            wait_user(3),
        ];
        write_wait_rows(&dir, &rows);
        assert!(wait(&profile.0, ACTIVE, Duration::ZERO).unwrap()["latest_answer"].is_null());

        rows.push(wait_assistant(4, "마지막 답", "stop"));
        write_wait_rows(&dir, &rows);
        assert_eq!(
            wait(&profile.0, ACTIVE, Duration::ZERO).unwrap()["latest_answer"],
            json!({ "role": "assistant", "text": "마지막 답", "timestamp": 4 })
        );
    }

    #[test]
    fn wait_legacy_reads_saved_assistant_status_and_skips_old_answers() {
        let profile = Profile::new();
        let mut legacy = conversation(ACTIVE, "이전 실행 구조", 50, false);
        legacy["messages"] = json!([
            { "role": "assistant", "text": "이전 답", "status": "complete" },
            { "role": "user", "text": "새 질문", "status": "complete" },
            { "role": "assistant", "text": "조금 쓴 답", "status": "streaming" }
        ]);
        profile.catalog(1, vec![legacy.clone()]);
        assert_eq!(
            wait(&profile.0, ACTIVE, Duration::ZERO).unwrap(),
            wait_result(ACTIVE, Some("streaming"), false, true, None)
        );

        legacy["messages"][2]["status"] = json!("cancelled");
        profile.catalog(1, vec![legacy.clone()]);
        assert_eq!(
            wait(&profile.0, ACTIVE, Duration::ZERO).unwrap(),
            wait_result(ACTIVE, Some("cancelled"), false, false, None)
        );

        legacy["messages"][2]["status"] = json!("complete");
        profile.catalog(1, vec![legacy]);
        assert_eq!(
            wait(&profile.0, ACTIVE, Duration::ZERO).unwrap(),
            wait_result(
                ACTIVE,
                Some("complete"),
                true,
                false,
                Some(json!({ "role": "assistant", "text": "조금 쓴 답", "status": "complete" }))
            )
        );
    }

    #[test]
    fn wait_stops_if_the_conversation_is_removed_from_the_catalog() {
        let (profile, dir) = wait_runtime_profile();
        save_wait_status(&dir, SessionStatus::Running);
        let catalog_profile = profile.0.join(DATA_DIR_NAME);
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            ai_workspace::save(&catalog_profile, &Workspace::default()).unwrap();
        });
        let result = wait(&profile.0, ACTIVE, Duration::from_secs(3));
        writer.join().unwrap();
        assert_eq!(result, Err(UNKNOWN.into()));
    }

    #[test]
    fn send_preflight_requires_existing_ordinary_unarchived_runtime_state() {
        let profile = Profile::new();
        let folder = session::folder_name("2026-11-21", ACTIVE);
        let archived_folder = session::folder_name("2026-11-21", ARCHIVED);
        let mut archived = runtime_conversation(ARCHIVED, &archived_folder);
        archived["archived"] = json!(true);
        let hidden_folder = session::folder_name("2026-11-21", HIDDEN);
        let mut hidden = runtime_conversation(HIDDEN, &hidden_folder);
        hidden["side_chat_parent_id"] = json!(ACTIVE);
        profile.catalog(
            2,
            vec![
                runtime_conversation(ACTIVE, &folder),
                archived,
                hidden,
                conversation(EXTRA, "기존 대화", 20, false),
            ],
        );

        assert_eq!(ensure_sendable(&profile.0, HIDDEN), Err(UNKNOWN.into()));
        assert!(ensure_sendable(&profile.0, ARCHIVED)
            .unwrap_err()
            .contains("보관"));
        assert!(ensure_sendable(&profile.0, EXTRA)
            .unwrap_err()
            .contains("실행 구조"));
        assert_eq!(
            ensure_sendable(&profile.0, ACTIVE),
            Err(MISSING_RECORD.into())
        );
        let dir = profile.runtime(&folder, ACTIVE);
        assert_eq!(
            ensure_sendable(&profile.0, ACTIVE),
            Err(MISSING_TRANSCRIPT.into())
        );
        fs::write(dir.join(transcript::FILE_NAME), b"").unwrap();
        assert!(ensure_sendable(&profile.0, ACTIVE).is_ok());
        fs::write(dir.join(session::SESSION_FILE), "{").unwrap();
        assert!(ensure_sendable(&profile.0, ACTIVE)
            .unwrap_err()
            .contains("손상"));
    }

    #[test]
    fn exec_visibility_precedes_total_and_paging_after_reopen() {
        let profile = Profile::new();
        let mut records = Vec::new();
        for (source, visible, id, time) in [
            ("cli", false, ACTIVE, 50),
            ("mcp", true, EXTRA, 40),
            ("mcp", false, HIDDEN, 30),
            ("cli", true, ARCHIVED, 20),
        ] {
            let mut chat = conversation(id, source, time, false);
            chat["exec_session"] = json!({ "source": source, "visible": visible });
            records.push(chat);
        }
        profile.catalog(2, records);
        let saved = load_workspace(&profile.0).unwrap();
        ai_workspace::save(&profile.0.join(DATA_DIR_NAME), &saved).unwrap();
        for (offset, id) in [EXTRA, ARCHIVED].iter().enumerate() {
            let page = list(&profile.0, None, false, 1, offset).unwrap();
            assert_eq!(page["total"], 2);
            assert_eq!(page["sessions"][0]["id"], *id);
        }
        assert_eq!(
            list(&profile.0, None, false, 1, 2).unwrap()["sessions"],
            json!([])
        );
        for id in [ACTIVE, HIDDEN] {
            assert_eq!(inspect(&profile.0, id, 1, 0).unwrap()["session"]["id"], id);
        }
    }

    #[test]
    fn lists_and_reads_legacy_workspace_without_migrating_it() {
        let profile = Profile::new();
        let mut active = conversation(ACTIVE, "한글 대화", 50, false);
        active["messages"] = json!([
            { "role": "user", "text": "첫 질문", "status": "complete" },
            { "role": "assistant", "text": "이어지는 답", "status": "streaming" },
        ]);
        let catalog = profile.catalog(
            1,
            vec![
                conversation(ARCHIVED, "보관함", 60, true),
                conversation(EXTRA, "오래된 대화", 30, false),
                active,
            ],
        );
        let before = fs::read(&catalog).unwrap();

        let recent = list(&profile.0, None, false, 1, 0).unwrap();
        assert_eq!(recent["total"], 2);
        assert_eq!(recent["sessions"][0]["title"], "한글 대화");
        assert_eq!(recent["sessions"][0]["updated_at"], 50);
        let earlier = list(&profile.0, None, false, 1, 1).unwrap();
        assert_eq!(earlier["offset"], 1);
        assert_eq!(earlier["sessions"][0]["id"], EXTRA);
        assert_eq!(
            list(&profile.0, None, true, 20, 0).unwrap()["sessions"][0]["id"],
            ARCHIVED
        );

        assert!(openable(&profile.0, ACTIVE).is_ok());
        assert!(openable(&profile.0, ARCHIVED).unwrap_err().contains("보관"));
        assert!(
            inspect(&profile.0, ARCHIVED, 20, 0).unwrap()["session"]["archived"]
                .as_bool()
                .unwrap()
        );
        let page = inspect(&profile.0, ACTIVE, 1, 1).unwrap();
        assert_eq!(page["total"], 2);
        assert_eq!(
            page["messages"],
            json!([
                { "role": "assistant", "text": "이어지는 답", "status": "cancelled" }
            ])
        );
        assert_eq!(
            inspect(&profile.0, ACTIVE, 1, usize::MAX).unwrap()["messages"],
            json!([])
        );
        assert_eq!(
            queue(&profile.0, ACTIVE).unwrap(),
            json!({ "ok": true, "id": ACTIVE, "queued_messages": [], "total": 0 })
        );

        assert_eq!(fs::read(catalog).unwrap(), before);
        assert_eq!(fs::read_dir(profile.account()).unwrap().count(), 1);
    }

    #[test]
    fn project_list_includes_empty_projects_and_preserves_the_workspace() {
        const EMPTY: &str = "00000000-0000-4000-8000-000000000011";
        const POPULATED: &str = "00000000-0000-4000-8000-000000000010";

        let profile = Profile::new();
        let command = ["projects", "list"];
        assert_eq!(
            profile.run_cli(false, &command),
            "저장된 프로젝트가 없습니다.\n"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&profile.run_cli(true, &command)).unwrap(),
            json!({ "ok": true, "projects": [] })
        );
        assert!(!profile.account().exists());

        let mut row = conversation(ACTIVE, "대화 제목", 20, false);
        row["project_id"] = json!(POPULATED);
        row["messages"] = json!([
            { "role": "user", "text": "저장된 메시지", "status": "complete" }
        ]);
        fs::create_dir_all(profile.account()).unwrap();
        let catalog = profile.account().join(WORKSPACE_FILE);
        let source = json!({
            "version": 1, "active_id": null,
            "projects": [
                { "id": EMPTY, "name": "한글 프로젝트", "instructions": "비공개 프로젝트 지침" },
                { "id": POPULATED, "name": "Progetto 📚", "instructions": "다른 프로젝트 지침" }
            ],
            "conversations": [row]
        })
        .to_string();
        fs::write(&catalog, &source).unwrap();

        assert_eq!(
            profile.run_cli(false, &command),
            format!("{EMPTY}\t한글 프로젝트\n{POPULATED}\tProgetto 📚\n")
        );
        assert_eq!(
            serde_json::from_str::<Value>(&profile.run_cli(true, &command)).unwrap(),
            json!({
                "ok": true,
                "projects": [
                    { "id": EMPTY, "name": "한글 프로젝트" },
                    { "id": POPULATED, "name": "Progetto 📚" }
                ]
            })
        );
        assert_eq!(fs::read_to_string(catalog).unwrap(), source);
        assert_eq!(fs::read_dir(profile.account()).unwrap().count(), 1);
    }

    #[test]
    fn project_session_list_filters_before_pagination_in_text_and_json() {
        const PROJECT: &str = "00000000-0000-4000-8000-000000000010";
        const OTHER_PROJECT: &str = "00000000-0000-4000-8000-000000000011";
        const UNKNOWN_PROJECT: &str = "00000000-0000-4000-8000-000000000012";
        const OTHER_ACTIVE: &str = "00000000-0000-4000-8000-000000000005";
        const UNASSIGNED: &str = "00000000-0000-4000-8000-000000000006";
        const OTHER_ARCHIVED: &str = "00000000-0000-4000-8000-000000000007";

        let profile = Profile::new();
        let in_project = |id, title, timestamp, archived, project| {
            let mut row = conversation(id, title, timestamp, archived);
            row["project_id"] = json!(project);
            row
        };
        let mut hidden = in_project(HIDDEN, "곁대화", 70, false, PROJECT);
        hidden["side_chat_parent_id"] = json!(ACTIVE);
        fs::create_dir_all(profile.account()).unwrap();
        fs::write(
            profile.account().join(WORKSPACE_FILE),
            json!({
                "version": 2, "active_id": null,
                "projects": [
                    {"id": PROJECT, "name": "프로젝트", "instructions": ""},
                    {"id": OTHER_PROJECT, "name": "다른 프로젝트", "instructions": ""}
                ],
                "conversations": [
                    in_project(EXTRA, "오래된 대화", 30, false, PROJECT),
                    in_project(OTHER_ACTIVE, "다른 프로젝트 대화", 65, false, OTHER_PROJECT),
                    hidden,
                    in_project(ACTIVE, "최근 대화", 50, false, PROJECT),
                    conversation(UNASSIGNED, "프로젝트 없는 대화", 40, false),
                    in_project(ARCHIVED, "보관 대화", 60, true, PROJECT),
                    in_project(OTHER_ARCHIVED, "다른 보관 대화", 80, true, OTHER_PROJECT)
                ]
            })
            .to_string(),
        )
        .unwrap();

        let run_list = |as_json, project_id: &str, options: &[&str]| {
            let mut args = vec!["sessions", "list", "--project", project_id];
            args.extend_from_slice(options);
            profile.run_cli(as_json, &args)
        };

        let options = ["--limit", "1", "--offset", "1"];
        let page: Value = serde_json::from_str(&run_list(true, PROJECT, &options)).unwrap();
        assert_eq!(page["project_id"], PROJECT);
        assert_eq!(page["offset"], 1);
        assert_eq!(page["total"], 2);
        assert_eq!(page["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(page["sessions"][0]["id"], EXTRA);
        assert_eq!(page["sessions"][0]["project_id"], PROJECT);
        assert_eq!(
            run_list(false, PROJECT, &options),
            format!("{EXTRA}\t오래된 대화\n프로젝트 {PROJECT} · 전체 2개 · 시작 위치 1\n")
        );

        let archived: Value =
            serde_json::from_str(&run_list(true, PROJECT, &["--archived", "--limit", "1"]))
                .unwrap();
        assert_eq!(archived["total"], 1);
        assert_eq!(archived["sessions"][0]["id"], ARCHIVED);
        assert_eq!(
            run_list(false, PROJECT, &["--offset", "2"]),
            format!("프로젝트 {PROJECT} · 전체 2개 · 시작 위치 2\n")
        );
        let empty: Value = serde_json::from_str(&run_list(true, UNKNOWN_PROJECT, &[])).unwrap();
        assert_eq!(
            empty,
            json!({"ok": true, "project_id": UNKNOWN_PROJECT, "total": 0, "offset": 0, "sessions": []})
        );
    }

    #[test]
    fn projects_runtime_rows_as_visible_text_in_stored_order() {
        let profile = Profile::new();
        let folder = session::folder_name("2026-11-21", ACTIVE);
        let mut hidden = conversation(HIDDEN, "곁대화", 80, false);
        hidden["side_chat_parent_id"] = json!(ACTIVE);
        let catalog = profile.catalog(2, vec![runtime_conversation(ACTIVE, &folder), hidden]);
        let dir = profile.runtime(&folder, ACTIVE);
        let transcript = dir.join(transcript::FILE_NAME);
        let rows = [
            json!({ "role": "system", "timestamp": 1, "content": "private system" }),
            json!({ "role": "user", "timestamp": 2, "content": [
                { "type": "text", "text": "나" },
                { "type": "text", "text": "첫 질문" },
                { "type": "image", "path": "attachments/private.png", "mimeType": "image/png" }
            ] }),
            json!({ "role": "assistant", "timestamp": 3, "stopReason": "toolUse",
                "provider": "openai-codex", "model": "example", "content": [
                    { "type": "thinking", "thinking": "private thought" },
                    { "type": "toolCall", "id": "tool-1", "name": "read_file", "arguments": { "private": true } }
                ] }),
            json!({ "role": "toolResult", "timestamp": 4, "toolCallId": "tool-1", "toolName": "read_file",
                "content": [{ "type": "text", "text": "private result" }] }),
            json!({ "role": "system-message", "timestamp": 5, "kind": "attachment", "content": "private note" }),
            json!({ "role": "steering", "timestamp": 6, "steeringId": "steer-1", "content": "덧붙인 요청" }),
            json!({ "role": "user", "timestamp": 7, "metadata": { "steer": true, "steeringMessageId": "steer-1" },
                "content": [{ "type": "text", "text": "덧붙인 요청" }] }),
            json!({ "role": "assistant", "timestamp": 8, "stopReason": "stop",
                "provider": "openai-codex", "model": "example", "providerData": { "private": true }, "content": [
                    { "type": "text", "text": "<has_function_call>답변" },
                    { "type": "text", "text": "<system-message>private protocol</system-message>끝" }
                ] }),
            json!({ "role": "compaction", "timestamp": 9, "content": "private summary" }),
        ];
        let mut bytes = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        bytes.push_str("\n{\"role\":");
        fs::write(&transcript, &bytes).unwrap();
        let record = dir.join(session::SESSION_FILE);
        let record_before = fs::read(&record).unwrap();
        let catalog_before = fs::read(&catalog).unwrap();

        let listed = list(&profile.0, None, false, 20, 0).unwrap();
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["sessions"][0]["id"], ACTIVE);
        assert_eq!(inspect(&profile.0, HIDDEN, 20, 0), Err(UNKNOWN.into()));
        assert_eq!(openable(&profile.0, HIDDEN), Err(UNKNOWN.into()));
        assert!(openable(&profile.0, ACTIVE).is_ok());

        let page = inspect(&profile.0, ACTIVE, 20, 0).unwrap();
        assert_eq!(page["total"], 3);
        assert_eq!(page["skipped_rows"], 1);
        assert_eq!(page["incomplete_tail"], true);
        assert_eq!(
            page["messages"],
            json!([
                { "role": "user", "text": "나\n첫 질문", "timestamp": 2 },
                { "role": "user", "text": "덧붙인 요청", "timestamp": 6 },
                { "role": "assistant", "text": "답변\n\n끝", "timestamp": 8 },
            ])
        );
        let paged = inspect(&profile.0, ACTIVE, 1, 1).unwrap();
        assert_eq!(paged["messages"], json!([page["messages"][1]]));

        assert_eq!(fs::read_to_string(transcript).unwrap(), bytes);
        assert_eq!(fs::read(record).unwrap(), record_before);
        assert_eq!(fs::read(catalog).unwrap(), catalog_before);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
        assert_eq!(fs::read_dir(profile.account()).unwrap().count(), 2);
    }

    #[test]
    fn latest_legacy_uses_the_last_nonblank_completed_answer() {
        let profile = Profile::new();
        let mut active = conversation(ACTIVE, "마지막 답", 50, false);
        active["messages"] = json!([
            { "role": "assistant", "text": "이전 답", "status": "complete" },
            { "role": "assistant", "text": "마지막 완료 답", "status": "complete" },
            { "role": "assistant", "text": "  ", "status": "complete" },
            { "role": "assistant", "text": "중간에 잘린 답", "status": "streaming" },
            { "role": "assistant", "text": "오류가 난 답", "status": "error" },
            { "role": "user", "text": "다음 질문", "status": "complete" }
        ]);
        profile.catalog(1, vec![active, conversation(EXTRA, "빈 대화", 30, false)]);

        let result = latest(&profile.0, ACTIVE).unwrap();
        assert_eq!(
            result["latest_answer"],
            json!({ "role": "assistant", "text": "마지막 완료 답", "status": "complete" })
        );
        assert_eq!(result["session"]["saved_status"], Value::Null);
        assert_eq!(result["session"]["queued_messages"], Value::Null);
        assert_eq!(
            result["session"],
            inspect(&profile.0, ACTIVE, 20, 0).unwrap()["session"]
        );
        assert_eq!(
            latest(&profile.0, EXTRA).unwrap()["latest_answer"],
            Value::Null
        );
    }

    #[test]
    fn latest_runtime_skips_incomplete_tool_and_user_rows() {
        let profile = Profile::new();
        let folder = session::folder_name("2026-11-21", ACTIVE);
        profile.catalog(2, vec![runtime_conversation(ACTIVE, &folder)]);
        let dir = profile.runtime(&folder, ACTIVE);
        let record_path = dir.join(session::SESSION_FILE);
        let mut record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
        record["status"] = json!("running");
        record["queued_messages"] = json!([
            { "timestamp": 10, "content": [{ "type": "text", "text": "대기 중인 메시지" }] },
            { "timestamp": 11, "content": [{ "type": "text", "text": "다음 대기 메시지" }] },
            { "timestamp": 12, "content": [{ "type": "text", "text": "루틴 알림" }],
              "routine_notification": { "routine_id": "routine", "name": "알림", "run_conversation_id": EXTRA } }
        ]);
        fs::write(record_path, record.to_string()).unwrap();

        let assistant = |timestamp, reason, content: Value| {
            json!({
                "role": "assistant", "timestamp": timestamp, "stopReason": reason,
                "provider": "openai-codex", "model": "example", "content": content,
            })
        };
        let rows = [
            assistant(1, "stop", json!([{ "type": "text", "text": "이전 답" }])),
            assistant(
                2,
                "stop",
                json!([{ "type": "text", "text":
                "<has_function_call><system-message>비공개</system-message>완료 답" }]),
            ),
            assistant(
                3,
                "aborted",
                json!([{ "type": "text", "text": "중단된 답" }]),
            ),
            assistant(4, "length", json!([{ "type": "text", "text": "잘린 답" }])),
            assistant(
                5,
                "toolUse",
                json!([{ "type": "text", "text": "도구를 호출 중" }]),
            ),
            assistant(
                6,
                "stop",
                json!([{ "type": "text", "text":
                "<system-message>화면에 없는 답</system-message>" }]),
            ),
            assistant(
                7,
                "stop",
                json!([
                    { "type": "text", "text": "도구를 요청하는 설명" },
                    { "type": "toolCall", "id": "tool-2", "name": "read_file", "arguments": {} }
                ]),
            ),
            json!({ "role": "toolResult", "timestamp": 8, "toolCallId": "tool-2", "toolName": "read_file",
                "content": [{ "type": "text", "text": "도구 결과" }] }),
            json!({ "role": "user", "timestamp": 9,
                "content": [{ "type": "text", "text": "후속 질문" }] }),
            json!({ "role": "compaction", "timestamp": 10, "content": "비공개" }),
        ];
        let mut bytes = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        bytes.push_str("\n{\"role\":");
        let transcript_path = dir.join(transcript::FILE_NAME);
        fs::write(&transcript_path, &bytes).unwrap();

        let result = latest(&profile.0, ACTIVE).unwrap();
        assert_eq!(
            result["latest_answer"],
            json!({ "role": "assistant", "text": "완료 답", "timestamp": 2 })
        );
        assert_eq!(result["session"]["saved_status"], "running");
        assert_eq!(result["session"]["queued_messages"], 2);
        assert_eq!(result["skipped_rows"], 1);
        assert_eq!(result["incomplete_tail"], true);
        assert_eq!(
            result["session"],
            inspect(&profile.0, ACTIVE, 20, 0).unwrap()["session"]
        );
        assert_eq!(fs::read_to_string(transcript_path).unwrap(), bytes);
    }

    #[test]
    fn queue_reads_ordered_user_text_from_an_archived_session_without_a_transcript() {
        let profile = Profile::new();
        let folder = session::folder_name("2026-11-21", ARCHIVED);
        let mut archived = runtime_conversation(ARCHIVED, &folder);
        archived["archived"] = json!(true);
        let mut hidden = conversation(HIDDEN, "곁대화", 80, false);
        hidden["side_chat_parent_id"] = json!(ARCHIVED);
        profile.catalog(2, vec![archived, hidden]);

        let dir = profile.runtime(&folder, ARCHIVED);
        let path = dir.join(session::SESSION_FILE);
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        record["queued_messages"] = json!([
            { "timestamp": 30, "content": [
                { "type": "text", "text": "먼저 보낼 메시지" },
                { "type": "image", "path": "attachments/private.png", "mimeType": "image/png" },
                { "type": "text", "text": "두 번째 줄" }
            ], "attachments": [
                { "type": "selection", "id": "selection", "previewImage": "data:image/png;base64,cHJpdmF0ZQ==" }
            ], "notes": [{ "kind": "attachment", "content": "비공개 첨부 설명" }] },
            { "timestamp": 20, "content": [{ "type": "text", "text": "비공개 루틴 결과" }],
              "routine_notification": { "routine_id": "routine", "name": "확인", "run_conversation_id": EXTRA } },
            { "timestamp": 10, "content": [{ "type": "text", "text": "다음에 보낼 메시지" }] },
        ]);
        record["steering_messages"] = json!([
            { "timestamp": 40, "id": "steer", "content": "별도의 대기 중인 방향 전환" }
        ]);
        let bytes = serde_json::to_vec(&record).unwrap();
        fs::write(&path, &bytes).unwrap();
        assert_eq!(
            queue(&profile.0, ARCHIVED).unwrap(),
            json!({
                "ok": true,
                "id": ARCHIVED,
                "queued_messages": [
                    { "timestamp": 30, "text": "먼저 보낼 메시지\n두 번째 줄" },
                    { "timestamp": 10, "text": "다음에 보낼 메시지" },
                ],
                "total": 2,
            })
        );
        assert!(ensure_queued(&profile.0, ARCHIVED, 30, Some(10), false).is_ok());
        assert!(ensure_queued(&profile.0, ARCHIVED, 30, Some(20), false).is_err());
        assert!(ensure_queued(&profile.0, ARCHIVED, 30, None, true)
            .unwrap_err()
            .contains("보관"));
        assert!(ensure_queued(&profile.0, ARCHIVED, 20, None, false).is_err());
        assert!(ensure_queued(&profile.0, ARCHIVED, 999, None, false).is_err());
        assert_eq!(queue(&profile.0, HIDDEN), Err(UNKNOWN.into()));
        assert_eq!(fs::read(path).unwrap(), bytes);
        assert!(!dir.join(transcript::FILE_NAME).exists());
    }

    #[test]
    fn distinguishes_empty_and_missing_runtime_storage_and_refuses_invalid_ids() {
        let profile = Profile::new();
        assert_eq!(list(&profile.0, None, false, 20, 0).unwrap()["total"], 0);
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 0);

        let folder = session::folder_name("2026-11-21", ACTIVE);
        profile.catalog(2, vec![runtime_conversation(ACTIVE, &folder)]);
        assert_eq!(
            inspect(&profile.0, ACTIVE, 20, 0),
            Err(MISSING_RECORD.into())
        );
        let dir = profile.runtime(&folder, ACTIVE);
        assert_eq!(
            inspect(&profile.0, ACTIVE, 20, 0),
            Err(MISSING_TRANSCRIPT.into())
        );
        let path = dir.join(transcript::FILE_NAME);
        fs::write(&path, b"").unwrap();
        let empty = latest(&profile.0, ACTIVE).unwrap();
        assert_eq!(empty["latest_answer"], Value::Null);
        assert_eq!(empty["session"]["saved_status"], "idle");
        assert_eq!(empty["session"]["queued_messages"], 0);
        assert_eq!(
            inspect(&profile.0, ACTIVE, 20, 0).unwrap()["messages"],
            json!([])
        );
        assert!(openable(&profile.0, ACTIVE).is_ok());
        assert!(inspect(&profile.0, "../workspace.json", 20, 0)
            .unwrap_err()
            .contains("ID"));

        fs::write(dir.join(session::SESSION_FILE), br#"{"version":999}"#).unwrap();
        assert!(inspect(&profile.0, ACTIVE, 20, 0)
            .unwrap_err()
            .contains("999"));
    }

    #[test]
    fn snapshot_read_rejects_an_oversized_file() {
        let profile = Profile::new();
        let path = profile.0.join("read-test");
        fs::write(&path, b"0123456789").unwrap();
        assert!(read_snapshot(File::open(&path).unwrap(), &path, 9).is_err());
        assert_eq!(
            read_snapshot(File::open(&path).unwrap(), &path, 10).unwrap(),
            b"0123456789"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_link_in_the_ancestry_of_the_workspace_file() {
        let profile = Profile::new();
        let target = Profile::new();
        let catalog = target.catalog(2, vec![conversation(ACTIVE, "private", 11, false)]);
        std::os::unix::fs::symlink(
            catalog.parent().unwrap().parent().unwrap(),
            profile.0.join(DATA_DIR_NAME),
        )
        .unwrap();
        assert!(list(&profile.0, None, false, 20, 0)
            .unwrap_err()
            .contains("링크"));
    }
}
