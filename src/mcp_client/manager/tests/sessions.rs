//! The connections of the conversations and the calls of the tools
//! (`docs/CEF_R6_MCP_TOOLS.md`, 5.1), against the fake stdio server and
//! against local HTTP servers. A stdio server writes what happens to it
//! into a log of its own: its process ids, every `initialize`, every call
//! and every cancellation.

use super::*;
use crate::mcp_client::{
    connection::TIMED_OUT,
    session::{Signals, ENDED},
    test_support::{
        assert_gone,
        fake_remote::{HttpServer, Reply, Request},
        pids, process_alive,
    },
    Call, CallError, CallItem, CallOutput, McpHandle, McpSession,
};
use std::{path::PathBuf, thread};

const PIXEL_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// What a fake stdio server wrote about itself.
struct Log(PathBuf);

impl Log {
    fn text(&self) -> String {
        std::fs::read_to_string(&self.0).unwrap_or_default()
    }

    fn lines(&self) -> Vec<String> {
        self.text().lines().map(str::to_owned).collect()
    }

    fn count(&self, line: &str) -> usize {
        self.lines().iter().filter(|found| *found == line).count()
    }

    fn pids(&self) -> Vec<u32> {
        pids(&self.text())
    }

    /// The processes that are still running.
    fn alive(&self) -> Vec<u32> {
        self.pids()
            .into_iter()
            .filter(|pid| process_alive(*pid))
            .collect()
    }

    fn clear(&self) {
        std::fs::write(&self.0, "").unwrap();
    }

    /// Every process the log names has ended.
    fn all_gone(&self, expected: usize) {
        assert_gone(&self.text(), expected);
    }
}

