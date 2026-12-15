//! What was left of the queue and of steering
//! (docs/CEF_R9_SESSIONS.md, 3): the setting, the open turn, send now, the
//! order, the limit, what a stop and a restart leave, and a new message to
//! a session that was stopped.

use super::super::runtime::{
    INTERRUPTED_REQUEST_KIND, MAX_WAITING_MESSAGES, QUEUE_CONFLICT, QUEUE_MOVE_CONFLICT,
};
use super::super::settings::{FollowUpBehavior, SettingsPatch};
use super::super::transcript::{ContentPart, QueuedMessage};
use super::*;

fn queued_texts(harness: &Harness, id: &str) -> Vec<String> {
    let summary = harness.runtime.summary(id).unwrap();
    summary
        .queued
        .iter()
        .map(|item| item.text.clone())
        .collect()
}

fn queued_stamps(harness: &Harness, id: &str) -> Vec<i64> {
    let summary = harness.runtime.summary(id).unwrap();
    summary.queued.iter().map(|item| item.timestamp).collect()
}

fn queue(harness: &Harness, id: &str, text: &str) {
    assert_eq!(
        harness.send(
            id,
            Command::Queue {
                message: text.into()
            }
        ),
        Ok(Accepted::Queued)
    );
}

fn steer(
    harness: &Harness,
    id: &str,
    text: &str,
    expected: Option<&str>,
) -> Result<Accepted, RuntimeError> {
    harness.send(
        id,
        Command::Steer {
            message: text.into(),
            expected_turn_id: expected.map(str::to_owned),
        },
    )
}

/// A session of which the first answer was stopped while two follow-ups
/// and one steering message waited. `more` are the answers of what comes
/// after.
fn stopped_with_waiting(more: Vec<Step>) -> (Harness, Arc<Gate>) {
    let gate = Gate::new();
    let mut steps = vec![Step::text("끊길 답").gated_at_end(&gate)];
    steps.extend(more);
    let harness = Harness::new(steps);
    harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    queue(&harness, "s1", "대기 하나");
    steer(&harness, "s1", "방향", None).unwrap();
    queue(&harness, "s1", "대기 둘");
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    assert_eq!(harness.status("s1"), SessionStatus::Interrupted);
    (harness, gate)
}

/// The rows of the kind `interrupted_request`.
fn requests_noted(harness: &Harness) -> Vec<Value> {
    harness
        .rows("s1")
        .into_iter()
        .filter(|row| row["role"] == "system-message" && row["kind"] == INTERRUPTED_REQUEST_KIND)
        .collect()
}

#[test]
fn the_follow_up_setting_is_queue_until_it_is_set_and_it_is_stored() {
    let harness = Harness::new(Vec::new());
    let defaults = harness.runtime.agent_settings();
    assert_eq!(defaults.follow_up_behavior, FollowUpBehavior::Queue);
    assert_eq!(
        serde_json::to_value(harness.runtime.settings_view()).unwrap()["follow_up_behavior"],
        "queue"
    );
    let view = harness
        .runtime
        .update_agent_settings(SettingsPatch {
            follow_up_behavior: Some(FollowUpBehavior::Steer),
            ..SettingsPatch::default()
        })
        .unwrap();
    assert_eq!(view.follow_up_behavior, FollowUpBehavior::Steer);
    // A change of another field leaves it as it is.
    harness
        .runtime
        .update_agent_settings(SettingsPatch {
            default_permission_mode: Some(PermissionMode::ReadOnly),
            ..SettingsPatch::default()
        })
        .unwrap();
    assert_eq!(
        harness.runtime.agent_settings().follow_up_behavior,
        FollowUpBehavior::Steer
    );
    let harness = harness.restart(Vec::new());
    assert_eq!(
        harness.runtime.agent_settings().follow_up_behavior,
        FollowUpBehavior::Steer
    );
    // A file that was written before the setting existed says `queue`.
    let file = Harness::account_root(&harness.root).join("agent-settings.json");
    fs::write(
        &file,
        r#"{"version": 1, "default_permission_mode": "guard"}"#,
    )
    .unwrap();
    let harness = harness.restart(Vec::new());
    assert_eq!(
        harness.runtime.agent_settings().follow_up_behavior,
        FollowUpBehavior::Queue
    );
}

