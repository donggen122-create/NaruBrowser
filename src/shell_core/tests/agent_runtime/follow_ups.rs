use super::*;

#[test]
fn a_waiting_message_of_a_session_is_changed_or_taken_out_by_its_commands() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    ask(&shell, "천천히 답해 줘", false).unwrap();
    shell.clock.wait_sleeping();
    let id = conversation_id(&session_is(&shell, "running"));
    let file = id_of_upload(&shell, "memo.txt", b"memo");
    // Three messages wait; the first one has a file.
    assert!(
        ask_with(&shell, "첫째", false, json!([{"type": "file", "id": file}]))
            .unwrap()
            .queued
            .unwrap()
    );
    assert!(ask(&shell, "둘째", false).unwrap().queued.unwrap());
    assert!(ask(&shell, "셋째", false).unwrap().queued.unwrap());
    let (_, ai) = state(&shell.handle);
    let queued = ai["session"]["queued"].as_array().unwrap().clone();
    assert_eq!(queued.len(), 3);
    let update = |timestamp: &Value, text: &str| {
        send(
            &shell.handle,
            json!({"type": "ai_session_queue_update", "conversation_id": id,
                "timestamp": timestamp, "text": text}),
        )
    };
    let remove = |timestamp: &Value| {
        send(
            &shell.handle,
            json!({"type": "ai_session_queue_remove", "conversation_id": id,
                "timestamp": timestamp}),
        )
    };

    // Another text. What is attached stays.
    update(&queued[0]["timestamp"], "  /요약 고친 첫째 ").unwrap();
    let (_, ai) = state(&shell.handle);
    assert_eq!(
        ai["session"]["queued"][0],
        json!({"timestamp": queued[0]["timestamp"], "text": "/요약 고친 첫째",
            "attachments": [{"type": "file", "name": "memo.txt"}]})
    );
    let record = stored_session(&shell, &id);
    assert!(record["queued_messages"][0].get("notes").is_none());
    update(&queued[0]["timestamp"], "그냥 첫째").unwrap();
    let record = stored_session(&shell, &id);
    assert!(record["queued_messages"][0].get("notes").is_none());
    assert_eq!(
        record["queued_messages"][0]["attachments"][0]["name"],
        "memo.txt"
    );

    // What is refused changes nothing.
    assert_eq!(
        rejected(update(&queued[0]["timestamp"], " \n ")),
        RT_QUEUED_EMPTY
    );
    assert_eq!(
        rejected(update(&queued[0]["timestamp"], &"가".repeat(256_001))),
        RT_MESSAGE_TOO_LONG
    );
    assert_eq!(rejected(update(&json!(1), "없는 것")), RT_QUEUE_CONFLICT);
    assert_eq!(rejected(remove(&json!(1))), RT_QUEUE_CONFLICT);
    assert_eq!(
        send(
            &shell.handle,
            json!({"type": "ai_session_queue_remove", "conversation_id": id})
        ),
        Err(CommandError::BadCommand)
    );
    assert_eq!(
        rejected(send(
            &shell.handle,
            json!({"type": "ai_session_queue_remove", "conversation_id": "nobody",
                "timestamp": 1})
        )),
        "대화를 찾을 수 없습니다."
    );
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["session"]["queued"].as_array().unwrap().len(), 3);
    assert_eq!(ai["session"]["queued"][0]["text"], "그냥 첫째");

    // Taken out: the others keep their order, and it cannot be
    // taken out twice.
    remove(&queued[1]["timestamp"]).unwrap();
    let (_, ai) = state(&shell.handle);
    assert_eq!(
        ai["session"]["queued"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["text"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["그냥 첫째", "셋째"]
    );
    assert_eq!(rejected(remove(&queued[1]["timestamp"])), RT_QUEUE_CONFLICT);
    assert_eq!(
        rejected(update(&queued[1]["timestamp"], "늦은 고침")),
        RT_QUEUE_CONFLICT
    );
    // The run is stopped: what waits can still be changed and
    // taken out.
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");
    update(&queued[2]["timestamp"], "고친 셋째").unwrap();
    remove(&queued[0]["timestamp"]).unwrap();
    let (_, ai) = state(&shell.handle);
    assert_eq!(
        ai["session"]["queued"],
        json!([{"timestamp": queued[2]["timestamp"], "text": "고친 셋째",
            "attachments": []}])
    );
}

#[test]
fn ordinary_only_queue_changes_the_archived_target_without_touching_the_selected_draft() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    ask(&shell, "대기열을 만들 실행", false).unwrap();
    shell.clock.wait_sleeping();
    let target = conversation_id(&session_is(&shell, "running"));
    assert_eq!(
        ask(&shell, "남길 메시지", false).unwrap().queued,
        Some(true)
    );
    assert_eq!(
        ask(&shell, "취소할 메시지", false).unwrap().queued,
        Some(true)
    );
    let before = stored_session(&shell, &target);
    let queue = before["queued_messages"].as_array().unwrap();
    let edited = &queue[0]["timestamp"];
    let cancelled = &queue[1]["timestamp"];

    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null, "final_confirm": true}),
    )
    .unwrap();
    let selected = conversation_id(&session_is(&shell, "idle"));
    let kept = stored_session(&shell, &selected);
    assert_ne!(kept["final_confirm"], before["final_confirm"]);
    let draft_id = id_of_upload(&shell, "draft.txt", b"local draft");
    let draft = staging(&shell).join(draft_id).join("draft.txt");
    send(
        &shell.handle,
        json!({"type": "ai_archive_conversation", "id": target, "archived": true}),
    )
    .unwrap();

    send(
        &shell.handle,
        json!({"type": "ai_session_queue_update", "conversation_id": target,
            "timestamp": edited, "text": "  편집한 메시지  ", "ordinary_only": true}),
    )
    .unwrap();
    let remove = || {
        send(
            &shell.handle,
            json!({"type": "ai_session_queue_remove", "conversation_id": target,
                "timestamp": cancelled, "ordinary_only": true}),
        )
    };
    remove().unwrap();
    assert_eq!(rejected(remove()), RT_QUEUE_CONFLICT);
    let after = stored_session(&shell, &target);
    let queue = after["queued_messages"].as_array().unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(&queue[0]["timestamp"], edited);
    assert_eq!(queue[0]["content"][0]["text"], "편집한 메시지");
    assert_eq!(after["final_confirm"], before["final_confirm"]);
    assert_eq!(stored_session(&shell, &selected), kept);
    assert_eq!(conversation_id(&state(&shell.handle).1), selected);
    assert_eq!(std::fs::read(draft).unwrap().as_slice(), b"local draft");
}

