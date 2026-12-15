use super::*;

#[test]
fn ai_new_conversation_returns_its_id_only_when_requested() {
    for enabled in [false, true] {
        let shell = shell_in(TestProfile::new(), enabled, Some(Scenario::Tools));
        let legacy = send_outcome(&shell.handle, json!({"type": "ai_new_conversation"})).unwrap();
        assert!(legacy.fields.is_none());
        let first = conversation_id(&state(&shell.handle).1);
        let done = send_outcome(
            &shell.handle,
            json!({
                "type": "ai_new_conversation", "return_conversation_id": true
            }),
        )
        .unwrap();
        let ai = state(&shell.handle).1;
        let created = conversation_id(&ai);
        assert_ne!(first, created);
        assert_eq!(fields(done)["conversation_id"], created);
        assert_eq!(ai["session"].is_object(), enabled);
        let done = send_outcome(
            &shell.handle,
            json!({
                "type": "ai_new_conversation", "return_conversation_id": false
            }),
        )
        .unwrap();
        assert!(done.fields.is_none());
    }
}

#[test]
fn a_user_message_is_edited_in_place_and_the_view_and_the_reply_carry_the_revision() {
    let shell = shell(Scenario::Echo);
    let ai = said(&shell, "첫 질문");
    let id = conversation_id(&ai);
    assert_eq!(ai["session"]["transcript_revision"], 0);
    said(&shell, "둘째 질문");
    let users = user_rows(&all_rows(&shell, &id));
    assert_eq!(users.len(), 2);

    // The reply says what was done: the new row, the revision and
    // the turns that were removed (both of them).
    let done = fields(edit_message(&shell, &id, &users[0]["id"], "고친 질문").unwrap());
    assert_eq!(done["ok"], true);
    assert_eq!(done["transcript_revision"], 1);
    assert_eq!(done["removed_turns"], 2);
    assert!(done["row_id"].is_u64());
    let ai = wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle" && ai["session"]["transcript_revision"] == 1
    })
    .1;
    assert_eq!(ai["session"]["transcript_revision"], 1);
    let rows = all_rows(&shell, &id);
    let users = user_rows(&rows);
    assert_eq!(users.len(), 1);
    assert_eq!(users[0]["id"], done["row_id"]);
    assert_eq!(users[0]["content"][0]["text"], "고친 질문");
    // The model answered the new text; the old turns are gone.
    assert!(answer_of(&shell, &id).contains("- message: 고친 질문"));
    assert!(!Value::Array(rows).to_string().contains("둘째 질문"));
    assert_eq!(stored_session(&shell, &id)["transcript_revision"], 1);

    // A second edit of the new message.
    let done = fields(edit_message(&shell, &id, &done["row_id"], "또 고침").unwrap());
    assert_eq!(
        (&done["transcript_revision"], &done["removed_turns"]),
        (&json!(2), &json!(1))
    );
    wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle" && ai["session"]["transcript_revision"] == 2
    });
    assert!(answer_of(&shell, &id).contains("- message: 또 고침"));
    shell.handle.shutdown();
}

#[test]
fn an_edit_is_refused_with_a_sentence_for_the_user_and_changes_nothing() {
    let shell = shell(Scenario::Echo);
    let ai = said(&shell, "첫 질문");
    let id = conversation_id(&ai);
    let rows = all_rows(&shell, &id);
    let user = user_rows(&rows)[0]["id"].clone();
    let assistant = rows.iter().find(|row| row["role"] == "assistant").unwrap();
    let before = std::fs::read(session_dir(&shell, &id).join("messages.jsonl")).unwrap();

    assert_eq!(
        refused(edit_message(&shell, &id, &assistant["id"], "x")),
        "사용자 메시지만 고칠 수 있습니다."
    );
    assert_eq!(
        refused(edit_message(&shell, &id, &json!(3), "x")),
        "고칠 메시지를 찾을 수 없습니다. 대화를 다시 불러온 뒤 시도해 주세요."
    );
    assert_eq!(
        refused(edit_message(&shell, &id, &user, "  ")),
        "메시지가 비어 있습니다. 글을 입력하거나 첨부를 남겨 두세요."
    );
    assert_eq!(
        refused(edit_message(&shell, "nobody", &user, "x")),
        "대화를 찾을 수 없습니다."
    );
    assert_eq!(
        refused(edit_message(
            &shell,
            &id,
            &user,
            &"가".repeat(agent_rt::runtime::MAX_MESSAGE_CHARS + 1)
        )),
        RT_MESSAGE_TOO_LONG
    );
    // A conversation that is put away cannot be edited.
    send(
        &shell.handle,
        json!({"type": "ai_archive_conversation", "id": id, "archived": true}),
    )
    .unwrap();
    assert_eq!(
        refused(edit_message(&shell, &id, &user, "x")),
        RT_ARCHIVED_EDIT
    );
    assert_eq!(RT_ARCHIVED_EDIT, "보관된 대화의 메시지는 고칠 수 없습니다.");
    assert_eq!(
        std::fs::read(session_dir(&shell, &id).join("messages.jsonl")).unwrap(),
        before
    );
    assert!(!session_dir(&shell, &id).join(".internal").exists());
    shell.handle.shutdown();
}

