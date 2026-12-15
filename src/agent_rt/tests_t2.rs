//! Tests of what the cutover added to the runtime (docs/CEF_CUTOVER.md, 2.2
//! and 5.1, row T2): the notes of a message, a waiting message that is
//! changed or taken out, the session of a routine, the list of every
//! session, the text a search looks through, and results that are written
//! as soon as they are finished.

use super::super::attachments::{AttachmentInput, SelectionInput};
use super::super::gate::NO_RESULT_AFTER_RESTART;
use super::super::permission::{BrowserAction, PermissionConfig, Rule};
use super::super::runtime::{MessageInput, SessionUse, QUEUE_CONFLICT};
use super::super::tools::{ASK_USER_QUESTION, REQUEST_ACTION_CONFIRMATION};
use super::super::transcript::MessageNote;
use super::*;

fn note(kind: &str, content: &str) -> MessageNote {
    MessageNote {
        kind: kind.into(),
        content: content.into(),
    }
}

fn selection(text: &str) -> AttachmentInput {
    AttachmentInput::Selection(SelectionInput {
        text: text.into(),
        ..SelectionInput::default()
    })
}

fn message(text: &str, attachments: Vec<AttachmentInput>, notes: Vec<MessageNote>) -> MessageInput {
    MessageInput {
        text: text.into(),
        attachments,
        notes,
    }
}

fn waiting(harness: &Harness, id: &str) -> Value {
    eventually(|| harness.runtime.summary(id).unwrap().suspension.is_some());
    harness.runtime.summary(id).unwrap().suspension.unwrap()
}

fn stored(dir: &std::path::Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join("session.json")).unwrap()).unwrap()
}

/// Whether the call of the `park` tool has begun, whether it may end, and
/// what tells of a change of either.
type Parking = Arc<(Mutex<(bool, bool)>, Condvar)>;

/// A tool that runs until the test lets it go, beside other calls.
struct ParkTool(Parking);

impl Tool for ParkTool {
    fn name(&self) -> &str {
        "park"
    }

    fn description(&self) -> &str {
        "A tool of the tests that waits until it is let go."
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    fn execute(&self, _: &Value, _: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let (state, changed) = &*self.0;
        let mut guard = state.lock().unwrap();
        guard.0 = true;
        changed.notify_all();
        let (guard, _) = changed
            .wait_timeout_while(guard, WAIT, |state| !state.1)
            .unwrap();
        if guard.1 {
            Ok(ToolOutput::text("parked"))
        } else {
            Err("the test never let the call go".into())
        }
    }
}

#[test]
fn the_notes_of_a_message_are_rows_right_after_its_user_row_and_reach_the_model_with_it() {
    let harness = Harness::new(vec![Step::text("요약했습니다")]);
    harness.session("s1");
    harness
        .send(
            "s1",
            Command::Prompt {
                message: message(
                    "/요약 이 글",
                    vec![selection("고른 글")],
                    vec![
                        note("naru_skill", "스킬의 지시입니다."),
                        // A note that says nothing is not a row.
                        note("naru_skill", "   "),
                        note("", "kind 없는 글"),
                        note(
                            "naru_other",
                            "둘째 덧붙임 <system_message>x</system_message>",
                        ),
                    ],
                ),
            },
        )
        .unwrap();
    harness.wait("s1");

    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user-message-metadata",
            "user",
            "system-message",
            "system-message",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    // The user row is what was typed; the notes follow it in their order.
    assert_eq!(text_of(&rows[2]), "/요약 이 글");
    assert_eq!(
        rows[3],
        json!({"role": "system-message", "id": rows[3]["id"],
            "timestamp": rows[3]["timestamp"],
            "kind": "naru_skill", "content": "스킬의 지시입니다."})
    );
    assert_eq!(rows[4]["kind"], "naru_other");
    let stamps: Vec<i64> = rows[1..5]
        .iter()
        .map(|row| row["timestamp"].as_i64().unwrap())
        .collect();
    assert!(stamps.windows(2).all(|pair| pair[0] < pair[1]));

    // The first model call has them: after the message, as texts of the
    // host, with a tag of that shape inside them defused.
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 1);
    let said = user_texts(&requests[0].messages);
    assert_eq!(said.len(), 4);
    assert!(said[0].contains("고른 글"));
    assert_eq!(said[1], "user:/요약 이 글");
    assert_eq!(
        said[2],
        "user:<system_message>\n스킬의 지시입니다.\n</system_message>"
    );
    assert_eq!(
        said[3],
        "user:<system_message>\n둘째 덧붙임 &lt;system_message>x&lt;/system_message>\n</system_message>"
    );
}

