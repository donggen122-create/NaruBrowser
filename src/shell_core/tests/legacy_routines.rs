use super::*;

#[test]
fn the_user_files_a_routine_under_a_project_and_it_stays_runnable_when_the_project_goes() {
    let profile = TestProfile::new();
    let time = FakeTime::new(kst(12, 8, 0));
    let handle = routine_shell(&profile, ChatFixture::Echo, &time);
    connected(&handle);
    for name in ["가", "나"] {
        send(
            &handle,
            json!({"type": "ai_create_project", "name": name, "instructions": "비밀 지침"}),
        )
        .unwrap();
    }
    let ai = state(&handle).1;
    let (one, two) = (project_named(&ai, "가"), project_named(&ai, "나"));
    let daily = json!({"kind": "daily", "time": "09:00", "weekdays": null});
    let create = |name: &str, project: Value| {
        send(
            &handle,
            json!({"type": "ai_routine_create", "name": name, "prompt": "질문",
                "schedule": daily, "conversation": "new", "tool_mode": "off",
                "project_id": project}),
        )
    };
    // Create with a project, and without one (omitted and null alike).
    create("묶음", json!(one)).unwrap();
    create("그냥", Value::Null).unwrap();
    send(
        &handle,
        json!({"type": "ai_routine_create", "name": "생략", "prompt": "질문",
            "schedule": daily, "conversation": "new", "tool_mode": "off"}),
    )
    .unwrap();
    assert!(create("없는 곳", json!("p-nothing")).is_err());
    let ai = state(&handle).1;
    let id = routine(&ai, "묶음")["id"].clone();
    assert_eq!(routine(&ai, "묶음")["project_id"], one.as_str());
    assert_eq!(
        routine(&ai, "묶음")["project"],
        json!({"id": one, "name": "가", "state": "active"})
    );
    for plain in ["그냥", "생략"] {
        assert!(routine(&ai, plain).get("project_id").is_none());
        assert!(routine(&ai, plain).get("project").is_none());
    }
    let update = |fields: Value| {
        let mut command = json!({"type": "ai_routine_update", "id": id});
        command
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        send(&handle, command)
    };

    // Another field leaves the project alone; the second project replaces it.
    update(json!({"notifications": false})).unwrap();
    assert_eq!(
        routine(&state(&handle).1, "묶음")["project_id"],
        one.as_str()
    );
    update(json!({"project_id": two})).unwrap();
    let ai = state(&handle).1;
    assert_eq!(routine(&ai, "묶음")["project"]["name"], "나");
    // Nothing else about the routine moved.
    assert_eq!(routine(&ai, "묶음")["notifications"], false);
    assert_eq!(routine(&ai, "묶음")["paused"], false);
    assert_eq!(routine(&ai, "묶음")["permission_mode"], "read-only");
    // An explicit null clears it; leaving it out did not.
    update(json!({"project_id": null})).unwrap();
    assert!(routine(&state(&handle).1, "묶음")
        .get("project_id")
        .is_none());
    assert!(update(json!({"project_id": "p-nothing"})).is_err());
    update(json!({"project_id": one})).unwrap();

    // Put away: the routine is told so, still runs, and may be edited with
    // the project it has; nothing new is filed under a put-away project.
    send(
        &handle,
        json!({"type": "ai_archive_project", "id": one, "archived": true}),
    )
    .unwrap();
    let ai = state(&handle).1;
    assert_eq!(
        routine(&ai, "묶음")["project"],
        json!({"id": one, "name": "가", "state": "archived"})
    );
    update(json!({"project_id": one, "name": "묶음 둘"})).unwrap();
    let other = routine(&state(&handle).1, "그냥")["id"].clone();
    let refused = send(
        &handle,
        json!({"type": "ai_routine_update", "id": other, "project_id": one}),
    );
    assert!(refused.is_err());
    send(&handle, json!({"type": "ai_routine_run_now", "id": id})).unwrap();
    let ai = routine_ran(&handle, "묶음 둘", 1);
    assert_eq!(runs(&ai, "묶음 둘")[0]["status"], "completed");

    // Deleted: the id stays as it was, the project does not come back.
    send(&handle, json!({"type": "ai_delete_project", "id": one})).unwrap();
    let ai = state(&handle).1;
    let shown = routine(&ai, "묶음 둘");
    assert_eq!(shown["project_id"], one.as_str());
    assert_eq!(shown["project"], json!({"id": one, "state": "missing"}));
    assert!(ai["workspace"]["projects"]
        .as_array()
        .unwrap()
        .iter()
        .all(|project| project["id"] != one.as_str()));
    update(json!({"project_id": one, "notifications": true})).unwrap();
    // Filing a routine never put a conversation in a project.
    for conversation in ai["workspace"]["conversations"].as_array().unwrap() {
        assert_eq!(conversation["project_id"], Value::Null);
    }
}

