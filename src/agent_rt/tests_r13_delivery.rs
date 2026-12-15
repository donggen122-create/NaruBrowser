//! Delivery of background child results across parent turns and restarts.
use super::super::transcript::SubagentDone;
use super::*;

const DONE: &str = "<subagent_done task_id=\"child\" status=\"idle\">answer</subagent_done>";

fn parent_and_child(harness: &Harness) -> PathBuf {
    let parent = harness.session("parent");
    harness
        .runtime
        .create_session_with_parent(
            NewSession {
                id: "child".into(),
                model: model(),
                project_id: None,
                permission_mode: None,
                final_confirm: false,
                routine_id: None,
                permission: Default::default(),
            },
            Some(("parent".into(), session::load(&parent).unwrap().cwd)),
        )
        .unwrap();
    parent
}

fn deliver(
    harness: &Harness,
    parent: &str,
    event_id: &str,
    status: &str,
    text: &str,
) -> Result<(), RuntimeError> {
    harness.runtime.deliver_subagent_event(
        parent,
        event_id,
        SubagentDone {
            task_id: "child".into(),
            description: "inspect".into(),
            status: status.into(),
        },
        text.into(),
    )
}

fn done_rows(harness: &Harness) -> Vec<Value> {
    harness
        .rows("parent")
        .into_iter()
        .filter(|row| row["kind"] == "subagent_done")
        .collect()
}

#[test]
fn subagent_delivery_wakes_an_idle_parent_and_retries_are_idempotent() {
    let harness = Harness::new(vec![Step::text("received")]);
    parent_and_child(&harness);
    harness.session("other");
    assert!(matches!(
        deliver(&harness, "other", "r1", "idle", DONE),
        Err(RuntimeError::Invalid(_))
    ));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| deliver(&harness, "parent", "r1", "idle", DONE).unwrap());
        }
    });
    harness.wait("parent");
    let rows = done_rows(&harness);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0],
        json!({
            "id": rows[0]["id"], "timestamp": rows[0]["timestamp"], "role": "system-message",
            "kind": "subagent_done", "subagent_done": {"task_id": "child", "description": "inspect", "status": "idle"}
        })
    );
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(user_texts(&requests[0].messages), [format!("user:{DONE}")]);
    let harness = harness.restart(vec![]);
    deliver(&harness, "parent", "r1", "idle", DONE).unwrap();
    assert!(harness.provider.requests().is_empty());
    assert_eq!(done_rows(&harness), rows);
}

#[test]
fn subagent_delivery_during_a_run_joins_the_next_request_once_in_order() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::text("working").gated(&gate),
        Step::text("received"),
    ]);
    parent_and_child(&harness);
    harness.prompt("parent", "begin");
    gate.wait_reached();
    for (id, text) in [("r1/a", "first"), ("r1/a", "duplicate"), ("r1/b", "second")] {
        deliver(&harness, "parent", id, "waiting_approval", text).unwrap();
    }
    deliver(&harness, "parent", "r1", "idle", DONE).unwrap();
    let summary = harness.runtime.summary("parent").unwrap();
    assert!(summary.queued.is_empty() && summary.steering.is_empty());
    gate.release();
    harness.wait("parent");
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        user_texts(&requests[1].messages),
        [
            "user:begin",
            "assistant",
            "user:first",
            "user:second",
            &format!("user:{DONE}")
        ]
    );
    assert_eq!(done_rows(&harness).len(), 3);
    assert_eq!(
        harness
            .rows("parent")
            .iter()
            .filter(|row| row["event"] == "start")
            .count(),
        1
    );
}

#[test]
fn subagent_delivery_to_a_stopped_parent_waits_for_an_explicit_continue_after_restart() {
    let harness = Harness::new(vec![Step::hang()]);
    let dir = parent_and_child(&harness);
    harness.prompt("parent", "begin");
    eventually(|| !harness.provider.requests().is_empty());
    harness.send("parent", Command::Interrupt).unwrap();
    harness.wait("parent");
    deliver(&harness, "parent", "r1", "idle", DONE).unwrap();
    assert_eq!(harness.status("parent"), SessionStatus::Interrupted);
    assert_eq!(
        session::load(&dir).unwrap().pending_subagent_events.len(),
        1
    );
    let harness = harness.restart(vec![Step::text("resumed")]);
    assert!(harness
        .runtime
        .resume_after_restart(&|_| Some(SessionSettings::default()))
        .is_empty());
    harness
        .runtime
        .start_pending_subagent_events("parent")
        .unwrap();
    assert!(harness.provider.requests().is_empty());
    harness.send("parent", Command::Continue).unwrap();
    harness.wait("parent");
    assert_eq!(done_rows(&harness).len(), 1);
    assert!(session::load(&dir)
        .unwrap()
        .pending_subagent_events
        .is_empty());
}

