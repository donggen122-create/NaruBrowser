use super::*;

#[test]
fn instructions_keep_the_project_and_add_the_memory_block() {
    let some = |text: &str| Some(text.to_owned());
    assert_eq!(merge_instructions(None, None, None), None);
    assert_eq!(merge_instructions(some("지침"), None, None), some("지침"));
    assert_eq!(merge_instructions(None, some("기억"), None), some("기억"));
    assert_eq!(
        merge_instructions(some("지침"), some("기억"), None),
        some("지침\n\n기억")
    );
    assert_eq!(
        merge_instructions(some("  "), some("기억"), None),
        some("기억")
    );
    // The skill's block comes last, after the project and the memory.
    assert_eq!(merge_instructions(None, None, some("스킬")), some("스킬"));
    assert_eq!(
        merge_instructions(some("지침"), None, some("스킬")),
        some("지침\n\n스킬")
    );
    assert_eq!(
        merge_instructions(None, some("기억"), some("스킬")),
        some("기억\n\n스킬")
    );
    assert_eq!(
        merge_instructions(some("지침"), some("기억"), some("스킬")),
        some("지침\n\n기억\n\n스킬")
    );
    assert_eq!(
        merge_instructions(some(" "), None, some("스킬")),
        some("스킬")
    );
}

#[test]
fn the_memory_choice_of_a_legacy_conversation_reaches_only_its_later_turns() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Echo).unwrap();
    connected(&handle);
    add_memory(&handle, "기억표지");
    send(
        &handle,
        json!({"type": "ai_create_project", "name": "나루", "instructions": "프로젝트표지"}),
    )
    .unwrap();
    let project = state(&handle).1["workspace"]["projects"][0]["id"].clone();
    let both = format!(
        "[instructions]\n프로젝트표지\n\n{}\n[/instructions]\n",
        memory_block(&["기억표지"])
    );
    let project_only = "[instructions]\n프로젝트표지\n[/instructions]\n";
    let new_chat = |handle: &ShellHandle| {
        send(
            handle,
            json!({"type": "ai_new_conversation", "project_id": project}),
        )
        .unwrap();
        state(handle).1["workspace"]["active_id"].clone()
    };
    let choose = |handle: &ShellHandle, id: &Value, previous: bool, off: bool| {
        send(
            handle,
            json!({"type": "ai_conversation_memory_off", "id": id,
                "previous": previous, "off": off}),
        )
    };
    let first = new_chat(&handle);
    let second = new_chat(&handle);
    assert_eq!(
        last_answer(&echo(&handle, "둘째 대화 1")),
        format!("{both}둘째 대화 1")
    );
    // Another chat than the open one, and a stale screen, are refused.
    assert!(matches!(
        choose(&handle, &first, false, true),
        Err(CommandError::Rejected { .. })
    ));
    assert!(matches!(
        choose(&handle, &second, true, true),
        Err(CommandError::Rejected { .. })
    ));
    choose(&handle, &second, false, true).unwrap();
    let ai = echo(&handle, "둘째 대화 2");
    assert_eq!(last_answer(&ai), format!("{project_only}둘째 대화 2"));
    // What was answered before is not rewritten; the other chat is not touched.
    assert_eq!(ai["messages"][1]["text"], format!("{both}둘째 대화 1"));
    let flags = |ai: &Value| {
        ai["workspace"]["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| (item["id"].clone(), item["memory_off"] == true))
            .collect::<Vec<_>>()
    };
    assert!(flags(&ai).contains(&(second.clone(), true)));
    assert!(flags(&ai).contains(&(first.clone(), false)));
    select_conversation(&handle, &first);
    assert_eq!(
        last_answer(&echo(&handle, "첫 대화")),
        format!("{both}첫 대화")
    );
    // Back on: it only follows the profile; with the profile off nothing is sent.
    select_conversation(&handle, &second);
    choose(&handle, &second, true, false).unwrap();
    assert_eq!(
        last_answer(&echo(&handle, "다시 켬")),
        format!("{both}다시 켬")
    );
    send(
        &handle,
        json!({"type": "ai_memory_enable", "enabled": false}),
    )
    .unwrap();
    assert_eq!(
        last_answer(&echo(&handle, "전체 끔")),
        format!("{project_only}전체 끔")
    );
    handle.shutdown();
}

