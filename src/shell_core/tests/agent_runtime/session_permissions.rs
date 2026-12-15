use super::*;

#[test]
fn restored_claude_approval_returns_one_denial_to_its_own_turn() {
    use crate::agent_rt::transcript;
    let first = shell(Scenario::Edit);
    send(
        &first.handle,
        json!({"type":"ai_select","provider":"claude-code","model":"fixture-echo"}),
    )
    .unwrap();
    send(&first.handle, json!({"type":"ai_send","provider":"claude-code","model":"fixture-echo","prompt":"원래 질문"})).unwrap();
    let ai = wait_until(&first.handle, |ai| {
        ai["session"]["status"] == "idle" && ai["session"]["last_row_id"].is_u64()
    })
    .1;
    let id = conversation_id(&ai);
    let dir = session_dir(&first, &id);
    let mut record = stored_session(&first, &id);
    first.handle.shutdown();

    // Recreate the durable state immediately after a tool asked permission.
    let path = dir.join(transcript::FILE_NAME);
    let bytes = std::fs::read(&path).unwrap();
    let rows = transcript::scan(&bytes).rows;
    let (assistant, call) = rows
        .iter()
        .find_map(|row| match &row.row {
            transcript::Row::Assistant(msg) => transcript::tool_calls(&msg.content)
                .into_iter()
                .next()
                .map(|c| (row.id, c)),
            _ => None,
        })
        .unwrap();
    let end = rows
        .iter()
        .find(|row| matches!(&row.row, transcript::Row::ToolResult(_)))
        .unwrap()
        .id;
    std::fs::write(path, &bytes[..end as usize]).unwrap();
    record["status"] = json!("suspended");
    record["suspension"] = json!({"id":"saved-approval","kind":"approval","tool_call_id":call.id,
        "assistant_row":assistant,"created_at_ms":1,"pre_execution":true,
        "request":{"type":"tool","name":call.name,"args":call.arguments.to_string(),"title":"파일 변경"}});
    std::fs::write(
        dir.join("session.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let reopened = shell_in(first.profile, true, Some(Scenario::Edit));
    let asked = waiting(&reopened)["session"]["suspension"].clone();
    assert_eq!(asked["can_allow"], false);
    assert_eq!(asked["can_remember"], false);
    assert!(rejected(resolve(
        &reopened,
        &id,
        &asked,
        json!({"verdict":"allow","always":true})
    ))
    .contains("실행할 수 없습니다"));
    resolve(&reopened, &id, &asked, json!({"verdict":"deny"})).unwrap();
    session_is(&reopened, "idle");
    let done = tool_results(&reopened, &id);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].0, call.id);
    assert!(done[0].1 && done[0].2.contains("blocked by user"));
    assert_eq!(
        stored_session(&reopened, &id)["permission"],
        record["permission"]
    );
    assert_eq!(
        rejected(resolve(&reopened, &id, &asked, json!({"verdict":"deny"}))),
        RT_NOT_WAITING
    );
}

