use super::*;

#[test]
fn conversation_read_tracks_creation_send_selection_and_the_read_command() {
    let shell = shell(Scenario::Notify);
    let read_at = |id: &str| {
        workspace_of(&shell)
            .conversation(id)
            .unwrap()
            .read_at
            .unwrap()
    };
    let new_conversation = || {
        send(
            &shell.handle,
            json!({"type": "ai_new_conversation", "project_id": null}),
        )
        .unwrap();
        let ai = session_is(&shell, "idle");
        let id = conversation_id(&ai);
        let item = ai["tasks"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["conversation_id"] == id.as_str())
            .unwrap();
        assert_eq!(item["unread"], false);
        id
    };
    let id = new_conversation();
    let created_read = read_at(&id);
    let start = || {
        let before = unix_millis();
        ask(&shell, "끝나면 알려 줘", false).unwrap();
        let ai = wait_until(&shell.handle, |ai| ai["notice_request"].is_object()).1;
        assert_eq!(ai["session"]["status"], "running");
        assert_eq!(ai["tasks"]["items"][0]["unread"], false);
        let sent_read = read_at(&id);
        assert!(sent_read >= before && sent_read >= created_read);
        // A fast run can finish during the same millisecond as the send.
        while unix_millis() <= sent_read {
            std::thread::sleep(Duration::from_millis(1));
        }
        send(
            &shell.handle,
            json!({"type": "ai_notice_result", "id": ai["notice_request"]["id"], "shown": true}),
        )
        .unwrap();
        let ai = session_is(&shell, "idle");
        let item = ai["tasks"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["conversation_id"] == id.as_str())
            .unwrap();
        assert_eq!(item["unread"], true);
        item["updated_at_ms"].as_u64().unwrap()
    };
    let finished = start();
    let read = |id: &str| {
        send(
            &shell.handle,
            json!({"type": "ai_conversation_read", "id": id}),
        )
    };
    read(&id).unwrap();
    assert_eq!(state(&shell.handle).1["tasks"]["items"][0]["unread"], false);
    assert!(read_at(&id) >= finished);
    read(&id).unwrap();
    assert_eq!(rejected(read("unknown")), "대화를 찾을 수 없습니다.");

    let finished = start();
    let other = new_conversation();
    assert_ne!(id, other);
    send(
        &shell.handle,
        json!({"type": "ai_select_conversation", "id": id}),
    )
    .unwrap();
    let (_, ai) = state(&shell.handle);
    assert_eq!(conversation_id(&ai), id);
    assert!(read_at(&id) >= finished);
    assert!(ai["tasks"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["unread"] == false));
}

#[test]
fn conversation_read_limits_writes_for_an_already_read_conversation() {
    let profile = TestProfile::new();
    let mut core = core(&profile);
    let id = core
        .workspace
        .create_conversation(None, "openai-codex", "model")
        .unwrap();
    assert_eq!(core.next_read_at(&id, 1).unwrap(), Some(1));
    let now = unix_millis();
    core.workspace.set_read_at(&id, now).unwrap();
    assert_eq!(core.next_read_at(&id, now - 1).unwrap(), None);
    assert_eq!(core.next_read_at(&id, now + 1_000).unwrap(), None);
    assert_eq!(
        core.next_read_at(&id, now + 1_001).unwrap(),
        Some(now + 1_001)
    );

    // A no-op must not create workspace.json or trigger a save.
    core.workspace.set_read_at(&id, u64::MAX).unwrap();
    core.command_inner(Command::AiConversationRead { id })
        .unwrap();
    assert!(!profile.0.join("ai/workspace.json").exists());
}

