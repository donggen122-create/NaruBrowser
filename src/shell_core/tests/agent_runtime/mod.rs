//! Drives real shell/runtime integration with the account-free scripted provider.

use super::*;

mod artifact_access;
mod artifact_management;
mod composer_context;
mod conversations;
mod follow_ups;
mod history_tools;
mod mcp_tools;
mod migration;
mod notification_tools;
mod prompt_context;
mod routine_homes;
mod routine_permissions;
mod routine_results;
mod routine_retention;
mod routine_tools;
mod search;
mod session_permissions;
mod skills_admin;
mod subagent_background;
mod subagents;
mod tasks;
mod uploads;

use crate::agent_rt::provider::fixture::{
    Scenario, EDIT_ANSWER, FAILURE, NOTE_CONTENT, NOTE_PATH, TOOLS_ANSWER,
};

use crate::agent_rt::test_support::FakeClock;

const PROMPT: &str = "노트를 하나 써 줘";

struct Shell {
    profile: TestProfile,
    handle: ShellHandle,
    /// What the pauses of the scripted model wait with.
    clock: Arc<FakeClock>,
}

fn setup(enabled: bool, scenario: Option<Scenario>, clock: &Arc<FakeClock>) -> RtSetup {
    RtSetup {
        enabled,
        fixture: scenario.map_or(RtFixture::Off, RtFixture::Play),
        retry_base_ms: Some(1),
        fixture_clock: Some(clock.clone()),
        ..RtSetup::default()
    }
}

fn shell_in(profile: TestProfile, enabled: bool, scenario: Option<Scenario>) -> Shell {
    let clock = Arc::new(FakeClock::new());
    let handle = ShellCore::start_with_rt(&profile.0, setup(enabled, scenario, &clock)).unwrap();
    connected(&handle);
    Shell {
        profile,
        handle,
        clock,
    }
}

fn shell(scenario: Scenario) -> Shell {
    shell_in(TestProfile::new(), true, Some(scenario))
}

fn ask(shell: &Shell, prompt: &str, steer: bool) -> Result<CommandDone, CommandError> {
    let mut command = json!({"type": "ai_send", "provider": "openai-codex",
        "model": "fixture-echo", "prompt": prompt});
    if steer {
        command["steer"] = json!(true);
    }
    send_outcome(&shell.handle, command)
}

fn fields(done: CommandDone) -> Value {
    serde_json::from_str(&done.to_json()).unwrap()
}

fn conversation_id(ai: &Value) -> String {
    ai["workspace"]["active_id"].as_str().unwrap().to_owned()
}

/// The state once the session of the conversation shown is `status`.
fn session_is(shell: &Shell, status: &'static str) -> Value {
    wait_until(&shell.handle, |ai| ai["session"]["status"] == status).1
}

fn rows(shell: &Shell, id: &str, after: Value, limit: Value) -> Value {
    fields(
        send_outcome(
            &shell.handle,
            json!({"type": "ai_session_rows", "conversation_id": id,
                "after": after, "limit": limit}),
        )
        .unwrap(),
    )
}

fn all_rows(shell: &Shell, id: &str) -> Vec<Value> {
    let page = rows(shell, id, Value::Null, json!(500));
    assert_eq!(page["more"], false);
    page["rows"].as_array().unwrap().clone()
}

fn refused(result: Result<CommandDone, CommandError>) -> String {
    match result {
        Err(CommandError::Rejected { message, .. }) => message,
        other => panic!("expected a rejected command: {other:?}"),
    }
}

fn session_dir(shell: &Shell, id: &str) -> PathBuf {
    crate::agent_rt::session::find_dir(&shell.profile.0.join("naru").join("ai"), id)
        .unwrap()
        .expect("the conversation has a session folder")
}

fn edit_message(
    shell: &Shell,
    id: &str,
    row: &Value,
    text: &str,
) -> Result<CommandDone, CommandError> {
    send_outcome(
        &shell.handle,
        json!({"type": "ai_session_edit_message", "conversation_id": id,
            "row_id": row, "text": text}),
    )
}

fn user_rows(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter(|row| row["role"] == "user")
        .cloned()
        .collect()
}

