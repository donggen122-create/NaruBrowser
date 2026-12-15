//! A run that goes on after the application was restarted
//! (docs/CEF_R9_SESSIONS.md, 5): what `shutdown` leaves, which calls are run
//! again, the limit of three, the setting and the limit of runs.

use super::super::gate::{NOT_RUN_AFTER_RESTART, RESUME_GIVEN_UP};
use super::super::settings::SettingsPatch;
use super::super::transcript;
use super::*;

/// The settings the host hands in for every session.
fn resume(harness: &Harness) -> Vec<String> {
    harness
        .runtime
        .resume_after_restart(&|_| Some(SessionSettings::default()))
}

fn stored(dir: &std::path::Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join(session::SESSION_FILE)).unwrap()).unwrap()
}

fn write_stored(dir: &std::path::Path, record: &Value) {
    fs::write(
        dir.join(session::SESSION_FILE),
        serde_json::to_vec(record).unwrap(),
    )
    .unwrap();
}

/// The rows as the file has them, as a screen would not be given them
/// before the session was read (reading it would end a `running` one).
fn on_disk(dir: &std::path::Path) -> Vec<Value> {
    fs::read_to_string(dir.join(transcript::FILE_NAME))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn disk_shape(dir: &std::path::Path) -> Vec<String> {
    shape(&on_disk(dir))
}

/// Waits until the model of the scripted provider was asked `count` times.
fn asked(harness: &Harness, count: usize) {
    eventually(|| harness.provider.requests().len() >= count);
}

fn suspended(harness: &Harness, id: &str) -> Value {
    eventually(|| harness.runtime.summary(id).unwrap().suspension.is_some());
    harness.runtime.summary(id).unwrap().suspension.unwrap()
}

#[test]
fn turn_token_budget_on_restart_accounts_for_the_recorded_tool_request() {
    let harness = Harness::new(vec![Step::tool_calls(vec![
        ("c1", "get_time", json!({})),
        ("c2", "hold", json!({})),
    ])
    .usage(Usage {
        total_tokens: Some(110),
        ..Usage::default()
    })]);
    harness
        .runtime
        .update_agent_settings(SettingsPatch {
            turn_token_budget: Some(std::num::NonZeroU32::new(100)),
            ..Default::default()
        })
        .unwrap();
    harness.session("s1");
    harness.prompt("s1", "질문");
    assert!(harness.probe.wait_for("start hold"));

    let harness = harness.restart(Vec::new());
    assert_eq!(resume(&harness), ["s1"]);
    harness.wait("s1");

    assert!(harness.provider.requests().is_empty());
    let rows = harness.rows("s1");
    let results = results(&rows);
    assert_eq!(results.len(), 2);
    assert_eq!((results[0].0.as_str(), results[0].1), ("c1", false));
    assert_eq!((results[1].0.as_str(), results[1].1), ("c2", true));
    let notice = &rows[rows.len() - 2];
    assert_eq!(notice["kind"], "turn_token_budget");
    assert!(notice["content"]
        .as_str()
        .unwrap()
        .contains("사용량은 110토큰"));
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn a_run_cut_during_the_model_call_is_found_running_and_goes_on_in_its_turn() {
    let gate = Gate::new();
    let harness = Harness::new(vec![Step::text("끊길 답").gated(&gate)]);
    let dir = harness.session("s1");
    harness.prompt("s1", "일해 줘");
    gate.wait_reached();

    // The window closes while the model is being asked.
    let harness = harness.restart(vec![Step::text("이어 쓴 답")]);
    assert_eq!(stored(&dir)["status"], "running");
    // Nothing was added: no half answer, no end of the turn.
    assert_eq!(disk_shape(&dir), ["turn-lifecycle:start", "user", "system"]);
    let turn_id = on_disk(&dir)[0]["turnId"].clone();

    assert_eq!(resume(&harness), ["s1"]);
    harness.wait("s1");
    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user",
            "turn-lifecycle:restarted",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    // The line for the screen belongs to the turn that was open, and the
    // model is not told of it.
    assert_eq!(rows[2]["turnId"], turn_id);
    assert_eq!(rows[4]["turnId"], turn_id);
    assert_eq!(rows[4]["status"], "idle");
    assert_eq!(
        user_texts(&harness.provider.requests()[0].messages),
        ["user:일해 줘"]
    );
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    let record = stored(&dir);
    assert_eq!(record["resume_attempts"], 0);
    assert_eq!(record["status"], "idle");
}

#[test]
fn calls_without_a_result_are_run_again_when_safe_and_get_an_error_when_not() {
    let harness = Harness::new(vec![Step::tool_calls(vec![
        ("c0", "get_time", json!({})),
        ("c1", "hold", json!({})),
        ("c2", "get_time", json!({})),
        ("c3", "track", json!({"name": "beside"})),
    ])]);
    let dir = harness.session("s1");
    harness.prompt("s1", "일해 줘");
    // The first call is done, the second is going on, the others did not
    // begin.
    assert!(harness.probe.wait_for("start hold"));
    eventually(|| {
        on_disk(&dir)
            .iter()
            .any(|row| row["role"] == "toolResult" && row["toolCallId"] == "c0")
    });

    let harness = harness.restart(vec![Step::text("다 봤습니다")]);
    assert_eq!(stored(&dir)["status"], "running");
    let before = on_disk(&dir);
    assert_eq!(
        shape(&before),
        [
            "turn-lifecycle:start",
            "user",
            "system",
            "assistant",
            "toolResult"
        ]
    );
    assert_eq!(resume(&harness), ["s1"]);
    harness.wait("s1");

    let rows = harness.rows("s1");
    let all = results(&rows);
    assert_eq!(
        all.iter()
            .map(|(id, error, _)| (id.as_str(), *error))
            .collect::<Vec<_>>(),
        [("c0", false), ("c1", true), ("c2", false), ("c3", true)]
    );
    // The result that was written is the one that stays: it was not made
    // twice.
    assert_eq!(all[0].2, text_of(&before[4]));
    assert_eq!(all[1].2, NOT_RUN_AFTER_RESTART);
    assert_eq!(all[3].2, NOT_RUN_AFTER_RESTART);
    // Nothing that is not safe was run.
    assert!(harness.probe.log().is_empty());
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user",
            "assistant",
            "toolResult",
            "turn-lifecycle:restarted",
            "toolResult",
            "toolResult",
            "toolResult",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    // The model goes on from the results.
    let sent = user_texts(&harness.provider.requests()[0].messages);
    assert_eq!(sent.len(), 6);
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn restart_finishes_the_refusals_for_tool_calls_at_the_output_limit() {
    let harness = Harness::new(vec![
        Step::tool_calls(vec![
            ("done", "get_time", json!({})),
            ("pending", "get_time", json!({})),
        ])
        .finish(FinishReason::Length),
        Step::text("done"),
    ]);
    let dir = harness.session("s1");
    harness.run("s1", "go");
    let expected = results(&on_disk(&dir));
    assert_eq!(expected.len(), 2);
    assert!(expected.iter().all(|(_, error, _)| *error));

    // Restore the crash boundary between the two tool-result rows.
    let harness = harness.restart(vec![Step::text("continued")]);
    let path = dir.join(transcript::FILE_NAME);
    let bytes = fs::read(&path).unwrap();
    let offset = transcript::scan(&bytes)
        .rows
        .into_iter()
        .find(|stored| matches!(&stored.row, transcript::Row::ToolResult(row) if row.tool_call_id == "pending"))
        .unwrap().id;
    fs::write(path, &bytes[..offset as usize]).unwrap();
    let mut record = stored(&dir);
    record["status"] = json!("running");
    write_stored(&dir, &record);

    assert_eq!(resume(&harness), ["s1"]);
    harness.wait("s1");
    assert_eq!(results(&harness.rows("s1")), expected);
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn the_text_of_the_result_that_says_nothing_is_known() {
    assert_eq!(
        NOT_RUN_AFTER_RESTART,
        "The app was restarted before this tool call reported a result. Whether it ran, partly \
         ran or never started is unknown: check the current state before you try it again."
    );
}

#[test]
fn a_call_whose_approval_was_answered_before_it_ran_is_run_with_that_answer() {
    let root = TestDir::new();
    let first = root.path().join("elsewhere").join("one.txt");
    let second = root.path().join("elsewhere").join("two.txt");
    let write =
        |path: &std::path::Path| json!({"file_path": path.to_string_lossy(), "content": "x"});
    let harness = Harness::at(
        root,
        vec![
            Step::tool_call("c1", "write_file", write(&first)),
            Step::tool_call("c2", "write_file", write(&second)),
        ],
        |_| {},
    );
    let one = harness.session("one");
    harness.prompt("one", "첫째");
    suspended(&harness, "one");
    harness.clock.advance(1_000);
    let two = harness.session("two");
    harness.prompt("two", "둘째");
    suspended(&harness, "two");

    // The application closes while both ask.
    let harness = harness.restart(vec![Step::text("첫째 끝"), Step::text("둘째 끝")]);
    assert_eq!(stored(&one)["status"], "suspended");
    assert_eq!(stored(&one)["suspension"]["pre_execution"], true);
    // A session that waits for an answer is left as it is.
    assert!(resume(&harness).is_empty());
    assert_eq!(stored(&one)["status"], "suspended");
    assert_eq!(stored(&two)["status"], "suspended");
    let harness = harness.restart(vec![Step::text("첫째 끝"), Step::text("둘째 끝")]);

    // The user had answered `one` when the application closed in the middle
    // of the run that followed; `two` had not got as far as an answer.
    let mut record = stored(&one);
    record["status"] = json!("running");
    record["suspension"]["response"] = json!({"verdict": "allow", "always": false});
    record["suspension"]["resolved_at_ms"] = json!(5);
    write_stored(&one, &record);
    let mut record = stored(&two);
    record["status"] = json!("running");
    record["suspension"] = Value::Null;
    write_stored(&two, &record);

    assert_eq!(resume(&harness), ["one", "two"]);
    harness.wait("one");
    harness.wait("two");
    assert_eq!(fs::read_to_string(&first).unwrap(), "x");
    assert!(!second.exists());
    let rows = harness.rows("one");
    assert_eq!(
        results(&rows)
            .iter()
            .map(|(_, error, _)| *error)
            .collect::<Vec<_>>(),
        [false]
    );
    // The stored answer was used: nothing asked again.
    assert!(!harness
        .events()
        .iter()
        .any(|event| matches!(event.kind, EventKind::SessionSuspended { .. })));
    assert_eq!(stored(&one)["suspension"], Value::Null);
    let rows = harness.rows("two");
    assert_eq!(
        results(&rows),
        [("c2".to_owned(), true, NOT_RUN_AFTER_RESTART.to_owned())]
    );
    assert_eq!(harness.status("one"), SessionStatus::Idle);
    assert_eq!(harness.status("two"), SessionStatus::Idle);
}

#[test]
fn restart_does_not_pick_up_a_call_from_a_previous_question() {
    let call = json!({"role":"assistant","timestamp":2,"provider":"scripted","model":"m",
        "stopReason":"toolUse","content":[{"type":"toolCall","id":"old","name":"get_time","arguments":{}}]});
    for boundary in [
        json!({"role":"user","timestamp":3,"content":[{"type":"text","text":"new"}]}),
        json!({"role":"turn-lifecycle","timestamp":3,"event":"start","turnId":"new","runId":"run"}),
        json!({"role":"turn-lifecycle","timestamp":3,"event":"end","turnId":"old","runId":"run"}),
    ] {
        let rows = transcript::scan(format!("{call}\n{boundary}\n").as_bytes()).rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(
            super::super::runtime::pending_calls(&rows[..1]).calls.len(),
            1
        );
        assert!(super::super::runtime::pending_calls(&rows).calls.is_empty());
    }
}

#[test]
fn duplicate_tool_ids_never_execute_on_arrival_or_after_restart() {
    let harness = Harness::new(vec![Step::tool_calls(vec![
        ("same", "track", json!({"name":"first"})),
        ("same", "track", json!({"name":"second"})),
    ])]);
    let dir = harness.session("s1");
    harness.run("s1", "go");
    assert_eq!(harness.status("s1"), SessionStatus::Errored);
    assert!(harness.probe.log().is_empty());

    // Restore a transcript written by a version that accepted these IDs.
    let harness = harness.restart(vec![]);
    let rows = on_disk(&dir);
    let mut old = String::new();
    for mut row in rows {
        if row["role"] == "turn-lifecycle" && row["event"] == "end" {
            break;
        }
        if row["role"] == "assistant" {
            row["stopReason"] = json!("toolUse");
            row.as_object_mut().unwrap().remove("errorMessage");
        }
        old.push_str(&row.to_string());
        old.push('\n');
    }
    fs::write(dir.join(transcript::FILE_NAME), old).unwrap();
    let mut record = stored(&dir);
    record["status"] = json!("running");
    write_stored(&dir, &record);
    assert_eq!(resume(&harness), ["s1"]);
    harness.wait("s1");
    assert_eq!(harness.status("s1"), SessionStatus::Errored);
    assert!(harness.probe.log().is_empty());
    assert!(harness.provider.requests().is_empty());
}

#[test]
fn restored_denial_survives_relaxed_permissions_before_or_after_answer_commit() {
    for already_answered in [false, true] {
        let root = TestDir::new();
        let target = root.path().join("elsewhere").join("denied.txt");
        let harness = Harness::at(
            root,
            vec![Step::tool_call(
                "write",
                "write_file",
                json!({"file_path":target,"content":"must not write"}),
            )],
            |_| {},
        );
        let dir = harness.session("s1");
        harness.prompt("s1", "write");
        let wait = suspended(&harness, "s1");
        let harness = harness.restart(vec![Step::text("ok")]);
        let mut record = stored(&dir);
        record["permission_mode"] = json!("full-access");
        if already_answered {
            record["suspension"]["response"] = json!({"verdict":"deny","always":false});
            record["suspension"]["resolved_at_ms"] = json!(1);
            record["status"] = json!("running");
        }
        write_stored(&dir, &record);
        if already_answered {
            assert_eq!(resume(&harness), ["s1"]);
        } else {
            harness
                .runtime
                .resolve_suspension(
                    "s1",
                    wait["id"].as_str().unwrap(),
                    &json!({"verdict":"deny"}),
                )
                .unwrap();
        }
        harness.wait("s1");
        assert!(!target.exists());
        let done = results(&harness.rows("s1"));
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].0, "write");
        assert!(done[0].1 && done[0].2.contains("blocked by user"));
        assert_eq!(harness.status("s1"), SessionStatus::Idle);
        assert_eq!(harness.provider.requests().len(), 1);
    }
}

#[test]
fn stale_saved_approval_cannot_remember_a_grant_or_start_work() {
    let root = TestDir::new();
    let target = root.path().join("elsewhere").join("stale.txt");
    let harness = Harness::at(
        root,
        vec![Step::tool_call(
            "write",
            "write_file",
            json!({"file_path":target,"content":"must not write"}),
        )],
        |_| {},
    );
    let dir = harness.session("s1");
    harness.prompt("s1", "write");
    let wait = suspended(&harness, "s1");
    let harness = harness.restart(vec![]);
    let mut record = stored(&dir);
    record["suspension"]["assistant_row"] = json!(u64::MAX);
    write_stored(&dir, &record);
    assert_eq!(
        harness.runtime.resolve_suspension(
            "s1",
            wait["id"].as_str().unwrap(),
            &json!({"verdict":"allow","always":true})
        ),
        Err(RuntimeError::NotWaiting)
    );
    let after = stored(&dir);
    assert_eq!(after["permission"], record["permission"]);
    assert_eq!(after["suspension"], record["suspension"]);
    assert!(!target.exists());
    assert!(harness.provider.requests().is_empty());
}

#[test]
fn mismatched_or_duplicate_saved_receipts_never_make_a_call_replayable() {
    let call = json!({"role":"assistant","timestamp":1,"provider":"scripted","model":"m",
        "stopReason":"toolUse","content":[{"type":"toolCall","id":"a","name":"write_file","arguments":{}}]});
    let receipt = |id, name| {
        json!({"role":"toolResult","timestamp":2,"toolCallId":id,"toolName":name,
        "content":[{"type":"text","text":"done"}],"isError":false})
    };
    for tail in [
        vec![receipt("a", "other")],
        vec![receipt("other", "write_file")],
        vec![receipt("a", "write_file"), receipt("a", "write_file")],
    ] {
        let wire = std::iter::once(&call)
            .chain(tail.iter())
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let rows = transcript::scan(wire.as_bytes()).rows;
        assert_eq!(rows.len(), 1 + tail.len());
        let pending = super::super::runtime::pending_calls(&rows);
        assert!(pending.ambiguous_ids);
        assert!(pending.calls.is_empty());
    }
}

#[test]
fn restart_never_repeats_an_approved_write_with_an_unrecorded_result() {
    for legacy_answer in [false, true] {
        let root = TestDir::new();
        let target = root.path().join("elsewhere").join("receipt.txt");
        let gate = Gate::new();
        let harness = Harness::at(
            root,
            vec![
                Step::tool_call(
                    "write",
                    "write_file",
                    json!({"file_path": target, "content": "original"}),
                ),
                Step::text("done").gated(&gate),
            ],
            |_| {},
        );
        let dir = harness.session("s1");
        harness.prompt("s1", "write");
        let approval = suspended(&harness, "s1");
        harness
            .runtime
            .resolve_suspension(
                "s1",
                approval["id"].as_str().unwrap(),
                &json!({"verdict":"allow","always":false}),
            )
            .unwrap();
        gate.wait_reached();
        assert_eq!(fs::read_to_string(&target).unwrap(), "original");
        let harness = harness.restart(vec![Step::text("continued")]);
        let mut record = stored(&dir);
        assert_ne!(record["suspension"]["pre_execution"], true);
        assert!(record["suspension"]["assistant_row"].is_u64());
        if legacy_answer {
            // Older versions kept the approval but recorded no dispatch boundary.
            record["suspension"]
                .as_object_mut()
                .unwrap()
                .remove("assistant_row");
            record["suspension"]["pre_execution"] = json!(true);
            write_stored(&dir, &record);
        }
        let path = dir.join(transcript::FILE_NAME);
        let bytes = fs::read(&path).unwrap();
        let end = transcript::scan(&bytes)
            .rows
            .into_iter()
            .find(|stored| matches!(&stored.row, transcript::Row::ToolResult(_)))
            .unwrap()
            .id;
        fs::write(path, &bytes[..end as usize]).unwrap();
        fs::write(&target, "newer user edit").unwrap();
        assert_eq!(resume(&harness), ["s1"]);
        harness.wait("s1");
        assert_eq!(fs::read_to_string(&target).unwrap(), "newer user edit");
        assert_eq!(
            results(&harness.rows("s1")),
            [("write".to_owned(), true, NOT_RUN_AFTER_RESTART.to_owned())]
        );
    }
}

#[test]
fn a_finished_answer_without_the_end_of_its_turn_is_closed_and_the_queue_goes_on() {
    let harness = Harness::new(vec![Step::text("다 한 답")]);
    let dir = harness.session("s1");
    harness.run("s1", "go");
    let harness = harness.restart(vec![Step::text("다음 답")]);
    // As if the application had closed between the answer and the end of
    // its turn, with a message waiting.
    let path = dir.join(transcript::FILE_NAME);
    let text = fs::read_to_string(&path).unwrap();
    let kept: Vec<&str> = text.lines().collect();
    let kept = &kept[..kept.len() - 1];
    fs::write(&path, format!("{}\n", kept.join("\n"))).unwrap();
    let mut record = stored(&dir);
    record["status"] = json!("running");
    record["queued_messages"] = json!([{"timestamp": 9_999_999_999_999_i64,
        "content": [{"type": "text", "text": "다음 질문"}]}]);
    write_stored(&dir, &record);

    assert_eq!(resume(&harness), ["s1"]);
    harness.wait("s1");
    // The model was asked once, for the message that waited: the answer it
    // had given was complete.
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        user_texts(&requests[0].messages),
        ["user:go", "assistant", "user:다음 질문"]
    );
    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user",
            "assistant",
            "turn-lifecycle:restarted",
            "user",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    assert!(session::load(&dir).unwrap().queued_messages.is_empty());
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn the_waiting_messages_are_used_by_the_run_that_goes_on() {
    let gate = Gate::new();
    let harness = Harness::new(vec![Step::text("끊길 답").gated(&gate)]);
    let dir = harness.session("s1");
    harness.prompt("s1", "go");
    gate.wait_reached();
    assert_eq!(
        harness.send(
            "s1",
            Command::Queue {
                message: "나중에".into()
            }
        ),
        Ok(Accepted::Queued)
    );
    assert!(matches!(
        harness.send(
            "s1",
            Command::Steer {
                message: "방향을 바꿔".into(),
                expected_turn_id: None
            }
        ),
        Ok(Accepted::Steered { .. })
    ));

    let harness = harness.restart(vec![Step::text("첫 답"), Step::text("둘째 답")]);
    let record = stored(&dir);
    assert_eq!(record["status"], "running");
    assert_eq!(record["queued_messages"].as_array().unwrap().len(), 1);
    assert_eq!(record["steering_messages"].as_array().unwrap().len(), 1);

    assert_eq!(resume(&harness), ["s1"]);
    harness.wait("s1");
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    // The steering message is in the first request, the queued one waits
    // for the end of the answer.
    let first = user_texts(&requests[0].messages);
    assert!(
        first.iter().any(|text| text.contains("방향을 바꿔")),
        "{first:?}"
    );
    assert!(
        !first.iter().any(|text| text.contains("나중에")),
        "{first:?}"
    );
    let second = user_texts(&requests[1].messages);
    assert!(second.last().unwrap().contains("나중에"), "{second:?}");
    let record = session::load(&dir).unwrap();
    assert!(record.queued_messages.is_empty() && record.steering_messages.is_empty());
    // Each message is a row once.
    let rows = harness.rows("s1");
    let count = |text: &str| {
        rows.iter()
            .filter(|row| row["role"] == "user" && text_of(row).contains(text))
            .count()
    };
    assert_eq!((count("방향을 바꿔"), count("나중에")), (1, 1));
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn a_steering_message_that_was_written_is_not_sent_again() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("답").gated_at_end(&gate),
        Step::text("둘째 답"),
    ]);
    let dir = harness.session("s1");
    harness.prompt("s1", "go");
    gate.wait_reached();
    harness
        .send(
            "s1",
            Command::Steer {
                message: "한 번만".into(),
                expected_turn_id: None,
            },
        )
        .unwrap();
    let item = stored(&dir)["steering_messages"][0].clone();
    gate.release();
    harness.wait("s1");
    let harness = harness.restart(vec![Step::text("nie")]);
    // As if the application had closed after the row of the message was
    // written and before `session.json` was saved without it, and before
    // the end of the turn.
    let path = dir.join(transcript::FILE_NAME);
    let text = fs::read_to_string(&path).unwrap();
    let rows = on_disk(&dir);
    assert!(rows.iter().any(|row| row["role"] == "steering"));
    let kept: Vec<&str> = text.lines().collect();
    let kept = &kept[..kept.len() - 1];
    fs::write(&path, format!("{}\n", kept.join("\n"))).unwrap();
    let mut record = stored(&dir);
    record["status"] = json!("running");
    record["steering_messages"] = json!([item]);
    write_stored(&dir, &record);

    assert_eq!(resume(&harness), ["s1"]);
    harness.wait("s1");
    let rows = harness.rows("s1");
    let sent = rows
        .iter()
        .filter(|row| row["role"] == "user" && text_of(row).contains("한 번만"))
        .count();
    assert_eq!(sent, 1);
    assert!(harness.provider.requests().is_empty());
    assert!(session::load(&dir).unwrap().steering_messages.is_empty());
}