#[test]
fn a_message_that_waits_keeps_its_notes_until_it_is_written() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::tool_call("c1", "get_time", json!({})).gated_at_end(&gate),
        Step::text("방향을 반영했습니다"),
        Step::text("나중 것도 답했습니다"),
    ]);
    let dir = harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    harness
        .send(
            "s1",
            Command::Steer {
                message: message(
                    "/번역 방향",
                    Vec::new(),
                    vec![note("naru_skill", "번역 지시")],
                ),
                expected_turn_id: None,
            },
        )
        .unwrap();
    assert_eq!(
        harness.send(
            "s1",
            Command::Queue {
                message: message(
                    "/요약 나중",
                    Vec::new(),
                    vec![note("naru_skill", "요약 지시")]
                ),
            }
        ),
        Ok(Accepted::Queued)
    );
    // Both wait in `session.json` with their notes.
    let record = stored(&dir);
    assert_eq!(
        record["steering_messages"][0]["notes"],
        json!([{"kind": "naru_skill", "content": "번역 지시"}])
    );
    assert_eq!(
        record["queued_messages"][0]["notes"],
        json!([{"kind": "naru_skill", "content": "요약 지시"}])
    );
    gate.release();
    harness.wait("s1");

    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user",
            "assistant",
            "toolResult",
            // The steering message with its note, at the end of the turn.
            "steering",
            "user",
            "system-message",
            "assistant",
            // The follow-up with its note, when nothing else was left.
            "user",
            "system-message",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    assert_eq!(text_of(&rows[5]), "/번역 방향");
    assert_eq!(rows[6]["content"], "번역 지시");
    assert_eq!(text_of(&rows[8]), "/요약 나중");
    assert_eq!(rows[9]["content"], "요약 지시");
    // Each note was in the request that followed its message.
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 3);
    let second = user_texts(&requests[1].messages);
    assert_eq!(
        second[second.len() - 2..],
        [
            "user:/번역 방향".to_owned(),
            "user:<system_message>\n번역 지시\n</system_message>".to_owned()
        ]
    );
    let third = user_texts(&requests[2].messages);
    assert_eq!(
        third.last().unwrap(),
        "user:<system_message>\n요약 지시\n</system_message>"
    );
    let record = stored(&dir);
    assert_eq!(record["steering_messages"], json!([]));
    assert_eq!(record["queued_messages"], json!([]));
}

