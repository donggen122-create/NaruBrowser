use super::*;
use crate::agent_rt::provider::fixture::HISTORY_ANSWER;
use crate::agent_rt::test_support::START_MS;
use crate::agent_rt::{HistoryError, HistoryHit, HistoryHost, HistoryQuery};
use crate::shell_history::MAX_WAITING;

type Outcome = Result<Vec<HistoryHit>, HistoryError>;

/// The host a run would ask, over the channel of this core.
fn host(shell: &Shell) -> Arc<ShellHistory> {
    let sender = Mutex::new(shell.handle.sender.clone());
    Arc::new(ShellHistory::new(move |message| {
        sender
            .lock()
            .unwrap()
            .send(Message::History(message))
            .is_ok()
    }))
}

fn query(text: &str) -> HistoryQuery {
    HistoryQuery {
        queries: vec![text.into()],
        from_ms: Some(1_000),
        to_ms: Some(9_000_000_000_000),
        domain: Some("example.com".into()),
        limit: 7,
    }
}

fn search(
    host: &Arc<ShellHistory>,
    query: HistoryQuery,
    timeout: Duration,
    cancel: &crate::agent_rt::clock::CancelToken,
) -> std::thread::JoinHandle<Outcome> {
    let host = Arc::clone(host);
    let cancel = cancel.clone();
    std::thread::spawn(move || host.search(&query, timeout, &cancel))
}

fn request_of(shell: &Shell) -> Value {
    wait_until(&shell.handle, |ai| ai["history_request"].is_object()).1["history_request"].clone()
}

fn no_request(shell: &Shell) {
    wait_until(&shell.handle, |ai| ai["history_request"].is_null());
}

fn answer(shell: &Shell, id: &Value, results: Value) -> Result<u64, CommandError> {
    send(
        &shell.handle,
        json!({"type": "ai_history_result", "id": id, "results": results}),
    )
}

fn entry(url: &str, title: &str, last: i64, count: u64) -> Value {
    json!({"url": url, "title": title, "last_visit_ms": last, "visit_count": count})
}

#[test]
fn a_request_is_published_and_the_command_completes_it_with_a_checked_answer() {
    let shell = shell_in(TestProfile::new(), true, None);
    let (_, ai) = state(&shell.handle);
    assert!(ai.get("history_request").is_none());
    let host = host(&shell);
    let call = search(
        &host,
        query("나루"),
        Duration::from_secs(30),
        &Default::default(),
    );
    let request = request_of(&shell);
    let id = request["id"].clone();
    assert_eq!(
        request,
        json!({"id": id, "queries": ["나루"], "from_ms": 1_000,
            "to_ms": 9_000_000_000_000_i64, "domain": "example.com", "limit": 7})
    );
    let long = format!("https://example.com/{}", "a".repeat(2_100));
    let mut entries = vec![
        entry("https://example.com/old", "Old", 5_000, 1),
        entry("https://news.example.com/new", "한\n줄", 8_000, 4),
        entry("https://example.com/new2", "Dup", 6_000, 1),
        entry("https://example.com/new2", "Dup", 7_000, 3),
        // What must not come through.
        entry("javascript:alert(1)", "x", 7_500, 1),
        entry("file:///C:/a.txt", "x", 7_500, 1),
        entry("https://other.org/", "wrong domain", 7_500, 1),
        entry("https://example.com/early", "too early", 999, 1),
        entry(&long, "long", 7_500, 1),
    ];
    entries.push(entry(
        "https://example.com/title",
        &"가".repeat(400),
        4_000,
        1,
    ));
    answer(&shell, &id, json!(entries)).unwrap();
    let hits = call.join().unwrap().unwrap();
    assert_eq!(
        hits.iter().map(|hit| hit.url.as_str()).collect::<Vec<_>>(),
        [
            "https://news.example.com/new",
            "https://example.com/new2",
            "https://example.com/old",
            "https://example.com/title"
        ]
    );
    assert_eq!(hits[0].title, "한 줄");
    assert_eq!((hits[1].last_visit_ms, hits[1].visit_count), (7_000, 3));
    assert_eq!(hits[3].title.chars().count(), 300);
    no_request(&shell);
    shell.handle.shutdown();
}

