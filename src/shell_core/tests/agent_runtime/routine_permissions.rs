use super::*;

#[test]
fn routine_permission_mode_commands_keep_the_read_only_rules_and_refuse_an_ask() {
    let (shell, outside) = shell_writing(TestProfile::new(), Scenario::PermWrite);
    assert!(matches!(
        send(&shell.handle, permission_routine_command("guarded")),
        Err(CommandError::BadCommand)
    ));
    let id = permission_routine(&shell, "guard");
    send(
        &shell.handle,
        json!({"type": "ai_routine_update", "id": id,
        "permission_mode": "read-only", "tool_mode": "read"}),
    )
    .unwrap();
    let ai = state(&shell.handle).1;
    assert_eq!(
        routine(&ai, PERMISSION_ROUTINE)["permission_mode"],
        "read-only"
    );
    send(
        &shell.handle,
        json!({"type": "ai_permission_settings_set",
        "tool_rules": [{"pattern": "write_file", "action": "ask"}]}),
    )
    .unwrap();
    run_permission_routine(&shell, &id);
    let ai = routine_history(&shell, 1, "completed");
    let history = runs(&ai, PERMISSION_ROUTINE);
    let conversation = history[0]["conversation_id"].as_str().unwrap();
    let record = stored_session(&shell, conversation);
    assert_eq!(record["permission_mode"], "read-only");
    assert_eq!(record["final_confirm"], false);
    assert_eq!(
        record["permission"]["rules"]["deny"],
        json!([
            {"type": "browser", "action": "modify"}, {"type": "browser", "action": "download"}
        ])
    );
    assert_ne!(
        ai["tasks"]["attention"]["session"]["conversation_id"],
        conversation
    );
    assert!(tool_results(&shell, conversation)
        .iter()
        .any(|(_, error, text)| *error && text.contains("blocked by policy")));
    assert!(std::fs::read_dir(outside).unwrap().next().is_none());
}

#[test]
fn routine_permission_mode_guard_approval_parks_and_completes_the_same_entry() {
    let (shell, _) = shell_writing(TestProfile::new(), Scenario::PermWrite);
    let id = permission_routine(&shell, "guard");
    run_permission_routine(&shell, &id);
    let ai = routine_history(&shell, 1, "waiting");
    let history = runs(&ai, PERMISSION_ROUTINE);
    let parked = &history[0];
    let conversation = parked["conversation_id"].as_str().unwrap();
    let record = stored_session(&shell, conversation);
    assert_eq!(record["permission_mode"], "guard");
    assert_eq!(record["final_confirm"], true);
    assert!(record.get("permission").is_none());
    let attention = &ai["tasks"]["attention"]["session"];
    assert_eq!(attention["conversation_id"], conversation);
    assert_eq!(attention["kind"], "approval");
    assert_eq!(ai["routines"]["last_finished"], Value::Null);

    ask(&shell, "별도 사용자 요청", false).unwrap();
    let user = conversation_id(&waiting(&shell));
    assert_ne!(user, conversation);
    resolve(
        &shell,
        conversation,
        &json!({"id": attention["suspension_id"]}),
        json!({"verdict": "allow", "always": true}),
    )
    .unwrap();
    let ai = routine_history(&shell, 1, "completed");
    let history = runs(&ai, PERMISSION_ROUTINE);
    let finished = &history[0];
    assert_eq!(finished["conversation_id"], conversation);
    assert_eq!(finished["started_at_ms"], parked["started_at_ms"]);
    assert_eq!(
        ai["routines"]["last_finished"]["conversation_id"],
        conversation
    );
    assert_eq!(
        ai["routines"]["last_finished"]["finished_at_ms"],
        finished["finished_at_ms"]
    );
    assert_eq!(ai["tasks"]["last_finished"], Value::Null);
}

#[test]
fn routine_permission_mode_full_access_parks_for_final_confirmation() {
    let time = FakeTime::new(kst(12, 8, 0));
    let first = routine_shell_at(TestProfile::new(), Scenario::Slow, &time, true);
    let id = permission_routine(&first, "full-access");
    run_permission_routine(&first, &id);
    first.clock.wait_sleeping();
    let ai = state(&first.handle).1;
    let conversation = ai["routines"]["running"]["conversation_id"]
        .as_str()
        .unwrap();
    std::fs::write(
        session_dir(&first, conversation).join("tmp/r4-confirm.png"),
        crate::file_attach::samples::png(4, 4),
    )
    .unwrap();
    first.handle.shutdown();
    let Shell { profile, .. } = first;
    let shell = routine_shell_at(profile, Scenario::PermConfirm, &time, false);
    let ai = routine_history(&shell, 1, "waiting");
    let attention = &ai["tasks"]["attention"]["session"];
    assert_eq!(attention["conversation_id"], conversation);
    assert_eq!(attention["kind"], "action-confirmation");
    let record = stored_session(&shell, attention["conversation_id"].as_str().unwrap());
    assert_eq!(record["permission_mode"], "full-access");
    assert_eq!(record["final_confirm"], true);
    assert!(record.get("permission").is_none());
}