#[test]
fn a_branch_is_a_new_conversation_with_the_title_unchanged_that_becomes_the_one_shown() {
    let shell = shell(Scenario::Echo);
    send(
        &shell.handle,
        json!({"type": "ai_create_project", "name": "일", "instructions": "표로 답한다"}),
    )
    .unwrap();
    let project = state(&shell.handle).1["workspace"]["projects"][0]["id"].clone();
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": project}),
    )
    .unwrap();
    let ai = said(&shell, "첫 질문");
    let id = conversation_id(&ai);
    said(&shell, "둘째 질문");
    send(
        &shell.handle,
        json!({"type": "ai_rename_conversation", "id": id, "title": "내가 붙인 제목"}),
    )
    .unwrap();
    let rows = all_rows(&shell, &id);
    let first = assistant_rows(&rows)[0].clone();
    let old = std::fs::read(session_dir(&shell, &id).join("messages.jsonl")).unwrap();

    let done = fields(branch_command(&shell, &id, &first["id"]).unwrap());
    assert_eq!(done["ok"], true);
    let branched = done["conversation_id"].as_str().unwrap().to_owned();
    assert_ne!(branched, id);

    // It is the conversation shown, and its entry says what it is.
    let ai = state(&shell.handle).1;
    assert_eq!(conversation_id(&ai), branched);
    let entries = ai["workspace"]["conversations"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    let entry = entries
        .iter()
        .find(|entry| entry["id"] == branched.as_str())
        .unwrap();
    assert_eq!(entry["title"], "내가 붙인 제목");
    assert_eq!(entry["project_id"], project);
    assert_eq!(entry["provider"], "openai-codex");
    assert_eq!(entry["model"], "fixture-echo");
    assert_eq!(entry["runtime"], "v1");
    assert_eq!(
        entry["branched_from"],
        json!({"id": id, "title": "내가 붙인 제목"})
    );
    let source = entries
        .iter()
        .find(|entry| entry["id"] == id.as_str())
        .unwrap();
    assert!(source.get("branched_from").is_none());
    assert_eq!(ai["session"]["id"], branched.as_str());
    assert_eq!(ai["session"]["status"], "idle");

    // The rows: the prefix, then the branch row. The source is as
    // it was.
    let new_rows = all_rows(&shell, &branched);
    assert_eq!(new_rows.last().unwrap()["role"], "session-branch");
    assert_eq!(
        new_rows.last().unwrap()["parentSession"],
        json!({"id": id, "title": "내가 붙인 제목"})
    );
    let new = std::fs::read(session_dir(&shell, &branched).join("messages.jsonl")).unwrap();
    let end = first["id"].as_u64().unwrap() as usize;
    assert_eq!(new[..end], old[..end]);
    assert_eq!(user_rows(&new_rows).len(), 1);
    assert_eq!(
        std::fs::read(session_dir(&shell, &id).join("messages.jsonl")).unwrap(),
        old
    );
    // The title the source has now is the one the new session
    // records.
    assert_eq!(
        stored_session(&shell, &branched)["branched_from"],
        json!({"id": id, "title": "내가 붙인 제목"})
    );
    assert_eq!(
        stored_session(&shell, &branched)["transcript_revision"],
        Value::Null
    );

    // It goes on as a conversation of its own, with the instructions
    // of its project.
    said(&shell, "분기 뒤 질문");
    assert!(answer_of(&shell, &branched).contains("분기 뒤 질문"));
    assert!(answer_of(&shell, &branched).contains("표로 답한다"));
    assert_eq!(user_rows(&all_rows(&shell, &id)).len(), 2);

    // Reopened, the entry is still there with its mark.
    shell.handle.shutdown();
    let stored: Value = serde_json::from_slice(
        &ai_workspace::read_stored(&shell.profile.0.join(DATA_DIR_NAME))
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let entry = stored["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == branched.as_str())
        .unwrap();
    assert_eq!(
        entry["branched_from"],
        json!({"id": id, "title": "내가 붙인 제목"})
    );
}

#[test]
fn a_branch_is_refused_with_a_sentence_for_the_user_and_creates_nothing() {
    let shell = shell(Scenario::Echo);
    let ai = said(&shell, "첫 질문");
    let id = conversation_id(&ai);
    let rows = all_rows(&shell, &id);
    let user = user_rows(&rows)[0]["id"].clone();
    let folders = session_folders(&shell);

    assert_eq!(
        refused(branch_command(&shell, &id, &user)),
        "답변에서만 분기할 수 있습니다."
    );
    assert_eq!(
        refused(branch_command(&shell, &id, &json!(3))),
        "분기할 답변을 찾을 수 없습니다. 대화를 다시 불러온 뒤 시도해 주세요."
    );
    assert_eq!(
        refused(branch_command(&shell, "nobody", &user)),
        "대화를 찾을 수 없습니다."
    );
    assert_eq!(session_folders(&shell), folders);
    let ai = state(&shell.handle).1;
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        1
    );
    assert_eq!(conversation_id(&ai), id);
    shell.handle.shutdown();

    // A conversation of the old structure is not one to branch.
    let old_shell = shell_in(TestProfile::new(), false, Some(Scenario::Tools));
    send(
        &old_shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let old_id = conversation_id(&state(&old_shell.handle).1);
    assert!(!ask(&old_shell, PROMPT, false).unwrap().queued.unwrap());
    wait_until(&old_shell.handle, |ai| {
        ai["running"] == false && ai["messages"].as_array().is_some_and(|m| m.len() == 2)
    });
    old_shell.handle.shutdown();
    let handle = ShellCore::start_with_rt(&old_shell.profile.0, RtSetup::default()).unwrap();
    assert_eq!(
        rejected(send(
            &handle,
            json!({"type": "ai_session_branch", "conversation_id": old_id, "row_id": 0})
        )),
        RT_NOT_V1
    );
    handle.shutdown();
}

#[test]
fn the_limit_of_the_conversations_holds_for_a_branch_as_for_a_new_conversation() {
    let profile = TestProfile::new();
    let data = profile.0.join(DATA_DIR_NAME);
    let mut workspace = ai_workspace::load(&data).unwrap();
    for _ in 0..ai_workspace::MAX_CONVERSATIONS - 1 {
        let id = workspace
            .create_conversation(None, "openai-codex", "fixture-echo")
            .unwrap();
        let conversation = workspace.conversations.last_mut().unwrap();
        conversation.runtime = Some("v1".into());
        conversation.session_dir = Some(format!("2026-01-01_{id}"));
    }
    workspace.active_id = None;
    ai_workspace::save(&data, &workspace).unwrap();
    let shell = shell_in(profile, true, Some(Scenario::Echo));
    let ai = said(&shell, "첫 질문");
    let id = conversation_id(&ai);
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        ai_workspace::MAX_CONVERSATIONS
    );
    let first = assistant_rows(&all_rows(&shell, &id))[0]["id"].clone();
    let folders = session_folders(&shell);
    assert_eq!(
        refused(branch_command(&shell, &id, &first)),
        format!(
            "대화 상한({})을 넘었습니다.",
            ai_workspace::MAX_CONVERSATIONS
        )
    );
    assert_eq!(session_folders(&shell), folders);
    assert_eq!(conversation_id(&state(&shell.handle).1), id);
    shell.handle.shutdown();
}

#[test]
fn a_workspace_that_cannot_be_saved_leaves_no_session_folder_and_no_conversation() {
    let shell = shell(Scenario::Echo);
    let ai = said(&shell, "첫 질문");
    let id = conversation_id(&ai);
    let first = assistant_rows(&all_rows(&shell, &id))[0]["id"].clone();
    let folders = session_folders(&shell);
    let file = shell.profile.0.join("naru/ai/workspace.json");
    let saved = std::fs::read(&file).unwrap();
    // A folder in the place of the file: the save cannot replace it.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();

    let message = refused(branch_command(&shell, &id, &first));
    assert!(!message.is_empty());
    assert_eq!(session_folders(&shell), folders);
    let ai = state(&shell.handle).1;
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        1
    );
    assert_eq!(conversation_id(&ai), id);

    // Once the file is back, the same branch works.
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, saved).unwrap();
    let done = fields(branch_command(&shell, &id, &first).unwrap());
    assert_eq!(done["ok"], true);
    assert_eq!(session_folders(&shell).len(), folders.len() + 1);
    shell.handle.shutdown();
}