#[test]
fn ai_send_expected_active_id_guards_runtime_before_any_send_changes() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    assert_eq!(
        ask_flags(
            &shell,
            "잘못된 전송 대상",
            json!({"expected_active_id": null})
        ),
        Err(CommandError::BadCommand)
    );
    assert_eq!(
        refused(ask_flags(
            &shell,
            "보내지 않을 메시지",
            json!({"expected_active_id": "stale"}),
        )),
        COMPOSER_CONVERSATION_CHANGED
    );
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["workspace"]["active_id"], Value::Null);
    assert_eq!(ai["workspace"]["conversations"], json!([]));

    let first = ask_flags(&shell, "천천히 답해 줘", json!({"expected_active_id": ""})).unwrap();
    shell.clock.wait_sleeping();
    let ai = session_is(&shell, "running");
    let id = conversation_id(&ai);
    assert_eq!(fields(first)["conversation_id"], id);
    let turn = &ai["session"]["open_turn_id"];

    let legacy_client = ask(&shell, "남길 대기", false).unwrap();
    assert_eq!(legacy_client.queued, Some(true));
    let legacy_fields = fields(legacy_client);
    assert!(legacy_fields.get("conversation_id").is_none());
    assert!(legacy_fields["session_seq"]
        .as_u64()
        .is_some_and(|seq| seq > 0));
    assert!(legacy_fields["intake_id"]
        .as_str()
        .is_some_and(|intake| !intake.is_empty()));
    assert_eq!(legacy_fields["transcript_revision"], 0);
    assert_eq!(
        refused(ask_flags(
            &shell,
            "끼우지 않을 메시지",
            json!({"expected_active_id": "", "steer": true, "expected_turn_id": turn}),
        )),
        COMPOSER_CONVERSATION_CHANGED
    );
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["session"]["status"], "running");
    assert_eq!(waiting_texts(&ai["session"], "queued"), ["남길 대기"]);
    assert!(waiting_texts(&ai["session"], "steering").is_empty());

    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");
    let upload = id_of_upload(&shell, "draft.txt", b"local draft");
    let staged_file = staging(&shell).join(&upload).join("draft.txt");
    let before = stored_session(&shell, &id);
    let rows_before = all_rows(&shell, &id);
    assert_eq!(
        refused(ask_flags(
            &shell,
            "보내지 않을 메시지",
            json!({"expected_active_id": "stale", "clear_queue": true,
                "attachments": [{"type": "file", "id": upload}]}),
        )),
        COMPOSER_CONVERSATION_CHANGED
    );
    assert_eq!(conversation_id(&state(&shell.handle).1), id);
    assert_eq!(stored_session(&shell, &id), before);
    assert_eq!(all_rows(&shell, &id), rows_before);
    assert_eq!(
        std::fs::read(&staged_file).unwrap().as_slice(),
        b"local draft"
    );

    ask_flags(
        &shell,
        "비우고 보낼 메시지",
        json!({"expected_active_id": id, "clear_queue": true,
            "attachments": [{"type": "file", "id": upload}]}),
    )
    .unwrap();
    let ai = session_is(&shell, "running");
    assert_eq!(conversation_id(&ai), id);
    assert!(waiting_texts(&ai["session"], "queued").is_empty());
    assert!(!staged_file.exists());
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");
}

