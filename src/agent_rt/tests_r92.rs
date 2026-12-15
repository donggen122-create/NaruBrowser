//! Branching a session from one of its answers
//! (docs/CEF_R9_SESSIONS.md, 2): what the new transcript holds, what the
//! new `session.json` takes over and what it does not, the files, the
//! limits, and what a failure at any step leaves.

use super::super::branch::{BranchStep, MAX_BYTES, MAX_FILES};
use super::super::edit::INTERNAL_DIR;
use super::super::permission::PermissionConfig;
use super::super::runtime::{BranchError, BranchRequest, SessionInfo};
use super::super::session::{
    Imported, SnapshotRecord, Suspension, SuspensionKind, TabOwnership, TabRecord, TabSource,
    TodoItem, TodoStatus, Viewport,
};
use super::super::transcript::{ContentPart, ParentSession, QueuedMessage, SteeringItem};
use super::*;
use std::collections::BTreeMap;
use std::path::Path;

const TITLE: &str = "원본 제목";

fn branch_as(
    harness: &Harness,
    source: &str,
    row: u64,
    new_id: &str,
    project: Option<&str>,
) -> Result<SessionInfo, RuntimeError> {
    harness.runtime.branch_session(
        source,
        row,
        BranchRequest {
            new_id,
            project_id: project,
            parent_title: TITLE,
        },
    )
}

fn branch(harness: &Harness, source: &str, row: u64, new_id: &str) -> SessionInfo {
    branch_as(harness, source, row, new_id, None).unwrap()
}

fn refused(result: Result<SessionInfo, RuntimeError>, error: BranchError) {
    match result {
        Err(RuntimeError::Branch(got)) => assert_eq!(got, error),
        other => panic!("expected {error:?}, got {other:?}"),
    }
}

fn row_id(row: &Value) -> u64 {
    row["id"].as_u64().unwrap()
}

/// The ids of the answers of the assistant, in order.
fn assistants(rows: &[Value]) -> Vec<u64> {
    rows.iter()
        .filter(|row| row["role"] == "assistant")
        .map(row_id)
        .collect()
}

/// The end of the line of the row `id`, the line feed included.
fn row_end(bytes: &[u8], id: u64) -> usize {
    let start = id as usize;
    start
        + bytes[start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap()
        + 1
}

fn bytes_of(dir: &Path) -> Vec<u8> {
    fs::read(dir.join("messages.jsonl")).unwrap()
}

/// Every file below `dir` with its bytes.
fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, into: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(base, &path, into);
            } else {
                let name = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                into.insert(name, fs::read(&path).unwrap());
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(dir, dir, &mut files);
    files
}

