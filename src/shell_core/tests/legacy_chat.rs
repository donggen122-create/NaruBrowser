use super::*;

#[test]
fn sending_needs_the_selected_model_and_a_connected_account() {
    let profile = TestProfile::new();
    let handle = ShellCore::start(&profile.0).unwrap();
    let rejected = send(
        &handle,
        json!({"type": "ai_send", "provider": "openai-codex", "model": "m", "prompt": "안녕"}),
    );
    let Err(CommandError::Rejected { message, .. }) = rejected else {
        panic!("sending without a model must be rejected");
    };
    assert_eq!(message, "현재 선택한 공급자와 모델로 메시지를 보내세요.");
    let (_, ai) = state(&handle);
    assert_eq!(ai["error"], message);
    assert_eq!(ai["running"], false);
    assert_eq!(ai["messages"], json!([]));
    assert_eq!(ai["workspace"]["conversations"], json!([]));
}

#[test]
fn ai_send_expected_active_id_also_guards_legacy_chat() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Echo).unwrap();
    connected(&handle);
    let mut message = json!({"type": "ai_send", "provider": "openai-codex",
        "model": "fixture-echo", "prompt": "선택한 대화에 보낼 메시지", "expected_active_id": ""});
    let done = send_outcome(&handle, message.clone()).unwrap();
    let (_, ai) = wait_until(&handle, |ai| ai["running"] == false);
    let previous = &ai["workspace"]["active_id"];
    assert!(previous.is_string());
    let result: Value = serde_json::from_str(&done.to_json()).unwrap();
    assert_eq!(&result["conversation_id"], previous);

    send(
        &handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let current = state(&handle).1["workspace"]["active_id"].clone();
    assert_ne!(previous, &current);
    message["expected_active_id"] = previous.clone();
    assert_eq!(
        rejected(send(&handle, message.clone())),
        COMPOSER_CONVERSATION_CHANGED
    );
    let (_, ai) = state(&handle);
    assert_eq!(ai["workspace"]["active_id"], current);
    assert_eq!(ai["messages"], json!([]));

    message["expected_active_id"] = current.clone();
    let done = send_outcome(&handle, message).unwrap();
    assert!(done.fields.is_none());
    let (_, ai) = wait_until(&handle, |ai| {
        ai["running"] == false
            && ai["messages"]
                .as_array()
                .is_some_and(|rows| rows.len() == 2)
    });
    assert_eq!(ai["workspace"]["active_id"], current);
    assert_eq!(ai["messages"][0]["text"], "선택한 대화에 보낼 메시지");
}

#[test]
fn fixture_message_streams_pieces_completes_and_is_saved() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Echo).unwrap();
    let (_, ai) = connected(&handle);
    assert_eq!(
        ai["models"],
        json!([{"id": "fixture-echo", "name": "Fixture Echo",
            "thinking_levels": ["low", "medium", "high"], "default_thinking_level": null,
            "supports_fast_mode": false}])
    );
    assert_eq!(ai["providers"][1]["provider"], "claude-code");

    for (prompt, expected) in [
        ("", "메시지는 1~8,000자여야 합니다."),
        ("   ", "메시지는 1~8,000자여야 합니다."),
    ] {
        let rejected = send(
            &handle,
            json!({"type": "ai_send", "provider": "openai-codex", "model": "fixture-echo", "prompt": prompt}),
        );
        assert!(
            matches!(&rejected, Err(CommandError::Rejected { message, .. }) if message == expected),
            "{rejected:?}"
        );
    }

    let prompt = "나루 셸 코어에게 보내는 첫 질문";
    let (before, _) = state(&handle);
    let sent = send(
        &handle,
        json!({"type": "ai_send", "provider": "openai-codex", "model": "fixture-echo", "prompt": prompt}),
    )
    .unwrap();
    let (finished, ai) = wait_until(&handle, |ai| {
        ai["running"] == false && ai["messages"].as_array().is_some_and(|m| m.len() == 2)
    });
    assert!(sent > before);
    assert!(finished >= sent);
    assert_eq!(ai["error"], "");
    assert_eq!(ai["messages"][0]["role"], "user");
    assert_eq!(ai["messages"][0]["text"], prompt);
    assert_eq!(ai["messages"][1]["role"], "assistant");
    assert_eq!(ai["messages"][1]["text"], prompt);
    assert_eq!(ai["messages"][1]["status"], "complete");
    assert_eq!(
        ai["messages"][1]["author"],
        json!({"provider": "openai-codex", "model": "fixture-echo"})
    );
    let conversation = &ai["workspace"]["conversations"][0];
    assert_eq!(conversation["title"], prompt);
    assert_eq!(ai["workspace"]["active_id"], conversation["id"]);

    // Stored below <profile>\naru, never in the Chromium profile itself.
    handle.shutdown();
    assert!(profile.0.join("naru").join("ai").is_dir());
    assert!(!profile.0.join("ai").exists());
    let saved = ai_workspace::load(&profile.0.join("naru")).unwrap();
    assert_eq!(saved.active().unwrap().messages[1].text, prompt);
    assert_eq!(saved.active().unwrap().messages[1].status, "complete");
}

