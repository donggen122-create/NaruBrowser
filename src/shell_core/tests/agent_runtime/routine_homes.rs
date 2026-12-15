use super::*;

#[test]
fn routine_home_receives_one_result_from_either_the_fallback_or_notify_parent() {
    for (scenario, expected) in [
        (Scenario::RoutineHome, "HOME-SAW ROUTINE-RESULT first line"),
        (Scenario::RoutineNotify, "HOME-SAW NOTIFIED first line"),
    ] {
        let shell = shell(scenario);
        let (id, home) = make_routine_home(&shell, "보고", "first line\nsecond line");
        send(
            &shell.handle,
            json!({"type":"ai_session_set", "conversation_id": home,
            "permission_mode":"full-access"}),
        )
        .unwrap();
        let ai = run_routine(&shell, &id);
        let last = &ai["routines"]["last_finished"];
        let run = made_by_last_run(&ai);
        assert_eq!(last["home_conversation_id"], home);
        assert_eq!(last["delivered"], true);
        wait_until(&shell.handle, |ai| {
            ai["tasks"]["last_finished"]["conversation_id"] == home
        });
        assert_eq!(answer_of(&shell, &home), expected);
        assert_eq!(
            stored_session(&shell, &home)["permission_mode"],
            "full-access"
        );
        let rows = all_rows(&shell, &home);
        let notifications: Vec<_> = rows
            .iter()
            .filter(|row| row["routine_notification"].is_object())
            .collect();
        assert_eq!(notifications.len(), 1);
        assert_eq!(
            notifications[0]["routine_notification"],
            json!({
                "routine_id": id, "name": "보고", "run_conversation_id": run,
            })
        );
        assert_eq!(notifications[0]["role"], "system-message");
        assert!(notifications[0].get("content").is_none());
        assert!(rows.iter().all(|row| row["role"] != "user"));
        if scenario == Scenario::RoutineNotify {
            assert_eq!(answer_of(&shell, &run), "done quietly");
            assert!(tool_results(&shell, &run)
                .iter()
                .any(|(_, error, text)| !error && text == "Sent to the home conversation."));
        }
    }
}

#[test]
fn routine_home_archived_skips_the_schedule_without_history_and_refuses_run_now() {
    let time = FakeTime::new(kst(12, 8, 0));
    let shell = routine_shell_at(TestProfile::new(), Scenario::RoutineHome, &time, false);
    let (id, home) = make_routine_home(&shell, "아침", "결과");
    let archive = |archived| {
        send(
            &shell.handle,
            json!({
                "type": "ai_archive_conversation", "id": home, "archived":archived,
            }),
        )
        .unwrap()
    };
    archive(true);
    let ai = set_wall(&shell.handle, &time, kst(12, 9, 0));
    assert!(runs(&ai, "아침").is_empty());
    assert_eq!(routine(&ai, "아침")["next_run_at_ms"], kst(13, 9, 0));
    assert_eq!(ai["routines"]["last_finished"], Value::Null);
    assert!(refused(send_outcome(
        &shell.handle,
        json!({"type":"ai_routine_run_now","id":id})
    ))
    .contains("집 대화가 보관되어"));
    archive(false);
    let ai = run_routine(&shell, &id);
    assert_eq!(runs(&ai, "아침").len(), 1);
}

#[test]
fn routine_home_pause_aborts_active_and_parked_runs_and_removes_only_its_queued_result() {
    let active = shell(Scenario::Slow);
    active.clock.hold_sleeps();
    let (id, home) = make_routine_home(&active, "실행 중", "질문");
    run_permission_routine(&active, &id);
    active.clock.wait_sleeping();
    send(
        &active.handle,
        json!({"type":"ai_routine_pause", "id":id, "paused":true}),
    )
    .unwrap();
    let ai = wait_until(&active.handle, |ai| {
        ai["routines"]["last_finished"]["status"] == "cancelled"
    })
    .1;
    assert_eq!(ai["routines"]["last_finished"]["delivered"], false);
    assert!(all_rows(&active, &home).is_empty());

    let (parked, _) = shell_writing(TestProfile::new(), Scenario::PermWrite);
    let id = permission_routine(&parked, "guard");
    run_permission_routine(&parked, &id);
    let ai = routine_history(&parked, 1, "waiting");
    let home = routine(&ai, PERMISSION_ROUTINE)["home_conversation_id"]
        .as_str()
        .unwrap();
    assert!(all_rows(&parked, home).is_empty());
    let file = session_dir(&parked, home).join("session.json");
    parked.handle.shutdown();
    let mut record: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    record["status"] = json!("interrupted");
    record["queued_messages"] = json!([
        {"timestamp": 100, "content":[{"type":"text", "text":"hidden"}],
            "routine_notification":{"routine_id":id,"name":PERMISSION_ROUTINE,"run_conversation_id":"prior-run"}},
        {"timestamp": 101, "content":[{"type":"text","text":"keep"}]},
    ]);
    std::fs::write(file, serde_json::to_vec(&record).unwrap()).unwrap();
    let Shell { profile, .. } = parked;
    let shell = shell_in(profile, true, Some(Scenario::Echo));
    send(
        &shell.handle,
        json!({"type":"ai_routine_pause", "id":id, "paused":true}),
    )
    .unwrap();
    let ai = routine_history(&shell, 1, "cancelled");
    assert_eq!(ai["routines"]["last_finished"]["delivered"], false);
    assert_eq!(
        stored_session(&shell, home)["queued_messages"],
        json!([
            {"timestamp": 101, "content":[{"type":"text","text":"keep"}]},
        ])
    );
}