/// Waits until `check` holds.
fn eventually(what: &str, check: impl Fn() -> bool) {
    // Generous: the whole suite runs these beside a thousand other tests,
    // and the fake servers are processes that the machine starts slowly then.
    let limit = Instant::now() + Duration::from_secs(30);
    while !check() {
        assert!(Instant::now() < limit, "not within 30 seconds: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Saves a fake stdio server that is switched on, with a log that begins
/// after the inspection of the save.
fn saved(harness: &Harness, name: &str, mode: FakeMode, env: &[(&str, &str)]) -> Log {
    let log = Log(harness.dir.0.join(format!("fake-{name}.log")));
    let mut values = serde_json::Map::new();
    values.insert("NARU_FAKE_LOG".into(), json!(log.0.to_string_lossy()));
    for (name, value) in env {
        values.insert((*name).to_owned(), json!(value));
    }
    let mut transport = stdio_server(mode);
    transport["env"] = Value::Object(values);
    let saved = harness.save(name, transport);
    assert_eq!(saved["enabled"], true, "{saved}");
    // The server of the inspection has ended.
    assert_gone(&log.text(), log.pids().len());
    log.clear();
    log
}

fn epoch(harness: &Harness, name: &str) -> u64 {
    harness
        .mcp
        .catalog()
        .servers
        .iter()
        .find(|server| server.name == name)
        .unwrap_or_else(|| panic!("{name} is not in the catalog"))
        .epoch
}

fn call_with(
    session: &McpSession,
    epoch: u64,
    tool: &str,
    arguments: Value,
    timeout: Option<Duration>,
    cancelled: &dyn Fn() -> bool,
) -> Result<CallOutput, CallError> {
    session.call(&Call {
        epoch,
        tool,
        arguments: arguments.as_object().expect("an object"),
        timeout,
        cancelled,
    })
}

fn call(
    session: &McpSession,
    epoch: u64,
    tool: &str,
    arguments: Value,
) -> Result<CallOutput, CallError> {
    call_with(session, epoch, tool, arguments, None, &|| false)
}

/// The text of a result that is one text.
fn text(output: &CallOutput) -> &str {
    assert_eq!(output.content.len(), 1, "{output:?}");
    assert_eq!(output.content[0].kind, "text");
    output.content[0].text.as_deref().unwrap()
}

fn echo(session: &McpSession, epoch: u64, said: &str) -> String {
    let output = call(session, epoch, "echo", json!({"text": said})).unwrap();
    text(&output).to_owned()
}

fn protocol_error(code: i64, message: &str) -> CallError {
    CallError::Protocol(format!(
        "MCP 서버가 tools/call 요청을 거절했습니다({code}): {message}"
    ))
}

// ---------------------------------------------------------------- catalog

#[test]
fn the_catalog_lists_the_servers_that_are_on_with_their_cached_tools() {
    fn assert_shared<T: Send + Sync>() {}
    assert_shared::<McpHandle>();
    assert_shared::<McpSession>();

    let harness = Harness::new();
    assert_eq!(harness.mcp.catalog().servers, []);
    harness.save("one", stdio_server(FakeMode::Ok));
    harness.save("two", stdio_server(FakeMode::ToolsRich));
    // Saved, but switched off: its tools could not be listed.
    harness.save("broken", stdio_server(FakeMode::ListFails));
    // Switched on, but its tools were never listed.
    let remote = remote(|_| {});
    harness.save("fresh", oauth_server(&remote));

    let catalog = harness.mcp.catalog();
    let names = |catalog: &crate::mcp_client::Catalog| -> Vec<String> {
        catalog
            .servers
            .iter()
            .map(|server| server.name.clone())
            .collect()
    };
    assert_eq!(names(&catalog), ["one", "two"]);
    let (one, two) = (&catalog.servers[0], &catalog.servers[1]);
    assert_ne!(one.epoch, two.epoch);
    // The tools are whole, input schemas included.
    assert_eq!(
        serde_json::to_value(&one.tools).unwrap(),
        json!([
            {"name": "echo", "title": "Echo", "description": "Echoes the text.",
             "inputSchema": {"type": "object",
                "properties": {"text": {"type": "string"}}, "required": ["text"]}},
            {"name": "add", "description": "Adds two numbers.",
             "inputSchema": {"type": "object", "required": ["a", "b"]}},
            {"name": "now", "inputSchema": {"type": "object"}},
        ])
    );
    assert_eq!(
        two.tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        [
            "echo",
            "add",
            "image",
            "big",
            "fail",
            "struct",
            "resource",
            "slow",
            "stall",
            "stderr-auth"
        ]
    );

    // A handle asks from any thread, and what it opens calls from there.
    let handle = harness.mcp.handle();
    let epoch_of_one = one.epoch;
    let asked = thread::spawn(move || {
        let session = handle.open_session("one");
        // The well-behaved server answers `echo` and `add` and nothing
        // else.
        let said = echo(&session, epoch_of_one, "from a run");
        let sum = call(&session, epoch_of_one, "add", json!({"a": 2, "b": 3})).unwrap();
        let unknown = call(&session, epoch_of_one, "now", json!({})).unwrap_err();
        (
            handle.catalog(),
            said,
            text(&sum).to_owned(),
            sum.is_error,
            unknown,
        )
    })
    .join()
    .unwrap();
    assert_eq!(asked.0, catalog);
    assert_eq!(
        (asked.1.as_str(), asked.2.as_str(), asked.3),
        ("from a run", "5", false)
    );
    assert_eq!(asked.4, protocol_error(-32602, "Unknown tool: now"));

    // Switched off: gone from the catalog. Back on: the same server.
    harness.finish(harness.mcp.enable("one", false)).unwrap();
    assert_eq!(names(&harness.mcp.catalog()), ["two"]);
    harness.finish(harness.mcp.enable("one", true)).unwrap();
    assert_eq!(harness.mcp.catalog(), catalog);
    // Changed: another epoch.
    let mut changed = stdio_server(FakeMode::ToolsRich);
    changed["env"] = json!({"NARU_FAKE_SETTING": "changed-value"});
    harness
        .save_as(Some("two"), "two", json!({"transport": changed}), None)
        .unwrap();
    let after = harness.mcp.catalog();
    assert_eq!(names(&after), ["one", "two"]);
    assert_eq!(after.servers[0].epoch, one.epoch);
    assert_ne!(after.servers[1].epoch, two.epoch);
}

// ---------------------------------------------------------------- stdio

#[test]
fn a_session_connects_with_its_first_call_and_serves_the_calls_after_it() {
    let limits = Limits::default();
    assert_eq!(limits.call, Duration::from_secs(60));
    assert_eq!(limits.session_idle, Duration::from_secs(30 * 60));

    let harness = Harness::new();
    let log = saved(&harness, "rich", FakeMode::ToolsRich, &[]);
    let epoch = epoch(&harness, "rich");
    let session = harness.mcp.open_session("rich");
    assert_eq!(session.server(), "rich");
    // Nothing runs before the first call.
    thread::sleep(Duration::from_millis(100));
    assert_eq!(log.text(), "");

    assert_eq!(echo(&session, epoch, "hello"), "hello");
    let sum = call(&session, epoch, "add", json!({"a": 2, "b": 3.5})).unwrap();
    assert_eq!((text(&sum), sum.is_error), ("5.5", false));
    // The tool itself fails: its words are the result.
    let failed = call(&session, epoch, "add", json!({"a": "2", "b": 3})).unwrap();
    assert_eq!(
        (text(&failed), failed.is_error),
        ("a and b must be numbers", true)
    );
    let failed = call(&session, epoch, "fail", json!({})).unwrap();
    assert_eq!(
        (text(&failed), failed.is_error),
        ("failed on purpose", true)
    );
    assert_eq!(
        call(&session, epoch, "struct", json!({})).unwrap(),
        CallOutput {
            content: Vec::new(),
            structured_content: Some(json!({"answer": 42, "items": ["a", "b"], "setting": null})),
            is_error: false,
        }
    );
    let item = |kind: &str| CallItem {
        kind: kind.into(),
        ..CallItem::default()
    };
    let some = |text: &str| Some(text.to_owned());
    assert_eq!(
        call(&session, epoch, "image", json!({})).unwrap().content,
        [CallItem {
            data: some(PIXEL_PNG),
            mime_type: some("image/png"),
            ..item("image")
        }]
    );
    assert_eq!(
        call(&session, epoch, "resource", json!({}))
            .unwrap()
            .content,
        [
            CallItem {
                uri: some("file:///fake/report.txt"),
                name: some("report.txt"),
                title: some("Report"),
                mime_type: some("text/plain"),
                ..item("resource_link")
            },
            CallItem {
                uri: some("file:///fake/notes.md"),
                mime_type: some("text/markdown"),
                text: some("# Notes\nfrom the fake server"),
                ..item("resource")
            },
            CallItem {
                uri: some("file:///fake/pixel.png"),
                mime_type: some("image/png"),
                data: some(PIXEL_PNG),
                ..item("resource")
            },
            CallItem {
                uri: some("file:///fake/data.bin"),
                mime_type: some("application/octet-stream"),
                data: some("AAECAwQ="),
                ..item("resource")
            },
        ]
    );
    let big = call(&session, epoch, "big", json!({"bytes": 300_000})).unwrap();
    assert_eq!(text(&big).len(), 300_000);
    // The server refuses a call: the connection is what it was.
    assert_eq!(
        call(&session, epoch, "nope", json!({})).unwrap_err(),
        protocol_error(-32602, "Unknown tool: nope")
    );
    assert_eq!(echo(&session, epoch, "still here"), "still here");

    // One process, initialized once, asked ten times with ids of its own.
    let lines = log.lines();
    assert_eq!(lines[1], "initialize");
    assert_eq!(
        lines[2..],
        [
            "call echo id=2",
            "call add id=3",
            "call add id=4",
            "call fail id=5",
            "call struct id=6",
            "call image id=7",
            "call resource id=8",
            "call big id=9",
            "call nope id=10",
            "call echo id=11",
        ]
    );
    assert_eq!(log.alive().len(), 1);

    // The session is dropped: the server leaves when its input closes.
    drop(session);
    log.all_gone(1);
    assert_eq!(log.lines().last().map(String::as_str), Some("eof"));
}

#[test]
fn closing_a_session_ends_the_process_tree_and_the_next_call_connects_again() {
    let harness = Harness::new();
    let log = saved(&harness, "tree", FakeMode::OkWithChild, &[]);
    let epoch = epoch(&harness, "tree");
    let session = harness.mcp.open_session("tree");
    // Nothing to close yet.
    session.close();
    assert_eq!(log.text(), "");

    assert_eq!(echo(&session, epoch, "one"), "one");
    // The server and the child it started.
    let first = log.pids();
    assert_eq!(first.len(), 2, "{}", log.text());
    assert_eq!(log.alive(), first);
    session.close();
    session.close();
    log.all_gone(2);

    assert_eq!(echo(&session, epoch, "two"), "two");
    assert_eq!(echo(&session, epoch, "three"), "three");
    let all = log.pids();
    assert_eq!(all.len(), 4, "{}", log.text());
    assert_eq!(log.alive(), all[2..]);
    assert_eq!(log.count("initialize"), 2);
    drop(session);
    log.all_gone(4);
}

#[test]
fn a_connection_that_breaks_during_a_call_is_replaced_by_the_next_call() {
    let secret = "naru-secret-value-77";
    let harness = Harness::new();
    let log = saved(
        &harness,
        "rich",
        FakeMode::ToolsRich,
        &[("NARU_FAKE_SETTING", secret)],
    );
    let epoch = epoch(&harness, "rich");
    let session = harness.mcp.open_session("rich");

    // What the server was given does not come back in what it answers.
    let failed = call(&session, epoch, "fail", json!({})).unwrap();
    assert_eq!(text(&failed), "failed on purpose (setting [가림])");
    let structured = call(&session, epoch, "struct", json!({})).unwrap();
    assert_eq!(structured.structured_content.unwrap()["setting"], "[가림]");
    assert_eq!(
        echo(&session, epoch, &format!("it said {secret}!")),
        "it said [가림]!"
    );
    assert_eq!(
        call(&session, epoch, secret, json!({})).unwrap_err(),
        protocol_error(-32602, "Unknown tool: [가림]")
    );

    // The server leaves in the middle of a call.
    assert_eq!(
        call(&session, epoch, "stderr-auth", json!({})).unwrap_err(),
        CallError::Unreachable {
            reason: "MCP 서버가 응답을 마치기 전에 종료되었습니다(종료 코드 4).".into()
        }
    );
    log.all_gone(1);
    // The next call has a server of its own.
    assert_eq!(echo(&session, epoch, "again"), "again");
    assert_eq!(log.pids().len(), 2);
    assert_eq!(log.count("initialize"), 2);
    assert_eq!(log.alive().len(), 1);
    drop(session);
    log.all_gone(2);
}

#[test]
fn a_call_has_a_time_limit_and_the_server_is_told_that_it_was_given_up() {
    let harness = Harness::new();
    let log = saved(&harness, "rich", FakeMode::ToolsRich, &[]);
    let epoch = epoch(&harness, "rich");
    let session = harness.mcp.open_session("rich");
    assert_eq!(echo(&session, epoch, "connected"), "connected");

    let started = Instant::now();
    let result = call_with(
        &session,
        epoch,
        "slow",
        json!({"ms": 60_000}),
        Some(Duration::from_millis(600)),
        &|| false,
    );
    let took = started.elapsed();
    assert_eq!(result.unwrap_err(), CallError::Timeout);
    assert!(
        took >= Duration::from_millis(600) && took < Duration::from_secs(3),
        "{took:?}"
    );
    // The request that was given up was cancelled, and the connection is
    // not kept: nobody knows what the server made of it.
    eventually("the server is told", || log.count("cancelled 3") == 1);
    log.all_gone(1);

    assert_eq!(echo(&session, epoch, "again"), "again");
    assert_eq!(log.pids().len(), 2);
    assert_eq!(log.count("initialize"), 2);
    drop(session);
    log.all_gone(2);
}

#[test]
fn a_cancelled_call_returns_at_once_and_the_connection_goes_on() {
    let harness = Harness::new();
    let log = saved(&harness, "rich", FakeMode::ToolsRich, &[]);
    let epoch = epoch(&harness, "rich");
    let session = harness.mcp.open_session("rich");
    assert_eq!(echo(&session, epoch, "connected"), "connected");

    // The run is stopped while the tool works.
    let cancel_after = |accepted: &'static str, wait: Duration| {
        let began = Instant::now();
        let log = &log;
        move || began.elapsed() >= wait && log.count(accepted) == 1
    };
    let started = Instant::now();
    let result = call_with(
        &session,
        epoch,
        "slow",
        json!({"ms": 60_000}),
        None,
        &cancel_after("call slow id=3", Duration::from_millis(300)),
    );
    let took = started.elapsed();
    assert_eq!(result.unwrap_err(), CallError::Cancelled);
    assert!(
        took >= Duration::from_millis(300) && took < Duration::from_millis(1500),
        "{took:?}"
    );
    // The server is told and stops; the same connection takes the next
    // call.
    eventually("the server is told", || log.count("cancelled 3") == 1);
    eventually("the tool stops", || log.count("slow stopped id=3") == 1);
    assert_eq!(echo(&session, epoch, "after"), "after");

    // A server that answers all the same: the late answer is nobody's.
    let result = call_with(
        &session,
        epoch,
        "slow",
        json!({"ms": 400, "ignore_cancel": true}),
        None,
        &cancel_after("call slow id=5", Duration::from_millis(100)),
    );
    assert_eq!(result.unwrap_err(), CallError::Cancelled);
    // The answer to the call that was given up is waiting by now.
    thread::sleep(Duration::from_millis(700));
    assert_eq!(
        echo(&session, epoch, "not the late one"),
        "not the late one"
    );
    assert_eq!(echo(&session, epoch, "nor this"), "nor this");
    assert_eq!(log.count("cancelled 5"), 1);

    // All of it on one connection.
    assert_eq!(log.pids().len(), 1);
    assert_eq!(log.count("initialize"), 1);
    assert_eq!(
        log.lines().last().map(String::as_str),
        Some("call echo id=7")
    );
    assert_eq!(log.alive().len(), 1);
    drop(session);
    log.all_gone(1);

    // A call that was already cancelled does not open a connection.
    let session = harness.mcp.open_session("rich");
    let started = Instant::now();
    let cancelled = || true;
    let result = call_with(
        &session,
        epoch,
        "echo",
        json!({"text": "x"}),
        None,
        &cancelled,
    );
    assert_eq!(result.unwrap_err(), CallError::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(log.pids().len(), 1);
    // The session is as good as new.
    assert_eq!(echo(&session, epoch, "later"), "later");
    let previous_calls = log.lines();
    let result = call_with(
        &session,
        epoch,
        "echo",
        json!({"text": "x"}),
        None,
        &cancelled,
    );
    assert_eq!(result.unwrap_err(), CallError::Cancelled);
    assert_eq!(log.lines(), previous_calls);
    assert_eq!(echo(&session, epoch, "still connected"), "still connected");
    assert_eq!(log.count("initialize"), 2);
    drop(session);
    eventually("every server is gone", || log.alive().is_empty());
}

#[test]
fn a_server_that_reads_no_more_holds_nobody() {
    let harness = Harness::new();
    let log = saved(&harness, "rich", FakeMode::ToolsRich, &[]);
    let epoch = epoch(&harness, "rich");
    let session = harness.mcp.open_session("rich");
    assert_eq!(echo(&session, epoch, "connected"), "connected");

    // The server takes the call and from then on neither answers nor
    // reads. The call is given up; the connection stays.
    let began = Instant::now();
    let result = call_with(&session, epoch, "stall", json!({}), None, &|| {
        began.elapsed() >= Duration::from_millis(200)
    });
    assert_eq!(result.unwrap_err(), CallError::Cancelled);
    assert_eq!(log.alive().len(), 1);

    // More than its input takes at once: the writing waits for a reader
    // that never comes. The call still ends at its limit, and so does the
    // server.
    let started = Instant::now();
    let result = call_with(
        &session,
        epoch,
        "echo",
        json!({"text": "x".repeat(2 * 1024 * 1024)}),
        Some(Duration::from_millis(700)),
        &|| false,
    );
    assert_eq!(result.unwrap_err(), CallError::Timeout);
    assert!(started.elapsed() < Duration::from_secs(4));
    log.all_gone(1);
    // It never saw that call.
    assert_eq!(log.count("call stall id=3"), 1);
    assert_eq!(log.count("call echo id=4"), 0);

    assert_eq!(echo(&session, epoch, "a new server"), "a new server");
    drop(session);
    log.all_gone(2);
}

#[test]
fn a_server_that_was_switched_off_changed_or_deleted_is_refused_at_once() {
    let harness = Harness::new();
    let log = saved(&harness, "rich", FakeMode::ToolsRich, &[]);
    let first = epoch(&harness, "rich");
    let session = harness.mcp.open_session("rich");
    let refused = |epoch: u64| {
        let started = Instant::now();
        let error = call(&session, epoch, "echo", json!({"text": "x"})).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(1));
        error
    };
    assert_eq!(echo(&session, first, "on"), "on");
    assert_eq!(log.alive().len(), 1);

    // Switched off: the connection ends and nothing is started for a call.
    harness.finish(harness.mcp.enable("rich", false)).unwrap();
    log.all_gone(1);
    assert_eq!(refused(first), CallError::Gone);
    assert_eq!(log.pids().len(), 1);
    // Back on with the same settings: the same server as before.
    harness.finish(harness.mcp.enable("rich", true)).unwrap();
    assert_eq!(epoch(&harness, "rich"), first);
    assert_eq!(echo(&session, first, "on again"), "on again");
    assert_eq!(log.pids().len(), 2);

    // Switched off in the middle of a call.
    let (sender, slow) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            let result = call(&session, first, "slow", json!({"ms": 60_000}));
            let _ = sender.send(result);
        });
        eventually("the call is on its way", || {
            log.count("call slow id=3") == 1
        });
        let started = Instant::now();
        harness.finish(harness.mcp.enable("rich", false)).unwrap();
        let result = slow.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(result.unwrap_err(), CallError::Gone);
        assert!(started.elapsed() < Duration::from_secs(2));
    });
    log.all_gone(2);
    harness.finish(harness.mcp.enable("rich", true)).unwrap();
    assert_eq!(echo(&session, first, "and again"), "and again");
    assert_eq!(log.alive().len(), 1);

    // Changed: whoever still has the old epoch is refused; the connection
    // that was made with the old settings is gone.
    let mut changed = stdio_server(FakeMode::ToolsRich);
    changed["env"] = json!({"NARU_FAKE_LOG": log.0.to_string_lossy(),
        "NARU_FAKE_SETTING": "another-value"});
    let saved = harness
        .save_as(Some("rich"), "rich", json!({"transport": changed}), None)
        .unwrap();
    assert_eq!(saved["enabled"], true);
    eventually("the old connection and the inspection are gone", || {
        log.alive().is_empty()
    });
    let started = log.pids().len();
    let second = epoch(&harness, "rich");
    assert_ne!(second, first);
    assert_eq!(refused(first), CallError::Gone);
    assert_eq!(log.pids().len(), started);
    assert_eq!(echo(&session, second, "the new one"), "the new one");
    assert_eq!(log.pids().len(), started + 1);

    // Deleted.
    harness.finish(harness.mcp.delete("rich")).unwrap();
    eventually("its connection is gone", || log.alive().is_empty());
    assert_eq!(refused(second), CallError::Gone);
    assert_eq!(refused(first), CallError::Gone);
    assert_eq!(log.pids().len(), started + 1);
    // A server nobody saved.
    let nobody = harness.mcp.open_session("nobody");
    assert_eq!(
        call(&nobody, 1, "echo", json!({"text": "x"})).unwrap_err(),
        CallError::Gone
    );
}

