//! Live regression for the installed CLI, exercised by Naru's production MCP client.
use naru_browser::{
    mcp_client::{Call, Config, Mcp, Started},
    profile_control::{
        self, ExecPollReply, ExecStartReply, PipeCommand, PipeReply, ReplEvalReply, ReplResetReply,
    },
    profile_family::{handle_cli_request, Family, Request},
};
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{mpsc, Arc},
    time::Duration,
};

#[test]
#[ignore = "Set NARU_MCP_TEST_CLI to the bundled naru-cli.exe beside memory-model"]
fn installed_cli_serves_profiles_memory_exec_and_repl() {
    let cli = std::env::var_os("NARU_MCP_TEST_CLI").expect("NARU_MCP_TEST_CLI");
    let root = std::env::temp_dir().join(format!("naru-mcp-live-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let profile = root.join("프로필 모음");
    let created = handle_cli_request(
        Some(&profile),
        Request::Create {
            name: "연구".into(),
        },
        |_| panic!("Creating the fixture profile must not open a browser"),
    )
    .unwrap();
    let named_id = created["created"].as_str().unwrap();
    let (_, named) = Family::of(&profile)
        .unwrap()
        .member_for_read(Some(named_id))
        .unwrap();
    let write_memory = |dir: &Path, text: &str, enabled: bool| {
        let ai = dir.join("naru/ai");
        fs::create_dir_all(&ai).unwrap();
        let data = json!({"version":1,"enabled":enabled,"items":[{
            "id":"m_11111111111111111111111111111111","text":text,"enabled":true,
            "created_at_ms":1,"updated_at_ms":1,"source":{"kind":"user"}
        }],"trash":[]});
        fs::write(ai.join("memory.json"), data.to_string()).unwrap();
    };
    let backup = "백업한 데이터를 복원하는 절차";
    let repair = "휴대전화 액정이 깨졌을 때 화면 수리하는 방법";
    write_memory(&profile, backup, true);
    write_memory(&named, repair, true);

    let session_id = "12345678-1234-4abc-8def-1234567890ab";
    let pipe_server = profile_control::serve_with_dev(
        &named,
        |_, _| Ok(()),
        move |cmd, id| match cmd {
            PipeCommand::ExecStart {
                session_id: sid, ..
            } => Ok(PipeReply::ExecStarted(ExecStartReply {
                session_id: sid.clone().unwrap_or_else(|| id.to_owned()),
                run_id: "live_run".into(),
                turn_id: "live_turn".into(),
                resumed: sid.is_some(),
            })),
            PipeCommand::ExecPoll { .. } => Ok(PipeReply::ExecPolled(ExecPollReply {
                events: vec![json!({
                    "event": "completed",
                    "session_id": session_id,
                    "answer": "세션 재개 완료"
                })],
                done: true,
            })),
            PipeCommand::ExecCancel { .. } => Ok(PipeReply::ExecCancelled),
            PipeCommand::ReplEval {
                profile_id,
                binding_id,
                reset_context,
                ..
            } => Ok(PipeReply::ReplEvaluated(ReplEvalReply {
                ok: true,
                binding_id: binding_id.unwrap_or_else(|| id.to_owned()),
                profile_id,
                context_reset: reset_context,
                stdout: "42\n".into(),
                value: Some(json!(42)),
                artifacts: Vec::new(),
                error: None,
                timed_out: false,
            })),
            PipeCommand::ReplReset {
                profile_id,
                binding_id,
            } => Ok(PipeReply::ReplResetDone(ReplResetReply {
                binding_id,
                profile_id,
                context_reset: true,
            })),
        },
    )
    .unwrap();

    let config = Command::new(&cli)
        .arg("--profile")
        .arg(&named)
        .args(["mcp", "config"])
        .output()
        .unwrap();
    assert!(config.status.success());
    let config: Value = serde_json::from_slice(&config.stdout).unwrap();
    let server = &config["mcpServers"]["naru"];
    let command = std::iter::once(&server["command"])
        .chain(server["args"].as_array().unwrap())
        .map(|part| format!("\"{}\"", part.as_str().unwrap()))
        .collect::<Vec<_>>()
        .join(" ");
    let client = Mcp::load(&root.join("client"), Config::default());
    let (tx, rx) = mpsc::channel();
    client.set_sink(Arc::new(move |e| {
        if let Some(done) = e.done {
            let _ = tx.send(done);
        }
    }));
    let input = serde_json::from_value(
        json!({"enabled":true,"transport":{"kind":"stdio","command_line":command}}),
    )
    .unwrap();
    let saved = match client.save(None, "naru", input, None).unwrap() {
        Started::Done(value) => value,
        Started::Job(id) => {
            let (done, result) = rx.recv_timeout(Duration::from_secs(25)).unwrap();
            assert_eq!(done, id);
            result.unwrap()
        }
    };
    assert_eq!(saved["enabled"], true, "{saved}");
    let catalog = client.catalog();
    let connected = &catalog.servers[0];
    assert_eq!(
        connected
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        [
            "browser_profiles",
            "memory_search",
            "projects_list",
            "sessions_list",
            "routines_list",
            "channels_status",
            "vault_status",
            "remote_devices_list",
            "exec",
            "repl",
        ]
    );
    let session = client.open_session("naru");
    let call = |tool: &str, args: Value| {
        session
            .call(&Call {
                epoch: connected.epoch,
                tool,
                arguments: args.as_object().unwrap(),
                timeout: None,
                cancelled: &|| false,
            })
            .unwrap()
    };
    let payload = |tool: &str, args: Value| {
        let output = call(tool, args);
        assert!(!output.is_error, "{:?}", output.content);
        serde_json::from_str::<Value>(output.content[0].text.as_deref().unwrap()).unwrap()
    };
    let listings = payload("browser_profiles", json!({}));
    let profiles = listings["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 2);
    assert!(profiles
        .iter()
        .any(|p| p["current"] == true && p["id"] == named_id));
    let query = json!({"query":"핸드폰 액정이 부서졌을 때 고치는 방법","limit":1});
    let result = payload("memory_search", query.clone());
    assert_eq!(result["profile_id"], named_id);
    assert_eq!(result["hits"][0]["text"], repair);
    let other = payload(
        "memory_search",
        json!({"profile_id":"default","query":"백업 데이터는 어떻게 복구해?"}),
    );
    assert_eq!(other["hits"][0]["text"], backup);
    assert!(!other.to_string().contains(repair));
    assert!(
        call(
            "memory_search",
            json!({"profile_id":"../다른 폴더","query":"복원"})
        )
        .is_error
    );

    let resumed = payload(
        "exec",
        json!({"prompt":"재개 질문","session_id":session_id,"permission_mode":"read-only"}),
    );
    assert_eq!(resumed["resumed"], true);
    assert_eq!(resumed["answer"], "세션 재개 완료");

    let evaluated = payload("repl", json!({"script":"40 + 2"}));
    assert_eq!(evaluated["value"], 42);

    write_memory(&named, repair, false);
    let before = fs::read(named.join("naru/ai/memory.json")).unwrap();
    assert_eq!(payload("memory_search", query)["hits"], json!([]));
    assert_eq!(fs::read(named.join("naru/ai/memory.json")).unwrap(), before);
    session.close();
    client.shutdown();
    drop(pipe_server);
    fs::remove_dir_all(root).unwrap();
}