#[test]
fn memory_commands_validate_store_and_publish_the_items() {
    let profile = TestProfile::new();
    let handle = ShellCore::start(&profile.0).unwrap();
    let (_, ai) = state(&handle);
    let empty = json!({"enabled": true, "items": [], "trash": [], "used_chars": 0,
        "limit_chars": 4000, "omitted": 0, "import": null, "error": null});
    assert_eq!(ai["memory"], empty);

    for malformed in [
        json!({"type": "ai_memory_add"}),
        json!({"type": "ai_memory_add", "text": 1}),
        json!({"type": "ai_memory_add", "text": "가", "extra": 1}),
        json!({"type": "ai_memory_add", "text": "가", "source": {"kind": "user"}}),
        json!({"type": "ai_memory_add", "text": "가", "source": {"kind": "import"}}),
        json!({"type": "ai_memory_add", "text": "가",
            "source": {"kind": "message", "conversation_id": "c"}}),
        json!({"type": "ai_memory_add", "text": "가",
            "source": {"kind": "message", "conversation_id": "c", "message_id": "m", "title": "t"}}),
        json!({"type": "ai_memory_add", "text": "가",
            "source": {"kind": "row", "conversation_id": "c", "row_id": 1, "role": "user"}}),
        json!({"type": "ai_memory_add", "text": "가",
            "source": {"kind": "row", "conversation_id": "c", "row_id": 1, "row_at": 1,
                "role": "user", "shown_start": "x", "message_id": "m"}}),
        json!({"type": "ai_memory_add", "text": "가",
            "source": {"kind": "row", "conversation_id": "c", "row_id": -1, "row_at": 1,
                "role": "user", "shown_start": "x"}}),
        json!({"type": "ai_memory_update", "text": "가"}),
        json!({"type": "ai_memory_update", "id": "m_1", "enabled": "yes"}),
        json!({"type": "ai_memory_delete"}),
        json!({"type": "ai_memory_restore", "id": 1}),
        json!({"type": "ai_memory_purge", "id": "m_1"}),
        json!({"type": "ai_memory_import", "text": "- 가"}),
        json!({"type": "ai_memory_enable"}),
    ] {
        assert_eq!(
            send(&handle, malformed.clone()),
            Err(CommandError::BadCommand),
            "{malformed}"
        );
    }
    assert_eq!(state(&handle).1["memory"], empty);

    let ai = add_memory(&handle, "  커피는 디카페인만 마신다 ");
    let coffee = memory_id(&ai, "커피는 디카페인만 마신다");
    assert!(coffee.starts_with("m_"));
    assert_eq!(
        ai["memory"]["items"][0]["source"],
        json!({"kind": "user", "conversation_id": null, "message_id": null, "title": null})
    );
    assert_eq!(ai["memory"]["items"][0]["enabled"], true);
    assert!(ai["memory"]["items"][0]["updated_at_ms"].as_u64().unwrap() > 0);
    // "- 커피는 디카페인만 마신다" and its line break.
    assert_eq!(ai["memory"]["used_chars"], 16);
    let ai = add_memory(&handle, "회사는 판교에 있다");
    let office = memory_id(&ai, "회사는 판교에 있다");

    for (command, expected) in [
        (
            json!({"type": "ai_memory_add", "text": "커피는 디카페인만 마신다"}),
            "이미 있는 기억입니다.",
        ),
        (
            json!({"type": "ai_memory_add", "text": "  "}),
            "기억할 글을 입력하세요.",
        ),
        (
            json!({"type": "ai_memory_add", "text": "가".repeat(501)}),
            "기억은 500자까지 저장할 수 있습니다.",
        ),
        (
            json!({"type": "ai_memory_add", "text": "와이파이 비밀번호: hunter2"}),
            "비밀값(비밀번호·키 값)으로 보이는 글은 기억에 저장하지 않습니다.",
        ),
        (
            json!({"type": "ai_memory_update", "id": coffee, "text": "키는 sk-abc123def456ghi789"}),
            "비밀값(API 키·토큰)으로 보이는 글은 기억에 저장하지 않습니다.",
        ),
        (
            json!({"type": "ai_memory_update", "id": coffee}),
            "바꿀 내용이 없습니다.",
        ),
        (
            json!({"type": "ai_memory_update", "id": "m_none", "enabled": false}),
            "기억을 찾을 수 없습니다. 목록을 새로 고쳐 주세요.",
        ),
        (
            json!({"type": "ai_memory_restore", "id": coffee}),
            "기억을 찾을 수 없습니다. 목록을 새로 고쳐 주세요.",
        ),
        (
            json!({"type": "ai_memory_add", "text": "출처가 없는 기억",
                "source": {"kind": "message", "conversation_id": "c", "message_id": "m"}}),
            MEMORY_MESSAGE_GONE,
        ),
        (
            // A stored row of a conversation that does not exist is no source.
            json!({"type": "ai_memory_add", "text": "출처가 없는 행 기억",
                "source": {"kind": "row", "conversation_id": "c", "row_id": 0,
                    "row_at": 1, "role": "assistant", "shown_start": "답"}}),
            MEMORY_MESSAGE_GONE,
        ),
    ] {
        assert_eq!(
            rejected(send(&handle, command.clone())),
            expected,
            "{command}"
        );
        assert_eq!(state(&handle).1["error"], expected);
    }
    let (_, ai) = state(&handle);
    assert_eq!(
        memory_texts(&ai),
        ["회사는 판교에 있다", "커피는 디카페인만 마신다"]
    );

    // Editing moves an item to the front; switching does not, and a
    // successful command clears the error.
    send(
        &handle,
        json!({"type": "ai_memory_update", "id": coffee, "text": "커피는 안 마신다"}),
    )
    .unwrap();
    send(
        &handle,
        json!({"type": "ai_memory_update", "id": office, "enabled": false}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["error"], "");
    assert_eq!(
        memory_texts(&ai),
        ["커피는 안 마신다", "회사는 판교에 있다"]
    );
    assert_eq!(ai["memory"]["items"][1]["enabled"], false);
    assert_eq!(ai["memory"]["used_chars"], 12);

    // Deleted items wait in the trash.
    send(&handle, json!({"type": "ai_memory_delete", "id": office})).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(memory_texts(&ai), ["커피는 안 마신다"]);
    assert_eq!(ai["memory"]["trash"][0]["id"], office.as_str());
    assert_eq!(ai["memory"]["trash"][0]["text"], "회사는 판교에 있다");
    assert!(ai["memory"]["trash"][0]["deleted_at_ms"].as_u64().unwrap() > 0);
    send(&handle, json!({"type": "ai_memory_restore", "id": office})).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["memory"]["trash"], json!([]));
    assert_eq!(ai["memory"]["items"][1]["enabled"], false);
    send(&handle, json!({"type": "ai_memory_delete", "id": office})).unwrap();
    send(&handle, json!({"type": "ai_memory_purge"})).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["memory"]["trash"], json!([]));
    assert_eq!(memory_texts(&ai), ["커피는 안 마신다"]);

    // An import reports what it left out as the command's error and in
    // the state; what it took stays.
    let markdown =
        "# 목록\n- 아침형 인간이다\n- 커피는 안 마신다\n* api_key=abcd\n- 강아지 이름은 보리";
    let problem = "기억 2개를 가져왔습니다. 1줄은 건너뛰었습니다(이미 있음, 빈 줄, 500자 초과 또는 200개 한도). 비밀값으로 보여 거절한 줄: 4.";
    assert_eq!(
        rejected(send(
            &handle,
            json!({"type": "ai_memory_import", "markdown": markdown})
        )),
        problem
    );
    let (_, ai) = state(&handle);
    assert_eq!(ai["error"], problem);
    assert_eq!(
        ai["memory"]["import"],
        json!({"imported": 2, "skipped": 1, "refused_lines": [4]})
    );
    assert_eq!(
        memory_texts(&ai),
        ["강아지 이름은 보리", "아침형 인간이다", "커피는 안 마신다"]
    );
    assert_eq!(ai["memory"]["items"][0]["source"]["kind"], "import");
    send(
        &handle,
        json!({"type": "ai_memory_import", "markdown": "- 고양이는 없다"}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["error"], "");
    assert_eq!(
        ai["memory"]["import"],
        json!({"imported": 1, "skipped": 0, "refused_lines": []})
    );

    send(
        &handle,
        json!({"type": "ai_memory_enable", "enabled": false}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["memory"]["enabled"], false);
    assert_eq!(ai["memory"]["import"], Value::Null);
    let before = ai["memory"].clone();
    handle.shutdown();

    // Stored below <profile>\naru\ai and read again at the next start.
    let file = profile.0.join(DATA_DIR_NAME).join("ai").join("memory.json");
    let stored: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(stored["version"], 1);
    assert_eq!(stored["enabled"], false);
    assert_eq!(stored["items"].as_array().unwrap().len(), 4);
    let handle = ShellCore::start(&profile.0).unwrap();
    assert_eq!(state(&handle).1["memory"], before);
    handle.shutdown();

    // A file that cannot be understood is kept aside; the store is empty.
    std::fs::write(&file, "{").unwrap();
    let handle = ShellCore::start(&profile.0).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["memory"]["items"], json!([]));
    assert_eq!(ai["memory"]["enabled"], true);
    assert!(ai["memory"]["error"]
        .as_str()
        .unwrap()
        .contains("손상되어 빈 목록으로 시작합니다"));
    assert!(std::fs::read_dir(file.parent().unwrap())
        .unwrap()
        .any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("memory.json.corrupt-")));
    let ai = add_memory(&handle, "새 기억");
    assert_eq!(ai["memory"]["error"], Value::Null);
    handle.shutdown();
}

