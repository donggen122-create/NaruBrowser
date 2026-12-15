//! A steering message cuts the model call that is going on short
//! (docs/CEF_R9_SESSIONS.md, 3): what the provider had finished is kept as
//! an answer that ended by itself, the rest is dropped, and the model is
//! asked again with the message.

use super::super::provider::StreamEvent;
use super::super::runloop::{apply_stream_event, finished_content};
use super::super::runtime::LiveMessage;
use super::*;

/// A harness of the product: a steering message cuts a model call short.
fn harness(steps: Vec<Step>) -> Harness {
    Harness::at(TestDir::new(), steps, |options| {
        options.steer_preempts = true;
    })
}

fn steer(harness: &Harness, id: &str, text: &str) -> Accepted {
    harness
        .send(
            id,
            Command::Steer {
                message: text.into(),
                expected_turn_id: None,
            },
        )
        .unwrap()
}

fn text(text: &str) -> AssistantContent {
    AssistantContent::Text {
        text: text.into(),
        phase: None,
    }
}

/// Waits until the screen would show something of the answer that is
/// being written.
fn streaming(harness: &Harness, id: &str) {
    eventually(|| {
        harness
            .runtime
            .summary(id)
            .unwrap()
            .live
            .is_some_and(|live| !live.parts.is_empty())
    });
}

fn assistant_rows(rows: &[Value]) -> Vec<&Value> {
    rows.iter()
        .filter(|row| row["role"] == "assistant")
        .collect()
}

#[test]
fn a_steering_message_cuts_an_answer_that_is_being_written_and_the_piece_is_dropped() {
    let harness = harness(vec![
        Step::hang().after_streaming(vec![text("쓰다 만 답")]),
        Step::text("방향을 바꾼 답"),
    ]);
    harness.session("s1");
    harness.prompt("s1", "시작");
    streaming(&harness, "s1");

    assert!(matches!(
        steer(&harness, "s1", "방향 전환"),
        Accepted::Steered { .. }
    ));
    harness.wait("s1");
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    let rows = harness.rows("s1");
    // The piece that was being written is nowhere: no row, and nothing
    // that says the call was stopped.
    let answers = assistant_rows(&rows);
    assert_eq!(answers.len(), 1);
    assert_eq!(text_of(answers[0]), "방향을 바꾼 답");
    assert_eq!(answers[0]["stopReason"], "stop");
    assert!(answers[0].get("errorMessage").is_none_or(Value::is_null));
    // One turn, and the message went in with the second call.
    assert_eq!(
        shape(&rows)
            .iter()
            .filter(|role| role.as_str() == "turn-lifecycle:start")
            .count(),
        1
    );
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(user_texts(&requests[0].messages), ["user:시작"]);
    assert_eq!(
        user_texts(&requests[1].messages),
        ["user:시작", "user:방향 전환"]
    );
    assert!(harness.runtime.summary("s1").unwrap().live.is_none());
}