#[test]
fn a_message_during_a_run_follows_the_setting_and_the_flags() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["agent_settings"]["follow_up_behavior"], "queue");
    ask(&shell, "천천히 답해 줘", false).unwrap();
    shell.clock.wait_sleeping();
    let ai = session_is(&shell, "running");
    let id = conversation_id(&ai);
    let turn = ai["session"]["open_turn_id"].as_str().unwrap().to_owned();

    // Enter with the setting `queue`: it waits.
    assert!(ask(&shell, "기다릴 것", false).unwrap().queued.unwrap());
    let (_, ai) = state(&shell.handle);
    assert_eq!(waiting_texts(&ai["session"], "queued"), ["기다릴 것"]);
    assert!(ai["session"]["steering"].as_array().unwrap().is_empty());
    // Ctrl+Enter steers whatever the setting says.
    ask_flags(&shell, "바로 끼울 것", json!({"steer": true})).unwrap();
    let (_, ai) = state(&shell.handle);
    assert_eq!(waiting_texts(&ai["session"], "steering"), ["바로 끼울 것"]);

    // Enter with the setting `steer`: it steers. The page sees it.
    set_follow_up(&shell, "steer");
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["agent_settings"]["follow_up_behavior"], "steer");
    ask(&shell, "설정대로 끼울 것", false).unwrap();
    let (_, ai) = state(&shell.handle);
    assert_eq!(
        waiting_texts(&ai["session"], "steering"),
        ["바로 끼울 것", "설정대로 끼울 것"]
    );
    assert_eq!(waiting_texts(&ai["session"], "queued"), ["기다릴 것"]);
    set_follow_up(&shell, "queue");

    // The turn that was seen open: right, wrong.
    ask_flags(
        &shell,
        "이 턴에",
        json!({"steer": true, "expected_turn_id": turn}),
    )
    .unwrap();
    assert_eq!(
        rejected(send(
            &shell.handle,
            json!({"type": "ai_send", "provider": "openai-codex",
                    "model": "fixture-echo", "prompt": "다른 턴에", "steer": true,
                    "expected_turn_id": "no-such-turn"}),
        )),
        RT_TURN_ENDED
    );
    assert_eq!(
        RT_TURN_ENDED,
        "이 턴은 끝났습니다. 메시지를 다시 보내 새 턴을 시작하세요."
    );
    let (_, ai) = state(&shell.handle);
    assert_eq!(waiting_texts(&ai["session"], "steering").len(), 3);

    // Send now: the queued message steers, the conflict sentence
    // the second time.
    let queued = ai["session"]["queued"][0]["timestamp"].clone();
    let send_now = |timestamp: &Value| {
        send(
            &shell.handle,
            json!({"type": "ai_session_queue_send_now", "conversation_id": id,
                "timestamp": timestamp}),
        )
    };
    send_now(&queued).unwrap();
    let (_, ai) = state(&shell.handle);
    assert!(ai["session"]["queued"].as_array().unwrap().is_empty());
    assert_eq!(
        waiting_texts(&ai["session"], "steering").last().unwrap(),
        "기다릴 것"
    );
    assert_eq!(rejected(send_now(&queued)), RT_QUEUE_CONFLICT);
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");
}

