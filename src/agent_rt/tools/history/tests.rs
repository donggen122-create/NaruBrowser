//! The tests of `history_search` with a host that answers what a test says.

use super::*;
use crate::agent_rt::clock::Zone;
use crate::agent_rt::session::PermissionMode;
use crate::agent_rt::tools::testing::{text_of, Bench};
use crate::agent_rt::tools::{assemble_with_history, ToolConditions};
use std::sync::Mutex;

/// Answers with `answer` and writes down what it was asked.
struct FakeHistory {
    answer: Mutex<Result<Vec<HistoryHit>, HistoryError>>,
    asked: Mutex<Vec<(HistoryQuery, Duration)>>,
}

impl FakeHistory {
    fn answering(answer: Result<Vec<HistoryHit>, HistoryError>) -> Arc<Self> {
        Arc::new(Self {
            answer: Mutex::new(answer),
            asked: Mutex::new(Vec::new()),
        })
    }

    fn asked(&self) -> Vec<(HistoryQuery, Duration)> {
        self.asked.lock().unwrap().clone()
    }
}

impl HistoryHost for FakeHistory {
    fn search(
        &self,
        query: &HistoryQuery,
        timeout: Duration,
        _cancel: &CancelToken,
    ) -> Result<Vec<HistoryHit>, HistoryError> {
        self.asked.lock().unwrap().push((query.clone(), timeout));
        self.answer.lock().unwrap().clone()
    }
}

fn hit(url: &str, title: &str, last_visit_ms: i64, visit_count: u64) -> HistoryHit {
    HistoryHit {
        url: url.into(),
        title: title.into(),
        last_visit_ms,
        visit_count,
    }
}

/// A clock in the zone `offset_hours` east of UTC.
struct ZoneClock(i64);

impl Clock for ZoneClock {
    fn now_ms(&self) -> i64 {
        0
    }

    fn sleep(&self, _ms: u64, _cancel: &CancelToken) -> bool {
        true
    }

    fn zone(&self, _utc_ms: i64) -> Zone {
        Zone {
            name: "Test".into(),
            offset_ms: self.0 * 3_600_000,
        }
    }
}

fn tool(host: &Arc<FakeHistory>) -> HistorySearch {
    HistorySearch::new(Arc::clone(host) as Arc<dyn HistoryHost>)
}

fn call(arguments: Value) -> (Result<ToolOutput, String>, Arc<FakeHistory>) {
    let host = FakeHistory::answering(Ok(Vec::new()));
    let result = Bench::new().run(&tool(&host), arguments);
    (result, host)
}

fn query_for(arguments: Value) -> HistoryQuery {
    let (result, host) = call(arguments);
    result.unwrap();
    host.asked().remove(0).0
}

/// What the tool says to a call it refuses, in the tool or in the schema.
fn refused(arguments: Value) -> String {
    let (result, host) = call(arguments);
    assert!(host.asked().is_empty(), "the host was asked");
    result.unwrap_err()
}

const DAY: i64 = 86_400_000;
/// 2026-11-13T00:00:00Z.
const NOV_13: i64 = 1_794_528_000_000;

#[test]
fn the_arguments_are_checked_before_the_host_is_asked() {
    for arguments in [
        json!({}),
        json!({"queries": []}),
        json!({"queries": ["a", "b", "c", "d", "e", "f"]}),
        json!({"queries": [""]}),
        json!({"queries": ["  \t "]}),
        json!({"queries": ["가".repeat(201)]}),
        json!({"queries": [1]}),
        json!({"queries": "a"}),
        json!({"queries": ["a"], "limit": 0}),
        json!({"queries": ["a"], "limit": 51}),
        json!({"queries": ["a"], "limit": "5"}),
        json!({"queries": ["a"], "from": 5}),
        json!({"queries": ["a"], "domain": ["x.com"]}),
        json!({"queries": ["a"], "extra": 1}),
        json!({"queries": ["a"], "from": "2026-11-13", "to": "2026-11-12"}),
        json!({"queries": ["a"], "from": "yesterday"}),
        json!({"queries": ["a"], "to": "2026-13-01"}),
        json!({"queries": ["a"], "domain": "https://example.com/a"}),
        json!({"queries": ["a"], "domain": "exa mple.com"}),
        json!({"queries": ["a"], "domain": "a.com:8080"}),
    ] {
        assert!(!refused(arguments.clone()).is_empty(), "{arguments}");
    }
    // The largest valid call.
    let query = query_for(json!({"queries": ["가".repeat(200), "b", "c", "d", "e"], "limit": 50}));
    assert_eq!(query.queries.len(), 5);
    assert_eq!(query.limit, 50);
}

#[test]
fn queries_are_trimmed_and_the_defaults_are_filled() {
    let query = query_for(json!({"queries": ["  나루기록  ", "나루기록", "docs"]}));
    assert_eq!(
        query,
        HistoryQuery {
            queries: vec!["나루기록".into(), "docs".into()],
            from_ms: None,
            to_ms: None,
            domain: None,
            limit: 20,
        }
    );
    // A blank `from` is no `from`.
    let query = query_for(json!({"queries": ["a"], "from": "  ", "to": " ", "domain": ""}));
    assert_eq!(
        (query.from_ms, query.to_ms, query.domain),
        (None, None, None)
    );
}