/// The names in the folder of the sessions.
fn sessions_listing(harness: &Harness) -> Vec<String> {
    let root = Harness::account_root(&harness.root).join("sessions");
    let mut names: Vec<String> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn three_turns() -> (Harness, PathBuf) {
    let harness = Harness::new(vec![
        Step::text("첫 답"),
        Step::tool_call("c1", "get_time", json!({})),
        Step::text("둘째 답"),
        Step::text("셋째 답"),
    ]);
    let dir = harness.session("s1");
    harness.run("s1", "첫 질문");
    harness.run("s1", "둘째 질문");
    harness.run("s1", "셋째 질문");
    (harness, dir)
}

/// Closes the runtime, lets the test change the files and opens a new one.
fn reopen(harness: Harness, steps: Vec<Step>, change: impl FnOnce()) -> Harness {
    let Harness { root, runtime, .. } = harness;
    drop(runtime);
    change();
    Harness::at(root, steps, |_| {})
}

#[test]
fn the_new_transcript_is_the_old_one_up_to_the_end_of_the_chosen_row_then_the_end_of_the_open_turn_and_the_branch(
) {
    let (harness, dir) = three_turns();
    let old = bytes_of(&dir);
    let rows = harness.rows("s1");
    let answers = assistants(&rows);
    // The tool call of the second turn: the turn is open there.
    let mid_turn = answers[1];
    let before = tree(&dir);

    let info = branch(&harness, "s1", mid_turn, "b1");
    assert_eq!(info.id, "b1");
    assert!(info.folder.ends_with("_b1"));
    let new = bytes_of(&info.dir);
    let end = row_end(&old, mid_turn);
    assert_eq!(new[..end], old[..end], "the prefix is the old bytes");
    let rows = harness.rows("b1");
    assert_eq!(
        shape(&rows)[shape(&rows).len() - 3..],
        ["assistant", "turn-lifecycle:end", "session-branch"]
    );
    // The ids of the rows of the prefix are the ones of the source.
    let source_rows = harness.rows("s1");
    let in_prefix: Vec<Value> = source_rows
        .iter()
        .filter(|r| row_id(r) <= mid_turn)
        .cloned()
        .collect();
    assert_eq!(rows[..in_prefix.len()], in_prefix[..]);
    let last = &rows[rows.len() - 2];
    assert_eq!(last["event"], "end");
    assert_eq!(
        last["turnId"],
        in_prefix
            .iter()
            .rev()
            .find(|r| r["event"] == "start")
            .unwrap()["turnId"]
    );
    assert_eq!(last["status"], "idle");
    let chosen = in_prefix.last().unwrap();
    assert_eq!(last["timestamp"], chosen["timestamp"]);
    let branch_row = rows.last().unwrap();
    assert_eq!(branch_row["role"], "session-branch");
    assert_eq!(
        branch_row["parentSession"],
        json!({"id": "s1", "title": TITLE})
    );
    assert!(branch_row["timestamp"].as_i64().unwrap() > last["timestamp"].as_i64().unwrap());
    // The source is as it was.
    assert_eq!(tree(&dir), before);
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn a_final_answer_is_cut_after_its_own_row_and_ends_its_turn_too() {
    let (harness, dir) = three_turns();
    let old = bytes_of(&dir);
    let answers = assistants(&harness.rows("s1"));
    let second_answer = answers[2];
    let info = branch(&harness, "s1", second_answer, "b1");
    let new = bytes_of(&info.dir);
    let end = row_end(&old, second_answer);
    assert_eq!(new[..end], old[..end]);
    let rows = harness.rows("b1");
    let texts: Vec<String> = rows
        .iter()
        .filter(|row| row["role"] == "user")
        .map(text_of)
        .collect();
    assert_eq!(texts, ["첫 질문", "둘째 질문"]);
    assert_eq!(shape(&rows).last().unwrap(), "session-branch");
    assert_eq!(
        shape(&rows)
            .iter()
            .filter(|name| *name == "turn-lifecycle:start")
            .count(),
        2
    );
    // Every turn has its end: the open one got it.
    assert_eq!(
        shape(&rows)
            .iter()
            .filter(|name| *name == "turn-lifecycle:end")
            .count(),
        2
    );
}

#[test]
fn a_turn_that_has_no_lifecycle_rows_gets_no_end_row() {
    let harness = Harness::new(vec![]);
    let dir = harness.session("s1");
    let lines = [
        json!({"role":"user","timestamp":1,"content":[{"type":"text","text":"옛 질문"}]}),
        json!({"role":"assistant","timestamp":2,"content":[{"type":"text","text":"옛 답"}],
            "stopReason":"stop","provider":"scripted","model":"m"}),
        json!({"role":"user","timestamp":3,"content":[{"type":"text","text":"옛 둘째"}]}),
        json!({"role":"assistant","timestamp":4,"content":[{"type":"text","text":"옛 둘째 답"}],
            "stopReason":"stop","provider":"scripted","model":"m"}),
    ];
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let harness = reopen(harness, vec![], || {
        fs::write(dir.join("messages.jsonl"), &text).unwrap();
        let mut record = session::load(&dir).unwrap();
        record.imported = Some(Imported {
            from: "workspace-v2".into(),
            at_ms: 5,
            turns: 2,
            bytes: text.len() as u64,
        });
        session::save(&dir, &record).unwrap();
    });
    let first = assistants(&harness.rows("s1"))[0];
    let info = branch(&harness, "s1", first, "b1");
    let rows = harness.rows("b1");
    assert_eq!(shape(&rows), ["user", "assistant", "session-branch"]);
    // The rows moved from the old structure end where the cut is.
    let record = session::load(&info.dir).unwrap();
    let cut = row_end(text.as_bytes(), first) as u64;
    assert_eq!(
        record.imported,
        Some(Imported {
            from: "workspace-v2".into(),
            at_ms: 5,
            turns: 0,
            bytes: cut,
        })
    );
    // The last answer: the whole mark stays as it is.
    let last = *assistants(&harness.rows("s1")).last().unwrap();
    let whole = branch(&harness, "s1", last, "b2");
    assert_eq!(
        session::load(&whole.dir).unwrap().imported.unwrap().bytes,
        text.len() as u64
    );
}

#[test]
fn only_an_answer_of_the_assistant_can_be_chosen_and_a_refusal_creates_nothing() {
    let (harness, dir) = three_turns();
    let rows = harness.rows("s1");
    let before = tree(&dir);
    let listing = sessions_listing(&harness);
    let user = rows
        .iter()
        .find(|row| row["role"] == "user")
        .map(row_id)
        .unwrap();
    let result = rows
        .iter()
        .find(|row| row["role"] == "toolResult")
        .map(row_id)
        .unwrap();
    let lifecycle = rows
        .iter()
        .find(|row| row["role"] == "turn-lifecycle")
        .map(row_id)
        .unwrap();
    for wrong in [user, result, lifecycle] {
        refused(
            branch_as(&harness, "s1", wrong, "b1", None),
            BranchError::NotAssistant,
        );
    }
    refused(
        branch_as(&harness, "s1", 3, "b1", None),
        BranchError::RowGone,
    );
    refused(
        branch_as(&harness, "s1", 1 << 40, "b1", None),
        BranchError::RowGone,
    );
    assert_eq!(
        BranchError::NotAssistant.text(),
        "답변에서만 분기할 수 있습니다."
    );
    assert!(matches!(
        branch_as(&harness, "nobody", 0, "b1", None),
        Err(RuntimeError::NotFound)
    ));
    assert!(matches!(
        branch_as(&harness, "s1", assistants(&rows)[0], "../x", None),
        Err(RuntimeError::Invalid(_))
    ));
    // The transcript is being rewritten.
    harness.runtime.set_editing("s1", true);
    refused(
        branch_as(&harness, "s1", assistants(&rows)[0], "b1", None),
        BranchError::InProgress,
    );
    harness.runtime.set_editing("s1", false);
    // An id that is taken.
    assert!(matches!(
        branch_as(&harness, "s1", assistants(&rows)[0], "s1", None),
        Err(RuntimeError::Invalid(_))
    ));
    assert_eq!(tree(&dir), before);
    assert_eq!(sessions_listing(&harness), listing);
    assert!(matches!(
        harness.runtime.open_session("b1", None),
        Err(RuntimeError::NotFound)
    ));
}

#[test]
fn only_a_finished_answer_or_a_plain_user_message_is_a_memory_source() {
    let (harness, dir) = three_turns();
    let rows = harness.rows("s1");
    let before = tree(&dir);
    let of = |role: &str| -> Vec<Value> {
        rows.iter().filter(|row| row["role"] == role).cloned().collect()
    };
    let (answers, users) = (of("assistant"), of("user"));
    let stamp = |row: &Value| row["timestamp"].as_i64().unwrap();
    let check = |row: &Value, role: &str, shown: &str| {
        harness
            .runtime
            .check_memory_source("s1", row_id(row), stamp(row), role, shown)
    };
    let refused = |result: Result<(), RuntimeError>| {
        assert!(matches!(result, Err(RuntimeError::Invalid(_))), "{result:?}");
    };

    // answers: 첫 답 | tool call | 둘째 답 | 셋째 답
    assert!(check(&answers[0], "assistant", "첫 답").is_ok());
    assert!(check(&answers[2], "assistant", "  둘째   답 ").is_ok());
    assert!(check(&users[0], "user", "첫 질문").is_ok());
    // The tool call of a turn is no answer.
    refused(check(&answers[1], "assistant", "첫 답"));
    // Another text, an empty text, the wrong role.
    refused(check(&answers[0], "assistant", "다른 답"));
    refused(check(&answers[0], "assistant", "  "));
    refused(check(&answers[0], "user", "첫 답"));
    refused(check(&users[0], "assistant", "첫 질문"));
    refused(check(&users[0], "user", "다른 질문"));
    // Tool results, lifecycle rows and unknown ids are no source.
    for role in ["toolResult", "turn-lifecycle"] {
        let row = rows.iter().find(|row| row["role"] == role).unwrap();
        refused(check(row, "assistant", "x"));
        refused(check(row, "user", "x"));
    }
    refused(harness.runtime.check_memory_source("s1", 1 << 40, 0, "user", "첫 질문"));
    // An answer whose row id was reused by another answer is not the one shown.
    refused(harness.runtime.check_memory_source(
        "s1",
        row_id(&answers[0]),
        stamp(&answers[0]) + 1,
        "assistant",
        "첫 답",
    ));
    assert!(matches!(
        harness.runtime.check_memory_source("nobody", 0, 0, "user", "x"),
        Err(RuntimeError::NotFound)
    ));
    // The transcript is being rewritten.
    harness.runtime.set_editing("s1", true);
    assert!(matches!(
        check(&answers[0], "assistant", "첫 답"),
        Err(RuntimeError::Edit(_))
    ));
    harness.runtime.set_editing("s1", false);
    assert_eq!(tree(&dir), before, "checking writes nothing");
}

#[test]
fn a_session_that_runs_is_branched_without_being_touched() {
    let harness = Harness::new(vec![
        Step::tool_call("c1", "hold", json!({})),
        Step::text("끝"),
    ]);
    let dir = harness.session("s1");
    harness.prompt("s1", "go");
    assert!(harness.probe.wait_for("start hold"));
    let answer = assistants(&harness.rows("s1"))[0];
    let before = tree(&dir);
    assert_eq!(harness.status("s1"), SessionStatus::Running);

    let info = branch(&harness, "s1", answer, "b1");
    assert_eq!(tree(&dir), before);
    assert_eq!(harness.status("s1"), SessionStatus::Running);
    let rows = harness.rows("b1");
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user",
            "assistant",
            "turn-lifecycle:end",
            "session-branch"
        ]
    );
    // The new session is idle and has nothing of the run.
    let record = session::load(&info.dir).unwrap();
    assert_eq!(record.status, SessionStatus::Idle);
    assert_eq!(harness.status("b1"), SessionStatus::Idle);
    harness.send("s1", Command::Abort).unwrap();
    harness.wait("s1");
}