#[test]
fn going_on_is_refused_unless_the_session_ended_by_an_error_or_a_stop() {
    let shell = shell(Scenario::Echo);
    let ai = said(&shell, "첫 질문");
    let id = conversation_id(&ai);
    assert_eq!(
        refused(send_outcome(
            &shell.handle,
            json!({"type": "ai_session_continue", "conversation_id": id})
        )),
        RT_NOT_RETRYABLE
    );
    shell.handle.shutdown();
}

#[test]
fn with_the_switch_off_a_new_conversation_is_one_of_the_old_structure() {
    // A scripted model is configured, but nothing asks for it.
    let shell = shell_in(TestProfile::new(), false, Some(Scenario::Tools));
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let (_, ai) = state(&shell.handle);
    let summary = ai["workspace"]["conversations"][0].as_object().unwrap();
    assert!(!summary.contains_key("runtime"));
    assert!(!ai.as_object().unwrap().contains_key("session"));

    assert!(!ask(&shell, PROMPT, false).unwrap().queued.unwrap());
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["running"] == false && ai["messages"].as_array().is_some_and(|m| m.len() == 2)
    });
    // The echo of the chat fixture, stored as messages.
    assert_eq!(ai["messages"][1]["text"], PROMPT);
    assert!(!ai.as_object().unwrap().contains_key("session"));
    shell.handle.shutdown();
    let stored: Value = serde_json::from_slice(
        &ai_workspace::read_stored(&shell.profile.0.join(DATA_DIR_NAME))
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let conversation = stored["conversations"][0].as_object().unwrap();
    assert!(!conversation.contains_key("runtime"));
    assert!(!conversation.contains_key("session_dir"));
    assert_eq!(
        stored["conversations"][0]["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(!shell.profile.0.join("naru/ai/sessions").exists());
    // The commands of a session name a conversation of the new runtime.
    let handle = ShellCore::start_with_rt(&shell.profile.0, RtSetup::default()).unwrap();
    let id = stored["conversations"][0]["id"].as_str().unwrap();
    assert_eq!(
        rejected(send(
            &handle,
            json!({"type": "ai_session_rows", "conversation_id": id})
        )),
        RT_NOT_V1
    );
    assert_eq!(
        rejected(send(
            &handle,
            json!({"type": "ai_session_edit_message", "conversation_id": id,
                "row_id": 0, "text": "고침"})
        )),
        RT_NOT_V1
    );
}

#[test]
fn with_the_switch_on_a_message_starts_a_run_whose_rows_and_state_can_be_read() {
    let shell = shell(Scenario::Tools);
    // The first message opens a conversation of the new runtime.
    let done = ask(&shell, PROMPT, false).unwrap();
    assert_eq!(done.queued, Some(false));
    let ai = session_is(&shell, "idle");
    let id = conversation_id(&ai);
    let summary = &ai["workspace"]["conversations"][0];
    assert_eq!(summary["runtime"], "v1");
    assert_eq!(summary["title"], PROMPT);
    assert_eq!(summary["model"], "fixture-echo");
    // Its messages are rows, not `ai.messages`.
    assert_eq!(ai["messages"], json!([]));
    assert_eq!(ai["running"], false);
    assert_eq!(ai["error"], "");
    let session = &ai["session"];
    assert_eq!(session["id"], id.as_str());
    assert_eq!(session["permission_mode"], "guard");
    assert_eq!(session["run_id"], Value::Null);
    assert_eq!(session["live"], Value::Null);
    assert_eq!(session["todos"], json!([]));
    assert_eq!(session["queued"], json!([]));
    assert_eq!(session["steering"], json!([]));
    assert_eq!(session["retry"], Value::Null);
    assert_eq!(session["error"], Value::Null);

    let rows = all_rows(&shell, &id);
    assert_eq!(session["last_row_id"], rows.last().unwrap()["id"]);
    assert!(rows.iter().all(|row| row["id"].is_u64()));
    assert!(rows
        .iter()
        .all(|row| row["role"] != "system" && row.get("providerData").is_none()));
    assert_eq!(rows[0]["role"], "turn-lifecycle");
    assert_eq!(rows[0]["event"], "start");
    assert!(rows[0]["turnId"].is_string());
    assert_eq!(rows[1]["role"], "user");
    assert_eq!(
        rows[1]["content"],
        json!([{"type": "text", "text": PROMPT}])
    );
    let tools: Vec<&str> = rows
        .iter()
        .filter(|row| row["role"] == "toolResult" && row["isError"] == false)
        .map(|row| row["toolName"].as_str().unwrap())
        .collect();
    assert_eq!(
        tools,
        [
            "write_todos",
            "write_file",
            "read_file",
            "get_time",
            "write_todos"
        ]
    );
    let written = rows
        .iter()
        .find(|row| row["toolName"] == "write_file")
        .unwrap();
    assert_eq!(written["details"]["diff"]["path"], NOTE_PATH);
    assert_eq!(written["details"]["diff"]["added"], 3);
    let answer = rows
        .iter()
        .rev()
        .find(|row| row["role"] == "assistant")
        .unwrap();
    assert_eq!(
        answer["content"],
        json!([{"type": "text", "text": TOOLS_ANSWER, "phase": "final_answer"}])
    );
    assert_eq!(rows.last().unwrap()["event"], "end");
    assert_eq!(rows.last().unwrap()["status"], "idle");
    assert!(rows.iter().any(|row| row["event"] == "final-started"));

    // Rows are handed out in pages after the last one a screen has.
    let first = rows_page(&shell, &id, Value::Null, 3);
    assert_eq!(first.0, rows[..3]);
    assert!(first.1);
    let rest = rows_page(&shell, &id, rows[2]["id"].clone(), 500);
    assert_eq!(rest.0, rows[3..]);
    assert!(!rest.1);
    let none = rows_page(&shell, &id, rows.last().unwrap()["id"].clone(), 500);
    assert!(none.0.is_empty() && !none.1);
    // One row in full, by its id.
    let row = fields(
        send_outcome(
            &shell.handle,
            json!({"type": "ai_session_row", "conversation_id": id, "id": rows[1]["id"]}),
        )
        .unwrap(),
    );
    assert_eq!(row["ok"], true);
    assert_eq!(row["row"], rows[1]);
    assert_eq!(
        refused(send_outcome(
            &shell.handle,
            json!({"type": "ai_session_row", "conversation_id": id, "id": 1}),
        )),
        RT_ROW_GONE
    );

    // The session folder holds the transcript and what the run wrote.
    let dir = session_dir(&shell, &id);
    assert_eq!(
        std::fs::read_to_string(dir.join(NOTE_PATH)).unwrap(),
        NOTE_CONTENT
    );
    assert!(dir.join("messages.jsonl").is_file());
    assert!(dir.join("session.json").is_file());
    let file = shell.handle.session_file(&id, NOTE_PATH).unwrap();
    assert_eq!(file.bytes, NOTE_CONTENT.as_bytes());
    assert_eq!(file.image_mime, None);
    assert_eq!(file.name, "note.txt");

    // The workspace names the runtime and the folder, and no message.
    shell.handle.shutdown();
    let stored: Value = serde_json::from_slice(
        &ai_workspace::read_stored(&shell.profile.0.join(DATA_DIR_NAME))
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let conversation = &stored["conversations"][0];
    assert_eq!(conversation["runtime"], "v1");
    assert_eq!(
        conversation["session_dir"],
        dir.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(conversation["messages"], json!([]));
}

#[test]
fn a_message_sent_while_a_run_goes_on_waits_or_steers_and_a_cancel_interrupts() {
    let shell = shell(Scenario::Slow);
    // The model never gets past the first pause of its answer.
    shell.clock.hold_sleeps();
    assert_eq!(
        ask(&shell, "천천히 답해 줘", false).unwrap().queued,
        Some(false)
    );
    shell.clock.wait_sleeping();
    let ai = session_is(&shell, "running");
    let id = conversation_id(&ai);
    assert!(ai["session"]["run_id"].is_string());
    assert_eq!(ai["session"]["live"]["parts"][0]["type"], "text");
    assert!(ai["session"]["live"]["timestamp"].is_i64());
    // `ai.running` is the old structure's: the user may go elsewhere.
    assert_eq!(ai["running"], false);

    // Enter sends to the queue, Ctrl+Enter steers.
    assert_eq!(
        ask(&shell, "이것도 해 줘", false).unwrap().queued,
        Some(true)
    );
    assert_eq!(
        ask(&shell, "방향을 바꿔 줘", true).unwrap().queued,
        Some(true)
    );
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["session"]["steering"]
            .as_array()
            .is_some_and(|s| s.len() == 1)
    });
    let session = &ai["session"];
    assert_eq!(session["queued"][0]["text"], "이것도 해 줘");
    assert!(session["queued"][0]["timestamp"].is_i64());
    assert_eq!(session["steering"][0]["text"], "방향을 바꿔 줘");
    assert_eq!(session["steering"][0]["state"], "pending");
    assert!(session["steering"][0]["id"].is_string());
    assert_eq!(
        session["steering"][0]["after"],
        json!({"timestamp": session["live"]["timestamp"], "contentIndex": 0})
    );
    // Nothing of it went to the global queue of the old structure.
    assert_eq!(ai["queue"]["items"], json!([]));
    // The mode of a session changes only while it is idle.
    assert_eq!(
        rejected(send(
            &shell.handle,
            json!({"type": "ai_session_set", "conversation_id": id,
                "permission_mode": "read-only"})
        )),
        "진행 중인 응답을 먼저 마치거나 중지하세요."
    );
    assert_eq!(
        rejected(send(
            &shell.handle,
            json!({"type": "ai_session_continue", "conversation_id": id})
        )),
        RT_NOT_RETRYABLE
    );

    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    let ai = session_is(&shell, "interrupted");
    assert_eq!(ai["session"]["live"], Value::Null);
    assert_eq!(ai["session"]["run_id"], Value::Null);
    // What waited is still stored.
    assert_eq!(ai["session"]["queued"].as_array().unwrap().len(), 1);
    assert_eq!(ai["session"]["steering"].as_array().unwrap().len(), 1);
    let rows = all_rows(&shell, &id);
    let stopped = rows.iter().find(|row| row["role"] == "assistant").unwrap();
    assert_eq!(stopped["stopReason"], "aborted");
    assert_eq!(rows.last().unwrap()["status"], "interrupted");
    // A cancel with nothing running changes nothing.
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();

    // Now the mode can change.
    send(
        &shell.handle,
        json!({"type": "ai_session_set", "conversation_id": id,
            "permission_mode": "read-only"}),
    )
    .unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["session"]["permission_mode"] == "read-only"
    });
    assert_eq!(ai["session"]["status"], "interrupted");
    assert!(send(
        &shell.handle,
        json!({"type": "ai_session_set", "conversation_id": id,
            "permission_mode": "everything"})
    )
    .is_err());

    // Going on sends what waited, all of it together.
    send(
        &shell.handle,
        json!({"type": "ai_session_continue", "conversation_id": id}),
    )
    .unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "running"
            && ai["session"]["queued"] == json!([])
            && ai["session"]["steering"] == json!([])
    });
    assert!(ai["session"]["run_id"].is_string());
    let rows = all_rows(&shell, &id);
    let sent: Vec<String> = rows
        .iter()
        .filter(|row| row["role"] == "user")
        .map(|row| row["content"][0]["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(sent, ["천천히 답해 줘", "방향을 바꿔 줘", "이것도 해 줘"]);
    let steering = rows.iter().find(|row| row["role"] == "steering").unwrap();
    assert!(steering["steeringId"].is_string());
    assert_eq!(steering["content"], "방향을 바꿔 줘");
    shell.handle.shutdown();
}

#[test]
fn a_run_that_fails_is_errored_and_can_be_tried_again() {
    let shell = shell(Scenario::Fail);
    ask(&shell, PROMPT, false).unwrap();
    let ai = session_is(&shell, "errored");
    let id = conversation_id(&ai);
    assert_eq!(ai["session"]["error"], FAILURE);
    assert_eq!(ai["session"]["retry"], Value::Null);
    // The error of a session is not the error of a command.
    assert_eq!(ai["error"], "");
    let rows = all_rows(&shell, &id);
    // The first try and three retries.
    assert_eq!(
        rows.iter()
            .filter(|row| row["stopReason"] == "error")
            .count(),
        4
    );
    assert_eq!(rows.last().unwrap()["status"], "errored");

    send(
        &shell.handle,
        json!({"type": "ai_session_continue", "conversation_id": id}),
    )
    .unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "errored"
            && ai["session"]["last_row_id"] != rows.last().unwrap()["id"]
    });
    assert_eq!(ai["session"]["error"], FAILURE);
    let again = all_rows(&shell, &id);
    assert_eq!(
        again
            .iter()
            .filter(|row| row["stopReason"] == "error")
            .count(),
        8
    );
    // No second user message: the same question was asked again.
    assert_eq!(again.iter().filter(|row| row["role"] == "user").count(), 1);
}