#[test]
fn send_now_takes_what_was_attached_along() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    ask(&shell, "천천히 답해 줘", false).unwrap();
    shell.clock.wait_sleeping();
    let id = conversation_id(&session_is(&shell, "running"));
    let file = id_of_upload(&shell, "memo.txt", b"memo");
    ask_with(
        &shell,
        "첨부 있는 것",
        false,
        json!([{"type": "file", "id": file}]),
    )
    .unwrap();
    let (_, ai) = state(&shell.handle);
    let timestamp = ai["session"]["queued"][0]["timestamp"].clone();
    send(
        &shell.handle,
        json!({"type": "ai_session_queue_send_now", "conversation_id": id,
            "timestamp": timestamp}),
    )
    .unwrap();
    let (_, ai) = state(&shell.handle);
    assert!(ai["session"]["queued"].as_array().unwrap().is_empty());
    assert_eq!(
        ai["session"]["steering"][0]["attachments"],
        json!([{"type": "file", "name": "memo.txt"}])
    );
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");
}

#[test]
fn session_send_message_preparation_checks_only_the_target_provider_on_cold_start() {
    let shell = shell(Scenario::Echo);
    send(&shell.handle, json!({"type": "ai_new_conversation"})).unwrap();
    let target = conversation_id(&session_is(&shell, "idle"));
    let Shell {
        profile,
        handle,
        clock,
    } = shell;
    handle.shutdown();

    let handle =
        ShellCore::start_with_rt(&profile.0, setup(true, Some(Scenario::Echo), &clock)).unwrap();
    let shell = Shell {
        profile,
        handle,
        clock,
    };
    let before = stored_session(&shell, &target);
    let openai_connected = |ai: &Value| ai["providers"][0]["connected"] == true;
    assert!(!openai_connected(&state(&shell.handle).1));
    assert_eq!(
        shell.handle.prepare_session_message("missing", WAIT),
        Err("대화를 찾을 수 없습니다.".into())
    );
    assert_eq!(
        shell
            .handle
            .prepare_session_message(&target, Duration::ZERO),
        Err(RT_ACCOUNT_CHECK_TIMEOUT.into())
    );
    assert!(!openai_connected(&state(&shell.handle).1));

    shell.handle.prepare_session_message(&target, WAIT).unwrap();
    let (_, ai) = wait_until(&shell.handle, openai_connected);
    assert_eq!(ai["providers"][1]["connected"], false);
    assert_eq!(conversation_id(&ai), target);
    assert_eq!(stored_session(&shell, &target), before);
    assert!(all_rows(&shell, &target).is_empty());

    assert_eq!(
        send_session_message(&shell, &target, "다시 열고 첫 질문")
            .unwrap()
            .queued,
        Some(false)
    );
}

