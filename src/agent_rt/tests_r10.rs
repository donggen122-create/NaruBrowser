//! What a routine run is told about its routine (docs/CEF_R10_ROUTINES.md,
//! 2): `<routine_instructions>` at the end of the part of the session, the
//! results of the runs before it, the memory file, and the one folder the
//! run may write whatever its permission mode.

use super::super::prompt::{
    self, routine_memory_dir, EarlierRun, PromptInputs, RoutineContext, ROUTINE_MEMORY_CHARS,
    ROUTINE_RESULT_CHARS, SESSION_SECTION,
};
use super::*;
use std::path::Path;

const ROUTINE: &str = "r_0123456789abcdef0123456789abcdef";

fn context() -> RoutineContext {
    RoutineContext {
        id: ROUTINE.into(),
        has_home: false,
        name: "아침 뉴스".into(),
        schedule: "every day at 09:00 (Korea Standard Time)".into(),
        earlier: Vec::new(),
        memory: Some("# 아침 뉴스\n".into()),
    }
}

fn block_of(session_part: &str) -> &str {
    let start = session_part
        .find("<routine_instructions>")
        .expect("the block is there");
    &session_part[start..]
}

fn inputs<'a>(
    tools: &'a [String],
    mode: PermissionMode,
    account: &'a Path,
    routine: Option<&'a RoutineContext>,
) -> PromptInputs<'a> {
    PromptInputs {
        tools,
        permission_mode: mode,
        contexts: &[],
        skills: &[],
        cwd: account,
        session_dir: account,
        account_root: account,
        timezone: "Korea Standard Time",
        routine,
        subagent: None,
    }
}

/// A session that is one run of the routine, as the core makes it.
fn routine_session(harness: &Harness, id: &str, mode: PermissionMode, routine: RoutineContext) {
    harness
        .runtime
        .create_session(NewSession {
            id: id.into(),
            project_id: None,
            model: model(),
            permission_mode: Some(mode),
            final_confirm: false,
            routine_id: Some(routine.id.clone()),
            permission: Default::default(),
        })
        .unwrap();
    harness
        .runtime
        .configure(
            id,
            model(),
            SessionSettings {
                can_ask: false,
                routine: Some(routine),
                ..SessionSettings::default()
            },
        )
        .unwrap();
}

fn tool_names(request: &super::super::provider::ProviderRequest) -> Vec<&str> {
    request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect()
}

#[test]
fn the_block_is_the_end_of_the_part_of_the_session_and_only_of_a_routine_run() {
    let tools: Vec<String> = ["read_file", "get_time", "write_todos"]
        .map(str::to_owned)
        .to_vec();
    let account = Path::new("D:\\profile\\naru\\ai");
    let routine = context();
    let without = prompt::build(&inputs(&tools, PermissionMode::ReadOnly, account, None));
    let with = prompt::build(&inputs(
        &tools,
        PermissionMode::ReadOnly,
        account,
        Some(&routine),
    ));
    // Without a routine there is no word of it: the prompt is what it was.
    assert!(!without.contains("routine"));
    assert!(without.ends_with("The data folder of the application is `D:\\profile\\naru\\ai`."));
    // With one, the block follows the whole prompt after a blank line, and
    // nothing before it changes.
    let block = block_of(&with);
    assert_eq!(with, format!("{without}\n\n{block}"));
    assert!(block.starts_with("<routine_instructions>\n"));
    assert!(block.ends_with("</routine_instructions>"));
    assert!(block.contains("When there is nothing to report, end with one short line."));
    assert!(!block.contains("notify_parent"));
    let home = RoutineContext {
        has_home: true,
        ..routine.clone()
    };
    let home_prompt = prompt::build(&inputs(
        &tools,
        PermissionMode::ReadOnly,
        account,
        Some(&home),
    ));
    let home_block = block_of(&home_prompt);
    assert!(home_block.contains("Use `notify_parent` for a requested deliverable"));
    assert!(home_block.contains("your final answer is passed to the home"));
    assert!(!home_block.contains("run history"));
    // It belongs to the part of the session, not to what sessions share.
    let (shared, session) = prompt::split(&with);
    assert!(!shared.contains("routine"));
    assert!(session.starts_with(SESSION_SECTION));
    assert!(session.ends_with("</routine_instructions>"));
    assert_eq!(prompt::split(&without).0, shared);

    // Another routine, another schedule, another memory: another prompt, so
    // a stored prompt is built again. The same input gives the same one.
    let signature = |routine: Option<&RoutineContext>| {
        prompt::signature(&inputs(&tools, PermissionMode::ReadOnly, account, routine))
    };
    assert_ne!(signature(None), signature(Some(&routine)));
    assert_eq!(signature(Some(&routine)), signature(Some(&routine.clone())));
    for changed in [
        RoutineContext {
            name: "evening".into(),
            ..routine.clone()
        },
        RoutineContext {
            schedule: "every hour".into(),
            ..routine.clone()
        },
        RoutineContext {
            earlier: vec![EarlierRun::Failed],
            ..routine.clone()
        },
        RoutineContext {
            memory: Some("# 아침 뉴스\n- 새 줄\n".into()),
            ..routine.clone()
        },
        RoutineContext {
            memory: None,
            ..routine.clone()
        },
    ] {
        assert_ne!(signature(Some(&changed)), signature(Some(&routine)));
    }
}

