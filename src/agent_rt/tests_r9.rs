//! Editing a user message in place and retrying
//! (docs/CEF_R9_SESSIONS.md, 1): where the transcript is cut, what the
//! files hold at every step, what a stop does, and what `continue` leaves
//! out of a request.

use super::super::attachments::AttachmentInput;
use super::super::edit::{EditStep, EDITS_DIR, INTERNAL_DIR, KEEP_EDITS};
use super::super::runtime::{EditError, EditedMessage, MessageInput, MAX_MESSAGE_CHARS};
use super::super::session::Imported;
use super::super::transcript::{self, QueuedMessage, Row};
use super::r4::{stored, waiting};
use super::*;
use std::path::Path;

fn transcript_bytes(dir: &Path) -> Vec<u8> {
    fs::read(dir.join("messages.jsonl")).unwrap()
}

fn edits_dir(dir: &Path) -> PathBuf {
    dir.join(INTERNAL_DIR).join(EDITS_DIR)
}

/// The names of the files of `.internal\edits`, oldest first.
fn edit_files(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(edits_dir(dir)) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_by_key(|name| name.trim_end_matches(".jsonl").parse::<i64>().unwrap_or(-1));
    names
}

fn row_id(row: &Value) -> u64 {
    row["id"].as_u64().unwrap()
}

/// The ids of the messages of the user (the steering ones left out).
fn user_ids(rows: &[Value]) -> Vec<u64> {
    rows.iter()
        .filter(|row| row["role"] == "user" && row["metadata"]["steer"] != true)
        .map(row_id)
        .collect()
}

fn start_ids(rows: &[Value]) -> Vec<u64> {
    rows.iter()
        .filter(|row| row["role"] == "turn-lifecycle" && row["event"] == "start")
        .map(row_id)
        .collect()
}

fn edit(harness: &Harness, id: &str, row: u64, text: &str) -> Result<EditedMessage, RuntimeError> {
    harness.runtime.edit_user_message(id, row, text)
}

fn refused(error: EditError) -> Result<EditedMessage, RuntimeError> {
    Err(RuntimeError::Edit(error))
}

/// Three turns: a question and an answer; a question, a tool call and an
/// answer; a question and an answer.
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
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    (harness, dir)
}

/// Closes the runtime, lets the test change the files, and opens a new
/// runtime on them.
fn reopen(harness: Harness, dir: &Path, steps: Vec<Step>, change: impl FnOnce(&Path)) -> Harness {
    let Harness { root, runtime, .. } = harness;
    drop(runtime);
    change(dir);
    Harness::at(root, steps, |_| {})
}

fn last_request(harness: &Harness) -> Vec<String> {
    user_texts(&harness.provider.requests().last().unwrap().messages)
}