#[test]
fn claude_refuses_unknown_and_non_text_attachments_before_creating_a_session() {
    let shell = shell(Scenario::Echo);
    let gif_picture = id_of(&uploaded(&shell, "anim.gif", "image/gif", &samples::gif(2, 2)));
    let valid_png = crate::ai::claude_image::encode_clean_png_rgba8(2, 2, &[0xABu8; 16])
        .unwrap()
        .as_slice()
        .to_vec();
    send(
        &shell.handle,
        json!({"type": "ai_select", "provider": "claude-code", "model": "fixture-echo"}),
    )
    .unwrap();
    let send_file = |id: &str| {
        send_outcome(
            &shell.handle,
            json!({"type": "ai_send", "provider": "claude-code", "model": "fixture-echo",
                "prompt": PROMPT, "attachments": [{"type":"file", "id":id}]}),
        )
    };
    assert_eq!(refused(send_file("unused")), RT_FILE_GONE);
    assert_eq!(
        refused(send_file(&gif_picture)),
        crate::ai::claude_image::ClaudeImageError::UnsupportedFormat.user_message()
    );
    assert_eq!(
        refused(upload(&shell, "anim2.gif", "image/gif", false, &samples::gif(2, 2))),
        crate::ai::claude_image::ClaudeImageError::UnsupportedFormat.user_message()
    );
    // 유효한 PNG는 4장까지 스테이징·전송 준비를 통과하고 5장은 거부되어야 함.
    let mut five_ids = Vec::new();
    for idx in 0..5 {
        five_ids.push(id_of(&uploaded(
            &shell,
            &format!("img-{idx}.png"),
            "image/png",
            &valid_png,
        )));
    }
    let five_attachments: Vec<_> = five_ids
        .iter()
        .map(|id| json!({"type": "file", "id": id}))
        .collect();
    assert_eq!(
        refused(send_outcome(
            &shell.handle,
            json!({"type": "ai_send", "provider": "claude-code", "model": "fixture-echo",
                "prompt": PROMPT, "attachments": five_attachments}),
        )),
        crate::ai::claude_image::ClaudeImageError::TooManyImages.user_message()
    );
    assert!(refused(upload(
        &shell,
        "large.txt",
        "text/plain",
        false,
        &vec![b'a'; file_attach::MAX_TEXT_FILE_BYTES + 1],
    ))
    .contains("1MB"));
    assert!(
        refused(upload(&shell, "pasted.txt", "text/plain", true, b"pasted"))
            .contains("글·코드 파일")
    );
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["workspace"]["conversations"], json!([]));
    assert!(!shell.profile.0.join("naru/ai/sessions").exists());
}