#[test]
fn conversation_read_requires_an_assistant_row_or_suspension_and_a_newer_nonrunning_session() {
    let mut workspace = Workspace::default();
    let id = workspace
        .create_conversation(None, "openai-codex", "model")
        .unwrap();
    let mut conversation = workspace.conversation(&id).unwrap().clone();
    let mut session = agent_rt::SessionOverview {
        id,
        status: SessionStatus::Idle,
        suspension: None,
        updated_at_ms: 200,
        routine_id: None,
        waiting: 0,
    };
    assert!(!session_is_unread(&conversation, &session, || false));
    for status in [
        SessionStatus::Idle,
        SessionStatus::Errored,
        SessionStatus::Suspended,
        SessionStatus::Interrupted,
        SessionStatus::Aborted,
        SessionStatus::Running,
    ] {
        session.status = status;
        conversation.read_at = None;
        assert_eq!(
            session_is_unread(&conversation, &session, || true),
            status != SessionStatus::Running,
            "{status:?}"
        );
        conversation.read_at = Some(200);
        assert!(
            !session_is_unread(&conversation, &session, || true),
            "{status:?}"
        );
        conversation.read_at = Some(199);
        assert_eq!(
            session_is_unread(&conversation, &session, || true),
            status != SessionStatus::Running,
            "{status:?}"
        );
    }
    session.status = SessionStatus::Suspended;
    session.suspension = Some(json!({"kind": "approval"}));
    assert!(session_is_unread(&conversation, &session, || false));
}

#[test]
fn the_task_list_is_the_sessions_and_the_end_of_a_run_is_the_task_that_ended_last() {
    let shell = shell(Scenario::Echo);
    let (_, ai) = state(&shell.handle);
    assert_eq!(
        ai["tasks"],
        json!({"items": [], "attention": {"approval": false, "run_id": null},
            "last_finished": null})
    );
    let ai = said(&shell, "고래 이야기");
    let first = conversation_id(&ai);
    let last = &ai["tasks"]["last_finished"];
    assert_eq!(
        *last,
        json!({"run_id": last["run_id"], "conversation_id": first, "status": "completed",
            "title": "고래 이야기", "finished_at_ms": last["finished_at_ms"]})
    );
    assert!(last["run_id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(last["finished_at_ms"].as_u64().is_some_and(|ms| ms > 0));
    // The run id is the one of the turn in the transcript.
    assert_eq!(all_rows(&shell, &first)[0]["runId"], last["run_id"]);

    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let ai = said(&shell, "문어 이야기");
    let second = conversation_id(&ai);
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["tasks"]["last_finished"]["conversation_id"] == second.as_str()
    });
    // One entry for every conversation, the one that changed last first.
    let items = ai["tasks"]["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .map(|item| (
                item["conversation_id"].as_str().unwrap(),
                item["status"].as_str().unwrap()
            ))
            .collect::<Vec<_>>(),
        [(second.as_str(), "idle"), (first.as_str(), "idle")]
    );
    assert_eq!(
        items[1],
        json!({"conversation_id": first, "title": "고래 이야기", "status": "idle",
            "updated_at_ms": items[1]["updated_at_ms"],
            "preview": answer_of(&shell, &first).split_whitespace().collect::<Vec<_>>()
                .join(" ").chars().take(100).collect::<String>(),
            "project_id": null, "routine": false,
            "unread": items[1]["updated_at_ms"].as_u64()
                > workspace_of(&shell).conversation(&first).unwrap().read_at,
            "provider": "openai-codex", "model": "fixture-echo"})
    );
    assert!(items[0]["updated_at_ms"].as_u64() >= items[1]["updated_at_ms"].as_u64());
    // A conversation that is put away leaves the list; "다시 요청"
    // has nothing to send again.
    send(
        &shell.handle,
        json!({"type": "ai_archive_conversation", "id": first, "archived": true}),
    )
    .unwrap();
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["tasks"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        rejected(send(
            &shell.handle,
            json!({"type": "ai_task_retry", "run_id": last["run_id"]})
        )),
        TASK_NOT_FOUND
    );

    // With the switch off the list is the one of the old structure
    // again; the sessions stay where they are.
    shell.handle.shutdown();
    let Shell { profile, .. } = shell;
    let shell = shell_in(profile, false, Some(Scenario::Echo));
    let (_, ai) = state(&shell.handle);
    assert_eq!(
        ai["tasks"],
        json!({"items": [], "attention": {"approval": false, "run_id": null},
            "last_finished": null})
    );
}