#[test]
fn a_connection_nobody_uses_for_half_an_hour_is_closed() {
    let harness = Harness::new();
    let log = saved(&harness, "rich", FakeMode::ToolsRich, &[]);
    let epoch = epoch(&harness, "rich");
    let session = harness.mcp.open_session("rich");
    assert_eq!(echo(&session, epoch, "one"), "one");
    let minutes = |minutes: u64| Duration::from_secs(minutes * 60);

    // Used within the half hour: it stays, and the half hour begins anew.
    harness.mcp.advance_clock(minutes(29));
    thread::sleep(Duration::from_millis(300));
    assert_eq!(log.alive().len(), 1);
    assert_eq!(echo(&session, epoch, "two"), "two");
    harness.mcp.advance_clock(minutes(29));
    thread::sleep(Duration::from_millis(300));
    assert_eq!(log.alive().len(), 1);
    assert_eq!(log.pids().len(), 1);

    // Half an hour without a call: the server is told to leave and does.
    harness.mcp.advance_clock(minutes(2));
    log.all_gone(1);
    assert_eq!(log.lines().last().map(String::as_str), Some("eof"));
    // The next call connects again.
    assert_eq!(echo(&session, epoch, "three"), "three");
    assert_eq!(log.pids().len(), 2);
    assert_eq!(log.count("initialize"), 2);
    assert_eq!(log.alive().len(), 1);
    drop(session);
    log.all_gone(2);
}