#[test]
fn the_new_session_answers_a_new_message_with_the_copied_history_and_without_the_branch_row() {
    let (harness, dir) = three_turns();
    let answers = assistants(&harness.rows("s1"));
    branch(&harness, "s1", answers[2], "b1");
    harness.provider.push(Step::text("분기 뒤 답"));
    harness.run("b1", "새 질문");
    let messages = harness.provider.requests().last().unwrap().messages.clone();
    let texts = user_texts(&messages);
    assert_eq!(texts.len(), 7, "{texts:?}");
    assert_eq!(texts[0], "user:첫 질문");
    assert_eq!(texts[2], "user:둘째 질문");
    assert_eq!(texts[6], "user:새 질문");
    assert_eq!(
        shape(&harness.rows("b1"))[shape(&harness.rows("b1")).len() - 5..],
        [
            "session-branch",
            "turn-lifecycle:start",
            "user",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    // The source did not hear of it.
    assert!(!bytes_of(&dir)
        .windows(14)
        .any(|w| w == "session-branch".as_bytes()));
    // The row of the branch comes between: the tool call of the second turn
    // still has its result.
    assert!(texts.iter().any(|text| text.starts_with("result:")));
}

#[test]
fn a_branch_of_a_branch_and_a_branch_of_an_edited_session_work() {
    let (harness, dir) = three_turns();
    let answers = assistants(&harness.rows("s1"));
    branch(&harness, "s1", answers[2], "b1");
    harness.provider.push(Step::text("분기 뒤 답"));
    harness.run("b1", "새 질문");
    let b1_rows = harness.rows("b1");
    let newest = *assistants(&b1_rows).last().unwrap();
    let info = branch_as(&harness, "b1", newest, "b2", None).unwrap();
    let rows = harness.rows("b2");
    let parents: Vec<Value> = rows
        .iter()
        .filter(|row| row["role"] == "session-branch")
        .map(|row| row["parentSession"].clone())
        .collect();
    assert_eq!(
        parents,
        [
            json!({"id": "s1", "title": TITLE}),
            json!({"id": "b1", "title": TITLE})
        ]
    );
    assert_eq!(
        session::load(&info.dir).unwrap().branched_from,
        Some(ParentSession {
            id: "b1".into(),
            title: TITLE.into()
        })
    );
    harness.provider.push(Step::text("셋째로"));
    harness.run("b2", "다음");
    let texts = user_texts(&harness.provider.requests().last().unwrap().messages);
    assert_eq!(texts.iter().filter(|t| t.starts_with("user:")).count(), 4);

    // A message after the row of the branch can be edited: the planner
    // passes the row.
    let user = b1_rows
        .iter()
        .filter(|row| row["role"] == "user")
        .map(row_id)
        .next_back()
        .unwrap();
    harness.provider.push(Step::text("고친 뒤"));
    harness
        .runtime
        .edit_user_message("b1", user, "고침")
        .unwrap();
    harness.wait("b1");
    let rows = harness.rows("b1");
    assert!(rows.iter().any(|row| row["role"] == "session-branch"));
    assert_eq!(
        text_of(rows.iter().rfind(|row| row["role"] == "user").unwrap()),
        "고침"
    );

    // A session that was edited before.
    harness.provider.push(Step::text("고친 답"));
    let second = harness
        .rows("s1")
        .iter()
        .filter(|row| row["role"] == "user")
        .map(row_id)
        .nth(1)
        .unwrap();
    harness
        .runtime
        .edit_user_message("s1", second, "고친 둘째")
        .unwrap();
    harness.wait("s1");
    let old = bytes_of(&dir);
    let newest = *assistants(&harness.rows("s1")).last().unwrap();
    let info = branch(&harness, "s1", newest, "b3");
    let new = bytes_of(&info.dir);
    let end = row_end(&old, newest);
    assert_eq!(new[..end], old[..end]);
    // The revision of the transcript is the one of the new file: none.
    assert_eq!(session::load(&info.dir).unwrap().transcript_revision, 0);
    assert_eq!(session::load(&dir).unwrap().transcript_revision, 1);
}

#[test]
fn the_record_takes_over_what_belongs_to_the_conversation_and_nothing_of_the_run() {
    let (harness, dir) = three_turns();
    let tab = |ownership, source| TabRecord {
        target_id: "T1".into(),
        url: "https://example.com/".into(),
        title: "예".into(),
        ownership,
        source,
        viewport: Viewport {
            width: 1200,
            height: 800,
        },
        icon_url: Some("https://example.com/i.png".into()),
        last_snapshot: Some(SnapshotRecord {
            key: "k".into(),
            url: "https://example.com/".into(),
            tree: "tree".into(),
        }),
    };
    let queued = QueuedMessage {
        intake_id: String::new(),
        routine_notification: None,
        timestamp: 7,
        content: vec![ContentPart::text("나중에")],
        attachments: Vec::new(),
        notes: Vec::new(),
    };
    let steering = SteeringItem {
        id: "st1".into(),
        timestamp: 8,
        content: "끼워 넣기".into(),
        after: None,
        attachments: Vec::new(),
        notes: Vec::new(),
    };
    let mut permission = PermissionConfig::default();
    permission.file.writable_roots.push("D:\\쓰기".into());
    let wanted = {
        let mut record = session::load(&dir).unwrap();
        record.permission_mode = PermissionMode::FullAccess;
        record.final_confirm = true;
        record.permission = permission;
        record.tool_state.loaded_mcp_tools = vec!["srv/tool".into()];
        record.tool_state.read_skills = vec!["skill".into()];
        record.tool_state.sent_skill_signatures = vec!["sig".into()];
        record.model = ModelRef {
            provider: "scripted".into(),
            id: "다른 모델".into(),
        };
        record.todos = vec![TodoItem {
            id: "t".into(),
            content: "할 일".into(),
            status: TodoStatus::Pending,
        }];
        record.queued_messages = vec![queued];
        record.steering_messages = vec![steering];
        record.tabs = vec![
            tab(TabOwnership::Owned, TabSource::OpenTab),
            tab(TabOwnership::Borrowed, TabSource::Popup),
        ];
        record.active_tab = Some("T1".into());
        record.resume_attempts = 3;
        record.transcript_revision = 4;
        record.routine_id = Some("routine".into());
        record.parent_id = Some("parent".into());
        record.suspension = Some(Suspension {
            id: "q".into(),
            kind: SuspensionKind::Approval,
            tool_call_id: "c9".into(),
            request: json!({"x": 1}),
            created_at_ms: 1,
            expires_at_ms: None,
            pre_execution: false,
            assistant_row: None,
            response: None,
            resolved_at_ms: None,
            earlier: Vec::new(),
        });
        record.status = SessionStatus::Suspended;
        record
    };
    let harness = reopen(harness, vec![Step::text("새 답")], || {
        session::save(&dir, &wanted).unwrap();
    });
    // The host tells the session about its project.
    harness
        .runtime
        .configure(
            "s1",
            wanted.model.clone(),
            SessionSettings {
                contexts: vec![ContextFile {
                    path: "naru://project/p1/instructions".into(),
                    description: PROJECT_INSTRUCTIONS.into(),
                    text: "답은 한 문장으로.".into(),
                }],
                can_ask: false,
                model_info: None,
                routine: None,
                subagent_read_only: false,
            },
        )
        .unwrap();
    let before = tree(&dir);
    let answer = assistants(&harness.rows("s1"))[1];
    let info = branch(&harness, "s1", answer, "b1");
    assert_eq!(tree(&dir), before);

    let record = session::load(&info.dir).unwrap();
    // Taken over.
    assert_eq!(record.permission_mode, PermissionMode::FullAccess);
    assert!(record.final_confirm);
    assert_eq!(record.permission, wanted.permission);
    assert_eq!(record.model, wanted.model);
    assert_eq!(record.system_prompt, wanted.system_prompt);
    assert!(!record.system_prompt.is_empty());
    assert_eq!(record.prompt_signature, wanted.prompt_signature);
    assert_eq!(record.tool_state, wanted.tool_state);
    assert_eq!(record.active_tab, Some("T1".into()));
    assert_eq!(record.tabs.len(), 2);
    for copy in &record.tabs {
        assert_eq!(copy.ownership, TabOwnership::Borrowed);
        assert_eq!(copy.source, TabSource::Attachment);
        assert_eq!(copy.last_snapshot, None);
        assert_eq!(copy.url, "https://example.com/");
        assert_eq!(copy.title, "예");
        assert_eq!(
            copy.viewport,
            Viewport {
                width: 1200,
                height: 800
            }
        );
        assert_eq!(copy.icon_url.as_deref(), Some("https://example.com/i.png"));
    }
    // New.
    assert_eq!(record.id, "b1");
    assert_eq!(record.version, wanted.version);
    assert_eq!(record.status, SessionStatus::Idle);
    assert_eq!(record.transcript_revision, 0);
    assert_eq!(
        record.branched_from,
        Some(ParentSession {
            id: "s1".into(),
            title: TITLE.into()
        })
    );
    // Not taken over.
    assert_eq!(record.suspension, None);
    assert!(record.queued_messages.is_empty());
    assert!(record.steering_messages.is_empty());
    assert!(record.todos.is_empty());
    assert_eq!(record.resume_attempts, 0);
    assert_eq!(record.routine_id, None);
    assert_eq!(record.parent_id, None);
    assert_eq!(record.imported, None);
    assert!(record.created_at_ms > 0 && record.updated_at_ms == record.created_at_ms);
    // The source still has all of its own.
    let source = session::load(&dir).unwrap();
    assert_eq!(source.queued_messages.len(), 1);
    assert_eq!(source.status, SessionStatus::Suspended);
    // The settings of the host went with it: the next request has them.
    harness.run("b1", "새 질문");
    assert!(harness
        .provider
        .requests()
        .last()
        .unwrap()
        .system_shared
        .contains("답은 한 문장으로."));
}

#[test]
fn the_working_folder_is_the_one_a_new_session_of_that_project_gets() {
    let harness = Harness::new(vec![Step::text("답"), Step::text("답"), Step::text("답")]);
    let project_dir = harness.session_with("p", PermissionMode::Guard, Some("proj1"));
    let home_dir = harness.session("h");
    harness.run("p", "질문");
    harness.run("h", "질문");
    let root = Harness::account_root(&harness.root);
    let cwd = |dir: &Path| PathBuf::from(session::load(dir).unwrap().cwd);
    assert_eq!(cwd(&project_dir), root.join("projects").join("proj1"));
    assert_eq!(cwd(&home_dir), root.join("home"));

    let answer = |id: &str| assistants(&harness.rows(id))[0];
    // The same project: the same folder.
    let same = branch_as(&harness, "p", answer("p"), "b1", Some("proj1")).unwrap();
    assert_eq!(cwd(&same.dir), root.join("projects").join("proj1"));
    // No project: home, never the folder of the source.
    let none = branch_as(&harness, "p", answer("p"), "b2", None).unwrap();
    assert_eq!(cwd(&none.dir), root.join("home"));
    // A source without a project, branched into a project.
    let other = branch_as(&harness, "h", answer("h"), "b3", Some("proj2")).unwrap();
    assert_eq!(cwd(&other.dir), root.join("projects").join("proj2"));
    assert!(root.join("projects").join("proj2").is_dir());
    let again = branch_as(&harness, "h", answer("h"), "b4", None).unwrap();
    assert_eq!(cwd(&again.dir), root.join("home"));
}

#[test]
fn attachments_and_artifacts_are_copied_and_the_rest_is_not() {
    let (harness, dir) = three_turns();
    let write = |relative: &str, bytes: &[u8]| {
        let path = dir.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    };
    write("attachments/a.png", &[1, 2, 3]);
    write("attachments/folder/deep/b.txt", b"b");
    write("artifacts/report.md", "보고서".as_bytes());
    write("artifacts/sub/c.bin", &[0; 10]);
    write("tmp/scratch.txt", b"t");
    write(".internal/edits/1.jsonl", b"{}\n");
    // A link is not followed and not copied: a file that is outside.
    let outside = harness.root.path().join("elsewhere").join("secret.txt");
    fs::write(&outside, "비밀").unwrap();
    #[cfg(windows)]
    let linked =
        std::os::windows::fs::symlink_file(&outside, dir.join("artifacts/link.txt")).is_ok();
    #[cfg(not(windows))]
    let linked = std::os::unix::fs::symlink(&outside, dir.join("artifacts/link.txt")).is_ok();
    let before = tree(&dir);

    let answer = assistants(&harness.rows("s1"))[0];
    let info = branch(&harness, "s1", answer, "b1");
    assert_eq!(tree(&dir), before);
    let copied = tree(&info.dir);
    for name in [
        "attachments\\a.png",
        "attachments\\folder\\deep\\b.txt",
        "artifacts\\report.md",
        "artifacts\\sub\\c.bin",
    ] {
        let name = name.replace('\\', std::path::MAIN_SEPARATOR_STR);
        assert_eq!(copied[&name], before[&name], "{name}");
    }
    assert!(copied.keys().all(|name| !name.starts_with("tmp")
        && !name.starts_with(INTERNAL_DIR)
        && !name.contains("link.txt")));
    assert!(info.dir.join("tmp").is_dir());
    assert!(!info.dir.join(INTERNAL_DIR).exists());
    assert!(
        !linked || !info.dir.join("artifacts").join("link.txt").exists(),
        "the link was copied"
    );
}

#[test]
fn too_many_or_too_large_files_refuse_the_branch_before_anything_is_made() {
    let (harness, dir) = three_turns();
    let answer = assistants(&harness.rows("s1"))[0];
    let listing = sessions_listing(&harness);
    let many = dir.join("attachments").join("many");
    fs::create_dir_all(&many).unwrap();
    for index in 0..MAX_FILES {
        fs::write(many.join(format!("{index}.txt")), "").unwrap();
    }
    // Exactly the limit is allowed.
    let info = branch(&harness, "s1", answer, "b1");
    assert_eq!(tree(&info.dir.join("attachments")).len() as u64, MAX_FILES);
    let before = tree(&dir);
    let listing_after_one = sessions_listing(&harness);
    assert_eq!(listing_after_one.len(), listing.len() + 1);

    fs::write(dir.join("artifacts").join("one-more.txt"), "").unwrap();
    let refusal = branch_as(&harness, "s1", answer, "b2", None);
    refused(
        refusal,
        BranchError::TooLarge {
            files: MAX_FILES + 1,
            bytes: 0,
        },
    );
    assert_eq!(
        BranchError::TooLarge {
            files: MAX_FILES + 1,
            bytes: 0
        }
        .text(),
        "이 대화의 파일이 너무 많거나 커서 분기할 수 없습니다(파일 2001개, 0 MiB)."
    );
    fs::remove_dir_all(&many).unwrap();
    fs::remove_file(dir.join("artifacts").join("one-more.txt")).unwrap();

    // Bytes: one file over the limit (it is not written, only measured).
    let big = fs::File::create(dir.join("artifacts").join("big.bin")).unwrap();
    big.set_len(MAX_BYTES + 1).unwrap();
    drop(big);
    let refusal = branch_as(&harness, "s1", answer, "b2", None);
    refused(
        refusal,
        BranchError::TooLarge {
            files: 1,
            bytes: MAX_BYTES + 1,
        },
    );
    assert_eq!(
        BranchError::TooLarge {
            files: 1,
            bytes: MAX_BYTES + 1
        }
        .text(),
        "이 대화의 파일이 너무 많거나 커서 분기할 수 없습니다(파일 1개, 513 MiB)."
    );
    assert_eq!(sessions_listing(&harness), listing_after_one);
    assert!(matches!(
        harness.runtime.open_session("b2", None),
        Err(RuntimeError::NotFound)
    ));
    fs::remove_file(dir.join("artifacts").join("big.bin")).unwrap();
    assert_ne!(tree(&dir), before);
}

#[test]
fn a_failure_at_any_step_leaves_no_trace_and_the_source_unchanged() {
    let (harness, dir) = three_turns();
    fs::write(dir.join("artifacts").join("a.txt"), "내용").unwrap();
    let answer = assistants(&harness.rows("s1"))[1];
    let before = tree(&dir);
    let listing = sessions_listing(&harness);
    for step in [
        BranchStep::Folder,
        BranchStep::Files,
        BranchStep::Transcript,
        BranchStep::Record,
        BranchStep::Rename,
        BranchStep::Register,
    ] {
        harness.runtime.fail_branch_at(step);
        let result = branch_as(&harness, "s1", answer, "b1", None);
        match result {
            Err(RuntimeError::Io(message)) => {
                assert!(message.contains(&format!("{step:?}")), "{message}")
            }
            other => panic!("{step:?}: {other:?}"),
        }
        assert_eq!(sessions_listing(&harness), listing, "{step:?}");
        assert_eq!(tree(&dir), before, "{step:?}");
        assert!(
            matches!(
                harness.runtime.open_session("b1", None),
                Err(RuntimeError::NotFound)
            ),
            "{step:?}"
        );
    }
    // The same id works afterwards.
    let info = branch(&harness, "s1", answer, "b1");
    assert_eq!(harness.status("b1"), SessionStatus::Idle);
    assert!(info.dir.join("artifacts").join("a.txt").is_file());
    assert_eq!(tree(&dir), before);
}