#[test]
fn the_turn_of_the_message_and_everything_after_it_is_cut_and_the_rows_before_stay_as_they_were() {
    let (harness, dir) = three_turns();
    let old = transcript_bytes(&dir);
    let rows = harness.rows("s1");
    let cut = start_ids(&rows)[1] as usize;
    let second = user_ids(&rows)[1];
    harness.provider.push(Step::text("새 답"));

    let done = edit(&harness, "s1", second, "  고친 둘째  ").unwrap();
    assert_eq!(done.transcript_revision, 1);
    // The turn of the message and the one after it.
    assert_eq!(done.removed_turns, 2);
    // No attachment row: the new user row is the first one after the cut.
    assert_eq!(done.row_id as usize, cut);
    harness.wait("s1");

    let new = transcript_bytes(&dir);
    assert_eq!(new[..cut], old[..cut]);
    let files = edit_files(&dir);
    assert_eq!(files.len(), 1);
    assert_eq!(
        fs::read(edits_dir(&dir).join(&files[0])).unwrap(),
        old[cut..]
    );
    let removed = String::from_utf8(old[cut..].to_vec()).unwrap();
    assert!(removed.contains("둘째 질문") && removed.contains("셋째 답"));
    assert!(removed.contains("\"role\":\"toolResult\""));

    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user",
            "assistant",
            "turn-lifecycle:end",
            "user",
            "turn-lifecycle:start",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    assert_eq!(row_id(&rows[4]), done.row_id);
    assert_eq!(text_of(&rows[4]), "고친 둘째");
    assert!(rows[4]["timestamp"].as_i64().unwrap() > rows[3]["timestamp"].as_i64().unwrap());
    // The model gets the turn before and the new text, nothing of the old
    // turns.
    assert_eq!(
        last_request(&harness),
        ["user:첫 질문", "assistant", "user:고친 둘째"]
    );
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn the_first_and_the_last_turn_can_be_edited() {
    let (harness, dir) = three_turns();
    let old = transcript_bytes(&dir);
    let rows = harness.rows("s1");
    let users = user_ids(&rows);
    harness.provider.push(Step::text("처음부터"));
    let done = edit(&harness, "s1", users[0], "고친 첫 질문").unwrap();
    assert_eq!((done.removed_turns, done.row_id), (3, 0));
    harness.wait("s1");
    // Nothing is kept: the whole old transcript is in the edits file.
    let files = edit_files(&dir);
    assert_eq!(fs::read(edits_dir(&dir).join(&files[0])).unwrap(), old);
    assert_eq!(last_request(&harness), ["user:고친 첫 질문"]);
    let rows = harness.rows("s1");
    assert_eq!(rows.iter().filter(|row| row["role"] == "user").count(), 1);

    let (harness, _dir) = three_turns();
    let rows = harness.rows("s1");
    let cut = start_ids(&rows)[2] as usize;
    harness.provider.push(Step::text("마지막 새 답"));
    let done = edit(&harness, "s1", user_ids(&rows)[2], "고친 마지막").unwrap();
    assert_eq!((done.removed_turns, done.row_id as usize), (1, cut));
    harness.wait("s1");
    let request = last_request(&harness);
    assert_eq!(request.first().unwrap(), "user:첫 질문");
    assert_eq!(request.last().unwrap(), "user:고친 마지막");
    assert!(!request.iter().any(|text| text.contains("셋째")));
    assert!(request.iter().any(|text| text.contains("둘째 질문")));
}

#[test]
fn a_turn_with_a_steering_message_goes_as_a_whole_and_the_steering_rows_are_no_user_messages() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("첫 답").gated(&gate),
        Step::text("둘째 답"),
        Step::text("고친 뒤 답"),
    ]);
    let dir = harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    harness
        .send(
            "s1",
            Command::Steer {
                message: "방향을 바꿔".into(),
                expected_turn_id: None,
            },
        )
        .unwrap();
    gate.release();
    harness.wait("s1");
    let rows = harness.rows("s1");
    let steering = rows.iter().find(|row| row["role"] == "steering").unwrap();
    let steered = rows
        .iter()
        .find(|row| row["metadata"]["steer"] == true)
        .unwrap();
    assert_eq!(user_ids(&rows).len(), 1);
    let old = transcript_bytes(&dir);

    // Neither the display row nor the row the model got is one.
    for row in [steering, steered] {
        assert_eq!(
            edit(&harness, "s1", row_id(row), "x"),
            refused(EditError::NotUserMessage)
        );
    }
    assert_eq!(transcript_bytes(&dir), old);
    assert!(edit_files(&dir).is_empty());

    let done = edit(&harness, "s1", user_ids(&rows)[0], "고친 시작").unwrap();
    assert_eq!((done.removed_turns, done.row_id), (1, 0));
    harness.wait("s1");
    let removed = fs::read_to_string(edits_dir(&dir).join(&edit_files(&dir)[0])).unwrap();
    assert!(removed.contains("\"role\":\"steering\"") && removed.contains("방향을 바꿔"));
    let rows = harness.rows("s1");
    assert!(rows.iter().all(|row| row["role"] != "steering"));
    assert_eq!(last_request(&harness), ["user:고친 시작"]);
}