#[test]
fn a_session_that_waits_shows_its_question_asks_for_attention_and_goes_on_with_the_answer() {
    let (shell, outside) = shell_writing(TestProfile::new(), Scenario::PermWrite);
    // The switch is on: the screen is told the default mode.
    let (_, ai) = state(&shell.handle);
    assert_eq!(
        ai["agent_settings"],
        json!({"default_permission_mode": "guard", "follow_up_behavior": "queue",
            "default_thinking_level": null, "default_fast_mode": null,
            "resume_after_restart": true,
            "notify_needs_attention": true, "notify_task_completions": true,
            "notify_routine_completions": true, "completion_sound": true,
            "attach": attach_settings()})
    );
    assert_eq!(
        ai["tasks"]["attention"],
        json!({"approval": false, "run_id": null})
    );
    ask(&shell, "밖에 써 줘", false).unwrap();
    let ai = waiting(&shell);
    let id = conversation_id(&ai);
    // The files are named after the conversation and the message.
    let named = |conversation: &str, file: &str| {
        outside.join(format!("r4-{}-{file}.txt", &conversation[..8]))
    };
    let first = named(&id, "1-a");
    let asked = ai["session"]["suspension"].clone();
    assert_eq!(
        asked,
        json!({"id": asked["id"], "kind": "approval", "can_remember": true,
            "tool_call_id": "fx_perm-write_0", "created_at_ms": asked["created_at_ms"],
            "request": {"type": "file", "op": "write", "path": first.to_string_lossy()}})
    );
    assert_eq!(ai["session"]["permission_mode"], "guard");
    assert_eq!(ai["session"]["final_confirm"], false);
    assert!(ai["session"]["run_id"].is_string());
    // The badge and the notice of a waiting approval, for this
    // conversation: which one waits, with what, and the line of
    // its approval card.
    assert_eq!(
        ai["tasks"]["attention"],
        json!({"approval": true, "run_id": null,
            "conversation_id": id, "kind": "approval",
            "text": format!("쓰기 {}", first.display()),
            "session": {"conversation_id": id, "suspension_id": asked["id"],
                "kind": "approval"}})
    );
    // The task list is the list of the sessions: this one waits.
    assert_eq!(
        ai["tasks"]["items"],
        json!([{"conversation_id": id, "title": "밖에 써 줘", "status": "suspended",
            "updated_at_ms": ai["tasks"]["items"][0]["updated_at_ms"],
            "preview": "", "project_id": null, "routine": false,
            "unread": ai["tasks"]["items"][0]["updated_at_ms"].as_u64()
                > workspace_of(&shell).conversation(&id).unwrap().read_at,
            "provider": "openai-codex", "model": "fixture-echo"}])
    );
    assert!(!first.exists());
    // Nothing of a waiting session is changed, and only its own
    // question is answered.
    assert_eq!(
        rejected(send(
            &shell.handle,
            json!({"type": "ai_session_set", "conversation_id": id,
                "permission_mode": "full-access"}),
        )),
        "진행 중인 응답을 먼저 마치거나 중지하세요."
    );
    assert_eq!(
        rejected(send(
            &shell.handle,
            json!({"type": "ai_session_resolve", "conversation_id": id,
                "suspension_id": "other", "response": {"verdict": "allow"}}),
        )),
        RT_NOT_WAITING
    );
    assert_eq!(
        rejected(resolve(&shell, &id, &asked, json!({"verdict": "confirm"}))),
        RT_ANSWER_INVALID
    );
    assert_eq!(
        send(
            &shell.handle,
            json!({"type": "ai_session_resolve", "conversation_id": id,
                "suspension_id": asked["id"]}),
        ),
        Err(CommandError::BadCommand)
    );

    // Allowed for good: the second write of the same folder is not
    // asked about.
    resolve(
        &shell,
        &id,
        &asked,
        json!({"verdict": "allow", "always": true}),
    )
    .unwrap();
    let ai = session_is(&shell, "idle");
    assert_eq!(ai["session"]["suspension"], Value::Null);
    assert_eq!(
        ai["tasks"]["attention"],
        json!({"approval": false, "run_id": null})
    );
    assert!(first.is_file());
    assert!(named(&id, "1-b").is_file());
    let done = tool_results(&shell, &id);
    assert_eq!(done.len(), 2);
    assert!(done.iter().all(|(_, failed, _)| !failed));
    assert_eq!(
        rejected(resolve(&shell, &id, &asked, json!({"verdict": "allow"}))),
        RT_NOT_WAITING
    );

    // After a restart the folder is still allowed for this session.
    shell.handle.shutdown();
    let Shell { profile, .. } = shell;
    let (shell, outside) = shell_writing(profile, Scenario::PermWrite);
    let named = |conversation: &str, file: &str| {
        outside.join(format!("r4-{}-{file}.txt", &conversation[..8]))
    };
    session_is(&shell, "idle");
    ask(&shell, "또 써 줘", false).unwrap();
    wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle"
            && ai["session"]["last_row_id"] != Value::Null
            && named(&id, "2-b").is_file()
    });
    assert_eq!(tool_results(&shell, &id).len(), 4);
    // A new conversation asks again, and a refusal is a result the
    // model reads.
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    ask(&shell, "여기에도 써 줘", false).unwrap();
    let ai = waiting(&shell);
    let other = conversation_id(&ai);
    assert_ne!(other, id);
    let asked = ai["session"]["suspension"].clone();
    resolve(
        &shell,
        &other,
        &asked,
        json!({"verdict": "deny", "always": false}),
    )
    .unwrap();
    // The second write asks as well; this time the user stops.
    let ai = wait_until(&shell.handle, |ai| {
        ai["session"]["suspension"].is_object() && ai["session"]["suspension"]["id"] != asked["id"]
    })
    .1;
    assert_eq!(
        ai["session"]["suspension"]["tool_call_id"],
        "fx_perm-write_1"
    );
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    let ai = session_is(&shell, "interrupted");
    assert_eq!(ai["session"]["suspension"], Value::Null);
    assert_eq!(ai["tasks"]["attention"]["approval"], false);
    let done = tool_results(&shell, &other);
    assert_eq!(
        done[0].2,
        format!(
            "Permission denied: write access to {} is blocked by user",
            named(&other, "1-a").display()
        )
    );
    assert_eq!(done[1].2, "Approval expired or execution stopped.");
    assert!(!named(&other, "1-a").exists() && !named(&other, "1-b").exists());
}