#[test]
fn a_run_is_filed_under_its_routines_project_in_the_task_list_only_when_that_is_safe() {
    let profile = TestProfile::new();
    let mut core = core(&profile);
    let zone = FakeZone::seoul();
    let (one, two) = (
        core.workspace.create_project("가", "비밀 지침").unwrap(),
        core.workspace.create_project("나", "").unwrap(),
    );
    let make = |project: Option<&str>| NewRoutine {
        name: "아침".into(),
        prompt: "질문".into(),
        schedule: Schedule::Daily {
            time: "09:00".into(),
            weekdays: None,
        },
        conversation: ConversationTarget::NEW,
        home: None,
        project_id: project.map(str::to_owned),
        paused: false,
        tool_mode: ToolMode::Off,
        permission_mode: PermissionMode::ReadOnly,
        notifications: true,
    };
    let id = core
        .routines
        .create(
            make(Some(one.as_str())),
            "openai-codex",
            "model",
            1_000_000,
            &zone,
        )
        .unwrap();
    let run = |core: &mut Core, stamp: Option<&str>, project: Option<&str>| {
        let conversation = core
            .workspace
            .create_conversation(None, "openai-codex", "model")
            .unwrap();
        let item = core
            .workspace
            .conversations
            .iter_mut()
            .find(|item| item.id == conversation)
            .unwrap();
        item.routine_run = Some(id.clone());
        item.routine_project_id = stamp.map(str::to_owned);
        item.project_id = project.map(str::to_owned);
        item.clone()
    };
    let stamped = run(&mut core, Some(one.as_str()), None);
    // A run made before the stamp existed stays uncategorized.
    let old = run(&mut core, None, None);
    // The user's own project wins, and a home is never grouped.
    let assigned = run(&mut core, Some(one.as_str()), Some(two.as_str()));
    let mut home = run(&mut core, Some(one.as_str()), None);
    home.routine_home = Some(id.clone());

    assert_eq!(
        core.routine_run_project(&stamped).as_deref(),
        Some(one.as_str())
    );
    assert_eq!(core.routine_run_project(&old), None);
    assert_eq!(core.routine_run_project(&assigned), None);
    assert_eq!(core.routine_run_project(&home), None);

    // Whatever the routine says now, the stamp is what counts.
    core.routines
        .update(
            &id,
            routines::Patch {
                project_id: Some(None),
                ..routines::Patch::default()
            },
            1_000_005,
            &zone,
        )
        .unwrap();
    assert_eq!(
        core.routine_run_project(&stamped).as_deref(),
        Some(one.as_str())
    );
    assert_eq!(core.routine_run_project(&old), None);

    // Put away and deleted: not filed, and the conversation keeps its stamp.
    core.project_archive
        .set(&core.data_dir, &core.workspace, &one, true, 5)
        .unwrap();
    assert_eq!(core.routine_run_project(&stamped), None);
    core.project_archive
        .set(&core.data_dir, &core.workspace, &one, false, 6)
        .unwrap();
    assert_eq!(
        core.routine_run_project(&stamped).as_deref(),
        Some(one.as_str())
    );
    core.workspace.delete_project(&one).unwrap();
    assert_eq!(core.routine_run_project(&stamped), None);
    assert_eq!(stamped.routine_project_id.as_deref(), Some(one.as_str()));
}