#[test]
fn slow_fixture_message_is_cancelled_with_its_partial_text() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Slow).unwrap();
    connected(&handle);
    let prompt = "가나다라마바사아자차카타파하".repeat(4);
    let send_command = json!({"type": "ai_send", "provider": "openai-codex", "model": "fixture-echo", "prompt": prompt});
    send(&handle, send_command.clone()).unwrap();
    let (_, ai) = wait_until(&handle, |ai| {
        ai["messages"][1]["text"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    });
    assert_eq!(ai["running"], true);
    assert_eq!(ai["messages"][1]["status"], "streaming");

    // Nothing else may edit the workspace while a response runs (a
    // message sent now waits in the queue: see the queue tests).
    for busy in [
        json!({"type": "ai_new_conversation", "project_id": null}),
        json!({"type": "ai_select", "provider": "claude-code", "model": ""}),
    ] {
        assert!(matches!(
            send(&handle, busy),
            Err(CommandError::Rejected { message, .. })
                if message == "진행 중인 응답 또는 로그인을 먼저 마치거나 취소하세요."
        ));
    }

    send(&handle, json!({"type": "ai_cancel"})).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["running"], false);
    assert_eq!(ai["error"], "");
    assert_eq!(ai["messages"][1]["status"], "cancelled");
    let partial = ai["messages"][1]["text"].as_str().unwrap().to_owned();
    assert!(!partial.is_empty() && partial.len() < prompt.len());
    assert!(prompt.starts_with(&partial));

    // Late pieces of the cancelled request never arrive.
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(state(&handle).1["messages"][1]["text"], partial.as_str());

    // The next message runs; the cancelled pair is not sent as history.
    send(&handle, json!({"type": "ai_send", "provider": "openai-codex", "model": "fixture-echo", "prompt": "다시"})).unwrap();
    let (_, ai) = wait_until(&handle, |ai| {
        ai["running"] == false && ai["messages"].as_array().is_some_and(|m| m.len() == 4)
    });
    assert_eq!(ai["messages"][3]["text"], "다시");
    assert_eq!(ai["messages"][3]["status"], "complete");
}