#[test]
fn a_run_stopped_by_the_user_stays_stopped() {
    let harness = Harness::new(vec![Step::hang()]);
    let dir = harness.session("s1");
    harness.prompt("s1", "go");
    asked(&harness, 1);
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    let harness = harness.restart(vec![Step::text("nein")]);
    assert_eq!(stored(&dir)["status"], "interrupted");
    assert!(resume(&harness).is_empty());
    assert_eq!(harness.status("s1"), SessionStatus::Interrupted);
    assert!(harness.provider.requests().is_empty());
}

#[test]
fn a_session_that_waits_for_an_answer_is_left_as_it_is() {
    let harness = Harness::new(vec![Step::tool_call(
        "c1",
        super::super::tools::ASK_USER_QUESTION,
        json!({"questions": [{"question": "어느 쪽?", "header": "방향",
            "options": [{"label": "왼쪽"}, {"label": "오른쪽"}]}]}),
    )]);
    let dir = harness.session("s1");
    harness.prompt("s1", "물어봐");
    let question = suspended(&harness, "s1");
    let harness = harness.restart(vec![Step::text("알겠습니다")]);
    assert!(resume(&harness).is_empty());
    assert_eq!(stored(&dir)["status"], "suspended");
    assert_eq!(stored(&dir)["suspension"]["response"], Value::Null);
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(summary.status, SessionStatus::Suspended);
    assert_eq!(summary.suspension, Some(question));
    assert!(harness.provider.requests().is_empty());
}