#[test]
fn a_routine_runs_in_a_session_of_its_own_and_the_end_of_that_is_its_history() {
    let shell = shell(Scenario::Echo);
    add_memory(&shell.handle, "사용자는 감귤차를 좋아한다");
    let ai = said(&shell, "내 질문");
    let mine = conversation_id(&ai);
    let mine_rows = all_rows(&shell, &mine);
    // The run of the user is the task that ended last.
    assert_eq!(
        ai["tasks"]["last_finished"]["conversation_id"],
        mine.as_str()
    );
    // A routine that "continues" the conversation of the user, with
    // the tools switched off.
    create_routine(
        &shell.handle,
        "아침 요약",
        json!({"kind": "daily", "time": "09:00", "weekdays": null}),
        json!({"conversation_id": mine}),
        "off",
    )
    .unwrap();
    let routine_id = routine(&state(&shell.handle).1, "아침 요약")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    send(
        &shell.handle,
        json!({"type": "ai_routine_run_now", "id": routine_id}),
    )
    .unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["routines"]["running"].is_null() && runs(ai, "아침 요약").len() == 1
    });
    let run = &runs(&ai, "아침 요약")[0];
    assert_eq!(run["status"], "completed");
    assert_eq!(run["reason"], "");
    assert_eq!(run["message_id"], Value::Null);
    let made = run["conversation_id"].as_str().unwrap().to_owned();
    // A conversation of its own, named after the routine; nothing
    // the user sees changed and their conversation was not written to.
    assert_ne!(made, mine);
    assert_eq!(conversation_id(&ai), mine);
    let summary = ai["workspace"]["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == made.as_str())
        .unwrap();
    assert_eq!(summary["title"], "아침 요약");
    assert_eq!(summary["runtime"], "v1");
    assert_eq!(all_rows(&shell, &mine), mine_rows);
    let items = ai["tasks"]["items"].as_array().unwrap();
    let run_task = items
        .iter()
        .find(|item| item["conversation_id"] == made)
        .unwrap();
    assert_eq!(run_task["routine"], true);
    assert_eq!(run_task["project_id"], Value::Null);
    assert!(run_task["preview"]
        .as_str()
        .unwrap()
        .starts_with("받은 요청을 그대로 적습니다."));
    let home = routine(&ai, "아침 요약")["home_conversation_id"].clone();
    assert_eq!(
        ai["routines"]["last_finished"],
        json!({"routine_id": routine_id, "name": "아침 요약", "status": "completed",
            "notifications": true,
            "finished_at_ms": ai["routines"]["last_finished"]["finished_at_ms"],
            "conversation_id": made, "home_conversation_id": home, "delivered": true})
    );
    // The run is reported by routines, while the home turn owns
    // the completion in tasks.
    wait_until(&shell.handle, |ai| {
        ai["tasks"]["last_finished"]["conversation_id"] == home
    });

    // The session says whose run it is, reads only, and has the
    // rules that stand for "tools off".
    let record = stored_session(&shell, &made);
    assert_eq!(record["routine_id"], routine_id.as_str());
    assert_eq!(record["permission_mode"], "read-only");
    assert_eq!(record["status"], "idle");
    assert_eq!(
        record["permission"]["rules"]["deny"],
        json!([{"type": "browser", "action": "modify"},
            {"type": "browser", "action": "download"},
            {"type": "tool", "name": "repl"}, {"type": "tool", "name": "read_file"}])
    );
    // Its first message is the question of the routine; the model
    // had the memory, the block about its routine and no tool that
    // asks.
    let rows = all_rows(&shell, &made);
    assert_eq!(rows[1]["content"][0]["text"], "아침 요약 질문");
    let answer = last_answer(&rows);
    assert!(answer.contains("- message: 아침 요약 질문\n"));
    assert!(answer.contains("  > - 사용자는 감귤차를 좋아한다\n"));
    assert!(answer.contains("\n- routine: 아침 요약, earlier results: 0, memory: yes\n- tools: "));
    let tools = answer.rsplit("- tools: ").next().unwrap();
    for missing in ["ask_user_question", "request_action_confirmation"] {
        assert!(
            !tools.split(", ").any(|tool| tool == missing),
            "{missing}: {tools}"
        );
    }
    // The tools that write are there for the memory folder, which
    // is the only place they reach (the permission is `read-only`).
    for present in ["read_file", "write_file", "edit_file"] {
        assert!(tools.split(", ").any(|tool| tool == present), "{tools}");
    }
    // It is one of the sessions of the task list.
    assert!(ai["tasks"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["conversation_id"] == made.as_str() && item["status"] == "idle"));

    // "Read": the same without the two tool rules. Every run is a
    // new conversation.
    send(
        &shell.handle,
        json!({"type": "ai_routine_update", "id": routine_id, "tool_mode": "read",
            "prompt": "/요약 오늘 소식"}),
    )
    .unwrap();
    send(
        &shell.handle,
        json!({"type": "ai_routine_run_now", "id": routine_id}),
    )
    .unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["routines"]["running"].is_null() && runs(ai, "아침 요약").len() == 2
    });
    // The history is the newest first.
    let second = runs(&ai, "아침 요약")[0]["conversation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(second != made && second != mine);
    assert_eq!(
        stored_session(&shell, &second)["permission"]["rules"]["deny"],
        json!([{"type": "browser", "action": "modify"},
            {"type": "browser", "action": "download"}])
    );
    // A `/name` prompt is sent as it is, with no skill note.
    let rows = all_rows(&shell, &second);
    assert_eq!(rows[1]["content"][0]["text"], "/요약 오늘 소식");
    assert!(rows.iter().all(|row| row["role"] != "system-message"));
}