#[test]
fn task_previews_follow_the_last_answer_and_keep_the_project_after_restart() {
    let shell = shell(Scenario::Echo);
    send(
        &shell.handle,
        json!({"type": "ai_create_project", "name": "일", "instructions": ""}),
    )
    .unwrap();
    let project = state(&shell.handle).1["workspace"]["projects"][0]["id"].clone();
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": project}),
    )
    .unwrap();
    let ai = session_is(&shell, "idle");
    let id = conversation_id(&ai);
    assert_eq!(ai["tasks"]["items"][0]["preview"], "");
    assert_eq!(ai["tasks"]["items"][0]["project_id"], project);
    assert_eq!(ai["tasks"]["items"][0]["routine"], false);

    let ai = said(&shell, &"가".repeat(120));
    let first = ai["tasks"]["items"][0]["preview"].as_str().unwrap();
    assert!(first.starts_with("받은 요청을 그대로 적습니다. - message: 가가가"));
    assert_eq!(first.chars().count(), 100);
    let ai = said(&shell, &format!("새   답\n\n{}", "나".repeat(120)));
    let preview = ai["tasks"]["items"][0]["preview"].clone();
    let first = preview.as_str().unwrap();
    assert!(first.starts_with("받은 요청을 그대로 적습니다. - message: 새 답 / 나나나"));
    assert_eq!(first.chars().count(), 100);

    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    shell.handle.shutdown();
    let Shell { profile, .. } = shell;
    let shell = shell_in(profile, true, Some(Scenario::Echo));
    let (_, ai) = state(&shell.handle);
    let items = ai["tasks"]["items"].as_array().unwrap();
    let item = items
        .iter()
        .find(|item| item["conversation_id"] == id)
        .unwrap();
    assert_eq!(item["preview"], preview);
    assert_eq!(item["project_id"], project);
}

#[test]
fn a_run_that_is_stopped_or_fails_ends_as_cancelled_or_failed() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    ask(&shell, "천천히", false).unwrap();
    shell.clock.wait_sleeping();
    let ai = session_is(&shell, "running");
    let id = conversation_id(&ai);
    assert_eq!(ai["tasks"]["items"][0]["status"], "running");
    assert_eq!(ai["tasks"]["last_finished"], Value::Null);
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| !ai["tasks"]["last_finished"].is_null());
    assert_eq!(ai["tasks"]["last_finished"]["status"], "cancelled");
    assert_eq!(ai["tasks"]["last_finished"]["conversation_id"], id.as_str());
    assert_eq!(ai["tasks"]["items"][0]["status"], "interrupted");

    let shell = shell_in(TestProfile::new(), true, Some(Scenario::Fail));
    ask(&shell, "실패할 질문", false).unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| !ai["tasks"]["last_finished"].is_null());
    assert_eq!(ai["tasks"]["last_finished"]["status"], "failed");
    assert_eq!(ai["tasks"]["last_finished"]["title"], "실패할 질문");
    assert_eq!(ai["tasks"]["items"][0]["status"], "errored");
}

#[test]
fn stop_conversation_interrupts_an_unselected_run_and_leaves_the_selected_run_alone() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    ask(&shell, "첫 실행", false).unwrap();
    shell.clock.wait_sleeping();
    let target = conversation_id(&session_is(&shell, "running"));
    ask(&shell, "첫 실행 대기 메시지", false).unwrap();
    let queue = stored_session(&shell, &target)["queued_messages"].clone();
    assert_eq!(queue.as_array().unwrap().len(), 1);
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let selected = conversation_id(&session_is(&shell, "idle"));
    let stop = |id: &str| {
        send(
            &shell.handle,
            json!({"type": "ai_stop_conversation", "id": id}),
        )
    };
    assert!(matches!(
        stop("missing"),
        Err(CommandError::Rejected { .. })
    ));
    assert_eq!(rejected(stop(&selected)), CONVERSATION_NOT_RUNNING);
    ask(&shell, "둘째 실행", false).unwrap();
    let other_run = session_is(&shell, "running")["session"]["run_id"].clone();

    stop(&target).unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["tasks"]["items"].as_array().unwrap().iter().any(|item| {
            item["conversation_id"] == target.as_str() && item["status"] == "interrupted"
        })
    });
    assert_eq!(conversation_id(&ai), selected);
    assert_eq!(ai["session"]["status"], "running");
    assert_eq!(ai["session"]["run_id"], other_run);
    assert_eq!(stored_session(&shell, &target)["queued_messages"], queue);
    assert_eq!(rejected(stop(&target)), CONVERSATION_NOT_RUNNING);
    shell.handle.shutdown();
}