#[test]
fn what_was_attached_to_the_message_is_written_again_before_the_new_row() {
    let root = TestDir::new();
    let staged = root.path().join("메모.txt");
    fs::write(&staged, "내용\n").unwrap();
    let harness = Harness::at(
        root,
        vec![
            Step::text("첫 답"),
            Step::text("파일 답"),
            Step::text("고친 답"),
            Step::text("글 없는 답"),
        ],
        |_| {},
    );
    let dir = harness.session("s1");
    harness.run("s1", "앞선 질문");
    harness
        .send(
            "s1",
            Command::Prompt {
                message: MessageInput {
                    text: "파일을 봐".into(),
                    attachments: vec![AttachmentInput::File {
                        id: "a3f09c12e7b4".into(),
                        name: "메모.txt".into(),
                        mime_type: "text/plain".into(),
                        staged,
                        pasted_text: None,
                        claude_text_digest: None,
                        claude_image_provenance: None,
                    }],
                    notes: Vec::new(),
                },
            },
        )
        .unwrap();
    harness.wait("s1");
    let old = transcript_bytes(&dir);
    let rows = harness.rows("s1");
    let metadata = rows
        .iter()
        .find(|row| row["role"] == "user-message-metadata")
        .unwrap()
        .clone();
    let cut = start_ids(&rows)[1] as usize;
    // The row of the attachments is the first of the message after its turn
    // start, so it is removed with the turn.
    assert_eq!(
        row_id(&metadata) as usize,
        cut + old[cut..].iter().position(|b| *b == b'\n').unwrap() + 1
    );

    let done = edit(&harness, "s1", user_ids(&rows)[1], "고친 글").unwrap();
    harness.wait("s1");
    assert_eq!(done.removed_turns, 1);
    let new = transcript_bytes(&dir);
    assert_eq!(new[..cut], old[..cut]);
    let rows = harness.rows("s1");
    let again = &rows[rows.len() - 5];
    assert_eq!(again["role"], "user-message-metadata");
    assert_eq!(again["attachments"], metadata["attachments"]);
    assert_eq!(row_id(&rows[rows.len() - 4]), done.row_id);
    assert_eq!(row_id(again) as usize, cut);
    assert_eq!(text_of(&rows[rows.len() - 4]), "고친 글");
    assert!(again["timestamp"].as_i64() > metadata["timestamp"].as_i64());
    assert!(last_request(&harness)
        .iter()
        .any(|text| text == "user:고친 글"));

    // With the attachment there may be no text.
    let rows = harness.rows("s1");
    let done = edit(&harness, "s1", *user_ids(&rows).last().unwrap(), "   ").unwrap();
    harness.wait("s1");
    let rows = harness.rows("s1");
    let sent = rows.iter().find(|row| row_id(row) == done.row_id).unwrap();
    assert_eq!(sent["content"], json!([{"type": "text", "text": ""}]));
    let request = last_request(&harness);
    assert!(!request.iter().any(|text| text == "user:"));
    assert!(!request.iter().any(|text| text.contains("고친 글")));
}

#[test]
fn every_refusal_changes_nothing_and_leaves_a_run_alone() {
    let (harness, dir) = three_turns();
    let old = transcript_bytes(&dir);
    let rows = harness.rows("s1");
    let user = user_ids(&rows)[1];
    let assistant = rows.iter().find(|row| row["role"] == "assistant").unwrap();
    let lifecycle = rows
        .iter()
        .find(|row| row["role"] == "turn-lifecycle")
        .unwrap();
    assert_eq!(
        harness.runtime.edit_user_message("nobody", 0, "x"),
        Err(RuntimeError::NotFound)
    );
    for not_user in [assistant, lifecycle] {
        assert_eq!(
            edit(&harness, "s1", row_id(not_user), "x"),
            refused(EditError::NotUserMessage)
        );
    }
    assert_eq!(edit(&harness, "s1", 3, "x"), refused(EditError::RowGone));
    assert_eq!(
        edit(&harness, "s1", user, "  \n "),
        refused(EditError::Empty)
    );
    assert_eq!(
        edit(&harness, "s1", user, &"가".repeat(MAX_MESSAGE_CHARS + 1)),
        refused(EditError::TooLong)
    );
    assert_eq!(transcript_bytes(&dir), old);
    assert!(edit_files(&dir).is_empty());
    assert_eq!(stored(&dir).get("transcript_revision"), None);
    for error in [
        EditError::NotUserMessage,
        EditError::RowGone,
        EditError::Empty,
        EditError::TooLong,
        EditError::InProgress,
        EditError::StopTimeout,
    ] {
        assert!(!error.text().is_ascii(), "{error:?}");
    }

    // A rewrite of the session is going on: nothing else gets in.
    harness.runtime.set_editing("s1", true);
    assert_eq!(
        edit(&harness, "s1", user, "x"),
        refused(EditError::InProgress)
    );
    for command in [
        Command::Prompt {
            message: "x".into(),
        },
        Command::Queue {
            message: "x".into(),
        },
        Command::Steer {
            message: "x".into(),
            expected_turn_id: None,
        },
        Command::Continue,
    ] {
        assert_eq!(
            harness.send("s1", command),
            Err(RuntimeError::Edit(EditError::InProgress))
        );
    }
    assert_eq!(
        harness.send("s1", Command::Interrupt),
        Ok(Accepted::NotRunning)
    );
    harness.runtime.set_editing("s1", false);
    harness.provider.push(Step::text("다시"));
    harness.run("s1", "이제 됩니다");

    // A refused edit does not stop the run that is going on.
    let harness = Harness::new(vec![Step::tool_call("c1", "hold", json!({}))]);
    harness.session("s1");
    harness.prompt("s1", "go");
    assert!(harness.probe.wait_for("start hold"));
    let user = user_ids(&harness.rows("s1"))[0];
    assert_eq!(edit(&harness, "s1", user, " "), refused(EditError::Empty));
    assert_eq!(harness.status("s1"), SessionStatus::Running);
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
}

