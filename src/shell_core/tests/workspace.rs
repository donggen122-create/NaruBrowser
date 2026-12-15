use super::*;

#[test]
fn conversations_and_projects_are_edited_and_survive_a_restart() {
    let profile = TestProfile::new();
    let handle = ShellCore::start(&profile.0).unwrap();
    send(
        &handle,
        json!({"type": "ai_create_project", "name": "나루", "instructions": "짧게 답한다"}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    let project = ai["workspace"]["projects"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(ai["workspace"]["projects"][0]["name"], "나루");

    send(
        &handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    send(
        &handle,
        json!({"type": "ai_new_conversation", "project_id": project}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    let conversations = ai["workspace"]["conversations"].as_array().unwrap();
    assert_eq!(conversations.len(), 2);
    let second = ai["workspace"]["active_id"].as_str().unwrap().to_owned();
    assert_eq!(ai["workspace"]["project_id"], project.as_str());
    let first = conversations
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .find(|id| *id != second)
        .unwrap()
        .to_owned();

    send(
        &handle,
        json!({"type": "ai_rename_conversation", "id": first, "title": "첫 대화"}),
    )
    .unwrap();
    send(
        &handle,
        json!({"type": "ai_assign_project", "id": first, "project_id": project}),
    )
    .unwrap();
    send(
        &handle,
        json!({"type": "ai_assign_project", "id": second, "project_id": null}),
    )
    .unwrap();
    send(
        &handle,
        json!({"type": "ai_archive_conversation", "id": second, "archived": true}),
    )
    .unwrap();
    send(
        &handle,
        json!({"type": "ai_select_conversation", "id": first}),
    )
    .unwrap();
    send(
        &handle,
        json!({"type": "ai_update_project", "id": project, "name": "나루 2", "instructions": ""}),
    )
    .unwrap();
    for (command, expected) in [
        (
            json!({"type": "ai_assign_project", "id": first, "project_id": "none"}),
            "프로젝트를 찾을 수 없습니다.",
        ),
        (
            json!({"type": "ai_assign_project", "id": "none", "project_id": null}),
            "대화를 찾을 수 없습니다.",
        ),
    ] {
        assert!(matches!(
            send(&handle, command),
            Err(CommandError::Rejected { message, .. }) if message == expected
        ));
    }
    send(
        &handle,
        json!({"type": "ai_search_conversations", "query": "첫"}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        1
    );
    assert_eq!(ai["workspace"]["conversations"][0]["title"], "첫 대화");
    assert_eq!(
        ai["workspace"]["conversations"][0]["project_id"],
        project.as_str()
    );
    handle.shutdown();
    drop(handle);

    let handle = ShellCore::start(&profile.0).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["workspace"]["query"], "");
    assert_eq!(ai["workspace"]["active_id"], first.as_str());
    assert_eq!(ai["workspace"]["project_id"], project.as_str());
    assert_eq!(ai["workspace"]["projects"][0]["name"], "나루 2");
    let conversations = ai["workspace"]["conversations"].as_array().unwrap();
    assert_eq!(conversations.len(), 2);
    let archived = conversations
        .iter()
        .find(|item| item["id"] == second.as_str())
        .unwrap();
    assert_eq!(archived["archived"], true);
    assert_eq!(archived["project_id"], Value::Null);

    send(
        &handle,
        json!({"type": "ai_delete_conversation", "id": second}),
    )
    .unwrap();
    send(&handle, json!({"type": "ai_delete_project", "id": project})).unwrap();
    send(&handle, json!({"type": "ai_clear_conversation"})).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["workspace"]["projects"], json!([]));
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        1
    );
    assert_eq!(ai["workspace"]["project_id"], Value::Null);
}

#[test]
fn project_update_with_expected_values_refuses_a_stale_save() {
    let profile = TestProfile::new();
    let handle = ShellCore::start(&profile.0).unwrap();
    send(
        &handle,
        json!({"type": "ai_create_project", "name": "나루", "instructions": "짧게 답한다"}),
    )
    .unwrap();
    let project = state(&handle).1["workspace"]["projects"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let update = |name: &str, text: &str, old_name: &str, old_text: &str| {
        send(
            &handle,
            json!({"type": "ai_update_project", "id": project, "name": name, "instructions": text,
                   "expected_name": old_name, "expected_instructions": old_text}),
        )
    };
    // Window A saves first.
    update("나루", "표로 답한다 😀", "나루", "짧게 답한다").unwrap();
    // Window B still holds the old values: refused, A's save stays.
    assert!(matches!(
        update("나루 B", "B의 지침", "나루", "짧게 답한다"),
        Err(CommandError::Rejected { message, .. }) if message == ai_workspace::PROJECT_CONFLICT
    ));
    let (_, ai) = state(&handle);
    assert_eq!(ai["workspace"]["projects"][0]["name"], "나루");
    assert_eq!(
        ai["workspace"]["projects"][0]["instructions"],
        "표로 답한다 😀"
    );
    // Repeating an unchanged save, or saving what is already stored, is fine.
    update("나루", "표로 답한다 😀", "나루", "표로 답한다 😀").unwrap();
    update("나루", "표로 답한다 😀", "나루", "짧게 답한다").unwrap();
    // A reload gives current values and the next save goes through.
    update("나루 B", "B의 지침", "나루", "표로 답한다 😀").unwrap();
    // The old command without expectations still works.
    send(
        &handle,
        json!({"type": "ai_update_project", "id": project, "name": "나루", "instructions": ""}),
    )
    .unwrap();
    assert_eq!(
        state(&handle).1["workspace"]["projects"][0]["instructions"],
        ""
    );
}

#[test]
fn ordinary_only_archive_preserves_selection_and_updates_the_target_side_chats() {
    let profile = TestProfile::new();
    let mut core = core(&profile);
    let mut create = || {
        core.workspace
            .create_conversation(None, "openai-codex", "fixture-echo")
            .unwrap()
    };
    let target = create();
    let side = create();
    let selected = create();
    core.workspace
        .conversations
        .iter_mut()
        .find(|item| item.id == side)
        .unwrap()
        .side_chat_parent_id = Some(target.clone());
    let archive = |id: &str, archived| {
        serde_json::from_value(json!({
            "type": "ai_archive_conversation", "id": id, "archived": archived, "ordinary_only": true,
        }))
        .unwrap()
    };

    // Validate the kind even when the request asks for the state it already has.
    assert!(core
        .command_inner(archive(&side, false))
        .unwrap_err()
        .contains("일반 대화"));
    assert!(core.command_inner(archive("missing", false)).is_err());
    for archived in [true, false] {
        core.command_inner(archive(&target, archived)).unwrap();
        let saved = ai_workspace::load(&profile.0).unwrap();
        assert_eq!(saved.active_id.as_deref(), Some(selected.as_str()));
        assert_eq!(core.workspace.active_id.as_deref(), Some(selected.as_str()));
        assert_eq!(saved.conversation(&target).unwrap().archived, archived);
        assert_eq!(saved.conversation(&side).unwrap().archived, archived);
        assert!(!saved.conversation(&selected).unwrap().archived);
    }
}

#[test]
fn ordinary_only_archive_repeats_without_editing_a_busy_workspace() {
    let profile = TestProfile::new();
    let mut core = core(&profile);
    let id = core
        .workspace
        .create_conversation(None, "openai-codex", "fixture-echo")
        .unwrap();
    let queued = core
        .queue
        .push(send_queue::NewItem {
            conversation_id: id.clone(),
            prompt: "대기 메시지".into(),
            provider: "openai-codex".into(),
            model: "fixture-echo".into(),
            mode: send_queue::Mode::Off,
            attachments: Vec::new(),
            queued_at_ms: 1,
        })
        .unwrap();
    core.state.running = true;
    core.state.error = "현재 실행의 상태".into();
    let archive = |archived, ordinary_only| Command::AiArchiveConversation {
        id: id.clone(),
        archived,
        ordinary_only,
    };
    assert!(core.command_inner(archive(false, false)).is_err());
    assert!(core.command_inner(archive(true, true)).is_err());
    core.command_inner(archive(false, true)).unwrap();
    assert_eq!(core.workspace.active_id.as_deref(), Some(id.as_str()));
    assert_eq!(core.state.error, "현재 실행의 상태");
    assert!(core.state.running);
    assert!(core.queue.get(&queued).is_some());
    assert!(!core.queue.paused());
}

#[test]
fn project_archive_and_restore_preserve_existing_conversations() {
    let profile = TestProfile::new();
    let ai_dir = profile.0.join(DATA_DIR_NAME).join("ai");
    let handle = ShellCore::start(&profile.0).unwrap();
    send(
        &handle,
        json!({"type": "ai_create_project", "name": "나루", "instructions": "짧게 답한다"}),
    )
    .unwrap();
    let project = state(&handle).1["workspace"]["projects"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    send(
        &handle,
        json!({"type": "ai_new_conversation", "project_id": project}),
    )
    .unwrap();
    let conversation = state(&handle).1["workspace"]["active_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, ai) = state(&handle);
    assert_eq!(ai["workspace"]["projects"][0]["archived"], false);
    assert!(ai["workspace"]["projects"][0].get("archived_at").is_none());
    assert!(!ai_dir.join(ai_workspace::PROJECT_ARCHIVE_FILE).exists());
    let workspace_bytes = std::fs::read(ai_dir.join("workspace.json")).unwrap();

    // Twice: the second one changes nothing.
    for _ in 0..2 {
        send(
            &handle,
            json!({"type": "ai_archive_project", "id": project, "archived": true}),
        )
        .unwrap();
    }
    let (_, ai) = state(&handle);
    let shown = &ai["workspace"]["projects"][0];
    assert_eq!(shown["archived"], true);
    assert_eq!(shown["name"], "나루");
    assert_eq!(shown["instructions"], "짧게 답한다");
    let at = shown["archived_at"].as_u64().unwrap();
    assert_eq!(ai["workspace"]["active_id"], conversation.as_str());
    assert_eq!(ai["workspace"]["project_id"], project.as_str());
    assert_eq!(
        ai["workspace"]["conversations"][0]["project_id"],
        project.as_str()
    );
    // The workspace file is as it was, so an older build reads it.
    assert_eq!(
        std::fs::read(ai_dir.join("workspace.json")).unwrap(),
        workspace_bytes
    );
    let stored: Value = serde_json::from_slice(
        &std::fs::read(ai_dir.join(ai_workspace::PROJECT_ARCHIVE_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(
        stored,
        json!({"version": 1, "archived": {project.as_str(): at}})
    );

    assert!(matches!(
        send(&handle, json!({"type":"ai_new_conversation","project_id":project})),
        Err(CommandError::Rejected { message, .. }) if message.contains("보관한 프로젝트")
    ));
    assert_eq!(
        state(&handle).1["workspace"]["active_id"],
        conversation.as_str()
    );

    // An unknown project is refused; nothing changes.
    assert!(matches!(
        send(&handle, json!({"type": "ai_archive_project", "id": "none", "archived": true})),
        Err(CommandError::Rejected { message, .. }) if message == "프로젝트를 찾을 수 없습니다."
    ));
    // The conversation of a put-away project is still edited and opened.
    send(
        &handle,
        json!({"type": "ai_rename_conversation", "id": conversation, "title": "지난 일"}),
    )
    .unwrap();
    send(&handle, json!({"type": "ai_update_project", "id": project, "name": "나루 2", "instructions": "표로 답한다"})).unwrap();
    handle.shutdown();
    drop(handle);

    // After a restart: still put away, with the same time.
    let handle = ShellCore::start(&profile.0).unwrap();
    send(
        &handle,
        json!({"type": "ai_select_conversation", "id": conversation}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    let shown = &ai["workspace"]["projects"][0];
    assert_eq!(shown["archived"], true);
    assert_eq!(shown["archived_at"], at);
    assert_eq!(shown["name"], "나루 2");
    assert_eq!(ai["workspace"]["project_id"], project.as_str());
    assert_eq!(ai["workspace"]["conversations"][0]["title"], "지난 일");

    // Taken out twice: the second one changes nothing.
    for _ in 0..2 {
        send(
            &handle,
            json!({"type": "ai_archive_project", "id": project, "archived": false}),
        )
        .unwrap();
    }
    let (_, ai) = state(&handle);
    assert_eq!(ai["workspace"]["projects"][0]["archived"], false);
    assert!(ai["workspace"]["projects"][0].get("archived_at").is_none());
    let stored: Value = serde_json::from_slice(
        &std::fs::read(ai_dir.join(ai_workspace::PROJECT_ARCHIVE_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(stored, json!({"version": 1, "archived": {}}));

    // Deleting a put-away project drops its mark; the conversation stays.
    send(
        &handle,
        json!({"type": "ai_archive_project", "id": project, "archived": true}),
    )
    .unwrap();
    send(&handle, json!({"type": "ai_delete_project", "id": project})).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["workspace"]["projects"], json!([]));
    assert_eq!(
        ai["workspace"]["conversations"][0]["project_id"],
        Value::Null
    );
    let stored: Value = serde_json::from_slice(
        &std::fs::read(ai_dir.join(ai_workspace::PROJECT_ARCHIVE_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(stored, json!({"version": 1, "archived": {}}));
}

#[test]
fn project_appearance_sets_resets_and_survives_archive_and_restart() {
    let profile = TestProfile::new();
    let ai_dir = profile.0.join(DATA_DIR_NAME).join("ai");
    let handle = ShellCore::start(&profile.0).unwrap();
    send(
        &handle,
        json!({"type": "ai_create_project", "name": "나루", "instructions": "짧게 답한다"}),
    )
    .unwrap();
    let project = state(&handle).1["workspace"]["projects"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let shown = |handle: &ShellHandle| state(handle).1["workspace"]["projects"][0].clone();
    assert!(shown(&handle).get("icon").is_none());
    assert!(shown(&handle).get("color").is_none());
    let workspace_bytes = std::fs::read(ai_dir.join("workspace.json")).unwrap();

    // Off the allowlist, or an unknown project: refused, nothing written.
    for body in [
        json!({"type": "ai_set_project_appearance", "id": project, "icon": "<b>"}),
        json!({"type": "ai_set_project_appearance", "id": project, "color": "#fff"}),
        json!({"type": "ai_set_project_appearance", "id": "none", "icon": "folder"}),
    ] {
        assert!(matches!(
            send(&handle, body),
            Err(CommandError::Rejected { .. })
        ));
    }
    assert!(!ai_dir.join(ai_workspace::PROJECT_APPEARANCE_FILE).exists());

    for (key, value) in [("icon", "folder"), ("color", "teal")] {
        send(
            &handle,
            json!({"type": "ai_set_project_appearance", "id": project, (key): value}),
        )
        .unwrap();
    }
    assert_eq!(shown(&handle)["icon"], "folder");
    assert_eq!(shown(&handle)["color"], "teal");
    // Archive and restore keep it; so does a restart.
    send(
        &handle,
        json!({"type": "ai_archive_project", "id": project, "archived": true}),
    )
    .unwrap();
    assert_eq!(shown(&handle)["color"], "teal");
    // An older build that rewrites the archive file leaves the look alone.
    std::fs::write(
        ai_dir.join(ai_workspace::PROJECT_ARCHIVE_FILE),
        r#"{"version":1,"archived":{}}"#,
    )
    .unwrap();
    assert_eq!(
        std::fs::read(ai_dir.join("workspace.json")).unwrap(),
        workspace_bytes
    );
    handle.shutdown();
    drop(handle);

    let handle = ShellCore::start(&profile.0).unwrap();
    assert_eq!(shown(&handle)["icon"], "folder");
    assert_eq!(shown(&handle)["color"], "teal");
    assert_eq!(shown(&handle)["archived"], false);

    // Reset: both gone from the view and the file.
    send(
        &handle,
        json!({"type": "ai_set_project_appearance", "id": project}),
    )
    .unwrap();
    assert!(shown(&handle).get("icon").is_none());
    assert!(shown(&handle).get("color").is_none());
    let stored: Value = serde_json::from_slice(
        &std::fs::read(ai_dir.join(ai_workspace::PROJECT_APPEARANCE_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(stored, json!({"version": 1, "projects": {}}));

    // An unreadable file is kept and a change is refused.
    std::fs::write(
        ai_dir.join(ai_workspace::PROJECT_APPEARANCE_FILE),
        "{ broken",
    )
    .unwrap();
    handle.shutdown();
    drop(handle);
    let handle = ShellCore::start(&profile.0).unwrap();
    assert!(shown(&handle).get("icon").is_none());
    assert!(matches!(
        send(
            &handle,
            json!({"type": "ai_set_project_appearance", "id": project, "icon": "globe"})
        ),
        Err(CommandError::Rejected { .. })
    ));
    assert_eq!(
        std::fs::read_to_string(ai_dir.join(ai_workspace::PROJECT_APPEARANCE_FILE)).unwrap(),
        "{ broken"
    );
}

#[test]
fn first_question_suggests_a_bounded_title_and_keeps_existing_names() {
    let mut workspace = Workspace::default();
    let id = workspace
        .create_conversation(None, "openai-codex", "")
        .unwrap();
    let prompt = format!("한글\n\n{}", "가".repeat(80));
    let message_id = prepare_response(
        &mut workspace,
        &id,
        Provider::OpenAiCodex,
        "test-model",
        StoredMessage::new("user", prompt.clone(), "complete", None),
        false,
    )
    .unwrap();
    let conversation = workspace.active().unwrap();
    assert_eq!(conversation.title, format!("한글 {}", "가".repeat(57)));
    assert_eq!(conversation.model, "test-model");
    assert_eq!(conversation.messages[0].text, prompt);
    assert_eq!(conversation.messages[1].id, message_id);
    assert_eq!(conversation.messages[1].status, "streaming");

    let named = workspace
        .create_conversation(None, "claude-code", "sonnet")
        .unwrap();
    workspace
        .rename_conversation(&named, "직접 정한 제목")
        .unwrap();
    prepare_response(
        &mut workspace,
        &named,
        Provider::ClaudeCode,
        "sonnet",
        StoredMessage::new("user", "첫 메시지".into(), "complete", None),
        false,
    )
    .unwrap();
    assert_eq!(workspace.active().unwrap().title, "직접 정한 제목");
}

#[test]
fn conversation_search_matches_titles_and_messages_in_recent_order() {
    let mut workspace = Workspace::default();
    let title = workspace
        .create_conversation(None, "openai-codex", "test")
        .unwrap();
    workspace.rename_conversation(&title, "Rust 제목").unwrap();
    let body = workspace
        .create_conversation(None, "claude-code", "sonnet")
        .unwrap();
    workspace
        .rename_conversation(&body, "본문으로만 검색")
        .unwrap();
    prepare_response(
        &mut workspace,
        &body,
        Provider::ClaudeCode,
        "sonnet",
        StoredMessage::new("user", "RUST 본문".into(), "complete", None),
        false,
    )
    .unwrap();
    workspace.set_archived(&body, true).unwrap();
    workspace.conversations[0].updated_at = 1;
    workspace.conversations[1].updated_at = 2;

    let matches = conversation_summaries(&workspace, " rust ", &HashSet::new(), &HashSet::new());
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0].id, body);
    assert!(matches[0].archived);
    assert_eq!(matches[1].id, title);
    assert!(
        conversation_summaries(&workspace, "누락", &HashSet::new(), &HashSet::new()).is_empty()
    );
}

#[test]
fn provider_switch_preserves_exact_authors_and_complete_history() {
    let mut workspace = Workspace::default();
    let id = workspace
        .create_conversation(None, "openai-codex", "first-model")
        .unwrap();
    let first = prepare_response(
        &mut workspace,
        &id,
        Provider::OpenAiCodex,
        "first-model",
        StoredMessage::new("user", "첫 질문".into(), "complete", None),
        false,
    )
    .unwrap();
    let conversation = workspace.active_mut().unwrap();
    let response = streaming_response(&mut conversation.messages, &first).unwrap();
    response.text = "첫 답변".into();
    response.status = "complete".into();
    conversation.provider = provider_key(Provider::ClaudeCode).into();
    conversation.model = "sonnet".into();
    let second = prepare_response(
        &mut workspace,
        &id,
        Provider::ClaudeCode,
        "sonnet",
        StoredMessage::new("user", "다음 질문".into(), "complete", None),
        false,
    )
    .unwrap();

    let messages = &workspace.active().unwrap().messages;
    assert_eq!(messages[0].author, None);
    assert_eq!(messages[2].author, None);
    assert_eq!(
        messages[1].author,
        Some(MessageAuthor {
            provider: "openai-codex".into(),
            model: "first-model".into(),
        })
    );
    assert_eq!(
        messages[3].author,
        Some(MessageAuthor {
            provider: "claude-code".into(),
            model: "sonnet".into(),
        })
    );
    assert!(messages
        .iter()
        .all(|message| message.run_id.is_none() && message.turn_id.is_none()));
    assert_eq!(
        complete_history(messages)
            .iter()
            .map(|message| (message.role.as_str(), message.text.as_str()))
            .collect::<Vec<_>>(),
        [("user", "첫 질문"), ("assistant", "첫 답변")]
    );

    let mut reordered = messages.clone();
    reordered.swap(1, 3);
    assert!(streaming_response(&mut reordered, &first).is_none());
    streaming_response(&mut reordered, &second).unwrap().text = "다음 답변".into();
    assert_eq!(reordered[1].text, "다음 답변");
    assert_eq!(reordered[3].text, "첫 답변");
}