fn branch_command(shell: &Shell, id: &str, row: &Value) -> Result<CommandDone, CommandError> {
    send_outcome(
        &shell.handle,
        json!({"type": "ai_session_branch", "conversation_id": id, "row_id": row}),
    )
}

fn assistant_rows(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter(|row| row["role"] == "assistant")
        .cloned()
        .collect()
}

fn session_folders(shell: &Shell) -> Vec<String> {
    let root = shell.profile.0.join("naru/ai/sessions");
    let mut names: Vec<String> = std::fs::read_dir(root)
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn rows_page(shell: &Shell, id: &str, after: Value, limit: u32) -> (Vec<Value>, bool) {
    let page = rows(shell, id, after, json!(limit));
    assert_eq!(page["ok"], true);
    (
        page["rows"].as_array().unwrap().clone(),
        page["more"].as_bool().unwrap(),
    )
}

/// What a screen is told a message may carry
/// (docs/CEF_R5_CONTEXT.md, 9.1).
fn attach_settings() -> Value {
    json!({"kinds": ["text", "image", "pdf", "docx", "pptx", "xlsx", "hwpx"], "max_file_bytes": 33_554_432,
        "max_items": 32, "paste_chars": 5000})
}

/// `POST /v1/attach-file`, with the name header as a page sends it.
fn upload(
    shell: &Shell,
    name: &str,
    mime: &str,
    pasted: bool,
    bytes: &[u8],
) -> Result<CommandDone, CommandError> {
    let header =
        percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC).to_string();
    let (sender, receiver) = mpsc::sync_channel(1);
    shell
        .handle
        .attach_file_with(&header, mime, pasted, bytes.to_vec(), move |result| {
            let _ = sender.send(result);
        });
    receiver.recv_timeout(WAIT).unwrap()
}

/// Uploads a file that is taken; what the answer says of it.
fn uploaded(shell: &Shell, name: &str, mime: &str, bytes: &[u8]) -> Value {
    let answer = fields(upload(shell, name, mime, false, bytes).unwrap());
    assert_eq!(answer["ok"], true);
    answer["attachment"].clone()
}