#[test]
fn a_waiting_message_is_taken_out_or_gets_another_text_and_one_that_was_sent_is_a_conflict() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("처음 답").gated_at_end(&gate),
        Step::text("고친 것에 답함"),
        Step::text("셋째에 답함"),
    ]);
    let dir = harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    let queue = |message: MessageInput| {
        assert_eq!(
            harness.send("s1", Command::Queue { message }),
            Ok(Accepted::Queued)
        );
    };
    queue(message(
        "/요약 첫째",
        vec![selection("붙인 글")],
        vec![note("naru_skill", "요약 지시")],
    ));
    queue("둘째".into());
    queue("셋째".into());
    let queued = || harness.runtime.summary("s1").unwrap().queued;
    let stamps: Vec<i64> = queued().iter().map(|item| item.timestamp).collect();
    assert_eq!(stamps.len(), 3);

    // A text that is empty once it is trimmed is refused, and so is a
    // message nobody knows.
    assert!(matches!(
        harness
            .runtime
            .update_queued("s1", stamps[0], "  \n ", Vec::new()),
        Err(RuntimeError::Invalid(_))
    ));
    assert_eq!(
        harness
            .runtime
            .update_queued("s1", 1, "없는 것", Vec::new()),
        Err(RuntimeError::QueueConflict)
    );
    assert_eq!(
        harness.runtime.remove_queued("s1", 1),
        Err(RuntimeError::QueueConflict)
    );
    assert_eq!(RuntimeError::QueueConflict.to_string(), QUEUE_CONFLICT);
    assert_eq!(queued().len(), 3);

    // Another text: the place and what is attached stay, the notes are
    // those of the new text.
    harness
        .runtime
        .update_queued(
            "s1",
            stamps[0],
            "  /번역 고친 첫째  ",
            vec![note("naru_skill", "번역 지시")],
        )
        .unwrap();
    let now = queued();
    assert_eq!(now[0].timestamp, stamps[0]);
    assert_eq!(now[0].text, "/번역 고친 첫째");
    assert_eq!(now[0].attachments.len(), 1);
    let record = stored(&dir);
    assert_eq!(
        record["queued_messages"][0]["notes"],
        json!([{"kind": "naru_skill", "content": "번역 지시"}])
    );
    assert_eq!(
        record["queued_messages"][0]["attachments"][0]["text"],
        "붙인 글"
    );
    // Taken out: it is never sent.
    harness.runtime.remove_queued("s1", stamps[1]).unwrap();
    assert_eq!(
        queued()
            .iter()
            .map(|item| item.text.clone())
            .collect::<Vec<_>>(),
        ["/번역 고친 첫째", "셋째"]
    );
    assert_eq!(stored(&dir)["queued_messages"].as_array().unwrap().len(), 2);

    gate.release();
    harness.wait("s1");
    let rows = harness.rows("s1");
    let users: Vec<String> = rows
        .iter()
        .filter(|row| row["role"] == "user")
        .map(text_of)
        .collect();
    assert_eq!(users, ["시작", "/번역 고친 첫째", "셋째"]);
    // The changed message went out with what was attached and its note.
    let changed = rows
        .iter()
        .position(|row| text_of(row) == "/번역 고친 첫째")
        .unwrap();
    assert_eq!(rows[changed - 1]["role"], "user-message-metadata");
    assert_eq!(rows[changed + 1]["content"], "번역 지시");
    assert!(queued().is_empty());
    // What was sent cannot be changed or taken out any more.
    assert_eq!(
        harness
            .runtime
            .update_queued("s1", stamps[0], "늦은 고침", Vec::new()),
        Err(RuntimeError::QueueConflict)
    );
    assert_eq!(
        harness.runtime.remove_queued("s1", stamps[2]),
        Err(RuntimeError::QueueConflict)
    );
}

#[test]
fn the_session_of_a_routine_has_its_rules_and_no_tool_that_asks_and_a_question_is_a_refusal() {
    let root = TestDir::new();
    let outside = root.path().join("elsewhere").join("out.txt");
    let harness = Harness::at(
        root,
        vec![
            Step::tool_calls(vec![
                // A tool the rules of the session refuse.
                ("c1", "track", json!({"name": "blocked"})),
                // Outside of the folders: guard mode would ask.
                (
                    "c2",
                    "write_file",
                    json!({"file_path": outside.to_string_lossy(), "content": "x"}),
                ),
                ("c3", "get_time", json!({})),
            ]),
            Step::text("끝"),
        ],
        |_| {},
    );
    let mut permission = PermissionConfig::default();
    permission.rules.deny = vec![
        Rule::Browser {
            action: Some(BrowserAction::Modify),
            url: None,
        },
        Rule::tool("track"),
    ];
    let dir = harness
        .runtime
        .create_session(NewSession {
            id: "r1".into(),
            project_id: None,
            model: model(),
            permission_mode: Some(PermissionMode::Guard),
            final_confirm: true,
            routine_id: Some("r_0123".into()),
            permission: permission.clone(),
        })
        .unwrap()
        .dir;
    let record = stored(&dir);
    assert_eq!(record["routine_id"], "r_0123");
    assert_eq!(
        record["permission"]["rules"]["deny"],
        json!([{"type": "browser", "action": "modify"}, {"type": "tool", "name": "track"}])
    );

    harness.run("r1", "루틴의 질문");
    // Neither of the tools that ask is registered, final confirmation or not.
    let request = &harness.provider.requests()[0];
    for name in [ASK_USER_QUESTION, REQUEST_ACTION_CONFIRMATION] {
        assert!(
            !request.tools.iter().any(|tool| tool.name == name),
            "{name}"
        );
    }
    assert!(!request.system_session.contains("<final_confirm>"));
    // Nothing waited: the rule refused one call, the question of the
    // other was a refusal by policy, and the third ran.
    assert_eq!(harness.status("r1"), SessionStatus::Idle);
    let done = results(&harness.rows("r1"));
    assert_eq!(
        done[0],
        (
            "c1".to_owned(),
            true,
            "Permission denied: tool 'track' usage is blocked by rule".to_owned()
        )
    );
    assert_eq!(
        done[1],
        (
            "c2".to_owned(),
            true,
            format!(
                "Permission denied: write access to {} is blocked by policy",
                outside.display()
            )
        )
    );
    assert_eq!((done[2].0.as_str(), done[2].1), ("c3", false));
    assert!(!outside.exists());
    assert!(harness.probe.log().is_empty());
    assert_eq!(stored(&dir)["suspension"], Value::Null);

    // The rules and the routine stay with the session.
    let harness = harness.restart(vec![
        Step::tool_call("c4", "track", json!({"name": "again"})),
        Step::text("끝"),
    ]);
    harness.run("r1", "또");
    assert!(results(&harness.rows("r1"))
        .iter()
        .any(|(id, failed, text)| id == "c4" && *failed && text.ends_with("blocked by rule")));
    assert_eq!(stored(&dir)["routine_id"], "r_0123");
}