#[test]
fn every_connection_ends_with_naru() {
    let harness = Harness::new();
    let rich = saved(&harness, "rich", FakeMode::ToolsRich, &[]);
    let tree = saved(&harness, "tree", FakeMode::OkWithChild, &[]);
    let (rich_epoch, tree_epoch) = (epoch(&harness, "rich"), epoch(&harness, "tree"));
    // Two conversations use one server, one of them another too.
    let first = harness.mcp.open_session("rich");
    let second = harness.mcp.open_session("rich");
    let third = harness.mcp.open_session("tree");
    assert_eq!(echo(&first, rich_epoch, "1"), "1");
    assert_eq!(echo(&second, rich_epoch, "2"), "2");
    assert_eq!(echo(&third, tree_epoch, "3"), "3");
    assert_eq!((rich.alive().len(), tree.alive().len()), (2, 2));

    let (sender, slow) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            let result = call(&first, rich_epoch, "slow", json!({"ms": 60_000}));
            let _ = sender.send(result);
        });
        eventually("the call is on its way", || {
            rich.count("call slow id=3") == 1
        });
        let began = Instant::now();
        harness.mcp.shutdown();
        assert!(began.elapsed() < SHUTDOWN_WAIT);
        // Nothing is left when the shutdown has returned.
        assert_eq!((rich.alive(), tree.alive()), (Vec::new(), Vec::new()));
        let result = slow.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(result.unwrap_err(), CallError::Cancelled);
    });
    // No call connects any more.
    for (session, epoch) in [
        (&first, rich_epoch),
        (&second, rich_epoch),
        (&third, tree_epoch),
    ] {
        assert_eq!(
            call(session, epoch, "echo", json!({"text": "x"})).unwrap_err(),
            CallError::Cancelled
        );
    }
    assert_eq!((rich.pids().len(), tree.pids().len()), (2, 2));

    // A manager that is dropped without a shutdown ends them too.
    let harness = Harness::new();
    let log = saved(&harness, "rich", FakeMode::ToolsRich, &[]);
    let epoch = epoch(&harness, "rich");
    let session = harness.mcp.open_session("rich");
    assert_eq!(echo(&session, epoch, "x"), "x");
    let Harness { dir, mcp, .. } = harness;
    drop(mcp);
    log.all_gone(1);
    assert_eq!(
        call(&session, epoch, "echo", json!({"text": "x"})).unwrap_err(),
        CallError::Cancelled
    );
    drop(dir);
}

