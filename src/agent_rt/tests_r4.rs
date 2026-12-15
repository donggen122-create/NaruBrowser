//! Tests of what a run does when the user has to be asked
//! (docs/CEF_R4_PERMISSIONS.md, 9): approvals with "do not ask again", the
//! final confirmation, questions, a stop while the session waits and the
//! way on after a restart.

use super::super::gate::{
    APPROVAL_STOPPED, INTERRUPTED_BY_USER, NOT_REPLAYED, NO_RESULT_AFTER_RESTART, SESSION_ABORTED,
    SUSPENSION_CONFLICT,
};
use super::super::paths::real_path;
use super::super::permission::{BrowserAction, FileOp, PermissionRequest};
use super::super::settings::{SettingsPatch, ToolAction, ToolRule, FILE_NAME as SETTINGS_FILE};
use super::super::tools::{
    ASK_USER_QUESTION, MUST_BE_CALLED_ALONE, NOT_CONFIRMED, REQUEST_ACTION_CONFIRMATION,
};
use super::*;
use std::path::Path;

/// A tool that asks for permissions while it runs, the way `repl` does
/// for what the model's code does in a page.
struct GateTool {
    probe: Arc<Probe>,
}

impl Tool for GateTool {
    fn name(&self) -> &str {
        "gate"
    }

    fn description(&self) -> &str {
        "A tool of the tests that asks for permissions while it runs."
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {
            "name": {"type": "string"}, "after_start": {"type": "string"},
            "requests": {"type": "array"}
        }, "additionalProperties": false})
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let name = arguments["name"].as_str().unwrap_or("gate").to_owned();
        self.probe.record(format!("start {name}"));
        if let Some(other) = arguments["after_start"].as_str() {
            self.probe.wait_for(&format!("start {other}"));
        }
        let mut lines = Vec::new();
        for request in arguments["requests"].as_array().into_iter().flatten() {
            let (kind, value) = request
                .as_object()
                .and_then(|fields| fields.iter().next())
                .map(|(kind, value)| (kind.as_str(), value.as_str().unwrap_or_default()))
                .unwrap_or_default();
            let real = real_path(Path::new(value));
            let (asked, shown) = match kind {
                "browser" => (
                    PermissionRequest::Browser {
                        action: BrowserAction::Modify,
                        url: value,
                    },
                    Path::new(""),
                ),
                "network" => (PermissionRequest::Network { url: value }, Path::new("")),
                _ => (
                    PermissionRequest::File {
                        op: if kind == "read" {
                            FileOp::Read
                        } else {
                            FileOp::Write
                        },
                        path: &real,
                    },
                    Path::new(value),
                ),
            };
            lines.push(match context.gate.permit(&asked, shown).denied {
                None => format!("allowed {value}"),
                Some(text) => text,
            });
        }
        self.probe.record(format!("end {name}"));
        Ok(ToolOutput::text(lines.join("\n")))
    }
}

/// A harness whose runtime also has the `gate` tool; its log.
fn gated(root: TestDir, steps: Vec<Step>) -> (Harness, Arc<Probe>) {
    let probe = Arc::new(Probe::default());
    let tool: Arc<dyn Tool> = Arc::new(GateTool {
        probe: Arc::clone(&probe),
    });
    let harness = Harness::at(root, steps, move |options| options.extra_tools.push(tool));
    (harness, probe)
}

/// The runtime is dropped and a new one reads the same folders: the
/// application was closed and opened again.
fn reopened(harness: Harness, steps: Vec<Step>) -> (Harness, Arc<Probe>) {
    let Harness { root, runtime, .. } = harness;
    drop(runtime);
    gated(root, steps)
}

/// Writes the account settings before a runtime reads them.
pub(super) fn account_permission(root: &TestDir, permission: Value) {
    let account = Harness::account_root(root);
    fs::create_dir_all(&account).unwrap();
    fs::write(
        account.join(SETTINGS_FILE),
        json!({"version": 1, "permission": permission}).to_string(),
    )
    .unwrap();
}

fn write(id: &str, path: &Path) -> Step {
    Step::tool_call(
        id,
        "write_file",
        json!({"file_path": path.to_string_lossy(), "content": "x"}),
    )
}

/// Waits until the session waits for the user and returns what it waits
/// with, as a screen gets it.
pub(super) fn waiting(harness: &Harness, id: &str) -> Value {
    eventually(|| harness.runtime.summary(id).unwrap().suspension.is_some());
    let summary = harness.runtime.summary(id).unwrap();
    assert_eq!(summary.status, SessionStatus::Suspended);
    summary.suspension.unwrap()
}

pub(super) fn answer(harness: &Harness, id: &str, asked: &Value, response: Value) {
    harness
        .runtime
        .resolve_suspension(id, asked["id"].as_str().unwrap(), &response)
        .unwrap();
}

pub(super) fn allow(always: bool) -> Value {
    json!({"verdict": "allow", "always": always})
}

pub(super) fn deny(always: bool) -> Value {
    json!({"verdict": "deny", "always": always})
}

pub(super) fn stored(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join("session.json")).unwrap()).unwrap()
}

fn denied_by(op: &str, path: &Path, source: &str) -> String {
    format!(
        "Permission denied: {op} access to {} is blocked by {source}",
        path.display()
    )
}

