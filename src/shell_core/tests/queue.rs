use super::*;
use crate::ai::SUBSCRIPTION_LIMIT_ERROR;

#[test]
fn messages_sent_while_a_response_runs_wait_and_are_sent_in_order() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Slow).unwrap();
    connected(&handle);
    assert_eq!(state(&handle).1["queue"], empty_queue());
    // Only `ai_send` says anything about the queue.
    let status = send_outcome(&handle, json!({"type": "ai_status"})).unwrap();
    assert_eq!(status.queued, None);

    // Nothing is running: the message is sent at once. The next two
    // arrive while its answer is being written.
    assert!(!ask(&handle, "하나 둘 셋 넷"));
    assert!(ask(&handle, "  둘째  "));
    assert!(ask(&handle, "셋째"));
    let (_, ai) = state(&handle);
    assert_eq!(ai["running"], true);
    assert_eq!(ai["error"], "");
    // A waiting message is not a message of its conversation yet; the first
    // streaming response may already have delivered a prefix while still running.
    let current = texts(&ai);
    assert_eq!(current.len(), 2);
    assert_eq!(current[0], "하나 둘 셋 넷");
    assert!(
        "하나 둘 셋 넷".starts_with(&current[1]),
        "unexpected streaming prefix: {:?}",
        current[1]
    );
    assert_ne!(ai["messages"][1]["status"], "complete");
    let conversation = ai["workspace"]["active_id"].clone();
    let items = queue_items(&ai);
    assert_eq!(
        ai["queue"],
        json!({"items": [
            {"id": items[0]["id"], "conversation_id": conversation,
                "title": "하나 둘 셋 넷", "prompt": "둘째", "provider": "openai-codex",
                "model": "fixture-echo", "mode": "off", "attachments": 0,
                "queued_at_ms": items[0]["queued_at_ms"]},
            {"id": items[1]["id"], "conversation_id": conversation,
                "title": "하나 둘 셋 넷", "prompt": "셋째", "provider": "openai-codex",
                "model": "fixture-echo", "mode": "off", "attachments": 0,
                "queued_at_ms": items[1]["queued_at_ms"]},
        ], "paused": false, "reason": null, "notice": null})
    );
    assert_ne!(items[0]["id"], items[1]["id"]);
    assert!(items[0]["queued_at_ms"].as_u64().unwrap() > 0);
    assert_eq!(stored_queue(&profile)["items"].as_array().unwrap().len(), 2);

    // They are sent one after the other, each when the answer before
    // it is complete.
    let ai = answered(&handle, 6);
    assert_eq!(
        texts(&ai),
        [
            "하나 둘 셋 넷",
            "하나 둘 셋 넷",
            "둘째",
            "둘째",
            "셋째",
            "셋째"
        ]
    );
    let messages = ai["messages"].as_array().unwrap();
    assert!(messages
        .iter()
        .all(|message| message["status"] == "complete"));
    // The messages that waited say so; the others have no such field.
    assert_eq!(messages[2]["queued"], true);
    assert_eq!(messages[4]["queued"], true);
    for sent_at_once in [0, 1, 3, 5] {
        assert!(messages[sent_at_once].get("queued").is_none());
    }
    assert_eq!(ai["queue"], empty_queue());
    assert_eq!(ai["error"], "");
    assert_eq!(ai["workspace"]["active_id"], conversation);
    assert_eq!(stored_queue(&profile)["items"], json!([]));

    // The queue is empty again: a message is sent at once.
    assert!(!ask(&handle, "넷째"));
    let ai = answered(&handle, 8);
    assert!(ai["messages"][6].get("queued").is_none());
    handle.shutdown();
    let saved = ai_workspace::load(&profile.0.join(DATA_DIR_NAME)).unwrap();
    let saved = &saved.active().unwrap().messages;
    assert!(saved[2].queued && saved[4].queued && !saved[0].queued && !saved[6].queued);
}

#[test]
fn a_cancelled_response_stops_the_queue_until_it_is_resumed() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Slow).unwrap();
    connected(&handle);
    assert!(!ask(&handle, "하나 둘 셋 넷"));
    assert!(ask(&handle, "둘째"));
    assert!(ask(&handle, "셋째"));
    send(&handle, json!({"type": "ai_cancel"})).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["running"], false);
    assert_eq!(ai["messages"][1]["status"], "cancelled");
    assert_eq!(ai["messages"].as_array().unwrap().len(), 2);
    assert_eq!(ai["queue"]["paused"], true);
    assert_eq!(
        ai["queue"]["reason"],
        "앞 응답이 끝나지 못해 대기열을 멈췄습니다."
    );
    assert_eq!(queue_prompts(&ai), ["둘째", "셋째"]);

    // Nothing is running and the queue is stopped: a message sent now
    // goes out at once, and its answer does not start the queue.
    assert!(!ask(&handle, "먼저"));
    let ai = answered(&handle, 4);
    assert_eq!(ai["messages"][3]["status"], "complete");
    assert!(ai["messages"][2].get("queued").is_none());
    assert_eq!(ai["queue"]["paused"], true);
    assert_eq!(queue_prompts(&ai), ["둘째", "셋째"]);

    // The user starts it again: the messages go out in their order.
    send(&handle, json!({"type": "ai_queue_resume"})).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["queue"]["paused"], false);
    assert_eq!(ai["queue"]["reason"], Value::Null);
    assert_eq!(queue_prompts(&ai), ["셋째"]);
    assert_eq!(ai["running"], true);
    let ai = answered(&handle, 8);
    assert_eq!(texts(&ai)[4..], ["둘째", "둘째", "셋째", "셋째"]);
    assert_eq!(ai["messages"][4]["queued"], true);
    assert_eq!(ai["queue"], empty_queue());
    // Resuming a queue that is not stopped changes nothing.
    send(&handle, json!({"type": "ai_queue_resume"})).unwrap();
    assert_eq!(state(&handle).1["queue"], empty_queue());
}