#[test]
fn claude_sends_a_selected_text_file_inline_without_tools_or_user_text() {
    let shell = shell(Scenario::Echo);
    send(
        &shell.handle,
        json!({"type": "ai_select", "provider": "claude-code", "model": "fixture-echo"}),
    )
    .unwrap();
    let body = "첨부에서 온 본문";
    let file = id_of(&uploaded(&shell, "memo.txt", "text/plain", body.as_bytes()));
    send(
        &shell.handle,
        json!({"type": "ai_send", "provider": "claude-code", "model": "fixture-echo",
            "prompt": "", "attachments": [{"type":"file", "id":file}]}),
    )
    .unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle" && ai["session"]["last_row_id"].is_u64()
    });
    let id = conversation_id(&ai);
    let rows = all_rows(&shell, &id);
    let meta = rows
        .iter()
        .find(|row| row["role"] == "user-message-metadata")
        .unwrap();
    assert_eq!(meta["attachments"][0]["name"], "memo.txt");
    assert!(!meta.to_string().contains(body));
    let answer = rows.iter().find(|row| row["role"] == "assistant").unwrap();
    let text = answer["content"][0]["text"].as_str().unwrap();
    assert!(text.contains(body), "{text}");
    assert!(!text.contains("./attachments/"), "{text}");
    assert!(text.trim_end().ends_with("- tools:"), "{text}");
    assert_eq!(ai["workspace"]["conversations"][0]["title"], "새 대화");
}

