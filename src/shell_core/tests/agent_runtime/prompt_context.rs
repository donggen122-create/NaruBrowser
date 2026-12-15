use super::*;

#[test]
fn a_slash_name_goes_to_the_model_as_it_was_typed_without_a_skill_note() {
    let shell = shell(Scenario::Echo);
    // The old `/name` skills are not used by the new runtime: the
    // text is a message like any other, whatever the name.
    let ai = said(&shell, "/요약 고래 이야기");
    let id = conversation_id(&ai);
    let rows = all_rows(&shell, &id);
    let roles: Vec<&str> = rows
        .iter()
        .map(|row| row["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        [
            "turn-lifecycle",
            "user",
            "turn-lifecycle",
            "assistant",
            "turn-lifecycle"
        ]
    );
    assert_eq!(
        rows[1]["content"],
        json!([{"type": "text", "text": "/요약 고래 이야기"}])
    );
    assert!(answer_of(&shell, &id).contains(
        "
- message: /요약 고래 이야기
- tools:"
    ));
    // A name nobody has is no error either.
    said(&shell, "/없는스킬 해 줘");
    assert!(answer_of(&shell, &id).contains(
        "
- message: /없는스킬 해 줘
- tools:"
    ));
}

#[test]
fn the_memory_of_the_user_is_a_text_of_contexts_and_the_prompt_follows_it() {
    let shell = shell(Scenario::Echo);
    // Without memory the prompt has no such text.
    let ai = said(&shell, "처음");
    let id = conversation_id(&ai);
    assert!(!answer_of(&shell, &id).contains("- context:"));
    let first = stored_session(&shell, &id);
    assert!(!first["system_prompt"]
        .as_str()
        .unwrap()
        .contains("naru://memory"));

    add_memory(&shell.handle, "사용자는 감귤차를 좋아한다");
    said(&shell, "둘째");
    let answer = answer_of(&shell, &id);
    assert!(answer.contains(&format!(
        "\n- context: {MEMORY_CONTEXT_PATH} | {MEMORY_CONTEXT_DESCRIPTION}\n  > {}\n  > - 사용자는 감귤차를 좋아한다\n- tools:",
        crate::memory::HEADER
    )));
    // The stored prompt was built again, in `<contexts>` before the
    // part of the session.
    let second = stored_session(&shell, &id);
    assert_ne!(second["prompt_signature"], first["prompt_signature"]);
    let prompt = second["system_prompt"].as_str().unwrap();
    let at = prompt
        .find("<contexts>\n<prompt path=\"naru://memory/items\" description=\"what the user asked Naru to remember\">")
        .expect("the memory is a text of <contexts>");
    assert!(at < prompt.find("# Working directory").unwrap());

    // Another item: the next message has both, the newest first.
    add_memory(&shell.handle, "답은 짧게");
    said(&shell, "셋째");
    let answer = answer_of(&shell, &id);
    assert!(answer.contains("  > - 답은 짧게\n  > - 사용자는 감귤차를 좋아한다\n"));
    assert_ne!(
        stored_session(&shell, &id)["prompt_signature"],
        second["prompt_signature"]
    );
    // The same memory: the prompt stays as it is.
    let third = stored_session(&shell, &id);
    said(&shell, "넷째");
    assert_eq!(
        stored_session(&shell, &id)["prompt_signature"],
        third["prompt_signature"]
    );

    // The instructions of a project come before the memory.
    send(
        &shell.handle,
        json!({"type": "ai_create_project", "name": "일", "instructions": "표로 답한다"}),
    )
    .unwrap();
    let project = state(&shell.handle).1["workspace"]["projects"][0]["id"].clone();
    send(
        &shell.handle,
        json!({"type": "ai_assign_project", "id": id, "project_id": project}),
    )
    .unwrap();
    said(&shell, "다섯째");
    let answer = answer_of(&shell, &id);
    let instructions = answer
        .find("| additional Project instructions\n  > 표로 답한다")
        .unwrap();
    assert!(instructions < answer.find(MEMORY_CONTEXT_PATH).unwrap());

    // Switched off: nothing of it is in the prompt any more.
    send(
        &shell.handle,
        json!({"type": "ai_memory_enable", "enabled": false}),
    )
    .unwrap();
    said(&shell, "여섯째");
    let answer = answer_of(&shell, &id);
    assert!(!answer.contains(MEMORY_CONTEXT_PATH));
    assert!(answer.contains("additional Project instructions"));
}