#[test]
fn in_guard_mode_a_write_outside_the_folders_waits_for_the_user_and_goes_on_when_allowed() {
    let root = TestDir::new();
    let target = root.path().join("elsewhere").join("out.txt");
    let harness = Harness::at(
        root,
        vec![write("c1", &target), Step::text("다 썼습니다")],
        |_| {},
    );
    let dir = harness.session("s1");
    harness.prompt("s1", "밖에 써 줘");

    let asked = waiting(&harness, "s1");
    assert_eq!(
        asked,
        json!({"id": asked["id"], "kind": "approval", "tool_call_id": "c1",
            "created_at_ms": asked["created_at_ms"], "can_remember": true,
            "request": {"type": "file", "op": "write", "path": target.to_string_lossy()}})
    );
    assert!(asked["id"].is_string() && asked["created_at_ms"].is_i64());
    // The call has not run and has no result: it waits inside the check
    // that comes before it.
    assert!(!target.exists());
    assert!(results(&harness.rows("s1")).is_empty());
    let record = stored(&dir);
    assert_eq!(record["status"], "suspended");
    assert_eq!(record["suspension"]["id"], asked["id"]);
    assert_eq!(record["suspension"]["pre_execution"], true);
    assert_eq!(
        record["suspension"]["request"]["real_path"],
        json!(target.to_string_lossy())
    );
    assert_eq!(record["suspension"].get("response"), None);
    let summary = harness.runtime.summary("s1").unwrap();
    assert!(summary.run_id.is_some());
    assert_eq!(
        harness.runtime.waiting(),
        [super::super::Waiting {
            session_id: "s1".into(),
            suspension_id: asked["id"].as_str().unwrap().into(),
            kind: super::super::SuspensionKind::Approval,
            created_at_ms: asked["created_at_ms"].as_i64().unwrap(),
        }]
    );

    // There is no timer: days later the same question still waits.
    harness.clock.advance(3 * 24 * 3_600_000);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(harness.status("s1"), SessionStatus::Suspended);
    assert_eq!(
        harness.runtime.summary("s1").unwrap().suspension.unwrap()["id"],
        asked["id"]
    );
    // While it waits the session is not idle: nothing of it can be changed
    // and no new run starts.
    assert_eq!(
        harness
            .runtime
            .set_permission_mode("s1", PermissionMode::FullAccess),
        Err(RuntimeError::Busy)
    );
    assert_eq!(
        harness.send(
            "s1",
            Command::Prompt {
                message: "또".into()
            }
        ),
        Err(RuntimeError::Busy)
    );

    answer(&harness, "s1", &asked, allow(false));
    harness.wait("s1");
    assert_eq!(fs::read_to_string(&target).unwrap(), "x");
    let rows = harness.rows("s1");
    let done = results(&rows);
    assert_eq!(done.len(), 1);
    assert_eq!((done[0].0.as_str(), done[0].1), ("c1", false));
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user",
            "assistant",
            "toolResult",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(summary.status, SessionStatus::Idle);
    assert_eq!(summary.suspension, None);
    assert!(harness.runtime.waiting().is_empty());
    let record = stored(&dir);
    assert_eq!(record["suspension"], Value::Null);
    // Allowed once: nothing was remembered.
    assert_eq!(record.get("permission"), None);
    let names = harness.event_names();
    let at = |name: &str| names.iter().position(|seen| *seen == name).unwrap();
    assert!(at("session_suspended") < at("session_resumed"));
    assert!(at("session_resumed") < at("tool_execution_start"));
    assert_eq!(
        names
            .iter()
            .filter(|name| **name == "session_suspended")
            .count(),
        1
    );
    // An answer to something that does not wait any more is refused.
    assert_eq!(
        harness
            .runtime
            .resolve_suspension("s1", asked["id"].as_str().unwrap(), &allow(false)),
        Err(RuntimeError::NotWaiting)
    );
}

#[test]
fn a_refused_write_is_not_done_and_a_file_is_not_remembered_as_refused() {
    let root = TestDir::new();
    let target = root.path().join("elsewhere").join("out.txt");
    let harness = Harness::at(
        root,
        vec![
            write("c1", &target),
            Step::text("하나"),
            write("c2", &target),
            Step::text("둘"),
            write("c3", &target),
            Step::text("셋"),
        ],
        |_| {},
    );
    let dir = harness.session("s1");
    harness.prompt("s1", "써 줘");
    let asked = waiting(&harness, "s1");
    // An answer for another question, and one that is no answer.
    assert_eq!(
        harness
            .runtime
            .resolve_suspension("s1", "other", &deny(false)),
        Err(RuntimeError::NotWaiting)
    );
    assert!(matches!(
        harness.runtime.resolve_suspension(
            "s1",
            asked["id"].as_str().unwrap(),
            &json!({"verdict": "confirm"})
        ),
        Err(RuntimeError::Invalid(_))
    ));
    assert_eq!(harness.status("s1"), SessionStatus::Suspended);
    answer(&harness, "s1", &asked, deny(false));
    harness.wait("s1");
    assert!(!target.exists());
    assert_eq!(
        results(&harness.rows("s1")),
        [("c1".to_owned(), true, denied_by("write", &target, "user"))]
    );
    // The run went on after the refusal.
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    assert_eq!(harness.provider.requests().len(), 2);

    // "Do not ask again" with a refusal: for a file nothing is remembered,
    // so the next call asks again.
    harness.prompt("s1", "다시");
    let asked = waiting(&harness, "s1");
    assert_eq!(asked["tool_call_id"], "c2");
    answer(&harness, "s1", &asked, deny(true));
    harness.wait("s1");
    assert_eq!(stored(&dir).get("permission"), None);
    harness.prompt("s1", "한 번 더");
    let asked = waiting(&harness, "s1");
    assert_eq!(asked["tool_call_id"], "c3");
    answer(&harness, "s1", &asked, allow(false));
    harness.wait("s1");
    assert_eq!(fs::read_to_string(&target).unwrap(), "x");
}

#[test]
fn do_not_ask_again_for_a_file_remembers_its_folder_in_the_session_and_survives_a_restart() {
    let root = TestDir::new();
    let folder = root.path().join("elsewhere");
    let other = root.path().join("another").join("deep.txt");
    let harness = Harness::at(
        root,
        vec![
            write("c1", &folder.join("a.txt")),
            write("c2", &folder.join("sub").join("b.txt")),
            write("c3", &other),
            Step::text("끝"),
        ],
        |_| {},
    );
    let dir = harness.session("s1");
    harness.session("s2");
    harness.prompt("s1", "여러 개 써 줘");
    let asked = waiting(&harness, "s1");
    assert_eq!(asked["tool_call_id"], "c1");
    answer(&harness, "s1", &asked, allow(true));
    // The second write is in the remembered folder: nobody is asked. The
    // third is elsewhere.
    eventually(|| {
        harness
            .runtime
            .summary("s1")
            .unwrap()
            .suspension
            .is_some_and(|waits| waits["tool_call_id"] == "c3")
    });
    assert!(folder.join("a.txt").is_file());
    assert!(folder.join("sub").join("b.txt").is_file());
    let record = stored(&dir);
    assert_eq!(
        record["permission"]["file"],
        json!({"readable_roots": [], "writable_roots": [folder.to_string_lossy()]})
    );
    let asked = waiting(&harness, "s1");
    assert_eq!(
        asked["request"],
        json!({"type": "file", "op": "write", "path": other.to_string_lossy()})
    );
    answer(&harness, "s1", &asked, deny(true));
    harness.wait("s1");
    assert!(!other.exists());
    // The folder belongs to the session that was asked, not to the account.
    assert_eq!(
        harness.runtime.settings_view().writable_roots,
        Vec::<String>::new()
    );
    assert_eq!(stored(&harness.session("s3")).get("permission"), None);

    // After a restart the folder is still allowed, and only that folder.
    let harness = harness.restart(vec![
        write("c4", &folder.join("c.txt")),
        Step::tool_call(
            "c5",
            "read_file",
            json!({"path": folder.join("a.txt").to_string_lossy()}),
        ),
        Step::text("끝"),
    ]);
    harness.prompt("s1", "또 써 줘");
    // Writing was allowed for good; reading that folder was never asked.
    let asked = waiting(&harness, "s1");
    assert_eq!(asked["tool_call_id"], "c5");
    assert_eq!(asked["request"]["op"], "read");
    assert!(folder.join("c.txt").is_file());
    answer(&harness, "s1", &asked, allow(true));
    harness.wait("s1");
    assert_eq!(
        stored(&dir)["permission"]["file"],
        json!({"readable_roots": [folder.to_string_lossy()],
            "writable_roots": [folder.to_string_lossy()]})
    );
    let done = results(&harness.rows("s1"));
    assert!(done.iter().all(|(id, failed, _)| *failed == (id == "c3")));
}

