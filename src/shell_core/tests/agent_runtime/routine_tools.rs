use super::*;

#[test]
fn routine_update_guard_asks_then_respects_deny_allow_and_a_remembered_rule() {
    let time = FakeTime::new(kst(20, 10, 0));
    let shell = routine_shell_at(TestProfile::new(), Scenario::RoutineMake, &time, false);
    let ask_and_check = || {
        ask(&shell, "아침마다 알려 줘", false).unwrap();
        let ai = waiting(&shell);
        let card = &ai["session"]["suspension"];
        assert_eq!(card["kind"], "approval");
        assert_eq!(card["request"]["type"], "tool");
        assert_eq!(card["request"]["name"], "routine_update");
        assert_eq!(
            card["request"]["title"],
            "루틴 만들기 · 아침 뉴스 · 매일 오전 9:00"
        );
        assert_eq!(ai["tasks"]["attention"]["text"], card["request"]["title"]);
        assert_eq!(
            serde_json::from_str::<Value>(card["request"]["args"].as_str().unwrap()).unwrap(),
            json!({"mode":"create", "name":"아침 뉴스", "prompt":"오늘의 주요 뉴스를 세 줄로 정리해 줘",
                "rrule":"FREQ=DAILY;BYHOUR=9;BYMINUTE=0"})
        );
        (conversation_id(&ai), card.clone())
    };
    let (home, card) = ask_and_check();
    assert_eq!(state(&shell.handle).1["routines"]["items"], json!([]));
    resolve(&shell, &home, &card, json!({"verdict":"deny"})).unwrap();
    let ai = session_is(&shell, "idle");
    assert_eq!(ai["routines"]["items"], json!([]));
    assert!(tool_results(&shell, &home)[0].1);

    let (same, card) = ask_and_check();
    assert_eq!(same, home);
    resolve(
        &shell,
        &home,
        &card,
        json!({"verdict":"allow", "always":true}),
    )
    .unwrap();
    let ai = session_is(&shell, "idle");
    let item = routine(&ai, "아침 뉴스");
    let id = item["id"].as_str().unwrap();
    let result =
        format!("Created routine {id} (아침 뉴스). next run: 2026-11-21 09:00 (대한민국 표준시).");
    assert_eq!(item["home_conversation_id"], home);
    assert_eq!(item["origin"], "conversation");
    assert_eq!(item["permission_mode"], "guard");
    assert_eq!(item["provider"], "openai-codex");
    assert_eq!(item["model"], "fixture-echo");
    assert_eq!(item["notifications"], true);
    assert!(!tool_results(&shell, &home)[1].1);
    assert_eq!(tool_results(&shell, &home)[1].2, result);
    assert_eq!(answer_of(&shell, &home), result);

    let ai = said(&shell, "하나 더 만들어 줘");
    let items = ai["routines"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items
        .iter()
        .all(|item| item["home_conversation_id"] == home));
    assert_eq!(conversations(&ai), HashSet::from([home]));
}

#[test]
fn routine_update_read_only_refuses_and_full_access_and_account_allows_need_no_card() {
    for (mode, account_rule, accepted) in [
        ("read-only", true, false),
        ("guard", true, true),
        ("full-access", false, true),
    ] {
        let shell = shell(Scenario::RoutineMake);
        let rules = if account_rule {
            json!([{"pattern":"routine_update", "action":"allow"}])
        } else {
            json!([])
        };
        send(
            &shell.handle,
            json!({"type":"ai_permission_settings_set",
            "default_permission_mode":mode, "tool_rules":rules}),
        )
        .unwrap();
        let ai = said(&shell, "아침 뉴스를 알려 줘");
        let home = conversation_id(&ai);
        let results = tool_results(&shell, &home);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].1, !accepted);
        if accepted {
            assert_eq!(routine(&ai, "아침 뉴스")["permission_mode"], mode);
        } else {
            assert_eq!(
                results[0].2,
                "Routines cannot be changed in read-only mode."
            );
            assert_eq!(ai["routines"]["items"], json!([]));
        }
    }
}