#[test]
fn the_summary_names_the_open_turn_and_says_when_the_queue_is_paused() {
    let gate = Gate::new();
    let harness = Harness::new(vec![Step::text("끊길 답").gated_at_end(&gate)]);
    harness.session("s1");
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!((summary.open_turn_id, summary.queue_paused), (None, false));
    let Accepted::Started { turn_id, .. } = harness.prompt("s1", "시작") else {
        panic!("a prompt starts a run");
    };
    gate.wait_reached();
    queue(&harness, "s1", "대기");
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(summary.open_turn_id.as_deref(), Some(turn_id.as_str()));
    // A run that goes on does not pause anything.
    assert!(!summary.queue_paused);

    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(summary.status, SessionStatus::Interrupted);
    assert_eq!(summary.open_turn_id, None);
    assert!(summary.queue_paused);
    let json = serde_json::to_value(&summary).unwrap();
    assert_eq!(json["open_turn_id"], Value::Null);
    assert_eq!(json["queue_paused"], true);
    // Nothing waits any more: nothing is paused.
    harness
        .runtime
        .remove_queued("s1", summary.queued[0].timestamp)
        .unwrap();
    assert!(!harness.runtime.summary("s1").unwrap().queue_paused);
}

#[test]
fn a_steer_names_the_turn_that_is_open_or_is_refused_and_stores_nothing() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("첫 답").gated(&gate),
        Step::text("둘째 답"),
        Step::text("셋째 답"),
    ]);
    let dir = harness.session("s1");
    let Accepted::Started { turn_id, .. } = harness.prompt("s1", "시작") else {
        panic!("a prompt starts a run");
    };
    gate.wait_reached();
    // Not the turn that is open.
    assert_eq!(
        steer(&harness, "s1", "다른 턴", Some("another-turn")),
        Err(RuntimeError::TurnEnded)
    );
    assert!(session::load(&dir).unwrap().steering_messages.is_empty());
    // The one that is.
    assert!(matches!(
        steer(&harness, "s1", "이 턴", Some(&turn_id)),
        Ok(Accepted::Steered { .. })
    ));
    assert_eq!(session::load(&dir).unwrap().steering_messages.len(), 1);
    gate.release();
    harness.wait("s1");

    // The turn has ended: refused, and nothing is stored or written.
    let rows = harness.rows("s1").len();
    assert_eq!(
        steer(&harness, "s1", "끝난 턴", Some(&turn_id)),
        Err(RuntimeError::TurnEnded)
    );
    let record = session::load(&dir).unwrap();
    assert!(record.steering_messages.is_empty() && record.queued_messages.is_empty());
    assert_eq!(harness.rows("s1").len(), rows);
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    // The turn the session shows as open is the one a steer may name.
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(summary.open_turn_id, None);
}

#[test]
fn a_steer_that_names_the_ended_turn_of_a_stopped_session_is_refused() {
    let (harness, _gate) = stopped_with_waiting(Vec::new());
    let rows = harness.rows("s1").len();
    assert_eq!(
        steer(&harness, "s1", "늦은 끼어들기", Some("id2")),
        Err(RuntimeError::TurnEnded)
    );
    assert_eq!(harness.rows("s1").len(), rows);
    assert_eq!(harness.status("s1"), SessionStatus::Interrupted);
}

#[test]
fn send_now_takes_a_message_out_of_the_queue_and_steers_it() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("첫 답").gated_at_end(&gate),
        Step::text("둘째 답"),
        Step::text("셋째 답"),
        Step::text("넷째 답"),
    ]);
    let dir = harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    queue(&harness, "s1", "가");
    queue(&harness, "s1", "나");
    queue(&harness, "s1", "다");
    let stamps = queued_stamps(&harness, "s1");

    let Ok(Accepted::Steered { id }) = harness.runtime.send_queued_now("s1", stamps[1]) else {
        panic!("a message that waits in a run goes in as a steering message");
    };
    assert_eq!(queued_texts(&harness, "s1"), ["가", "다"]);
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(summary.steering.len(), 1);
    assert_eq!(
        (
            summary.steering[0].id.as_str(),
            summary.steering[0].text.as_str()
        ),
        (id.as_str(), "나")
    );
    let record = session::load(&dir).unwrap();
    assert_eq!(record.steering_messages.len(), 1);
    assert_eq!(record.queued_messages.len(), 2);
    // It is gone from the queue: neither a second send nor a removal finds it.
    assert_eq!(
        harness.runtime.send_queued_now("s1", stamps[1]),
        Err(RuntimeError::QueueConflict)
    );
    assert_eq!(
        harness.runtime.send_queued_now("s1", 1),
        Err(RuntimeError::QueueConflict)
    );
    assert_eq!(
        harness.runtime.remove_queued("s1", stamps[1]),
        Err(RuntimeError::QueueConflict)
    );
    assert_eq!(QUEUE_CONFLICT, RuntimeError::QueueConflict.to_string());

    gate.release();
    harness.wait("s1");
    // The steering message goes in at the end of the turn, the follow-ups
    // after it one by one.
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(user_texts(&requests[1].messages).last().unwrap(), "user:나");
    assert_eq!(user_texts(&requests[2].messages).last().unwrap(), "user:가");
    assert_eq!(user_texts(&requests[3].messages).last().unwrap(), "user:다");
    let rows = harness.rows("s1");
    let user = rows
        .iter()
        .filter(|row| row["role"] == "user")
        .map(|row| (text_of(row), row["metadata"]["steer"] == true))
        .collect::<Vec<_>>();
    assert_eq!(
        user,
        [
            ("시작".to_owned(), false),
            ("나".to_owned(), true),
            ("가".to_owned(), false),
            ("다".to_owned(), false)
        ]
    );
}