#[test]
fn the_memory_choice_of_a_conversation_reaches_its_later_turns_only() {
    let shell = shell(Scenario::Echo);
    add_memory(&shell.handle, "기억표지");
    send(
        &shell.handle,
        json!({"type": "ai_create_project", "name": "일", "instructions": "프로젝트표지"}),
    )
    .unwrap();
    let project = state(&shell.handle).1["workspace"]["projects"][0]["id"].clone();
    let new_chat = |shell: &Shell| {
        send(
            &shell.handle,
            json!({"type": "ai_new_conversation", "project_id": project}),
        )
        .unwrap();
        conversation_id(&state(&shell.handle).1)
    };
    let choose = |shell: &Shell, id: &str, previous: bool, off: bool| {
        send(
            &shell.handle,
            json!({"type": "ai_conversation_memory_off", "id": id,
                "previous": previous, "off": off}),
        )
    };
    let flag = |shell: &Shell, id: &str| {
        state(&shell.handle).1["workspace"]["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == id && item["memory_off"] == true)
    };
    let select = |shell: &Shell, id: &str| {
        select_conversation(&shell.handle, &json!(id));
    };
    let a = new_chat(&shell);
    let ai = said(&shell, "A1");
    assert_eq!(conversation_id(&ai), a);
    let b = new_chat(&shell);
    said(&shell, "B1");
    for id in [&a, &b] {
        let answer = answer_of(&shell, id);
        assert!(answer.contains(MEMORY_CONTEXT_PATH) && answer.contains("프로젝트표지"));
    }
    let before = all_rows(&shell, &a);

    // B is open: a command for A, and one with a stale screen, change nothing.
    assert!(matches!(
        choose(&shell, &a, false, true),
        Err(CommandError::Rejected { .. })
    ));
    select(&shell, &a);
    assert!(matches!(
        choose(&shell, &a, true, true),
        Err(CommandError::Rejected { .. })
    ));
    assert!(!flag(&shell, &a) && !flag(&shell, &b));

    choose(&shell, &a, false, true).unwrap();
    assert!(flag(&shell, &a) && !flag(&shell, &b));
    // Only the later turn: the saved rows stay; the project instructions stay.
    assert_eq!(all_rows(&shell, &a), before);
    said(&shell, "A2");
    let answer = answer_of(&shell, &a);
    assert!(!answer.contains(MEMORY_CONTEXT_PATH) && answer.contains("프로젝트표지"));
    assert!(!stored_session(&shell, &a)["system_prompt"]
        .as_str()
        .unwrap()
        .contains("naru://memory"));
    select(&shell, &b);
    said(&shell, "B2");
    assert!(answer_of(&shell, &b).contains(MEMORY_CONTEXT_PATH));

    // A branch of A keeps the choice; B's branch does not have it.
    select(&shell, &a);
    let row = assistant_rows(&all_rows(&shell, &a))[0]["id"].clone();
    branch_command(&shell, &a, &row).unwrap();
    let fork = conversation_id(&state(&shell.handle).1);
    assert_ne!(fork, a);
    assert!(flag(&shell, &fork));
    said(&shell, "F1");
    assert!(!answer_of(&shell, &fork).contains(MEMORY_CONTEXT_PATH));

    // After a restart the choice is still A's and the fork's only.
    let Shell {
        profile,
        handle,
        clock,
    } = shell;
    handle.shutdown();
    let handle =
        ShellCore::start_with_rt(&profile.0, setup(true, Some(Scenario::Echo), &clock)).unwrap();
    connected(&handle);
    let shell = Shell {
        profile,
        handle,
        clock,
    };
    assert!(flag(&shell, &a) && flag(&shell, &fork) && !flag(&shell, &b));
    select(&shell, &a);
    said(&shell, "A3");
    assert!(!answer_of(&shell, &a).contains(MEMORY_CONTEXT_PATH));
    select(&shell, &b);
    said(&shell, "B3");
    assert!(answer_of(&shell, &b).contains(MEMORY_CONTEXT_PATH));

    // On again follows the profile only: with the profile off nothing is sent.
    select(&shell, &a);
    choose(&shell, &a, true, false).unwrap();
    said(&shell, "A4");
    assert!(answer_of(&shell, &a).contains(MEMORY_CONTEXT_PATH));
    send(
        &shell.handle,
        json!({"type": "ai_memory_enable", "enabled": false}),
    )
    .unwrap();
    said(&shell, "A5");
    let answer = answer_of(&shell, &a);
    assert!(!answer.contains(MEMORY_CONTEXT_PATH) && answer.contains("프로젝트표지"));

    // A routine home has no such choice.
    let (_, home) = make_routine_home(&shell, "점검", "상태");
    let _ = send(
        &shell.handle,
        json!({"type": "ai_select_conversation", "id": home}),
    );
    assert!(matches!(
        choose(&shell, &home, false, true),
        Err(CommandError::Rejected { .. })
    ));
    assert!(!flag(&shell, &home));
    shell.handle.shutdown();
}

#[test]
fn files_linked_to_a_project_reach_later_turns_of_that_project_only() {
    let shell = shell(Scenario::Echo);
    for name in ["일", "다른 일"] {
        send(
            &shell.handle,
            json!({"type": "ai_create_project", "name": name, "instructions": "프로젝트표지"}),
        )
        .unwrap();
    }
    let ai = state(&shell.handle).1;
    let (project, other) = (
        ai["workspace"]["projects"][0]["id"].clone(),
        ai["workspace"]["projects"][1]["id"].clone(),
    );
    let new_chat = |project: &Value| {
        send(
            &shell.handle,
            json!({"type": "ai_new_conversation", "project_id": project}),
        )
        .unwrap();
        conversation_id(&state(&shell.handle).1)
    };
    let add = |known: Value, name: &str, text: &str| {
        send(
            &shell.handle,
            json!({"type": "ai_project_file_add", "project_id": project,
                "known": known, "name": name, "text": text}),
        )
    };
    let a = new_chat(&project);
    said(&shell, "A1");
    let before = all_rows(&shell, &a);

    // Refused: not text, not a file name, a stale list, a put-away project.
    for (name, text) in [("그림.png", "글"), ("메모.md", "\u{0}"), ("메모.md", " ")] {
        assert!(matches!(
            add(json!([]), name, text),
            Err(CommandError::Rejected { .. })
        ));
    }
    assert!(matches!(
        add(json!(["x"]), "메모.md", "글"),
        Err(CommandError::Rejected { .. })
    ));
    send(
        &shell.handle,
        json!({"type": "ai_archive_project", "id": project, "archived": true}),
    )
    .unwrap();
    assert!(matches!(
        add(json!([]), "메모.md", "글"),
        Err(CommandError::Rejected { .. })
    ));
    send(
        &shell.handle,
        json!({"type": "ai_archive_project", "id": project, "archived": false}),
    )
    .unwrap();
    assert!(state(&shell.handle).1["workspace"]["projects"][0]
        .get("files")
        .is_none());

    add(
        json!([]),
        "C:\\폴더\\참고.md",
        "\u{feff}파일표지\r\n둘째 줄",
    )
    .unwrap();
    // The screens get id, name and size; the text is nowhere in the state.
    let ai = state(&shell.handle).1;
    let files = ai["workspace"]["projects"][0]["files"].clone();
    assert_eq!(files[0]["name"], "참고.md");
    assert_eq!(files[0]["bytes"], "파일표지\n둘째 줄".len());
    assert!(files[0].get("text").is_none() && !ai.to_string().contains("파일표지"));
    let id = files[0]["id"].clone();
    // What was said before stays as it was.
    assert_eq!(all_rows(&shell, &a), before);
    // Nothing else can take its place of an old screen.
    assert!(matches!(
        add(json!([]), "또.md", "글"),
        Err(CommandError::Rejected { .. })
    ));

    said(&shell, "A2");
    let answer = answer_of(&shell, &a);
    assert!(answer.contains("파일표지\n  > 둘째 줄"), "{answer}");
    assert!(answer.contains(PROJECT_FILE_DESCRIPTION) && answer.contains("참고.md"));
    assert!(answer.contains("프로젝트표지"));

    // Another project and a conversation without one get nothing.
    send(
        &shell.handle,
        json!({"type": "ai_project_file_add", "project_id": other,
            "known": [], "name": "다른.md", "text": "다른표지"}),
    )
    .unwrap();
    let b = new_chat(&other);
    said(&shell, "B1");
    let answer = answer_of(&shell, &b);
    assert!(answer.contains("다른표지") && !answer.contains("파일표지"));
    let c = new_chat(&Value::Null);
    said(&shell, "C1");
    let answer = answer_of(&shell, &c);
    assert!(!answer.contains("파일표지") && !answer.contains("다른표지"));

    // Unlinking names the file; a second, stale one changes nothing.
    let unlink = |file: &Value| {
        send(
            &shell.handle,
            json!({"type": "ai_project_file_remove", "project_id": project, "file_id": file}),
        )
    };
    assert!(matches!(
        unlink(&json!("00000000-0000-4000-8000-000000000000")),
        Err(CommandError::Rejected { .. })
    ));
    select_conversation(&shell.handle, &json!(a));
    unlink(&id).unwrap();
    assert!(matches!(unlink(&id), Err(CommandError::Rejected { .. })));
    said(&shell, "A3");
    assert!(!answer_of(&shell, &a).contains("파일표지"));
    let ai = state(&shell.handle).1;
    assert!(ai["workspace"]["projects"][0].get("files").is_none());
    assert_eq!(
        ai["workspace"]["projects"][1]["files"][0]["name"],
        "다른.md"
    );

    // After a restart what is linked is still there.
    let Shell {
        profile,
        handle,
        clock,
    } = shell;
    handle.shutdown();
    let handle =
        ShellCore::start_with_rt(&profile.0, setup(true, Some(Scenario::Echo), &clock)).unwrap();
    connected(&handle);
    let shell = Shell {
        profile,
        handle,
        clock,
    };
    assert_eq!(
        state(&shell.handle).1["workspace"]["projects"][1]["files"][0]["name"],
        "다른.md"
    );
    shell.handle.shutdown();
}