#[test]
fn a_due_routine_sends_its_prompt_through_the_send_path_and_marks_the_message() {
    let profile = TestProfile::new();
    let time = FakeTime::new(kst(12, 8, 0));
    let handle = routine_shell(&profile, ChatFixture::Echo, &time);
    connected(&handle);
    let (_, ai) = state(&handle);
    assert_eq!(
        ai["routines"],
        json!({"items": [], "timezone": "대한민국 표준시", "error": null,
            "timezone_key": "대한민국 표준시", "timezone_follows_system": true,
            "running": null, "last_finished": null})
    );
    // No routine: nothing is written.
    assert!(!profile
        .0
        .join("naru")
        .join("ai")
        .join("routines.json")
        .exists());

    // The user's own conversation, with memory and a project of its own.
    add_memory(&handle, "답은 한국어로");
    let ai = echo(&handle, "내 질문");
    let mine = ai["workspace"]["active_id"].clone();

    create_routine(
        &handle,
        "아침 뉴스",
        json!({"kind": "daily", "time": "09:00", "weekdays": null}),
        json!("new"),
        "off",
    )
    .unwrap();
    let (_, ai) = state(&handle);
    let id = routine(&ai, "아침 뉴스")["id"].clone();
    assert_eq!(
        ai["routines"]["items"],
        json!([{"id": id, "name": "아침 뉴스", "prompt": "아침 뉴스 질문",
            "schedule": {"kind": "daily", "time": "09:00", "weekdays": null},
            "rule": "DTSTART:20261112T080000\nRRULE:FREQ=DAILY;BYHOUR=9;BYMINUTE=0",
            "conversation": "new", "tool_mode": "off", "permission_mode": "read-only", "provider": "openai-codex",
            "model": "fixture-echo", "paused": false, "completed": false,
            "notifications": true,
            "next_run_at_ms": kst(12, 9, 0),
            "home_conversation_id": null, "origin": "page", "last": null, "history": []}])
    );

    // One minute early nothing happens.
    let ai = set_wall(&handle, &time, kst(12, 8, 59));
    assert_eq!(ai["running"], false);
    assert_eq!(runs(&ai, "아침 뉴스"), Vec::<Value>::new());
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        1
    );

    // At 09:00 the routine sends its prompt in a conversation of its own.
    set_wall(&handle, &time, kst(12, 9, 0));
    let ai = routine_ran(&handle, "아침 뉴스", 1);
    assert_eq!(ai["error"], "");
    let conversations = ai["workspace"]["conversations"].as_array().unwrap();
    assert_eq!(conversations.len(), 2);
    let theirs = conversations
        .iter()
        .find(|conversation| conversation["id"] != mine)
        .unwrap()["id"]
        .clone();
    let run = runs(&ai, "아침 뉴스")[0].clone();
    assert_eq!(run["status"], "completed");
    assert_eq!(run["reason"], "");
    assert_eq!(run["started_at_ms"], kst(12, 9, 0));
    assert_eq!(run["finished_at_ms"], kst(12, 9, 0));
    assert_eq!(run["conversation_id"], theirs);
    assert_eq!(
        routine(&ai, "아침 뉴스")["last"],
        json!({"status": "completed", "at_ms": kst(12, 9, 0)})
    );
    assert_eq!(routine(&ai, "아침 뉴스")["next_run_at_ms"], kst(13, 9, 0));
    assert_eq!(
        ai["routines"]["last_finished"],
        json!({"routine_id": id, "name": "아침 뉴스", "status": "completed",
            "notifications": true,
            "finished_at_ms": kst(12, 9, 0), "conversation_id": theirs,
            "home_conversation_id": null, "delivered": false})
    );
    // The user is back in the conversation they were in, and a message
    // a person sent has no mark.
    assert_eq!(ai["workspace"]["active_id"], mine);
    assert_eq!(ai["messages"].as_array().unwrap().len(), 2);
    assert!(ai["messages"][0].get("routine").is_none());
    assert_eq!(ai["agent"]["enabled"], false);

    // The routine's conversation: the marked user message and an answer
    // made with the same instructions (the memory) as any message.
    let ai = select_conversation(&handle, &theirs);
    let messages = ai["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["text"], "아침 뉴스 질문");
    assert_eq!(
        messages[0]["routine"],
        json!({"id": id, "name": "아침 뉴스"})
    );
    assert_eq!(messages[0]["id"], run["message_id"]);
    assert_eq!(messages[1]["status"], "complete");
    assert_eq!(
        messages[1]["text"],
        format!(
            "[instructions]\n{}\n[/instructions]\n아침 뉴스 질문",
            memory_block(&["답은 한국어로"])
        )
    );
    assert!(messages[1].get("routine").is_none());

    // Later the same day nothing runs again.
    let ai = set_wall(&handle, &time, kst(12, 9, 1));
    assert_eq!(ai["running"], false);
    let ai = set_wall(&handle, &time, kst(12, 23, 0));
    assert_eq!(ai["running"], false);
    assert_eq!(runs(&ai, "아침 뉴스").len(), 1);
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        2
    );

    // The next morning it does, in another new conversation.
    set_wall(&handle, &time, kst(13, 9, 0));
    let ai = routine_ran(&handle, "아침 뉴스", 2);
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        3
    );
    assert_eq!(runs(&ai, "아침 뉴스")[0]["started_at_ms"], kst(13, 9, 0));
    assert_ne!(runs(&ai, "아침 뉴스")[0]["conversation_id"], theirs);
    // The user stayed where they were: the routine's first conversation.
    assert_eq!(ai["workspace"]["active_id"], theirs);
    handle.shutdown();

    // The mark is in the workspace file.
    let stored = ai_workspace::load(&profile.0.join(DATA_DIR_NAME)).unwrap();
    let marked: Vec<&StoredMessage> = stored
        .conversations
        .iter()
        .flat_map(|conversation| &conversation.messages)
        .filter(|message| message.routine.is_some())
        .collect();
    assert_eq!(marked.len(), 2);
    assert!(marked.iter().all(|message| message.role == "user"));
}