#[test]
fn what_the_provider_had_finished_is_kept_and_a_finished_tool_call_is_run() {
    let gate = Gate::new();
    let harness = harness(vec![
        Step::content(vec![
            text("먼저 시각을 봅니다."),
            AssistantContent::ToolCall {
                id: "c1".into(),
                name: "get_time".into(),
                arguments: json!({}),
            },
        ])
        .gated_at_end(&gate),
        Step::text("마지막 답"),
    ]);
    harness.session("s1");
    harness.prompt("s1", "시작");
    // Everything was streamed to its end; the provider has not said that
    // the answer is complete yet.
    gate.wait_reached();
    steer(&harness, "s1", "간단히만");
    harness.wait("s1");

    let rows = harness.rows("s1");
    let answers = assistant_rows(&rows);
    assert_eq!(answers.len(), 2);
    // The first answer is kept as one that ended by itself, with its call.
    assert_eq!(answers[0]["stopReason"], "toolUse");
    assert!(answers[0].get("errorMessage").is_none_or(Value::is_null));
    assert_eq!(text_of(answers[0]), "먼저 시각을 봅니다.");
    assert_eq!(answers[0]["content"][1]["type"], "toolCall");
    // The call was run, and its result and the message are in the next request.
    let outcome = results(&rows);
    assert_eq!(outcome.len(), 1);
    assert_eq!((outcome[0].0.as_str(), outcome[0].1), ("c1", false));
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    let second = user_texts(&requests[1].messages);
    assert_eq!(second[0], "user:시작");
    assert_eq!(second[1], "assistant");
    assert!(second[2].starts_with("result:"));
    assert_eq!(second[3], "user:간단히만");
    assert_eq!(text_of(answers[1]), "마지막 답");
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn an_answer_that_was_written_to_its_end_is_kept_and_the_turn_goes_on() {
    let gate = Gate::new();
    let harness = harness(vec![
        Step::final_answer("다 쓴 답").gated_at_end(&gate),
        Step::final_answer("고쳐 쓴 답"),
    ]);
    harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    steer(&harness, "s1", "한 줄 더");
    harness.wait("s1");

    let rows = harness.rows("s1");
    let answers = assistant_rows(&rows);
    assert_eq!(
        answers.iter().map(|row| text_of(row)).collect::<Vec<_>>(),
        ["다 쓴 답", "고쳐 쓴 답"]
    );
    assert_eq!(answers[0]["stopReason"], "stop");
    // The turn did not end with the first answer.
    let roles = shape(&rows);
    assert_eq!(
        roles
            .iter()
            .filter(|role| role.as_str() == "turn-lifecycle:end")
            .count(),
        1
    );
    assert_eq!(roles.last().unwrap(), "turn-lifecycle:end");
    assert_eq!(harness.provider.requests().len(), 2);
}

#[test]
fn a_message_sent_now_out_of_the_queue_cuts_the_call_too() {
    let harness = harness(vec![
        Step::hang().after_streaming(vec![text("쓰다 만 답")]),
        Step::text("바로 받은 답"),
    ]);
    harness.session("s1");
    harness.prompt("s1", "시작");
    streaming(&harness, "s1");
    assert_eq!(
        harness.send(
            "s1",
            Command::Queue {
                message: "기다리던 말".into()
            }
        ),
        Ok(Accepted::Queued)
    );
    let stamp = harness.runtime.summary("s1").unwrap().queued[0].timestamp;
    assert!(matches!(
        harness.runtime.send_queued_now("s1", stamp),
        Ok(Accepted::Steered { .. })
    ));
    harness.wait("s1");
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        user_texts(&requests[1].messages),
        ["user:시작", "user:기다리던 말"]
    );
    assert!(harness.runtime.summary("s1").unwrap().queued.is_empty());
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn a_stop_that_comes_with_the_message_stops_the_run() {
    let harness = harness(vec![Step::hang().after_streaming(vec![text("쓰다 만 답")])]);
    harness.session("s1");
    harness.prompt("s1", "시작");
    streaming(&harness, "s1");
    // The message cuts the call, and the stop is stronger.
    let session = harness.runtime.summary("s1").unwrap();
    assert_eq!(session.status, SessionStatus::Running);
    steer(&harness, "s1", "방향 전환");
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    assert_eq!(harness.status("s1"), SessionStatus::Interrupted);
    // The message was not lost: it waits like any that a stop finds.
    let summary = harness.runtime.summary("s1").unwrap();
    let waiting = summary.steering.len() + harness.provider.requests().len();
    assert!(waiting >= 2, "{summary:?}");
}

#[test]
fn only_the_parts_the_provider_finished_are_kept() {
    let mut live = LiveMessage {
        timestamp: 1,
        parts: Vec::new(),
        finished: Vec::new(),
    };
    let events = [
        StreamEvent::ThinkingStart { index: 0 },
        StreamEvent::ThinkingDelta {
            index: 0,
            delta: "생각".into(),
        },
        StreamEvent::ThinkingEnd { index: 0 },
        StreamEvent::TextStart {
            index: 1,
            phase: None,
        },
        StreamEvent::TextDelta {
            index: 1,
            delta: "끝난 글".into(),
        },
        StreamEvent::TextEnd { index: 1 },
        // A call whose arguments had all come, one whose had not.
        StreamEvent::ToolCallStart {
            index: 2,
            id: "c1".into(),
            name: "get_time".into(),
        },
        StreamEvent::ToolCallEnd {
            index: 2,
            arguments: json!({}),
        },
        StreamEvent::ToolCallStart {
            index: 3,
            id: "c2".into(),
            name: "read_file".into(),
        },
        StreamEvent::ToolCallDelta {
            index: 3,
            delta: "{\"path\": ".into(),
        },
        // A piece of text that was still being written.
        StreamEvent::TextStart {
            index: 4,
            phase: None,
        },
        StreamEvent::TextDelta {
            index: 4,
            delta: "쓰다 만".into(),
        },
    ];
    for event in &events {
        apply_stream_event(&mut live, event);
    }
    assert_eq!(
        finished_content(Some(live)),
        [
            AssistantContent::Thinking {
                thinking: "생각".into()
            },
            text("끝난 글"),
            AssistantContent::ToolCall {
                id: "c1".into(),
                name: "get_time".into(),
                arguments: json!({}),
            },
        ]
    );
    assert!(finished_content(None).is_empty());
}