#[test]
fn the_block_names_the_routine_its_earlier_runs_its_memory_and_three_rules() {
    let tools: Vec<String> = ["read_file", "write_file", "get_time"]
        .map(str::to_owned)
        .to_vec();
    let account = Path::new("D:\\profile\\naru\\ai");
    let routine = RoutineContext {
        earlier: vec![
            EarlierRun::Completed("어제 결과\n둘째 줄".into()),
            EarlierRun::Failed,
            EarlierRun::Cancelled,
            // A fourth is never told.
            EarlierRun::Completed("너무 오래된 결과".into()),
        ],
        memory: Some("# 아침 뉴스\n- 지난번에 본 것: 날씨\n".into()),
        ..context()
    };
    let prompt = prompt::build(&inputs(
        &tools,
        PermissionMode::ReadOnly,
        account,
        Some(&routine),
    ));
    let block = block_of(&prompt);
    let memory_dir = routine_memory_dir(account, ROUTINE).unwrap();
    assert_eq!(
        memory_dir,
        Path::new("D:\\profile\\naru\\ai\\memory\\routines").join(ROUTINE)
    );
    let file = memory_dir.join("MEMORY.md");

    // The routine.
    assert!(block.contains("\n- Routine: 아침 뉴스\n"));
    assert!(block.contains(&format!("\n- Id: {ROUTINE}\n")));
    assert!(block.contains("\n- Schedule: every day at 09:00 (Korea Standard Time)\n"));
    // The earlier runs: newest first, a failed or cancelled one as a line.
    let first = block.find(
        "1. Completed. Its last answer:\n<last_answer>\n어제 결과\n둘째 줄\n</last_answer>\n",
    );
    let second = block.find("\n2. Failed.\n");
    let third = block.find("\n3. Cancelled before it finished.\n");
    assert!(
        first < second && second < third && third.is_some(),
        "{block}"
    );
    assert!(first.is_some());
    assert!(!block.contains("너무 오래된 결과"));
    assert!(!block.contains("4. "));
    // The memory with its path.
    assert!(block.contains(&format!(
        "The memory file of this routine is `{}`. Its content now:\n<routine_memory>\n# 아침 뉴스\n- 지난번에 본 것: 날씨\n</routine_memory>\n",
        file.display()
    )));
    // The three rules, and the one folder.
    for rule in [
        "Every run starts fresh. You know about earlier runs only what is written above and in the memory file.",
        "You cannot change, pause or delete this routine",
        "The last answer of this run is the result the user sees in the run history of the routine. When there is nothing to report, end with one short line.",
        "Keep `MEMORY.md` up to date with what the next run needs",
    ] {
        assert!(block.contains(rule), "{rule}");
    }
    assert!(block.contains(&format!(
        "The folder `{}` is the only place you can write in this run.",
        memory_dir.display()
    )));
    // What the block does not say: where the user or the routine lives.
    assert!(!block.contains("parent"));
    assert!(!block.contains("notify"));

    // Without an earlier run, and the other kinds of line.
    let none = RoutineContext {
        earlier: Vec::new(),
        ..context()
    };
    let none = prompt::build(&inputs(
        &tools,
        PermissionMode::ReadOnly,
        account,
        Some(&none),
    ));
    assert!(block_of(&none)
        .contains("Earlier runs of this routine, newest first: none is on record.\n"));
    let others = RoutineContext {
        earlier: vec![EarlierRun::CompletedEmpty, EarlierRun::Unavailable],
        memory: None,
        ..context()
    };
    let others = prompt::build(&inputs(
        &tools,
        PermissionMode::ReadOnly,
        account,
        Some(&others),
    ));
    let others = block_of(&others);
    assert!(others.contains("\n1. Completed, with no answer text.\n"));
    assert!(others.contains("\n2. Its conversation is no longer available.\n"));
    assert!(others.contains("It could not be read for this run.\n"));
    assert!(!others.contains("<routine_memory>"));
}