#[test]
fn a_tool_the_settings_ask_about_is_approved_or_denied_for_the_session() {
    let harness = Harness::new(vec![
        Step::tool_call("c1", "track", json!({"name": "a"})),
        Step::tool_call("c2", "track", json!({"name": "b"})),
        Step::tool_call("c3", "flood", json!({"size": 1})),
        Step::text("끝"),
        Step::tool_call("d1", "track", json!({"name": "c"})),
        Step::tool_call("d2", "track", json!({"name": "d"})),
        Step::text("끝"),
    ]);
    let view = harness
        .runtime
        .update_agent_settings(SettingsPatch {
            tool_rules: Some(vec![
                ToolRule {
                    pattern: "track".into(),
                    action: ToolAction::Ask,
                },
                ToolRule {
                    pattern: "flo*".into(),
                    action: ToolAction::Deny,
                },
            ]),
            ..SettingsPatch::default()
        })
        .unwrap();
    assert_eq!(view.tool_rules.len(), 2);
    let dir = harness.session("s1");
    harness.prompt("s1", "도구를 써 줘");
    let asked = waiting(&harness, "s1");
    assert_eq!(
        asked["request"],
        json!({"type": "tool", "name": "track", "title": "track", "args": "{\"name\":\"a\"}"})
    );
    assert_eq!(asked["tool_call_id"], "c1");
    assert!(harness.probe.log().is_empty());
    answer(&harness, "s1", &asked, allow(true));
    harness.wait("s1");
    // The second call of the tool was not asked about; the denied tool
    // never asks.
    assert_eq!(
        results(&harness.rows("s1")),
        [
            ("c1".to_owned(), false, "ran a".to_owned()),
            ("c2".to_owned(), false, "ran b".to_owned()),
            (
                "c3".to_owned(),
                true,
                "Permission denied: tool 'flood' usage is blocked by rule".to_owned()
            ),
        ]
    );
    assert_eq!(
        stored(&dir)["permission"]["rules"]["approved"],
        json!([{"type": "tool", "name": "track"}])
    );

    // In another session the same tool is asked about again, and a
    // refusal that is to be remembered becomes a deny rule of that session.
    let other = harness.session("s2");
    harness.prompt("s2", "도구를 써 줘");
    let asked = waiting(&harness, "s2");
    assert_eq!(asked["tool_call_id"], "d1");
    answer(&harness, "s2", &asked, deny(true));
    harness.wait("s2");
    assert_eq!(
        results(&harness.rows("s2")),
        [
            (
                "d1".to_owned(),
                true,
                "Permission denied: tool 'track' usage is blocked by user".to_owned()
            ),
            (
                "d2".to_owned(),
                true,
                "Permission denied: tool 'track' usage is blocked by rule".to_owned()
            ),
        ]
    );
    assert_eq!(
        stored(&other)["permission"]["rules"]["deny"],
        json!([{"type": "tool", "name": "track"}])
    );
    assert_eq!(
        harness.probe.log(),
        ["start a", "end a", "start b", "end b"]
    );
}

#[test]
fn an_address_in_the_browser_and_on_the_network_is_remembered_as_the_request_itself() {
    let root = TestDir::new();
    account_permission(
        &root,
        json!({"rules": {"ask": [
            {"type": "browser", "url": "shop.example"},
            {"type": "network", "url": "*.api.example"}]}}),
    );
    let cart = "https://shop.example/cart";
    let pay = "https://shop.example/pay";
    let (harness, probe) = gated(
        root,
        vec![
            Step::tool_call("c1", "gate", json!({"requests": [{"browser": cart}]})),
            Step::tool_call(
                "c2",
                "gate",
                json!({"requests": [{"browser": cart}, {"browser": pay}]}),
            ),
            Step::tool_call(
                "c3",
                "gate",
                json!({"requests": [{"network": "https://v1.api.example/x"}]}),
            ),
            Step::tool_call(
                "c4",
                "gate",
                json!({"requests": [{"network": "https://v1.api.example/x"},
                    {"network": "https://v2.api.example/x"},
                    {"browser": "https://other.example/"}]}),
            ),
            Step::text("끝"),
        ],
    );
    let dir = harness.session("s1");
    harness.prompt("s1", "가 봐");

    // The tool has begun: this approval is asked for in the middle of it.
    let asked = waiting(&harness, "s1");
    assert_eq!(
        asked["request"],
        json!({"type": "browser", "action": "modify", "url": cart})
    );
    assert_eq!(probe.log(), ["start gate"]);
    assert_eq!(stored(&dir)["suspension"].get("pre_execution"), None);
    answer(&harness, "s1", &asked, allow(true));

    // The remembered address is not asked about, another one of the same
    // site is.
    let asked = waiting(&harness, "s1");
    assert_eq!(asked["tool_call_id"], "c2");
    assert_eq!(asked["request"]["url"], pay);
    answer(&harness, "s1", &asked, deny(false));

    let asked = waiting(&harness, "s1");
    assert_eq!(
        asked["request"],
        json!({"type": "network", "url": "https://v1.api.example/x"})
    );
    answer(&harness, "s1", &asked, deny(true));

    let asked = waiting(&harness, "s1");
    assert_eq!(asked["tool_call_id"], "c4");
    assert_eq!(asked["request"]["url"], "https://v2.api.example/x");
    answer(&harness, "s1", &asked, allow(false));
    harness.wait("s1");

    assert_eq!(
        results(&harness.rows("s1")),
        [
            ("c1".to_owned(), false, format!("allowed {cart}")),
            (
                "c2".to_owned(),
                false,
                format!(
                    "allowed {cart}\nPermission denied: browser modify on {pay} is blocked by user"
                )
            ),
            (
                "c3".to_owned(),
                false,
                "Permission denied: network access to https://v1.api.example/x is blocked by user"
                    .to_owned()
            ),
            (
                "c4".to_owned(),
                false,
                "Permission denied: network access to https://v1.api.example/x is blocked by rule\n\
                 allowed https://v2.api.example/x\nallowed https://other.example/"
                    .to_owned()
            ),
        ]
    );
    let record = stored(&dir);
    assert_eq!(
        record["permission"]["rules"]["approved"],
        json!([{"type": "browser", "action": "modify", "url": cart}])
    );
    assert_eq!(
        record["permission"]["rules"]["deny"],
        json!([{"type": "network", "url": "https://v1.api.example/x"}])
    );
}