#[test]
fn a_run_that_is_going_on_is_stopped_and_the_rewrite_comes_after_its_end() {
    let harness = Harness::new(vec![
        Step::tool_call("c1", "hold", json!({})),
        Step::text("새 답"),
    ]);
    let dir = harness.session("s1");
    harness.prompt("s1", "go");
    assert!(harness.probe.wait_for("start hold"));
    let user = user_ids(&harness.rows("s1"))[0];

    let done = edit(&harness, "s1", user, "바꿈").unwrap();
    assert_eq!((done.removed_turns, done.row_id), (1, 0));
    harness.wait("s1");
    // What the stopped run wrote last, its result and the end of its turn,
    // was written before the rewrite took the file: it is in the edits file
    // and in no other place.
    let removed = fs::read_to_string(edits_dir(&dir).join(&edit_files(&dir)[0])).unwrap();
    assert!(removed.contains("The tool was stopped."));
    assert!(
        removed.contains("\"event\":\"end\"") && removed.contains("\"status\":\"interrupted\"")
    );
    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows),
        [
            "user",
            "turn-lifecycle:start",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    assert!(results(&rows).is_empty());
    assert_eq!(rows[3]["status"], "idle");
    assert_eq!(last_request(&harness), ["user:바꿈"]);
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    // The file holds the rows once, in order, whole lines.
    let bytes = transcript_bytes(&dir);
    assert!(bytes.ends_with(b"\n"));
    assert_eq!(
        bytes.iter().filter(|byte| **byte == b'\n').count(),
        rows.len() + 1 // the system row is not shown
    );
}