#[test]
fn stop_conversation_checks_legacy_request_ownership_and_preserves_waiting_messages() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Slow).unwrap();
    connected(&handle);
    send(
        &handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let other = state(&handle).1["workspace"]["active_id"].clone();
    send(
        &handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let target = state(&handle).1["workspace"]["active_id"].clone();
    let ask = |prompt| {
        send(
            &handle,
            json!({"type": "ai_send", "provider": "openai-codex",
        "model": "fixture-echo", "prompt": prompt}),
        )
    };
    ask("아직 실행 중인 긴 대화").unwrap();
    ask("대기 메시지").unwrap();
    let queue = state(&handle).1["queue"]["items"].clone();
    assert_eq!(queue.as_array().unwrap().len(), 1);
    let stop = |id: &Value| send(&handle, json!({"type": "ai_stop_conversation", "id": id}));
    assert_eq!(rejected(stop(&other)), CONVERSATION_NOT_RUNNING);
    assert_eq!(state(&handle).1["running"], true);

    stop(&target).unwrap();
    let ai = state(&handle).1;
    assert_eq!(ai["workspace"]["active_id"], target);
    assert_eq!(ai["messages"][1]["status"], "cancelled");
    assert_eq!(ai["queue"]["items"], queue);
    assert_eq!(ai["queue"]["paused"], true);
    assert_eq!(rejected(stop(&target)), CONVERSATION_NOT_RUNNING);
}

#[test]
fn shutdown_cancels_a_running_response_and_restart_keeps_the_conversation() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Slow).unwrap();
    connected(&handle);
    send(&handle, json!({"type": "ai_send", "provider": "claude-code", "model": "fixture-echo", "prompt": "x"}))
        .unwrap_err();
    send(
        &handle,
        json!({"type": "ai_select", "provider": "claude-code", "model": "fixture-echo"}),
    )
    .unwrap();
    send(&handle, json!({"type": "ai_send", "provider": "claude-code", "model": "fixture-echo", "prompt": "끝나기 전에 종료"})).unwrap();
    let started = Instant::now();
    handle.shutdown();
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(handle);

    let handle = ShellCore::start_with_rt(&profile.0, RtSetup::for_state_test()).unwrap();
    let (revision, ai) = state(&handle);
    assert_eq!(revision, 1);
    assert_eq!(ai["running"], false);
    assert_eq!(ai["provider"], "claude-code");
    assert_eq!(ai["model"], "fixture-echo");
    assert_eq!(ai["messages"][0]["text"], "끝나기 전에 종료");
    assert_eq!(ai["messages"][1]["status"], "cancelled");
    assert_eq!(
        ai["workspace"]["conversations"][0]["title"],
        "끝나기 전에 종료"
    );
}

#[test]
fn fixture_accounts_cannot_be_connected_or_disconnected() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Echo).unwrap();
    connected(&handle);
    for command in ["ai_connect", "ai_disconnect"] {
        let rejected = send(
            &handle,
            json!({"type": command, "provider": "openai-codex"}),
        );
        assert!(
            matches!(&rejected, Err(CommandError::Rejected { message, .. })
                if message == "시험용 AI 세션에서는 실제 계정과 모델을 사용할 수 없습니다."),
            "{rejected:?}"
        );
    }
    let (_, ai) = state(&handle);
    assert_eq!(ai["login_busy"], false);
    assert_eq!(ai["providers"][0]["connected"], true);
}