#[test]
fn sending_hands_the_enabled_memory_to_the_provider_as_instructions() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Echo).unwrap();
    connected(&handle);

    // Without memory the echo is the prompt alone.
    let ai = echo(&handle, "첫 질문");
    assert_eq!(last_answer(&ai), "첫 질문");

    add_memory(&handle, "커피는 디카페인만 마신다");
    add_memory(&handle, "꺼 둘 기억");
    let ai = add_memory(&handle, "회사는 판교에 있다\n재택은 금요일");
    let off = memory_id(&ai, "꺼 둘 기억");
    send(
        &handle,
        json!({"type": "ai_memory_update", "id": off, "enabled": false}),
    )
    .unwrap();
    let ai = echo(&handle, "둘째 질문");
    let block = memory_block(&[
        "회사는 판교에 있다\n  재택은 금요일",
        "커피는 디카페인만 마신다",
    ]);
    assert_eq!(
        last_answer(&ai),
        format!("[instructions]\n{block}\n[/instructions]\n둘째 질문")
    );
    // The stored user message is the prompt alone.
    let messages = ai["messages"].as_array().unwrap();
    assert_eq!(messages[messages.len() - 2]["text"], "둘째 질문");

    // Switched off as a whole: nothing is handed over.
    send(
        &handle,
        json!({"type": "ai_memory_enable", "enabled": false}),
    )
    .unwrap();
    let ai = echo(&handle, "셋째 질문");
    assert_eq!(last_answer(&ai), "셋째 질문");
    send(
        &handle,
        json!({"type": "ai_memory_enable", "enabled": true}),
    )
    .unwrap();

    // In a project the block follows the project's instructions.
    send(
        &handle,
        json!({"type": "ai_create_project", "name": "나루", "instructions": "짧게 답한다"}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    let project = ai["workspace"]["projects"][0]["id"].clone();
    send(
        &handle,
        json!({"type": "ai_new_conversation", "project_id": project}),
    )
    .unwrap();
    let ai = echo(&handle, "넷째 질문");
    assert_eq!(
        last_answer(&ai),
        format!("[instructions]\n짧게 답한다\n\n{block}\n[/instructions]\n넷째 질문")
    );
    // No enabled item: the project's instructions alone.
    for text in [
        "회사는 판교에 있다\n재택은 금요일",
        "커피는 디카페인만 마신다",
    ] {
        let id = memory_id(&ai, text);
        send(&handle, json!({"type": "ai_memory_delete", "id": id})).unwrap();
    }
    let ai = echo(&handle, "다섯째 질문");
    assert_eq!(
        last_answer(&ai),
        "[instructions]\n짧게 답한다\n[/instructions]\n다섯째 질문"
    );
    handle.shutdown();
}

#[test]
fn the_block_stops_at_its_limit_and_the_state_counts_what_is_left_out() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Echo).unwrap();
    connected(&handle);
    // Ten items of 497 characters: 500 with "- " and the line break.
    for n in 0..10 {
        add_memory(&handle, &format!("{n}{}", "가".repeat(496)));
    }
    let (_, ai) = state(&handle);
    assert_eq!(ai["memory"]["used_chars"], 4000);
    assert_eq!(ai["memory"]["limit_chars"], 4000);
    assert_eq!(ai["memory"]["omitted"], 2);
    assert_eq!(ai["memory"]["items"].as_array().unwrap().len(), 10);

    let answer = last_answer(&echo(&handle, "질문"));
    let lines: Vec<&str> = answer.lines().collect();
    assert_eq!(lines.len(), 12);
    assert_eq!(
        (lines[0], lines[1], lines[10], lines[11]),
        ("[instructions]", MEMORY_HEADER, "[/instructions]", "질문")
    );
    // The most recently added ones are in.
    assert!(lines[2].starts_with("- 9가") && lines[9].starts_with("- 2가"));
    handle.shutdown();
}