#[test]
fn a_routine_waits_while_something_runs_and_never_runs_twice_for_one_wait() {
    let profile = TestProfile::new();
    let start = kst(12, 10, 0);
    let time = FakeTime::new(start);
    let handle = routine_shell(&profile, ChatFixture::Slow, &time);
    connected(&handle);
    send(
        &handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let conversation = state(&handle).1["workspace"]["active_id"].clone();
    create_routine(
        &handle,
        "점검",
        json!({"kind": "interval", "minutes": 15}),
        json!({"conversation_id": conversation}),
        "off",
    )
    .unwrap();
    let id = routine(&state(&handle).1, "점검")["id"].clone();

    // The user's message is being answered when the routine comes due,
    // and still when it comes due a second time.
    send(
        &handle,
        json!({"type": "ai_send", "provider": "openai-codex", "model": "fixture-echo",
            "prompt": "사용자 질문"}),
    )
    .unwrap();
    for late in [15, 31] {
        let ai = set_wall(&handle, &time, start + late * MINUTE);
        assert_eq!(ai["running"], true);
        assert_eq!(runs(&ai, "점검"), Vec::<Value>::new());
        assert_eq!(ai["messages"].as_array().unwrap().len(), 2);
        // It keeps waiting: the time it was first due stays.
        assert_eq!(routine(&ai, "점검")["next_run_at_ms"], start + 15 * MINUTE);
    }

    // When the answer is complete the routine runs: once, for the
    // latest time it was due, in the conversation it names.
    let ai = routine_ran(&handle, "점검", 1);
    let messages = ai["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[1]["status"], "complete");
    assert_eq!(messages[1]["text"], "사용자 질문");
    assert!(messages[0].get("routine").is_none());
    assert_eq!(messages[2]["text"], "점검 질문");
    assert_eq!(messages[2]["routine"], json!({"id": id, "name": "점검"}));
    assert_eq!(messages[3]["status"], "complete");
    // The answer is made with the conversation's history like any other.
    assert_eq!(messages[3]["text"], "점검 질문");
    let run = runs(&ai, "점검")[0].clone();
    assert_eq!(run["status"], "completed");
    assert_eq!(run["started_at_ms"], start + 31 * MINUTE);
    assert_eq!(run["conversation_id"], conversation);
    assert_eq!(run["message_id"], messages[2]["id"]);
    assert_eq!(routine(&ai, "점검")["next_run_at_ms"], start + 45 * MINUTE);
    assert_eq!(ai["workspace"]["active_id"], conversation);
    let ai = set_wall(&handle, &time, start + 32 * MINUTE);
    assert_eq!(ai["running"], false);
    assert_eq!(runs(&ai, "점검").len(), 1);

    // "Run now" starts at once; asked again while it runs, it runs one
    // more time afterwards, not once per request.
    let run_now = || send(&handle, json!({"type": "ai_routine_run_now", "id": id}));
    run_now().unwrap();
    let (_, ai) = state(&handle);
    // The user is looking at the conversation it writes to: the answer
    // is shown streaming there.
    assert_eq!(ai["running"], true);
    assert_eq!(ai["messages"].as_array().unwrap().len(), 6);
    assert_eq!(ai["messages"][4]["routine"]["id"], id);
    assert_eq!(ai["messages"][5]["status"], "streaming");
    assert_eq!(ai["routines"]["running"]["routine_id"], id);
    assert_eq!(ai["routines"]["running"]["conversation_id"], conversation);
    run_now().unwrap();
    run_now().unwrap();
    let ai = routine_ran(&handle, "점검", 3);
    assert_eq!(ai["messages"].as_array().unwrap().len(), 8);
    let ai = set_wall(&handle, &time, start + 33 * MINUTE);
    assert_eq!(ai["running"], false);
    assert_eq!(runs(&ai, "점검").len(), 3);
    // The schedule did not move.
    assert_eq!(routine(&ai, "점검")["next_run_at_ms"], start + 45 * MINUTE);

    // A run the user cancels is recorded as cancelled.
    run_now().unwrap();
    send(&handle, json!({"type": "ai_cancel"})).unwrap();
    let ai = routine_ran(&handle, "점검", 4);
    assert_eq!(runs(&ai, "점검")[0]["status"], "cancelled");
    assert_eq!(ai["routines"]["last_finished"]["status"], "cancelled");
    assert_eq!(ai["messages"][9]["status"], "cancelled");
}

#[test]
fn routine_commands_accept_monthly_and_custom_and_publish_the_rule() {
    let profile = TestProfile::new();
    let now = kst(12, 8, 0) + 12_345;
    let time = FakeTime::new(now);
    let handle = routine_shell(&profile, ChatFixture::Echo, &time);
    connected(&handle);
    let monthly = json!({"kind": "monthly", "day": 15, "time": "09:00"});
    let month_end = json!({"kind": "monthly", "day": -1, "time": "09:00"});
    let bad_month = json!({"kind": "monthly", "day": 32, "time": "09:00"});
    let bad_month_end = json!({"kind": "monthly", "day": -2, "time": "09:00"});
    let bad_month_message = "1일부터 31일까지의 날짜를 입력하거나 매월 마지막 날을 선택하세요.";
    let bad_rule = json!({"kind": "custom", "rule": "FREQ=DAILY;BYSETPOS=1"});
    let ended =
        json!({"kind": "custom", "rule": "DTSTART:20261111T080000\nRRULE:FREQ=DAILY;COUNT=2"});
    // A rule that says what a one-time schedule says is one at once,
    // and is refused with its sentence.
    let once_ended =
        json!({"kind": "custom", "rule": "DTSTART:20261111T080000\nRRULE:FREQ=DAILY;COUNT=1"});
    for (schedule, reason) in [
        (&bad_month, bad_month_message),
        (&bad_month_end, bad_month_message),
        (&bad_rule, "BYSETPOS 항목은 지원하지 않습니다."),
        (&ended, "사용자 지정 일정에 앞으로 실행할 시각이 없습니다."),
        (
            &once_ended,
            "한 번 실행할 시각이 이미 지났습니다. 앞으로의 시각을 고르세요.",
        ),
    ] {
        assert_eq!(
            rejected(create_routine(
                &handle,
                "거절",
                schedule.clone(),
                json!("new"),
                "off"
            )),
            reason
        );
    }
    let text = "DTSTART:20261112T080000\nRRULE:FREQ=HOURLY;BYMINUTE=15,45;COUNT=2";
    let custom = json!({"kind": "custom", "rule": "byminute=45,15,45;freq=hourly;count=2"});
    create_routine(&handle, "매월", monthly.clone(), json!("new"), "off").unwrap();
    create_routine(&handle, "매월 말", month_end.clone(), json!("new"), "off").unwrap();
    create_routine(&handle, "사용자 지정", custom.clone(), json!("new"), "off").unwrap();
    let (_, ai) = state(&handle);
    let monthly_item = routine(&ai, "매월");
    let month_end_item = routine(&ai, "매월 말");
    let custom_item = routine(&ai, "사용자 지정");
    assert_eq!(monthly_item["schedule"], monthly);
    let monthly_text =
        "DTSTART:20261112T080000\nRRULE:FREQ=MONTHLY;BYMONTHDAY=15;BYHOUR=9;BYMINUTE=0";
    assert_eq!(monthly_item["rule"], monthly_text);
    assert_eq!(monthly_item["next_run_at_ms"], kst(15, 9, 0));
    assert_eq!(month_end_item["schedule"], month_end);
    assert_eq!(
        month_end_item["rule"],
        "DTSTART:20261112T080000\nRRULE:FREQ=MONTHLY;BYMONTHDAY=-1;BYHOUR=9;BYMINUTE=0"
    );
    assert_eq!(month_end_item["next_run_at_ms"], kst(30, 9, 0));
    assert_eq!(
        custom_item["schedule"],
        json!({"kind": "custom", "rule": text})
    );
    assert_eq!(custom_item["rule"], text);
    assert_eq!(custom_item["next_run_at_ms"], kst(12, 8, 15));
    let update = |item: &Value, schedule: &Value| {
        send(
            &handle,
            json!({"type": "ai_routine_update", "id": item["id"], "schedule": schedule}),
        )
    };
    assert_eq!(
        rejected(update(monthly_item, &bad_rule)),
        "BYSETPOS 항목은 지원하지 않습니다."
    );
    assert_eq!(rejected(update(custom_item, &bad_month)), bad_month_message);
    assert_eq!(
        rejected(update(monthly_item, &ended)),
        "사용자 지정 일정에 앞으로 실행할 시각이 없습니다."
    );
    update(monthly_item, &custom).unwrap();
    update(custom_item, &monthly).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(
        routine(&ai, "매월")["schedule"],
        json!({"kind": "custom", "rule": text})
    );
    assert_eq!(routine(&ai, "매월")["rule"], text);
    assert_eq!(routine(&ai, "사용자 지정")["schedule"], monthly);
    assert_eq!(routine(&ai, "사용자 지정")["rule"], monthly_text);
}

#[test]
fn routine_commands_validate_pause_edit_and_allow_only_off_or_read() {
    let profile = TestProfile::new();
    let start = kst(12, 8, 0);
    let time = FakeTime::new(start);
    let handle = routine_shell(&profile, ChatFixture::Echo, &time);
    connected(&handle);
    let daily = json!({"kind": "daily", "time": "09:00"});

    // Tools that wait for an approval are refused; nobody would answer.
    for mode in ["navigate", "act", "write", ""] {
        assert_eq!(
            rejected(create_routine(
                &handle,
                "쓰기",
                daily.clone(),
                json!("new"),
                mode
            )),
            ROUTINE_TOOL_MODE,
            "{mode}"
        );
    }
    // A shape that is not a schedule is not a command at all.
    for schedule in [
        json!({"kind": "hourly"}),
        json!("daily"),
        json!({"time": "09:00"}),
    ] {
        assert_eq!(
            create_routine(&handle, "모양", schedule, json!("new"), "off"),
            Err(CommandError::BadCommand)
        );
    }
    assert_eq!(
        create_routine(&handle, "모양", daily.clone(), json!("old"), "off"),
        Err(CommandError::BadCommand)
    );
    assert_eq!(
        rejected(create_routine(
            &handle,
            "간격",
            json!({"kind": "interval", "minutes": 0}),
            json!("new"),
            "off"
        )),
        "반복 간격은 1분에서 1,440분(24시간) 사이여야 합니다."
    );
    assert_eq!(
        rejected(create_routine(
            &handle,
            "대화",
            daily.clone(),
            json!({"conversation_id": "missing"}),
            "off"
        )),
        ROUTINE_CONVERSATION_GONE
    );
    let (_, ai) = state(&handle);
    assert_eq!(ai["routines"]["items"], json!([]));
    assert_eq!(ai["error"], ROUTINE_CONVERSATION_GONE);

    create_routine(&handle, "아침", daily, json!("new"), "read").unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["error"], "");
    let id = routine(&ai, "아침")["id"].clone();
    assert_eq!(routine(&ai, "아침")["tool_mode"], "read");
    assert_eq!(routine(&ai, "아침")["next_run_at_ms"], kst(12, 9, 0));

    // Paused: no next run, and its time passes without a run.
    let pause = |paused: bool| {
        send(
            &handle,
            json!({"type": "ai_routine_pause", "id": id, "paused": paused}),
        )
    };
    pause(true).unwrap();
    let ai = set_wall(&handle, &time, kst(12, 9, 30));
    assert_eq!(routine(&ai, "아침")["paused"], true);
    assert_eq!(routine(&ai, "아침")["next_run_at_ms"], Value::Null);
    assert_eq!(runs(&ai, "아침"), Vec::<Value>::new());
    assert_eq!(ai["running"], false);
    // Resumed: the next run is tomorrow's, the one it slept through is
    // not made up for.
    pause(false).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(routine(&ai, "아침")["paused"], false);
    assert_eq!(routine(&ai, "아침")["next_run_at_ms"], kst(13, 9, 0));
    assert_eq!(ai["running"], false);

    // Editing: the next run follows the new schedule.
    let update = |fields: Value| {
        let mut command = json!({"type": "ai_routine_update", "id": id});
        for (key, value) in fields.as_object().unwrap() {
            command[key] = value.clone();
        }
        send(&handle, command)
    };
    update(json!({"name": "평일 저녁", "prompt": "오늘 정리",
        "schedule": {"kind": "daily", "time": "18:30", "weekdays": [5, 1, 2, 3, 4]}}))
    .unwrap();
    let (_, ai) = state(&handle);
    let item = routine(&ai, "평일 저녁");
    assert_eq!(item["prompt"], "오늘 정리");
    assert_eq!(
        item["schedule"],
        json!({"kind": "daily", "time": "18:30", "weekdays": [1, 2, 3, 4, 5]})
    );
    assert_eq!(item["next_run_at_ms"], kst(12, 18, 30));
    update(json!({"schedule": {"kind": "weekly", "weekday": 1, "time": "07:00"}})).unwrap();
    assert_eq!(
        routine(&state(&handle).1, "평일 저녁")["next_run_at_ms"],
        kst(16, 7, 0)
    );
    assert_eq!(
        rejected(update(json!({"tool_mode": "act"}))),
        ROUTINE_TOOL_MODE
    );
    assert_eq!(
        rejected(update(
            json!({"conversation": {"conversation_id": "missing"}})
        )),
        ROUTINE_CONVERSATION_GONE
    );
    assert_eq!(rejected(update(json!({}))), "바꿀 내용이 없습니다.");
    assert_eq!(
        update(json!({"provider": "claude-code"})),
        Err(CommandError::BadCommand)
    );
    assert_eq!(routine(&state(&handle).1, "평일 저녁")["tool_mode"], "read");

    // A read routine needs the browser engine. Without one its run is
    // skipped with the reason, and no empty conversation is left.
    let conversations = |ai: &Value| ai["workspace"]["conversations"].as_array().unwrap().len();
    let before = conversations(&state(&handle).1);
    assert_eq!(
        rejected(send(
            &handle,
            json!({"type": "ai_routine_run_now", "id": id})
        )),
        AGENT_UNAVAILABLE
    );
    let (_, ai) = state(&handle);
    assert_eq!(ai["running"], false);
    assert_eq!(conversations(&ai), before);
    assert_eq!(
        runs(&ai, "평일 저녁"),
        [
            json!({"started_at_ms": kst(12, 9, 30), "finished_at_ms": kst(12, 9, 30),
            "status": "skipped", "reason": AGENT_UNAVAILABLE, "conversation_id": null,
            "message_id": null})
        ]
    );
    assert_eq!(
        ai["routines"]["last_finished"],
        json!({"routine_id": id, "name": "평일 저녁", "status": "skipped",
            "notifications": true,
            "finished_at_ms": kst(12, 9, 30), "conversation_id": null,
            "home_conversation_id": null, "delivered": false})
    );
    // With the tools off the same routine runs.
    update(json!({"tool_mode": "off"})).unwrap();
    send(&handle, json!({"type": "ai_routine_run_now", "id": id})).unwrap();
    let ai = routine_ran(&handle, "평일 저녁", 2);
    assert_eq!(runs(&ai, "평일 저녁")[0]["status"], "completed");

    // Another time zone: the name and the run times follow.
    *time.zone.lock().unwrap() = FakeZone::new_york();
    let ai = set_wall(&handle, &time, kst(12, 9, 32));
    assert_eq!(ai["routines"]["timezone"], "미국 동부 표준시");
    // Monday 07:00 in New York is 12:00 UTC.
    assert_eq!(
        routine(&ai, "평일 저녁")["next_run_at_ms"],
        utc(2026, 11, 16, 12, 0) as u64
    );

    let unknown = |command: &str| {
        let mut command = json!({"type": command, "id": "r_missing"});
        if command["type"] == "ai_routine_pause" {
            command["paused"] = json!(true);
        }
        rejected(send(&handle, command))
    };
    for command in [
        "ai_routine_delete",
        "ai_routine_pause",
        "ai_routine_run_now",
    ] {
        assert_eq!(
            unknown(command),
            "루틴을 찾을 수 없습니다. 목록을 새로 고쳐 주세요."
        );
    }
    send(&handle, json!({"type": "ai_routine_delete", "id": id})).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["routines"]["items"], json!([]));
    // The last run that ended is still reported.
    assert_eq!(ai["routines"]["last_finished"]["routine_id"], id);
}