#[test]
fn a_run_that_does_not_end_in_time_means_an_error_and_nothing_is_changed() {
    let harness = Harness::new(vec![
        // A tool that does not look at the stop signal.
        Step::tool_call("c1", "solo", json!({"wait_for": "never"})),
        Step::text("später"),
    ]);
    let dir = harness.session("s1");
    harness.prompt("s1", "go");
    assert!(harness.probe.wait_for("start solo"));
    let user = user_ids(&harness.rows("s1"))[0];
    let started = Instant::now();
    assert_eq!(
        edit(&harness, "s1", user, "바꿈"),
        refused(EditError::StopTimeout)
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(edit_files(&dir).is_empty());
    harness.probe.record("end never".into());
    harness.wait("s1");
    let rows = harness.rows("s1");
    assert_eq!(user_ids(&rows), [user]);
    assert!(rows.iter().all(|row| text_of(row) != "바꿈"));
    assert_eq!(stored(&dir).get("transcript_revision"), None);
    // The session is free again.
    assert_eq!(harness.status("s1"), SessionStatus::Interrupted);
    harness.provider.push(Step::text("괜찮습니다"));
    harness.run("s1", "다시");
}

fn write_outside(root: &TestDir) -> (PathBuf, Step) {
    let target = root.path().join("elsewhere").join("out.txt");
    let step = Step::tool_call(
        "c1",
        "write_file",
        json!({"file_path": target.to_string_lossy(), "content": "x"}),
    );
    (target, step)
}

#[test]
fn a_session_that_waits_for_an_answer_is_taken_out_of_that_state_like_a_stop_does() {
    let root = TestDir::new();
    let (target, write) = write_outside(&root);
    let harness = Harness::at(root, vec![write, Step::text("새 답")], |_| {});
    let dir = harness.session("s1");
    harness.prompt("s1", "밖에 써 줘");
    waiting(&harness, "s1");
    let user = user_ids(&harness.rows("s1"))[0];

    // With its run alive.
    let done = edit(&harness, "s1", user, "안 써도 돼").unwrap();
    assert_eq!(done.transcript_revision, 1);
    harness.wait("s1");
    assert!(!target.exists());
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    assert_eq!(stored(&dir)["suspension"], Value::Null);
    assert_eq!(last_request(&harness), ["user:안 써도 돼"]);
    let removed = fs::read_to_string(edits_dir(&dir).join(&edit_files(&dir)[0])).unwrap();
    assert!(removed.contains("밖에 써 줘"));
}

#[test]
fn a_question_that_survived_a_restart_is_refused_by_the_edit_too() {
    let root = TestDir::new();
    let (target, write) = write_outside(&root);
    let harness = Harness::at(root, vec![write], |_| {});
    let dir = harness.session("s1");
    harness.prompt("s1", "밖에 써 줘");
    waiting(&harness, "s1");
    let harness = harness.restart(vec![Step::text("새 답")]);
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(summary.status, SessionStatus::Suspended);
    assert!(summary.run_id.is_none());
    let user = user_ids(&harness.rows("s1"))[0];

    edit(&harness, "s1", user, "안 써도 돼").unwrap();
    harness.wait("s1");
    assert!(!target.exists());
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    assert_eq!(stored(&dir)["suspension"], Value::Null);
    // The refusal of the question is in what was removed.
    let removed = fs::read_to_string(edits_dir(&dir).join(&edit_files(&dir)[0])).unwrap();
    assert!(removed.contains("\"role\":\"toolResult\""));
    assert_eq!(last_request(&harness), ["user:안 써도 돼"]);
}

fn no_leftovers(dir: &Path) {
    for place in [dir.to_owned(), edits_dir(dir)] {
        let Ok(entries) = fs::read_dir(&place) else {
            continue;
        };
        for entry in entries {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !name.contains(".tmp"),
                "a half-written file is left: {name}"
            );
        }
    }
}

#[test]
fn a_failure_at_any_step_leaves_the_old_transcript_or_the_new_one_and_the_session_loads() {
    for step in [
        EditStep::Backup,
        EditStep::NewFile,
        EditStep::Swap,
        EditStep::Record,
        EditStep::Rebuild,
        EditStep::Start,
    ] {
        let (harness, dir) = three_turns();
        let old = transcript_bytes(&dir);
        let old_record = stored(&dir);
        let old_rows = harness.rows("s1");
        let cut = start_ids(&old_rows)[1] as usize;
        let second = user_ids(&old_rows)[1];
        harness.provider.push(Step::text("새 답"));
        harness.runtime.fail_edit_at(step);

        let result = edit(&harness, "s1", second, "고침");
        let Err(RuntimeError::Io(message)) = result else {
            panic!("{step:?}: {result:?}");
        };
        assert!(message.contains("injected"), "{step:?}: {message}");
        no_leftovers(&dir);
        let after = transcript_bytes(&dir);
        let swapped = !matches!(step, EditStep::Backup | EditStep::NewFile | EditStep::Swap);
        if swapped {
            // The new transcript: the kept rows, byte for byte, and the new
            // message as the only row after them.
            assert_eq!(after[..cut], old[..cut]);
            let new = transcript::scan(&after);
            assert_eq!(new.skipped, 0);
            let last = new.rows.last().unwrap();
            assert_eq!(last.id as usize, cut);
            let Row::User(row) = &last.row else {
                panic!("{step:?}: the last row is not the message");
            };
            assert_eq!(transcript::joined_text(&row.content), "고침");
            assert!(new.rows.iter().all(|stored| stored.id as usize <= cut));
            // What was removed was kept before the swap.
            assert_eq!(
                fs::read(edits_dir(&dir).join(&edit_files(&dir)[0])).unwrap(),
                old[cut..]
            );
        } else {
            assert_eq!(after, old, "{step:?}");
            if step == EditStep::Backup {
                assert!(edit_files(&dir).is_empty());
            }
        }
        // `session.json` is the old one until the step that writes it.
        let record = stored(&dir);
        if matches!(step, EditStep::Rebuild | EditStep::Start) {
            assert_eq!(record["transcript_revision"], 1, "{step:?}");
        } else {
            assert_eq!(record, old_record, "{step:?}");
        }

        // The same runtime still gives the rows of the files.
        match step {
            EditStep::Rebuild => {
                let rows = harness.rows("s1");
                assert_eq!(shape(&rows).last().unwrap(), "user");
                // The first turn (4 rows) and the new message.
                assert_eq!(rows.len(), 5);
            }
            EditStep::Start => {
                assert_eq!(harness.status("s1"), SessionStatus::Interrupted);
                harness.send("s1", Command::Continue).unwrap();
                harness.wait("s1");
                assert_eq!(last_request(&harness).last().unwrap(), "user:고침");
            }
            _ => {}
        }

        // As after a crash: a new runtime reads what is on the disk.
        let harness = harness.restart(vec![Step::text("이어 답")]);
        let rows = harness.rows("s1");
        let status = harness.status("s1");
        if swapped {
            assert_eq!(
                text_of(rows.iter().rev().find(|r| r["role"] == "user").unwrap()),
                "고침"
            );
        } else {
            assert_eq!(rows, old_rows, "{step:?}");
            assert_eq!(status, SessionStatus::Idle);
        }
        // And it works: the old session takes a new message, the new one
        // goes on from the edited message.
        if swapped && step == EditStep::Start {
            // Its run was started by hand above: the answer is there.
            assert_eq!(
                harness.send("s1", Command::Continue),
                Err(RuntimeError::NothingToContinue)
            );
        } else if swapped {
            harness.send("s1", Command::Continue).unwrap();
            harness.wait("s1");
            assert!(last_request(&harness)
                .iter()
                .any(|text| text == "user:고침"));
            assert!(!last_request(&harness)
                .iter()
                .any(|text| text.contains("둘째 질문")));
        } else {
            harness.run("s1", "이어서");
            assert_eq!(last_request(&harness).last().unwrap(), "user:이어서");
        }
        assert_eq!(harness.status("s1"), SessionStatus::Idle);
    }
}

