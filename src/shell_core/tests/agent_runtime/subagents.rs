use super::*;

#[test]
fn subagent_fixture_spawns_in_the_parents_project_and_resumes_the_first_result() {
    let shell = shell(Scenario::Subagent);
    send(
        &shell.handle,
        json!({"type":"ai_create_project", "name":"조사", "instructions":"표로 답한다"}),
    )
    .unwrap();
    let project = state(&shell.handle).1["workspace"]["projects"][0]["id"].clone();
    send(
        &shell.handle,
        json!({"type":"ai_new_conversation", "project_id":project, "final_confirm":true}),
    )
    .unwrap();
    let parent = conversation_id(&state(&shell.handle).1);
    send(
        &shell.handle,
        json!({"type":"ai_session_set", "conversation_id":parent,
        "permission_mode":"full-access", "thinking_level":"high", "fast_mode":true}),
    )
    .unwrap();
    let ai = said(&shell, "spawn");
    assert_eq!(conversation_id(&ai), parent);
    let children = ai["session"]["subagents"].as_array().unwrap();
    assert_eq!(children.len(), 2);
    let workspace = workspace_of(&shell);
    let parent_record = stored_session(&shell, &parent);
    let results = subagent_rows(&shell, &parent);
    assert_eq!(results.len(), 2);
    let parent_answer = answer_of(&shell, &parent);
    assert!(parent_answer.starts_with("부모 요약:\n"));
    for (description, profile, read_only, prompt) in [
        ("첫째 조사", "default", false, "첫째 주제를 조사해 줘"),
        ("둘째 조사", "code_explorer", true, "둘째 주제를 조사해 줘"),
    ] {
        let summary = children
            .iter()
            .find(|summary| summary["description"] == description)
            .unwrap();
        let id = summary["task_id"].as_str().unwrap();
        let item = ai["workspace"]["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap();
        assert_eq!(
            item["subagent"],
            json!({"parent_id":parent, "description":description,
            "profile":profile, "read_only":read_only})
        );
        assert_eq!(item["project_id"], project);
        assert_eq!(item["title"], description);
        let stored = workspace.conversation(id).unwrap();
        assert!(stored.read_at.is_none());
        let mark = serde_json::to_value(stored.subagent.as_ref().unwrap()).unwrap();
        for field in [
            "description",
            "profile",
            "tool_call_id",
            "started_at_ms",
            "finished_at_ms",
        ] {
            assert_eq!(summary[field], mark[field]);
        }
        assert!(
            summary["finished_at_ms"].as_u64().unwrap()
                >= summary["started_at_ms"].as_u64().unwrap()
        );
        let answer = format!("하위 결과: {prompt}");
        assert_eq!(summary["status"], "completed");
        assert_eq!(summary["activity"], answer);
        assert_eq!(summary["model"], "openai-codex/fixture-echo");
        let record = stored_session(&shell, id);
        assert_eq!(record["parent_id"], parent);
        for field in [
            "cwd",
            "permission",
            "model",
            "thinking_level",
            "fast_mode",
            "final_confirm",
        ] {
            assert_eq!(record[field], parent_record[field], "{field}");
        }
        assert_eq!(
            record["permission_mode"],
            if read_only {
                "read-only"
            } else {
                "full-access"
            }
        );
        let result = results
            .iter()
            .find(|row| row["toolCallId"] == mark["tool_call_id"])
            .unwrap();
        let result_text = format!(
            "<subagent_result task_id=\"{id}\" status=\"completed\" model=\"openai-codex/fixture-echo\">\n{answer}\n</subagent_result>"
        );
        assert_eq!(result["content"][0]["text"], result_text);
        assert_eq!(
            result["details"],
            json!({"action":"spawn","task_id":id,"description":description,
            "profile":profile,"model":"openai-codex/fixture-echo","status":"completed"})
        );
        assert!(parent_answer.contains(&result_text));
        assert!(all_rows(&shell, id)
            .iter()
            .any(|row| row["toolName"] == "get_time"));
    }
    let first = results[0]["details"]["task_id"].as_str().unwrap();
    let ai = said(&shell, "resume");
    assert_eq!(ai["session"]["subagents"].as_array().unwrap().len(), 2);
    let results = subagent_rows(&shell, &parent);
    assert_eq!(results.len(), 3);
    assert_eq!(results[2]["details"]["action"], "resume");
    assert_eq!(results[2]["details"]["task_id"], first);
    assert_eq!(answer_of(&shell, first), "하위 결과: 한 줄만 더 알려 줘");
    assert!(answer_of(&shell, &parent).contains("하위 결과: 한 줄만 더 알려 줘"));
}

#[test]
fn subagent_approval_forwards_only_user_verdicts_without_remembering() {
    for verdict in ["allow", "deny"] {
        let (shell, outside) = shell_writing(TestProfile::new(), Scenario::Subagent);
        send(
            &shell.handle,
            json!({"type":"ai_permission_settings_set",
            "tool_rules":[{"pattern":"write_file", "action":"ask"}]}),
        )
        .unwrap();
        ask(&shell, "approve", false).unwrap();
        let ai = waiting(&shell);
        let parent = conversation_id(&ai);
        let first = &ai["session"]["suspension"];
        let child = first["request"]["subagent"]["task_id"].as_str().unwrap();
        let request = stored_session(&shell, child)["suspension"].clone();
        assert_eq!(first["request"]["type"], "tool");
        assert_eq!(first["request"]["subagent"]["description"], "파일 쓰기");
        assert_eq!(first["can_remember"], false);
        assert_eq!(ai["session"]["subagents"][0]["status"], "waiting_approval");
        assert_eq!(ai["session"]["subagents"][0]["activity"], "승인 대기 중");
        assert_eq!(
            ai["tasks"]["attention"]["session"]["conversation_id"],
            parent
        );
        assert!(!ai["tasks"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["conversation_id"] == child));
        assert!(resolve(&shell, child, &request, json!({"verdict":"allow"})).is_err());
        for (caller, task_id, request_id) in [
            ("other", child, request["id"].as_str().unwrap()),
            (&parent, "other", request["id"].as_str().unwrap()),
            (&parent, child, "stale"),
        ] {
            let result = subagent_task(
                &shell,
                caller,
                subagent::Action::RequestApproval {
                    task_id: task_id.into(),
                    request_id: request_id.into(),
                },
            );
            assert_eq!(
                result.recv_timeout(WAIT).unwrap().unwrap_err(),
                "No pending approval with this request id."
            );
        }
        let resumed = subagent_task(
            &shell,
            &parent,
            subagent::Action::Resume {
                task_id: child.into(),
                prompt: "Approved".into(),
            },
        );
        assert_eq!(
            resumed.recv_timeout(WAIT).unwrap().unwrap_err(),
            "This subagent waits for a permission. Use request_approval."
        );
        resolve(
            &shell,
            &parent,
            first,
            json!({"verdict":"allow","always":true}),
        )
        .unwrap();
        let next = wait_until(&shell.handle, |ai| {
            let suspension = &ai["session"]["suspension"];
            suspension["request"]["type"] == "file" && suspension["id"] != first["id"]
        })
        .1;
        let file = outside.join("subagent-note.txt");
        let second = &next["session"]["suspension"];
        assert_eq!(second["request"]["subagent"]["task_id"], child);
        assert_eq!(second["can_remember"], false);
        assert!(!file.exists());
        resolve(
            &shell,
            &parent,
            second,
            json!({"verdict":verdict,"always":true}),
        )
        .unwrap();
        let done = session_is(&shell, "idle");
        assert_eq!(done["session"]["subagents"][0]["status"], "completed");
        assert_eq!(file.exists(), verdict == "allow");
        if file.exists() {
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "하위 메모");
        }
        let answer = answer_of(&shell, &parent);
        assert!(answer.contains("하위 결과:"), "{answer}");
        if verdict == "deny" {
            assert!(answer.contains("denied"), "{answer}");
        }
        for id in [&parent[..], child] {
            assert!(stored_session(&shell, id)["permission"].is_null());
        }
        let rows = subagent_rows(&shell, &parent);
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows[0]["details"]["pending_approval"]["request_id"],
            request["id"]
        );
        for row in &rows[..2] {
            assert_eq!(row["details"]["status"], "waiting_approval");
            assert!(row["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("<pending_approval request_id="));
        }
        assert_eq!(rows[2]["details"]["action"], "request_approval");
        assert_eq!(rows[2]["details"]["status"], "completed");
    }
}

#[test]
fn subagent_approval_is_interrupted_on_stop_or_restart() {
    for restart in [false, true] {
        let (shell, outside) = shell_writing(TestProfile::new(), Scenario::Subagent);
        ask(&shell, "approve", false).unwrap();
        let ai = waiting(&shell);
        let parent = conversation_id(&ai);
        let child = ai["session"]["subagents"][0]["task_id"].as_str().unwrap();
        let shell = if restart {
            shell.handle.shutdown();
            shell_in(shell.profile, true, Some(Scenario::Subagent))
        } else {
            send(&shell.handle, json!({"type":"ai_cancel"})).unwrap();
            shell
        };
        let done = wait_until(&shell.handle, |ai| {
            ai["session"]["status"] == "interrupted"
                && ai["session"]["subagents"][0]["status"] == "stopped"
        })
        .1;
        assert!(done["session"]["suspension"].is_null());
        assert_eq!(done["tasks"]["attention"]["approval"], false);
        assert!(stored_session(&shell, child)["suspension"].is_null());
        assert!(!outside.join("subagent-note.txt").exists());
        if restart {
            let rows = subagent_rows(&shell, &parent);
            let last = rows.last().unwrap();
            assert_eq!(last["isError"], true);
            assert_eq!(
                last["content"][0]["text"],
                agent_rt::gate::NOT_RUN_AFTER_RESTART
            );
        }
    }
}

#[test]
fn subagent_approval_inherits_the_read_only_routines_inability_to_ask() {
    let shell = shell(Scenario::Subagent);
    let mut create = permission_routine_command("read-only");
    create["prompt"] = json!("spawn");
    send(&shell.handle, create).unwrap();
    let id = routine_id_of(&shell, PERMISSION_ROUTINE);
    send(
        &shell.handle,
        json!({"type":"ai_permission_settings_set",
        "tool_rules":[{"pattern":"get_time","action":"ask"}]}),
    )
    .unwrap();
    run_permission_routine(&shell, &id);
    let ai = routine_history(&shell, 1, "completed");
    let history = runs(&ai, PERMISSION_ROUTINE);
    let parent = history[0]["conversation_id"].as_str().unwrap();
    let rows = subagent_rows(&shell, parent);
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["details"]["status"], "completed");
        let child = row["details"]["task_id"].as_str().unwrap();
        let results = tool_results(&shell, child);
        assert!(
            results
                .iter()
                .any(|(_, failed, text)| *failed && text.contains("blocked by policy")),
            "{results:?}"
        );
    }
}