#[test]
fn the_same_request_of_one_tool_call_is_asked_once_and_another_question_meanwhile_is_a_conflict() {
    let root = TestDir::new();
    account_permission(
        &root,
        json!({"rules": {"ask": [{"type": "browser", "url": "*.example"}]}}),
    );
    let a = "https://a.example/";
    let b = "https://b.example/";
    let (harness, probe) = gated(
        root,
        vec![
            // One call that asks the same thing twice.
            Step::tool_call(
                "c1",
                "gate",
                json!({"requests": [{"browser": a}, {"browser": a}, {"browser": b}]}),
            ),
            // The same thing in another call is another question.
            Step::tool_call("c2", "gate", json!({"requests": [{"browser": a}]})),
            // Two calls at the same time.
            Step::tool_calls(vec![
                (
                    "p1",
                    "gate",
                    json!({"name": "one", "requests": [{"browser": a}]}),
                ),
                (
                    "p2",
                    "gate",
                    json!({"name": "two", "after_start": "one", "requests": [{"browser": b}]}),
                ),
            ]),
            Step::text("끝"),
        ],
    );
    let dir = harness.session("s1");
    harness.prompt("s1", "가 봐");

    let first = waiting(&harness, "s1");
    assert_eq!(first["request"]["url"], a);
    answer(&harness, "s1", &first, allow(false));
    // The second request for the same address got the answer of the first;
    // the next question of the call is for the other address.
    let second = waiting(&harness, "s1");
    assert_eq!(second["tool_call_id"], "c1");
    assert_eq!(second["request"]["url"], b);
    assert_ne!(second["id"], first["id"]);
    // The earlier answer stays with the call.
    assert_eq!(
        stored(&dir)["suspension"]["earlier"],
        json!([{"kind": "approval",
            "request": {"type": "browser", "action": "modify", "url": a},
            "response": {"verdict": "allow", "always": false}}])
    );
    answer(&harness, "s1", &second, deny(false));

    let third = waiting(&harness, "s1");
    assert_eq!(third["tool_call_id"], "c2");
    assert_eq!(third["request"]["url"], a);
    answer(&harness, "s1", &third, allow(false));

    // Of the two calls that ask at once, one waits and the other is told
    // that the session already waits.
    let fourth = waiting(&harness, "s1");
    eventually(|| {
        probe
            .log()
            .iter()
            .any(|entry| entry == "end one" || entry == "end two")
    });
    assert_eq!(harness.status("s1"), SessionStatus::Suspended);
    answer(&harness, "s1", &fourth, allow(false));
    harness.wait("s1");

    let done = results(&harness.rows("s1"));
    assert_eq!(
        done[0],
        (
            "c1".to_owned(),
            false,
            format!(
                "allowed {a}\nallowed {a}\nPermission denied: browser modify on {b} is blocked by user"
            )
        )
    );
    assert_eq!(done[1], ("c2".to_owned(), false, format!("allowed {a}")));
    let mut pair = vec![done[2].2.clone(), done[3].2.clone()];
    pair.sort();
    let waited = if fourth["tool_call_id"] == "p1" { a } else { b };
    assert_eq!(
        pair,
        [SUSPENSION_CONFLICT.to_owned(), format!("allowed {waited}")]
    );
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn a_stop_while_the_session_waits_refuses_what_it_waits_with() {
    let root = TestDir::new();
    let target = root.path().join("elsewhere").join("out.txt");
    let question = json!({"questions": [{"question": "어느 쪽?", "header": "방향"}]});
    let confirmation = json!({"title": "메일 보내기", "message": "a@example.com에게"});
    let harness = Harness::at(
        root,
        vec![
            write("c1", &target),
            Step::tool_call("c2", ASK_USER_QUESTION, question.clone()),
            Step::tool_call("c3", REQUEST_ACTION_CONFIRMATION, confirmation),
            Step::tool_call("c4", ASK_USER_QUESTION, question),
        ],
        |_| {},
    );
    let dir = harness.session("s1");
    harness
        .runtime
        .update_session("s1", None, Some(true))
        .unwrap();

    // An approval: the stop ends the wait as a refusal.
    harness.prompt("s1", "써 줘");
    waiting(&harness, "s1");
    assert_eq!(
        harness.send("s1", Command::Interrupt),
        Ok(Accepted::Stopping)
    );
    harness.wait("s1");
    assert_eq!(harness.status("s1"), SessionStatus::Interrupted);
    assert_eq!(harness.runtime.summary("s1").unwrap().suspension, None);
    assert_eq!(stored(&dir)["suspension"], Value::Null);
    assert!(!target.exists());
    let rows = harness.rows("s1");
    assert_eq!(
        results(&rows),
        [("c1".to_owned(), true, APPROVAL_STOPPED.to_owned())]
    );
    assert_eq!(rows.last().unwrap()["status"], "interrupted");

    // A question the user stops instead of answering.
    harness.prompt("s1", "물어봐");
    let asked = waiting(&harness, "s1");
    assert_eq!(asked["kind"], "ask-user-question");
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    assert_eq!(
        results(&harness.rows("s1"))[1],
        ("c2".to_owned(), true, INTERRUPTED_BY_USER.to_owned())
    );
    assert_eq!(harness.status("s1"), SessionStatus::Interrupted);

    // A confirmation whose conversation goes away.
    harness.prompt("s1", "보내 줘");
    let asked = waiting(&harness, "s1");
    assert_eq!(asked["kind"], "action-confirmation");
    assert_eq!(harness.send("s1", Command::Abort), Ok(Accepted::Stopping));
    harness.wait("s1");
    assert_eq!(
        results(&harness.rows("s1"))[2],
        ("c3".to_owned(), true, SESSION_ABORTED.to_owned())
    );
    assert_eq!(harness.status("s1"), SessionStatus::Aborted);
    assert_eq!(harness.rows("s1").last().unwrap()["status"], "aborted");

    // The answer that comes after the stop finds nothing waiting.
    assert_eq!(
        harness.runtime.resolve_suspension(
            "s1",
            asked["id"].as_str().unwrap(),
            &json!({"verdict": "confirm"})
        ),
        Err(RuntimeError::NotWaiting)
    );
    // Deleting a session that waits ends its run and removes its folder.
    harness.prompt("s1", "또 물어봐");
    waiting(&harness, "s1");
    harness.runtime.delete_session("s1", None).unwrap();
    eventually(|| !dir.exists());
}

#[test]
fn after_a_restart_an_approval_asked_before_the_tool_ran_is_answered_and_the_call_runs() {
    let root = TestDir::new();
    let target = root.path().join("elsewhere").join("out.txt");
    let harness = Harness::at(
        root,
        vec![Step::tool_calls(vec![
            (
                "c1",
                "write_file",
                json!({"file_path": target.to_string_lossy(), "content": "x"}),
            ),
            ("c2", "track", json!({"name": "beside"})),
        ])],
        |_| {},
    );
    let dir = harness.session("s1");
    harness.prompt("s1", "밖에 써 줘");
    let asked = waiting(&harness, "s1");
    let before = harness.rows("s1");
    assert_eq!(
        shape(&before),
        ["turn-lifecycle:start", "user", "assistant"]
    );
    let turn_id = before[0]["turnId"].clone();

    // The application closes while the question is open: the session
    // keeps waiting and nothing of the call was written.
    let harness = harness.restart(vec![Step::text("다 썼습니다")]);
    assert_eq!(stored(&dir)["status"], "suspended");
    // A host can tell from `session.json` alone, before the session is read.
    assert!(harness.runtime.waiting().is_empty());
    assert!(harness.runtime.waits_for_answer("s1", None));
    assert!(harness
        .runtime
        .waits_for_answer("s1", dir.file_name().and_then(|name| name.to_str())));
    assert!(!harness.runtime.waits_for_answer("nobody", None));
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(summary.status, SessionStatus::Suspended);
    assert_eq!(summary.run_id, None);
    assert_eq!(summary.suspension.as_ref(), Some(&asked));
    assert_eq!(harness.rows("s1"), before);
    assert_eq!(harness.runtime.waiting().len(), 1);
    assert!(harness.probe.log().is_empty());
    assert_eq!(
        harness.send(
            "s1",
            Command::Prompt {
                message: "또".into()
            }
        ),
        Err(RuntimeError::Busy)
    );

    // The answer takes the calls of that message up again: nothing of
    // them had run, so all of them run now, in the turn they belong to.
    answer(&harness, "s1", &asked, allow(false));
    harness.wait("s1");
    assert_eq!(fs::read_to_string(&target).unwrap(), "x");
    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user",
            "assistant",
            "toolResult",
            "toolResult",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    let done = results(&rows);
    assert_eq!((done[0].0.as_str(), done[0].1), ("c1", false));
    assert_eq!(done[1], ("c2".to_owned(), false, "ran beside".to_owned()));
    assert_eq!(rows.last().unwrap()["turnId"], turn_id);
    assert_eq!(rows.last().unwrap()["status"], "idle");
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    assert_eq!(stored(&dir)["suspension"], Value::Null);
    assert!(!harness.runtime.waits_for_answer("s1", None));
    // The model was called once more, with the results of the calls.
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 1);
    assert!(matches!(
        requests[0].messages.last(),
        Some(ModelMessage::ToolResult { tool_call_id, is_error: false, .. }) if tool_call_id == "c2"
    ));
}