#[test]
fn routine_timezone_commands_move_the_next_run_and_supply_the_run_context() {
    let now = utc(2026, 11, 12, 23, 0) as u64;
    let mut time = FakeTime::new(now).time();
    time.zone_override = None;
    let shell = routine_shell_with_time(TestProfile::new(), Scenario::Echo, time, false);
    let handle = &shell.handle;
    let list = || fields(send_outcome(handle, json!({"type": "ai_routine_timezones"})).unwrap());
    let get =
        || fields(send_outcome(handle, json!({"type": "ai_permission_settings_get"})).unwrap());
    let set = |zone: Value| {
        send_outcome(
            handle,
            json!({"type": "ai_permission_settings_set", "routine_timezone": zone}),
        )
    };
    let system = SystemZone::current();
    let (revision, ai) = state(handle);
    let zones = list();
    assert_eq!(zones["ok"], true);
    assert_eq!(zones["revision"], revision);
    assert_eq!(zones["selected"], Value::Null);
    assert_eq!(
        zones["system"],
        json!({"key": system.key(), "name": system.name()})
    );
    assert_eq!(ai["routines"]["timezone_key"], system.key());
    assert_eq!(ai["routines"]["timezone"], system.name());
    assert_eq!(ai["routines"]["timezone_follows_system"], true);
    assert!(ai["routines"].get("timezone_missing").is_none());
    let account = shell.profile.0.join("naru").join("ai");
    assert!(!account.join(agent_rt::settings::FILE_NAME).exists());
    assert!(!account.join("routines.json").exists());
    assert_eq!(get()["settings"]["routine_timezone"], Value::Null);
    let entries = zones["zones"].as_array().unwrap();
    assert!(entries.iter().any(|entry| entry["key"] == "UTC"));
    let korea = SystemZone::named("Korea Standard Time").unwrap();
    assert!(entries.contains(&json!({"key": "Korea Standard Time", "name": korea.name()})));

    assert_eq!(
        fields(set(json!("Korea Standard Time")).unwrap())["settings"]["routine_timezone"],
        "Korea Standard Time"
    );
    assert_eq!(list()["selected"], "Korea Standard Time");
    create_routine(handle, "아침", daily(), json!("new"), "off").unwrap();
    let ai = state(handle).1;
    assert_eq!(ai["routines"]["timezone_key"], "Korea Standard Time");
    assert_eq!(ai["routines"]["timezone"], korea.name());
    assert_eq!(ai["routines"]["timezone_follows_system"], false);
    assert!(ai["routines"].get("timezone_missing").is_none());
    assert_eq!(
        routine(&ai, "아침")["next_run_at_ms"],
        utc(2026, 11, 13, 0, 0) as u64
    );

    assert_eq!(
        fields(set(json!("UTC")).unwrap())["settings"]["routine_timezone"],
        "UTC"
    );
    let ai = state(handle).1;
    assert_eq!(get()["settings"]["routine_timezone"], "UTC");
    assert_eq!(ai["routines"]["timezone_key"], "UTC");
    assert_eq!(
        routine(&ai, "아침")["next_run_at_ms"],
        utc(2026, 11, 13, 9, 0) as u64
    );
    assert_eq!(
        rejected(set(json!("Mars Standard Time")).map(|done| done.revision)),
        "Windows에서 시간대를 찾을 수 없습니다: Mars Standard Time"
    );
    assert_eq!(get()["settings"]["routine_timezone"], "UTC");
    assert_eq!(list()["selected"], "UTC");
    let id = routine_id_of(&shell, "아침");
    let ai = run_routine(&shell, &id);
    let utc_zone = SystemZone::named("UTC").unwrap();
    let prompt = prompt_of_last_run(&shell, &ai);
    assert!(prompt.contains(&format!("every day at 09:00 ({})", utc_zone.name())));
    assert!(prompt.contains("DTSTART:20261112T230000"));

    for clear in [Value::Null, json!("")] {
        assert_eq!(
            fields(set(clear).unwrap())["settings"]["routine_timezone"],
            Value::Null
        );
        assert_eq!(list()["selected"], Value::Null);
        let ai = state(handle).1;
        assert_eq!(ai["routines"]["timezone_key"], system.key());
        assert_eq!(ai["routines"]["timezone_follows_system"], true);
        set(json!("UTC")).unwrap();
    }
}

