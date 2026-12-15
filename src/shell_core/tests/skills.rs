use super::*;

#[test]
fn skill_commands_validate_store_and_publish_the_skills() {
    let profile = TestProfile::new();
    let handle = ShellCore::start(&profile.0).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(skill_names(&ai), BUILTIN_SKILLS);
    assert_eq!(ai["skills"]["import"], Value::Null);
    assert_eq!(ai["skills"]["error"], Value::Null);
    let summary = skill(&ai, "요약");
    assert_eq!(
        summary,
        &json!({"name": "요약", "title": "요약",
            "description": summary["description"], "instructions": summary["instructions"],
            "argument_hint": summary["argument_hint"], "enabled": true,
            "origin": "builtin", "updated_at_ms": 0})
    );
    assert!(summary["instructions"].as_str().unwrap().contains("요약"));
    let builtin = ai["skills"].clone();

    for malformed in [
        json!({"type": "ai_skill_create"}),
        json!({"type": "ai_skill_create", "name": "가"}),
        json!({"type": "ai_skill_create", "instructions": "지시"}),
        json!({"type": "ai_skill_create", "name": 1, "instructions": "지시"}),
        json!({"type": "ai_skill_create", "name": "가", "instructions": "지시", "enabled": true}),
        json!({"type": "ai_skill_update", "title": "가"}),
        json!({"type": "ai_skill_update", "name": "가", "enabled": false}),
        json!({"type": "ai_skill_duplicate"}),
        json!({"type": "ai_skill_duplicate", "name": "가", "new_name": "나"}),
        json!({"type": "ai_skill_delete", "name": 1}),
        json!({"type": "ai_skill_enable", "name": "요약"}),
        json!({"type": "ai_skill_enable", "name": "요약", "enabled": "no"}),
        json!({"type": "ai_skill_import", "json": {"name": "가"}}),
        json!({"type": "ai_skill_import", "text": "{}"}),
    ] {
        assert_eq!(
            send(&handle, malformed.clone()),
            Err(CommandError::BadCommand),
            "{malformed}"
        );
    }
    assert_eq!(state(&handle).1["skills"], builtin);

    // Made with the name alone for a title, then listed after the
    // built-in skills by name.
    send(
        &handle,
        json!({"type": "ai_skill_create", "name": "회의록", "instructions": " 결정과 할 일을 나눈다. "}),
    )
    .unwrap();
    let ai = create_skill(&handle, "Daily", "하루 정리", "하루를 세 줄로 정리한다.");
    assert_eq!(skill_names(&ai)[5..], ["Daily", "회의록"]);
    let notes = skill(&ai, "회의록");
    assert_eq!(
        notes,
        &json!({"name": "회의록", "title": "회의록", "description": "",
            "instructions": "결정과 할 일을 나눈다.", "argument_hint": "", "enabled": true,
            "origin": "user", "updated_at_ms": notes["updated_at_ms"]})
    );
    assert!(notes["updated_at_ms"].as_u64().unwrap() > 0);

    for (command, expected) in [
        (
            json!({"type": "ai_skill_create", "name": "회의록", "instructions": "지시"}),
            "같은 이름의 스킬이 이미 있습니다.",
        ),
        (
            json!({"type": "ai_skill_create", "name": "daily", "instructions": "지시"}),
            "같은 이름의 스킬이 이미 있습니다.",
        ),
        (
            json!({"type": "ai_skill_create", "name": "요약", "instructions": "지시"}),
            "내장 스킬과 같은 이름은 쓸 수 없습니다.",
        ),
        (
            json!({"type": "ai_skill_create", "name": "두 낱말", "instructions": "지시"}),
            "스킬 이름은 한글·영문·숫자·하이픈(-)으로 1~32자여야 하며 공백을 쓸 수 없습니다.",
        ),
        (
            json!({"type": "ai_skill_create", "name": "빈-지시", "instructions": " "}),
            "스킬 지시문을 입력하세요.",
        ),
        (
            json!({"type": "ai_skill_create", "name": "긴-지시", "instructions": "가".repeat(6_001)}),
            "스킬 지시문은 6,000자까지 쓸 수 있습니다.",
        ),
        (
            json!({"type": "ai_skill_create", "name": "비밀",
                "instructions": "와이파이 비밀번호: hunter2"}),
            "비밀값(비밀번호·키 값)으로 보이는 글은 스킬에 저장하지 않습니다.",
        ),
        (
            json!({"type": "ai_skill_update", "name": "회의록",
                "instructions": "키는 sk-abc123def456ghi789"}),
            "비밀값(API 키·토큰)으로 보이는 글은 스킬에 저장하지 않습니다.",
        ),
        (
            json!({"type": "ai_skill_update", "name": "회의록"}),
            "바꿀 내용이 없습니다.",
        ),
        (
            json!({"type": "ai_skill_update", "name": "요약", "title": "내 요약"}),
            "내장 스킬은 고칠 수 없습니다. 복제해서 고쳐 쓰세요.",
        ),
        (
            json!({"type": "ai_skill_update", "name": "회의록", "new_name": "Daily"}),
            "같은 이름의 스킬이 이미 있습니다.",
        ),
        (
            json!({"type": "ai_skill_delete", "name": "번역"}),
            "내장 스킬은 지울 수 없습니다. 쓰지 않으려면 끄세요.",
        ),
        (
            json!({"type": "ai_skill_delete", "name": "없음"}),
            "스킬을 찾을 수 없습니다. 목록을 새로 고쳐 주세요.",
        ),
        (
            json!({"type": "ai_skill_enable", "name": "없음", "enabled": false}),
            "스킬을 찾을 수 없습니다. 목록을 새로 고쳐 주세요.",
        ),
        (
            json!({"type": "ai_skill_duplicate", "name": "없음"}),
            "스킬을 찾을 수 없습니다. 목록을 새로 고쳐 주세요.",
        ),
        (
            json!({"type": "ai_skill_import", "json": "{"}),
            "스킬 JSON을 읽지 못했습니다. 스킬 하나(객체) 또는 스킬 배열이어야 합니다.",
        ),
        (
            json!({"type": "ai_skill_import", "json": "[]"}),
            "가져올 스킬이 없습니다.",
        ),
        (
            json!({"type": "ai_skill_import", "json": " ".repeat(200 * 1024 + 1)}),
            "가져올 스킬 JSON은 200KB까지 받을 수 있습니다.",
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
    assert_eq!(skill_names(&ai)[5..], ["Daily", "회의록"]);
    assert_eq!(
        skill(&ai, "회의록")["instructions"],
        "결정과 할 일을 나눈다."
    );

    // Renamed and edited; a carried out command clears the error.
    send(
        &handle,
        json!({"type": "ai_skill_update", "name": "daily", "new_name": "하루",
            "description": "하루를 돌아봅니다.", "argument_hint": "[날짜]"}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["error"], "");
    let day = skill(&ai, "하루");
    assert_eq!(day["title"], "하루 정리");
    assert_eq!(day["description"], "하루를 돌아봅니다.");
    assert_eq!(day["argument_hint"], "[날짜]");
    assert_eq!(skill_names(&ai)[5..], ["하루", "회의록"]);

    // A built-in skill is copied into one that can be edited.
    send(
        &handle,
        json!({"type": "ai_skill_duplicate", "name": "번역"}),
    )
    .unwrap();
    send(
        &handle,
        json!({"type": "ai_skill_duplicate", "name": "번역"}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(
        skill_names(&ai)[5..],
        ["번역-복사", "번역-복사2", "하루", "회의록"]
    );
    assert_eq!(skill(&ai, "번역-복사")["origin"], "user");
    assert_eq!(
        skill(&ai, "번역-복사")["instructions"],
        skill(&ai, "번역")["instructions"]
    );
    send(
        &handle,
        json!({"type": "ai_skill_update", "name": "번역-복사", "instructions": "일본어로만 번역한다."}),
    )
    .unwrap();
    send(
        &handle,
        json!({"type": "ai_skill_delete", "name": "번역-복사2"}),
    )
    .unwrap();

    // Switching: a built-in skill and one of the user's own.
    for name in ["검토", "회의록"] {
        send(
            &handle,
            json!({"type": "ai_skill_enable", "name": name, "enabled": false}),
        )
        .unwrap();
    }
    let (_, ai) = state(&handle);
    assert_eq!(skill(&ai, "검토")["enabled"], false);
    assert_eq!(skill(&ai, "회의록")["enabled"], false);
    assert_eq!(
        skill(&ai, "회의록")["updated_at_ms"],
        notes["updated_at_ms"]
    );

    // An import: what comes in is switched off; an entry left out or
    // refused makes the command an error and is listed in the state.
    let one = json!({"name": "주간", "title": "주간 보고", "instructions": "한 주를 정리한다."});
    send(
        &handle,
        json!({"type": "ai_skill_import", "json": one.to_string()}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(
        ai["skills"]["import"],
        json!({"imported": 1, "skipped": 0, "refused": []})
    );
    assert_eq!(skill(&ai, "주간")["enabled"], false);
    assert_eq!(skill(&ai, "주간")["origin"], "import");
    let many = json!([
        {"name": "월간", "instructions": "한 달을 정리한다."},
        {"name": "주간", "instructions": "이미 있음"},
        {"name": "비밀", "instructions": "키는 sk-abc123def456ghi789"},
    ]);
    let message = rejected(send(
        &handle,
        json!({"type": "ai_skill_import", "json": many.to_string()}),
    ));
    assert!(message.starts_with(
        "스킬 1개를 가져왔습니다. 1개는 건너뛰었습니다(같은 이름이 있거나 100개 한도). 1개는 거절했습니다."
    ));
    let (_, ai) = state(&handle);
    assert_eq!(
        ai["skills"]["import"],
        json!({"imported": 1, "skipped": 1, "refused": [
            "3번째 스킬(/비밀): 비밀값(API 키·토큰)으로 보이는 글은 스킬에 저장하지 않습니다."
        ]})
    );
    assert_eq!(skill(&ai, "월간")["enabled"], false);
    // Another skill command ends the report.
    send(
        &handle,
        json!({"type": "ai_skill_enable", "name": "월간", "enabled": true}),
    )
    .unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["skills"]["import"], Value::Null);
    assert_eq!(skill(&ai, "월간")["enabled"], true);
    assert_eq!(skill(&ai, "월간")["origin"], "import");
    let before = ai["skills"].clone();
    handle.shutdown();

    // Stored below <profile>\naru\ai and read again at the next start;
    // of the built-in skills only the switch is in the file.
    let file = profile.0.join(DATA_DIR_NAME).join("ai").join("skills.json");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("sk-abc"));
    let stored: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(stored["version"], 1);
    assert_eq!(stored["disabled_builtins"], json!(["검토"]));
    assert_eq!(stored["items"].as_array().unwrap().len(), 5);
    let handle = ShellCore::start(&profile.0).unwrap();
    assert_eq!(state(&handle).1["skills"], before);
    handle.shutdown();

    // A file that cannot be understood is kept aside; the built-in
    // skills remain, all switched on.
    std::fs::write(&file, "{").unwrap();
    let handle = ShellCore::start(&profile.0).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(skill_names(&ai), BUILTIN_SKILLS);
    assert_eq!(skill(&ai, "검토")["enabled"], true);
    assert!(ai["skills"]["error"]
        .as_str()
        .unwrap()
        .contains("손상되어 내장 스킬만으로 시작합니다"));
    assert!(std::fs::read_dir(file.parent().unwrap())
        .unwrap()
        .any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("skills.json.corrupt-")));
    let ai = create_skill(&handle, "새-스킬", "", "지시");
    assert_eq!(ai["skills"]["error"], Value::Null);
    handle.shutdown();
}

#[test]
fn a_message_that_calls_a_skill_is_sent_with_its_block_after_the_project_and_the_memory() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Echo).unwrap();
    let (_, ai) = connected(&handle);
    let translate = skill_block(&ai, "번역");

    // The provider is asked what follows the name, under the skill's
    // instructions. The message keeps what was typed and names the skill.
    let ai = echo(&handle, "  /번역 영어 안녕하세요 ");
    assert_eq!(
        last_answer(&ai),
        format!("[instructions]\n{translate}\n[/instructions]\n영어 안녕하세요")
    );
    assert_eq!(ai["messages"][0]["text"], "/번역 영어 안녕하세요");
    assert_eq!(
        ai["messages"][0]["skill"],
        json!({"name": "번역", "title": "번역"})
    );
    assert!(ai["messages"][1].get("skill").is_none());
    // The conversation is named after what was typed.
    assert_eq!(
        ai["workspace"]["conversations"][0]["title"],
        "/번역 영어 안녕하세요"
    );

    // Without anything after the name the skill's default request.
    let ai = echo(&handle, "/요약");
    assert_eq!(
        last_answer(&ai),
        format!(
            "[instructions]\n{}\n[/instructions]\n위 지시대로 해 주세요.",
            skill_block(&ai, "요약")
        )
    );
    assert_eq!(ai["messages"][2]["text"], "/요약");
    assert_eq!(ai["messages"][2]["skill"]["name"], "요약");

    // An ordinary message has neither a block nor a mark.
    let ai = echo(&handle, "평범한 질문");
    assert_eq!(last_answer(&ai), "평범한 질문");
    assert!(ai["messages"][4].get("skill").is_none());

    // `//` is never a skill: the text goes out without the first slash,
    // and the message keeps what was typed.
    let ai = echo(&handle, "//번역 은 스킬 이름입니다");
    assert_eq!(last_answer(&ai), "/번역 은 스킬 이름입니다");
    assert_eq!(ai["messages"][6]["text"], "//번역 은 스킬 이름입니다");
    assert!(ai["messages"][6].get("skill").is_none());
    // Something that cannot be a name is an ordinary message.
    let ai = echo(&handle, "/usr/bin 이 뭐야?");
    assert_eq!(last_answer(&ai), "/usr/bin 이 뭐야?");

    // A name that is not a skill is refused: nothing is sent or stored.
    let unknown = json!({"type": "ai_send", "provider": "openai-codex",
        "model": "fixture-echo", "prompt": "/없는스킬 인수"});
    assert_eq!(
        rejected(send(&handle, unknown.clone())),
        "「/없는스킬」 스킬이 없습니다."
    );
    let (_, ai) = state(&handle);
    assert_eq!(ai["error"], "「/없는스킬」 스킬이 없습니다.");
    assert_eq!(ai["running"], false);
    assert_eq!(ai["messages"].as_array().unwrap().len(), 10);
    // A skill that is switched off is refused in the same words.
    send(
        &handle,
        json!({"type": "ai_skill_enable", "name": "번역", "enabled": false}),
    )
    .unwrap();
    let off = json!({"type": "ai_send", "provider": "openai-codex",
        "model": "fixture-echo", "prompt": "/번역 영어 안녕"});
    assert_eq!(rejected(send(&handle, off)), "「/번역」 스킬이 없습니다.");
    assert_eq!(state(&handle).1["messages"].as_array().unwrap().len(), 10);
    send(
        &handle,
        json!({"type": "ai_skill_enable", "name": "번역", "enabled": true}),
    )
    .unwrap();

    // One of the user's own, called at once; the mark has its title.
    create_skill(&handle, "없는스킬", "새로 만든 스킬", "한 문장으로 답한다.");
    let ai = echo(&handle, "/없는스킬 인수");
    assert_eq!(
        last_answer(&ai),
        "[instructions]\n사용자가 고른 스킬 「새로 만든 스킬」의 지시입니다:\n한 문장으로 답한다.\n[/instructions]\n인수"
    );
    assert_eq!(
        ai["messages"][10]["skill"],
        json!({"name": "없는스킬", "title": "새로 만든 스킬"})
    );

    // In a project with memory: the project's instructions, the memory
    // block, then the skill's block.
    add_memory(&handle, "답은 한국어로");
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
    let ai = echo(&handle, "/번역 영어 안녕하세요");
    assert_eq!(
        last_answer(&ai),
        format!(
            "[instructions]\n짧게 답한다\n\n{}\n\n{translate}\n[/instructions]\n영어 안녕하세요",
            memory_block(&["답은 한국어로"])
        )
    );
    handle.shutdown();

    // The mark and the typed text are in the workspace file.
    let saved = ai_workspace::load(&profile.0.join(DATA_DIR_NAME)).unwrap();
    let message = &saved.active().unwrap().messages[0];
    assert_eq!(message.text, "/번역 영어 안녕하세요");
    assert_eq!(
        message.skill,
        Some(SkillMark {
            name: "번역".into(),
            title: "번역".into()
        })
    );
}

#[test]
fn a_message_with_an_attachment_calls_a_skill_and_the_attachment_goes_along() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Echo).unwrap();
    connected(&handle);
    upload(&handle, "notes.txt", "text/plain", "파일 본문".as_bytes()).unwrap();
    let ai = echo(&handle, "/요약");
    let answer = last_answer(&ai);
    assert!(answer.starts_with(&format!(
        "[instructions]\n{}\n[/instructions]\n위 지시대로 해 주세요.",
        skill_block(&ai, "요약")
    )));
    assert!(answer.contains("파일 본문"));
    assert_eq!(
        ai["messages"][0]["attachments"],
        json!([{"kind": "file", "title": "notes.txt", "chars": 5}])
    );
    assert_eq!(ai["messages"][0]["skill"]["name"], "요약");
    handle.shutdown();
}