#[test]
fn claude_accepts_a_picked_tab_only_in_the_ordinary_side_panel_conversation() {
    use crate::agent_rt::browser::fake::FakeEngine;

    let shell = shell(Scenario::Echo);
    let engine = FakeEngine::new();
    engine.add_tab("T1", "https://example.com/article", "고른 탭", false);
    shell.handle.attach_browser_engine(Arc::new(engine));
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let original = session_is(&shell, "idle");
    assert_eq!(original["provider"], "openai-codex");
    let id = conversation_id(&original);
    send(
        &shell.handle,
        json!({"type": "ai_select", "provider": "claude-code", "model": "fixture-echo"}),
    )
    .unwrap();
    let mut command = json!({
        "type": "ai_side_chat_send", "parent_id": id, "conversation_id": id,
        "prompt": "고른 탭을 봐 줘",
        "attachments": [{"type": "tab", "target_id": "T1", "current": false,
            "name": "고른 탭", "url": "https://example.com/article"}]
    });
    let try_send = |command| send_outcome(&shell.handle, command);
    assert!(refused(try_send(command.clone())).contains("탭을 다시 선택"));
    command["expected_provider"] = json!("openai-codex");
    assert!(refused(try_send(command.clone())).contains("공급자가 바뀌었습니다"));
    command["expected_provider"] = json!("claude-code");
    let mut side_chat = command.clone();
    side_chat["conversation_id"] = Value::Null;
    assert_eq!(refused(try_send(side_chat)), RT_CLAUDE_CHAT_ONLY);

    assert_eq!(fields(try_send(command).unwrap())["conversation_id"], id);
    // The echo fixture has no scoped browser transport. This test verifies
    // delivery to the ordinary conversation and persistence of the attachment.
    wait_until(&shell.handle, |ai| ai["session"]["last_row_id"].is_u64());
    let rows = all_rows(&shell, &id);
    assert_eq!(rows.iter().filter(|row| row["role"] == "user").count(), 1);
    let attachment = &rows
        .iter()
        .find(|row| row["role"] == "user-message-metadata")
        .unwrap()["attachments"][0];
    assert_eq!(attachment["targetId"], "T1");
    assert_ne!(attachment["current"], true);
}

#[test]
fn a_new_runtime_conversation_keeps_its_attachment_and_title_contract() {
    let shell = shell(Scenario::Edit);
    // An upload makes no conversation and is no part of
    // `ai.context`: it waits for the message it is sent with.
    shell
        .handle
        .attach_file("memo.txt", "text/plain", b"attached text".to_vec())
        .unwrap();
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["workspace"]["conversations"], json!([]));
    assert_eq!(ai["context"], json!([]));

    // A new conversation by command is one of the new runtime too,
    // whatever provider is selected; the choice counts when a
    // message is sent.
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let (_, ai) = state(&shell.handle);
    let id = conversation_id(&ai);
    assert_eq!(ai["workspace"]["conversations"][0]["runtime"], "v1");
    assert_eq!(ai["workspace"]["conversations"][0]["title"], "새 대화");
    assert_eq!(ai["session"]["status"], "idle");
    assert_eq!(ai["session"]["last_row_id"], Value::Null);
    assert!(session_dir(&shell, &id).join("artifacts").is_dir());
    // The old structure's own commands say no.
    assert_eq!(
        rejected(send(
            &shell.handle,
            json!({"type": "ai_clear_conversation"})
        )),
        RT_NO_CLEAR
    );
    assert_eq!(refused(ask(&shell, "  ", false)), RT_EMPTY_MESSAGE);

    // The edit scenario: the note does not exist, so the edit fails
    // and the model answers all the same.
    ask(&shell, "첫   질문은\n제목이 된다", false).unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle" && ai["session"]["last_row_id"].is_u64()
    });
    assert_eq!(
        ai["workspace"]["conversations"][0]["title"],
        "첫 질문은 제목이 된다"
    );
    let rows = all_rows(&shell, &id);
    let result = rows.iter().find(|row| row["role"] == "toolResult").unwrap();
    assert_eq!(result["toolName"], "edit_file");
    assert_eq!(result["isError"], true);
    let answer = rows
        .iter()
        .rev()
        .find(|row| row["role"] == "assistant")
        .unwrap();
    assert_eq!(answer["content"][0]["text"], EDIT_ANSWER);
    // A second message keeps the title.
    ask(&shell, "둘째 질문", false).unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle"
            && ai["session"]["last_row_id"] != rows.last().unwrap()["id"]
    });
    assert_eq!(
        ai["workspace"]["conversations"][0]["title"],
        "첫 질문은 제목이 된다"
    );
}