#[test]
fn send_now_on_a_stopped_session_sends_that_message_alone() {
    let (harness, _gate) = stopped_with_waiting(vec![Step::text("받았습니다")]);
    let stamps = queued_stamps(&harness, "s1");
    let Ok(Accepted::Started { .. }) = harness.runtime.send_queued_now("s1", stamps[0]) else {
        panic!("a stopped session runs the message that is sent now");
    };
    harness.wait("s1");
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        user_texts(&requests[1].messages)
            .iter()
            .filter(|text| text.starts_with("user:"))
            .map(String::as_str)
            .take(2)
            .collect::<Vec<_>>(),
        ["user:시작", "user:대기 하나"]
    );
    let sent = user_texts(&requests[1].messages).join("|");
    assert!(!sent.contains("대기 둘") && !sent.contains("방향"));
    // What else waited is still stored and still paused by nothing.
    assert_eq!(queued_texts(&harness, "s1"), ["대기 둘"]);
    assert_eq!(harness.runtime.summary("s1").unwrap().steering.len(), 1);
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn a_message_moves_to_every_position_and_to_the_end() {
    let gate = Gate::new();
    let harness = Harness::new(vec![Step::text("답").gated_at_end(&gate)]);
    let dir = harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    for text in ["가", "나", "다", "라"] {
        queue(&harness, "s1", text);
    }
    for from in 0..4 {
        // `to` of 4 is the end.
        for to in 0..=4 {
            let stamps = queued_stamps(&harness, "s1");
            let texts = queued_texts(&harness, "s1");
            // The message goes before the one that was at `to`; before
            // itself it stays.
            let mut expected = texts.clone();
            let item = expected.remove(from);
            let at = if to == 4 {
                expected.len()
            } else if to == from {
                from
            } else {
                expected.iter().position(|text| *text == texts[to]).unwrap()
            };
            expected.insert(at, item);
            harness
                .runtime
                .move_queued(
                    "s1",
                    stamps[from],
                    stamps.get(to).copied().filter(|_| to < 4),
                )
                .unwrap();
            assert_eq!(queued_texts(&harness, "s1"), expected, "{from} -> {to}");
            // The file says the same.
            let record = session::load(&dir).unwrap();
            assert_eq!(
                record
                    .queued_messages
                    .iter()
                    .map(|item| super::super::transcript::joined_text(&item.content))
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }
    // A message that is not waiting, or a place that is not: refused, and
    // the queue is what it was.
    let before = queued_texts(&harness, "s1");
    let stamps = queued_stamps(&harness, "s1");
    assert_eq!(
        harness.runtime.move_queued("s1", 1, None),
        Err(RuntimeError::QueueMoveConflict)
    );
    assert_eq!(
        harness.runtime.move_queued("s1", stamps[0], Some(1)),
        Err(RuntimeError::QueueMoveConflict)
    );
    assert_eq!(
        QUEUE_MOVE_CONFLICT,
        "The queue changed. Please try moving the message again."
    );
    assert_eq!(queued_texts(&harness, "s1"), before);
    // It works on a stopped session as well, and the stop leaves the order.
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    let stamps = queued_stamps(&harness, "s1");
    harness
        .runtime
        .move_queued("s1", stamps[3], Some(stamps[0]))
        .unwrap();
    let mut moved = before;
    let last = moved.pop().unwrap();
    moved.insert(0, last);
    assert_eq!(queued_texts(&harness, "s1"), moved);
}

#[test]
fn at_most_thirty_two_messages_wait_in_a_session() {
    let gate = Gate::new();
    let harness = Harness::new(vec![Step::text("답").gated_at_end(&gate)]);
    let dir = harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    // Follow-ups and steering messages count together.
    for number in 0..MAX_WAITING_MESSAGES - 2 {
        queue(&harness, "s1", &format!("대기 {number}"));
    }
    steer(&harness, "s1", "방향 하나", None).unwrap();
    steer(&harness, "s1", "방향 둘", None).unwrap();
    let held = |dir: &PathBuf| {
        let record = session::load(dir).unwrap();
        record.queued_messages.len() + record.steering_messages.len()
    };
    assert_eq!(held(&dir), MAX_WAITING_MESSAGES);
    assert_eq!(
        harness.send(
            "s1",
            Command::Queue {
                message: "하나 더".into()
            }
        ),
        Err(RuntimeError::QueueFull)
    );
    assert_eq!(
        steer(&harness, "s1", "하나 더", None),
        Err(RuntimeError::QueueFull)
    );
    assert_eq!(held(&dir), MAX_WAITING_MESSAGES);
    // Send now only moves one from a list to the other.
    let stamps = queued_stamps(&harness, "s1");
    harness.runtime.send_queued_now("s1", stamps[0]).unwrap();
    assert_eq!(held(&dir), MAX_WAITING_MESSAGES);
    // A message that is taken out makes room.
    harness.runtime.remove_queued("s1", stamps[1]).unwrap();
    queue(&harness, "s1", "자리가 났다");
    assert_eq!(held(&dir), MAX_WAITING_MESSAGES);
    assert_eq!(
        harness.send(
            "s1",
            Command::Queue {
                message: "또".into()
            }
        ),
        Err(RuntimeError::QueueFull)
    );
}

#[test]
fn continue_sends_two_steering_and_two_queued_messages_together_in_one_call() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("끊길 답").gated_at_end(&gate),
        Step::text("모두 받았습니다"),
    ]);
    harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    queue(&harness, "s1", "대기 하나");
    steer(&harness, "s1", "방향 하나", None).unwrap();
    queue(&harness, "s1", "대기 둘");
    steer(&harness, "s1", "방향 둘", None).unwrap();
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    // Nothing of it was sent by the stop.
    assert_eq!(harness.provider.requests().len(), 1);
    assert!(harness.runtime.summary("s1").unwrap().queue_paused);

    harness.send("s1", Command::Continue).unwrap();
    harness.wait("s1");
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2, "one call for all four");
    assert_eq!(
        user_texts(&requests[1].messages),
        [
            "user:시작",
            "user:방향 하나",
            "user:방향 둘",
            "user:대기 하나",
            "user:대기 둘"
        ]
    );
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(summary.status, SessionStatus::Idle);
    assert!(summary.queued.is_empty() && summary.steering.is_empty() && !summary.queue_paused);
}