#[test]
fn the_overview_lists_every_session_from_memory_or_from_session_json_alone() {
    let root = TestDir::new();
    let outside = root.path().join("elsewhere").join("out.txt");
    let gate = Gate::new();
    let harness = Harness::at(
        root,
        vec![
            Step::text("안녕하세요"),
            Step::tool_call(
                "c1",
                "write_file",
                json!({"file_path": outside.to_string_lossy(), "content": "x"}),
            ),
            Step::text("오래 걸리는 답").gated_at_end(&gate),
        ],
        |_| {},
    );
    assert!(harness.runtime.overview().is_empty());
    harness.session("a-idle");
    let waits = harness.session("b-waits");
    harness.session("c-runs");
    harness.run("a-idle", "인사");
    harness.prompt("b-waits", "밖에 써 줘");
    let asked = waiting(&harness, "b-waits");
    harness.prompt("c-runs", "오래");
    gate.wait_reached();

    let overview = harness.runtime.overview();
    assert_eq!(
        overview
            .iter()
            .map(|session| (session.id.as_str(), session.status))
            .collect::<Vec<_>>(),
        [
            ("a-idle", SessionStatus::Idle),
            ("b-waits", SessionStatus::Suspended),
            ("c-runs", SessionStatus::Running),
        ]
    );
    assert_eq!(overview[0].suspension, None);
    assert_eq!(overview[1].suspension, Some(asked.clone()));
    assert_eq!(overview[2].routine_id, None);
    assert!(overview.iter().all(|session| session.updated_at_ms > 0));
    let stored_at = stored(&waits)["updated_at_ms"].as_i64().unwrap();
    assert_eq!(overview[1].updated_at_ms, stored_at);

    // The application closes: the run is stopped, the question stays.
    let harness = harness.restart(vec![Step::text("다시")]);
    // Nothing is in memory, and nothing is read but `session.json`.
    assert!(harness.runtime.waiting().is_empty());
    let overview = harness.runtime.overview();
    assert_eq!(
        overview
            .iter()
            .map(|session| (session.id.as_str(), session.status))
            .collect::<Vec<_>>(),
        [
            ("a-idle", SessionStatus::Idle),
            ("b-waits", SessionStatus::Suspended),
            ("c-runs", SessionStatus::Interrupted),
        ]
    );
    assert_eq!(overview[1].suspension, Some(asked));
    assert_eq!(overview[1].updated_at_ms, stored_at);
    assert!(harness.runtime.waiting().is_empty());
    for id in ["a-idle", "b-waits", "c-runs"] {
        assert_eq!(harness.runtime.transcript_mark(id), None, "{id}");
    }

    // A session that is read and changes is shown as it is in memory; one
    // that is deleted leaves the list.
    harness.run("a-idle", "또");
    harness.send("b-waits", Command::Interrupt).unwrap();
    harness.runtime.delete_session("c-runs", None).unwrap();
    let overview = harness.runtime.overview();
    assert_eq!(
        overview
            .iter()
            .map(|session| (session.id.as_str(), session.status))
            .collect::<Vec<_>>(),
        [
            ("a-idle", SessionStatus::Idle),
            ("b-waits", SessionStatus::Interrupted),
        ]
    );
    assert_eq!(overview[1].suspension, None);
    assert!(harness.runtime.transcript_mark("a-idle").is_some());
}