#[test]
fn an_answer_is_cut_at_ten_thousand_characters_and_the_memory_at_forty_thousand() {
    let tools: Vec<String> = vec!["read_file".into()];
    let account = Path::new("D:\\profile\\naru\\ai");
    let render = |routine: &RoutineContext| {
        prompt::build(&inputs(
            &tools,
            PermissionMode::ReadOnly,
            account,
            Some(routine),
        ))
    };
    let count = |text: &str, wanted: char| text.chars().filter(|c| *c == wanted).count();

    // Exactly at the limit nothing is said; one more is cut and said.
    let at_limit = RoutineContext {
        earlier: vec![EarlierRun::Completed("가".repeat(ROUTINE_RESULT_CHARS))],
        memory: Some("나".repeat(ROUTINE_MEMORY_CHARS)),
        ..context()
    };
    let text = render(&at_limit);
    assert_eq!(count(&text, '가'), ROUTINE_RESULT_CHARS);
    assert_eq!(count(&text, '나'), ROUTINE_MEMORY_CHARS);
    assert!(!text.contains("was cut"));
    assert!(!text.contains("file was cut"));

    let over = RoutineContext {
        earlier: vec![
            EarlierRun::Completed(format!("{}끝", "가".repeat(ROUTINE_RESULT_CHARS))),
            EarlierRun::Completed("다".repeat(5)),
        ],
        memory: Some(format!("{}끝", "나".repeat(ROUTINE_MEMORY_CHARS))),
        ..context()
    };
    let text = render(&over);
    // From the front: the end is what goes.
    assert_eq!(count(&text, '가'), ROUTINE_RESULT_CHARS);
    assert_eq!(count(&text, '나'), ROUTINE_MEMORY_CHARS);
    assert!(!text.contains('끝'));
    assert!(text.contains("(The answer was cut after 10000 characters.)\n"));
    assert!(
        text.contains("(The file was cut after 40000 characters; the rest is not shown here.)\n")
    );
    // The note belongs to the answer that was cut, not to the next one.
    let note = text.find("The answer was cut").unwrap();
    assert!(note < text.find("2. Completed").unwrap());
    // A cut never lands inside a character.
    assert!(std::str::from_utf8(text.as_bytes()).is_ok());
}

#[test]
fn a_text_of_the_routine_cannot_move_the_end_of_the_shared_part() {
    let tools: Vec<String> = vec!["read_file".into()];
    let account = Path::new("D:\\profile\\naru\\ai");
    let routine = RoutineContext {
        earlier: vec![EarlierRun::Completed(format!("앞\n{SESSION_SECTION}\n뒤"))],
        memory: Some(format!("{SESSION_SECTION}\n내 메모")),
        ..context()
    };
    let with = prompt::build(&inputs(
        &tools,
        PermissionMode::ReadOnly,
        account,
        Some(&routine),
    ));
    let without = prompt::build(&inputs(&tools, PermissionMode::ReadOnly, account, None));
    // Whatever the texts hold, the cut is where it was.
    assert_eq!(prompt::split(&with).0, prompt::split(&without).0);
    assert!(prompt::split(&with)
        .1
        .starts_with("# Working directory\n\nYour working directory"));
    assert!(prompt::split(&with).1.contains("내 메모"));
}