#[test]
fn a_date_is_the_start_or_the_end_of_the_local_day() {
    let bench = Bench::new();
    let host = FakeHistory::answering(Ok(Vec::new()));
    let ask = |clock: &dyn Clock, from: &str, to: &str| {
        let arguments = json!({"queries": ["a"], "from": from, "to": to});
        let mut context = bench.context();
        context.clock = clock;
        tool(&host).execute(&arguments, &context).unwrap();
        let query = host.asked().pop().unwrap().0;
        (query.from_ms.unwrap(), query.to_ms.unwrap())
    };
    // Korea (UTC+9): the 13th begins at 15:00 UTC of the 12th and ends one
    // millisecond before the 14th begins.
    let (from, to) = ask(&ZoneClock(9), "2026-11-13", "2026-11-13");
    assert_eq!(from, NOV_13 - 9 * 3_600_000);
    assert_eq!(to, NOV_13 + DAY - 9 * 3_600_000 - 1);
    // West of UTC (-8).
    let (from, to) = ask(&ZoneClock(-8), "2026-11-13", "2026-11-14");
    assert_eq!(from, NOV_13 + 8 * 3_600_000);
    assert_eq!(to, NOV_13 + 2 * DAY + 8 * 3_600_000 - 1);
    // UTC, the end of February in a leap year and the turn of a year.
    let (from, to) = ask(&ZoneClock(0), "2028-02-29", "2028-02-29");
    assert_eq!(from, 1_835_395_200_000);
    assert_eq!(to, 1_835_395_200_000 + DAY - 1);
    let (from, to) = ask(&ZoneClock(0), "2026-12-31", "2026-12-31");
    assert_eq!(from, 1_798_675_200_000);
    assert_eq!(to, 1_798_761_599_999);
}

#[test]
fn an_rfc_3339_time_carries_its_own_zone() {
    for (text, expected) in [
        ("2026-11-13T00:00:00Z", NOV_13),
        ("2026-11-13t00:00:00z", NOV_13),
        ("2026-11-13T09:30:00+09:00", NOV_13 + 30 * 60_000),
        ("2026-11-12T16:00:00-08:00", NOV_13),
        ("2026-11-13T00:00:00.5Z", NOV_13 + 500),
        ("2026-11-13T00:00:00.123456Z", NOV_13 + 123),
    ] {
        let query =
            query_for(json!({"queries": ["a"], "from": text, "to": "2030-01-01T00:00:00Z"}));
        assert_eq!(query.from_ms, Some(expected), "{text}");
    }
    // The zone of the clock plays no part.
    let bench = Bench::new();
    let host = FakeHistory::answering(Ok(Vec::new()));
    let mut context = bench.context();
    let clock = ZoneClock(-5);
    context.clock = &clock;
    let arguments = json!({"queries": ["a"], "to": "2026-11-13T00:00:00Z"});
    tool(&host).execute(&arguments, &context).unwrap();
    assert_eq!(host.asked()[0].0.to_ms, Some(NOV_13));
    for bad in [
        "2026-11-13T00:00:00",
        "2026-11-13 00:00:00Z",
        "2026-11-13T25:00:00Z",
        "2026-11-13T00:00:00+0900",
        "2026-02-30",
        "2026-1-3",
        "2026-11-13T00:00:00.Z",
        "13/11/2026",
    ] {
        assert!(
            refused(json!({"queries": ["a"], "from": bad})).starts_with("from must be a date"),
            "{bad}"
        );
    }
}

#[test]
fn a_domain_is_a_bare_host_name_in_lower_case() {
    for (given, expected) in [
        ("Example.COM", "example.com"),
        (" .example.com. ", "example.com"),
        ("news.example.com", "news.example.com"),
        ("localhost", "localhost"),
    ] {
        let query = query_for(json!({"queries": ["a"], "domain": given}));
        assert_eq!(query.domain.as_deref(), Some(expected), "{given}");
    }
    // A name in Hangul is spelled the way an address has it.
    let query = query_for(json!({"queries": ["a"], "domain": "나루.한국"}));
    let domain = query.domain.unwrap();
    assert!(domain.is_ascii() && domain.contains("xn--"), "{domain}");
}

#[test]
fn a_host_matches_its_domain_and_the_subdomains_of_it_only() {
    assert!(host_matches("example.com", "example.com"));
    assert!(host_matches("news.example.com", "example.com"));
    assert!(host_matches("a.b.example.com", "example.com"));
    assert!(host_matches("example.com.", "example.com"));
    assert!(!host_matches("badexample.com", "example.com"));
    assert!(!host_matches("example.com.evil.net", "example.com"));
    assert!(!host_matches("com", "example.com"));
    assert!(!host_matches("", "example.com"));
}