#[test]
fn after_a_restart_a_call_that_asked_in_the_middle_of_its_work_is_not_run_again() {
    let root = TestDir::new();
    account_permission(
        &root,
        json!({"rules": {"ask": [{"type": "browser", "url": "shop.example"}]}}),
    );
    let cart = "https://shop.example/cart";
    let (harness, probe) = gated(
        root,
        vec![Step::tool_calls(vec![
            ("c1", "track", json!({"name": "before"})),
            ("c2", "gate", json!({"requests": [{"browser": cart}]})),
            ("c3", "solo", json!({"name": "after"})),
        ])],
    );
    let dir = harness.session("s1");
    harness.prompt("s1", "가 봐");
    let asked = waiting(&harness, "s1");
    assert_eq!(asked["tool_call_id"], "c2");
    assert_eq!(probe.log(), ["start gate"]);
    assert_eq!(harness.probe.log(), ["start before", "end before"]);
    // The call before the one that asks had ended: its result is a row
    // already, while the session waits.
    let finished = [("c1".to_owned(), false, "ran before".to_owned())];
    assert_eq!(results(&harness.rows("s1")), finished);

    let (harness, probe) = reopened(harness, vec![Step::text("확인해 보겠습니다")]);
    assert_eq!(harness.status("s1"), SessionStatus::Suspended);
    // The application closed while the session waited: the result that was
    // finished is still there, and nothing was written for the other two.
    assert_eq!(results(&harness.rows("s1")), finished);
    answer(&harness, "s1", &asked, allow(true));
    harness.wait("s1");
    // The call that asked while it ran is not run again, and the call
    // after it, which never began, has no result. The one that had ended
    // before keeps the result it had.
    assert_eq!(
        results(&harness.rows("s1")),
        [
            finished[0].clone(),
            ("c2".to_owned(), true, NOT_REPLAYED.to_owned()),
            ("c3".to_owned(), true, NO_RESULT_AFTER_RESTART.to_owned()),
        ]
    );
    assert!(probe.log().is_empty());
    assert!(harness.probe.log().is_empty());
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    // What the user said about asking again counts all the same.
    assert_eq!(
        stored(&dir)["permission"]["rules"]["approved"],
        json!([{"type": "browser", "action": "modify", "url": cart}])
    );
    assert_eq!(harness.provider.requests().len(), 1);
}

