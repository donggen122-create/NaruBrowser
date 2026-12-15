use super::*;
use crate::agent_contract::{
    BrowserCall, BrowserResult, Effect, ErrorCode, ListTabsResult, TabInfo, ToolError, ToolResult,
    ToolStatus,
};
use std::{os::windows::fs::OpenOptionsExt, sync::atomic::Ordering};

const TAB: &str = "t_32c2999e-6015-4264-af75-418073ed7609";
const FIXTURE_WAIT: Duration = Duration::from_secs(15);

#[test]
#[ignore = "requires the account-free fake CLI and console companion"]
fn claude_scoped_native_job_preserves_rpc_ids_and_revokes_pending_approval_on_cancel() {
    let fixture = |key| {
        let path = PathBuf::from(std::env::var_os(key).expect("set the fixture executable"));
        assert!(path.is_absolute() && path.is_file());
        path
    };
    let executable = fixture("NARU_TEST_FAKE_CLI_EXE");
    let helper = fixture("NARU_TEST_MCP_HELPER_EXE");
    let private = Workspace::new("").unwrap();
    let root = private.work().join("ai");
    fs::create_dir_all(root.join("claude")).unwrap();
    fs::write(root.join("NARU_SYNTHETIC_CLAUDE_JOB"), []).unwrap();
    let system = "합성 지침\n".repeat(6_000);

    for input in ["합성 읽기", "합성 읽기 취소"] {
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let cancel = Arc::new(Cancel::default());
            let process_cancel = cancel.clone();
            let submit: ScopedToolSubmit = Box::new(move |request, live| {
                let (reply, result) = mpsc::sync_channel(1);
                tx.send((request, live, reply)).unwrap();
                result
            });
            let run = scope.spawn(|| {
                let mut streamed = String::new();
                let framed = crate::ai::claude::encode_stream_user_frame(input, Vec::new()).unwrap();
                let result = stream_scoped_with_cli(
                    &executable,
                    &helper,
                    &root,
                    "sonnet",
                    crate::agent_contract::AgentMode::Read,
                    &system,
                    Some("high"),
                    framed,
                    0,
                    process_cancel,
                    submit,
                    |text| streamed.push_str(&text),
                );
                (result, streamed)
            });
            let (list, list_live, reply) = rx.recv_timeout(FIXTURE_WAIT).unwrap();
            assert!(matches!(list.call, BrowserCall::ListTabs(_)));
            assert_eq!(list.provider_call_id.as_deref(), Some("toolu-scoped-list"));
            assert!(list_live.load(Ordering::Acquire));
            if input.ends_with("취소") {
                cancel.set();
                let (result, _) = run.join().unwrap();
                assert_eq!(result.unwrap_err(), crate::ai::CANCELLED);
                assert!(!list_live.load(Ordering::Acquire));
                assert!(reply
                    .send(ToolResult::failed(
                        &list,
                        ToolStatus::Cancelled,
                        Effect::None,
                        ToolError::new(ErrorCode::Cancelled),
                    ))
                    .is_err());
                fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(root.join("cancel-scoped.lock"))
                    .unwrap();
            } else {
                reply
                    .send(ToolResult::ok(
                        &list,
                        Effect::None,
                        BrowserResult::ListTabs(ListTabsResult {
                            tabs: vec![TabInfo {
                                tab_ref: TAB.into(),
                                title: "fixture".into(),
                                url: "https://fixture.invalid/".into(),
                                document_ref: None,
                                loading: false,
                                active: true,
                            }],
                        }),
                    ))
                    .unwrap();
                let (inspect, inspect_live, reply) = rx.recv_timeout(FIXTURE_WAIT).unwrap();
                assert_eq!(inspect.run, list.run);
                assert_eq!(
                    inspect.provider_call_id.as_deref(),
                    Some("toolu-scoped-inspect")
                );
                assert!(
                    matches!(&inspect.call, BrowserCall::InspectTab(args) if args.tab_ref == TAB)
                );
                assert!(!list_live.load(Ordering::Acquire));
                assert!(inspect_live.load(Ordering::Acquire));
                reply
                    .send(ToolResult::failed(
                        &inspect,
                        ToolStatus::Denied,
                        Effect::None,
                        ToolError::new(ErrorCode::UserDenied),
                    ))
                    .unwrap();
                let (result, streamed) = run.join().unwrap();
                let reply = result.unwrap();
                assert_eq!(reply.text, "응답");
                assert_eq!(reply.finish, FinishReason::Length);
                assert_eq!(reply.usage.unwrap().total_tokens, Some(16));
                assert_eq!(streamed, "응답");
                assert!(!inspect_live.load(Ordering::Acquire));
            }
            assert!(!root.join("claude/.credentials.json").exists());
        });
    }
}
