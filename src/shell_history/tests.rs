//! The tests of the history host: what an answer of the browser becomes,
//! the queue of waiting requests and the wait of a call, with a short
//! limit of time instead of the real 40 seconds.

use super::*;
use crate::agent_rt::clock::CancelReason;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::thread;

fn query() -> HistoryQuery {
    HistoryQuery {
        queries: vec!["나루".into()],
        from_ms: None,
        to_ms: None,
        domain: None,
        limit: 20,
    }
}

fn entry(url: &str, title: &str, last: i64, count: u64) -> Value {
    json!({"url": url, "title": title, "last_visit_ms": last, "visit_count": count})
}

fn urls(hits: &[HistoryHit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.url.as_str()).collect()
}

#[test]
fn only_http_and_https_addresses_of_a_sane_length_stay() {
    let long = format!("https://example.com/{}", "a".repeat(2_040));
    assert!(long.chars().count() > MAX_URL_CHARS);
    let exact = format!("https://example.com/{}", "b".repeat(2_048 - 20));
    assert_eq!(exact.chars().count(), MAX_URL_CHARS);
    let entries = vec![
        entry("https://example.com/a", "A", 10, 1),
        entry("http://example.com/b", "B", 9, 1),
        entry("javascript:alert(1)", "x", 8, 1),
        entry("file:///C:/secret.txt", "x", 7, 1),
        entry("chrome://settings", "x", 6, 1),
        entry("data:text/html,hi", "x", 5, 1),
        entry("ftp://example.com/f", "x", 4, 1),
        entry("not an address", "x", 3, 1),
        entry(&long, "long", 2, 1),
        entry(&exact, "exact", 1, 1),
        json!({"title": "no url", "last_visit_ms": 5}),
        json!({"url": 5, "last_visit_ms": 5}),
        json!("plain text"),
        json!(null),
    ];
    let hits = clean_answer(&entries, &query());
    assert_eq!(
        urls(&hits),
        [
            "https://example.com/a",
            "http://example.com/b",
            exact.as_str()
        ]
    );
}

#[test]
fn at_most_200_entries_are_looked_at_and_limit_cuts_the_rest() {
    let entries: Vec<Value> = (0..300)
        .map(|n| entry(&format!("https://example.com/{n}"), "t", 1_000 + n, 1))
        .collect();
    let hits = clean_answer(
        &entries,
        &HistoryQuery {
            limit: 50,
            ..query()
        },
    );
    assert_eq!(hits.len(), 50);
    // Only the first 200 entries (0..200) were looked at: the newest of
    // them is 199, not 299.
    assert_eq!(hits[0].url, "https://example.com/199");
    assert_eq!(hits[49].url, "https://example.com/150");
    let all = clean_answer(
        &entries,
        &HistoryQuery {
            limit: 50,
            ..query()
        },
    );
    assert_eq!(all, hits);
}

#[test]
fn titles_are_cleaned_and_cut_and_numbers_are_taken_as_they_come() {
    let title = format!("한\n줄\u{0}\u{7}\t제목{}", "x".repeat(400));
    let entries = vec![
        json!({"url": "https://a.example/", "title": title, "last_visit_ms": 1_700_000_000_123.0,
               "visit_count": 3.0}),
        json!({"url": "https://b.example/", "title": 7, "last_visit_ms": 5, "visit_count": -2}),
        json!({"url": "https://c.example/", "last_visit_ms": 4}),
        // No time, a time that is no number or below zero: not a visit.
        json!({"url": "https://d.example/", "title": "d"}),
        json!({"url": "https://e.example/", "title": "e", "last_visit_ms": "5"}),
        json!({"url": "https://f.example/", "title": "f", "last_visit_ms": -1}),
    ];
    let hits = clean_answer(&entries, &query());
    assert_eq!(
        urls(&hits),
        [
            "https://a.example/",
            "https://b.example/",
            "https://c.example/"
        ]
    );
    assert!(
        hits[0].title.starts_with("한 줄 제목x"),
        "{}",
        hits[0].title
    );
    assert_eq!(hits[0].title.chars().count(), 300);
    assert!(!hits[0].title.contains(char::is_control));
    assert_eq!(
        (hits[0].last_visit_ms, hits[0].visit_count),
        (1_700_000_000_123, 3)
    );
    // A count that is not there or not sane is one visit; a title that is
    // not text is none.
    assert_eq!((hits[1].title.as_str(), hits[1].visit_count), ("", 1));
    assert_eq!(hits[2].visit_count, 1);
}