#[test]
fn the_third_restart_resumes_and_the_fourth_gives_up() {
    let harness = Harness::new(vec![Step::hang()]);
    let dir = harness.session("s1");
    harness.prompt("s1", "go");
    asked(&harness, 1);
    let mut harness = harness;
    for attempt in 1..=3 {
        harness = harness.restart(vec![Step::hang()]);
        assert_eq!(stored(&dir)["status"], "running", "restart {attempt}");
        assert_eq!(resume(&harness), ["s1"], "restart {attempt}");
        assert_eq!(stored(&dir)["resume_attempts"], attempt);
        asked(&harness, 1);
    }

    // The fourth: no run, the session is `errored` with the reason.
    let harness = harness.restart(vec![Step::text("nie")]);
    assert!(resume(&harness).is_empty());
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(summary.status, SessionStatus::Errored);
    assert_eq!(
        summary.error.as_deref(),
        Some("앱을 세 번 다시 시작하는 동안 실행을 이어 가지 못했습니다.")
    );
    assert_eq!(summary.error.as_deref(), Some(RESUME_GIVEN_UP));
    assert_eq!(stored(&dir)["status"], "errored");
    let rows = harness.rows("s1");
    assert_eq!(rows.last().unwrap()["event"], "end");
    assert_eq!(rows.last().unwrap()["status"], "errored");
    assert!(harness.provider.requests().is_empty());

    // The user goes on by hand: that run is its own, and its end resets the
    // count.
    harness.provider.push(Step::text("이제 됩니다"));
    harness.send("s1", Command::Continue).unwrap();
    harness.wait("s1");
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    assert_eq!(stored(&dir)["resume_attempts"], 0);
}