#[test]
fn session_send_message_uses_the_named_project_and_leaves_the_selected_draft() {
    let shell = shell(Scenario::Echo);
    send(
        &shell.handle,
        json!({"type": "ai_create_project", "name": "일", "instructions": "대상 프로젝트 지침"}),
    )
    .unwrap();
    let project = state(&shell.handle).1["workspace"]["projects"][0]["id"].clone();
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": project, "final_confirm": true}),
    )
    .unwrap();
    let target = conversation_id(&session_is(&shell, "idle"));
    send(
        &shell.handle,
        json!({"type": "ai_session_set", "conversation_id": target, "permission_mode": "read-only"}),
    )
    .unwrap();
    let before = stored_session(&shell, &target);

    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let selected = conversation_id(&session_is(&shell, "idle"));
    let other = stored_session(&shell, &selected);
    let draft = staging(&shell)
        .join(id_of_upload(&shell, "draft.txt", b"draft"))
        .join("draft.txt");

    send(
        &shell.handle,
        json!({"type": "ai_archive_conversation", "id": target, "archived": true}),
    )
    .unwrap();
    assert!(
        refused(send_session_message(&shell, &target, "보낼 메시지")).contains("보관을 해제하세요")
    );
    send(
        &shell.handle,
        json!({"type": "ai_archive_conversation", "id": target, "archived": false}),
    )
    .unwrap();
    assert_eq!(
        refused(send_session_message(&shell, &target, " \n ")),
        "메시지를 입력해 주세요."
    );
    let done = fields(send_session_message(&shell, &target, "  보낼 메시지  ").unwrap());
    assert_eq!(done["queued"], false);
    assert_eq!(done["conversation_id"], target.as_str());
    wait_until(&shell.handle, |ai| {
        ai["tasks"]["last_finished"]["conversation_id"] == target.as_str()
    });
    let rows = all_rows(&shell, &target);
    assert_eq!(user_rows(&rows)[0]["content"][0]["text"], "보낼 메시지");
    assert!(last_answer(&rows).contains("대상 프로젝트 지침"));
    let after = stored_session(&shell, &target);
    for key in ["model", "permission_mode", "final_confirm"] {
        assert_eq!(after[key], before[key]);
    }
    assert_eq!(conversation_id(&state(&shell.handle).1), selected);
    assert_eq!(stored_session(&shell, &selected), other);
    assert_eq!(std::fs::read(draft).unwrap().as_slice(), b"draft");
}

#[test]
fn session_send_message_appends_a_follow_up_even_when_the_composer_would_steer() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    send(&shell.handle, json!({"type": "ai_new_conversation"})).unwrap();
    let other = conversation_id(&session_is(&shell, "idle"));
    send(&shell.handle, json!({"type": "ai_new_conversation"})).unwrap();
    ask(&shell, "첫 질문", false).unwrap();
    shell.clock.wait_sleeping();
    let target = conversation_id(&session_is(&shell, "running"));
    ask(&shell, "기존 대기 메시지", false).unwrap();
    let before = state(&shell.handle).1["session"].clone();
    set_follow_up(&shell, "steer");
    let draft = staging(&shell)
        .join(id_of_upload(&shell, "draft.txt", b"draft"))
        .join("draft.txt");
    assert_eq!(
        send_session_message(&shell, &target, "새 대기 메시지")
            .unwrap()
            .queued,
        Some(true)
    );
    assert_eq!(
        send_session_message(&shell, &other, "별도 대화의 질문")
            .unwrap()
            .queued,
        Some(false)
    );
    let ai = state(&shell.handle).1;
    assert_eq!(conversation_id(&ai), target);
    assert_eq!(ai["session"]["run_id"], before["run_id"]);
    assert_eq!(ai["session"]["steering"], before["steering"]);
    assert_eq!(
        waiting_texts(&ai["session"], "queued"),
        ["기존 대기 메시지", "새 대기 메시지"]
    );
    assert_eq!(std::fs::read(draft).unwrap().as_slice(), b"draft");
    assert_eq!(user_rows(&all_rows(&shell, &target)).len(), 1);
}