#[test]
fn a_waiting_message_is_read_as_a_skill_call_when_its_turn_comes() {
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_chat_fixture(&profile.0, ChatFixture::Slow).unwrap();
    let (_, ai) = connected(&handle);
    let translate = skill_block(&ai, "번역");

    // While the first answer is being written two calls are queued as
    // they were typed: one of a skill, one of a name that is none yet.
    assert!(!ask(&handle, "하나 둘 셋 넷"));
    assert!(ask(&handle, "/번역 영어 안녕하세요"));
    assert!(ask(&handle, "/나중스킬 인수"));
    assert_eq!(
        queue_prompts(&state(&handle).1),
        ["/번역 영어 안녕하세요", "/나중스킬 인수"]
    );

    // The first is sent with the skill's block. The second is refused
    // when its turn comes: it stays, and the queue stops with the reason.
    let (_, ai) = wait_until(&handle, |ai| {
        ai["running"] == false && ai["queue"]["paused"] == true
    });
    assert_eq!(
        texts(&ai),
        [
            "하나 둘 셋 넷".to_owned(),
            "하나 둘 셋 넷".to_owned(),
            "/번역 영어 안녕하세요".to_owned(),
            format!("[instructions]\n{translate}\n[/instructions]\n영어 안녕하세요"),
        ]
    );
    assert_eq!(ai["messages"][2]["queued"], true);
    assert_eq!(
        ai["messages"][2]["skill"],
        json!({"name": "번역", "title": "번역"})
    );
    assert_eq!(queue_prompts(&ai), ["/나중스킬 인수"]);
    assert_eq!(ai["queue"]["reason"], "「/나중스킬」 스킬이 없습니다.");

    // The skill is made, the queue goes on: now the name is a skill.
    create_skill(&handle, "나중스킬", "나중에 만든 스킬", "짧게 답한다.");
    send(&handle, json!({"type": "ai_queue_resume"})).unwrap();
    let ai = answered(&handle, 6);
    assert_eq!(ai["queue"], empty_queue());
    assert_eq!(ai["messages"][4]["text"], "/나중스킬 인수");
    assert_eq!(
        ai["messages"][4]["skill"],
        json!({"name": "나중스킬", "title": "나중에 만든 스킬"})
    );
    assert_eq!(
        ai["messages"][5]["text"],
        "[instructions]\n사용자가 고른 스킬 「나중에 만든 스킬」의 지시입니다:\n짧게 답한다.\n[/instructions]\n인수"
    );
    handle.shutdown();
}