#[test]
fn an_error_answer_and_the_answers_that_do_not_count() {
    let shell = shell_in(TestProfile::new(), true, None);
    let host = host(&shell);
    let call = search(
        &host,
        query("x"),
        Duration::from_secs(30),
        &Default::default(),
    );
    let id = request_of(&shell)["id"].clone();
    let before = state(&shell.handle).1;
    // An id nobody waits for: refused, and nothing is said in
    // `ai.error`.
    let refusal = answer(&shell, &json!("h0-0"), json!([])).unwrap_err();
    assert!(
        matches!(refusal, CommandError::Rejected { .. }),
        "{refusal:?}"
    );
    // Neither results nor an error, or both: a bad command.
    for command in [
        json!({"type": "ai_history_result", "id": id}),
        json!({"type": "ai_history_result", "id": id, "results": [], "error": "x"}),
    ] {
        assert_eq!(send(&shell.handle, command), Err(CommandError::BadCommand));
    }
    // Unknown fields are not accepted like in every command.
    assert_eq!(
        send(
            &shell.handle,
            json!({"type": "ai_history_result", "id": id, "results": [], "x": 1})
        ),
        Err(CommandError::BadCommand)
    );
    let after = state(&shell.handle).1;
    assert_eq!(after["error"], before["error"]);
    assert_eq!(after["error"], "");
    assert_eq!(after["history_request"]["id"], id);
    // The error of the browser ends the call.
    send(
        &shell.handle,
        json!({"type": "ai_history_result", "id": id, "error": "no\npermission"}),
    )
    .unwrap();
    assert_eq!(
        call.join().unwrap(),
        Err(HistoryError::Failed("no permission".into()))
    );
    // A second answer to the same id finds nothing and is ignored.
    assert!(matches!(
        answer(&shell, &id, json!([])),
        Err(CommandError::Rejected { .. })
    ));
    assert_eq!(state(&shell.handle).1["error"], "");
    no_request(&shell);
    shell.handle.shutdown();
}