#[test]
fn a_run_that_ends_by_itself_resets_the_count() {
    let harness = Harness::new(vec![Step::hang()]);
    let dir = harness.session("s1");
    harness.prompt("s1", "go");
    asked(&harness, 1);
    let harness = harness.restart(vec![Step::hang()]);
    assert_eq!(resume(&harness), ["s1"]);
    asked(&harness, 1);
    assert_eq!(stored(&dir)["resume_attempts"], 1);
    let failing_call = Gate::new();
    let harness = harness.restart(vec![
        Step::fail(ProviderErrorKind::Other, "kaputt").gated(&failing_call)
    ]);
    assert_eq!(resume(&harness), ["s1"]);
    failing_call.wait_reached();
    assert_eq!(stored(&dir)["resume_attempts"], 2);
    failing_call.release();
    harness.wait("s1");
    // Ended with an error: that is its end as well.
    assert_eq!(harness.status("s1"), SessionStatus::Errored);
    assert_eq!(stored(&dir)["resume_attempts"], 0);
}

#[test]
fn with_the_setting_off_a_run_is_stopped_as_before() {
    let harness = Harness::new(vec![Step::hang()]);
    harness
        .runtime
        .update_agent_settings(SettingsPatch {
            resume_after_restart: Some(false),
            ..SettingsPatch::default()
        })
        .unwrap();
    let dir = harness.session("s1");
    harness.prompt("s1", "go");
    asked(&harness, 1);
    // The settings file has the field only for a user who turned it off.
    let account = Harness::account_root(&harness.root);
    let file: Value =
        serde_json::from_slice(&fs::read(account.join(super::super::settings::FILE_NAME)).unwrap())
            .unwrap();
    assert_eq!(file["resume_after_restart"], false);

    let harness = harness.restart(vec![Step::text("nein")]);
    assert_eq!(stored(&dir)["status"], "interrupted");
    assert!(!harness.runtime.agent_settings().resume_after_restart);
    assert!(resume(&harness).is_empty());
    assert_eq!(harness.status("s1"), SessionStatus::Interrupted);
    let rows = harness.rows("s1");
    assert_eq!(rows.last().unwrap()["status"], "interrupted");
    assert!(harness.provider.requests().is_empty());
}