#[test]
fn a_routine_whose_question_calls_a_skill_is_read_when_it_runs() {
    let profile = TestProfile::new();
    let time = FakeTime::new(kst(12, 8, 0));
    let handle = routine_shell(&profile, ChatFixture::Echo, &time);
    let (_, ai) = connected(&handle);
    let summary = skill_block(&ai, "요약");
    for (name, prompt, at) in [
        ("아침 요약", "/요약 오늘 할 일", "09:00"),
        ("없는 스킬", "/없는스킬 인수", "10:00"),
    ] {
        send(
            &handle,
            json!({"type": "ai_routine_create", "name": name, "prompt": prompt,
                "schedule": {"kind": "daily", "time": at, "weekdays": null},
                "conversation": "new", "tool_mode": "off"}),
        )
        .unwrap();
    }
    let (_, ai) = state(&handle);
    let id = routine(&ai, "아침 요약")["id"].clone();
    // The routine keeps its question as it was typed.
    assert_eq!(routine(&ai, "아침 요약")["prompt"], "/요약 오늘 할 일");

    set_wall(&handle, &time, kst(12, 9, 0));
    let ai = routine_ran(&handle, "아침 요약", 1);
    let run = runs(&ai, "아침 요약")[0].clone();
    assert_eq!(run["status"], "completed", "{run}");
    let ai = select_conversation(&handle, &run["conversation_id"]);
    let messages = ai["messages"].as_array().unwrap();
    assert_eq!(messages[0]["text"], "/요약 오늘 할 일");
    assert_eq!(
        messages[0]["routine"],
        json!({"id": id, "name": "아침 요약"})
    );
    assert_eq!(
        messages[0]["skill"],
        json!({"name": "요약", "title": "요약"})
    );
    assert_eq!(
        messages[1]["text"],
        format!("[instructions]\n{summary}\n[/instructions]\n오늘 할 일")
    );

    // A name that is no skill when the routine runs: nothing is sent,
    // the run is recorded as skipped with the reason.
    let conversations = ai["workspace"]["conversations"].as_array().unwrap().len();
    set_wall(&handle, &time, kst(12, 10, 0));
    let ai = routine_ran(&handle, "없는 스킬", 1);
    let run = runs(&ai, "없는 스킬")[0].clone();
    assert_eq!(run["status"], "skipped", "{run}");
    assert_eq!(run["reason"], "「/없는스킬」 스킬이 없습니다.");
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        conversations
    );
    // The refusal is the run's, not the user's.
    assert_eq!(ai["error"], "");
    handle.shutdown();
}