#[test]
fn claude_text_chat_can_resume_without_exposing_tools_to_the_provider() {
    // Even a fixture that insists on issuing a tool call cannot dispatch it.
    let shell = shell(Scenario::Edit);
    send(
        &shell.handle,
        json!({"type":"ai_select","provider":"claude-code","model":"fixture-echo"}),
    )
    .unwrap();
    send(&shell.handle, json!({"type":"ai_send","provider":"claude-code","model":"fixture-echo","prompt":"첫 질문"})).unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle" && ai["session"]["last_row_id"].is_u64()
    });
    let id = conversation_id(&ai);
    let rows = all_rows(&shell, &id);
    assert!(rows.iter().all(|row| row["toolsAdded"].is_null()));
    assert!(rows.iter().any(|row| row["role"] == "toolResult"
        && row["isError"] == true
        && row["content"]
            .to_string()
            .contains("Tool edit_file not found")));
    assert!(rows
        .iter()
        .any(|row| row["role"] == "assistant" && row["content"][0]["text"] == EDIT_ANSWER));
    assert_eq!(
        stored_session(&shell, &id)["model"]["provider"],
        "claude-code"
    );
    let Shell {
        profile,
        handle,
        clock,
    } = shell;
    handle.shutdown();
    let handle =
        ShellCore::start_with_rt(&profile.0, setup(true, Some(Scenario::Echo), &clock)).unwrap();
    handle.prepare_session_message(&id, WAIT).unwrap();
    let (_, ai) = state(&handle);
    assert_eq!(ai["providers"][1]["connected"], true);
    assert_ne!(ai["providers"][0]["connected"], true);
    send(
        &handle,
        json!({"type":"ai_session_send_message", "conversation_id":id, "text":"이어지는 질문"}),
    )
    .unwrap();
    let shell = Shell {
        profile,
        handle,
        clock,
    };
    wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle"
            && ai["session"]["last_row_id"].as_u64() > rows.last().unwrap()["id"].as_u64()
    });
    let resumed = all_rows(&shell, &id);
    assert_eq!(user_rows(&resumed).len(), 2);
    assert_eq!(
        user_rows(&resumed)[1]["content"][0]["text"],
        "이어지는 질문"
    );
}

#[test]
fn claude_provider_switch_preserves_in_flight_and_queued_requests() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    ask(&shell, "진행 중인 질문", false).unwrap();
    shell.clock.wait_sleeping();
    let id = conversation_id(&session_is(&shell, "running"));
    let change = || {
        send_outcome(
            &shell.handle,
            json!({
                "type": "ai_select", "provider": "claude-code", "model": "fixture-echo"
            }),
        )
    };
    assert!(change().is_err());
    ask(&shell, "다음 질문", false).unwrap();
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    let ai = session_is(&shell, "interrupted");
    assert_eq!(ai["session"]["queued"].as_array().unwrap().len(), 1);
    assert!(change().is_err());
    assert_eq!(
        stored_session(&shell, &id)["model"]["provider"],
        "openai-codex"
    );
    assert_eq!(state(&shell.handle).1["provider"], "openai-codex");
}

#[test]
fn deleting_or_archiving_a_conversation_ends_its_run_and_deleting_removes_the_folder() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    // One conversation that is idle, one that is running.
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let idle = conversation_id(&state(&shell.handle).1);
    let idle_dir = session_dir(&shell, &idle);
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    ask(&shell, "천천히", false).unwrap();
    shell.clock.wait_sleeping();
    let ai = session_is(&shell, "running");
    let running = conversation_id(&ai);
    let running_dir = session_dir(&shell, &running);
    assert_ne!(idle, running);

    // Archiving aborts the run; the folder stays.
    send(
        &shell.handle,
        json!({"type": "ai_archive_conversation", "id": running, "archived": true}),
    )
    .unwrap();
    send(
        &shell.handle,
        json!({"type": "ai_archive_conversation", "id": running, "archived": false}),
    )
    .unwrap();
    send(
        &shell.handle,
        json!({"type": "ai_select_conversation", "id": running}),
    )
    .unwrap();
    let ai = session_is(&shell, "aborted");
    assert_eq!(conversation_id(&ai), running);
    assert!(running_dir.is_dir());

    // A run that is going on again is aborted by the deletion, and
    // the folder goes with the conversation.
    ask(&shell, "다시 천천히", false).unwrap();
    session_is(&shell, "running");
    send(
        &shell.handle,
        json!({"type": "ai_delete_conversation", "id": running}),
    )
    .unwrap();
    let started = Instant::now();
    while running_dir.exists() {
        assert!(
            started.elapsed() < WAIT,
            "the session folder was not deleted"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let (_, ai) = state(&shell.handle);
    assert_eq!(
        ai["workspace"]["conversations"].as_array().unwrap().len(),
        1
    );
    assert!(!ai.as_object().unwrap().contains_key("session"));

    send(
        &shell.handle,
        json!({"type": "ai_delete_conversation", "id": idle}),
    )
    .unwrap();
    assert!(!idle_dir.exists());
    assert!(shell.profile.0.join("naru/ai/sessions").is_dir());
    assert_eq!(
        state(&shell.handle).1["workspace"]["conversations"],
        json!([])
    );
}

#[cfg(windows)]
#[test]
fn ordinary_only_delete_reports_partial_cleanup_and_preserves_the_selected_conversation() {
    use std::os::windows::fs::OpenOptionsExt;

    let shell = shell(Scenario::Echo);
    let target = conversation_id(&said(&shell, "지울 대화"));
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let selected = conversation_id(&said(&shell, "계속 열어 둘 대화"));
    let records = all_rows(&shell, &selected);
    send(
        &shell.handle,
        json!({"type": "ai_archive_conversation", "id": target, "archived": true}),
    )
    .unwrap();

    let locked_path = session_dir(&shell, &target).join("locked.txt");
    std::fs::write(&locked_path, "다른 프로그램이 열고 있는 파일").unwrap();
    let locked = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked_path)
        .unwrap();
    let error = rejected(send(
        &shell.handle,
        json!({"type": "ai_delete_conversation", "id": target, "ordinary_only": true}),
    ));
    assert!(error.contains("대화는 지웠지만 세션 폴더를 지우지 못했습니다"));
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["error"], error);
    assert_eq!(conversation_id(&ai), selected);
    let remaining = ai["workspace"]["conversations"].as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["id"], selected);
    assert_eq!(all_rows(&shell, &selected), records);
    assert!(locked_path.exists());
    drop(locked);
}