#[test]
fn a_session_left_running_becomes_interrupted_when_the_setting_is_off_at_the_start() {
    let harness = Harness::new(vec![Step::hang()]);
    let dir = harness.session("s1");
    harness.prompt("s1", "go");
    asked(&harness, 1);
    let harness = harness.restart(vec![Step::text("nein")]);
    assert_eq!(stored(&dir)["status"], "running");
    assert!(harness.runtime.agent_settings().resume_after_restart);
    harness
        .runtime
        .update_agent_settings(SettingsPatch {
            resume_after_restart: Some(false),
            ..SettingsPatch::default()
        })
        .unwrap();
    assert!(resume(&harness).is_empty());
    assert_eq!(harness.status("s1"), SessionStatus::Interrupted);
    assert!(harness.provider.requests().is_empty());
}

#[test]
fn the_setting_is_on_by_default_and_not_written_until_it_is_turned_off() {
    let harness = Harness::new(Vec::new());
    assert!(harness.runtime.agent_settings().resume_after_restart);
    assert_eq!(
        serde_json::to_value(harness.runtime.settings_view()).unwrap()["resume_after_restart"],
        true
    );
    let account = Harness::account_root(&harness.root);
    harness
        .runtime
        .update_agent_settings(SettingsPatch {
            default_permission_mode: Some(PermissionMode::ReadOnly),
            ..SettingsPatch::default()
        })
        .unwrap();
    let file: Value =
        serde_json::from_slice(&fs::read(account.join(super::super::settings::FILE_NAME)).unwrap())
            .unwrap();
    assert!(file.get("resume_after_restart").is_none());
}