#[cfg(windows)]
#[test]
fn session_send_message_can_be_retried_if_the_session_could_not_be_saved() {
    use std::os::windows::fs::OpenOptionsExt;

    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    send(&shell.handle, json!({"type": "ai_new_conversation"})).unwrap();
    let target = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &target);
    let path = dir.join("session.json");
    let lock = |path: &Path| {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap()
    };
    let locked = lock(&path);
    assert!(matches!(
        send_session_message(&shell, &target, "첫 질문"),
        Err(CommandError::Rejected { .. })
    ));
    drop(locked);
    assert!(all_rows(&shell, &target).is_empty());
    assert_eq!(state(&shell.handle).1["session"]["status"], "idle");

    let locked = lock(&shell.profile.0.join("naru/ai/workspace.json"));
    assert_eq!(
        send_session_message(&shell, &target, "첫 질문")
            .unwrap()
            .queued,
        Some(false)
    );
    assert!(state(&shell.handle).1["workspace"]["error"]
        .as_str()
        .is_some_and(|error| !error.is_empty()));
    drop(locked);
    shell.clock.wait_sleeping();
    assert_eq!(user_rows(&all_rows(&shell, &target)).len(), 1);

    let locked = lock(&path);
    assert!(matches!(
        send_session_message(&shell, &target, "대기 메시지"),
        Err(CommandError::Rejected { .. })
    ));
    drop(locked);
    assert!(waiting_texts(&state(&shell.handle).1["session"], "queued").is_empty());
    assert_eq!(
        send_session_message(&shell, &target, "대기 메시지")
            .unwrap()
            .queued,
        Some(true)
    );
    assert_eq!(
        waiting_texts(&state(&shell.handle).1["session"], "queued"),
        ["대기 메시지"]
    );
}

