//! `history_search` in a run (docs/CEF_R12_TOOLS.md, 3): it is there only
//! with a host, and without a rule it asks first in every mode.

use super::super::clock::CancelToken;
use super::super::test_support::START_MS;
use super::super::tools::{HistoryError, HistoryHit, HistoryHost, HistoryQuery};
use super::r4::{account_permission, allow, answer, deny, waiting};
use super::*;

/// Answers with one page and writes down what it was asked.
#[derive(Default)]
struct FakeHistory {
    asked: Mutex<Vec<HistoryQuery>>,
}

impl HistoryHost for FakeHistory {
    fn search(
        &self,
        query: &HistoryQuery,
        _timeout: Duration,
        _cancel: &CancelToken,
    ) -> Result<Vec<HistoryHit>, HistoryError> {
        self.asked.lock().unwrap().push(query.clone());
        Ok(vec![HistoryHit {
            url: "https://example.com/a".into(),
            title: "나루 기록".into(),
            last_visit_ms: START_MS,
            visit_count: 2,
        }])
    }
}

fn with_history(root: TestDir, steps: Vec<Step>, host: &Arc<FakeHistory>) -> Harness {
    let host = Arc::clone(host) as Arc<dyn HistoryHost>;
    Harness::at(root, steps, move |options| options.history = Some(host))
}

fn search(id: &str) -> Step {
    Step::tool_call(id, "history_search", json!({"queries": ["나루"]}))
}

const FOUND: &str = "- 나루 기록 — https://example.com/a (last visit 2026-11-13 15:04, 2 visits)";

#[test]
fn the_tool_is_in_the_request_only_when_the_runtime_has_a_history_host() {
    let harness = Harness::new(vec![Step::text("안녕")]);
    harness.session("s1");
    harness.run("s1", "hi");
    let names = |harness: &Harness| -> Vec<String> {
        harness.provider.requests()[0]
            .tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect()
    };
    assert!(!names(&harness).contains(&"history_search".to_owned()));

    let host = Arc::new(FakeHistory::default());
    let harness = with_history(TestDir::new(), vec![Step::text("안녕")], &host);
    harness.session("s1");
    harness.run("s1", "hi");
    assert!(names(&harness).contains(&"history_search".to_owned()));
}

#[test]
fn without_a_rule_every_mode_asks_and_the_answer_decides() {
    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::Guard,
        PermissionMode::FullAccess,
    ] {
        let host = Arc::new(FakeHistory::default());
        let harness = with_history(TestDir::new(), vec![search("c1"), Step::text("끝")], &host);
        harness.session_with("s1", mode, None);
        harness.prompt("s1", "기록");
        let asked = waiting(&harness, "s1");
        assert_eq!(asked["request"]["type"], "tool", "{mode:?}");
        assert_eq!(asked["request"]["name"], "history_search", "{mode:?}");
        assert_eq!(
            asked["request"]["title"], "방문 기록 검색: 나루",
            "{mode:?}"
        );
        assert!(host.asked.lock().unwrap().is_empty());
        answer(&harness, "s1", &asked, deny(false));
        harness.wait("s1");
        assert_eq!(
            results(&harness.rows("s1"))[0],
            (
                "c1".to_owned(),
                true,
                "Permission denied: tool 'history_search' usage is blocked by user".to_owned()
            ),
            "{mode:?}"
        );
        assert!(host.asked.lock().unwrap().is_empty());

        // Allowed once: the host is asked.
        let host = Arc::new(FakeHistory::default());
        let harness = with_history(TestDir::new(), vec![search("c1"), Step::text("끝")], &host);
        harness.session_with("s1", mode, None);
        harness.prompt("s1", "기록");
        let asked = waiting(&harness, "s1");
        answer(&harness, "s1", &asked, allow(false));
        harness.wait("s1");
        assert_eq!(
            results(&harness.rows("s1"))[0],
            ("c1".to_owned(), false, FOUND.to_owned()),
            "{mode:?}"
        );
        assert_eq!(host.asked.lock().unwrap().len(), 1);
    }
}

#[test]
fn a_rule_decides_before_the_default_and_a_default_of_the_user_wins() {
    // An allow rule: no card, even read-only.
    let root = TestDir::new();
    account_permission(
        &root,
        json!({"rules": {"allow": [{"type": "tool", "name": "history_search"}]}}),
    );
    let host = Arc::new(FakeHistory::default());
    let harness = with_history(root, vec![search("c1"), Step::text("끝")], &host);
    harness.session_with("s1", PermissionMode::ReadOnly, None);
    harness.run("s1", "기록");
    assert_eq!(results(&harness.rows("s1"))[0].2, FOUND);

    // A deny rule, over full access.
    let root = TestDir::new();
    account_permission(
        &root,
        json!({"rules": {"deny": [{"type": "tool", "name": "history_search"}]}}),
    );
    let host = Arc::new(FakeHistory::default());
    let harness = with_history(root, vec![search("c1"), Step::text("끝")], &host);
    harness.session_with("s1", PermissionMode::FullAccess, None);
    harness.run("s1", "기록");
    assert_eq!(
        results(&harness.rows("s1"))[0],
        (
            "c1".to_owned(),
            true,
            "Permission denied: tool 'history_search' usage is blocked by rule".to_owned()
        )
    );
    assert!(host.asked.lock().unwrap().is_empty());

    // The default `allow` of the settings is the user's own choice.
    let root = TestDir::new();
    account_permission(&root, json!({"rules": {"default": "allow"}}));
    let host = Arc::new(FakeHistory::default());
    let harness = with_history(root, vec![search("c1"), Step::text("끝")], &host);
    harness.session_with("s1", PermissionMode::FullAccess, None);
    harness.run("s1", "기록");
    assert_eq!(results(&harness.rows("s1"))[0].2, FOUND);
}

#[test]
fn a_session_that_cannot_ask_refuses_without_a_rule_and_runs_with_one() {
    for rule in [false, true] {
        let root = TestDir::new();
        if rule {
            account_permission(
                &root,
                json!({"rules": {"allow": [{"type": "tool", "name": "history_search"}]}}),
            );
        }
        let host = Arc::new(FakeHistory::default());
        let harness = with_history(root, vec![search("c1"), Step::text("끝")], &host);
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
        if rule {
            assert_eq!((done[0].1, done[0].2.as_str()), (false, FOUND));
        } else {
            assert_eq!(
                done[0],
                (
                    "c1".to_owned(),
                    true,
                    "Permission denied: tool 'history_search' usage is blocked by policy"
                        .to_owned()
                )
            );
            assert!(host.asked.lock().unwrap().is_empty());
        }
    }
}
