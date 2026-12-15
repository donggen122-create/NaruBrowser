//! How recent popups were requested, for the built-in extension.
//!
//! CEF creates every popup of a browser it manages as a new top-level window,
//! also when the page asked for a tab (`target=_blank`, `window.open(url)`
//! without window features, Ctrl+click). Chrome would open those as tabs next
//! to the opener. The host cannot place a popup in an existing window, but the
//! extension can move its tab there (`chrome.tabs.move` keeps the page and its
//! `window.opener`). The extension sees the new tab through
//! `chrome.webNavigation.onCreatedNavigationTarget`, which says nothing about
//! the request, so it asks here: `POST /v1/popup-intent {"url": …}`.
//!
//! Entries live [`TTL`] and are taken once. Only the disposition is kept
//! with the URL, and nothing is written to disk or to the log.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(10);
const MAX_ENTRIES: usize = 32;

struct Entry {
    url: String,
    disposition: &'static str,
    at: Instant,
}

static RECENT: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

/// The name the extension acts on, from a raw `cef_window_open_disposition_t`.
pub fn disposition_name(raw: i32) -> &'static str {
    match raw {
        3 => "foreground_tab",
        4 => "background_tab",
        5 => "popup",
        6 => "window",
        _ => "other",
    }
}

/// Called on the UI thread when a popup is allowed to be created. A tab
/// request of a tab the agent is working in is an `agent_tab`: the extension
/// puts it next to its opener and leaves in front what the user has in front.
pub fn remember(url: &str, raw_disposition: i32, agent_at_work: bool) {
    if url.is_empty() {
        return;
    }
    let disposition = match disposition_name(raw_disposition) {
        "foreground_tab" | "background_tab" if agent_at_work => "agent_tab",
        name => name,
    };
    let now = Instant::now();
    let mut recent = RECENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    recent.retain(|entry| now.duration_since(entry.at) < TTL);
    if recent.len() == MAX_ENTRIES {
        recent.pop_front();
    }
    recent.push_back(Entry {
        url: url.to_owned(),
        disposition,
        at: now,
    });
}

/// The disposition of the oldest unexpired popup to `url`, removed from the
/// list; `"unknown"` when there is none.
pub fn take(url: &str) -> &'static str {
    let now = Instant::now();
    let mut recent = RECENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    recent.retain(|entry| now.duration_since(entry.at) < TTL);
    match recent.iter().position(|entry| entry.url == url) {
        Some(index) => recent.remove(index).map_or("unknown", |entry| entry.disposition),
        None => "unknown",
    }
}

/// `POST /v1/popup-intent` body → reply body.
pub fn reply(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let url = value.get("url")?.as_str()?;
    Some(format!(r#"{{"disposition":"{}"}}"#, take(url)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_taken_once_by_url() {
        remember("http://127.0.0.1:9/a", 3, false);
        remember("http://127.0.0.1:9/b", 5, false);
        remember("http://127.0.0.1:9/a", 4, false);
        assert_eq!(take("http://127.0.0.1:9/b"), "popup");
        assert_eq!(take("http://127.0.0.1:9/a"), "foreground_tab");
        assert_eq!(take("http://127.0.0.1:9/a"), "background_tab");
        assert_eq!(take("http://127.0.0.1:9/a"), "unknown");
        assert_eq!(reply(br#"{"url":"http://127.0.0.1:9/none"}"#).as_deref(), Some(r#"{"disposition":"unknown"}"#));
        assert_eq!(reply(b"[]"), None);
    }

    #[test]
    fn a_tab_request_of_a_working_agent_tab_is_an_agent_tab() {
        remember("http://127.0.0.1:9/agent-a", 3, true);
        remember("http://127.0.0.1:9/agent-b", 4, true);
        // A real popup (window features) and a new window stay what they are.
        remember("http://127.0.0.1:9/agent-c", 5, true);
        remember("http://127.0.0.1:9/agent-d", 6, true);
        assert_eq!(take("http://127.0.0.1:9/agent-a"), "agent_tab");
        assert_eq!(take("http://127.0.0.1:9/agent-b"), "agent_tab");
        assert_eq!(take("http://127.0.0.1:9/agent-c"), "popup");
        assert_eq!(take("http://127.0.0.1:9/agent-d"), "window");
    }
}
