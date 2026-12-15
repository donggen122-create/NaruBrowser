use super::*;
use crate::agent_rt::provider::fixture::{MCP_ANSWER, MCP_TEXT, MCP_TEXT_MARK};
use crate::mcp_client::test_support::{assert_gone, pids, process_alive};

const SERVER: &str = "fake";
const TOOL: &str = "mcp__fake__echo";

/// A core with the new runtime, the scripted `mcp` model and the
/// fake `tools-rich` server saved as `fake`. `rules` are the
/// tool rules of the account. The log of the server is the
/// second value; `<profile>\fake.break` is the file that makes
/// the server leave when it exists.
fn start(rules: Value) -> (Shell, PathBuf) {
    let profile = TestProfile::new();
    let clock = Arc::new(FakeClock::new());
    let config = mcp_client::Config {
        callback_port: free_port(),
        limits: mcp_client::Limits {
            startup: Duration::from_secs(15),
            test: Duration::from_secs(15),
            ..mcp_client::Limits::default()
        },
    };
    let handle =
        ShellCore::start_with_rt_mcp(&profile.0, setup(true, Some(Scenario::Mcp), &clock), config)
            .unwrap();
    connected(&handle);
    let log = profile.0.join("fake.log");
    let broken = profile.0.join("fake.break");
    let mut transport = fake_stdio(FakeMode::ToolsRich);
    transport["env"] = json!({"NARU_FAKE_LOG": log.to_string_lossy(),
        "NARU_FAKE_BREAK": broken.to_string_lossy()});
    let saved = mcp(
        &handle,
        json!({"type": "ai_mcp_save", "name": SERVER,
            "server": {"enabled": true, "transport": transport}}),
    );
    assert_eq!(saved["enabled"], true, "{saved}");
    // The server of the inspection of the save has ended.
    let text = log_text(&log);
    assert_gone(&text, pids(&text).len());
    std::fs::write(&log, "").unwrap();
    if rules != json!([]) {
        send(
            &handle,
            json!({"type": "ai_permission_settings_set", "tool_rules": rules}),
        )
        .unwrap();
    }
    (
        Shell {
            profile,
            handle,
            clock,
        },
        log,
    )
}

fn log_text(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

/// How many lines of the log of the server begin with `prefix`.
fn logged(log: &Path, prefix: &str) -> usize {
    log_text(log)
        .lines()
        .filter(|line| line.starts_with(prefix))
        .count()
}

/// The server processes of the log that still run.
fn alive(log: &Path) -> Vec<u32> {
    pids(&log_text(log))
        .into_iter()
        .filter(|pid| process_alive(*pid))
        .collect()
}

/// The result rows of MCP tools.
fn mcp_results(shell: &Shell, id: &str) -> Vec<Value> {
    all_rows(shell, id)
        .into_iter()
        .filter(|row| {
            row["role"] == "toolResult" && row["toolName"].as_str().unwrap().starts_with("mcp__")
        })
        .collect()
}

/// The state once the session shown is idle and `count` results
/// of MCP tools are in it.
fn ended_with(shell: &Shell, count: usize) -> (String, Value) {
    let ai = wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle"
            && ai["workspace"]["active_id"]
                .as_str()
                .is_some_and(|id| mcp_results(shell, id).len() == count)
    })
    .1;
    (conversation_id(&ai), ai)
}

fn text_of(row: &Value) -> &str {
    row["content"][0]["text"].as_str().unwrap()
}

