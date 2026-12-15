use super::*;

fn pending(shell: &Shell) -> Value {
    wait_until(&shell.handle, |ai| ai["notice_request"].is_object()).1["notice_request"].clone()
}

#[test]
fn notification_requests_reach_the_extension_and_the_tool_repeats_its_outcome() {
    let shell = shell(Scenario::Notify);
    assert!(state(&shell.handle).1.get("notice_request").is_none());
    for (shown, reason, expected) in [
        (true, None, "Notification shown."),
        (
            false,
            Some("the conversation is visible"),
            "Notification skipped because the conversation is visible.",
        ),
        (false, None, "Notification skipped."),
    ] {
        let response = ask(&shell, "끝나면 알려 줘", false).unwrap();
        assert_eq!(response.queued, Some(false));
        let request = pending(&shell);
        let id = conversation_id(&state(&shell.handle).1);
        assert!(request["id"].is_string());
        assert_eq!(
            request,
            json!({
                "id": request["id"], "conversation_id": id, "title": "작업 완료",
                "message": "보고서를 다 썼습니다.", "require_interaction": false, "silent": false
            })
        );
        let mut result = json!({"type": "ai_notice_result", "id": request["id"], "shown": shown});
        if let Some(reason) = reason {
            result["reason"] = json!(reason);
        }
        send(&shell.handle, result.clone()).unwrap();
        assert_eq!(
            rejected(send(&shell.handle, result)),
            "알림 요청을 찾을 수 없습니다."
        );
        let ai = session_is(&shell, "idle");
        assert!(ai.get("notice_request").is_none());
        assert_eq!(ai["error"], "");
        assert_eq!(answer_of(&shell, &id), expected);
    }

    send(
        &shell.handle,
        json!({"type": "ai_permission_settings_set", "notify_task_completions": false}),
    )
    .unwrap();
    let ai = said(&shell, "다시 알려 줘");
    assert!(ai.get("notice_request").is_none());
    assert_eq!(
        answer_of(&shell, &conversation_id(&ai)),
        "Notification skipped because notifications are turned off in the settings."
    );
}

#[test]
fn notification_timeout_is_a_tool_error_and_withdraws_the_request() {
    let shell = shell(Scenario::Notify);
    let started = Instant::now();
    ask(&shell, "끝나면 알려 줘", false).unwrap();
    let request = pending(&shell);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut revision = 0;
    loop {
        let snapshot = shell
            .handle
            .wait_state(revision, Duration::from_secs(1))
            .unwrap();
        let value: Value = serde_json::from_str(&snapshot.json).unwrap();
        if value["ai"]["session"]["status"] == "idle" {
            assert!(value["ai"].get("notice_request").is_none());
            break;
        }
        assert!(Instant::now() < deadline);
        revision = snapshot.revision;
    }
    assert!(started.elapsed() >= Duration::from_secs(10));
    let id = request["conversation_id"].as_str().unwrap();
    assert_eq!(
        answer_of(&shell, id),
        "Notification could not be shown: the notification service did not answer."
    );
    let tool_results = all_rows(&shell, id);
    assert!(
        tool_results
            .iter()
            .any(|row| { row["role"] == "toolResult" && row["isError"] == true }),
        "{tool_results:?}"
    );
}

#[test]
fn notification_requests_go_away_when_the_run_is_cancelled_or_deleted() {
    let shell = shell(Scenario::Notify);
    for command in ["ai_cancel", "ai_delete_conversation"] {
        ask(&shell, "끝나면 알려 줘", false).unwrap();
        let request = pending(&shell);
        let command = if command == "ai_cancel" {
            json!({"type": command})
        } else {
            json!({"type": command, "id": request["conversation_id"]})
        };
        send(&shell.handle, command).unwrap();
        wait_until(&shell.handle, |ai| ai.get("notice_request").is_none());
        let stale = send(
            &shell.handle,
            json!({"type": "ai_notice_result", "id": request["id"], "shown": true}),
        );
        assert_eq!(rejected(stale), "알림 요청을 찾을 수 없습니다.");
        if state(&shell.handle).1["workspace"]["active_id"].is_string() {
            session_is(&shell, "interrupted");
        }
    }
}