#[test]
fn what_a_session_waits_for_is_said_in_one_line_for_each_of_the_three_kinds() {
    // A question: the first one.
    let shell = shell(Scenario::PermAsk);
    ask(&shell, "물어봐", false).unwrap();
    let ai = waiting(&shell);
    let id = conversation_id(&ai);
    let attention = &ai["tasks"]["attention"];
    assert_eq!(attention["approval"], true);
    assert_eq!(attention["conversation_id"], id.as_str());
    assert_eq!(attention["kind"], "ask-user-question");
    assert_eq!(attention["text"], "보고서를 어떤 형식으로 만들까요?");
    assert_eq!(attention["session"]["kind"], "ask-user-question");
    assert_eq!(ai["tasks"]["items"][0]["status"], "suspended");
    // Stopped: nothing waits any more.
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    let ai = session_is(&shell, "interrupted");
    assert_eq!(
        ai["tasks"]["attention"],
        json!({"approval": false, "run_id": null})
    );

    // A confirmation: its title and message.
    let shell = shell_in(TestProfile::new(), true, Some(Scenario::PermConfirm));
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null, "final_confirm": true}),
    )
    .unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    std::fs::write(
        session_dir(&shell, &id).join("tmp").join("r4-confirm.png"),
        crate::file_attach::samples::png(4, 4),
    )
    .unwrap();
    ask(&shell, "보내 줘", false).unwrap();
    let ai = waiting(&shell);
    assert_eq!(ai["tasks"]["attention"]["kind"], "action-confirmation");
    assert_eq!(
        ai["tasks"]["attention"]["text"],
        "메일 보내기: kim@example.com에게 초안을 보냅니다."
    );
}

#[test]
fn the_line_of_a_waiting_session_follows_the_approval_card() {
    let line = |suspension: Value| attention_text(&suspension);
    let approval = |request: Value| json!({"kind": "approval", "request": request});
    assert_eq!(
        line(approval(
            json!({"type": "file", "op": "read", "path": "D:\\자료\\a.txt"})
        )),
        "읽기 D:\\자료\\a.txt"
    );
    assert_eq!(
        line(approval(
            json!({"type": "file", "op": "write", "path": "a.txt"})
        )),
        "쓰기 a.txt"
    );
    assert_eq!(
        line(approval(
            json!({"type": "tool", "name": "repl", "title": "양식 채우기", "args": "{}"})
        )),
        "양식 채우기"
    );
    assert_eq!(
        line(approval(
            json!({"type": "tool", "name": "mcp__x", "title": " ", "args": "{}"})
        )),
        "mcp__x"
    );
    for (action, verb) in [
        ("read", "브라우저 읽기"),
        ("modify", "브라우저 조작"),
        ("download", "브라우저에서 내려받기"),
    ] {
        assert_eq!(
            line(approval(
                json!({"type": "browser", "action": action, "url": "https://a.example/x"})
            )),
            format!("{verb} https://a.example/x")
        );
    }
    assert_eq!(
        line(approval(
            json!({"type": "network", "url": "https://api.example/"})
        )),
        "네트워크 접근 https://api.example/"
    );
    assert_eq!(
        line(
            json!({"kind": "action-confirmation", "title": "  메일\n보내기 ",
                "message": "  초안을\t보냅니다.\n"})
        ),
        "메일 보내기: 초안을 보냅니다."
    );
    assert_eq!(
        line(json!({"kind": "action-confirmation", "title": "  메일 보내기 "})),
        "메일 보내기"
    );
    assert_eq!(
        line(json!({"kind": "action-confirmation", "title": "메일 보내기", "message": "  \t"})),
        "메일 보내기"
    );
    assert_eq!(
        line(json!({"kind": "ask-user-question", "questions": [
            {"question": "첫 질문?", "header": "h"}, {"question": "둘째?", "header": "g"}]})),
        "첫 질문?"
    );
    assert_eq!(line(json!({"kind": "other"})), "");
    // A long line is cut.
    let long =
        line(json!({"kind": "action-confirmation", "title": "확인", "message": "가".repeat(500)}));
    assert_eq!(long.chars().count(), ATTENTION_TEXT_CHARS);
    assert!(long.starts_with("확인: 가"));
    assert!(long.ends_with('…'));
}