#[test]
fn a_panic_of_the_caller_ends_the_connection() {
    let harness = Harness::new();
    let log = saved(&harness, "rich", FakeMode::ToolsRich, &[]);
    let epoch = epoch(&harness, "rich");

    // The thread that owns the session panics while its call waits.
    let handle = harness.mcp.handle();
    let panicked = thread::spawn(move || {
        let session = handle.open_session("rich");
        assert_eq!(echo(&session, epoch, "fine"), "fine");
        let began = Instant::now();
        let _ = call_with(
            &session,
            epoch,
            "slow",
            json!({"ms": 60_000}),
            None,
            &|| {
                if began.elapsed() >= Duration::from_millis(200) {
                    panic!("the run broke");
                }
                false
            },
        );
    })
    .join();
    assert!(panicked.is_err());
    assert_eq!(log.count("call slow id=3"), 1);
    log.all_gone(1);

    // A session someone else holds too goes on after such a panic, with a
    // connection nobody left a call on.
    let session = Arc::new(harness.mcp.open_session("rich"));
    assert_eq!(echo(&session, epoch, "fine"), "fine");
    let shared = session.clone();
    let panicked = thread::spawn(move || {
        let began = Instant::now();
        let _ = call_with(&shared, epoch, "slow", json!({"ms": 60_000}), None, &|| {
            if began.elapsed() >= Duration::from_millis(200) {
                panic!("the run broke");
            }
            false
        });
    })
    .join();
    assert!(panicked.is_err());
    // Its server still works on the call nobody waits for.
    assert_eq!(log.alive().len(), 1);
    assert_eq!(echo(&session, epoch, "after the panic"), "after the panic");
    assert_eq!(log.pids().len(), 3);
    eventually("the connection of the panic is gone", || {
        log.alive().len() == 1
    });
    drop(session);
    log.all_gone(3);
}