#[test]
fn sessions_are_resumed_oldest_first_and_one_the_limit_keeps_out_is_interrupted() {
    let harness = Harness::new(vec![Step::hang(), Step::hang()]);
    let old = harness.session("z-old");
    harness.clock.advance(1_000);
    let new = harness.session("a-new");
    harness.prompt("z-old", "alt");
    harness.prompt("a-new", "neu");
    asked(&harness, 2);

    let Harness { root, runtime, .. } = harness;
    drop(runtime);
    let harness = Harness::at(root, vec![Step::hang()], |options| {
        options.max_concurrent_runs = 1;
    });
    assert_eq!(stored(&old)["status"], "running");
    assert_eq!(stored(&new)["status"], "running");
    assert_eq!(resume(&harness), ["z-old"]);
    asked(&harness, 1);
    assert_eq!(harness.runtime.active_runs(), 1);
    // The one that did not fit is stopped as it would have been before.
    assert_eq!(stored(&new)["status"], "interrupted");
    assert_eq!(stored(&new)["resume_attempts"], 0);
    assert_eq!(harness.status("a-new"), SessionStatus::Interrupted);
    assert_eq!(harness.status("z-old"), SessionStatus::Running);
}

#[test]
fn the_session_of_a_routine_resumes_if_the_host_accepts_it() {
    let harness = Harness::new(vec![Step::hang(), Step::hang()]);
    let routine = harness
        .runtime
        .create_session(NewSession {
            id: "routine".into(),
            project_id: None,
            model: model(),
            permission_mode: Some(PermissionMode::Guard),
            final_confirm: false,
            routine_id: Some("r1".into()),
            permission: Default::default(),
        })
        .unwrap()
        .dir;
    let other = harness.session("other");
    harness.prompt("routine", "go");
    harness.prompt("other", "go");
    asked(&harness, 2);

    let harness = harness.restart(vec![Step::text("nein")]);
    assert_eq!(stored(&routine)["status"], "running");
    assert_eq!(stored(&other)["status"], "running");
    assert_eq!(
        harness
            .runtime
            .resume_after_restart(&|id| (id == "routine").then(SessionSettings::default)),
        ["routine"]
    );
    harness.wait("routine");
    assert_eq!(harness.status("routine"), SessionStatus::Idle);
    assert_eq!(stored(&other)["status"], "running");
    assert_eq!(harness.status("other"), SessionStatus::Interrupted);
}