#[test]
fn subagent_fixture_lists_and_filters_models() {
    let shell = shell(Scenario::Subagent);
    let ai = said(&shell, "models");
    let parent = conversation_id(&ai);
    let models = ai["models"].as_array().unwrap();
    let expected = format!(
        "openai-codex/fixture-echo — {}",
        models[0]["name"].as_str().unwrap()
    );
    let result = &subagent_rows(&shell, &parent)[0];
    assert_eq!(result["details"], json!({"action":"list_models"}));
    assert_eq!(result["content"][0]["text"], expected);
    assert!(answer_of(&shell, &parent).contains(&expected));
    for (query, expected) in [("echo", expected.as_str()), ("absent", "No model matches.")] {
        let output = subagent_task(
            &shell,
            &parent,
            subagent::Action::ListModels {
                query: query.into(),
                limit: 1,
            },
        )
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
        assert_eq!(agent_rt::transcript::joined_text(&output.content), expected);
    }
}

#[test]
fn subagent_fixture_enforces_ownership_models_and_limit_and_stops_with_the_parent() {
    let shell = shell(Scenario::Subagent);
    shell.clock.hold_sleeps();
    send(&shell.handle, json!({"type":"ai_new_conversation"})).unwrap();
    let parent = conversation_id(&state(&shell.handle).1);
    send(
        &shell.handle,
        json!({"type":"ai_session_set", "conversation_id":parent,
        "thinking_level":"high", "fast_mode":true}),
    )
    .unwrap();
    ask(&shell, "spawn", false).unwrap();
    let ai = wait_until(&shell.handle, |ai| {
        ai["session"]["subagents"]
            .as_array()
            .is_some_and(|children| {
                children.len() == 2 && children.iter().all(|child| child["status"] == "running")
            })
    })
    .1;
    assert_eq!(ai["session"]["status"], "running");
    assert!(ai["tasks"]["last_finished"].is_null());
    assert_eq!(ai["tasks"]["attention"]["approval"], false);
    let children = ai["session"]["subagents"].as_array().unwrap();
    let child = children[0]["task_id"].as_str().unwrap();
    let resume = || subagent::Action::Resume {
        task_id: child.into(),
        prompt: "More.".into(),
    };
    let refusal = |caller, action| {
        subagent_task(&shell, caller, action)
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap_err()
    };
    assert_eq!(
        refusal("other", resume()),
        "No subagent with this task id belongs to this conversation."
    );
    assert_eq!(
        refusal(&parent, resume()),
        "This subagent is still running."
    );
    let requested_model = |id: &str| {
        Some(ModelRef {
            provider: "openai-codex".into(),
            id: id.into(),
        })
    };
    assert_eq!(
        refusal(&parent, subagent_spawn(requested_model("unknown"))),
        "Unknown model. Use list_models to see the available models."
    );
    let waiting: Vec<_> = (0..6)
        .map(|_| {
            subagent_task(
                &shell,
                &parent,
                subagent_spawn(requested_model("fixture-echo")),
            )
        })
        .collect();
    let ai = wait_until(&shell.handle, |ai| {
        ai["session"]["subagents"].as_array().unwrap().len() == 8
    })
    .1;
    let children = ai["session"]["subagents"].as_array().unwrap();
    let explicit = children[2]["task_id"].as_str().unwrap();
    let record = stored_session(&shell, explicit);
    assert_eq!(record["thinking_level"], "medium");
    assert_eq!(record["fast_mode"], true);
    assert_eq!(record["model"]["id"], "fixture-echo");
    assert_eq!(
        refusal(&parent, subagent_spawn(None)),
        "Too many active subagents for this conversation (limit: 8). Wait for one to finish."
    );
    send(&shell.handle, json!({"type":"ai_cancel"})).unwrap();
    for result in waiting {
        assert_eq!(
            result.recv_timeout(WAIT).unwrap().unwrap().details["status"],
            "stopped"
        );
    }
    let ai = wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "interrupted"
            && ai["session"]["subagents"]
                .as_array()
                .unwrap()
                .iter()
                .all(|child| child["status"] == "stopped" && child["finished_at_ms"].is_number())
            && ai["tasks"]["last_finished"]["conversation_id"] == parent
    })
    .1;
    assert!(ai["session"]["subagents"]
        .as_array()
        .unwrap()
        .iter()
        .all(|child| child["activity"] == "중단됨"));
    assert_eq!(ai["tasks"]["items"].as_array().unwrap().len(), 1);
    let results = subagent_rows(&shell, &parent);
    assert_eq!(results.len(), 2);
    assert!(results
        .iter()
        .all(|result| result["content"][0]["text"] == "Operation aborted"));
}