#[test]
fn the_session_record_follows_the_new_transcript() {
    let (harness, dir) = three_turns();
    let rows = harness.rows("s1");
    let starts = start_ids(&rows);
    let imported = |turns: u64, bytes: u64| Imported {
        from: "workspace-v2".into(),
        at_ms: 5,
        turns,
        bytes,
    };
    let old_len = transcript_bytes(&dir).len() as u64;
    let queued = QueuedMessage {
        intake_id: String::new(),
        routine_notification: None,
        timestamp: 7,
        content: vec![transcript::ContentPart::text("나중에")],
        attachments: Vec::new(),
        notes: Vec::new(),
    };
    let steps = vec![Step::text("새 답"), Step::text("또 새 답")];
    let harness = reopen(harness, &dir, steps, |dir| {
        let mut record = session::load(dir).unwrap();
        // Two turns were moved here, the third is a run's.
        record.imported = Some(imported(2, starts[2]));
        record.queued_messages.push(queued.clone());
        record.resume_attempts = 2;
        session::save(dir, &record).unwrap();
    });
    let before = session::load(&dir).unwrap();

    // The cut lies inside the moved rows: they end where the cut is.
    let done = edit(&harness, "s1", user_ids(&rows)[1], "고침").unwrap();
    harness.wait("s1");
    let record = session::load(&dir).unwrap();
    assert_eq!(record.transcript_revision, 1);
    assert_eq!(record.imported, Some(imported(1, starts[1])));
    assert_eq!(record.status, SessionStatus::Idle);
    assert_eq!(record.suspension, None);
    assert!(record.todos.is_empty());
    assert_eq!(record.resume_attempts, 0);
    // What the record does not cache about the transcript is as it was.
    assert_eq!(record.system_prompt, before.system_prompt);
    assert_eq!(record.prompt_signature, before.prompt_signature);
    assert_eq!(record.tool_state, before.tool_state);
    assert_eq!(record.queued_messages, std::slice::from_ref(&queued));
    assert_eq!(record.model, before.model);
    // The waiting message was not sent by the edit.
    assert!(!last_request(&harness)
        .iter()
        .any(|text| text.contains("나중에")));
    assert_eq!(
        harness.runtime.summary("s1").unwrap().transcript_revision,
        1
    );
    assert_eq!(
        serde_json::to_value(harness.runtime.summary("s1").unwrap()).unwrap()
            ["transcript_revision"],
        1
    );
    assert_eq!(done.transcript_revision, 1);

    // A cut at the first row takes the whole mark; a cut after it leaves
    // it alone.
    harness.provider.push(Step::text("처음부터"));
    let rows = harness.rows("s1");
    let first = edit(&harness, "s1", user_ids(&rows)[0], "처음").unwrap();
    assert_eq!(first.transcript_revision, 2);
    harness.wait("s1");
    assert_eq!(session::load(&dir).unwrap().imported, None);

    let (harness, dir) = three_turns();
    let rows = harness.rows("s1");
    let starts = start_ids(&rows);
    let kept = Some(imported(1, starts[1]));
    let harness = reopen(harness, &dir, vec![Step::text("새 답")], |dir| {
        let mut record = session::load(dir).unwrap();
        record.imported = kept.clone();
        session::save(dir, &record).unwrap();
    });
    edit(&harness, "s1", user_ids(&rows)[2], "고침").unwrap();
    harness.wait("s1");
    assert_eq!(session::load(&dir).unwrap().imported, kept);
    assert!(old_len > 0);
}

