// Included only by claude_agent's cfg(test) module after 0.5 integration.
use super::*;
use crate::agent_contract::{
    mcp_tools, new_opaque_ref, BrowserCall, BrowserResult, Effect, FrameScope, InspectResult,
    ListTabsResult, RefKind, TabInfo,
};
use serde_json::{json, Value};
use std::{
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::atomic::AtomicUsize,
};

const TAB: &str = "t_32c2999e-6015-4264-af75-418073ed7609";
const FIXTURE_WAIT: Duration = Duration::from_secs(10);

fn fixture_exe(key: &str) -> PathBuf {
    let value = std::env::var_os(key).expect("set the documented fixture executable variables");
    checked_exe(Path::new(&value)).expect("fixture executable must be an existing absolute .exe")
}

fn fixture_env() -> Vec<(OsString, OsString)> {
    // No auth/provider/profile variables enter the account-free fixture.
    ["SystemRoot", "WINDIR", "TEMP", "TMP"]
        .into_iter()
        .filter_map(|key| std::env::var_os(key).map(|value| (key.into(), value)))
        .collect()
}

fn successful_dispatch(calls: Arc<AtomicUsize>) -> ScopedToolSubmit {
    Box::new(move |request, _live| {
        calls.fetch_add(1, Ordering::SeqCst);
        let data = match &request.call {
            BrowserCall::ListTabs(_) => BrowserResult::ListTabs(ListTabsResult {
                tabs: vec![TabInfo {
                    tab_ref: TAB.into(),
                    title: "fixture-한글".into(),
                    url: "https://fixture.invalid/".into(),
                    document_ref: None,
                    loading: false,
                    active: true,
                }],
            }),
            BrowserCall::InspectTab(args) => BrowserResult::InspectTab(InspectResult {
                tab_ref: args.tab_ref.clone(),
                document_ref: new_opaque_ref(RefKind::Document),
                snapshot_ref: new_opaque_ref(RefKind::Snapshot),
                url: "https://fixture.invalid/".into(),
                title: "fixture-한글".into(),
                scope: FrameScope::MainFrame,
                nodes: vec![],
                truncated: false,
                omitted_frames: 0,
            }),
            _ => panic!("fixture dispatched an unregistered tool"),
        };
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(ToolResult::ok(&request, Effect::None, data))
            .unwrap();
        rx
    })
}

fn bridge(helper: &Path, dispatch: ScopedToolSubmit) -> (AgentBridge, Arc<Cancel>) {
    let cancel = Arc::new(Cancel::default());
    let bridge = AgentBridge::start(
        RunKey::new(1),
        ToolSet::new(&["list_tabs", "inspect_tab"]).unwrap(),
        helper,
        Instant::now() + Duration::from_secs(30),
        cancel.clone(),
        dispatch,
    )
    .unwrap();
    (bridge, cancel)
}

fn launch(bridge: &mut AgentBridge, mode: &str) -> (AgentChild, Receiver<Value>) {
    let (child, events, input) = launch_with_input(bridge, mode);
    drop(input);
    (child, events)
}

fn launch_with_input(bridge: &mut AgentBridge, mode: &str) -> (AgentChild, Receiver<Value>, File) {
    let executable = fixture_exe("NARU_TEST_FAKE_CLI_EXE");
    let args = [
        "--mode".into(),
        mode.into(),
        "--config".into(),
        bridge.mcp_config_json().into(),
    ];
    let mut child = bridge
        .spawn_cli(
            &executable,
            Path::new(env!("CARGO_MANIFEST_DIR")),
            &args,
            &fixture_env(),
        )
        .unwrap();
    let (mut stdin, mut stdout, stderr) = child.take_stdio().unwrap();
    assert!(child.take_stdio().is_none());
    if !["wrong-token", "partial-frame"].contains(&mode) {
        stdin
            .write_all("{\"fixture_stdin\":\"한글\"}\n".as_bytes())
            .unwrap();
    }
    drop(stderr);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut decoder = Lines::default();
        let mut buffer = [0; 4096];
        loop {
            let Ok(size) = stdout.read(&mut buffer) else {
                return;
            };
            if size == 0 {
                return;
            }
            for byte in &buffer[..size] {
                match decoder.push(*byte) {
                    Ok(Some(frame)) => {
                        let Ok(value) = serde_json::from_slice(&frame) else {
                            return;
                        };
                        if tx.send(value).is_err() {
                            return;
                        }
                    }
                    Ok(None) => {}
                    Err(_) => return,
                }
            }
        }
    });
    (child, rx, stdin)
}