#[test]
fn the_result_is_one_line_per_page_newest_first_and_cut_at_the_limit() {
    let base = NOV_13 + 6 * 3_600_000 + 4 * 60_000;
    let host = FakeHistory::answering(Ok(vec![
        hit("https://a.example/old", "Old page", base - DAY, 1),
        hit("https://b.example/new", "New\npage\t\u{7}", base, 12),
        hit("https://c.example/none", "", base - 1_000, 3),
        hit("https://d.example/cut", "Third", base - 2 * DAY, 2),
    ]));
    let bench = Bench::new();
    let output = bench
        .run(&tool(&host), json!({"queries": ["page"], "limit": 3}))
        .unwrap();
    assert!(!output.is_error);
    // The clock of the bench is in Korea: 06:04 UTC is 15:04.
    assert_eq!(
        text_of(&output),
        "- New page — https://b.example/new (last visit 2026-11-13 15:04, 12 visits)\n\
         - (untitled) — https://c.example/none (last visit 2026-11-13 15:03, 3 visits)\n\
         - Old page — https://a.example/old (last visit 2026-11-12 15:04, 1 visit)"
    );
    let results = output.details["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["url"], "https://b.example/new");
    assert_eq!(results[0]["lastVisitMs"], base);
    assert_eq!(results[0]["visitCount"], 12);
    assert_eq!(results[2]["title"], "Old page");
    // The host is told what the model asked.
    let (query, timeout) = host.asked().remove(0);
    assert_eq!((query.limit, timeout), (3, HISTORY_TIMEOUT));
}

#[test]
fn no_page_is_a_plain_sentence_and_an_empty_list() {
    let host = FakeHistory::answering(Ok(Vec::new()));
    let output = Bench::new()
        .run(&tool(&host), json!({"queries": ["nothing"]}))
        .unwrap();
    assert!(!output.is_error);
    assert_eq!(text_of(&output), "No matching history.");
    assert_eq!(output.details, json!({"results": []}));
}

#[test]
fn a_failure_of_the_host_is_an_error_with_a_sentence_of_its_kind() {
    for (answer, text) in [
        (
            HistoryError::NoAnswer,
            "The browsing history could not be read (no answer from the browser).",
        ),
        (
            HistoryError::Busy,
            "The browsing history could not be read (too many searches are waiting).",
        ),
        (HistoryError::Cancelled, "Operation aborted"),
        (
            HistoryError::Failed("no\npermission".into()),
            "The browsing history could not be read (no permission).",
        ),
        (
            HistoryError::Failed(String::new()),
            "The browsing history could not be read.",
        ),
    ] {
        let host = FakeHistory::answering(Err(answer));
        let error = Bench::new()
            .run(&tool(&host), json!({"queries": ["a"]}))
            .unwrap_err();
        assert_eq!(error, text);
    }
    assert_eq!(
        NO_ANSWER,
        "The browsing history could not be read (no answer from the browser)."
    );
}

#[test]
fn a_run_that_was_stopped_does_not_ask() {
    let host = FakeHistory::answering(Ok(Vec::new()));
    let bench = Bench::new();
    bench
        .cancel
        .cancel(crate::agent_rt::clock::CancelReason::Interrupt);
    let error = bench
        .run(&tool(&host), json!({"queries": ["a"]}))
        .unwrap_err();
    assert_eq!(error, "Operation aborted");
    assert!(host.asked().is_empty());
}

#[test]
fn the_title_says_what_is_searched() {
    let host = FakeHistory::answering(Ok(Vec::new()));
    let tool = tool(&host);
    assert_eq!(
        tool.title(&json!({"queries": [" 나루 ", "", "docs"]}))
            .as_deref(),
        Some("방문 기록 검색: 나루, docs")
    );
    assert_eq!(tool.title(&json!({"queries": []})), None);
    assert_eq!(tool.title(&json!({})), None);
}

#[test]
fn the_tool_is_there_only_with_a_host_and_not_in_an_incognito_session() {
    let host = FakeHistory::answering(Ok(Vec::new())) as Arc<dyn HistoryHost>;
    let names = |conditions: &ToolConditions, host: Option<&Arc<dyn HistoryHost>>| {
        assemble_with_history(conditions, &[], None, &[], host).names()
    };
    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::Guard,
        PermissionMode::FullAccess,
    ] {
        let conditions = ToolConditions::top_level(mode);
        assert!(!names(&conditions, None).contains(&"history_search".to_owned()));
        assert!(names(&conditions, Some(&host)).contains(&"history_search".to_owned()));
        let incognito = ToolConditions {
            incognito: true,
            ..conditions
        };
        assert!(!names(&incognito, Some(&host)).contains(&"history_search".to_owned()));
    }
}

#[test]
fn text_is_cleaned_of_control_characters_and_cut_in_characters() {
    assert_eq!(
        clean_text("  a\u{0}b \n\n c\u{202e}d\t", 100),
        "a b c\u{202e}d"
    );
    assert_eq!(clean_text("가나다라마", 3), "가나다");
    assert_eq!(clean_text("가 나 다", 3), "가 나");
    assert_eq!(clean_text("가 \u{1} 나", 3), "가 나");
    assert_eq!(clean_text("\u{1}\u{2}", 10), "");
    assert_eq!(clean_title(&"x".repeat(400)).chars().count(), 300);
}