#[test]
fn login_events_are_checked_against_the_pending_login() {
    let profile = TestProfile::new();
    let mut core = core(&profile);
    core.state.error.clear();
    let official = "https://auth.openai.com/api/accounts/authorize?state=x";

    // No login was started: nothing is shown or opened.
    core.ai_event(AiEvent::LoginUrl {
        provider: Provider::OpenAiCodex,
        url: official.into(),
    });
    assert_eq!(core.state.login_url, None);
    assert_eq!(core.state.error, "");

    core.pending_login = Some(Provider::OpenAiCodex);
    core.state.login_busy = true;
    core.ai_event(AiEvent::LoginUrl {
        provider: Provider::OpenAiCodex,
        url: "https://auth.openai.com.evil.test/api/accounts/authorize".into(),
    });
    assert_eq!(core.state.login_url, None);
    assert_eq!(
        core.state.error,
        "공식 ChatGPT 로그인 주소 검증에 실패했습니다."
    );
    assert!(core.login_cancelled);
    // A cancelled login ignores a later address, and ends as an error.
    core.ai_event(AiEvent::LoginUrl {
        provider: Provider::OpenAiCodex,
        url: official.into(),
    });
    assert_eq!(core.state.login_url, None);
    core.ai_event(AiEvent::LoginCompleted {
        provider: Provider::OpenAiCodex,
        success: true,
        message: "연결했습니다.".into(),
    });
    assert_eq!(core.state.error, "연결했습니다.");
    assert!(!core.state.login_busy);
    assert_eq!(core.pending_login, None);

    // The verified address goes to the system opener and is shown as text.
    core.pending_login = Some(Provider::OpenAiCodex);
    core.ai_event(AiEvent::LoginUrl {
        provider: Provider::OpenAiCodex,
        url: official.into(),
    });
    assert_eq!(core.state.login_url.as_deref(), Some(official));
    assert_eq!(core.state.error, "시험에서는 열지 않습니다.");
    core.ai_event(AiEvent::LoginCompleted {
        provider: Provider::OpenAiCodex,
        success: true,
        message: "연결했습니다.".into(),
    });
    assert_eq!(core.state.error, "");
    assert_eq!(core.state.login_url, None);

    // Claude's address is only displayed.
    core.pending_login = Some(Provider::ClaudeCode);
    core.ai_event(AiEvent::LoginUrl {
        provider: Provider::ClaudeCode,
        url: "https://claude.ai/oauth/authorize?x=1".into(),
    });
    assert_eq!(
        core.state.login_url.as_deref(),
        Some("https://claude.ai/oauth/authorize?x=1")
    );
    assert_eq!(core.state.error, "");
}

#[test]
fn events_of_another_request_or_conversation_are_ignored() {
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
        false,
    )
    .unwrap();
    core.restore_conversation();
    core.active_request = Some(ActiveRequest {
        provider: Provider::OpenAiCodex,
        request_id: 7,
        conversation_id: id,
        assistant_message_id: assistant,
        background: false,
        routine: false,
    });
    core.state.running = true;
    let delta = |provider, request_id, text: &str| AiEvent::Delta {
        provider,
        request_id,
        text: text.into(),
    };
    core.ai_event(delta(Provider::OpenAiCodex, 6, "이전"));
    core.ai_event(delta(Provider::ClaudeCode, 7, "다른 공급자"));
    core.ai_event(delta(Provider::OpenAiCodex, 7, "답"));
    core.ai_event(AiEvent::Completed {
        provider: Provider::OpenAiCodex,
        request_id: 6,
        cancelled: false,
    });
    assert!(core.state.running);
    assert_eq!(core.state.messages[1].text, "답");
    core.ai_event(AiEvent::Error {
        provider: Provider::OpenAiCodex,
        request_id: Some(7),
        message: "공급자 오류".into(),
    });
    assert!(!core.state.running);
    assert_eq!(core.state.error, "공급자 오류");
    assert_eq!(core.state.messages[1].status, "error");
    assert_eq!(core.workspace.active().unwrap().messages[1].text, "답");
    // Saved: a fresh load sees the stored answer.
    let saved = ai_workspace::load(&profile.0).unwrap();
    assert_eq!(saved.active().unwrap().messages[1].status, "error");
}

// The following tests moved here with the code from the WebView2 host
// (src/desktop/features.rs).

#[test]
fn system_browser_login_requires_the_exact_official_origin_and_path() {
    assert!(valid_openai_login_url(
        "https://auth.openai.com/api/accounts/authorize?state=x"
    ));
    for value in [
        "http://auth.openai.com/api/accounts/authorize",
        "https://auth.openai.com:444/api/accounts/authorize",
        "https://auth.openai.com.evil.test/api/accounts/authorize",
        "https://user@auth.openai.com/api/accounts/authorize",
        "https://auth.openai.com/other",
        "https://auth.openai.com/api/accounts/authorize#fragment",
        "file:///secret",
    ] {
        assert!(!valid_openai_login_url(value), "{value}");
    }
}