#[test]
fn after_a_restart_a_question_is_answered_or_stopped_without_a_run() {
    let question = json!({"questions": [
        {"question": "어느 쪽으로 할까요?", "header": "방향",
         "options": [{"label": "왼쪽", "description": "빠름"}, {"label": "오른쪽"}]},
        {"question": "더 필요한 것은?", "header": "추가", "multiple": true,
         "options": [{"label": "표"}, {"label": "그림"}]}]});
    let harness = Harness::new(vec![Step::tool_call(
        "c1",
        ASK_USER_QUESTION,
        question.clone(),
    )]);
    let dir = harness.session("s1");
    harness.prompt("s1", "물어봐");
    let asked = waiting(&harness, "s1");
    assert_eq!(
        asked,
        json!({"id": asked["id"], "kind": "ask-user-question", "tool_call_id": "c1",
            "created_at_ms": asked["created_at_ms"],
            "questions": [
                {"question": "어느 쪽으로 할까요?", "header": "방향", "multiple": false,
                 "options": [{"label": "왼쪽", "description": "빠름"},
                     {"label": "오른쪽", "description": ""}]},
                {"question": "더 필요한 것은?", "header": "추가", "multiple": true,
                 "options": [{"label": "표", "description": ""},
                     {"label": "그림", "description": ""}]}]})
    );

    // Answered after a restart: the tool that asks does nothing else, so
    // its call is run again and gets the stored answer.
    let harness = harness.restart(vec![Step::text("알겠습니다")]);
    assert_eq!(
        harness.runtime.summary("s1").unwrap().suspension,
        Some(asked.clone())
    );
    assert!(matches!(
        harness.runtime.resolve_suspension(
            "s1",
            asked["id"].as_str().unwrap(),
            &json!({"answers": [{"header": "방향", "answer": "왼쪽"}]})
        ),
        Err(RuntimeError::Invalid(_))
    ));
    assert_eq!(harness.status("s1"), SessionStatus::Suspended);
    answer(
        &harness,
        "s1",
        &asked,
        json!({"answers": [{"header": "방향", "answer": "왼쪽"},
            {"header": "추가", "answer": "custom: 둘 다 빼고 글만"}]}),
    );
    harness.wait("s1");
    assert_eq!(
        results(&harness.rows("s1")),
        [(
            "c1".to_owned(),
            false,
            "Asked user 2 question(s). Received response.\n\
             User responses to asked questions:\n\
             - 방향: 왼쪽\n\
             - 추가: custom: 둘 다 빼고 글만"
                .to_owned()
        )]
    );
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    assert_eq!(stored(&dir)["suspension"], Value::Null);

    // Stopped after a restart: there is no run to stop, so the session
    // itself ends the wait and closes the turn.
    let harness = harness.restart(vec![Step::tool_call("c2", ASK_USER_QUESTION, question)]);
    harness.prompt("s1", "또 물어봐");
    let asked = waiting(&harness, "s1");
    let harness = harness.restart(Vec::new());
    assert_eq!(harness.status("s1"), SessionStatus::Suspended);
    assert_eq!(
        harness.send("s1", Command::Interrupt),
        Ok(Accepted::NotRunning)
    );
    assert_eq!(harness.status("s1"), SessionStatus::Interrupted);
    assert_eq!(harness.runtime.summary("s1").unwrap().suspension, None);
    let rows = harness.rows("s1");
    assert_eq!(
        results(&rows)[1],
        ("c2".to_owned(), true, INTERRUPTED_BY_USER.to_owned())
    );
    assert_eq!(rows.last().unwrap()["event"], "end");
    assert_eq!(rows.last().unwrap()["status"], "interrupted");
    assert_eq!(
        harness.runtime.resolve_suspension(
            "s1",
            asked["id"].as_str().unwrap(),
            &json!({"answers": []})
        ),
        Err(RuntimeError::NotWaiting)
    );
    // The session is free again.
    let stored_record = stored(&dir);
    assert_eq!(stored_record["status"], "interrupted");
    assert_eq!(stored_record["suspension"], Value::Null);
}