#[test]
fn routine_update_checks_ownership_and_access_and_applies_pause_and_resume() {
    let time = FakeTime::new(kst(20, 10, 0));
    let shell = routine_shell_at(TestProfile::new(), Scenario::Echo, &time, false);
    let home = conversation_id(&said(&shell, "원래 대화"));
    let create = |mode| {
        json!({"mode":"create", "name":"아침 뉴스", "prompt":"질문",
        "rrule":"FREQ=DAILY;BYHOUR=9;BYMINUTE=0", "status":"paused",
        "permissionMode":mode, "notificationsEnabled":false})
    };
    let request = |home: &str, action, args| routine_tool_request(&shell, home, action, args);
    assert_eq!(
        request(&home, RoutineAction::Preview, create("full-access")),
        Err("A routine cannot have more access than this conversation.".into())
    );
    let created = request(&home, RoutineAction::Apply, create("read-only")).unwrap();
    let ai = state(&shell.handle).1;
    let item = routine(&ai, "아침 뉴스");
    let id = item["id"].as_str().unwrap();
    assert_eq!(
        created,
        format!("Created routine {id} (아침 뉴스). no next run.")
    );
    assert_eq!(item["paused"], true);
    assert_eq!(item["notifications"], false);
    assert_eq!(item["permission_mode"], "read-only");

    send(&shell.handle, json!({"type":"ai_new_conversation"})).unwrap();
    let other = conversation_id(&state(&shell.handle).1);
    let pause = |status| json!({"mode":"update", "id":id, "status":status});
    let delete = || json!({"mode":"delete", "id":id});
    for action in [RoutineAction::Preview, RoutineAction::Apply] {
        for args in [
            pause("active"),
            delete(),
            json!({"mode":"delete","id":"missing"}),
        ] {
            assert_eq!(
                request(&other, action, args),
                Err("Routine not found.".into())
            );
        }
    }
    assert_eq!(
        request(
            &home,
            RoutineAction::Preview,
            json!({"mode":"update","id":id,"permissionMode":"full-access"})
        ),
        Err("A routine cannot have more access than this conversation.".into())
    );
    assert_eq!(
        request(&home, RoutineAction::Preview, pause("active")).unwrap(),
        "루틴 고치기 · 아침 뉴스"
    );
    assert_eq!(
        request(&home, RoutineAction::Apply, pause("active")).unwrap(),
        format!("Updated routine {id} (아침 뉴스). next run: 2026-11-21 09:00 (대한민국 표준시).")
    );
    let patched = request(
        &home,
        RoutineAction::Apply,
        json!({"mode":"update", "id":id,
        "name":"새 이름", "status":"paused"}),
    )
    .unwrap();
    assert_eq!(
        patched,
        format!("Updated routine {id} (새 이름). no next run.")
    );
    let ai = state(&shell.handle).1;
    let item = routine(&ai, "새 이름");
    assert_eq!(item["paused"], true);
    assert_eq!(item["prompt"], "질문");
    assert_eq!(item["permission_mode"], "read-only");
    assert_eq!(item["notifications"], false);
    assert_eq!(
        workspace_of(&shell).conversation(&home).unwrap().title,
        "원래 대화"
    );
    assert_eq!(
        request(&home, RoutineAction::Preview, delete()).unwrap(),
        "루틴 지우기 · 새 이름"
    );
    assert_eq!(
        request(&home, RoutineAction::Apply, delete()).unwrap(),
        format!("Deleted routine {id} (새 이름).")
    );
    assert_eq!(state(&shell.handle).1["routines"]["items"], json!([]));
}