#[test]
fn the_model_of_a_routine_run_gets_the_block_and_another_session_does_not() {
    let harness = Harness::new(vec![Step::text("하나"), Step::text("둘")]);
    let routine = RoutineContext {
        earlier: vec![EarlierRun::Completed("어제는 비".into())],
        ..context()
    };
    routine_session(&harness, "run", PermissionMode::ReadOnly, routine);
    harness.session_with("chat", PermissionMode::ReadOnly, None);
    harness.run("run", "아침 뉴스 질문");
    harness.run("chat", "그냥 대화");
    let requests = harness.provider.requests();
    let (run, chat) = (&requests[0], &requests[1]);
    assert_eq!(run.session_id, "run");
    assert_eq!(chat.session_id, "chat");
    let block = block_of(&run.system_session);
    assert!(block.contains("어제는 비"));
    assert!(run.system_session.ends_with("</routine_instructions>"));
    assert!(!run.system_shared.contains("routine"));
    assert!(!chat.system_session.contains("routine_instructions"));
    assert!(!chat.system_shared.contains("routine"));
    assert_eq!(user_texts(&run.messages), ["user:아침 뉴스 질문"]);
}

#[test]
fn the_memory_folder_is_the_one_place_a_read_only_run_can_write() {
    let root = TestDir::new();
    let account = Harness::account_root(&root);
    let memory_dir = routine_memory_dir(&account, ROUTINE).unwrap();
    let other_dir = routine_memory_dir(&account, "r_ffffffffffffffffffffffffffffffff").unwrap();
    let memory = memory_dir.join("MEMORY.md");
    let path = |path: &Path| path.to_string_lossy().into_owned();
    let write = |id: &'static str, file: String| {
        (id, "write_file", json!({"file_path": file, "content": "x"}))
    };
    let script = vec![
        Step::tool_calls(vec![
            (
                "w1",
                "write_file",
                json!({"file_path": path(&memory), "content": "# 아침 뉴스\n- 어제: 비\n"}),
            ),
            write("w2", path(&memory_dir.join("notes").join("a.txt"))),
        ]),
        // The calls of one step run side by side: the edit waits for the
        // file.
        Step::tool_calls(vec![
            (
                "e1",
                "edit_file",
                json!({"path": path(&memory), "edits": [{"old_text": "비", "new_text": "맑음"}]}),
            ),
            // Everything else stays shut.
            write("d1", path(&other_dir.join("MEMORY.md"))),
            write("d2", path(&account.join("memory").join("note.txt"))),
            write("d3", path(&account.join("routines.json"))),
            write("d4", path(&memory_dir.join("Login Data"))),
            write("d5", path(&root.path().join("Documents").join("x.txt"))),
            write("d6", path(&memory_dir.join("..").join("escape.txt"))),
            write("d7", "artifacts/a.txt".into()),
            write(
                "d8",
                path(&account.join("sessions").join("s1").join("session.json")),
            ),
        ]),
        Step::tool_call("r1", "read_file", json!({"path": path(&memory)})),
        Step::text("ok"),
        Step::text("ok"),
    ];
    let harness = Harness::at(root, script, |_| {});
    fs::create_dir_all(&memory_dir).unwrap();
    fs::create_dir_all(&other_dir).unwrap();
    routine_session(&harness, "s1", PermissionMode::ReadOnly, context());
    harness.run("s1", "go");

    let denied = |text: &str, source: &str| {
        text.starts_with("Permission denied: write access to ")
            && text.ends_with(&format!("is blocked by {source}"))
    };
    let results = results(&harness.rows("s1"));
    let result = |id: &str| results.iter().find(|(call, ..)| call == id).unwrap();
    for id in ["w1", "w2", "e1", "r1"] {
        assert!(!result(id).1, "{id}: {}", result(id).2);
    }
    assert!(result("r1").2.contains("맑음"), "{}", result("r1").2);
    assert_eq!(
        fs::read_to_string(&memory).unwrap(),
        "# 아침 뉴스\n- 어제: 맑음\n"
    );
    assert_eq!(
        fs::read_to_string(memory_dir.join("notes").join("a.txt")).unwrap(),
        "x"
    );
    // Without the mode the rest is refused: by the mode where a writable
    // place is lacking, by policy where Naru's own state or a secret is.
    for id in ["d1", "d2", "d5", "d6", "d7"] {
        assert!(
            result(id).1 && denied(&result(id).2, "mode"),
            "{id}: {}",
            result(id).2
        );
    }
    for id in ["d3", "d4", "d8"] {
        assert!(
            result(id).1 && denied(&result(id).2, "policy"),
            "{id}: {}",
            result(id).2
        );
    }
    assert!(!other_dir.join("MEMORY.md").exists());
    assert!(!account.join("memory").join("note.txt").exists());
    assert!(!account.join("routines.json").exists());
    assert!(!memory_dir.join("Login Data").exists());
    assert!(!account
        .join("memory")
        .join("routines")
        .join("escape.txt")
        .exists());

    // The tools that write are there for this run, and for a read-only
    // session that is not a routine run they are not.
    let requests = harness.provider.requests();
    assert_eq!(
        &tool_names(&requests[0])[..4],
        ["read_file", "write_file", "edit_file", "get_time"]
    );
    harness.session_with("plain", PermissionMode::ReadOnly, None);
    harness.run("plain", "go");
    let requests = harness.provider.requests();
    let plain = requests.iter().find(|r| r.session_id == "plain").unwrap();
    assert!(!tool_names(plain).contains(&"write_file"));
    assert!(!tool_names(plain).contains(&"edit_file"));
}