#[test]
fn cli_routine_pause_refuses_unsaved_migration_and_persists_when_retried() {
    let profile = TestProfile::new();
    let now = kst(12, 8, 0);
    let next = kst(12, 9, 0);
    let name = "아침 루틴";
    let id = "r_00000000000040008000000000000001";
    let directory = profile.0.join(DATA_DIR_NAME).join(routines::DIRECTORY_NAME);
    std::fs::create_dir_all(&directory).unwrap();
    let file = directory.join(routines::FILE_NAME);
    let backup = file.with_extension("json.c9");
    let original = serde_json::to_vec(&json!({
        "version": 1,
        "timezone": FakeZone::seoul().key(),
        "routines": [{
            "id": id,
            "name": name,
            "prompt": "질문",
            "schedule": {"kind": "daily", "time": "09:00"},
            "conversation": "new",
            "tool_mode": "off",
            "provider": "openai-codex",
            "model": "fixture-echo",
            "paused": false,
            "anchor_ms": now,
            "next_run_at_ms": next,
            "last_scheduled_at_ms": null,
            "created_at_ms": now,
            "updated_at_ms": now,
            "history": [],
        }],
    }))
    .unwrap();
    std::fs::write(&file, &original).unwrap();
    std::fs::create_dir(&backup).unwrap();
    let time = FakeTime::new(now);
    let handle = routine_shell(&profile, ChatFixture::Echo, &time);
    let request = json!({
        "type": "ai_routine_pause", "id": id, "paused": true, "require_saved": true
    });

    let error = rejected(send(&handle, request.clone()));
    assert!(error.contains("기존 routines.json.c9"));
    let ai = state(&handle).1;
    assert_eq!(routine(&ai, name)["paused"], false);
    assert_eq!(routine(&ai, name)["next_run_at_ms"], next);
    assert_eq!(std::fs::read(&file).unwrap(), original);

    std::fs::remove_dir(&backup).unwrap();
    send(&handle, request).unwrap();
    let ai = state(&handle).1;
    assert_eq!(routine(&ai, name)["paused"], true);
    assert_eq!(routine(&ai, name)["next_run_at_ms"], Value::Null);
    let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved["version"], 2);
    assert_eq!(saved["routines"][0]["paused"], true);
    assert_eq!(saved["routines"][0]["next_run_at_ms"], Value::Null);
    assert_eq!(std::fs::read(&backup).unwrap(), original);
}