#[test]
fn the_domain_and_the_start_of_the_range_are_applied_again() {
    let entries = vec![
        entry("https://example.com/a", "a", 100, 1),
        entry("https://news.example.com/b", "b", 200, 1),
        entry("https://badexample.com/c", "c", 150, 1),
        entry("https://example.com.evil.net/d", "d", 150, 1),
        entry("https://other.org/e?x=example.com", "e", 150, 1),
        entry("https://EXAMPLE.com/f", "f", 50, 1),
        entry("https://example.com/g", "g", 300, 1),
    ];
    let wanted = HistoryQuery {
        domain: Some("example.com".into()),
        from_ms: Some(100),
        to_ms: Some(200),
        ..query()
    };
    // A last visit after the end stays (`g`): the page may have been seen
    // inside the range and again later; the browser applies the end.
    assert_eq!(
        urls(&clean_answer(&entries, &wanted)),
        [
            "https://example.com/g",
            "https://news.example.com/b",
            "https://example.com/a"
        ]
    );
    // The border of the start is in.
    let narrow = HistoryQuery {
        from_ms: Some(50),
        to_ms: Some(50),
        ..wanted
    };
    assert_eq!(
        urls(&clean_answer(&entries, &narrow)),
        [
            "https://example.com/g",
            "https://news.example.com/b",
            "https://example.com/a",
            "https://example.com/f"
        ]
    );
    // No domain, no range: everything with a sane address.
    assert_eq!(clean_answer(&entries, &query()).len(), 7);
}

#[test]
fn one_entry_stays_for_an_address_with_its_newest_visit_and_most_visits() {
    let entries = vec![
        entry("https://example.com/a", "", 100, 2),
        entry("https://example.com/a", "Newer", 300, 5),
        entry("https://example.com/a", "Older", 200, 9),
        entry("https://example.com/b", "B", 50, 1),
        entry("https://example.com/b", "", 60, 1),
    ];
    let hits = clean_answer(&entries, &query());
    assert_eq!(
        hits,
        vec![
            HistoryHit {
                url: "https://example.com/a".into(),
                title: "Newer".into(),
                last_visit_ms: 300,
                visit_count: 9
            },
            HistoryHit {
                url: "https://example.com/b".into(),
                title: "B".into(),
                last_visit_ms: 60,
                visit_count: 1
            },
        ]
    );
}

#[test]
fn the_newest_come_first_and_equal_times_have_a_fixed_order() {
    let entries = vec![
        entry("https://b.example/", "b", 5, 1),
        entry("https://c.example/", "c", 9, 1),
        entry("https://a.example/", "a", 5, 1),
    ];
    assert_eq!(
        urls(&clean_answer(&entries, &query())),
        [
            "https://c.example/",
            "https://a.example/",
            "https://b.example/"
        ]
    );
}

/// A host whose messages go straight into a queue, as the owner thread
/// would handle them.
fn hosted() -> (Arc<Mutex<HistoryQueue>>, Arc<ShellHistory>) {
    let queue = Arc::new(Mutex::new(HistoryQueue::default()));
    let target = Arc::clone(&queue);
    let host = ShellHistory::new(move |message| {
        target.lock().unwrap().handle(message);
        true
    });
    (queue, Arc::new(host))
}