fn id_of(attachment: &Value) -> String {
    let id = attachment["id"].as_str().unwrap();
    assert!(id.len() == 12 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    id.to_owned()
}

fn ask_with(
    shell: &Shell,
    prompt: &str,
    steer: bool,
    attachments: Value,
) -> Result<CommandDone, CommandError> {
    send_outcome(
        &shell.handle,
        json!({"type": "ai_send", "provider": "openai-codex", "model": "fixture-echo",
            "prompt": prompt, "steer": steer, "attachments": attachments}),
    )
}

fn staging(shell: &Shell) -> PathBuf {
    shell.profile.0.join("naru").join("ai-staging")
}

fn last_answer(rows: &[Value]) -> String {
    rows.iter()
        .rev()
        .find(|row| row["role"] == "assistant")
        .and_then(|row| row["content"][0]["text"].as_str())
        .unwrap()
        .to_owned()
}

/// A folder picker that answers from a list, one answer for each
/// pick; after the list every pick is one the user cancelled.
fn picker_of(answers: Vec<folder_picker::Picked>) -> FolderPicker {
    let answers = Mutex::new(VecDeque::from(answers));
    Arc::new(move || answers.lock().unwrap().pop_front().unwrap_or(Ok(None)))
}

fn shell_picking(profile: TestProfile, scenario: Scenario, picker: FolderPicker) -> Shell {
    let clock = Arc::new(FakeClock::new());
    let rt = RtSetup {
        picker: Some(picker),
        ..setup(true, Some(scenario), &clock)
    };
    let handle = ShellCore::start_with_rt(&profile.0, rt).unwrap();
    connected(&handle);
    Shell {
        profile,
        handle,
        clock,
    }
}

/// `ai_pick_folder`: the `folder` of its answer.
fn pick(shell: &Shell) -> Result<Value, String> {
    match send_outcome(&shell.handle, json!({"type": "ai_pick_folder"})) {
        Ok(done) => Ok(fields(done)["folder"].clone()),
        Err(CommandError::Rejected { message, .. }) => Err(message),
        Err(other) => panic!("unexpected answer: {other:?}"),
    }
}

/// A folder opener that records every folder it is asked to open and
/// answers `answer`.
fn opener_of(opened: &Arc<Mutex<Vec<PathBuf>>>, answer: Result<(), String>) -> FolderOpener {
    let opened = Arc::clone(opened);
    Arc::new(move |folder: &Path| {
        opened.lock().unwrap().push(folder.to_owned());
        answer.clone()
    })
}

fn shell_opening(opener: FolderOpener) -> Shell {
    let clock = Arc::new(FakeClock::new());
    let rt = RtSetup {
        opener: Some(opener),
        ..setup(true, Some(Scenario::Tools), &clock)
    };
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_rt(&profile.0, rt).unwrap();
    connected(&handle);
    Shell {
        profile,
        handle,
        clock,
    }
}

/// `ai_session_reveal`: nothing, or the sentence it refused with.
fn reveal(shell: &Shell, id: &str, path: &str) -> Result<(), String> {
    let command = json!({"type": "ai_session_reveal", "conversation_id": id, "path": path});
    match send_outcome(&shell.handle, command) {
        Ok(_) => Ok(()),
        Err(CommandError::Rejected { message, .. }) => Err(message),
        Err(other) => panic!("unexpected answer: {other:?}"),
    }
}

/// A clipboard that records every payload it is handed and answers
/// `answer`; the clipboard of the system is never reached.
fn clipboard_of(
    copied: &Arc<Mutex<Vec<file_clipboard::Payload>>>,
    answer: Result<(), String>,
) -> file_clipboard::Sink {
    let copied = Arc::clone(copied);
    Arc::new(move |payload: &file_clipboard::Payload| {
        copied.lock().unwrap().push(payload.clone());
        answer.clone()
    })
}

fn shell_copying(sink: file_clipboard::Sink) -> Shell {
    let clock = Arc::new(FakeClock::new());
    let rt = RtSetup {
        file_clipboard: Some(sink),
        ..setup(true, Some(Scenario::Tools), &clock)
    };
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_rt(&profile.0, rt).unwrap();
    connected(&handle);
    Shell {
        profile,
        handle,
        clock,
    }
}

/// `ai_session_copy_file`: nothing, or the sentence it refused with.
fn copy_file(shell: &Shell, id: &str, path: &str) -> Result<(), String> {
    let command = json!({"type": "ai_session_copy_file", "conversation_id": id, "path": path});
    match send_outcome(&shell.handle, command) {
        Ok(_) => Ok(()),
        Err(CommandError::Rejected { message, .. }) => Err(message),
        Err(other) => panic!("unexpected answer: {other:?}"),
    }
}

fn shell_with_app_picker(picker: app_picker::Picker) -> (Shell, String, PathBuf) {
    let clock = Arc::new(FakeClock::new());
    let rt = RtSetup {
        app_picker: Some(picker),
        ..setup(true, Some(Scenario::Tools), &clock)
    };
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_rt(&profile.0, rt).unwrap();
    connected(&handle);
    let shell = Shell {
        profile,
        handle,
        clock,
    };
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    std::fs::create_dir_all(dir.join("artifacts/보고서")).unwrap();
    std::fs::write(dir.join("artifacts/보고서/회의 최종.HWP"), "a").unwrap();
    (shell, id, dir)
}

fn open_with(id: &str, path: &str) -> Value {
    json!({ "type": "ai_session_open_with", "conversation_id": id, "path": path })
}

/// `ai_session_artifacts`: the listing, or the sentence it refused with.
fn artifacts(shell: &Shell, id: &str, path: &str) -> Result<Value, String> {
    let command = json!({"type": "ai_session_artifacts", "conversation_id": id, "path": path});
    match send_outcome(&shell.handle, command) {
        Ok(done) => {
            let fields: Value = serde_json::from_str(&done.fields.unwrap()).unwrap();
            Ok(fields["listing"].clone())
        }
        Err(CommandError::Rejected { message, .. }) => Err(message),
        Err(other) => panic!("unexpected answer: {other:?}"),
    }
}

/// `ai_session_artifact_rename`: `{path, name}`, or the sentence it refused with.
fn rename_artifact(shell: &Shell, id: &str, path: &str, name: &str) -> Result<Value, String> {
    let command = json!({"type": "ai_session_artifact_rename", "conversation_id": id, "path": path, "name": name});
    match send_outcome(&shell.handle, command) {
        Ok(done) => {
            let fields: Value = serde_json::from_str(&done.fields.unwrap()).unwrap();
            Ok(fields["renamed"].clone())
        }
        Err(CommandError::Rejected { message, .. }) => Err(message),
        Err(other) => panic!("unexpected answer: {other:?}"),
    }
}

/// `ai_session_artifact_add`: `{path, name, size}`, or the sentence it refused with.
fn add_artifact(
    shell: &Shell,
    id: &str,
    path: &str,
    name: &str,
    data: &str,
) -> Result<Value, String> {
    let command = json!({"type": "ai_session_artifact_add", "conversation_id": id,
        "path": path, "name": name, "data_base64": data});
    match send_outcome(&shell.handle, command) {
        Ok(done) => {
            let fields: Value = serde_json::from_str(&done.fields.unwrap()).unwrap();
            Ok(fields["added"].clone())
        }
        Err(CommandError::Rejected { message, .. }) => Err(message),
        Err(other) => panic!("unexpected answer: {other:?}"),
    }
}

/// One of the trash commands: the field it answers with, or the sentence it refused with.
fn trash_command(shell: &Shell, command: Value, field: &str) -> Result<Value, String> {
    match send_outcome(&shell.handle, command) {
        Ok(done) => {
            let fields: Value = serde_json::from_str(&done.fields.unwrap()).unwrap();
            Ok(fields[field].clone())
        }
        Err(CommandError::Rejected { message, .. }) => Err(message),
        Err(other) => panic!("unexpected answer: {other:?}"),
    }
}

/// A shell whose scripted model writes into `<profile>\outside`, a
/// folder guard mode does not allow.
fn shell_writing(profile: TestProfile, scenario: Scenario) -> (Shell, PathBuf) {
    let outside = profile.0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let clock = Arc::new(FakeClock::new());
    let rt = RtSetup {
        fixture_dir: outside.to_string_lossy().into_owned(),
        ..setup(true, Some(scenario), &clock)
    };
    let handle = ShellCore::start_with_rt(&profile.0, rt).unwrap();
    connected(&handle);
    let shell = Shell {
        profile,
        handle,
        clock,
    };
    (shell, outside)
}

/// The state once the session shown waits for the user.
fn waiting(shell: &Shell) -> Value {
    wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "suspended" && ai["session"]["suspension"].is_object()
    })
    .1
}