fn event(rx: &Receiver<Value>, name: &str) -> Value {
    let event = rx
        .recv_timeout(FIXTURE_WAIT)
        .expect("fixture event timeout or malformed stdout");
    assert_eq!(event["fixture"], name);
    event
}

fn observe_read(bridge: &AgentBridge, id: &str, name: &str, arguments: &str) {
    bridge
        .observe_tool_use(id, name, serde_json::from_str(arguments).unwrap())
        .unwrap();
}

fn process(event: &Value, field: &str) -> Handle {
    let pid = event[field].as_u64().unwrap() as u32;
    unsafe {
        Handle::from_win(
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            )
            .unwrap(),
        )
        .unwrap()
    }
}

fn failure(bridge: &AgentBridge, expected: BridgeFailure) {
    let deadline = Instant::now() + FIXTURE_WAIT;
    loop {
        match bridge.check() {
            Err(actual) => {
                assert_eq!(actual, expected);
                return;
            }
            Ok(_) if Instant::now() < deadline => thread::sleep(POLL),
            Ok(_) => panic!("fixture bridge did not fail by its deadline"),
        }
    }
}

fn assert_empty_job(job: &RunJob) {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    unsafe {
        QueryInformationJobObject(
            Some(job.0.raw()),
            JobObjectBasicAccountingInformation,
            (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
            size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
            None,
        )
        .unwrap();
    }
    assert_eq!(info.ActiveProcesses, 0);
}

#[test]
#[ignore = "requires separately built fake CLI and console companion; no account or network"]
fn windows_fixture_exact_tools_utf8_stdio_and_gated_roundtrip() {
    let helper = fixture_exe("NARU_TEST_MCP_HELPER_EXE");
    let calls = Arc::new(AtomicUsize::new(0));
    let (mut bridge, _) = bridge(&helper, successful_dispatch(calls.clone()));
    let job = bridge.job.clone();
    let secret_hex = bridge.secret.hex();
    assert!(!bridge.mcp_config_json().contains(&secret_hex));
    let (child, events) = launch(&mut bridge, "roundtrip");
    let discovery = event(&events, "discovery");
    let expected: Vec<_> = mcp_tools()
        .into_iter()
        .filter(|tool| ["list_tabs", "inspect_tab"].contains(&tool["name"].as_str().unwrap()))
        .collect();
    assert_eq!(discovery["tools"], json!(expected));
    let peer = process(&discovery, "helper_pid");
    thread::sleep(Duration::from_millis(100));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "CLI gate must precede all dispatch"
    );
    assert_eq!(bridge.check().unwrap(), BridgeHealth::Starting);
    observe_read(
        &bridge,
        "fixture-list",
        "mcp__naru_browser__list_tabs",
        "{}",
    );
    observe_read(
        &bridge,
        "fixture-inspect",
        "mcp__naru_browser__inspect_tab",
        &json!({"tab_ref": TAB}).to_string(),
    );
    bridge.allow_dispatch();
    assert_eq!(bridge.check().unwrap(), BridgeHealth::Ready);
    assert_eq!(event(&events, "done")["calls"], 2);
    let deadline = Instant::now() + FIXTURE_WAIT;
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
    assert_eq!(child.try_wait().unwrap(), Some(0));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    bridge.shutdown().unwrap();
    assert_empty_job(&job);
    assert_eq!(unsafe { WaitForSingleObject(peer.raw(), 0) }, WAIT_OBJECT_0);
}