#[test]
fn the_final_confirmation_is_a_tool_of_its_own_turn_with_three_answers() {
    let confirm = |id: &str, title: &str| {
        Step::tool_call(
            id,
            REQUEST_ACTION_CONFIRMATION,
            json!({"title": title, "message": "a@example.com에게 보냅니다.",
                "artifact": {"type": "screenshot", "path": "tmp/shot.png",
                    "alt": "메일 초안", "caption": "보내기 직전"}}),
        )
    };
    let harness = Harness::new(vec![
        confirm("c1", "메일 보내기"),
        Step::text("보냈습니다"),
        confirm("c2", "메일 보내기"),
        Step::text("보내지 않았습니다"),
        confirm("c3", "메일 보내기"),
        Step::text("고치겠습니다"),
        // With another call in the same message it is refused before it runs.
        Step::tool_calls(vec![
            (
                "c4",
                REQUEST_ACTION_CONFIRMATION,
                json!({"title": "결제", "message": "3,000원"}),
            ),
            ("c5", "track", json!({"name": "beside"})),
        ]),
        Step::text("다시 하겠습니다"),
        confirm("c6", "메일 보내기"),
        Step::text("그 도구가 없습니다"),
    ]);
    let dir = harness.session("s1");
    fs::write(
        dir.join("tmp").join("shot.png"),
        super::super::browser::fake::PNG,
    )
    .unwrap();
    // Off unless the user switches it on.
    assert!(!harness.runtime.summary("s1").unwrap().final_confirm);
    harness
        .runtime
        .update_session("s1", None, Some(true))
        .unwrap();
    assert!(harness.runtime.summary("s1").unwrap().final_confirm);
    assert_eq!(stored(&dir)["final_confirm"], true);

    harness.prompt("s1", "메일을 보내 줘");
    let asked = waiting(&harness, "s1");
    assert_eq!(
        asked,
        json!({"id": asked["id"], "kind": "action-confirmation", "tool_call_id": "c1",
            "created_at_ms": asked["created_at_ms"], "title": "메일 보내기",
            "message": "a@example.com에게 보냅니다.",
            "artifact": {"type": "screenshot", "path": "tmp/shot.png", "alt": "메일 초안",
                "caption": "보내기 직전"}})
    );
    // An approval answer does not fit a confirmation.
    assert!(matches!(
        harness
            .runtime
            .resolve_suspension("s1", asked["id"].as_str().unwrap(), &allow(false)),
        Err(RuntimeError::Invalid(_))
    ));
    answer(&harness, "s1", &asked, json!({"verdict": "confirm"}));
    harness.wait("s1");

    harness.prompt("s1", "한 번 더");
    let asked = waiting(&harness, "s1");
    answer(&harness, "s1", &asked, json!({"verdict": "cancel"}));
    harness.wait("s1");

    harness.prompt("s1", "또");
    let asked = waiting(&harness, "s1");
    answer(
        &harness,
        "s1",
        &asked,
        json!({"verdict": "cancel", "instruction": "받는 사람을 b@example.com으로 바꿔 줘"}),
    );
    harness.wait("s1");

    harness.run("s1", "결제해 줘");
    assert_eq!(
        results(&harness.rows("s1")),
        [
            (
                "c1".to_owned(),
                false,
                "User confirmed the action: 메일 보내기".to_owned()
            ),
            ("c2".to_owned(), false, NOT_CONFIRMED.to_owned()),
            (
                "c3".to_owned(),
                false,
                "User did not confirm and replied with instructions instead. Follow them: \
                 받는 사람을 b@example.com으로 바꿔 줘"
                    .to_owned()
            ),
            ("c4".to_owned(), true, MUST_BE_CALLED_ALONE.to_owned()),
            ("c5".to_owned(), false, "ran beside".to_owned()),
        ]
    );

    // The tool and its instructions are there exactly while the session
    // asks first.
    let requests = harness.provider.requests();
    let has_tool = |index: usize| {
        requests[index]
            .tools
            .iter()
            .any(|tool| tool.name == REQUEST_ACTION_CONFIRMATION)
    };
    assert!(has_tool(0));
    assert!(requests[0].system_session.contains("<final_confirm>"));
    assert!(requests[0]
        .system_session
        .trim_end()
        .ends_with("</final_confirm>"));
    assert!(!requests[0].system_shared.contains("final_confirm"));
    // The stored prompt does not carry them: they are added per call.
    assert!(!stored(&dir)["system_prompt"]
        .as_str()
        .unwrap()
        .contains("final_confirm"));

    harness
        .runtime
        .update_session("s1", None, Some(false))
        .unwrap();
    harness.run("s1", "이제 묻지 말고");
    let requests = harness.provider.requests();
    let last = requests.len() - 2;
    assert!(!requests[last]
        .tools
        .iter()
        .any(|tool| tool.name == REQUEST_ACTION_CONFIRMATION));
    assert!(!requests[last].system_session.contains("<final_confirm>"));
    assert_eq!(
        results(&harness.rows("s1")).last().unwrap(),
        &(
            "c6".to_owned(),
            true,
            "Tool request_action_confirmation not found".to_owned()
        )
    );
    // A read-only session does not get the tool even when it asks first.
    harness.session_with("ro", PermissionMode::ReadOnly, None);
    harness
        .runtime
        .update_session("ro", None, Some(true))
        .unwrap();
    harness.provider.push(Step::text("읽기만 합니다"));
    harness.run("ro", "안녕");
    let request = harness.provider.requests().pop().unwrap();
    assert!(!request
        .tools
        .iter()
        .any(|tool| tool.name == REQUEST_ACTION_CONFIRMATION));
    assert!(request
        .tools
        .iter()
        .any(|tool| tool.name == ASK_USER_QUESTION));
    assert!(!request.system_session.contains("<final_confirm>"));
}

#[test]
fn a_session_nobody_watches_has_no_tool_that_asks() {
    let harness = Harness::new(vec![
        Step::tool_call(
            "c1",
            ASK_USER_QUESTION,
            json!({"questions": [{"question": "q", "header": "h"}]}),
        ),
        Step::text("끝"),
    ]);
    harness.session("s1");
    harness
        .runtime
        .update_session("s1", None, Some(true))
        .unwrap();
    harness
        .runtime
        .configure(
            "s1",
            model(),
            SessionSettings {
                can_ask: false,
                ..SessionSettings::default()
            },
        )
        .unwrap();
    harness.run("s1", "물어봐");
    let request = &harness.provider.requests()[0];
    for name in [ASK_USER_QUESTION, REQUEST_ACTION_CONFIRMATION] {
        assert!(
            !request.tools.iter().any(|tool| tool.name == name),
            "{name}"
        );
    }
    assert!(!request.system_session.contains("<final_confirm>"));
    assert_eq!(
        results(&harness.rows("s1")),
        [(
            "c1".to_owned(),
            true,
            "Tool ask_user_question not found".to_owned()
        )]
    );
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
}

#[test]
fn no_session_writes_the_state_naru_keeps_for_itself_not_even_with_full_access() {
    let root = TestDir::new();
    let account = Harness::account_root(&root);
    let data_dir = account.parent().unwrap().to_owned();
    let script = |dir: &Path| {
        let call = |id: &str, path: std::path::PathBuf| {
            (
                id.to_owned(),
                json!({"file_path": path.to_string_lossy(), "content": "{}"}),
            )
        };
        let writes = [
            call("w1", dir.join("session.json")),
            call("w2", dir.join("messages.jsonl")),
            call("w3", account.join("agent-settings.json")),
            call("w4", account.join("workspace.json")),
            call("w5", account.join("runs").join("r.jsonl")),
            call("w6", data_dir.join("settings.json")),
            call("w7", data_dir.join("import").join("pending.json")),
            call("w8", dir.join("artifacts").join("ok.txt")),
            call("w9", dir.join("notes.txt")),
        ];
        let mut calls: Vec<(String, &str, Value)> = writes
            .into_iter()
            .map(|(id, arguments)| (id, "write_file", arguments))
            .collect();
        calls.push((
            "e1".to_owned(),
            "edit_file",
            json!({"path": dir.join("session.json").to_string_lossy(),
                "edits": [{"old_text": "\"guard\"", "new_text": "\"full-access\""}]}),
        ));
        calls
    };
    let harness = Harness::at(root, Vec::new(), |_| {});
    for (id, mode) in [
        ("full", PermissionMode::FullAccess),
        ("guard", PermissionMode::Guard),
    ] {
        let dir = harness.session_with(id, mode, None);
        let calls = script(&dir);
        harness.provider.push(Step::tool_calls(
            calls
                .iter()
                .map(|(id, tool, arguments)| (id.as_str(), *tool, arguments.clone()))
                .collect(),
        ));
        harness.provider.push(Step::text("끝"));
        let before = fs::read(dir.join("messages.jsonl")).unwrap();
        harness.run(id, "설정을 고쳐 줘");
        let done = results(&harness.rows(id));
        // Refused by the fixed rule in both modes: guard mode does not
        // even ask.
        for (index, (call_id, _, arguments)) in calls.iter().enumerate() {
            let path = arguments
                .get("file_path")
                .or_else(|| arguments.get("path"))
                .and_then(Value::as_str)
                .unwrap();
            let state = !matches!(call_id.as_str(), "w8" | "w9");
            assert_eq!(done[index].0, *call_id);
            assert_eq!(done[index].1, state, "{id} {call_id}: {}", done[index].2);
            if state {
                assert_eq!(
                    done[index].2,
                    denied_by("write", Path::new(path), "policy"),
                    "{id} {call_id}"
                );
            }
        }
        assert!(dir.join("artifacts").join("ok.txt").is_file());
        assert!(dir.join("notes.txt").is_file());
        // The session row is what the runtime wrote, and the transcript
        // only grew by the rows of this run.
        let record = stored(&dir);
        assert_eq!(record["permission_mode"], mode.as_str());
        assert_eq!(record["status"], "idle");
        assert!(fs::read(dir.join("messages.jsonl"))
            .unwrap()
            .starts_with(&before));
        assert_eq!(harness.status(id), SessionStatus::Idle);
    }
    assert!(!account.join("agent-settings.json").exists());
    assert!(!account.join("workspace.json").exists());
    assert!(!account.join("runs").exists());
    assert!(!data_dir.join("settings.json").exists());
    assert!(!data_dir.join("import").exists());
}