fn resolve(
    shell: &Shell,
    id: &str,
    suspension: &Value,
    response: Value,
) -> Result<u64, CommandError> {
    send(
        &shell.handle,
        json!({"type": "ai_session_resolve", "conversation_id": id,
            "suspension_id": suspension["id"], "response": response}),
    )
}

fn tool_results(shell: &Shell, id: &str) -> Vec<(String, bool, String)> {
    all_rows(shell, id)
        .iter()
        .filter(|row| row["role"] == "toolResult")
        .map(|row| {
            (
                row["toolCallId"].as_str().unwrap().to_owned(),
                row["isError"].as_bool().unwrap(),
                row["content"][0]["text"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// The text of the last answer of a conversation.
fn answer_of(shell: &Shell, id: &str) -> String {
    last_answer(&all_rows(shell, id))
}

/// Sends a message to the conversation shown and returns the state
/// once its run has ended with one more answer.
fn said(shell: &Shell, prompt: &str) -> Value {
    let (_, before) = state(&shell.handle);
    let row = before["session"]["last_row_id"].clone();
    let run = before["tasks"]["last_finished"]["run_id"].clone();
    ask(shell, prompt, false).unwrap();
    // The end of the run has reached the core as well.
    wait_until(&shell.handle, |ai| {
        let ended = &ai["tasks"]["last_finished"]["run_id"];
        ai["session"]["status"] == "idle"
            && ai["session"]["last_row_id"] != Value::Null
            && ai["session"]["last_row_id"] != row
            && ended.is_string()
            && *ended != run
    })
    .1
}

fn stored_session(shell: &Shell, id: &str) -> Value {
    serde_json::from_slice(&std::fs::read(session_dir(shell, id).join("session.json")).unwrap())
        .unwrap()
}

fn subagent_task(
    shell: &Shell,
    parent: &str,
    action: subagent::Action,
) -> Receiver<Result<agent_rt::tools::ToolOutput, String>> {
    let (answer, received) = mpsc::channel();
    shell
        .handle
        .sender
        .send(Message::Subagent {
            parent: parent.into(),
            call_id: "test-call".into(),
            action,
            cancel: agent_rt::clock::CancelToken::new(),
            answer,
        })
        .unwrap();
    received
}

fn subagent_spawn(model: Option<ModelRef>) -> subagent::Action {
    subagent::Action::Spawn {
        description: "Read project notes".into(),
        run_in_background: false,
        prompt: "Inspect these notes.".into(),
        profile: subagent::Profile::ContextExplorer,
        model,
    }
}

fn subagent_rows(shell: &Shell, id: &str) -> Vec<Value> {
    all_rows(shell, id)
        .into_iter()
        .filter(|row| row["role"] == "toolResult" && row["toolName"] == "subagent")
        .collect()
}

fn make_routine_home(shell: &Shell, name: &str, prompt: &str) -> (String, String) {
    let reply = fields(
        send_outcome(
            &shell.handle,
            json!({
                "type": "ai_routine_create", "name": name, "prompt": prompt,
                "schedule": daily(), "conversation": "new", "tool_mode": "off",
            }),
        )
        .unwrap(),
    );
    let ai = state(&shell.handle).1;
    let item = routine(&ai, name);
    let home = item["home_conversation_id"].as_str().unwrap();
    assert_eq!(reply["home_conversation_id"], home);
    (item["id"].as_str().unwrap().to_owned(), home.to_owned())
}

fn routine_tool_request(
    shell: &Shell,
    conversation: &str,
    action: RoutineAction,
    arguments: Value,
) -> Result<String, String> {
    let (answer, received) = mpsc::channel();
    let change = RoutineChange::parse(&arguments)?;
    shell
        .handle
        .sender
        .send(Message::RoutineUpdate {
            conversation: conversation.to_owned(),
            action,
            change,
            cancel: agent_rt::clock::CancelToken::new(),
            answer,
        })
        .unwrap();
    received.recv_timeout(WAIT).unwrap()
}

/// The memory file of a routine in the profile.
const PERMISSION_ROUTINE: &str = "권한 시험 루틴";

fn routine_shell_at(
    profile: TestProfile,
    scenario: Scenario,
    time: &FakeTime,
    hold: bool,
) -> Shell {
    routine_shell_with_time(profile, scenario, time.time(), hold)
}

fn routine_shell_with_time(
    profile: TestProfile,
    scenario: Scenario,
    time: RoutineTime,
    hold: bool,
) -> Shell {
    let clock = Arc::new(FakeClock::new());
    if hold {
        clock.hold_sleeps();
    }
    let handle = ShellCore::start_configured(
        &profile.0,
        |data_dir, sink| AiManager::with_chat_fixture(data_dir, ChatFixture::Echo, sink),
        Arc::new(Instant::now),
        Some(time),
        mcp_client::Config::default(),
        setup(true, Some(scenario), &clock),
    )
    .unwrap();
    connected(&handle);
    Shell {
        profile,
        handle,
        clock,
    }
}

fn permission_routine_command(mode: &str) -> Value {
    json!({"type": "ai_routine_create", "name": PERMISSION_ROUTINE, "prompt": "실행",
        "schedule": {"kind": "interval", "minutes": 1}, "conversation": "new",
        "tool_mode": "off", "permission_mode": mode})
}

fn permission_routine(shell: &Shell, mode: &str) -> String {
    send(&shell.handle, permission_routine_command(mode)).unwrap();
    let ai = state(&shell.handle).1;
    let item = routine(&ai, PERMISSION_ROUTINE);
    assert_eq!(item["permission_mode"], mode);
    item["id"].as_str().unwrap().to_owned()
}

fn run_permission_routine(shell: &Shell, id: &str) {
    send(
        &shell.handle,
        json!({"type": "ai_routine_run_now", "id": id}),
    )
    .unwrap();
}

fn routine_history(shell: &Shell, count: usize, status: &str) -> Value {
    wait_until(&shell.handle, |ai| {
        let history = runs(ai, PERMISSION_ROUTINE);
        history.len() == count
            && history[0]["status"] == status
            && ai["routines"]["running"].is_null()
    })
    .1
}

fn routine_memory_file(shell: &Shell, routine_id: &str) -> PathBuf {
    shell
        .profile
        .0
        .join("naru")
        .join("ai")
        .join("memory")
        .join("routines")
        .join(routine_id)
        .join("MEMORY.md")
}

/// The prompt the run that ended last was started with.
fn prompt_of_last_run(shell: &Shell, ai: &Value) -> String {
    stored_session(shell, &made_by_last_run(ai))["system_prompt"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn routine_id_of(shell: &Shell, name: &str) -> String {
    routine(&state(&shell.handle).1, name)["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The project the task list files the conversation under, if any.
fn filed_under(ai: &Value, conversation: &str) -> Option<String> {
    let item = ai["tasks"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["conversation_id"] == conversation)
        .expect("the run is in the task list");
    // The conversation itself is never in a project.
    assert_eq!(item["project_id"], Value::Null);
    item["routine_project_id"].as_str().map(str::to_owned)
}

fn workspace_of(shell: &Shell) -> Workspace {
    ai_workspace::load(&shell.profile.0.join(DATA_DIR_NAME)).unwrap()
}

/// `ai_send` with more fields: `steer`, `expected_turn_id`,
/// `clear_queue`, `expected_active_id`.
fn ask_flags(shell: &Shell, prompt: &str, flags: Value) -> Result<CommandDone, CommandError> {
    let mut command = json!({"type": "ai_send", "provider": "openai-codex",
        "model": "fixture-echo", "prompt": prompt});
    for (name, value) in flags.as_object().unwrap() {
        command[name] = value.clone();
    }
    send_outcome(&shell.handle, command)
}

fn set_follow_up(shell: &Shell, value: &str) {
    send(
        &shell.handle,
        json!({"type": "ai_permission_settings_set", "follow_up_behavior": value}),
    )
    .unwrap();
}

fn waiting_texts(session: &Value, list: &str) -> Vec<String> {
    session[list]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["text"].as_str().unwrap().to_owned())
        .collect()
}

fn send_session_message(
    shell: &Shell,
    conversation_id: &str,
    text: &str,
) -> Result<CommandDone, CommandError> {
    send_outcome(
        &shell.handle,
        json!({"type": "ai_session_send_message", "conversation_id": conversation_id, "text": text}),
    )
}

/// Uploads a text file for the next message and returns its id.
fn id_of_upload(shell: &Shell, name: &str, bytes: &[u8]) -> String {
    fields(upload(shell, name, "text/plain", false, bytes).unwrap())["attachment"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

use crate::agent_rt::session::{self as rt_session, SessionRecord, Suspension};

use crate::agent_rt::transcript::{
    ContentPart, LifecycleEvent, QueuedMessage, Row, SteeringItem, Transcript, TurnLifecycleRow,
    UserRow,
};

use crate::agent_rt::SuspensionKind;

const LIMIT_REACHED: &str = "대화 상한(500)을 넘었습니다.";

fn daily() -> Value {
    json!({"kind": "daily", "time": "09:00", "weekdays": null})
}

/// A profile nobody has open, with a routine of this name: the
/// profile and the id of the routine.
fn profile_with_routine(name: &str) -> (TestProfile, String) {
    let shell = shell(Scenario::Echo);
    create_routine(&shell.handle, name, daily(), json!("new"), "off").unwrap();
    let id = routine(&state(&shell.handle).1, name)["id"]
        .as_str()
        .unwrap()
        .to_owned();
    shell.handle.shutdown();
    let Shell { profile, .. } = shell;
    (profile, id)
}

fn account_root(profile: &TestProfile) -> PathBuf {
    profile.0.join(DATA_DIR_NAME).join("ai")
}

fn has_session(profile: &TestProfile, id: &str) -> bool {
    rt_session::find_dir(&account_root(profile), id)
        .unwrap()
        .is_some()
}

/// What the transcript of a session a run left behind holds: one
/// message and one turn, unless a test says otherwise.
struct Used {
    messages: usize,
    turns: usize,
}

/// What an earlier run of a routine left behind, written to the
/// files of a profile nobody has open: the entry of `workspace`,
/// the last of its list, made at `made_at` and named `title`, and
/// the session folder with the question of the routine. `edit`
/// changes the session before it is written: its record, and what
/// its transcript holds.
fn left_run(
    profile: &TestProfile,
    workspace: &mut Workspace,
    routine_id: &str,
    title: &str,
    made_at: u64,
    edit: &dyn Fn(&mut SessionRecord, &mut Used),
) -> String {
    let root = account_root(profile);
    std::fs::create_dir_all(root.join("home")).unwrap();
    let shown = workspace.active_id.clone();
    let id = workspace
        .create_run_conversation("openai-codex", "fixture-echo")
        .unwrap();
    workspace.active_id = shown;
    let mut record = rt_session::sample_record(&id, &root.join("home"));
    record.routine_id = Some(routine_id.to_owned());
    record.permission_mode = PermissionMode::ReadOnly;
    record.model = ModelRef {
        provider: "openai-codex".into(),
        id: "fixture-echo".into(),
    };
    let mut used = Used {
        messages: 1,
        turns: 1,
    };
    edit(&mut record, &mut used);
    let dir = rt_session::create_dir(&root, "2026-11-01", &record).unwrap();
    let mut transcript = Transcript::open(&dir.join("messages.jsonl"))
        .unwrap()
        .transcript;
    let mut timestamp = 0;
    let mut write = |row: &dyn Fn(i64) -> Row| {
        timestamp += 1;
        transcript.append(&row(timestamp)).unwrap();
    };
    for turn in 0..used.turns {
        let lifecycle = |event, status| {
            move |timestamp| {
                Row::TurnLifecycle(TurnLifecycleRow {
                    timestamp,
                    event,
                    turn_id: format!("t{turn}"),
                    run_id: format!("r{turn}"),
                    status,
                })
            }
        };
        write(&lifecycle(LifecycleEvent::Start, None));
        // Every message was sent in the first turn; a later turn is
        // a run that was told to go on.
        let sent = if turn == 0 { used.messages } else { 0 };
        for _ in 0..sent {
            write(&|timestamp| {
                Row::User(UserRow {
                    timestamp,
                    content: vec![ContentPart::text("질문")],
                    metadata: None,
                })
            });
        }
        // The turn a run is still in has no end.
        if turn + 1 < used.turns || record.status.is_terminal() {
            write(&lifecycle(LifecycleEvent::End, Some(record.status)));
        }
    }
    let folder = dir.file_name().unwrap().to_str().unwrap().to_owned();
    workspace.mark_v1(&id, &folder).unwrap();
    workspace.rename_conversation(&id, title).unwrap();
    let entry = workspace.conversations.last_mut().unwrap();
    (entry.created_at, entry.updated_at) = (made_at, made_at);
    id
}

/// A session as a run left it that ended by itself.
fn as_it_ended(_: &mut SessionRecord, _: &mut Used) {}

/// Runs the routine now and returns the state once that run is over.
fn run_routine(shell: &Shell, routine_id: &str) -> Value {
    let last = |ai: &Value| ai["routines"]["last_finished"]["conversation_id"].clone();
    let before = last(&state(&shell.handle).1);
    send(
        &shell.handle,
        json!({"type": "ai_routine_run_now", "id": routine_id}),
    )
    .unwrap();
    wait_until(&shell.handle, |ai| {
        ai["routines"]["running"].is_null() && last(ai).is_string() && last(ai) != before
    })
    .1
}

/// The conversation the run that ended last made.
fn made_by_last_run(ai: &Value) -> String {
    ai["routines"]["last_finished"]["conversation_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn conversations(ai: &Value) -> HashSet<String> {
    ai["workspace"]["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect()
}