#[test]
fn ordinary_only_queue_send_and_move_preserve_the_target_settings_and_other_draft() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    send(
        &shell.handle,
        json!({"type":"ai_new_conversation", "final_confirm":true}),
    )
    .unwrap();
    let target = conversation_id(&session_is(&shell, "idle"));
    send(
        &shell.handle,
        json!({"type":"ai_session_set", "conversation_id":target,
        "permission_mode":"read-only"}),
    )
    .unwrap();
    ask(&shell, "대기열을 만들 실행", false).unwrap();
    shell.clock.wait_sleeping();
    for text in ["남겨 둘 메시지", "먼저 보낼 메시지"] {
        assert_eq!(ask(&shell, text, false).unwrap().queued, Some(true));
    }
    send(&shell.handle, json!({"type":"ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");
    let before = stored_session(&shell, &target);
    let first = before["queued_messages"][0]["timestamp"].clone();
    let next = before["queued_messages"][1]["timestamp"].clone();
    send(&shell.handle, json!({"type":"ai_new_conversation"})).unwrap();
    let selected = conversation_id(&session_is(&shell, "idle"));
    let other = stored_session(&shell, &selected);
    let draft = staging(&shell)
        .join(id_of_upload(&shell, "draft.txt", b"draft"))
        .join("draft.txt");
    let archive = |archived| {
        send(
            &shell.handle,
            json!({"type":"ai_archive_conversation", "id":target, "archived":archived}),
        )
    };
    let send_now = || {
        send(
            &shell.handle,
            json!({"type":"ai_session_queue_send_now", "conversation_id":target,
        "timestamp":next, "ordinary_only":true}),
        )
    };
    archive(true).unwrap();
    send(
        &shell.handle,
        json!({"type":"ai_session_queue_move", "conversation_id":target,
        "timestamp":next, "before_timestamp":first, "ordinary_only":true}),
    )
    .unwrap();
    let archived = stored_session(&shell, &target);
    assert_eq!(archived["queued_messages"][0]["timestamp"], next);
    assert!(rejected(send_now()).contains("보관을 해제하세요"));
    assert_eq!(stored_session(&shell, &target), archived);

    archive(false).unwrap();
    send_now().unwrap();
    assert_eq!(rejected(send_now()), RT_QUEUE_CONFLICT);
    let after = stored_session(&shell, &target);
    assert_eq!(after["queued_messages"].as_array().unwrap().len(), 1);
    assert_eq!(after["queued_messages"][0]["timestamp"], first);
    for key in ["model", "permission_mode", "final_confirm"] {
        assert_eq!(after[key], before[key]);
    }
    assert_eq!(stored_session(&shell, &selected), other);
    assert_eq!(conversation_id(&state(&shell.handle).1), selected);
    assert_eq!(std::fs::read(draft).unwrap().as_slice(), b"draft");
}

#[cfg(windows)]
#[test]
fn ordinary_only_queue_send_start_failure_keeps_the_item_waiting() {
    use std::os::windows::fs::OpenOptionsExt;

    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    ask(&shell, "시작", false).unwrap();
    shell.clock.wait_sleeping();
    ask(&shell, "기다리던 메시지", false).unwrap();
    send(&shell.handle, json!({"type":"ai_cancel"})).unwrap();
    let ai = session_is(&shell, "interrupted");
    let target = conversation_id(&ai);
    let dir = session_dir(&shell, &target);
    let path = dir.join("session.json");
    let transcript = dir.join(agent_rt::transcript::FILE_NAME);
    let before = std::fs::read(&path).unwrap();
    let transcript_before = std::fs::read(&transcript).unwrap();
    let rows_before = all_rows(&shell, &target);
    let locked = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    let send_now = || {
        send(
            &shell.handle,
            json!({"type":"ai_session_queue_send_now", "conversation_id":target,
        "timestamp":ai["session"]["queued"][0]["timestamp"], "ordinary_only":true}),
        )
    };
    assert!(matches!(send_now(), Err(CommandError::Rejected { .. })));
    drop(locked);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(std::fs::read(&transcript).unwrap(), transcript_before);
    assert_eq!(all_rows(&shell, &target), rows_before);
    let latest = state(&shell.handle).1;
    assert_eq!(latest["session"]["queued"], ai["session"]["queued"]);
    assert_eq!(latest["session"]["status"], "interrupted");
    assert!(latest["session"]["run_id"].is_null());

    send_now().unwrap();
    assert!(session_is(&shell, "running")["session"]["queued"]
        .as_array()
        .unwrap()
        .is_empty());
    let retry_row_count = |rows: &[Value]| {
        rows.iter()
            .filter(|row| row["role"] == "user" && row["content"][0]["text"] == "기다리던 메시지")
            .count()
    };
    assert_eq!(retry_row_count(&all_rows(&shell, &target)), 1);
    let disk_rows: Vec<Value> = std::fs::read_to_string(transcript)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(retry_row_count(&disk_rows), 1);
}

#[test]
fn a_queued_message_is_moved_before_another_or_to_the_end_and_the_queue_has_a_limit() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    ask(&shell, "천천히 답해 줘", false).unwrap();
    shell.clock.wait_sleeping();
    let id = conversation_id(&session_is(&shell, "running"));
    for text in ["가", "나", "다"] {
        ask(&shell, text, false).unwrap();
    }
    let order = |shell: &Shell| -> Vec<String> {
        waiting_texts(&state(&shell.handle).1["session"], "queued")
    };
    let stamps: Vec<Value> = state(&shell.handle).1["session"]["queued"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["timestamp"].clone())
        .collect();
    let mv = |timestamp: &Value, before: Value| {
        send(
            &shell.handle,
            json!({"type": "ai_session_queue_move", "conversation_id": id,
                "timestamp": timestamp, "before_timestamp": before}),
        )
    };
    // To the end (`null`), before the first, and with the field
    // left out.
    mv(&stamps[0], Value::Null).unwrap();
    assert_eq!(order(&shell), ["나", "다", "가"]);
    mv(&stamps[0], stamps[1].clone()).unwrap();
    assert_eq!(order(&shell), ["가", "나", "다"]);
    send(
        &shell.handle,
        json!({"type": "ai_session_queue_move", "conversation_id": id,
            "timestamp": stamps[1]}),
    )
    .unwrap();
    assert_eq!(order(&shell), ["가", "다", "나"]);
    // What is not waiting.
    assert_eq!(rejected(mv(&json!(1), Value::Null)), RT_QUEUE_MOVE_CONFLICT);
    assert_eq!(rejected(mv(&stamps[0], json!(1))), RT_QUEUE_MOVE_CONFLICT);
    assert_eq!(
        RT_QUEUE_MOVE_CONFLICT,
        "대기열이 바뀌었습니다. 다시 옮겨 주세요."
    );
    assert_eq!(order(&shell), ["가", "다", "나"]);

    // Thirty-two wait at most.
    for number in 3..32 {
        ask(&shell, &format!("대기 {number}"), false).unwrap();
    }
    assert_eq!(order(&shell).len(), 32);
    assert_eq!(
        refused(ask(&shell, "서른세 번째", false)),
        "대기 메시지는 32개까지 둘 수 있습니다."
    );
    assert_eq!(
        refused(ask_flags(&shell, "끼워 넣기도", json!({"steer": true}))),
        RT_QUEUE_FULL
    );
    assert_eq!(order(&shell).len(), 32);
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");
}