#[test]
fn a_server_that_does_not_start_is_told_apart_from_one_that_does_not_answer() {
    let secret = "naru-secret-value-88";
    let harness = Harness::with(Limits {
        startup: Duration::from_secs(4),
        ..limits()
    });
    let broken = harness.dir.0.join("broken");
    let log = saved(
        &harness,
        "rich",
        FakeMode::ToolsRich,
        &[
            ("NARU_FAKE_SETTING", secret),
            ("NARU_FAKE_BREAK", &broken.to_string_lossy()),
        ],
    );
    let epoch = epoch(&harness, "rich");
    let session = harness.mcp.open_session("rich");

    // It leaves before it is initialized: its last words are told,
    // without the value it was given.
    std::fs::write(&broken, "exit").unwrap();
    let CallError::Start { reason, stderr } =
        call(&session, epoch, "echo", json!({"text": "x"})).unwrap_err()
    else {
        panic!("a failed start");
    };
    assert_eq!(
        reason,
        "MCP 서버가 응답을 마치기 전에 종료되었습니다(종료 코드 3)."
    );
    assert!(stderr.contains("leaving with code 3"), "{stderr}");
    assert!(stderr.contains("env NARU_FAKE_SETTING=[가림]"), "{stderr}");
    assert!(!stderr.contains(secret));
    log.all_gone(1);

    // It starts and says nothing: given up at the limit of connecting.
    std::fs::write(&broken, "hang").unwrap();
    let started = Instant::now();
    assert_eq!(
        call(&session, epoch, "echo", json!({"text": "x"})).unwrap_err(),
        CallError::Unreachable {
            reason: TIMED_OUT.into()
        }
    );
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(4) && took < Duration::from_secs(10),
        "{took:?}"
    );
    log.all_gone(2);

    // The session is closed while it connects: nobody waits for the limit,
    // neither the call nor the server.
    let (sender, closed) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            let _ = sender.send(call(&session, epoch, "echo", json!({"text": "x"})));
        });
        eventually("a third server runs", || log.pids().len() == 3);
        let started = Instant::now();
        session.close();
        let result = closed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(result.unwrap_err(), CallError::Cancelled);
        eventually("it is gone", || log.alive().is_empty());
        assert!(started.elapsed() < Duration::from_secs(3));
    });

    // Nothing of that stays with the session.
    std::fs::remove_file(&broken).unwrap();
    assert_eq!(echo(&session, epoch, "works"), "works");
    drop(session);
    log.all_gone(4);

    // A command that is not there any more.
    let copy = harness.dir.0.join("fake copy.exe");
    std::fs::copy(fake_server(), &copy).unwrap();
    let command_line = crate::mcp_client::model::join_command_line(
        &copy.to_string_lossy(),
        &["tools-rich".to_owned()],
    );
    let saved = harness.save(
        "copy",
        json!({"kind": "stdio", "command_line": command_line}),
    );
    assert_eq!(saved["enabled"], true, "{saved}");
    let epoch = self::epoch(&harness, "copy");
    eventually("the copy can be deleted", || {
        std::fs::remove_file(&copy).is_ok()
    });
    let session = harness.mcp.open_session("copy");
    let CallError::Start { reason, stderr } =
        call(&session, epoch, "echo", json!({"text": "x"})).unwrap_err()
    else {
        panic!("a failed start");
    };
    assert!(
        reason.starts_with("명령을 실행하지 못했습니다: "),
        "{reason}"
    );
    assert_eq!(stderr, "");
}

#[test]
fn a_call_does_not_wait_for_the_work_of_the_settings_page_nor_the_other_way_round() {
    let harness = Harness::new();
    let log = saved(&harness, "rich", FakeMode::ToolsRich, &[]);
    let epoch = epoch(&harness, "rich");
    let session = harness.mcp.open_session("rich");

    // The work on the server is held up: a call connects and is answered
    // all the same.
    let lock = harness.mcp.shared.server_lock("rich");
    let held = lock.lock().unwrap();
    let (sender, answered) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            let _ = sender.send(echo(&session, epoch, "not behind the lock"));
        });
        assert_eq!(
            answered.recv_timeout(Duration::from_secs(20)).unwrap(),
            "not behind the lock"
        );
    });
    drop(held);

    // A call is on its way: the server is refreshed all the same, and the
    // call goes on.
    let (sender, slow) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            let _ = sender.send(call(&session, epoch, "slow", json!({"ms": 6000})));
        });
        eventually("the call is on its way", || {
            log.count("call slow id=3") == 1
        });
        assert_eq!(harness.refresh("rich")["status"], "connected");
        assert!(slow.try_recv().is_err());
        let result = slow.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(text(&result.unwrap()), "slept 6000 ms");
    });
    // The refresh did not touch the connection of the conversation.
    assert_eq!(epoch, self::epoch(&harness, "rich"));
    assert_eq!(echo(&session, epoch, "same connection"), "same connection");
    assert_eq!(log.count("call echo id=4"), 1);
}