#[test]
fn after_a_restart_only_the_latest_missed_run_is_made_up_for_however_late() {
    let profile = TestProfile::new();
    let time = FakeTime::new(kst(12, 8, 0));
    let handle = routine_shell(&profile, ChatFixture::Echo, &time);
    connected(&handle);
    create_routine(
        &handle,
        "아침",
        json!({"kind": "daily", "time": "09:00"}),
        json!("new"),
        "off",
    )
    .unwrap();
    create_routine(
        &handle,
        "한 번",
        json!({"kind": "once", "at": "2026-11-12T12:00"}),
        json!("new"),
        "off",
    )
    .unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(routine(&ai, "한 번")["next_run_at_ms"], kst(12, 12, 0));
    handle.shutdown();
    drop(handle);

    // Naru was closed for three days and starts at 09:30. Nobody asks
    // for the account status: the routine does. The daily routine runs
    // once, for today; the once routine is two days late and runs once
    // as well (docs/CEF_R10_ROUTINES.md, 3), and is then completed.
    let time = FakeTime::new(kst(15, 9, 30));
    let handle = routine_shell(&profile, ChatFixture::Echo, &time);
    let ai = routine_ran(&handle, "아침", 1);
    let run = runs(&ai, "아침")[0].clone();
    assert_eq!(run["status"], "completed");
    assert_eq!(run["started_at_ms"], kst(15, 9, 30));
    assert_eq!(routine(&ai, "아침")["next_run_at_ms"], kst(16, 9, 0));
    // The one that was due first went first; the other follows.
    let ai = routine_ran(&handle, "한 번", 1);
    assert_eq!(runs(&ai, "한 번").len(), 1);
    assert_eq!(runs(&ai, "한 번")[0]["status"], "completed");
    assert_eq!(runs(&ai, "한 번")[0]["started_at_ms"], kst(15, 9, 30));
    assert_eq!(routine(&ai, "한 번")["next_run_at_ms"], Value::Null);
    assert_eq!(routine(&ai, "한 번")["completed"], true);
    assert_eq!(routine(&ai, "아침")["completed"], false);
    assert_eq!(ai["routines"]["last_finished"]["name"], "한 번");
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        2
    );
    // No conversation was open before: none is open afterwards.
    assert_eq!(ai["workspace"]["active_id"], Value::Null);
    let ai = set_wall(&handle, &time, kst(15, 9, 40));
    assert_eq!(ai["running"], false);
    assert_eq!(runs(&ai, "아침").len(), 1);
    handle.shutdown();
    drop(handle);

    // Closed and started again the same morning: nothing is repeated.
    let time = FakeTime::new(kst(15, 10, 0));
    let handle = routine_shell(&profile, ChatFixture::Echo, &time);
    connected(&handle);
    let ai = set_wall(&handle, &time, kst(15, 10, 1));
    assert_eq!(ai["running"], false);
    assert_eq!(runs(&ai, "아침").len(), 1);
    assert_eq!(runs(&ai, "한 번").len(), 1);
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        2
    );
    // What ended before the restart is not announced again.
    assert_eq!(ai["routines"]["last_finished"], Value::Null);
    handle.shutdown();
    drop(handle);

    // A corrupt file is kept aside and the list starts empty.
    let file = profile.0.join("naru").join("ai").join("routines.json");
    std::fs::write(&file, b"{ not json").unwrap();
    let handle = routine_shell(&profile, ChatFixture::Echo, &time);
    let (_, ai) = state(&handle);
    assert_eq!(ai["routines"]["items"], json!([]));
    assert_eq!(
        ai["routines"]["error"],
        "루틴 파일이 손상되어 빈 목록으로 시작합니다. 원본은 따로 보존했습니다."
    );
    assert!(!file.exists());
}