#[test]
fn subagent_delivery_survives_a_suspended_parent_without_answering_its_question() {
    let harness = Harness::new(vec![Step::tool_call(
        "q",
        super::super::tools::ASK_USER_QUESTION,
        json!({"questions": [{"question": "Which?", "header": "choice",
            "options": [{"label": "left"}, {"label": "right"}]}]}),
    )]);
    parent_and_child(&harness);
    harness.prompt("parent", "ask");
    let asked = r4::waiting(&harness, "parent");
    deliver(&harness, "parent", "r1", "idle", DONE).unwrap();
    let harness = harness.restart(vec![Step::text("received")]);
    assert!(harness
        .runtime
        .resume_after_restart(&|_| Some(SessionSettings::default()))
        .is_empty());
    assert_eq!(
        harness.runtime.summary("parent").unwrap().suspension,
        Some(asked.clone())
    );
    r4::answer(
        &harness,
        "parent",
        &asked,
        json!({"answers": [{"header": "choice", "answer": "left"}]}),
    );
    harness.wait("parent");
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 1);
    let messages = user_texts(&requests[0].messages);
    assert!(messages[2].starts_with("result:"));
    assert_eq!(messages[3], format!("user:{DONE}"));
}

#[test]
fn subagent_delivery_recovers_idle_backlog_and_an_already_appended_receipt() {
    let harness = Harness::at(TestDir::new(), vec![], |options| {
        options.max_concurrent_runs = 0
    });
    let dir = parent_and_child(&harness);
    assert_eq!(
        deliver(&harness, "parent", "r1", "idle", DONE),
        Err(RuntimeError::RunLimit)
    );
    let pending = session::load(&dir).unwrap().pending_subagent_events;
    let harness = harness.restart(vec![Step::text("received")]);
    assert!(harness.runtime.resume_after_restart(&|_| None).is_empty());
    assert_eq!(
        harness
            .runtime
            .resume_after_restart(&|_| Some(SessionSettings::default())),
        ["parent"]
    );
    harness.wait("parent");
    assert_eq!(done_rows(&harness).len(), 1);

    // Restore the old queue beside the new transcript, as if the process
    // exited after the JSONL append and before the queue save.
    let harness = harness.restart(vec![]);
    let mut record = session::load(&dir).unwrap();
    record.pending_subagent_events = pending;
    session::save(&dir, &record).unwrap();
    assert!(harness
        .runtime
        .resume_after_restart(&|_| Some(SessionSettings::default()))
        .is_empty());
    assert!(session::load(&dir)
        .unwrap()
        .pending_subagent_events
        .is_empty());
    deliver(&harness, "parent", "r1", "idle", DONE).unwrap();
    assert_eq!(done_rows(&harness).len(), 1);
    assert!(harness.provider.requests().is_empty());
}

#[test]
fn subagent_wait_claims_a_pending_push_before_the_next_model_request() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::tool_call("time", "get_time", json!({})).gated(&gate),
        Step::text("received"),
    ]);
    let dir = parent_and_child(&harness);
    harness.prompt("parent", "work");
    gate.wait_reached();
    deliver(&harness, "parent", "r1/a", "waiting_approval", "unclaimed").unwrap();
    deliver(&harness, "parent", "r1", "idle", DONE).unwrap();

    harness
        .runtime
        .claim_subagent_events("parent", &[("child".into(), "r1".into())])
        .unwrap();
    let stored = session::load(&dir).unwrap().pending_subagent_events;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].done.child_run_id, "r1/a");
    gate.release();
    harness.wait("parent");

    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    let messages = user_texts(&requests[1].messages);
    assert!(messages.iter().any(|text| text == "user:unclaimed"));
    assert!(!messages.iter().any(|text| text.contains(DONE)));
    let rows = done_rows(&harness);
    assert_eq!(rows.len(), 1);
    // A later explicit wait must leave a push already delivered to the model intact.
    harness
        .runtime
        .claim_subagent_events("parent", &[("child".into(), "r1/a".into())])
        .unwrap();
    assert_eq!(done_rows(&harness), rows);
}

#[test]
fn stopping_an_idle_parent_with_a_full_run_limit_preserves_its_backlog_until_continue() {
    let harness = Harness::at(TestDir::new(), vec![Step::hang()], |options| {
        options.max_concurrent_runs = 1;
    });
    harness.session("blocker");
    let dir = parent_and_child(&harness);
    harness.prompt("blocker", "occupy the only slot");
    eventually(|| !harness.provider.requests().is_empty());
    assert_eq!(
        deliver(&harness, "parent", "r1", "idle", DONE),
        Err(RuntimeError::RunLimit)
    );
    assert_eq!(harness.status("parent"), SessionStatus::Idle);
    harness.send("parent", Command::Interrupt).unwrap();
    harness.send("blocker", Command::Interrupt).unwrap();
    harness.wait("blocker");
    harness
        .runtime
        .start_pending_subagent_events("parent")
        .unwrap();
    assert_eq!(harness.status("parent"), SessionStatus::Interrupted);
    assert_eq!(harness.provider.requests().len(), 1);
    assert!(done_rows(&harness).is_empty());
    assert_eq!(
        session::load(&dir).unwrap().pending_subagent_events.len(),
        1
    );

    let harness = harness.restart(vec![Step::text("received")]);
    assert!(harness
        .runtime
        .resume_after_restart(&|_| Some(SessionSettings::default()))
        .is_empty());
    assert!(harness.provider.requests().is_empty());
    harness.send("parent", Command::Continue).unwrap();
    harness.wait("parent");
    assert_eq!(done_rows(&harness).len(), 1);
    assert_eq!(harness.provider.requests().len(), 1);
}