#[test]
fn continue_without_anything_waiting_is_the_plain_retry() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("끊길 답").gated_at_end(&gate),
        Step::text("다시 한 답"),
    ]);
    harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    harness.send("s1", Command::Continue).unwrap();
    harness.wait("s1");
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(user_texts(&requests[1].messages), ["user:시작"]);
}

#[test]
fn a_new_message_after_a_stop_leaves_the_queue_unless_it_is_asked_to_clear_it() {
    // Without `clear_queue`: what waited stays stored and is not sent.
    let (harness, _gate) = stopped_with_waiting(vec![Step::text("새 답")]);
    assert!(matches!(
        harness.send(
            "s1",
            Command::Queue {
                message: "새 메시지".into()
            }
        ),
        Ok(Accepted::Started { .. })
    ));
    harness.wait("s1");
    let sent = user_texts(&harness.provider.requests()[1].messages).join("|");
    assert!(sent.contains("user:새 메시지"));
    assert!(!sent.contains("대기") && !sent.contains("방향"));
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!((summary.queued.len(), summary.steering.len()), (2, 1));
    assert!(!summary.queue_paused, "the session is not stopped any more");

    // With it: they are removed, from the file as well, before the message.
    let (harness, _gate) = stopped_with_waiting(vec![Step::text("새 답")]);
    let dir = harness.runtime.open_session("s1", None).unwrap().dir;
    assert!(matches!(
        harness.runtime.command_clearing_queue(
            "s1",
            Command::Queue {
                message: "새 메시지".into()
            }
        ),
        Ok(Accepted::Started { .. })
    ));
    harness.wait("s1");
    let sent = user_texts(&harness.provider.requests()[1].messages).join("|");
    assert!(sent.contains("user:새 메시지"));
    assert!(!sent.contains("대기") && !sent.contains("방향"));
    let record = session::load(&dir).unwrap();
    assert!(record.queued_messages.is_empty() && record.steering_messages.is_empty());
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    // The rows hold none of the messages that were removed.
    let rows = harness.rows("s1");
    assert!(!rows.iter().any(|row| row["role"] == "steering"));
    assert!(rows
        .iter()
        .filter(|row| row["role"] == "user")
        .all(|row| !text_of(row).contains("대기")));
}