#[test]
fn notification_settings_are_returned_by_commands_and_published_in_state() {
    let shell = shell(Scenario::Echo);
    let get = || {
        fields(send_outcome(&shell.handle, json!({"type": "ai_permission_settings_get"})).unwrap())
    };
    let keys = [
        "notify_needs_attention",
        "notify_task_completions",
        "notify_routine_completions",
        "completion_sound",
    ];
    let before = get();
    for key in keys {
        assert_eq!(before["settings"][key], true);
    }
    let written = fields(
        send_outcome(
            &shell.handle,
            json!({"type": "ai_permission_settings_set", "notify_needs_attention": false,
                "notify_task_completions": false, "notify_routine_completions": false,
                "completion_sound": false}),
        )
        .unwrap(),
    );
    assert_eq!(get()["settings"], written["settings"]);
    let (_, ai) = state(&shell.handle);
    for key in keys {
        assert_eq!(written["settings"][key], false);
        assert_eq!(ai["agent_settings"][key], false);
    }
}

#[test]
fn the_access_settings_are_read_and_changed_and_give_new_conversations_their_mode() {
    let shell = shell(Scenario::Tools);
    let get = || {
        fields(send_outcome(&shell.handle, json!({"type": "ai_permission_settings_get"})).unwrap())
    };
    assert_eq!(
        get()["settings"],
        json!({"default_permission_mode": "guard", "follow_up_behavior": "queue",
            "default_thinking_level": null, "default_fast_mode": null,
            "turn_token_budget": null,
            "routine_timezone": null,
            "resume_after_restart": true,
            "notify_needs_attention": true, "notify_task_completions": true,
            "notify_routine_completions": true, "completion_sound": true,
            "readable_roots": [], "writable_roots": [], "tool_rules": []})
    );
    let folder = shell.profile.0.join("자료");
    std::fs::create_dir_all(&folder).unwrap();
    let set = |patch: Value| {
        let mut command = json!({"type": "ai_permission_settings_set"});
        for (name, value) in patch.as_object().unwrap() {
            command[name] = value.clone();
        }
        send_outcome(&shell.handle, command)
    };
    let stored = fields(
        set(json!({"default_permission_mode": "full-access",
            "follow_up_behavior": "steer",
            "readable_roots": [folder.to_string_lossy()],
            "tool_rules": [{"pattern": "mcp__*", "action": "ask"},
                {"pattern": "write_file", "action": "allow"}]}))
        .unwrap(),
    );
    let expected = json!({"default_permission_mode": "full-access",
        "follow_up_behavior": "steer",
        "default_thinking_level": null, "default_fast_mode": null,
        "turn_token_budget": null,
        "routine_timezone": null,
        "resume_after_restart": true,
        "notify_needs_attention": true, "notify_task_completions": true,
        "notify_routine_completions": true, "completion_sound": true,
        "readable_roots": [folder.to_string_lossy()], "writable_roots": [],
        "tool_rules": [{"pattern": "mcp__*", "action": "ask"},
            {"pattern": "write_file", "action": "allow"}]});
    assert_eq!(stored["settings"], expected);
    assert_eq!(get()["settings"], expected);
    let budget = fields(set(json!({"turn_token_budget": 1000})).unwrap());
    assert_eq!(budget["settings"]["turn_token_budget"], 1000);
    assert_eq!(get()["settings"]["turn_token_budget"], 1000);
    set(json!({"turn_token_budget": null})).unwrap();
    assert_eq!(get()["settings"], expected);
    let (_, ai) = state(&shell.handle);
    assert_eq!(
        ai["agent_settings"],
        json!({"default_permission_mode": "full-access", "follow_up_behavior": "steer",
            "default_thinking_level": null, "default_fast_mode": null,
            "resume_after_restart": true,
            "notify_needs_attention": true, "notify_task_completions": true,
            "notify_routine_completions": true, "completion_sound": true,
            "attach": attach_settings()})
    );
    // Only the field that is given changes.
    let stored = fields(set(json!({"tool_rules": []})).unwrap());
    assert_eq!(stored["settings"]["tool_rules"], json!([]));
    assert_eq!(
        stored["settings"]["readable_roots"],
        json!([folder.to_string_lossy()])
    );
    // The start-up setting is on until it is turned off, and changes alone.
    assert_eq!(get()["settings"]["resume_after_restart"], true);
    let stored = fields(set(json!({"resume_after_restart": false})).unwrap());
    assert_eq!(stored["settings"]["resume_after_restart"], false);
    assert_eq!(stored["settings"]["follow_up_behavior"], "steer");
    assert_eq!(get()["settings"]["resume_after_restart"], false);
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["agent_settings"]["resume_after_restart"], false);
    set(json!({"resume_after_restart": true})).unwrap();
    assert_eq!(get()["settings"]["resume_after_restart"], true);
    // What cannot be stored is refused with its reason.
    let missing = shell.profile.0.join("없는 폴더");
    assert_eq!(
        refused(set(json!({"writable_roots": [missing.to_string_lossy()]}))),
        format!("폴더를 찾을 수 없습니다: {}", missing.display())
    );
    assert_eq!(
        refused(set(json!({"readable_roots": ["relative"]}))),
        "폴더는 드라이브부터 쓴 전체 경로여야 합니다: relative"
    );
    assert_eq!(
        refused(set(
            json!({"tool_rules": [{"pattern": " ", "action": "deny"}]})
        )),
        "도구 이름이나 글롭을 입력하세요."
    );
    assert_eq!(
        set(json!({"tool_rules": [{"pattern": "a", "action": "run"}]})),
        Err(CommandError::BadCommand)
    );
    assert_eq!(get()["settings"]["writable_roots"], json!([]));
    let file = shell
        .profile
        .0
        .join("naru")
        .join("ai")
        .join("agent-settings.json");
    assert!(file.is_file());

    // A conversation made now gets the default mode of the account.
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let ai = session_is(&shell, "idle");
    let first = conversation_id(&ai);
    assert_eq!(ai["session"]["permission_mode"], "full-access");
    assert_eq!(ai["session"]["final_confirm"], false);
    // A screen may say whether the new conversation asks first.
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null, "final_confirm": true}),
    )
    .unwrap();
    let ai = wait_until(&shell.handle, |ai| {
        ai["workspace"]["active_id"] != first.as_str() && ai["session"].is_object()
    })
    .1;
    assert_eq!(ai["session"]["final_confirm"], true);
    assert_eq!(ai["session"]["permission_mode"], "full-access");
    send(
        &shell.handle,
        json!({"type": "ai_select_conversation", "id": first}),
    )
    .unwrap();
    // The mode and the final confirmation of a session are set
    // together or one at a time.
    send(
        &shell.handle,
        json!({"type": "ai_session_set", "conversation_id": first,
            "final_confirm": true}),
    )
    .unwrap();
    let ai = wait_until(&shell.handle, |ai| ai["session"]["final_confirm"] == true).1;
    assert_eq!(ai["session"]["permission_mode"], "full-access");
    send(
        &shell.handle,
        json!({"type": "ai_session_set", "conversation_id": first,
            "permission_mode": "guard", "final_confirm": false}),
    )
    .unwrap();
    wait_until(&shell.handle, |ai| {
        ai["session"]["permission_mode"] == "guard" && ai["session"]["final_confirm"] == false
    });
}

