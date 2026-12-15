//! Tests of the MCP tools in a run (docs/CEF_R6_MCP_TOOLS.md, 5.1):
//! `search_tools`, the permission of a tool nobody has a rule for, the
//! state a session keeps and the prompt.

use super::super::tools::mcp::fake::{ok, server, text_item, tool, FakeMcp};
use super::super::tools::mcp::McpHost;
use super::r4::{account_permission, allow, answer, deny, stored, waiting};
use super::*;

fn schema() -> Value {
    json!({"type": "object", "properties": {"text": {"type": "string"}}})
}

/// A server `docs` with the tools `echo` and `add`.
fn docs_host() -> Arc<FakeMcp> {
    let host = FakeMcp::with(vec![server(
        "docs",
        3,
        vec![
            tool("echo", "Repeats the text it is given", schema()),
            tool("add", "Adds numbers", schema()),
        ],
    )]);
    host.answer("echo", ok(vec![text_item("echo: hi")]));
    host
}

fn with_mcp(root: TestDir, steps: Vec<Step>, host: &Arc<FakeMcp>) -> Harness {
    let host = Arc::clone(host) as Arc<dyn McpHost>;
    Harness::at(root, steps, move |options| options.mcp = Some(host))
}

fn tool_names(request: &super::super::provider::ProviderRequest) -> Vec<String> {
    request.tools.iter().map(|tool| tool.name.clone()).collect()
}

fn search(id: &str) -> Step {
    Step::tool_call(id, "search_tools", json!({"query": "echo"}))
}

fn echo(id: &str, text: &str) -> Step {
    Step::tool_call(id, "mcp__docs__echo", json!({"text": text}))
}

#[test]
fn a_session_without_a_server_has_neither_search_tools_nor_the_sentence() {
    let harness = Harness::new(vec![Step::text("안녕")]);
    harness.session("s1");
    harness.run("s1", "hi");
    let request = &harness.provider.requests()[0];
    assert!(!tool_names(request)
        .iter()
        .any(|name| name == "search_tools" || name.starts_with("mcp__")));
    let prompt = format!("{}{}", request.system_shared, request.system_session);
    assert!(!prompt.contains("MCP settings"));
    assert!(!prompt.contains("search_tools"));

    // A host whose servers have no tools is the same.
    let host = FakeMcp::with(vec![server("docs", 1, vec![])]);
    let harness = with_mcp(TestDir::new(), vec![Step::text("안녕")], &host);
    harness.session("s1");
    harness.run("s1", "hi");
    assert!(!tool_names(&harness.provider.requests()[0])
        .iter()
        .any(|name| name == "search_tools"));
}