#[test]
fn the_waiting_queue_stays_and_is_not_sent_by_the_edit() {
    let gate = Gate::new();
    let harness = Harness::new(vec![Step::text("첫 답").gated(&gate), Step::text("새 답")]);
    let dir = harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    harness
        .send(
            "s1",
            Command::Queue {
                message: "그다음에".into(),
            },
        )
        .unwrap();
    let user = user_ids(&harness.rows("s1"))[0];
    gate.release();
    edit(&harness, "s1", user, "고친 시작").unwrap();
    harness.wait("s1");
    let record = session::load(&dir).unwrap();
    assert_eq!(record.queued_messages.len(), 1);
    assert_eq!(
        harness.runtime.summary("s1").unwrap().queued[0].text,
        "그다음에"
    );
    assert!(!last_request(&harness)
        .iter()
        .any(|text| text.contains("그다음에")));
}

#[test]
fn a_second_edit_of_the_new_message_cuts_at_the_new_message_and_keeps_the_turns_before() {
    let (harness, dir) = three_turns();
    let rows = harness.rows("s1");
    harness.provider.push(Step::text("새 답"));
    harness.provider.push(Step::text("또 새 답"));
    let first = edit(&harness, "s1", user_ids(&rows)[1], "고침 하나").unwrap();
    harness.wait("s1");
    assert_eq!(first.removed_turns, 2);

    let second = edit(&harness, "s1", first.row_id, "고침 둘").unwrap();
    harness.wait("s1");
    // The turn before is still there: the new message and its run are the
    // turn that was cut.
    assert_eq!((second.removed_turns, second.transcript_revision), (1, 2));
    assert_eq!(second.row_id, first.row_id);
    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user",
            "assistant",
            "turn-lifecycle:end",
            "user",
            "turn-lifecycle:start",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    assert_eq!(text_of(&rows[1]), "첫 질문");
    assert_eq!(text_of(&rows[4]), "고침 둘");
    assert_eq!(
        last_request(&harness),
        ["user:첫 질문", "assistant", "user:고침 둘"]
    );
    assert_eq!(edit_files(&dir).len(), 2);
    assert_eq!(stored(&dir)["transcript_revision"], 2);
    assert_eq!(
        harness.runtime.summary("s1").unwrap().transcript_revision,
        2
    );
}

#[test]
fn a_message_whose_run_did_not_start_can_be_edited_again() {
    let (harness, dir) = three_turns();
    let rows = harness.rows("s1");
    harness.runtime.fail_edit_at(EditStep::Start);
    assert!(matches!(
        edit(&harness, "s1", user_ids(&rows)[1], "고침 하나"),
        Err(RuntimeError::Io(_))
    ));
    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user",
            "assistant",
            "turn-lifecycle:end",
            "user"
        ]
    );
    harness.provider.push(Step::text("새 답"));
    let again = edit(&harness, "s1", *user_ids(&rows).last().unwrap(), "고침 둘").unwrap();
    harness.wait("s1");
    assert_eq!(again.removed_turns, 0);
    let rows = harness.rows("s1");
    assert_eq!(text_of(&rows[1]), "첫 질문");
    assert_eq!(
        last_request(&harness),
        ["user:첫 질문", "assistant", "user:고침 둘"]
    );
    assert_eq!(edit_files(&dir).len(), 2);
}