fn waiting_view(queue: &Mutex<HistoryQueue>) -> HistoryRequestView {
    for _ in 0..400 {
        if let Some(view) = queue.lock().unwrap().view() {
            return view;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("no request is waiting");
}

fn search_in_thread(
    host: &Arc<ShellHistory>,
    timeout: Duration,
    cancel: &CancelToken,
) -> thread::JoinHandle<Outcome> {
    let host = Arc::clone(host);
    let cancel = cancel.clone();
    thread::spawn(move || host.search(&query(), timeout, &cancel))
}

#[test]
fn a_request_is_published_and_an_answer_ends_the_wait() {
    let (queue, host) = hosted();
    let call = search_in_thread(&host, Duration::from_secs(20), &CancelToken::new());
    let view = waiting_view(&queue);
    assert!(view.id.starts_with('h'));
    assert_eq!(view.queries, ["나루"]);
    assert_eq!(
        (view.from_ms, view.to_ms, view.domain, view.limit),
        (None, None, None, 20)
    );
    let entries = [entry("https://example.com/", "나루", 5, 1)];
    assert!(queue.lock().unwrap().complete(&view.id, Ok(&entries)));
    let hits = call.join().unwrap().unwrap();
    assert_eq!(urls(&hits), ["https://example.com/"]);
    assert!(queue.lock().unwrap().view().is_none());
    // The second answer to the same id finds nothing.
    assert!(!queue.lock().unwrap().complete(&view.id, Ok(&entries)));
}

#[test]
fn an_error_of_the_browser_is_cleaned_and_kept_short() {
    let (queue, host) = hosted();
    let call = search_in_thread(&host, Duration::from_secs(20), &CancelToken::new());
    let view = waiting_view(&queue);
    let reason = format!("boom\n\u{7}{}", "x".repeat(500));
    assert!(queue.lock().unwrap().complete(&view.id, Err(&reason)));
    match call.join().unwrap() {
        Err(HistoryError::Failed(text)) => {
            assert!(text.starts_with("boom x"), "{text}");
            assert_eq!(text.chars().count(), 200);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_oldest_request_is_shown_first_and_the_next_follows_its_end() {
    let (queue, host) = hosted();
    let cancel = CancelToken::new();
    let mut calls = Vec::new();
    let mut ids = Vec::new();
    for _ in 0..3 {
        calls.push(search_in_thread(&host, Duration::from_secs(20), &cancel));
        // One at a time, so that the order of arrival is known.
        let wanted = calls.len();
        for _ in 0..400 {
            if queue.lock().unwrap().waiting.len() == wanted {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        ids.push(
            queue
                .lock()
                .unwrap()
                .waiting
                .back()
                .map(|w| w.id.clone())
                .unwrap(),
        );
    }
    for (position, id) in ids.iter().enumerate() {
        assert_eq!(queue.lock().unwrap().view().unwrap().id, *id, "{position}");
        assert!(queue.lock().unwrap().complete(id, Ok(&[])));
    }
    assert!(queue.lock().unwrap().view().is_none());
    for call in calls {
        assert_eq!(call.join().unwrap(), Ok(Vec::new()));
    }
}

#[test]
fn a_ninth_request_is_refused_at_once_and_the_eight_wait_on() {
    let (queue, host) = hosted();
    let cancel = CancelToken::new();
    let calls: Vec<_> = (0..MAX_WAITING)
        .map(|_| search_in_thread(&host, Duration::from_secs(20), &cancel))
        .collect();
    for _ in 0..400 {
        if queue.lock().unwrap().waiting.len() == MAX_WAITING {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(queue.lock().unwrap().waiting.len(), MAX_WAITING);
    let started = Instant::now();
    let ninth = host.search(&query(), Duration::from_secs(20), &CancelToken::new());
    assert_eq!(ninth, Err(HistoryError::Busy));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(queue.lock().unwrap().waiting.len(), MAX_WAITING);
    // Stopping the runs frees them.
    cancel.cancel(CancelReason::Interrupt);
    for call in calls {
        assert_eq!(call.join().unwrap(), Err(HistoryError::Cancelled));
    }
    assert!(queue.lock().unwrap().view().is_none());
}

#[test]
fn a_call_that_times_out_is_taken_out_of_the_queue() {
    let (queue, host) = hosted();
    let started = Instant::now();
    let outcome = host.search(&query(), Duration::from_millis(200), &CancelToken::new());
    assert_eq!(outcome, Err(HistoryError::NoAnswer));
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(queue.lock().unwrap().view().is_none());
}

#[test]
fn a_stopped_run_ends_its_wait_at_once_and_leaves_no_request() {
    let (queue, host) = hosted();
    let cancel = CancelToken::new();
    let call = search_in_thread(&host, Duration::from_secs(60), &cancel);
    waiting_view(&queue);
    let started = Instant::now();
    cancel.cancel(CancelReason::Abort);
    assert_eq!(call.join().unwrap(), Err(HistoryError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(queue.lock().unwrap().view().is_none());
    // A run that was stopped before does not even ask.
    assert_eq!(
        host.search(&query(), Duration::from_secs(60), &cancel),
        Err(HistoryError::Cancelled)
    );
    assert!(queue.lock().unwrap().view().is_none());
}

#[test]
fn a_core_that_is_gone_is_no_answer() {
    let host = ShellHistory::new(|_| false);
    assert_eq!(
        host.search(&query(), Duration::from_secs(60), &CancelToken::new()),
        Err(HistoryError::NoAnswer)
    );
    // The core ended with the request in its hands.
    let host = ShellHistory::new(|message| {
        drop(message);
        true
    });
    assert_eq!(
        host.search(&query(), Duration::from_secs(60), &CancelToken::new()),
        Err(HistoryError::NoAnswer)
    );
}

#[test]
fn ids_are_not_repeated() {
    let host = ShellHistory::new(|_| true);
    let ids: std::collections::HashSet<String> = (0..50).map(|_| host.new_id()).collect();
    assert_eq!(ids.len(), 50);
}