#[test]
fn a_run_cut_between_two_model_calls_goes_on_from_the_results() {
    let harness = Harness::new(vec![
        Step::tool_call("c1", "get_time", json!({})),
        Step::hang(),
    ]);
    let dir = harness.session("s1");
    harness.prompt("s1", "go");
    // The second model call is going on; the first call has its result.
    asked(&harness, 2);
    let harness = harness.restart(vec![Step::text("fertig")]);
    assert_eq!(stored(&dir)["status"], "running");
    assert_eq!(
        disk_shape(&dir),
        [
            "turn-lifecycle:start",
            "user",
            "system",
            "assistant",
            "toolResult"
        ]
    );
    assert_eq!(resume(&harness), ["s1"]);
    harness.wait("s1");
    // Nothing was run again.
    assert_eq!(
        results(&harness.rows("s1")).len(),
        1,
        "the result is there once"
    );
    assert_eq!(
        user_texts(&harness.provider.requests()[0].messages)[0],
        "user:go"
    );
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

/// Naru's own rule: a run that was cut more than a day ago does not start
/// by itself.
#[test]
fn a_run_that_was_cut_more_than_a_day_ago_is_not_taken_up() {
    let harness = Harness::new(vec![Step::hang()]);
    let dir = harness.session("s1");
    harness.prompt("s1", "go");
    asked(&harness, 1);
    let harness = harness.restart(vec![Step::text("늦은 답")]);
    assert_eq!(stored(&dir)["status"], "running");
    // The application was closed for a day and a minute.
    let written = stored(&dir)["updated_at_ms"].as_i64().unwrap();
    let since = harness.clock.now_ms() - written;
    harness
        .clock
        .advance(session::RESUME_WINDOW_MS - since + 60_000);
    assert!(resume(&harness).is_empty());
    assert!(harness.provider.requests().is_empty());
    // It is as it was before this stage: stopped, for the user to go on.
    assert_eq!(harness.status("s1"), SessionStatus::Interrupted);
    assert_eq!(stored(&dir)["resume_attempts"], 0);

    // Just inside the day it goes on.
    let harness = Harness::new(vec![Step::hang()]);
    let dir = harness.session("s2");
    harness.prompt("s2", "go");
    asked(&harness, 1);
    let harness = harness.restart(vec![Step::text("제때의 답")]);
    let written = stored(&dir)["updated_at_ms"].as_i64().unwrap();
    let since = harness.clock.now_ms() - written;
    harness
        .clock
        .advance(session::RESUME_WINDOW_MS - since - 60_000);
    assert_eq!(resume(&harness), ["s2"]);
    harness.wait("s2");
    assert_eq!(harness.status("s2"), SessionStatus::Idle);
}