#[test]
fn a_session_that_stops_being_a_routine_run_loses_the_block_and_the_folder() {
    let root = TestDir::new();
    let account = Harness::account_root(&root);
    let memory_dir = routine_memory_dir(&account, ROUTINE).unwrap();
    let memory = memory_dir.join("MEMORY.md");
    let write = |id: &'static str| {
        Step::tool_call(
            id,
            "write_file",
            json!({"file_path": memory.to_string_lossy(), "content": "new"}),
        )
    };
    let harness = Harness::at(
        root,
        vec![write("a"), Step::text("ok"), write("b"), Step::text("ok")],
        |_| {},
    );
    fs::create_dir_all(&memory_dir).unwrap();
    routine_session(&harness, "s1", PermissionMode::ReadOnly, context());
    harness.run("s1", "go");
    assert_eq!(fs::read_to_string(&memory).unwrap(), "new");

    // What the host does when the user goes on talking in that
    // conversation: the settings of a conversation, without the routine.
    fs::write(&memory, "keep").unwrap();
    harness
        .runtime
        .configure("s1", model(), SessionSettings::default())
        .unwrap();
    harness.run("s1", "again");
    let requests = harness.provider.requests();
    assert!(!requests
        .last()
        .unwrap()
        .system_session
        .contains("routine_instructions"));
    assert!(!tool_names(requests.last().unwrap()).contains(&"write_file"));
    assert_eq!(fs::read_to_string(&memory).unwrap(), "keep");
}

#[test]
fn routine_home_tool_requires_a_home_and_reports_an_unavailable_home_without_approval() {
    let harness = Harness::at(
        TestDir::new(),
        vec![
            Step::text("ordinary"),
            Step::text("no home"),
            Step::tool_call("report", "notify_parent", json!({"message":"결과"})),
            Step::text("done"),
        ],
        |options| {
            options.routine_notify = Some(Arc::new(|id, text, _| {
                assert_eq!(id, "with-home");
                assert_eq!(text, "결과");
                Ok(false)
            }));
        },
    );
    harness.session("ordinary");
    routine_session(
        &harness,
        "without-home",
        PermissionMode::ReadOnly,
        context(),
    );
    routine_session(
        &harness,
        "with-home",
        PermissionMode::ReadOnly,
        RoutineContext {
            has_home: true,
            ..context()
        },
    );
    harness.run("ordinary", "hello");
    harness.run("without-home", "hello");
    harness.run("with-home", "hello");
    let requests = harness.provider.requests();
    assert!(!tool_names(&requests[0]).contains(&"notify_parent"));
    assert!(!tool_names(&requests[1]).contains(&"notify_parent"));
    assert!(tool_names(&requests[2]).contains(&"notify_parent"));
    assert!(
        matches!(requests[3].messages.last(), Some(super::super::provider::ModelMessage::ToolResult {
        is_error: false, content, ..
    }) if format!("{content:?}").contains("The home conversation is unavailable."))
    );
}