#[test]
fn clearing_the_queue_does_nothing_to_a_message_that_only_waits_behind_a_run() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("답").gated_at_end(&gate),
        Step::text("둘째"),
    ]);
    harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    queue(&harness, "s1", "먼저 온 것");
    assert_eq!(
        harness.runtime.command_clearing_queue(
            "s1",
            Command::Queue {
                message: "나중에 온 것".into()
            }
        ),
        Ok(Accepted::Queued)
    );
    assert_eq!(queued_texts(&harness, "s1"), ["먼저 온 것", "나중에 온 것"]);
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
}

#[test]
fn a_message_after_a_stopped_answer_tells_the_model_it_replaces_the_interrupted_request() {
    let (harness, _gate) = stopped_with_waiting(vec![Step::text("새 답")]);
    harness
        .send(
            "s1",
            Command::Queue {
                message: "새 요청".into(),
            },
        )
        .unwrap();
    harness.wait("s1");
    let notes = requests_noted(&harness);
    assert_eq!(notes.len(), 1);
    let expected = "This message replaces the request the user interrupted. The interrupted \
request is given below only as context for understanding this message. Do not answer both \
requests, neither separately nor merged: answer this message only.\n\
<interrupted_request>\n시작\n</interrupted_request>";
    assert_eq!(notes[0]["content"], expected);
    // It stands right after the new user message, before the model is asked.
    let rows = harness.rows("s1");
    let position = rows
        .iter()
        .position(|row| row["kind"] == INTERRUPTED_REQUEST_KIND)
        .unwrap();
    assert_eq!(rows[position - 1]["role"], "user");
    assert_eq!(text_of(&rows[position - 1]), "새 요청");
    let request = &harness.provider.requests()[1];
    let texts = user_texts(&request.messages);
    let at = texts
        .iter()
        .position(|text| text == "user:새 요청")
        .unwrap();
    assert_eq!(
        texts[at + 1],
        format!("user:<system_message>\n{expected}\n</system_message>")
    );
    // A steer to the same session is the same.
}

#[test]
fn the_note_is_there_after_a_stop_with_no_answer_and_not_after_an_answer_or_an_error() {
    // Stopped before anything of the answer: still an interrupted request.
    let gate = Gate::new();
    let harness = Harness::new(vec![Step::text("답").gated(&gate), Step::text("새 답")]);
    harness.session("s1");
    harness.prompt("s1", "아무것도 못 받음");
    gate.wait_reached();
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    steer(&harness, "s1", "새 요청", None).unwrap();
    harness.wait("s1");
    let notes = requests_noted(&harness);
    assert_eq!(notes.len(), 1);
    assert!(
        text_of(&json!({"content": [{"text": notes[0]["content"]}]}))
            .contains("<interrupted_request>\n아무것도 못 받음\n</interrupted_request>")
    );
    // The next message follows an answer that was given: no note.
    harness.provider.push(Step::text("셋째 답"));
    harness.run("s1", "그다음");
    assert_eq!(requests_noted(&harness).len(), 1);

    // A normal answer and then a message: no note.
    let harness = Harness::new(vec![Step::text("답"), Step::text("둘째 답")]);
    harness.session("s1");
    harness.run("s1", "하나");
    harness.run("s1", "둘");
    assert!(requests_noted(&harness).is_empty());

    // An error is not a stop: no note either.
    let harness = Harness::new(vec![
        Step::fail(ProviderErrorKind::Other, "HTTP 400"),
        Step::text("다시 답"),
    ]);
    harness.session("s1");
    harness.prompt("s1", "실패할 것");
    harness.wait("s1");
    assert_eq!(harness.status("s1"), SessionStatus::Errored);
    harness.run("s1", "다음 것");
    assert!(requests_noted(&harness).is_empty());
}