#[test]
fn a_run_lists_a_tool_calls_it_and_the_connection_ends_with_the_conversation() {
    // A rule of the server allows its tools without a card.
    let (shell, log) = start(json!([{"pattern": "mcp__fake__*", "action": "allow"}]));
    ask(&shell, "도구를 써 줘", false).unwrap();
    let (id, ai) = ended_with(&shell, 1);
    assert_eq!(ai["session"]["suspension"], Value::Null);
    let rows = all_rows(&shell, &id);
    let names: Vec<&str> = rows
        .iter()
        .filter(|row| row["role"] == "toolResult")
        .map(|row| row["toolName"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["search_tools", TOOL]);
    let result = mcp_results(&shell, &id).remove(0);
    assert_eq!(result["isError"], false);
    assert!(text_of(&result).contains(MCP_TEXT), "{result}");
    let answer = rows
        .iter()
        .rev()
        .find(|row| row["role"] == "assistant")
        .unwrap();
    let answer = answer["content"][0]["text"].as_str().unwrap();
    assert!(answer.starts_with(MCP_ANSWER) && answer.contains(MCP_TEXT));
    // One connection, made at the first call and kept.
    assert_eq!(logged(&log, "initialize"), 1);
    assert_eq!(logged(&log, "call echo"), 1);
    assert_eq!(alive(&log).len(), 1);
    // A second message calls the tool again over the same one.
    ask(&shell, "한 번 더", false).unwrap();
    ended_with(&shell, 2);
    assert_eq!(logged(&log, "initialize"), 1);
    assert_eq!(logged(&log, "call echo"), 2);
    assert_eq!(alive(&log).len(), 1);

    // The conversation is deleted: the connection closes and no
    // server process is left.
    send(
        &shell.handle,
        json!({"type": "ai_delete_conversation", "id": id}),
    )
    .unwrap();
    assert_gone(&log_text(&log), 1);
    assert!(alive(&log).is_empty());
    shell.handle.shutdown();
}

#[test]
fn an_mcp_tool_asks_by_default_with_its_arguments_and_allowing_for_good_is_remembered() {
    let (shell, log) = start(json!([]));
    ask(&shell, "도구를 써 줘", false).unwrap();
    let ai = waiting(&shell);
    let id = conversation_id(&ai);
    let asked = ai["session"]["suspension"].clone();
    // The call of the tool, not the search, is what asks; the
    // card has the arguments as indented JSON.
    let args = serde_json::to_string_pretty(&json!({"text": MCP_TEXT})).unwrap();
    assert_eq!(
        asked,
        json!({"id": asked["id"], "kind": "approval", "can_remember": true,
            "tool_call_id": "fx_mcp_1", "created_at_ms": asked["created_at_ms"],
            "request": {"type": "tool", "name": TOOL, "title": "fake: Echo",
                "args": args}})
    );
    // Nothing was sent before the answer.
    assert_eq!(logged(&log, "call "), 0);
    assert_eq!(
        ai["tasks"]["attention"]["text"],
        attention_text(&asked).as_str()
    );
    resolve(
        &shell,
        &id,
        &asked,
        json!({"verdict": "allow", "always": true}),
    )
    .unwrap();
    ended_with(&shell, 1);
    assert_eq!(logged(&log, "call echo"), 1);
    // The same tool is not asked about again: the second run
    // would wait for ever otherwise.
    ask(&shell, "한 번 더", false).unwrap();
    ended_with(&shell, 2);
    assert_eq!(logged(&log, "call echo"), 2);
    assert!(mcp_results(&shell, &id)
        .iter()
        .all(|row| row["isError"] == false));
    shell.handle.shutdown();
    assert_gone(&log_text(&log), 1);
}

#[test]
fn the_card_of_a_long_call_has_the_beginning_of_the_arguments_and_says_so() {
    let (shell, _log) = start(json!([]));
    let long = "x".repeat(5_000);
    ask(&shell, &format!("{MCP_TEXT_MARK}{long}"), false).unwrap();
    let ai = waiting(&shell);
    let request = &ai["session"]["suspension"]["request"];
    assert_eq!(request["name"], TOOL);
    assert_eq!(request["args_truncated"], true);
    let args = request["args"].as_str().unwrap();
    assert_eq!(args.chars().count(), 4_000);
    assert!(args.starts_with("{\n  \"text\": \"xxxx"));
    // The user stops: the call is not made.
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");
    shell.handle.shutdown();
}

#[test]
fn a_rule_for_another_server_does_not_allow_the_tool() {
    let (shell, _log) = start(json!([{"pattern": "mcp__other__*", "action": "allow"}]));
    ask(&shell, "도구를 써 줘", false).unwrap();
    let ai = waiting(&shell);
    assert_eq!(ai["session"]["suspension"]["request"]["name"], TOOL);
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");
    shell.handle.shutdown();
}

#[test]
fn a_server_switched_off_during_the_run_refuses_the_call() {
    let (shell, log) = start(json!([]));
    ask(&shell, "도구를 써 줘", false).unwrap();
    let ai = waiting(&shell);
    let id = conversation_id(&ai);
    let asked = ai["session"]["suspension"].clone();
    mcp(
        &shell.handle,
        json!({"type": "ai_mcp_enable", "name": SERVER, "enabled": false}),
    );
    resolve(&shell, &id, &asked, json!({"verdict": "allow"})).unwrap();
    ended_with(&shell, 1);
    let result = mcp_results(&shell, &id).remove(0);
    assert_eq!(result["isError"], true);
    assert_eq!(
        text_of(&result),
        "MCP 서버 'fake'의 설정이 바뀌어 이 실행에서는 쓸 수 없습니다."
    );
    // Nothing was sent and nothing was connected.
    assert_eq!(logged(&log, "call "), 0);
    assert!(alive(&log).is_empty());
    shell.handle.shutdown();
}

#[test]
fn the_details_of_a_failed_call_are_in_the_row_the_screen_reads() {
    let (shell, log) = start(json!([{"pattern": "mcp__*", "action": "allow"}]));
    // The server that worked when it was saved leaves now.
    std::fs::write(shell.profile.0.join("fake.break"), "").unwrap();
    ask(&shell, "도구를 써 줘", false).unwrap();
    let (id, _) = ended_with(&shell, 1);
    let result = mcp_results(&shell, &id).remove(0);
    assert_eq!(result["isError"], true);
    assert!(
        text_of(&result).starts_with("MCP 서버 'fake'에 닿지 못했습니다("),
        "{result}"
    );
    assert_eq!(
        result["details"],
        json!({"open_settings": true, "server": SERVER, "reason": "start"})
    );
    // The same row, by its id.
    let row = fields(
        send_outcome(
            &shell.handle,
            json!({"type": "ai_session_row", "conversation_id": id,
                "id": result["id"]}),
        )
        .unwrap(),
    );
    assert_eq!(row["row"]["details"], result["details"]);
    shell.handle.shutdown();
    assert_gone(&log_text(&log), pids(&log_text(&log)).len());
}

#[test]
fn closing_the_application_ends_the_server_of_a_conversation() {
    let (shell, log) = start(json!([{"pattern": "mcp__fake__*", "action": "allow"}]));
    ask(&shell, "도구를 써 줘", false).unwrap();
    ended_with(&shell, 1);
    assert_eq!(alive(&log).len(), 1);
    shell.handle.shutdown();
    assert_gone(&log_text(&log), 1);
}

#[test]
fn a_session_that_cannot_ask_runs_only_the_tools_a_rule_allows() {
    let (shell, log) = start(json!([]));
    let make = |name: &str| {
        create_routine(
            &shell.handle,
            name,
            json!({"kind": "daily", "time": "09:00", "weekdays": null}),
            json!("new"),
            "read",
        )
        .unwrap();
        let ai = state(&shell.handle).1;
        routine(&ai, name)["id"].as_str().unwrap().to_owned()
    };
    let first = make("점검");
    send(
        &shell.handle,
        json!({"type": "ai_routine_run_now", "id": first}),
    )
    .unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["routines"]["running"].is_null() && runs(ai, "점검").len() == 1
    });
    let made = runs(&ai, "점검")[0]["conversation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // No rule: the question of the policy is answered "no" at
    // once, as the model reads it.
    let refused = mcp_results(&shell, &made).remove(0);
    assert_eq!(refused["isError"], true);
    assert_eq!(
        text_of(&refused),
        format!("Permission denied: tool '{TOOL}' usage is blocked by policy")
    );
    assert_eq!(logged(&log, "call "), 0);
    assert!(alive(&log).is_empty());

    // The first run's result starts a turn in its home conversation. That
    // session can ask, so answer its approval before changing the rule.
    let home = routine(&ai, "점검")["home_conversation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        let attention = &ai["tasks"]["attention"]["session"];
        attention["conversation_id"] == home.as_str() && attention["kind"] == "approval"
    });
    send(
        &shell.handle,
        json!({"type": "ai_session_resolve", "conversation_id": home,
            "suspension_id": ai["tasks"]["attention"]["session"]["suspension_id"],
            "response": {"verdict": "deny", "always": false}}),
    )
    .unwrap();

    // With a rule the same run goes through.
    send(
        &shell.handle,
        json!({"type": "ai_permission_settings_set",
            "tool_rules": [{"pattern": "mcp__fake__*", "action": "allow"}]}),
    )
    .unwrap();
    send(
        &shell.handle,
        json!({"type": "ai_routine_run_now", "id": first}),
    )
    .unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["routines"]["running"].is_null() && runs(ai, "점검").len() == 2
    });
    let second = runs(&ai, "점검")
        .iter()
        .map(|run| run["conversation_id"].as_str().unwrap().to_owned())
        .find(|conversation| *conversation != made)
        .unwrap();
    let done = mcp_results(&shell, &second).remove(0);
    assert_eq!(done["isError"], false, "{done}");
    assert!(text_of(&done).contains(MCP_TEXT));
    // The home conversation of the routine takes the result of
    // each run in a turn of its own (docs/CEF_R10_ROUTINES.md,
    // 6.2), and its session is a second user of the server:
    // both turns are over before the processes are counted.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let rows = all_rows(&shell, &home);
        let notices = rows
            .iter()
            .filter(|row| row["kind"] == "routine_notification")
            .count();
        let ai = state(&shell.handle).1;
        let status = ai["tasks"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["conversation_id"] == home.as_str())
            .map(|item| item["status"].clone());
        if notices == 2 && status == Some(json!("idle")) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the home conversation did not settle: {notices} notices, {status:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    shell.handle.shutdown();
    assert_gone(&log_text(&log), 2);
}