#[test]
fn eight_requests_wait_the_oldest_is_shown_and_a_ninth_is_refused() {
    let shell = shell_in(TestProfile::new(), true, None);
    let host = host(&shell);
    let cancel = crate::agent_rt::clock::CancelToken::new();
    let mut calls = Vec::new();
    for n in 0..MAX_WAITING {
        calls.push(search(
            &host,
            query(&format!("q{n}")),
            Duration::from_secs(60),
            &cancel,
        ));
        // One after the other, so that the order of arrival is
        // known; the first is shown at once.
        if n == 0 {
            request_of(&shell);
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    let ninth = host.search(&query("q8"), Duration::from_secs(60), &cancel);
    assert_eq!(ninth, Err(HistoryError::Busy));
    // Answering the oldest shows the next one, in order.
    let mut seen = Vec::new();
    for n in 0..MAX_WAITING {
        let wanted = format!("q{n}");
        let ai = wait_until(&shell.handle, |ai| {
            ai["history_request"]["queries"] == json!([wanted])
        })
        .1;
        seen.push(wanted);
        let id = ai["history_request"]["id"].clone();
        answer(&shell, &id, json!([])).unwrap();
    }
    assert_eq!(seen.len(), MAX_WAITING);
    for call in calls {
        assert_eq!(call.join().unwrap(), Ok(Vec::new()));
    }
    no_request(&shell);
    shell.handle.shutdown();
}

#[test]
fn a_call_that_gives_up_is_taken_out_of_the_state() {
    let shell = shell_in(TestProfile::new(), true, None);
    let host = host(&shell);
    // The time is up: a short limit instead of the 40 seconds.
    let call = search(
        &host,
        query("zeit"),
        Duration::from_millis(400),
        &Default::default(),
    );
    assert_eq!(request_of(&shell)["queries"], json!(["zeit"]));
    assert_eq!(call.join().unwrap(), Err(HistoryError::NoAnswer));
    no_request(&shell);
    // The run is stopped.
    let cancel = crate::agent_rt::clock::CancelToken::new();
    let call = search(&host, query("stopp"), Duration::from_secs(60), &cancel);
    assert_eq!(request_of(&shell)["queries"], json!(["stopp"]));
    cancel.cancel(crate::agent_rt::clock::CancelReason::Interrupt);
    assert_eq!(call.join().unwrap(), Err(HistoryError::Cancelled));
    no_request(&shell);
    shell.handle.shutdown();
}

fn last_answer(shell: &Shell, id: &str) -> String {
    all_rows(shell, id)
        .iter()
        .rev()
        .find(|row| row["role"] == "assistant")
        .unwrap()["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|part| part["type"] == "text")
        .map(|part| part["text"].as_str().unwrap())
        .collect()
}

#[test]
fn a_conversation_asks_first_then_waits_for_the_browser_and_quotes_the_result() {
    let shell = shell(Scenario::History);
    ask(&shell, "기록을 찾아 줘", false).unwrap();
    // No rule: the user is asked first, with the title of the
    // call.
    let ai = waiting(&shell);
    let id = conversation_id(&ai);
    let asked = ai["session"]["suspension"].clone();
    assert_eq!(asked["request"]["name"], "history_search");
    assert_eq!(asked["request"]["title"], "방문 기록 검색: 나루기록시험");
    assert!(ai["history_request"].is_null());
    resolve(&shell, &id, &asked, json!({"verdict": "allow"})).unwrap();
    // Now the run waits for the extension.
    let request = request_of(&shell);
    assert_eq!(request["queries"], json!(["나루기록시험"]));
    assert_eq!(request["limit"], 20);
    assert!(request["from_ms"].is_null() && request["domain"].is_null());
    answer(
        &shell,
        &request["id"],
        json!([entry(
            "https://example.com/나루",
            "나루기록시험 문서",
            START_MS,
            3
        )]),
    )
    .unwrap();
    session_is(&shell, "idle");
    let rows = tool_results(&shell, &id);
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].1, "{rows:?}");
    assert!(rows[0]
        .2
        .starts_with("- 나루기록시험 문서 — https://example.com/"));
    assert!(rows[0].2.ends_with("3 visits)"), "{}", rows[0].2);
    let said = last_answer(&shell, &id);
    // The model reads the result inside the marks of untrusted
    // text, so the quote is of those.
    assert!(said.starts_with(&format!("{HISTORY_ANSWER}\n\n")), "{said}");
    assert!(said.contains("나루기록시험 문서"), "{said}");
    no_request(&shell);
    shell.handle.shutdown();
}

#[test]
fn stopping_the_run_takes_its_request_out_of_the_state() {
    let shell = shell(Scenario::History);
    ask(&shell, "기록을 찾아 줘", false).unwrap();
    let ai = waiting(&shell);
    let id = conversation_id(&ai);
    let asked = ai["session"]["suspension"].clone();
    resolve(&shell, &id, &asked, json!({"verdict": "allow"})).unwrap();
    request_of(&shell);
    send(&shell.handle, json!({"type": "ai_cancel"})).unwrap();
    session_is(&shell, "interrupted");
    no_request(&shell);
    let rows = tool_results(&shell, &id);
    assert!(rows[0].1, "{rows:?}");
    shell.handle.shutdown();
}

#[test]
fn a_rule_that_allows_the_tool_skips_the_card_and_a_no_answer_is_an_error() {
    let shell = shell(Scenario::History);
    send(
        &shell.handle,
        json!({"type": "ai_permission_settings_set",
            "tool_rules": [{"pattern": "history_search", "action": "allow"}]}),
    )
    .unwrap();
    ask(&shell, "기록을 찾아 줘", false).unwrap();
    let request = request_of(&shell);
    // The browser answers that it could not search.
    send(
        &shell.handle,
        json!({"type": "ai_history_result", "id": request["id"],
            "error": "history is not available"}),
    )
    .unwrap();
    session_is(&shell, "idle");
    let id = conversation_id(&state(&shell.handle).1);
    let rows = tool_results(&shell, &id);
    assert_eq!(
        rows[0],
        (
            "fx_history_0".to_owned(),
            true,
            "The browsing history could not be read (history is not available).".to_owned()
        )
    );
    shell.handle.shutdown();
}