#[test]
fn without_an_account_a_due_routine_is_skipped_and_the_thread_wakes_every_minute() {
    let profile = TestProfile::new();
    let time = FakeTime::new(kst(12, 8, 0));
    let mut core = core(&profile);
    core.time = time.time();
    core.refresh_routines_view(core.routine_zone());
    // Nothing scheduled: the routines ask for no wake-up.
    assert_eq!(core.next_deadline(), None);
    assert!(!core.tick());

    let seoul = FakeZone::seoul();
    let new = |name: &str, schedule| NewRoutine {
        name: name.into(),
        prompt: "질문".into(),
        schedule,
        conversation: ConversationTarget::NEW,
        home: None,
        project_id: None,
        paused: false,
        tool_mode: ToolMode::Off,
        permission_mode: PermissionMode::ReadOnly,
        notifications: true,
    };
    let daily = Schedule::Daily {
        time: "09:00".into(),
        weekdays: None,
    };
    core.routines
        .create(
            new("아침", daily),
            "openai-codex",
            "model",
            kst(12, 8, 0),
            &seoul,
        )
        .unwrap();

    // An hour ahead: the thread still wakes within a minute to read the
    // wall clock again.
    let sleep = |core: &Core| {
        core.next_deadline()
            .unwrap()
            .saturating_duration_since(core.now())
    };
    assert!(sleep(&core) > Duration::from_secs(55));
    assert!(sleep(&core) <= ROUTINE_MAX_SLEEP);
    *time.wall.lock().unwrap() = kst(12, 8, 59) + 30_000;
    assert!(sleep(&core) <= Duration::from_secs(30));
    assert!(sleep(&core) > Duration::from_secs(25));
    assert!(!core.tick());

    // Due, and the AI cannot be used: skipped with the reason, nothing
    // created, and the next run is tomorrow's.
    *time.wall.lock().unwrap() = kst(12, 9, 0);
    assert_eq!(sleep(&core), Duration::ZERO);
    assert!(core.tick());
    let view = serde_json::to_value(&core.state.routines).unwrap();
    assert_eq!(
        view["items"][0]["history"],
        json!([{"started_at_ms": kst(12, 9, 0), "finished_at_ms": kst(12, 9, 0),
            "status": "skipped",
            "reason": "AI 모듈을 초기화하지 못했습니다. 앱을 다시 실행해 주세요.",
            "conversation_id": null, "message_id": null}])
    );
    assert_eq!(view["items"][0]["next_run_at_ms"], kst(13, 9, 0));
    assert_eq!(view["last_finished"]["status"], "skipped");
    assert!(core.workspace.conversations.is_empty());
    assert!(core.routine_run.is_none());
    // Nothing is due any more: no busy loop.
    assert!(sleep(&core) > Duration::from_secs(55));
    assert!(!core.tick());

    // While something is running a due routine does not make the thread
    // spin, and nothing starts during shutdown.
    *time.wall.lock().unwrap() = kst(13, 9, 0);
    core.state.running = true;
    assert!(sleep(&core) > Duration::from_secs(55));
    assert!(!core.tick());
    core.state.running = false;
    core.begin_shutdown();
    assert_eq!(core.next_deadline(), None);
    assert!(!core.tick());
    assert_eq!(core.routines.items()[0].history.len(), 1);
    assert_eq!(core.routines.items()[0].next_run_at_ms, Some(kst(13, 9, 0)));
}