#[test]
fn only_a_response_that_does_not_complete_stops_the_queue_and_a_routine_run_never_does() {
    // (how the response ends, a routine sent it, the queue stops)
    let cases = [
        (Ok("complete"), false, false),
        (Ok("cancelled"), false, true),
        (Ok("error"), false, true),
        (Err("공급자 오류"), false, true),
        (Err(SUBSCRIPTION_LIMIT_ERROR), false, true),
        (Ok("cancelled"), true, false),
        (Err("공급자 오류"), true, false),
    ];
    for (end, routine, stops) in cases {
        let profile = TestProfile::new();
        let mut core = core(&profile);
        let id = core
            .workspace
            .create_conversation(None, "openai-codex", "m")
            .unwrap();
        let assistant = prepare_response(
            &mut core.workspace,
            &id,
            Provider::OpenAiCodex,
            "m",
            StoredMessage::new("user", "질문".into(), "complete", None),
            routine,
        )
        .unwrap();
        core.restore_conversation();
        core.queue.push(waiting_item(&id)).unwrap();
        core.active_request = Some(ActiveRequest {
            provider: Provider::OpenAiCodex,
            request_id: 7,
            conversation_id: id,
            assistant_message_id: assistant,
            background: routine,
            routine,
        });
        core.state.running = true;
        match end {
            Ok(status) => core.finish_response(status).unwrap(),
            Err(message) => core.ai_event(AiEvent::Error {
                provider: Provider::OpenAiCodex,
                request_id: Some(7),
                message: message.into(),
            }),
        }
        assert!(core.active_request.is_none());
        assert_eq!(core.queue.paused(), stops, "{end:?} {routine}");
        assert_eq!(core.state.queue.paused, stops);
        assert_eq!(
            core.state.queue.reason.as_deref(),
            stops.then_some("앞 응답이 끝나지 못해 대기열을 멈췄습니다.")
        );
        assert_eq!(core.queue.items().len(), 1);
        // Whether the next message goes out is the queue's to say.
        assert_eq!(core.queue.waiting(), !stops);
    }
}

#[test]
fn a_message_refused_by_the_checks_before_sending_stays_and_stops_the_queue() {
    let profile = TestProfile::new();
    // This core has no AI module: nothing can be sent.
    let mut core = core(&profile);
    let id = core
        .workspace
        .create_conversation(None, "openai-codex", "m")
        .unwrap();
    core.restore_conversation();
    assert!(!core.queue_tick());
    core.queue.push(waiting_item(&id)).unwrap();
    core.queue.push(waiting_item(&id)).unwrap();
    assert!(core.next_deadline().is_some());
    assert!(core.queue_tick());
    assert_eq!(core.queue.items().len(), 2);
    assert!(core.queue.paused());
    assert_eq!(
        core.state.queue.reason.as_deref(),
        Some("AI 모듈을 초기화하지 못했습니다. 앱을 다시 실행해 주세요.")
    );
    // Nothing became a message, nothing is running, and the error line
    // of the user's own commands is as it was.
    assert!(core.workspace.active().unwrap().messages.is_empty());
    assert!(core.active_request.is_none() && !core.state.running);
    assert_eq!(core.state.error, "시험용 AI 없음");
    // A stopped queue is not tried again by itself.
    assert!(!core.queue_tick());
    // Routines wait for a queue that is about to send, not for one
    // that is stopped.
    assert!(!core.routine_blocked());
    core.queue.resume();
    assert!(core.routine_blocked());
}