#[test]
fn history_excludes_incomplete_pairs_and_bounds_unicode_characters() {
    let mut messages = Vec::new();
    for index in 0..9 {
        messages.push(StoredMessage::new(
            "user",
            format!("질문{index}"),
            "complete",
            None,
        ));
        messages.push(StoredMessage::new(
            "assistant",
            "답".repeat(3_000),
            if index == 8 { "cancelled" } else { "complete" },
            None,
        ));
    }
    let history = complete_history(&messages);
    assert_eq!(history.len(), 12);
    assert_eq!(history[0].text, "질문2");
    assert_eq!(history[10].text, "질문7");
    messages.last_mut().unwrap().text = "가".repeat(48_000);
    messages.last_mut().unwrap().status = "complete".into();
    assert!(complete_history(&messages).is_empty());
}

#[test]
fn byok_save_select_and_disconnect_redact_secrets_and_enforce_endpoints() {
    let profile = TestProfile::new();
    let handle = ShellCore::start(&profile.0).unwrap();

    // Commercial BYOK must reject custom base_url
    let bad_url = send(
        &handle,
        json!({
            "type": "ai_byok_save",
            "provider": "openai-api",
            "api_key": "sk-live-secret-9988",
            "base_url": "https://evil.example/v1",
            "models": []
        }),
    );
    assert!(matches!(bad_url, Err(CommandError::Rejected { .. })));

    // Non-loopback local-openai URL must be rejected
    let bad_local = send(
        &handle,
        json!({
            "type": "ai_byok_save",
            "provider": "local-openai",
            "base_url": "https://192.168.1.50:11434",
            "models": ["llama3.2"]
        }),
    );
    assert!(matches!(bad_local, Err(CommandError::Rejected { .. })));

    // Valid Anthropic BYOK save succeeds, publishes masked hint only, and never leaks secret in state JSON
    let secret = "sk-ant-test-super-secret-7744";
    send(
        &handle,
        json!({
            "type": "ai_byok_save",
            "provider": "anthropic-api",
            "api_key": secret,
            "models": ["claude-opus-4-6"]
        }),
    )
    .unwrap();

    let (_, ai) = wait_until(&handle, |ai| {
        ai["providers"].as_array().is_some_and(|list| {
            list.iter().any(|p| p["provider"] == "anthropic-api" && p["connected"] == true)
        })
    });
    assert!(!ai.to_string().contains(secret), "plaintext secret leaked in state JSON");
    assert!(
        !handle
            .wait_state(0, std::time::Duration::from_secs(1))
            .unwrap()
            .json
            .contains(secret),
        "plaintext secret leaked in state snapshot"
    );
    let ant = ai["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["provider"] == "anthropic-api")
        .unwrap();
    assert_eq!(ant["account"], "API 키 (••••7744)");

    // Select anthropic-api and curated model
    send(
        &handle,
        json!({"type": "ai_select", "provider": "anthropic-api", "model": "claude-opus-4-6"}),
    )
    .unwrap();
    let (_, after_select) = wait_until(&handle, |ai| ai["provider"] == "anthropic-api");
    assert_eq!(after_select["model"], "claude-opus-4-6");

    // Save LocalOpenAi loopback server and switch
    send(
        &handle,
        json!({
            "type": "ai_byok_save",
            "provider": "local-openai",
            "base_url": "http://127.0.0.1:11434",
            "models": ["llama3.2", "qwen2.5"]
        }),
    )
    .unwrap();
    let (_, after_local) = wait_until(&handle, |ai| {
        ai["providers"].as_array().is_some_and(|list| {
            list.iter().any(|p| p["provider"] == "local-openai" && p["connected"] == true)
        })
    });
    let local_p = after_local["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["provider"] == "local-openai")
        .unwrap();
    assert_eq!(local_p["account"], "http://127.0.0.1:11434");

    // Disconnect clears stored DPAPI secret and marks disconnected
    send(
        &handle,
        json!({"type": "ai_disconnect", "provider": "anthropic-api"}),
    )
    .unwrap();
    wait_until(&handle, |ai| {
        ai["providers"].as_array().is_some_and(|list| {
            list.iter().any(|p| p["provider"] == "anthropic-api" && p["connected"] == false)
        })
    });
}