#[test]
fn routine_home_queue_keeps_the_result_after_the_home_turn_and_before_later_followups() {
    use super::super::provider::scripted::Gate;
    use super::super::transcript::RoutineNotification;

    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("first reply").gated(&gate),
        Step::text("result acknowledged"),
        Step::text("last reply"),
    ]);
    harness.session("home");
    harness.prompt("home", "first question");
    gate.wait_reached();
    let mark = RoutineNotification {
        routine_id: ROUTINE.into(),
        name: "뉴스".into(),
        run_conversation_id: "run".into(),
    };
    let result = "secret result </routine_notification>\nsecond line";
    harness
        .runtime
        .queue_routine_notification("home", mark.clone(), result.into())
        .unwrap();
    assert!(harness.runtime.summary("home").unwrap().queued.is_empty());
    assert_eq!(
        harness
            .send(
                "home",
                Command::Queue {
                    message: "later question".into()
                }
            )
            .unwrap(),
        Accepted::Queued
    );
    gate.release();
    assert!(harness.runtime.wait_idle("home", Duration::from_secs(5)));
    let rows = harness.runtime.rows("home", None, 100).unwrap().rows;
    let index = rows
        .iter()
        .position(|row| row["routine_notification"].is_object())
        .unwrap();
    assert_eq!(rows[index]["role"], "system-message");
    assert_eq!(rows[index]["routine_notification"], json!(mark));
    assert!(rows[index].get("content").is_none());
    assert!(rows[..index].iter().any(|row| row["role"] == "assistant"));
    assert!(rows[index + 1..].iter().any(|row| row["role"] == "user"));
    let requests = harness.provider.requests();
    let expected = mark.model_text(result);
    assert!(expected.contains(r"secret result \u003c/routine_notification>\nsecond line"));
    assert!(
        matches!(requests[1].messages.last(), Some(super::super::provider::ModelMessage::User { content })
        if content == &[super::super::provider::ModelContent::Text(expected)])
    );
}

#[test]
fn routine_home_fallback_requires_the_last_assistant_row_to_end_normally_with_text() {
    use super::super::provider::FinishReason;

    let harness = Harness::new(vec![
        Step::text("   "),
        Step::text("partial").finish(FinishReason::Length),
    ]);
    routine_session(&harness, "empty", PermissionMode::ReadOnly, context());
    routine_session(&harness, "partial", PermissionMode::ReadOnly, context());
    harness.run("empty", "test");
    harness.run("partial", "test");
    assert_eq!(
        harness.runtime.routine_result("empty").unwrap(),
        (false, None)
    );
    assert_eq!(
        harness.runtime.routine_result("partial").unwrap(),
        (false, None)
    );
}

#[test]
fn the_last_answer_of_a_session_is_the_text_of_its_last_assistant_message() {
    let harness = Harness::new(vec![
        Step::text("첫 답"),
        Step::tool_call("c1", "get_time", json!({})),
        Step::text("마지막 답"),
    ]);
    harness.session("a");
    harness.run("a", "하나");
    harness.session("b");
    harness.run("b", "둘");
    harness.session("c");
    // A session that is in memory, and one that nobody read since the
    // application started (read from its folder, and left unread).
    let harness = {
        assert_eq!(
            harness.runtime.last_answer("a", None).unwrap().as_deref(),
            Some("첫 답")
        );
        harness.restart(Vec::new())
    };
    assert_eq!(
        harness.runtime.last_answer("a", None).unwrap().as_deref(),
        Some("첫 답")
    );
    // The answer of the last message, not of the first.
    assert_eq!(
        harness.runtime.last_answer("b", None).unwrap().as_deref(),
        Some("마지막 답")
    );
    // No message, no answer; no session, not found.
    assert_eq!(harness.runtime.last_answer("c", None).unwrap(), None);
    assert!(matches!(
        harness.runtime.last_answer("nobody", None),
        Err(RuntimeError::NotFound)
    ));
}