#[test]
fn an_archived_conversation_stops_the_queue_and_a_deleted_one_takes_its_messages_along() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Slow).unwrap();
    connected(&handle);
    assert!(!ask(&handle, "하나 둘 셋 넷"));
    assert!(ask(&handle, "둘째"));
    send(&handle, json!({"type": "ai_cancel"})).unwrap();
    let (_, ai) = state(&handle);
    let first = ai["workspace"]["active_id"].clone();
    assert_eq!(ai["queue"]["paused"], true);

    // The conversation is archived before the queue is started again:
    // the check before sending refuses the message, which stays.
    send(
        &handle,
        json!({"type": "ai_archive_conversation", "id": first, "archived": true}),
    )
    .unwrap();
    send(&handle, json!({"type": "ai_queue_resume"})).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["queue"]["paused"], true);
    assert_eq!(ai["queue"]["reason"], QUEUE_CONVERSATION_ARCHIVED);
    assert_eq!(queue_prompts(&ai), ["둘째"]);
    assert_eq!(ai["running"], false);
    assert_eq!(ai["error"], "");
    assert_eq!(ai["workspace"]["active_id"], Value::Null);

    // Out of the archive and started again, it is sent to its
    // conversation, which the user is not looking at.
    send(
        &handle,
        json!({"type": "ai_archive_conversation", "id": first, "archived": false}),
    )
    .unwrap();
    send(&handle, json!({"type": "ai_queue_resume"})).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["queue"], empty_queue());
    assert_eq!(ai["running"], false);
    assert_eq!(ai["messages"], json!([]));
    assert_eq!(ai["workspace"]["active_id"], Value::Null);
    select_conversation(&handle, &first);
    let ai = answered(&handle, 4);
    assert_eq!(texts(&ai)[2..], ["둘째", "둘째"]);
    assert_eq!(ai["messages"][2]["queued"], true);
    assert_eq!(ai["messages"][3]["status"], "complete");

    // A message waits for this conversation again, and the
    // conversation is deleted: the message goes with it.
    assert!(!ask(&handle, "다섯 여섯 일곱 여덟"));
    assert!(ask(&handle, "남는 질문"));
    send(&handle, json!({"type": "ai_cancel"})).unwrap();
    send(
        &handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    assert_eq!(queue_prompts(&state(&handle).1), ["남는 질문"]);
    send(
        &handle,
        json!({"type": "ai_delete_conversation", "id": first}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(
        ai["queue"],
        json!({"items": [], "paused": false, "reason": null,
            "notice": "대화를 지워 그 대화로 보낼 대기 항목 1개도 지웠습니다."})
    );
    assert_eq!(stored_queue(&profile)["items"], json!([]));
}

#[test]
fn a_restart_brings_the_queue_back_stopped_and_a_corrupt_file_is_preserved() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Slow).unwrap();
    connected(&handle);
    assert!(!ask(&handle, "하나 둘 셋 넷"));
    assert!(ask(&handle, "둘째"));
    assert!(ask(&handle, "셋째"));
    handle.shutdown();
    drop(handle);
    assert_eq!(stored_queue(&profile)["items"].as_array().unwrap().len(), 2);

    // The app is started again: the messages are there, and nothing is
    // sent until the user says so.
    let handle = ShellCore::start_with_rt(&profile.0, RtSetup::for_state_test()).unwrap();
    let (revision, ai) = state(&handle);
    assert_eq!(revision, 1);
    assert_eq!(ai["queue"]["paused"], true);
    assert_eq!(
        ai["queue"]["reason"],
        "앱을 다시 켜서 대기열을 멈췄습니다. 이어서 보내려면 다시 시작하세요."
    );
    assert_eq!(queue_prompts(&ai), ["둘째", "셋째"]);
    assert_eq!(queue_items(&ai)[0]["title"], "하나 둘 셋 넷");
    assert_eq!(
        queue_items(&ai)[0]["conversation_id"],
        ai["workspace"]["active_id"]
    );
    let (_, ai) = connected(&handle);
    send(&handle, json!({"type": "ai_tasks_refresh"})).unwrap();
    assert_eq!(ai["running"], false);
    assert_eq!(ai["messages"].as_array().unwrap().len(), 2);
    assert_eq!(ai["messages"][1]["status"], "cancelled");
    assert_eq!(queue_prompts(&state(&handle).1), ["둘째", "셋째"]);

    send(&handle, json!({"type": "ai_queue_resume"})).unwrap();
    let ai = wait_until(&handle, |ai| {
        ai["running"] == false
            && ai["messages"]
                .as_array()
                .is_some_and(|messages| messages.len() == 6)
    })
    .1;
    assert_eq!(texts(&ai)[2..], ["둘째", "둘째", "셋째", "셋째"]);
    assert_eq!(ai["messages"][2]["queued"], true);
    assert_eq!(ai["queue"], empty_queue());
    handle.shutdown();
    drop(handle);

    // A file that is not a queue is kept under another name.
    let directory = profile.0.join(DATA_DIR_NAME).join("ai");
    std::fs::write(directory.join("queue.json"), b"{ broken").unwrap();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Echo).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(
        ai["queue"],
        json!({"items": [], "paused": false, "reason": null,
            "notice": "대기열 파일이 손상되어 빈 대기열로 시작합니다. 원본은 따로 보존했습니다."})
    );
    let kept: Vec<_> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("queue.json.corrupt-"))
        .collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        std::fs::read(directory.join(&kept[0])).unwrap(),
        b"{ broken"
    );
}