#[test]
fn subagent_fixture_restarts_only_the_parent_and_refuses_writing_to_children() {
    let shell = shell(Scenario::Subagent);
    shell.clock.hold_sleeps();
    ask(&shell, "spawn", false).unwrap();
    let ai = wait_until(&shell.handle, |ai| {
        ai["session"]["subagents"]
            .as_array()
            .is_some_and(|children| children.len() == 2)
    })
    .1;
    let parent = conversation_id(&ai);
    let children: Vec<_> = ai["session"]["subagents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|child| child["task_id"].as_str().unwrap().to_owned())
        .collect();
    shell.handle.shutdown();
    for id in &children {
        assert_eq!(stored_session(&shell, id)["status"], "running");
    }
    let Shell { profile, .. } = shell;
    let shell = shell_in(profile, true, Some(Scenario::Subagent));
    let ai = wait_until(&shell.handle, |ai| {
        ai["tasks"]["last_finished"]["conversation_id"] == parent
    })
    .1;
    assert_eq!(conversation_id(&ai), parent);
    assert!(ai["session"]["subagents"]
        .as_array()
        .unwrap()
        .iter()
        .all(|child| { child["status"] == "stopped" && child["finished_at_ms"].is_number() }));
    let results = subagent_rows(&shell, &parent);
    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|result| result["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("app was restarted")));
    for id in &children {
        assert_eq!(stored_session(&shell, id)["status"], "interrupted");
    }
    let child = &children[0];
    send(
        &shell.handle,
        json!({"type":"ai_select_conversation", "id":child}),
    )
    .unwrap();
    assert!(!all_rows(&shell, child).is_empty());
    assert_eq!(state(&shell.handle).1["session"]["subagents"], json!([]));
    assert_eq!(
        shell.handle.add_session_artifact_bytes(
            child.clone(),
            "artifacts".into(),
            "refused.bin".into(),
            vec![0xff]
        ),
        Err(RT_FILE_UPLOAD_ORDINARY_ONLY.into())
    );
    assert!(!session_dir(&shell, child)
        .join("artifacts/refused.bin")
        .exists());
    for command in [
        json!({"type":"ai_send", "provider":"openai-codex", "model":"fixture-echo", "prompt":"직접 보내기"}),
        json!({"type":"ai_session_continue", "conversation_id":child}),
        json!({"type":"ai_session_edit_message", "conversation_id":child, "row_id":1, "text":"고침"}),
        json!({"type":"ai_session_branch", "conversation_id":child, "row_id":1}),
        json!({"type":"ai_session_queue_remove", "conversation_id":child, "timestamp":1}),
        json!({"type":"ai_session_queue_update", "conversation_id":child, "timestamp":1, "text":"고침"}),
        json!({"type":"ai_session_queue_send_now", "conversation_id":child, "timestamp":1}),
        json!({"type":"ai_session_queue_move", "conversation_id":child, "timestamp":1, "before_timestamp":null}),
        json!({"type":"ai_session_set", "conversation_id":child, "permission_mode":"guard"}),
        json!({"type":"ai_rename_conversation", "id":child, "title":"이름"}),
        json!({"type":"ai_archive_conversation", "id":child, "archived":true}),
        json!({"type":"ai_assign_project", "id":child, "project_id":null}),
        json!({"type":"ai_delete_conversation", "id":child}),
    ] {
        assert_eq!(
            refused(send_outcome(&shell.handle, command)),
            "하위 에이전트의 대화는 상위 대화에서 다룹니다."
        );
    }
    let folders: Vec<_> = children.iter().map(|id| session_dir(&shell, id)).collect();
    let parent_folder = session_dir(&shell, &parent);
    assert_eq!(
        rejected(send(
            &shell.handle,
            json!({"type": "ai_delete_conversation", "id": child, "ordinary_only": true}),
        )),
        "일반 대화만 삭제할 수 있습니다."
    );
    let deleted = fields(
        send_outcome(
            &shell.handle,
            json!({"type":"ai_delete_conversation", "id":parent, "ordinary_only":true}),
        )
        .unwrap(),
    );
    let cleanup = deleted["cleanup_folders"].as_array().unwrap();
    assert_eq!(cleanup.len(), folders.len() + 1);
    for folder in std::iter::once(&parent_folder).chain(&folders) {
        assert!(cleanup.contains(&json!(folder.file_name().unwrap().to_str().unwrap())));
        assert!(!folder.exists(), "{}", folder.display());
    }
    assert!(state(&shell.handle).1["workspace"]["conversations"]
        .as_array()
        .unwrap()
        .is_empty());
}