#[test]
fn search_tools_loads_a_tool_that_asks_once_and_is_remembered() {
    let host = docs_host();
    let harness = with_mcp(
        TestDir::new(),
        vec![
            search("c1"),
            echo("c2", "hi"),
            echo("c3", "again"),
            Step::text("끝"),
        ],
        &host,
    );
    let dir = harness.session("s1");
    harness.prompt("s1", "echo를 써 줘");

    // The call that no rule covers waits for the user, in guard mode, with
    // the arguments to read.
    let asked = waiting(&harness, "s1");
    assert_eq!(asked["tool_call_id"], "c2");
    assert_eq!(
        asked["request"],
        json!({"type": "tool", "name": "mcp__docs__echo", "title": "docs: echo",
            "args": "{\n  \"text\": \"hi\"\n}"})
    );
    assert!(host.calls.lock().unwrap().is_empty());
    answer(&harness, "s1", &asked, allow(true));
    harness.wait("s1");

    let rows = harness.rows("s1");
    let done = results(&rows);
    assert_eq!(done.len(), 3);
    assert!(!done[0].1 && done[0].2.contains("\"mcp__docs__echo\""));
    assert!(!done[0].2.contains("mcp__docs__add"));
    assert_eq!(
        (done[1].1, done[1].2.as_str()),
        (false, "echo: hi"),
        "{done:?}"
    );
    assert_eq!((done[2].1, done[2].2.as_str()), (false, "echo: hi"));
    // "Do not ask again" made the rule of that tool: no second card.
    assert_eq!(
        stored(&dir)["permission"]["rules"]["approved"],
        json!([{"type": "tool", "name": "mcp__docs__echo"}])
    );
    assert_eq!(host.calls.lock().unwrap().len(), 2);
    assert_eq!(host.calls.lock().unwrap()[0].0, "s1");

    // What the model was given: only `search_tools` at first, the loaded
    // tool from the next call on, `search_tools` while `add` is left.
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(tool_names(&requests[0]).last().unwrap(), "search_tools");
    assert!(!tool_names(&requests[0]).contains(&"mcp__docs__echo".to_owned()));
    let second = tool_names(&requests[1]);
    assert!(second.contains(&"search_tools".to_owned()));
    assert!(second.contains(&"mcp__docs__echo".to_owned()));
    assert!(!second.contains(&"mcp__docs__add".to_owned()));
    let spec = requests[1]
        .tools
        .iter()
        .find(|spec| spec.name == "mcp__docs__echo")
        .unwrap();
    assert_eq!(spec.description, "Repeats the text it is given");
    assert_eq!(spec.parameters, schema());
    // The prompt has the sentence about a server that cannot be reached.
    let prompt = format!(
        "{}{}",
        requests[0].system_shared, requests[0].system_session
    );
    assert!(prompt.contains("reconnect the server in the MCP settings"));
    // The session keeps what was loaded.
    assert_eq!(
        stored(&dir)["tool_state"]["loaded_mcp_tools"],
        json!(["mcp__docs__echo"])
    );
    // The catalog was read once for the run, not once per model call.
    assert_eq!(
        host.catalog_reads.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[test]
fn a_loaded_tool_is_there_again_after_a_restart_and_a_gone_one_is_dropped() {
    let host = docs_host();
    let harness = with_mcp(
        TestDir::new(),
        vec![search("c1"), Step::text("찾았습니다")],
        &host,
    );
    let dir = harness.session("s1");
    harness.run("s1", "찾아 줘");
    assert_eq!(
        stored(&dir)["tool_state"]["loaded_mcp_tools"],
        json!(["mcp__docs__echo"])
    );
    let Harness { root, runtime, .. } = harness;
    drop(runtime);

    // Next start: `echo` is in the first request.
    let harness = with_mcp(root, vec![Step::text("다시")], &host);
    harness.run("s1", "계속");
    assert!(tool_names(&harness.provider.requests()[0]).contains(&"mcp__docs__echo".to_owned()));
    assert_eq!(
        host.catalog_reads.load(std::sync::atomic::Ordering::SeqCst),
        2
    );

    // The server lost the tool: the name leaves the session.
    host.catalog.lock().unwrap().servers[0]
        .tools
        .retain(|tool| tool.name != "echo");
    harness.provider.push(Step::text("또"));
    harness.run("s1", "또 계속");
    let requests = harness.provider.requests();
    assert!(!tool_names(requests.last().unwrap()).contains(&"mcp__docs__echo".to_owned()));
    assert_eq!(stored(&dir)["tool_state"]["loaded_mcp_tools"], json!([]));
}

#[test]
fn the_catalog_of_a_run_is_fixed_while_the_run_goes_on() {
    let host = docs_host();
    let harness = with_mcp(
        TestDir::new(),
        vec![search("c1"), echo("c2", "x"), Step::text("끝")],
        &host,
    );
    harness.session("s1");
    // The server loses its tools after the run began: the run keeps its
    // snapshot, so the call still goes to the host.
    harness.prompt("s1", "echo");
    let asked = waiting(&harness, "s1");
    host.catalog.lock().unwrap().servers[0].tools.clear();
    answer(&harness, "s1", &asked, allow(false));
    harness.wait("s1");
    assert_eq!(host.calls.lock().unwrap().len(), 1);
    assert_eq!(
        host.catalog_reads.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[test]
fn rules_decide_before_the_default_and_the_mode_does_not_matter() {
    // `mcp__docs__*` allows the server's tools: no card, even read-only.
    let root = TestDir::new();
    account_permission(
        &root,
        json!({"rules": {"allow": [{"type": "tool", "name": "mcp__docs__*"}]}}),
    );
    let host = docs_host();
    let harness = with_mcp(
        root,
        vec![search("c1"), echo("c2", "hi"), Step::text("끝")],
        &host,
    );
    harness.session_with("s1", PermissionMode::ReadOnly, None);
    harness.run("s1", "echo");
    assert_eq!(results(&harness.rows("s1"))[1].2, "echo: hi");

    // No rule: every mode asks. Full access too.
    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::Guard,
        PermissionMode::FullAccess,
    ] {
        let host = docs_host();
        let harness = with_mcp(
            TestDir::new(),
            vec![search("c1"), echo("c2", "hi"), Step::text("끝")],
            &host,
        );
        harness.session_with("s1", mode, None);
        harness.prompt("s1", "echo");
        let asked = waiting(&harness, "s1");
        assert_eq!(asked["request"]["name"], "mcp__docs__echo", "{mode:?}");
        // Refusing is remembered as a refusal of that tool only.
        answer(&harness, "s1", &asked, deny(false));
        harness.wait("s1");
        assert_eq!(
            results(&harness.rows("s1"))[1],
            (
                "c2".to_owned(),
                true,
                "Permission denied: tool 'mcp__docs__echo' usage is blocked by user".to_owned()
            )
        );
        assert!(host.calls.lock().unwrap().is_empty());
    }

    // A default of the settings is the user's own choice and wins over it.
    let root = TestDir::new();
    account_permission(&root, json!({"rules": {"default": "allow"}}));
    let host = docs_host();
    let harness = with_mcp(
        root,
        vec![search("c1"), echo("c2", "hi"), Step::text("끝")],
        &host,
    );
    harness.session("s1");
    harness.run("s1", "echo");
    assert_eq!(host.calls.lock().unwrap().len(), 1);
}

#[test]
fn a_session_that_cannot_ask_runs_only_what_a_rule_allows() {
    let root = TestDir::new();
    account_permission(
        &root,
        json!({"rules": {"allow": [{"type": "tool", "name": "mcp__docs__add"}]}}),
    );
    let host = docs_host();
    host.answer("add", ok(vec![text_item("3")]));
    let harness = with_mcp(
        root,
        vec![
            Step::tool_call("c1", "search_tools", json!({"query": "docs"})),
            echo("c2", "hi"),
            Step::tool_call("c3", "mcp__docs__add", json!({})),
            Step::text("끝"),
        ],
        &host,
    );
    harness
        .runtime
        .create_session(NewSession {
            id: "r1".into(),
            project_id: None,
            model: model(),
            permission_mode: Some(PermissionMode::Guard),
            final_confirm: false,
            routine_id: Some("r_0123".into()),
            permission: Default::default(),
        })
        .unwrap();
    harness.run("r1", "루틴");
    let done = results(&harness.rows("r1"));
    assert_eq!(
        done[1],
        (
            "c2".to_owned(),
            true,
            "Permission denied: tool 'mcp__docs__echo' usage is blocked by policy".to_owned()
        )
    );
    assert_eq!((done[2].1, done[2].2.as_str()), (false, "3"));
    assert_eq!(host.calls.lock().unwrap().len(), 1);
}

#[test]
fn a_failure_of_the_server_reaches_the_row_with_its_details() {
    let host = docs_host();
    host.answer("echo", Err(super::super::tools::mcp::McpCallError::Auth));
    let root = TestDir::new();
    account_permission(
        &root,
        json!({"rules": {"allow": [{"type": "tool", "name": "mcp__*"}]}}),
    );
    let harness = with_mcp(
        root,
        vec![search("c1"), echo("c2", "hi"), Step::text("끝")],
        &host,
    );
    harness.session("s1");
    harness.run("s1", "echo");
    let rows = harness.rows("s1");
    let row = rows
        .iter()
        .find(|row| row["toolCallId"] == "c2")
        .expect("the result row");
    assert_eq!(row["isError"], true);
    assert_eq!(
        row["details"],
        json!({"open_settings": true, "server": "docs", "reason": "auth"})
    );
    assert!(text_of(row).contains("인증을 요구합니다"));
}

#[test]
fn deleting_a_conversation_closes_its_connections() {
    let host = docs_host();
    let harness = with_mcp(TestDir::new(), vec![Step::text("안녕")], &host);
    harness.session("s1");
    harness.run("s1", "hi");
    harness.runtime.delete_session("s1", None).unwrap();
    assert_eq!(host.closed.lock().unwrap().clone(), ["s1"]);
}

#[test]
fn a_call_with_a_wrong_argument_goes_to_the_server_which_checks_it() {
    // The runtime does not check the arguments of an MCP tool against the
    // schema of the server: it passes them on.
    let host = docs_host();
    let root = TestDir::new();
    account_permission(
        &root,
        json!({"rules": {"allow": [{"type": "tool", "name": "mcp__*"}]}}),
    );
    let harness = with_mcp(
        root,
        vec![
            search("c1"),
            Step::tool_call("c2", "mcp__docs__echo", json!({"text": 5})),
            Step::text("끝"),
        ],
        &host,
    );
    harness.session("s1");
    harness.run("s1", "echo");
    assert_eq!(host.calls.lock().unwrap()[0].4, json!({"text": 5}));
}

#[test]
fn the_default_of_an_mcp_tool_is_one_constant_and_leaves_other_tools_alone() {
    use super::super::gate::{ApprovalRequest, MCP_ARGS_MAX_CHARS};
    use super::super::permission::{
        FileRoots, PermissionEvaluator, PermissionRequest, PermissionRules, RuleDefault, Verdict,
        MCP_DEFAULT,
    };
    assert_eq!(MCP_DEFAULT, RuleDefault::Ask);
    let args = json!({});
    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::Guard,
        PermissionMode::FullAccess,
    ] {
        let evaluator =
            PermissionEvaluator::new(mode, &FileRoots::default(), PermissionRules::default());
        let named = |name: &str| evaluator.evaluate(&PermissionRequest::Tool { name, args: &args });
        assert_eq!(named("mcp__docs__echo"), Verdict::Ask, "{mode:?}");
        assert_eq!(named("get_time"), Verdict::Allow, "{mode:?}");
        assert_eq!(named("search_tools"), Verdict::Allow, "{mode:?}");
    }

    // The arguments of an approval: indented; cut at 4,000 characters.
    let long = json!({"text": "가".repeat(5_000)});
    let request = PermissionRequest::Tool {
        name: "mcp__docs__echo",
        args: &long,
    };
    let Some(ApprovalRequest::Tool {
        args,
        args_truncated,
        ..
    }) = ApprovalRequest::of(&request, std::path::Path::new(""), None)
    else {
        panic!("a tool request")
    };
    assert!(args_truncated);
    assert_eq!(args.chars().count(), MCP_ARGS_MAX_CHARS);
    assert!(args.starts_with("{\n  \"text\": \"가"));
    // A tool of Naru's own keeps its compact arguments.
    let small = json!({"a": 1});
    let request = PermissionRequest::Tool {
        name: "read_file",
        args: &small,
    };
    assert_eq!(
        serde_json::to_value(ApprovalRequest::of(
            &request,
            std::path::Path::new(""),
            None
        ))
        .unwrap(),
        json!({"type": "tool", "name": "read_file", "title": "read_file", "args": "{\"a\":1}"})
    );
}