#[test]
fn a_restart_keeps_the_rows_and_a_session_left_running_is_interrupted() {
    let first = shell(Scenario::Tools);
    ask(&first, PROMPT, false).unwrap();
    let ai = session_is(&first, "idle");
    let id = conversation_id(&ai);
    let rows = all_rows(&first, &id);
    let last_row_id = ai["session"]["last_row_id"].clone();
    first.handle.shutdown();
    let Shell { profile, .. } = first;

    // Opened again without the switch: the conversation is still one
    // of the new runtime and has everything it had.
    let second = shell_in(profile, false, Some(Scenario::Slow));
    let ai = session_is(&second, "idle");
    assert_eq!(conversation_id(&ai), id);
    assert_eq!(ai["workspace"]["conversations"][0]["runtime"], "v1");
    assert_eq!(ai["session"]["last_row_id"], last_row_id);
    assert_eq!(all_rows(&second, &id), rows);
    // A conversation made now is one of the old structure.
    send(
        &second.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let (_, ai) = state(&second.handle);
    assert!(ai["workspace"]["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|conversation| conversation.get("runtime").is_none()));
    assert!(!ai.as_object().unwrap().contains_key("session"));
    send(
        &second.handle,
        json!({"type": "ai_select_conversation", "id": id}),
    )
    .unwrap();

    // With the setting that takes a run up again turned off, a run
    // that is going on when the application closes is stopped as a
    // stop by the user would stop it.
    send(
        &second.handle,
        json!({"type": "ai_permission_settings_set", "resume_after_restart": false}),
    )
    .unwrap();
    second.clock.hold_sleeps();
    ask(&second, "천천히", false).unwrap();
    second.clock.wait_sleeping();
    session_is(&second, "running");
    second.handle.shutdown();
    let dir = session_dir(&second, &id);
    let read = |dir: &Path| -> Value {
        serde_json::from_slice(&std::fs::read(dir.join("session.json")).unwrap()).unwrap()
    };
    assert_eq!(read(&dir)["status"], "interrupted");
    // The application died instead: the session row says `running`.
    let mut record = read(&dir);
    record["status"] = json!("running");
    std::fs::write(dir.join("session.json"), record.to_string()).unwrap();
    let Shell { profile, .. } = second;

    let third = shell_in(profile, true, Some(Scenario::Tools));
    let ai = session_is(&third, "interrupted");
    assert_eq!(conversation_id(&ai), id);
    assert_eq!(read(&dir)["status"], "interrupted");
    let after = all_rows(&third, &id);
    assert_eq!(after[..rows.len()], rows[..]);
    assert!(after.len() > rows.len());
}

#[test]
fn a_run_that_was_going_on_at_the_close_goes_on_at_the_next_start() {
    let first = shell(Scenario::Tools);
    ask(&first, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&first, "idle"));
    first.handle.shutdown();
    let Shell { profile, .. } = first;

    let second = shell_in(profile, false, Some(Scenario::Slow));
    session_is(&second, "idle");
    second.clock.hold_sleeps();
    ask(&second, "천천히", false).unwrap();
    second.clock.wait_sleeping();
    session_is(&second, "running");
    second.handle.shutdown();
    let dir = session_dir(&second, &id);
    let read = |dir: &Path| -> Value {
        serde_json::from_slice(&std::fs::read(dir.join("session.json")).unwrap()).unwrap()
    };
    // The run was not ended: the next start finds it `running`.
    assert_eq!(read(&dir)["status"], "running");
    let Shell { profile, .. } = second;

    let third = shell_in(profile, true, Some(Scenario::Tools));
    session_is(&third, "idle");
    assert_eq!(read(&dir)["status"], "idle");
    assert_eq!(read(&dir)["resume_attempts"], 0);
    let rows = all_rows(&third, &id);
    // One line for the screen, in the turn that was open.
    let marks: Vec<&Value> = rows
        .iter()
        .filter(|row| row["role"] == "turn-lifecycle" && row["event"] == "restarted")
        .collect();
    assert_eq!(marks.len(), 1);
    assert!(rows.last().unwrap()["event"] == "end");
}