#[test]
#[ignore = "requires separately built fake CLI and console companion; no account or network"]
fn windows_fixture_missing_tool_use_id_cannot_match_stdout_call() {
    let helper = fixture_exe("NARU_TEST_MCP_HELPER_EXE");
    let calls = Arc::new(AtomicUsize::new(0));
    let (mut bridge, _) = bridge(&helper, successful_dispatch(calls.clone()));
    let job = bridge.job.clone();
    observe_read(
        &bridge,
        "fixture-list",
        "mcp__naru_browser__list_tabs",
        "{}",
    );
    let (_, events) = launch(&mut bridge, "missing-tool-use-id");
    event(&events, "discovery");
    bridge.allow_dispatch();
    failure(&bridge, BridgeFailure::Protocol);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    bridge.shutdown().unwrap();
    assert_empty_job(&job);
}

#[test]
#[ignore = "requires separately built fake CLI and console companion; no account or network"]
fn windows_fixture_cancel_pending_host_read_reaps_cli_and_helper() {
    let helper = fixture_exe("NARU_TEST_MCP_HELPER_EXE");
    let (requests_tx, requests_rx) = mpsc::sync_channel(1);
    let retained = Arc::new(Mutex::new(Vec::new()));
    let keep = retained.clone();
    let dispatch: ScopedToolSubmit = Box::new(move |request, _live| {
        requests_tx.send(request).unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        keep.lock().unwrap().push(tx); // Deliberately never answer the host read.
        rx
    });
    let (mut bridge, cancel) = bridge(&helper, dispatch);
    let job = bridge.job.clone();
    let (child, events) = launch(&mut bridge, "pending-read");
    let discovery = event(&events, "discovery");
    let peer = process(&discovery, "helper_pid");
    bridge.allow_dispatch();
    event(&events, "pending");
    assert!(matches!(
        requests_rx.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    observe_read(
        &bridge,
        "fixture-list",
        "mcp__naru_browser__list_tabs",
        "{}",
    );
    let request = requests_rx.recv_timeout(FIXTURE_WAIT).unwrap();
    assert_eq!(request.provider_call_id.as_deref(), Some("fixture-list"));
    cancel.set();
    failure(&bridge, BridgeFailure::Cancelled);
    bridge.shutdown().unwrap();
    assert_empty_job(&job);
    assert!(child.try_wait().unwrap().is_some());
    assert_eq!(unsafe { WaitForSingleObject(peer.raw(), 0) }, WAIT_OBJECT_0);
}

#[test]
#[ignore = "requires fake CLI and companion; a terminal and exit 0 cannot conceal pending host work"]
fn windows_fixture_terminal_and_exit_zero_with_pending_call_never_complete() {
    let helper = fixture_exe("NARU_TEST_MCP_HELPER_EXE");
    let (requests_tx, requests_rx) = mpsc::sync_channel(1);
    let retained = Arc::new(Mutex::new(Vec::new()));
    let keep = retained.clone();
    let dispatch: ScopedToolSubmit = Box::new(move |request, _live| {
        requests_tx.send(request).unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        keep.lock().unwrap().push(tx);
        rx
    });
    let (mut bridge, _) = bridge(&helper, dispatch);
    let job = bridge.job.clone();
    let (child, events, mut input) = launch_with_input(&mut bridge, "pending-exit");
    let discovery = event(&events, "discovery");
    let peer = process(&discovery, "helper_pid");
    observe_read(
        &bridge,
        "fixture-list",
        "mcp__naru_browser__list_tabs",
        "{}",
    );
    bridge.allow_dispatch();
    event(&events, "pending");
    requests_rx.recv_timeout(FIXTURE_WAIT).unwrap();
    input.write_all(b"{\"exit\":true}\n").unwrap();
    drop(input);
    assert_eq!(event(&events, "terminal")["success"], true);
    let deadline = Instant::now() + FIXTURE_WAIT;
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
    assert_eq!(child.try_wait().unwrap(), Some(0));
    loop {
        match bridge.check() {
            Err(reason) => {
                assert_eq!(reason, BridgeFailure::PeerClosedEarly);
                break;
            }
            Ok(BridgeHealth::Starting) => {
                assert!(Instant::now() < deadline);
                thread::sleep(POLL);
            }
            Ok(_) => {
                panic!("CLI exit cannot publish Ready/PeerClosed while a host call is pending")
            }
        }
    }
    bridge.shutdown().unwrap();
    assert_empty_job(&job);
    assert_eq!(unsafe { WaitForSingleObject(peer.raw(), 0) }, WAIT_OBJECT_0);
}

#[test]
#[ignore = "requires separately built fake CLI; exercises incomplete overlapped frame read"]
fn windows_fixture_cancel_mid_frame_reaps_owned_job() {
    let fake = fixture_exe("NARU_TEST_FAKE_CLI_EXE");
    let calls = Arc::new(AtomicUsize::new(0));
    let (mut bridge, cancel) = bridge(&fake, successful_dispatch(calls.clone()));
    let job = bridge.job.clone();
    let (child, events) = launch(&mut bridge, "partial-frame");
    event(&events, "partial");
    thread::sleep(Duration::from_millis(50));
    cancel.set();
    failure(&bridge, BridgeFailure::Cancelled);
    bridge.shutdown().unwrap();
    assert_empty_job(&job);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(child.try_wait().unwrap().is_some());
}

#[test]
#[ignore = "requires separately built fake CLI; authenticates image/job before bad capability"]
fn windows_fixture_wrong_token_never_dispatches() {
    let fake = fixture_exe("NARU_TEST_FAKE_CLI_EXE");
    let calls = Arc::new(AtomicUsize::new(0));
    let (mut bridge, _) = bridge(&fake, successful_dispatch(calls.clone()));
    let job = bridge.job.clone();
    let (child, _) = launch(&mut bridge, "wrong-token");
    failure(&bridge, BridgeFailure::Handshake);
    bridge.shutdown().unwrap();
    assert_empty_job(&job);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(child.try_wait().unwrap().is_some());
}

struct External(Child);
impl Drop for External {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires separately built fake CLI; unrelated fixture is reaped only by test guard"]
fn windows_fixture_same_image_outside_job_is_rejected_and_not_killed() {
    let fake = fixture_exe("NARU_TEST_FAKE_CLI_EXE");
    let calls = Arc::new(AtomicUsize::new(0));
    let (bridge, _) = bridge(&fake, successful_dispatch(calls.clone()));
    let job = bridge.job.clone();
    let mut outside = External(
        Command::new(&fake)
            .args([
                "--mode",
                "outside-job",
                "--config",
                &bridge.mcp_config_json(),
            ])
            .env_clear()
            .envs(fixture_env())
            .env(TOKEN_ENV, bridge.secret.hex())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .unwrap(),
    );
    failure(&bridge, BridgeFailure::PeerIdentity);
    assert!(outside.0.try_wait().unwrap().is_none());
    bridge.shutdown().unwrap();
    assert_empty_job(&job);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(
        outside.0.try_wait().unwrap().is_none(),
        "run job must not kill unrelated processes"
    );
}

#[test]
#[ignore = "requires separately built fake CLI and companion; exercises blocked stdin and descendant cleanup"]
fn windows_fixture_shutdown_reaps_whole_owned_tree() {
    let helper = fixture_exe("NARU_TEST_MCP_HELPER_EXE");
    let (mut bridge, _) = bridge(&helper, successful_dispatch(Arc::new(AtomicUsize::new(0))));
    let job = bridge.job.clone();
    let (child, events) = launch(&mut bridge, "tree");
    let tree = event(&events, "tree");
    let peer = process(&tree, "helper_pid");
    let descendant = process(&tree, "descendant_pid");
    bridge.shutdown().unwrap();
    assert_empty_job(&job);
    assert!(child.try_wait().unwrap().is_some());
    for process in [&peer, &descendant] {
        assert_eq!(
            unsafe { WaitForSingleObject(process.raw(), 0) },
            WAIT_OBJECT_0
        );
    }
}