#[test]
fn routine_permission_mode_waits_across_restart_and_the_next_scheduled_run_starts() {
    let now = kst(12, 8, 0);
    let time = FakeTime::new(now);
    let first = routine_shell_at(TestProfile::new(), Scenario::PermAsk, &time, false);
    let id = permission_routine(&first, "guard");
    run_permission_routine(&first, &id);
    let ai = routine_history(&first, 1, "waiting");
    let first_attention = ai["tasks"]["attention"]["session"].clone();
    let conversation = first_attention["conversation_id"].as_str().unwrap();
    assert_eq!(first_attention["kind"], "ask-user-question");
    set_wall(&first.handle, &time, now + MINUTE);
    let ai = routine_history(&first, 2, "waiting");
    let history = runs(&ai, PERMISSION_ROUTINE);
    let later = history[0]["conversation_id"].as_str().unwrap();
    assert_ne!(later, conversation);
    assert_eq!(history[1]["conversation_id"], conversation);
    let record = stored_session(&first, later);
    assert!(record["system_prompt"]
        .as_str()
        .unwrap()
        .contains("Still waiting for the user's answer."));
    first.handle.shutdown();
    assert_eq!(stored_session(&first, conversation)["status"], "suspended");
    let Shell { profile, .. } = first;

    let second = routine_shell_at(profile, Scenario::PermAsk, &time, false);
    let ai = routine_history(&second, 2, "waiting");
    assert_eq!(ai["tasks"]["attention"]["session"], first_attention);
    assert_eq!(ai["routines"]["last_finished"], Value::Null);
    set_wall(&second.handle, &time, now + MINUTE + 10);
    resolve(
        &second,
        conversation,
        &json!({"id": first_attention["suspension_id"]}),
        json!({"answers": [{"header": "형식", "answer": "표"},
            {"header": "포함", "answer": "요약, 출처"}]}),
    )
    .unwrap();
    let ai = routine_history(&second, 2, "completed");
    let history = runs(&ai, PERMISSION_ROUTINE);
    assert_eq!(history[0]["conversation_id"], conversation);
    assert_eq!(history[0]["started_at_ms"], now);
    assert_eq!(history[0]["finished_at_ms"], now + MINUTE + 10);
    assert_eq!(history[1]["conversation_id"], later);
    assert_eq!(history[1]["status"], "waiting");
    assert_eq!(
        ai["routines"]["last_finished"]["conversation_id"],
        conversation
    );
    send(
        &second.handle,
        json!({"type": "ai_select_conversation", "id": later}),
    )
    .unwrap();
    send(&second.handle, json!({"type": "ai_cancel"})).unwrap();
    let ai = routine_history(&second, 2, "cancelled");
    assert_eq!(runs(&ai, PERMISSION_ROUTINE)[0]["conversation_id"], later);
}

#[test]
fn routine_permission_mode_running_resumes_twice_and_replaces_an_existing_entry() {
    let now = kst(12, 8, 0);
    let time = FakeTime::new(now);
    let first = routine_shell_at(TestProfile::new(), Scenario::Slow, &time, true);
    let id = permission_routine(&first, "read-only");
    run_permission_routine(&first, &id);
    let ai = state(&first.handle).1;
    let conversation = ai["routines"]["running"]["conversation_id"]
        .as_str()
        .unwrap();
    first.clock.wait_sleeping();
    first.handle.shutdown();
    assert_eq!(stored_session(&first, conversation)["status"], "running");
    let Shell { profile, .. } = first;

    let second = routine_shell_at(profile, Scenario::Slow, &time, true);
    second.clock.wait_sleeping();
    let ai = set_wall(&second.handle, &time, now + MINUTE - 1);
    assert_eq!(ai["routines"]["running"]["conversation_id"], conversation);
    assert_eq!(ai["routines"]["running"]["started_at_ms"], now);
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        2
    );
    assert!(runs(&ai, PERMISSION_ROUTINE).is_empty());
    second.handle.shutdown();
    let store = second.profile.0.join("naru/ai/routines.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&store).unwrap()).unwrap();
    saved["routines"][0]["history"] = json!([{"started_at_ms": now,
        "finished_at_ms": now + 1, "status": "cancelled", "reason": "",
        "conversation_id": conversation, "message_id": null}]);
    std::fs::write(&store, serde_json::to_vec(&saved).unwrap()).unwrap();
    let Shell { profile, .. } = second;

    let third = routine_shell_at(profile, Scenario::Echo, &time, false);
    let ai = routine_history(&third, 1, "completed");
    assert_eq!(
        ai["routines"]["last_finished"]["conversation_id"],
        conversation
    );
    assert_eq!(runs(&ai, PERMISSION_ROUTINE)[0]["started_at_ms"], now);
    let rows = all_rows(&third, conversation);
    assert_eq!(
        rows.iter()
            .filter(|row| row["event"] == "restarted")
            .count(),
        2
    );
    assert_eq!(rows.iter().filter(|row| row["event"] == "end").count(), 1);
    assert!(answer_of(&third, conversation).contains("earlier results: 0, memory: yes"));
}