#[test]
fn routine_update_previews_and_creates_a_month_end_schedule() {
    let time = FakeTime::new(kst(20, 10, 0));
    let shell = routine_shell_at(TestProfile::new(), Scenario::Echo, &time, false);
    let home = conversation_id(&said(&shell, "매월 결산"));
    let args = json!({
        "mode": "create", "name": "결산", "prompt": "정리",
        "rrule": "FREQ=MONTHLY;BYMONTHDAY=-1;BYHOUR=9;BYMINUTE=0",
        "permissionMode": "read-only"
    });
    assert_eq!(
        routine_tool_request(&shell, &home, RoutineAction::Preview, args.clone()).unwrap(),
        "루틴 만들기 · 결산 · 매월 마지막 날 오전 9:00"
    );
    assert_eq!(state(&shell.handle).1["routines"]["items"], json!([]));
    routine_tool_request(&shell, &home, RoutineAction::Apply, args).unwrap();
    let ai = state(&shell.handle).1;
    let item = routine(&ai, "결산");
    assert_eq!(
        item["schedule"],
        json!({"kind": "monthly", "day": -1, "time": "09:00"})
    );
    assert_eq!(item["next_run_at_ms"], kst(30, 9, 0));
}

#[test]
fn routine_update_pause_cancels_a_running_routine() {
    let shell = shell(Scenario::Slow);
    send(&shell.handle, json!({"type":"ai_new_conversation"})).unwrap();
    let home = conversation_id(&state(&shell.handle).1);
    routine_tool_request(
        &shell,
        &home,
        RoutineAction::Apply,
        json!({
            "mode":"create", "name":"실행 중", "prompt":"질문",
            "rrule":"FREQ=DAILY;BYHOUR=9;BYMINUTE=0"
        }),
    )
    .unwrap();
    let ai = state(&shell.handle).1;
    let id = routine(&ai, "실행 중")["id"].as_str().unwrap();
    shell.clock.hold_sleeps();
    run_permission_routine(&shell, id);
    shell.clock.wait_sleeping();
    assert_eq!(
        routine_tool_request(
            &shell,
            &home,
            RoutineAction::Apply,
            json!({
                "mode":"update", "id":id, "status":"paused"
            })
        )
        .unwrap(),
        format!("Updated routine {id} (실행 중). no next run.")
    );
    let ai = wait_until(&shell.handle, |ai| {
        ai["routines"]["last_finished"]["status"] == "cancelled"
    })
    .1;
    assert_eq!(ai["routines"]["last_finished"]["delivered"], false);
    assert_eq!(routine(&ai, "실행 중")["paused"], true);
    assert!(all_rows(&shell, &home).is_empty());
}