#[test]
fn only_the_newest_twenty_files_of_removed_rows_are_kept() {
    let harness = Harness::new(vec![Step::text("답")]);
    let dir = harness.session("s1");
    harness.run("s1", "질문");
    let mut row = user_ids(&harness.rows("s1"))[0];
    let mut ever = std::collections::BTreeSet::new();
    let total = KEEP_EDITS + 3;
    for n in 0..total {
        harness.provider.push(Step::text("답"));
        let done = edit(&harness, "s1", row, &format!("고침 {n}")).unwrap();
        harness.wait("s1");
        row = done.row_id;
        for name in edit_files(&dir) {
            ever.insert(name);
        }
    }
    let mut every: Vec<String> = ever.into_iter().collect();
    every.sort_by_key(|name| name.trim_end_matches(".jsonl").parse::<i64>().unwrap());
    assert_eq!(every.len(), total);
    // The clock stands still: names that would meet are moved on, never
    // overwritten.
    assert_eq!(edit_files(&dir), every[total - KEEP_EDITS..]);
    assert_eq!(stored(&dir)["transcript_revision"], total as u64);
    no_leftovers(&dir);
}

#[test]
fn the_rows_tell_how_many_turns_come_after_the_turn_of_a_message() {
    let (harness, _dir) = three_turns();
    let rows = harness.rows("s1");
    let users = user_ids(&rows);
    let starts = start_ids(&rows);
    // The count a screen makes from the rows it has: the starts of turns
    // after the message, less its own.
    let later = |user: u64| starts.iter().filter(|start| **start > user).count();
    assert_eq!(
        [later(users[0]), later(users[1]), later(users[2])],
        [2, 1, 0]
    );
    harness.provider.push(Step::text("x"));
    let done = edit(&harness, "s1", users[0], "y").unwrap();
    assert_eq!(done.removed_turns, later(users[0]) + 1);
}

// ------------------------------------------------------------------ retry

#[test]
fn going_on_after_a_stopped_answer_that_followed_a_tool_result_leaves_the_stopped_answer_out() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::tool_call("c1", "get_time", json!({})),
        Step::text("쓰다 만 답").gated_at_end(&gate),
        Step::text("이어진 답"),
    ]);
    harness.session("s1");
    harness.prompt("s1", "go");
    gate.wait_reached();
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    let rows = harness.rows("s1");
    let stopped = rows
        .iter()
        .rev()
        .find(|row| row["role"] == "assistant")
        .unwrap();
    assert_eq!(stopped["stopReason"], "aborted");

    harness.send("s1", Command::Continue).unwrap();
    harness.wait("s1");
    // From the tool result, without the stopped answer.
    let request = last_request(&harness);
    assert_eq!(request.len(), 3);
    assert_eq!(request[0], "user:go");
    assert_eq!(request[1], "assistant");
    assert!(request[2].starts_with("result:"));
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn going_on_after_an_answer_that_failed_leaves_it_out_and_nothing_else_continues() {
    let failure = || Step::fail(ProviderErrorKind::Server, "HTTP 503");
    let harness = Harness::new(vec![
        Step::tool_call("c1", "get_time", json!({})),
        failure(),
        failure(),
        failure(),
        failure(),
        Step::text("이제 됩니다"),
    ]);
    harness.session("s1");
    // Nothing to go on from in an empty session.
    assert_eq!(
        harness.send("s1", Command::Continue),
        Err(RuntimeError::NothingToContinue)
    );
    harness.run("s1", "go");
    assert_eq!(harness.status("s1"), SessionStatus::Errored);
    harness.send("s1", Command::Continue).unwrap();
    harness.wait("s1");
    let request = last_request(&harness);
    assert_eq!(request.len(), 3);
    assert_eq!(request[0], "user:go");
    assert!(request[2].starts_with("result:"));
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    // The answer is there now: nothing to go on from, and no model call.
    let calls = harness.provider.requests().len();
    assert_eq!(
        harness.send("s1", Command::Continue),
        Err(RuntimeError::NothingToContinue)
    );
    assert_eq!(harness.provider.requests().len(), calls);
}