#[test]
fn routine_timezone_missing_is_reported_and_the_test_override_still_wins() {
    let profile = TestProfile::new();
    let file = profile
        .0
        .join("naru")
        .join("ai")
        .join(agent_rt::settings::FILE_NAME);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let stored =
        |zone| serde_json::to_vec(&json!({"version": 1, "routine_timezone": zone})).unwrap();
    let unknown = "Mars Standard Time";
    std::fs::write(&file, stored(unknown)).unwrap();
    let now = utc(2026, 11, 12, 23, 0) as u64;
    let clock = FakeTime::new(now);
    let mut time = clock.time();
    time.zone_override = None;
    let shell = routine_shell_with_time(profile, Scenario::Echo, time.clone(), false);
    let ai = state(&shell.handle).1;
    let system = SystemZone::current();
    assert_eq!(ai["routines"]["timezone_key"], system.key());
    assert_eq!(ai["routines"]["timezone"], system.name());
    assert_eq!(ai["routines"]["timezone_follows_system"], true);
    assert_eq!(ai["routines"]["timezone_missing"], unknown);
    let zones =
        fields(send_outcome(&shell.handle, json!({"type": "ai_routine_timezones"})).unwrap());
    assert_eq!(zones["selected"], unknown);
    assert_eq!(std::fs::read(&file).unwrap(), stored(unknown));
    create_routine(&shell.handle, "아침", daily(), json!("new"), "off").unwrap();
    let expected = routines::next_after(
        &Schedule::Daily {
            time: "09:00".into(),
            weekdays: None,
        },
        now as i64,
        now as i64,
        &system,
    )
    .unwrap();
    assert_eq!(
        routine(&state(&shell.handle).1, "아침")["next_run_at_ms"],
        expected
    );

    let Shell {
        profile, handle, ..
    } = shell;
    handle.shutdown();
    std::fs::write(&file, stored("UTC")).unwrap();
    let shell = routine_shell_with_time(profile, Scenario::Echo, time, false);
    let ai = state(&shell.handle).1;
    assert_eq!(ai["routines"]["timezone_key"], "UTC");
    assert_eq!(ai["routines"]["timezone_follows_system"], false);
    assert!(ai["routines"].get("timezone_missing").is_none());
    assert_eq!(
        routine(&ai, "아침")["next_run_at_ms"],
        utc(2026, 11, 13, 9, 0) as u64
    );

    let Shell {
        profile, handle, ..
    } = shell;
    handle.shutdown();
    let shell = routine_shell_at(profile, Scenario::Echo, &clock, false);
    let ai = state(&shell.handle).1;
    let zones =
        fields(send_outcome(&shell.handle, json!({"type": "ai_routine_timezones"})).unwrap());
    assert_eq!(zones["selected"], "UTC");
    assert_eq!(ai["routines"]["timezone_key"], FakeZone::seoul().key());
    assert_eq!(ai["routines"]["timezone_follows_system"], true);
    assert!(ai["routines"].get("timezone_missing").is_none());
}