#[test]
fn a_session_that_was_running_when_the_process_died_is_interrupted_in_the_overview() {
    let harness = Harness::new(vec![Step::text("안녕하세요")]);
    let dir = harness.session("s1");
    harness.run("s1", "인사");
    // The process dies in the middle of a run: `session.json` still says
    // `running`. Another folder is no session at all.
    let Harness { root, runtime, .. } = harness;
    drop(runtime);
    let mut record = stored(&dir);
    record["status"] = json!("running");
    let at = record["updated_at_ms"].clone();
    fs::write(dir.join("session.json"), record.to_string()).unwrap();
    let sessions = dir.parent().unwrap();
    fs::create_dir_all(sessions.join("2026-11-15_broken")).unwrap();
    fs::write(sessions.join("2026-11-15_broken").join("session.json"), "{").unwrap();
    fs::create_dir_all(sessions.join("not a session")).unwrap();

    let harness = Harness::at(root, Vec::new(), |_| {});
    let overview = harness.runtime.overview();
    assert_eq!(overview.len(), 1);
    assert_eq!(overview[0].id, "s1");
    assert_eq!(overview[0].status, SessionStatus::Interrupted);
    // The time is the stored one, and the file was not rewritten.
    assert_eq!(json!(overview[0].updated_at_ms), at);
    assert_eq!(stored(&dir)["status"], "running");
}

#[test]
fn the_use_of_a_session_and_the_messages_that_wait_are_told_whether_it_was_read_or_not() {
    let stop = Gate::new();
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("답"),
        Step::text("답"),
        Step::text("둘째 답"),
        Step::text("끊길 답").gated_at_end(&stop),
        Step::text("이어서 답"),
        Step::text("오래 걸리는 답").gated_at_end(&gate),
    ]);
    let used = |messages, turns| Ok(SessionUse { messages, turns });
    let waiting = |harness: &Harness, id: &str| {
        let overview = harness.runtime.overview();
        overview
            .iter()
            .find(|session| session.id == id)
            .map(|session| session.waiting)
    };
    for id in ["once", "twice", "again", "busy"] {
        harness.session(id);
    }
    // Nothing was sent yet.
    assert_eq!(harness.runtime.session_use("once", None), used(0, 0));
    harness.run("once", "질문");
    harness.run("twice", "질문");
    harness.run("twice", "또 질문");
    // A run that was stopped and told to go on: no message, another turn.
    harness.prompt("again", "질문");
    stop.wait_reached();
    harness.send("again", Command::Interrupt).unwrap();
    harness.wait("again");
    harness.send("again", Command::Continue).unwrap();
    harness.wait("again");
    harness.prompt("busy", "오래");
    gate.wait_reached();
    // A message that waits is no row yet, whichever way it waits.
    harness
        .send(
            "busy",
            Command::Queue {
                message: "끝나면".into(),
            },
        )
        .unwrap();
    harness
        .send(
            "busy",
            Command::Steer {
                message: "지금".into(),
                expected_turn_id: None,
            },
        )
        .unwrap();
    let told = |harness: &Harness| {
        ["once", "twice", "again", "busy"]
            .map(|id| (harness.runtime.session_use(id, None), waiting(harness, id)))
    };
    let expected = [
        (used(1, 1), Some(0)),
        (used(2, 2), Some(0)),
        (used(1, 2), Some(0)),
        (used(1, 1), Some(2)),
    ];
    assert_eq!(told(&harness), expected);
    assert_eq!(
        harness.runtime.session_use("nobody", None),
        Err(RuntimeError::NotFound)
    );

    // After a restart the same is read from the files alone, and no
    // session is read for it. The messages that waited still wait.
    let harness = harness.restart(vec![Step::text("셋째 답")]);
    assert_eq!(told(&harness), expected);
    // A folder name that is not this session's is not followed.
    for folder in ["2026-11-13_once", "2026-11-13_twice"] {
        assert_eq!(
            harness.runtime.session_use("twice", Some(folder)),
            used(2, 2)
        );
    }
    for id in ["once", "twice", "again", "busy"] {
        assert_eq!(harness.runtime.transcript_mark(id), None, "{id}");
    }
    // Once a session is read, what is in memory counts.
    harness.run("once", "또 질문");
    assert_eq!(harness.runtime.session_use("once", None), used(2, 2));
    assert_eq!(harness.runtime.session_use("twice", None), used(2, 2));
}