#[test]
fn memory_from_a_message_names_its_conversation() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Echo).unwrap();
    connected(&handle);
    let ai = echo(&handle, "나는 판교에서 일해");
    let conversation = ai["workspace"]["active_id"].clone();
    let (question, answer) = (
        ai["messages"][0]["id"].clone(),
        ai["messages"][1]["id"].clone(),
    );

    // The message must be one of that conversation.
    for source in [
        json!({"kind": "message", "conversation_id": conversation, "message_id": "none"}),
        json!({"kind": "message", "conversation_id": "none", "message_id": answer}),
    ] {
        assert_eq!(
            rejected(send(
                &handle,
                json!({"type": "ai_memory_add", "text": "회사는 판교", "source": source})
            )),
            MEMORY_MESSAGE_GONE
        );
    }
    // The user's and the AI's messages both do; the text is the user's.
    for (text, message) in [("회사는 판교", &answer), ("판교에서 일한다", &question)] {
        send(
            &handle,
            json!({"type": "ai_memory_add", "text": text, "source":
                {"kind": "message", "conversation_id": conversation, "message_id": message}}),
        )
        .unwrap();
    }
    let (_, ai) = state(&handle);
    assert_eq!(
        ai["memory"]["items"][1]["source"],
        json!({"kind": "message", "conversation_id": conversation, "message_id": answer,
            "title": "나는 판교에서 일해"})
    );
    assert_eq!(ai["memory"]["items"][0]["source"]["message_id"], question);

    // The title is looked up when the state is built.
    send(
        &handle,
        json!({"type": "ai_rename_conversation", "id": conversation, "title": "직장 이야기"}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["memory"]["items"][0]["source"]["title"], "직장 이야기");
    assert_eq!(ai["memory"]["items"][1]["source"]["title"], "직장 이야기");
    // Clearing the messages keeps the conversation and so the title.
    send(&handle, json!({"type": "ai_clear_conversation"})).unwrap();
    assert_eq!(
        state(&handle).1["memory"]["items"][0]["source"]["title"],
        "직장 이야기"
    );
    send(
        &handle,
        json!({"type": "ai_delete_conversation", "id": conversation}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["memory"]["items"][0]["source"]["title"], "삭제된 대화");
    assert_eq!(
        ai["memory"]["items"][0]["source"]["conversation_id"],
        conversation
    );
    assert_eq!(memory_texts(&ai), ["판교에서 일한다", "회사는 판교"]);
    // The memory outlives its conversation and is still handed over.
    let ai = echo(&handle, "어디서 일하지?");
    assert_eq!(
        last_answer(&ai),
        format!(
            "[instructions]\n{}\n[/instructions]\n어디서 일하지?",
            memory_block(&["판교에서 일한다", "회사는 판교"])
        )
    );
    handle.shutdown();
}

#[test]
fn memory_is_managed_while_a_response_runs_and_counts_from_the_next_message() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Slow).unwrap();
    connected(&handle);
    send(
        &handle,
        json!({"type": "ai_send", "provider": "openai-codex", "model": "fixture-echo",
            "prompt": "느린 첫 질문입니다"}),
    )
    .unwrap();
    wait_until(&handle, |ai| ai["running"] == true);
    let ai = add_memory(&handle, "응답 중에 넣은 기억");
    assert_eq!(ai["running"], true);
    let id = memory_id(&ai, "응답 중에 넣은 기억");
    send(
        &handle,
        json!({"type": "ai_memory_update", "id": id, "text": "응답 중에 고친 기억"}),
    )
    .unwrap();
    send(
        &handle,
        json!({"type": "ai_memory_add", "text": "지울 기억"}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    let gone = memory_id(&ai, "지울 기억");
    send(&handle, json!({"type": "ai_memory_delete", "id": gone})).unwrap();
    let (_, ai) = wait_until(&handle, |ai| ai["running"] == false);
    // The running answer was asked for before the memory existed.
    assert_eq!(last_answer(&ai), "느린 첫 질문입니다");
    assert_eq!(memory_texts(&ai), ["응답 중에 고친 기억"]);
    assert_eq!(ai["memory"]["trash"][0]["text"], "지울 기억");

    let ai = echo(&handle, "다음");
    assert_eq!(
        last_answer(&ai),
        format!(
            "[instructions]\n{}\n[/instructions]\n다음",
            memory_block(&["응답 중에 고친 기억"])
        )
    );
    handle.shutdown();
}