#[test]
fn routine_permission_mode_running_is_cancelled_when_restart_is_off() {
    let first = shell(Scenario::Slow);
    let id = permission_routine(&first, "read-only");
    send(
        &first.handle,
        json!({"type": "ai_permission_settings_set", "resume_after_restart": false}),
    )
    .unwrap();
    first.clock.hold_sleeps();
    run_permission_routine(&first, &id);
    let ai = state(&first.handle).1;
    let conversation = ai["routines"]["running"]["conversation_id"]
        .as_str()
        .unwrap();
    first.clock.wait_sleeping();
    first.handle.shutdown();
    assert_eq!(
        stored_session(&first, conversation)["status"],
        "interrupted"
    );
    let Shell { profile, .. } = first;

    let second = shell_in(profile, true, Some(Scenario::Echo));
    let ai = routine_history(&second, 1, "cancelled");
    assert_eq!(
        runs(&ai, PERMISSION_ROUTINE)[0]["conversation_id"],
        conversation
    );
    assert_eq!(ai["routines"]["last_finished"], Value::Null);
    assert!(all_rows(&second, conversation)
        .iter()
        .all(|row| row["event"] != "restarted"));
}

#[test]
fn webhook_routine_dispatch_enforces_read_only_pause_and_ceiling_atomically() {
    let shell_ro = shell(Scenario::Echo);
    let ro_id = permission_routine(&shell_ro, "read-only");
    send(
        &shell_ro.handle,
        json!({
            "type": "ai_routine_create",
            "name": "웹훅 경계 시험 루틴",
            "prompt": "실행",
            "schedule": {"kind": "interval", "minutes": 1},
            "conversation": "new",
            "tool_mode": "off",
            "permission_mode": "guard",
        }),
    )
    .unwrap();
    let guard_ai = state(&shell_ro.handle).1;
    let guard_item = routine(&guard_ai, "웹훅 경계 시험 루틴");
    assert_eq!(guard_item["permission_mode"], "guard");
    let guard_id = guard_item["id"].as_str().unwrap().to_owned();
    let wrapped = r#"<untrusted_webhook_payload hook="wh_1" delivery="d_1">{"hello":"world"}</untrusted_webhook_payload>"#;

    // 1. Missing enforce_read_only_ceiling flag fails closed.
    assert!(send(
        &shell_ro.handle,
        json!({
            "type": "ai_routine_run_webhook",
            "id": ro_id,
            "wrapped_payload": wrapped,
            "enforce_read_only_ceiling": false,
        }),
    )
    .is_err());

    // 2. Guard routine rejected atomically inside shell_core.
    assert!(send(
        &shell_ro.handle,
        json!({
            "type": "ai_routine_run_webhook",
            "id": guard_id,
            "wrapped_payload": wrapped,
            "enforce_read_only_ceiling": true,
        }),
    )
    .is_err());

    // 3. Paused read-only routine rejected atomically.
    send(
        &shell_ro.handle,
        json!({"type": "ai_routine_pause", "id": ro_id, "paused": true}),
    )
    .unwrap();
    assert!(send(
        &shell_ro.handle,
        json!({
            "type": "ai_routine_run_webhook",
            "id": ro_id,
            "wrapped_payload": wrapped,
            "enforce_read_only_ceiling": true,
        }),
    )
    .is_err());
    send(
        &shell_ro.handle,
        json!({"type": "ai_routine_pause", "id": ro_id, "paused": false}),
    )
    .unwrap();

    // 4. Valid read-only webhook run succeeds and delivers wrapped_payload under ReadOnly.
    send(
        &shell_ro.handle,
        json!({
            "type": "ai_routine_run_webhook",
            "id": ro_id,
            "wrapped_payload": wrapped,
            "enforce_read_only_ceiling": true,
        }),
    )
    .unwrap();
    let ai = routine_history(&shell_ro, 1, "completed");
    let ai_runs = runs(&ai, PERMISSION_ROUTINE);
    let conv = ai_runs[0]["conversation_id"].as_str().unwrap();
    let session = stored_session(&shell_ro, conv);
    assert_eq!(session["permission_mode"], "read-only");
    let deny = session["permission"]["rules"]["deny"]
        .as_array()
        .expect("webhook read-only tool_mode=off session must carry deny rules");
    for expected in [
        json!({"type": "browser", "action": "read"}),
        json!({"type": "browser", "action": "modify"}),
        json!({"type": "browser", "action": "download"}),
        json!({"type": "tool", "name": "repl"}),
        json!({"type": "tool", "name": "read_file"}),
        json!({"type": "tool", "name": "run_command"}),
        json!({"type": "tool", "name": "pty_session"}),
        json!({"type": "tool", "name": "os_window"}),
    ] {
        assert!(
            deny.contains(&expected),
            "missing webhook ceiling deny rule {expected} in {deny:?}"
        );
    }
}