#[test]
fn the_search_text_of_a_session_is_what_the_user_and_the_model_wrote() {
    let harness = Harness::new(vec![
        Step::content(vec![
            AssistantContent::Thinking {
                thinking: "생각은 찾지 않는다 HIDDEN".into(),
            },
            AssistantContent::ToolCall {
                id: "c1".into(),
                name: "track".into(),
                arguments: json!({"name": "ToolArgument"}),
            },
        ]),
        Step::text("고래는 포유류입니다. Whales Are MAMMALS."),
        Step::text("둘째 답: 문어"),
    ]);
    harness.session("s1");
    harness.session("s2");
    assert_eq!(harness.runtime.search_text("s1", None).unwrap(), "");
    harness
        .send(
            "s1",
            Command::Prompt {
                message: message(
                    "고래는 무엇인가요? WHAT",
                    Vec::new(),
                    vec![note("k", "덧붙임 NOTE")],
                ),
            },
        )
        .unwrap();
    harness.wait("s1");
    let text = harness.runtime.search_text("s1", None).unwrap();
    assert_eq!(
        text,
        "고래는 무엇인가요? what\n고래는 포유류입니다. whales are mammals.\n"
    );
    let first = harness.runtime.transcript_mark("s1").unwrap();
    let first_turn = harness.runtime.active_turn_mark("s1").unwrap();
    // More rows: both marks move across turns.
    harness.run("s1", "문어는?");
    assert!(harness.runtime.transcript_mark("s1").unwrap() > first);
    assert!(harness.runtime.active_turn_mark("s1").unwrap() > first_turn);
    assert!(harness
        .runtime
        .search_text("s1", None)
        .unwrap()
        .ends_with("문어는?\n둘째 답: 문어\n"));
    assert_eq!(harness.runtime.search_text("s2", None).unwrap(), "");
    assert_eq!(
        harness.runtime.search_text("nobody", None),
        Err(RuntimeError::NotFound)
    );

    // A session that was not read is searched without being read.
    let harness = harness.restart(Vec::new());
    assert_eq!(harness.runtime.search_text("s1", None).unwrap(), {
        let mut all = text.clone();
        all.push_str("문어는?\n둘째 답: 문어\n");
        all
    });
    assert_eq!(harness.runtime.transcript_mark("s1"), None);
}