#[test]
fn only_so_many_connections_are_open_at_once() {
    let harness = Harness::new();
    harness.save("one", stdio_server(FakeMode::Ok));
    let epoch = epoch(&harness, "one");
    let shared = &harness.mcp.shared;
    let admit = || {
        let signals = Signals::new();
        let (sender, ended) = mpsc::channel::<()>();
        shared
            .admit("one", epoch, &signals, ended)
            .map(|(id, target)| (id, target.name, signals, sender))
    };
    let mut open: Vec<_> = (0..MAX_SESSIONS).map(|_| admit().unwrap()).collect();
    assert_eq!(open[0].1, "one");
    let refusal = || admit().err();
    assert_eq!(refusal(), Some(Refusal::TooMany));
    // One whose worker has ended, and one that was taken out.
    drop(open.pop());
    let taken = admit().unwrap();
    assert_eq!(refusal(), Some(Refusal::TooMany));
    shared.retire(taken.0);
    let last = admit().unwrap();
    assert_eq!(refusal(), Some(Refusal::TooMany));

    // The manager ends the connections it knows: those of a server ...
    assert!(open.iter().all(|(_, _, signals, _)| !signals.stopped()));
    harness.finish(harness.mcp.enable("one", false)).unwrap();
    assert!(open.iter().all(|(_, _, signals, _)| signals.stopped()));
    assert!(last.2.stopped());
    assert_eq!(refusal(), Some(Refusal::Gone));
    assert_eq!(shared.usable("one", epoch), Err(Refusal::Gone));
    // ... and all of them with Naru.
    harness.finish(harness.mcp.enable("one", true)).unwrap();
    drop((open, taken, last));
    let (_, _, signals, sender) = admit().unwrap();
    assert_eq!(shared.usable("one", epoch), Ok(()));
    assert_eq!(shared.usable("one", epoch + 1), Err(Refusal::Gone));
    harness.mcp.begin_shutdown();
    assert!(signals.stopped());
    assert_eq!(refusal(), Some(Refusal::Closing));
    assert_eq!(shared.usable("one", epoch), Err(Refusal::Closing));
    // The shutdown waits for a connection that is still ending, but not
    // for long.
    let began = Instant::now();
    harness.mcp.shutdown();
    let waited = began.elapsed();
    assert!(waited >= SHUTDOWN_WAIT && waited < SHUTDOWN_WAIT + Duration::from_secs(2));
    drop(sender);
}

// ---------------------------------------------------------------- HTTP

/// An MCP server over HTTP with a session id, one tool that echoes and one
/// that answers after `slow_ms`.
struct Web {
    http: HttpServer,
    seen: Arc<Mutex<Vec<Request>>>,
}

impl Web {
    fn start(slow_ms: u64) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let http = HttpServer::start(0, move |request| {
            log.lock().unwrap().push(request.clone());
            let message = request.json();
            let answer = |result: Value| {
                Reply::json(
                    200,
                    json!({"jsonrpc": "2.0", "id": message["id"], "result": result}),
                )
            };
            let said = |text: &str| json!({"content": [{"type": "text", "text": text}]});
            match (request.method.as_str(), request.rpc().as_str()) {
                ("POST", "initialize") => answer(json!({"protocolVersion": "2025-06-18",
                    "capabilities": {"tools": {}}, "serverInfo": {"name": "web"}}))
                .with("Mcp-Session-Id", "web-session-1"),
                ("POST", "tools/list") => answer(json!({"tools": [
                    {"name": "echo", "inputSchema": {"type": "object"}}]})),
                ("POST", "tools/call") => {
                    let arguments = &message["params"]["arguments"];
                    match message["params"]["name"].as_str() {
                        Some("echo") if arguments["sse"] == true => {
                            let answer = json!({"jsonrpc": "2.0", "id": message["id"],
                                "result": said(arguments["text"].as_str().unwrap_or(""))});
                            Reply::stream(move |stream| {
                                stream.event(Some("1"), &answer.to_string());
                            })
                        }
                        Some("echo") => answer(said(arguments["text"].as_str().unwrap_or(""))),
                        Some("slow") => {
                            thread::sleep(Duration::from_millis(slow_ms));
                            answer(said("late"))
                        }
                        _ => Reply::json(
                            200,
                            json!({"jsonrpc": "2.0", "id": message["id"],
                                "error": {"code": -32602, "message": "Unknown tool"}}),
                        ),
                    }
                }
                // Notifications.
                ("POST", _) => Reply::status(202),
                ("DELETE", _) => Reply::status(204),
                _ => Reply::status(405),
            }
        })
        .unwrap();
        Self { http, seen }
    }

    fn transport(&self) -> Value {
        json!({"kind": "streamable-http", "url": format!("{}/mcp", self.http.origin()),
            "auth": {"type": "headers", "headers": {"X-Api-Key": "key-zq-123456"}}})
    }

    fn seen(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }

    /// How often a request of this kind was seen.
    fn count(&self, method: &str, rpc: &str) -> usize {
        self.seen()
            .iter()
            .filter(|request| request.method == method && request.rpc() == rpc)
            .count()
    }
}