#[test]
fn routine_make_fixture_sends_results_to_the_calling_conversation_and_marks_runs() {
    let shell = shell(Scenario::RoutineMake);
    send(
        &shell.handle,
        json!({"type":"ai_permission_settings_set",
        "default_permission_mode":"full-access"}),
    )
    .unwrap();
    let ai = said(&shell, "아침 뉴스를 알려 줘");
    let home = conversation_id(&ai);
    let id = routine(&ai, "아침 뉴스")["id"].as_str().unwrap();
    let ai = run_routine(&shell, id);
    assert_eq!(
        ai["routines"]["last_finished"]["home_conversation_id"],
        home
    );
    assert_eq!(ai["routines"]["last_finished"]["delivered"], true);
    let run = made_by_last_run(&ai);
    wait_until(&shell.handle, |ai| {
        ai["tasks"]["last_finished"]["conversation_id"] == home
    });
    assert_eq!(
        answer_of(&shell, &home),
        "HOME-SAW ROUTINE-RESULT 오늘의 주요 뉴스를 세 줄로 정리해 줘"
    );
    assert!(tool_results(&shell, &run).is_empty());
    let summary = |ai: &Value, conversation: &str| {
        ai["workspace"]["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == conversation)
            .unwrap()
            .clone()
    };
    assert_eq!(summary(&ai, &run)["routine_run"], id);
    assert!(summary(&ai, &home).get("routine_run").is_none());
    assert!(summary(&ai, &home).get("routine_home").is_none());

    shell.handle.shutdown();
    let mut old = workspace_of(&shell);
    let previous_run = old
        .conversations
        .iter_mut()
        .find(|item| item.id == run)
        .unwrap();
    assert_eq!(previous_run.routine_run.take().as_deref(), Some(id));
    ai_workspace::save(&shell.profile.0.join(DATA_DIR_NAME), &old).unwrap();
    let Shell { profile, .. } = shell;
    let reopened = shell_in(profile, true, Some(Scenario::RoutineMake));
    let ai = state(&reopened.handle).1;
    assert_eq!(summary(&ai, &run)["routine_run"], id);
    assert!(summary(&ai, &home).get("routine_run").is_none());
    assert_eq!(routine(&ai, "아침 뉴스")["origin"], "conversation");
}

#[test]
fn routine_home_creation_rename_and_delete_preserve_the_selected_and_earlier_conversations() {
    let shell = shell(Scenario::RoutineHome);
    let mine = conversation_id(&said(&shell, "내 대화"));
    let (id, home) = make_routine_home(&shell, "아침", "결과");
    let handle = &shell.handle;
    let summary = |id: &str| {
        state(handle).1["workspace"]["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(state(handle).1["workspace"]["active_id"], mine);
    assert_eq!(summary(&home)["title"], "아침");
    assert_eq!(summary(&home)["runtime"], "v1");
    assert_eq!(summary(&home)["routine_home"], id);
    send(
        handle,
        json!({"type":"ai_routine_update", "id": id, "name":"바꾼 이름"}),
    )
    .unwrap();
    assert_eq!(summary(&home)["title"], "바꾼 이름");
    assert!(summary(&mine).get("routine_home").is_none());

    let run = made_by_last_run(&run_routine(&shell, &id));
    let deleted = fields(
        send_outcome(
            handle,
            json!({"type": "ai_delete_conversation", "id": home}),
        )
        .unwrap(),
    );
    assert_eq!(deleted["routines_deleted"], 1);
    assert_eq!(state(handle).1["routines"]["items"], json!([]));
    assert_eq!(summary(&run)["title"], "바꾼 이름");
    assert_eq!(state(handle).1["workspace"]["active_id"], mine);

    let (other, home) = make_routine_home(&shell, "다른 루틴", "결과");
    send(handle, json!({"type":"ai_routine_delete", "id":other})).unwrap();
    assert!(summary(&home).get("routine_home").is_none());
    assert_eq!(summary(&home)["title"], "다른 루틴");
    let deleted =
        fields(send_outcome(handle, json!({"type":"ai_delete_conversation", "id":home})).unwrap());
    assert_eq!(deleted["routines_deleted"], 0);
}

#[test]
fn routine_home_is_backfilled_when_an_old_routine_next_runs() {
    let legacy = shell_in(TestProfile::new(), false, Some(Scenario::Echo));
    let created = fields(
        send_outcome(
            &legacy.handle,
            json!({
                "type":"ai_routine_create", "name":"기존", "prompt":"이전 질문",
                "schedule":daily(), "conversation":"new", "tool_mode":"off",
            }),
        )
        .unwrap(),
    );
    assert_eq!(created["home_conversation_id"], Value::Null);
    let ai = state(&legacy.handle).1;
    assert_eq!(ai["workspace"]["conversations"], json!([]));
    let id = routine(&ai, "기존")["id"].as_str().unwrap();
    legacy.handle.shutdown();
    let store = account_root(&legacy.profile).join("routines.json");
    let saved: Value = serde_json::from_slice(&std::fs::read(store).unwrap()).unwrap();
    assert!(saved["routines"][0].get("home").is_none());
    let Shell { profile, .. } = legacy;
    let shell = shell_in(profile, true, Some(Scenario::RoutineHome));
    assert_eq!(
        routine(&state(&shell.handle).1, "기존")["home_conversation_id"],
        Value::Null
    );
    let ai = run_routine(&shell, id);
    let home = routine(&ai, "기존")["home_conversation_id"]
        .as_str()
        .unwrap();
    assert_eq!(
        ai["routines"]["last_finished"]["home_conversation_id"],
        home
    );
    assert_eq!(ai["routines"]["last_finished"]["delivered"], true);
    assert!(ai["workspace"]["active_id"].is_null());
}