#[test]
fn a_result_is_a_row_as_soon_as_it_is_finished_and_the_calls_before_it_are_written() {
    let parking: Parking = Arc::new((Mutex::new((false, false)), Condvar::new()));
    let park: Arc<dyn Tool> = Arc::new(ParkTool(Arc::clone(&parking)));
    let harness = Harness::at(
        TestDir::new(),
        vec![
            Step::tool_calls(vec![
                ("c1", "track", json!({"name": "first"})),
                ("c2", "park", json!({})),
                ("c3", "track", json!({"name": "third"})),
            ]),
            Step::text("끝"),
        ],
        move |options| options.extra_tools.push(park),
    );
    let dir = harness.session("s1");
    harness.prompt("s1", "셋 다 해 줘");
    let turn_mark_start = harness.runtime.active_turn_mark("s1").unwrap();
    {
        let (state, changed) = &*parking;
        let guard = state.lock().unwrap();
        let (guard, _) = changed
            .wait_timeout_while(guard, WAIT, |state| !state.0)
            .unwrap();
        assert!(guard.0, "the parked call never began");
    }
    assert!(harness.probe.wait_for("end first"));
    assert!(harness.probe.wait_for("end third"));
    // The three ran at the same time. The first is finished and nothing is
    // before it: its row is there while the second still runs. The third
    // is finished too, but its row waits for the second.
    eventually(|| !results(&harness.rows("s1")).is_empty());
    assert_eq!(
        harness.runtime.active_turn_mark("s1").unwrap(),
        turn_mark_start,
        "active_turn_mark must stay constant when mid-turn ToolResult rows are appended"
    );
    let finished = [("c1".to_owned(), false, "ran first".to_owned())];
    assert_eq!(results(&harness.rows("s1")), finished);
    assert_eq!(harness.status("s1"), SessionStatus::Running);
    // It is in the file, not only in memory.
    let on_disk = fs::read_to_string(dir.join("messages.jsonl")).unwrap();
    assert!(on_disk.contains("\"toolCallId\":\"c1\""));
    assert!(!on_disk.contains("\"toolCallId\":\"c3\""));

    parking.0.lock().unwrap().1 = true;
    parking.1.notify_all();
    harness.wait("s1");
    // In the order of the calls, whatever order they ended in.
    assert_eq!(
        results(&harness.rows("s1")),
        [
            finished[0].clone(),
            ("c2".to_owned(), false, "parked".to_owned()),
            ("c3".to_owned(), false, "ran third".to_owned()),
        ]
    );
    let names = harness.event_names();
    let ends = names.iter().filter(|name| **name == "tool_execution_end");
    assert_eq!(ends.count(), 3);
    assert_eq!(harness.provider.requests().len(), 2);
}

#[test]
fn a_finished_result_survives_when_the_application_closes_while_a_later_call_asks_the_user() {
    let question = json!({"questions": [{"question": "어느 쪽으로 할까요?", "header": "방향",
        "options": [{"label": "왼쪽", "description": ""}, {"label": "오른쪽", "description": ""}]}]});
    let harness = Harness::new(vec![Step::tool_calls(vec![
        (
            "c1",
            "write_file",
            json!({"file_path": "artifacts/before.txt", "content": "쓴 것"}),
        ),
        ("c2", ASK_USER_QUESTION, question),
        ("c3", "track", json!({"name": "after"})),
    ])]);
    let dir = harness.session("s1");
    harness.prompt("s1", "쓰고 물어봐");
    let asked = waiting(&harness, "s1");
    assert_eq!(asked["tool_call_id"], "c2");
    // The write before the question is done and is a row.
    assert_eq!(
        fs::read_to_string(dir.join("artifacts").join("before.txt")).unwrap(),
        "쓴 것"
    );
    let before = results(&harness.rows("s1"));
    assert_eq!(before.len(), 1);
    assert_eq!((before[0].0.as_str(), before[0].1), ("c1", false));

    // The application closes while the question is open.
    let harness = harness.restart(vec![Step::text("알겠습니다")]);
    assert_eq!(harness.status("s1"), SessionStatus::Suspended);
    // The result of the write is still there: the model will not be told
    // that nobody knows whether it ran.
    assert_eq!(results(&harness.rows("s1")), before);
    harness
        .runtime
        .resolve_suspension(
            "s1",
            asked["id"].as_str().unwrap(),
            &json!({"answers": [{"header": "방향", "answer": "왼쪽"}]}),
        )
        .unwrap();
    harness.wait("s1");
    let done = results(&harness.rows("s1"));
    assert_eq!(done.len(), 3);
    assert_eq!(done[0], before[0]);
    assert_eq!((done[1].0.as_str(), done[1].1), ("c2", false));
    assert!(done[1].2.contains("- 방향: 왼쪽"));
    // The call after the question never began.
    assert_eq!(
        done[2],
        ("c3".to_owned(), true, NO_RESULT_AFTER_RESTART.to_owned())
    );
    assert!(harness.probe.log().is_empty());
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    // The model was called once more and got the three results in order.
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 1);
    let results_given: Vec<&str> = requests[0]
        .messages
        .iter()
        .filter_map(|message| match message {
            ModelMessage::ToolResult { tool_call_id, .. } => Some(tool_call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(results_given, ["c1", "c2", "c3"]);
}