#[test]
fn the_model_options_are_set_per_session_and_shown_with_what_they_amount_to() {
    let shell = shell(Scenario::Tools);
    // The model list tells what the model supports: nothing is known
    // about the fixture model, so the cautious answer.
    let (_, ai) = state(&shell.handle);
    assert_eq!(
        ai["models"][0]["thinking_levels"],
        json!(["low", "medium", "high"])
    );
    assert_eq!(ai["models"][0]["default_thinking_level"], Value::Null);
    assert_eq!(ai["models"][0]["supports_fast_mode"], false);
    // Nothing is chosen: the views say so.
    assert_eq!(ai["agent_settings"]["default_thinking_level"], Value::Null);
    assert_eq!(ai["agent_settings"]["default_fast_mode"], Value::Null);
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let ai = session_is(&shell, "idle");
    let id = conversation_id(&ai);
    for field in ["thinking_level", "fast_mode", "effective_thinking_level"] {
        assert_eq!(ai["session"][field], Value::Null, "{field}");
    }
    // A level the model does not have goes down to one it has.
    send(
        &shell.handle,
        json!({"type": "ai_session_set", "conversation_id": id,
            "thinking_level": "xhigh", "fast_mode": true}),
    )
    .unwrap();
    let ai = wait_until(&shell.handle, |ai| {
        ai["session"]["thinking_level"] == "xhigh"
    })
    .1;
    assert_eq!(ai["session"]["effective_thinking_level"], "high");
    assert_eq!(ai["session"]["fast_mode"], true);
    let record: Value = serde_json::from_slice(
        &std::fs::read(session_dir(&shell, &id).join("session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["thinking_level"], "xhigh");
    assert_eq!(record["fast_mode"], true);
    // `null` takes a choice back, a field that is absent leaves it.
    send(
        &shell.handle,
        json!({"type": "ai_session_set", "conversation_id": id, "thinking_level": null}),
    )
    .unwrap();
    let ai = wait_until(&shell.handle, |ai| {
        ai["session"]["thinking_level"].is_null()
    })
    .1;
    assert_eq!(ai["session"]["effective_thinking_level"], Value::Null);
    assert_eq!(ai["session"]["fast_mode"], true);
    assert!(send(
        &shell.handle,
        json!({"type": "ai_session_set", "conversation_id": id,
            "thinking_level": "extreme"})
    )
    .is_err());
    // The default of the account is what a new conversation starts
    // with; a conversation that exists keeps its own choice.
    send(
        &shell.handle,
        json!({"type": "ai_permission_settings_set", "default_thinking_level": "medium",
            "default_fast_mode": true}),
    )
    .unwrap();
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["agent_settings"]["default_thinking_level"], "medium");
    assert_eq!(ai["agent_settings"]["default_fast_mode"], true);
    assert_eq!(ai["session"]["thinking_level"], Value::Null);
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let ai = wait_until(&shell.handle, |ai| {
        ai["workspace"]["active_id"] != id.as_str() && ai["session"].is_object()
    })
    .1;
    assert_eq!(ai["session"]["thinking_level"], "medium");
    assert_eq!(ai["session"]["effective_thinking_level"], "medium");
    assert_eq!(ai["session"]["fast_mode"], true);
    send(
        &shell.handle,
        json!({"type": "ai_permission_settings_set", "default_thinking_level": null}),
    )
    .unwrap();
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["agent_settings"]["default_thinking_level"], Value::Null);
    assert_eq!(ai["agent_settings"]["default_fast_mode"], true);
}

#[test]
fn the_first_message_of_a_new_conversation_carries_what_the_composer_chose() {
    let shell = shell(Scenario::Tools);
    let command = json!({"type": "ai_send", "provider": "openai-codex",
        "model": "fixture-echo", "prompt": PROMPT, "permission_mode": "read-only",
        "final_confirm": true});
    send(&shell.handle, command.clone()).unwrap();
    let ai = session_is(&shell, "idle");
    let id = conversation_id(&ai);
    assert_eq!(ai["session"]["permission_mode"], "read-only");
    assert_eq!(ai["session"]["final_confirm"], true);
    let record: Value = serde_json::from_slice(
        &std::fs::read(session_dir(&shell, &id).join("session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["permission_mode"], "read-only");
    assert_eq!(record["final_confirm"], true);
    // A read-only session has no tool that writes.
    assert!(tool_results(&shell, &id)
        .iter()
        .any(|(_, failed, text)| *failed && text == "Tool write_file not found"));
    // For a conversation that exists the same fields change nothing:
    // its own setting is changed with `ai_session_set`.
    let before = ai["session"]["last_row_id"].clone();
    let mut again = command;
    again["permission_mode"] = json!("full-access");
    again["final_confirm"] = json!(false);
    send(&shell.handle, again).unwrap();
    let ai = wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle" && ai["session"]["last_row_id"] != before
    })
    .1;
    assert_eq!(ai["session"]["permission_mode"], "read-only");
    assert_eq!(ai["session"]["final_confirm"], true);
    // Without them a new conversation gets the default mode and no
    // final confirmation.
    let other = shell_in(TestProfile::new(), true, Some(Scenario::Tools));
    ask(&other, PROMPT, false).unwrap();
    let ai = session_is(&other, "idle");
    assert_eq!(ai["session"]["permission_mode"], "guard");
    assert_eq!(ai["session"]["final_confirm"], false);
    // With the switch off there is nothing to show and the fields
    // of a message are left alone.
    let off = shell_in(TestProfile::new(), false, Some(Scenario::Tools));
    let (_, ai) = state(&off.handle);
    assert!(!ai.as_object().unwrap().contains_key("agent_settings"));
}

#[test]
fn questions_wait_across_a_restart_and_are_answered_or_cancelled() {
    let first = shell(Scenario::PermAsk);
    ask(&first, "보고서를 만들어 줘", false).unwrap();
    let ai = waiting(&first);
    let id = conversation_id(&ai);
    let asked = ai["session"]["suspension"].clone();
    assert_eq!(asked["kind"], "ask-user-question");
    assert_eq!(asked["tool_call_id"], "fx_perm-ask_0");
    let questions = asked["questions"].as_array().unwrap();
    assert_eq!(questions.len(), 2);
    assert_eq!(questions[0]["header"], "형식");
    assert_eq!(questions[0]["multiple"], false);
    assert_eq!(questions[1]["multiple"], true);
    assert_eq!(questions[1]["options"][1]["label"], "출처");
    assert_eq!(
        ai["tasks"]["attention"]["session"]["kind"],
        "ask-user-question"
    );

    // The application closes while another conversation is shown:
    // the question is still asked afterwards, and it asks for
    // attention before its conversation is opened again.
    send(
        &first.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    first.handle.shutdown();
    let Shell { profile, .. } = first;
    let second = shell_in(profile, true, Some(Scenario::PermAsk));
    let ai = wait_until(&second.handle, |ai| {
        ai["tasks"]["attention"]["approval"] == true
    })
    .1;
    assert_ne!(conversation_id(&ai), id);
    assert_eq!(ai["session"]["status"], "idle");
    assert_eq!(
        ai["tasks"]["attention"]["session"],
        json!({"conversation_id": id, "suspension_id": asked["id"],
            "kind": "ask-user-question"})
    );
    send(
        &second.handle,
        json!({"type": "ai_select_conversation", "id": id}),
    )
    .unwrap();
    let ai = waiting(&second);
    assert_eq!(conversation_id(&ai), id);
    assert_eq!(ai["session"]["suspension"], asked);
    assert_eq!(ai["session"]["run_id"], Value::Null);
    assert_eq!(ai["tasks"]["attention"]["approval"], true);
    // A new message does not start while the question is open.
    assert_eq!(
        refused(ask(&second, "다른 얘기", false)),
        "진행 중인 응답을 먼저 마치거나 중지하세요."
    );
    assert_eq!(
        rejected(resolve(
            &second,
            &id,
            &asked,
            json!({"answers": [{"header": "형식", "answer": "표"}]}),
        )),
        RT_ANSWER_INVALID
    );
    resolve(
        &second,
        &id,
        &asked,
        json!({"answers": [{"header": "형식", "answer": "표"},
            {"header": "포함", "answer": "요약, 출처"}]}),
    )
    .unwrap();
    let ai = session_is(&second, "idle");
    assert_eq!(ai["session"]["suspension"], Value::Null);
    let done = tool_results(&second, &id);
    assert_eq!(
        done,
        [(
            "fx_perm-ask_0".to_owned(),
            false,
            "Asked user 2 question(s). Received response.\n\
             User responses to asked questions:\n- 형식: 표\n- 포함: 요약, 출처"
                .to_owned()
        )]
    );
    // The model went on with the answers.
    let rows = all_rows(&second, &id);
    let last = rows
        .iter()
        .rev()
        .find(|row| row["role"] == "assistant")
        .unwrap();
    assert_eq!(
        last["content"][0]["text"],
        crate::agent_rt::provider::fixture::ASK_ANSWER
    );

    // Asked again, closed again, and this time cancelled: the whole
    // run is over, not only the question.
    ask(&second, "한 번 더", false).unwrap();
    waiting(&second);
    second.handle.shutdown();
    let Shell { profile, .. } = second;
    let third = shell_in(profile, true, Some(Scenario::PermAsk));
    waiting(&third);
    send(
        &third.handle,
        json!({"type": "ai_stop_conversation", "id": id}),
    )
    .unwrap();
    let ai = session_is(&third, "interrupted");
    assert_eq!(ai["session"]["suspension"], Value::Null);
    assert_eq!(ai["tasks"]["attention"]["approval"], false);
    assert_eq!(
        tool_results(&third, &id)[1],
        (
            "fx_perm-ask_t2_0".to_owned(),
            true,
            "Session interrupted by user.".to_owned()
        )
    );
}

#[test]
fn the_final_confirmation_shows_its_artifact_and_takes_instructions() {
    let shell = shell(Scenario::PermConfirm);
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    std::fs::write(
        dir.join("tmp").join("r4-confirm.png"),
        crate::file_attach::samples::png(4, 4),
    )
    .unwrap();
    // Without the final confirmation the model has no such tool.
    ask(&shell, "메일을 보내 줘", false).unwrap();
    wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle" && ai["session"]["last_row_id"].is_u64()
    });
    assert_eq!(
        tool_results(&shell, &id),
        [(
            "fx_perm-confirm_0".to_owned(),
            true,
            "Tool request_action_confirmation not found".to_owned()
        )]
    );
    send(
        &shell.handle,
        json!({"type": "ai_session_set", "conversation_id": id, "final_confirm": true}),
    )
    .unwrap();
    ask(&shell, "이제 보내 줘", false).unwrap();
    let ai = waiting(&shell);
    let asked = ai["session"]["suspension"].clone();
    assert_eq!(
        asked,
        json!({"id": asked["id"], "kind": "action-confirmation",
            "tool_call_id": "fx_perm-confirm_t2_0", "created_at_ms": asked["created_at_ms"],
            "title": "메일 보내기", "message": "kim@example.com에게 초안을 보냅니다.",
            "artifact": {"type": "screenshot", "path": "tmp/r4-confirm.png",
                "alt": "메일 초안", "caption": "보내기 직전 화면"}})
    );
    assert_eq!(
        ai["tasks"]["attention"]["session"]["kind"],
        "action-confirmation"
    );
    // The screen reads the image of the artifact from the session.
    let image = shell
        .handle
        .session_file(&id, asked["artifact"]["path"].as_str().unwrap())
        .unwrap();
    assert_eq!(image.image_mime, Some("image/png"));
    resolve(
        &shell,
        &id,
        &asked,
        json!({"verdict": "cancel", "instruction": "받는 사람을 lee@example.com으로"}),
    )
    .unwrap();
    session_is(&shell, "idle");
    let done = tool_results(&shell, &id);
    assert_eq!(
        done[1],
        (
            "fx_perm-confirm_t2_0".to_owned(),
            false,
            "User did not confirm and replied with instructions instead. Follow them: \
             받는 사람을 lee@example.com으로"
                .to_owned()
        )
    );
    ask(&shell, "그대로 보내 줘", false).unwrap();
    let asked = waiting(&shell)["session"]["suspension"].clone();
    resolve(&shell, &id, &asked, json!({"verdict": "confirm"})).unwrap();
    session_is(&shell, "idle");
    assert_eq!(
        tool_results(&shell, &id)[2].2,
        "User confirmed the action: 메일 보내기"
    );
}

#[test]
fn a_run_cannot_write_the_state_of_naru_even_with_full_access() {
    use crate::agent_rt::settings::{AgentSettings, SettingsStore, FILE_NAME};

    let profile = TestProfile::new();
    let data_dir = profile.0.join("naru");
    let account = data_dir.join("ai");
    let settings_file = account.join(FILE_NAME);
    SettingsStore::load(&account, 1)
        .replace(AgentSettings {
            last_used_model: Some(ModelChoice {
                provider: Provider::OpenAiCodex,
                model: "fixture-echo".into(),
            }),
            completion_sound: false,
            ..AgentSettings::default()
        })
        .unwrap();
    let before_bytes = std::fs::read(&settings_file).unwrap();
    let shell = shell_in(profile, true, Some(Scenario::PermState));
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    send(
        &shell.handle,
        json!({"type": "ai_session_set", "conversation_id": id,
            "permission_mode": "full-access"}),
    )
    .unwrap();
    ask(&shell, "설정을 고쳐 줘", false).unwrap();
    wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle" && ai["session"]["last_row_id"].is_u64()
    });
    let done = tool_results(&shell, &id);
    assert_eq!(done.len(), 6);
    for (call, failed, text) in &done[..5] {
        assert!(*failed, "{call}: {text}");
        assert!(
            text.starts_with("Permission denied: write access to ")
                && text.ends_with(" is blocked by policy"),
            "{call}: {text}"
        );
    }
    assert!(!done[5].1, "{}", done[5].2);
    let dir = session_dir(&shell, &id);
    assert!(dir.join("artifacts").join("r4-ok.txt").is_file());
    assert!(!data_dir.join("r4-state.json").exists());
    let after_bytes = std::fs::read(&settings_file).unwrap();
    assert_eq!(after_bytes, before_bytes);
    assert!(!data_dir.join("ai").join("runs").join("r4.jsonl").exists());
    let record: Value =
        serde_json::from_slice(&std::fs::read(dir.join("session.json")).unwrap()).unwrap();
    assert_eq!(record["permission_mode"], "full-access");
    assert_eq!(record["id"], id.as_str());
}