#[test]
fn an_http_server_keeps_its_session_between_the_calls() {
    let web = Web::start(3000);
    let harness = Harness::new();
    assert_eq!(harness.save("web", web.transport())["enabled"], true);
    let epoch = epoch(&harness, "web");
    eventually("the inspection has ended its session", || {
        web.count("DELETE", "") == 1
    });
    web.seen.lock().unwrap().clear();

    let session = harness.mcp.open_session("web");
    assert_eq!(echo(&session, epoch, "one"), "one");
    assert_eq!(echo(&session, epoch, "two"), "two");
    // An answer that comes as an event stream.
    let streamed = call(
        &session,
        epoch,
        "echo",
        json!({"text": "three", "sse": true}),
    )
    .unwrap();
    assert_eq!(text(&streamed), "three");
    // The header the user stored is a secret of the server.
    assert_eq!(
        echo(&session, epoch, "the key is key-zq-123456"),
        "the key is [가림]"
    );
    assert_eq!(
        call(&session, epoch, "nope", json!({})).unwrap_err(),
        protocol_error(-32602, "Unknown tool")
    );
    // Initialized once; every call carries the session, the version and
    // the stored header.
    assert_eq!(web.count("POST", "initialize"), 1);
    let calls: Vec<Request> = web
        .seen()
        .into_iter()
        .filter(|request| request.rpc() == "tools/call")
        .collect();
    assert_eq!(calls.len(), 5);
    for request in &calls {
        assert_eq!(request.header("mcp-session-id"), Some("web-session-1"));
        assert_eq!(request.header("mcp-protocol-version"), Some("2025-06-18"));
        assert_eq!(request.header("x-api-key"), Some("key-zq-123456"));
    }
    assert_eq!(
        calls[0].json()["params"],
        json!({"name": "echo", "arguments": {"text": "one"}})
    );
    assert_eq!(web.count("DELETE", ""), 0);

    // A call that runs out of time: the server is told, the session ends.
    let started = Instant::now();
    let result = call_with(
        &session,
        epoch,
        "slow",
        json!({}),
        Some(Duration::from_millis(500)),
        &|| false,
    );
    assert_eq!(result.unwrap_err(), CallError::Timeout);
    assert!(started.elapsed() < Duration::from_millis(2500));
    eventually("the server is told", || {
        web.count("POST", "notifications/cancelled") == 1
    });
    let told = web
        .seen()
        .into_iter()
        .find(|request| request.rpc() == "notifications/cancelled")
        .unwrap();
    assert_eq!(told.json()["params"]["requestId"], calls.len() as u64 + 2);
    eventually("the session is ended", || web.count("DELETE", "") == 1);

    // A call that is given up returns at once, though nothing interrupts
    // the request that waits for its response.
    let began = Instant::now();
    let result = call_with(&session, epoch, "slow", json!({}), None, &|| {
        began.elapsed() >= Duration::from_millis(200)
    });
    assert_eq!(result.unwrap_err(), CallError::Cancelled);
    assert!(began.elapsed() < Duration::from_millis(1500));
    // The next call does not wait for it either: it has a connection of
    // its own.
    let began = Instant::now();
    assert_eq!(echo(&session, epoch, "four"), "four");
    assert!(began.elapsed() < Duration::from_millis(2500));
    assert_eq!(web.count("POST", "initialize"), 3);

    // Closing the session ends the session of the server.
    let ended = web.count("DELETE", "");
    session.close();
    eventually("the session is ended", || {
        web.count("DELETE", "") == ended + 1
    });
}

#[test]
fn an_oauth_server_is_called_with_its_token_and_the_token_is_renewed_once() {
    let remote = remote(|_| {});
    let harness = Harness::new();
    connected(&harness, &remote, "server");
    let epoch = epoch(&harness, "server");
    let before = harness.credential("server")["tokens"].clone();
    remote.lock().requests.clear();
    let session = harness.mcp.open_session("server");
    // The fake remote server knows no tool to call: its refusal is the
    // answer that shows the call arrived.
    let refusal = protocol_error(-32601, "Method not found");
    let called = |session: &McpSession| call(session, epoch, "echo", json!({"text": "x"}));
    let rpcs = || -> Vec<(String, Option<String>)> {
        remote
            .lock()
            .seen("POST", "/mcp")
            .iter()
            .map(|request| (request.rpc(), request.bearer().map(str::to_owned)))
            .collect()
    };
    let token = |tokens: &Value| tokens["access_token"].as_str().map(str::to_owned);

    assert_eq!(called(&session).unwrap_err(), refusal);
    assert_eq!(called(&session).unwrap_err(), refusal);
    let old = token(&before);
    assert_eq!(
        rpcs(),
        [
            ("initialize".to_owned(), old.clone()),
            ("notifications/initialized".to_owned(), old.clone()),
            ("tools/call".to_owned(), old.clone()),
            ("tools/call".to_owned(), old.clone()),
        ]
    );

    // The access token ran out: it is renewed once and the call sent
    // again, on the same connection.
    remote.lock().expire_access_tokens();
    let renewals = remote.lock().token_requests.len();
    assert_eq!(called(&session).unwrap_err(), refusal);
    assert_eq!(remote.lock().token_requests.len(), renewals + 1);
    let new = token(&harness.credential("server")["tokens"]);
    assert_ne!(new, old);
    assert_eq!(
        rpcs()[4..],
        [
            ("tools/call".to_owned(), old.clone()),
            ("tools/call".to_owned(), new.clone()),
        ]
    );

    // The server refuses the new token too: only the user can go on.
    remote.lock().options.reject_tokens = true;
    assert_eq!(called(&session).unwrap_err(), CallError::Auth);
    assert!(remote.lock().token_requests.len() > renewals + 1);
    // The connection that was given up has ended.
    let ended = || harness.mcp.shared.lock().links.is_empty();
    eventually("the connection has ended", ended);
    remote.lock().options.reject_tokens = false;
    // That connection is given up; the next call has one of its own.
    assert_eq!(called(&session).unwrap_err(), refusal);
    let initialized = |rpcs: &[(String, Option<String>)]| {
        rpcs.iter().filter(|(rpc, _)| rpc == "initialize").count()
    };
    assert_eq!(initialized(&rpcs()), 2);

    // The tokens cannot be renewed any more: they are dropped, and from
    // then on nothing is sent for a call.
    remote.lock().expire_access_tokens();
    remote.lock().forget_refresh_tokens();
    assert_eq!(called(&session).unwrap_err(), CallError::Auth);
    assert!(harness.credential("server").get("tokens").is_none());
    eventually("the connection has ended", ended);
    let sent = remote.lock().requests.len();
    assert_eq!(called(&session).unwrap_err(), CallError::Auth);
    let fresh = harness.mcp.open_session("server");
    assert_eq!(called(&fresh).unwrap_err(), CallError::Auth);
    assert_eq!(remote.lock().requests.len(), sent);
    // A failed call says nothing about the server on the settings page.
    assert_eq!(harness.connection("server")["status"], "connected");
    assert_eq!(ENDED, "MCP 서버와의 연결이 끊겼습니다.");
}