#[test]
fn after_a_stop_the_queue_is_paused_and_a_new_message_may_clear_it() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    ask(&shell, "천천히 답해 줘", false).unwrap();
    shell.clock.wait_sleeping();
    let ai = session_is(&shell, "running");
    let id = conversation_id(&ai);
    assert_eq!(ai["session"]["queue_paused"], false);
    ask(&shell, "대기 하나", false).unwrap();
    ask_flags(&shell, "방향", json!({"steer": true})).unwrap();
    ask(&shell, "대기 둘", false).unwrap();
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    let ai = session_is(&shell, "interrupted");
    // Paused: the page shows "중단해서 대기열이 멈췄습니다".
    assert_eq!(ai["session"]["queue_paused"], true);
    assert_eq!(ai["session"]["open_turn_id"], Value::Null);
    assert_eq!(
        (
            waiting_texts(&ai["session"], "queued"),
            waiting_texts(&ai["session"], "steering")
        ),
        (
            vec!["대기 하나".to_owned(), "대기 둘".to_owned()],
            vec!["방향".to_owned()]
        )
    );
    // A steer that names the ended turn is refused.
    assert_eq!(
        refused(ask_flags(
            &shell,
            "늦었다",
            json!({"steer": true, "expected_turn_id": "no-such-turn"})
        )),
        RT_TURN_ENDED
    );
    // Resume sends all of them in one run.
    send(
        &shell.handle,
        json!({"type": "ai_session_continue", "conversation_id": id}),
    )
    .unwrap();
    let (_, ai) = state(&shell.handle);
    assert!(ai["session"]["queued"].as_array().unwrap().is_empty());
    assert!(ai["session"]["steering"].as_array().unwrap().is_empty());
    let users: Vec<String> = all_rows(&shell, &id)
        .iter()
        .filter(|row| row["role"] == "user")
        .map(|row| row["content"][0]["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(users, ["천천히 답해 줘", "방향", "대기 하나", "대기 둘"]);
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");
}

#[test]
fn clear_queue_removes_the_waiting_messages_before_the_new_one_is_sent() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    ask(&shell, "천천히 답해 줘", false).unwrap();
    shell.clock.wait_sleeping();
    let id = conversation_id(&session_is(&shell, "running"));
    ask(&shell, "지워질 대기", false).unwrap();
    ask_flags(&shell, "지워질 방향", json!({"steer": true})).unwrap();
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");

    // `clear_queue: false` leaves them stored, and they are not sent.
    ask_flags(&shell, "남기고 보냄", json!({"clear_queue": false})).unwrap();
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["session"]["status"], "running");
    assert_eq!(waiting_texts(&ai["session"], "queued"), ["지워질 대기"]);
    assert_eq!(waiting_texts(&ai["session"], "steering"), ["지워질 방향"]);
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");

    // `clear_queue: true` removes them, the note goes along.
    ask_flags(&shell, "비우고 보냄", json!({"clear_queue": true})).unwrap();
    let (_, ai) = state(&shell.handle);
    assert!(ai["session"]["queued"].as_array().unwrap().is_empty());
    assert!(ai["session"]["steering"].as_array().unwrap().is_empty());
    assert_eq!(ai["session"]["queue_paused"], false);
    let rows = all_rows(&shell, &id);
    assert!(rows.iter().any(|row| row["kind"] == "interrupted_request"));
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");
}