#[test]
fn first_send_records_the_model_for_auto_after_restart() {
    let shell = shell(Scenario::Echo);
    let file = shell
        .profile
        .0
        .join("naru")
        .join("ai")
        .join(agent_rt::settings::FILE_NAME);
    send(
        &shell.handle,
        json!({"type": "ai_select", "provider": "claude-code", "model": "fixture-echo"}),
    )
    .unwrap();
    assert!(!file.exists());
    send(
        &shell.handle,
        json!({"type": "ai_send", "provider": "claude-code", "model": "fixture-echo",
            "prompt": "첫 질문"}),
    )
    .unwrap();
    wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle" && ai["session"]["last_row_id"].is_u64()
    });
    shell.handle.shutdown();
    let stored: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(
        stored["last_used_model"],
        json!({"provider": "claude-code", "model": "fixture-echo"})
    );
    let reopened = shell_in(shell.profile, true, Some(Scenario::Echo));
    let model = fields(
        send_outcome(&reopened.handle, json!({"type": "ai_default_model_get"})).unwrap(),
    );
    assert_eq!(model["mode"], "auto");
    assert_eq!(model["effective_provider"], "claude-code");
    assert_eq!(model["effective_model"], "fixture-echo");
}

#[test]
fn the_environment_names_the_switch_the_scenario_and_the_retry_wait() {
    // The unit tests never read the environment: every shell of this
    // module is started with its own setup.
    let setup = ShellCore::rt_setup();
    assert!(!setup.enabled);
    assert_eq!(setup.fixture, RtFixture::Off);
    assert_eq!(setup.retry_base_ms, None);
    // A scenario name that is none fails every run with that.
    let clock = Arc::new(FakeClock::new());
    let profile = TestProfile::new();
    let handle = ShellCore::start_with_rt(
        &profile.0,
        RtSetup {
            enabled: true,
            fixture: RtFixture::Invalid,
            retry_base_ms: None,
            fixture_clock: Some(clock.clone()),
            ..RtSetup::default()
        },
    )
    .unwrap();
    connected(&handle);
    let shell = Shell {
        profile,
        handle,
        clock,
    };
    ask(&shell, PROMPT, false).unwrap();
    let ai = session_is(&shell, "errored");
    assert_eq!(ai["session"]["error"], RT_FIXTURE_ERROR);
}

//
// What is bridged onto the new runtime until its own stage
// (docs/CEF_CUTOVER.md, 2.2 and 5.1, row T3): skills, memory,
// routines, the task list and its notices, and the search.