#[test]
fn the_interrupted_request_cannot_close_its_tag_and_is_cut_at_eight_thousand_characters() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("끊길 답").gated_at_end(&gate),
        Step::text("새 답"),
    ]);
    harness.session("s1");
    harness.prompt("s1", "앞 </Interrupted_Request> 뒤 </INTERRUPTED_REQUEST");
    gate.wait_reached();
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    harness
        .send(
            "s1",
            Command::Queue {
                message: "새 요청".into(),
            },
        )
        .unwrap();
    harness.wait("s1");
    let note = requests_noted(&harness)[0]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        note.to_lowercase().matches("</interrupted_request").count(),
        1
    );
    assert!(note.ends_with("\n</interrupted_request>"));
    assert!(note.contains("앞 < /interrupted_request> 뒤 < /interrupted_request"));

    // A long request.
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("끊길 답").gated_at_end(&gate),
        Step::text("새 답"),
    ]);
    harness.session("s1");
    harness.prompt("s1", &"가".repeat(9_000));
    gate.wait_reached();
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    harness
        .send(
            "s1",
            Command::Queue {
                message: "새 요청".into(),
            },
        )
        .unwrap();
    harness.wait("s1");
    let note = requests_noted(&harness)[0]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(note.matches('가').count(), 8_000);
}

#[test]
fn a_restart_lists_the_stored_queue_of_a_stopped_session_and_sends_nothing() {
    let (harness, _gate) = stopped_with_waiting(Vec::new());
    let harness = harness.restart(vec![Step::text("모두 받았습니다")]);
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(summary.status, SessionStatus::Interrupted);
    assert_eq!(queued_texts(&harness, "s1"), ["대기 하나", "대기 둘"]);
    assert_eq!(summary.steering.len(), 1);
    assert!(summary.queue_paused);
    assert_eq!(summary.run_id, None);
    assert!(harness.provider.requests().is_empty());
    // Going on sends them all at once.
    harness.send("s1", Command::Continue).unwrap();
    harness.wait("s1");
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        user_texts(&requests[0].messages),
        ["user:시작", "user:방향", "user:대기 하나", "user:대기 둘"]
    );
}

#[test]
fn a_restart_lists_the_stored_queue_of_an_errored_session_and_a_retry_that_ends_goes_on_with_it() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::fail(ProviderErrorKind::Other, "HTTP 400").gated(&gate)
    ]);
    harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    queue(&harness, "s1", "나중에");
    gate.release();
    harness.wait("s1");
    assert_eq!(harness.status("s1"), SessionStatus::Errored);
    // The error sent nothing.
    assert_eq!(queued_texts(&harness, "s1"), ["나중에"]);
    assert_eq!(harness.provider.requests().len(), 1);

    let harness = harness.restart(vec![Step::text("다시 답"), Step::text("나중 것도 답")]);
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(summary.status, SessionStatus::Errored);
    assert_eq!(queued_texts(&harness, "s1"), ["나중에"]);
    assert!(!summary.queue_paused);
    assert!(harness.provider.requests().is_empty());
    // The retry ends normally: the queue goes on after it.
    harness.send("s1", Command::Continue).unwrap();
    harness.wait("s1");
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        user_texts(&requests[1].messages).last().unwrap(),
        "user:나중에"
    );
    assert!(queued_texts(&harness, "s1").is_empty());
}

#[test]
fn a_restart_lists_the_stored_queue_of_an_idle_session_and_a_new_message_does_not_send_it() {
    let harness = Harness::new(vec![Step::text("답")]);
    let dir = harness.session("s1");
    harness.run("s1", "시작");
    let mut record = session::load(&dir).unwrap();
    record.queued_messages.push(QueuedMessage {
        intake_id: String::new(),
        routine_notification: None,
        timestamp: 5,
        content: vec![ContentPart::text("남은 것")],
        attachments: Vec::new(),
        notes: Vec::new(),
    });
    session::save(&dir, &record).unwrap();
    let harness = harness.restart(vec![Step::text("둘째 답")]);
    assert_eq!(queued_texts(&harness, "s1"), ["남은 것"]);
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    assert!(harness.provider.requests().is_empty());
    // The session was not stopped: the note is not there, the queue stays.
    harness.run("s1", "새 질문");
    let sent = user_texts(&harness.provider.requests()[0].messages).join("|");
    assert!(sent.contains("user:새 질문") && !sent.contains("남은 것"));
    assert_eq!(queued_texts(&harness, "s1"), ["남은 것"]);
    assert!(requests_noted(&harness).is_empty());
}