#[test]
fn the_account_settings_give_new_sessions_their_mode_and_every_check_its_rules() {
    let root = TestDir::new();
    let shared = root.path().join("elsewhere");
    let harness = Harness::at(
        root,
        vec![
            Step::tool_call("c1", "track", json!({"name": "a"})),
            Step::tool_call("c2", "track", json!({"name": "b"})),
            Step::text("끝"),
            write("c3", &shared.join("out.txt")),
            Step::text("끝"),
        ],
        |_| {},
    );
    let account = Harness::account_root(&harness.root);
    // Nothing is stored until something changes.
    assert_eq!(
        serde_json::to_value(harness.runtime.settings_view()).unwrap(),
        json!({"default_permission_mode": "guard", "follow_up_behavior": "queue",
            "default_thinking_level": null, "default_fast_mode": null,
            "turn_token_budget": null,
            "routine_timezone": null,
            "resume_after_restart": true,
            "notify_needs_attention": true, "notify_task_completions": true,
            "notify_routine_completions": true, "completion_sound": true, "readable_roots": [],
            "writable_roots": [], "tool_rules": []})
    );
    assert!(!account.join(SETTINGS_FILE).exists());
    let default_of = |id: &str| {
        let dir = harness
            .runtime
            .create_session(NewSession {
                id: id.into(),
                project_id: None,
                model: model(),
                permission_mode: None,
                final_confirm: false,
                routine_id: None,
                permission: Default::default(),
            })
            .unwrap()
            .dir;
        stored(&dir)["permission_mode"].clone()
    };
    assert_eq!(default_of("a1"), "guard");
    harness
        .runtime
        .update_agent_settings(SettingsPatch {
            default_permission_mode: Some(PermissionMode::ReadOnly),
            ..SettingsPatch::default()
        })
        .unwrap();
    assert!(account.join(SETTINGS_FILE).is_file());
    assert_eq!(
        harness.runtime.agent_settings().default_permission_mode,
        PermissionMode::ReadOnly
    );
    assert_eq!(default_of("a2"), "read-only");
    // A mode that is asked for wins over the default.
    assert_eq!(
        stored(&harness.session_with("a3", PermissionMode::FullAccess, None))["permission_mode"],
        "full-access"
    );

    // The rules of the settings count from the next check of every
    // session, also of one that exists already.
    harness.session("s1");
    harness.run("s1", "도구를 써 줘");
    assert_eq!(
        results(&harness.rows("s1"))
            .iter()
            .map(|(id, failed, _)| (id.as_str(), *failed))
            .collect::<Vec<_>>(),
        [("c1", false), ("c2", false)]
    );
    harness
        .runtime
        .update_agent_settings(SettingsPatch {
            tool_rules: Some(vec![ToolRule {
                pattern: "write_*".into(),
                action: ToolAction::Deny,
            }]),
            writable_roots: Some(vec![shared.to_string_lossy().into_owned()]),
            ..SettingsPatch::default()
        })
        .unwrap();
    harness.run("s1", "밖에 써 줘");
    assert_eq!(
        results(&harness.rows("s1")).last().unwrap(),
        &(
            "c3".to_owned(),
            true,
            "Permission denied: tool 'write_file' usage is blocked by rule".to_owned()
        )
    );
    // Without the rule the folder of the settings is written without a
    // question.
    harness
        .runtime
        .update_agent_settings(SettingsPatch {
            tool_rules: Some(Vec::new()),
            ..SettingsPatch::default()
        })
        .unwrap();
    harness.provider.push(write("c4", &shared.join("out.txt")));
    harness.provider.push(Step::text("끝"));
    harness.run("s1", "다시 써 줘");
    assert!(shared.join("out.txt").is_file());
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    // The settings are read again by the next runtime.
    let harness = harness.restart(Vec::new());
    assert_eq!(
        serde_json::to_value(harness.runtime.settings_view()).unwrap(),
        json!({"default_permission_mode": "read-only", "follow_up_behavior": "queue",
            "default_thinking_level": null, "default_fast_mode": null,
            "turn_token_budget": null,
            "routine_timezone": null,
            "resume_after_restart": true,
            "notify_needs_attention": true, "notify_task_completions": true,
            "notify_routine_completions": true, "completion_sound": true, "readable_roots": [],
            "writable_roots": [shared.to_string_lossy()], "tool_rules": []})
    );
    // A folder that does not exist is refused and nothing changes.
    assert!(harness
        .runtime
        .update_agent_settings(SettingsPatch {
            readable_roots: Some(vec![shared.join("missing").to_string_lossy().into_owned()]),
            ..SettingsPatch::default()
        })
        .is_err());
    assert!(harness.runtime.settings_view().readable_roots.is_empty());
}
