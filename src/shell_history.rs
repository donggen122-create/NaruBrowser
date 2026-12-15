//! The browsing history as the agent runtime sees it (docs/CEF_R12_TOOLS.md,
//! 3): [`HistoryHost`] over the owner thread of the core.
//!
//! Only the built-in extension of the browser can read the history. A run
//! hands its request to the owner thread ([`ShellHistory`]), which keeps the
//! waiting requests ([`HistoryQueue`]) and publishes the oldest in the state
//! as `ai.history_request`. The extension answers with the command
//! `ai_history_result`; what it sends is not trusted and is checked here
//! ([`clean_answer`]) before a run sees it.

use crate::agent_rt::clock::CancelToken;
use crate::agent_rt::{
    history_clean_text, history_clean_title, host_matches, HistoryError, HistoryHit, HistoryHost,
    HistoryQuery,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use url::Url;

/// Requests that may wait for the browser at the same time.
pub(crate) const MAX_WAITING: usize = 8;
/// Entries of an answer that are looked at.
pub(crate) const MAX_ENTRIES: usize = 200;
/// The longest address that is taken.
pub(crate) const MAX_URL_CHARS: usize = 2_048;
/// The text of an error of the browser that is kept.
const MAX_ERROR_CHARS: usize = 200;
/// How often a waiting call looks whether its run was stopped.
const POLL: Duration = Duration::from_millis(50);

pub(crate) type Outcome = Result<Vec<HistoryHit>, HistoryError>;

/// What a run says to the owner thread.
pub(crate) enum HistoryMsg {
    /// A request that wants an answer on `answer`.
    Request {
        id: String,
        query: HistoryQuery,
        answer: Sender<Outcome>,
    },
    /// The call gave up (time is up or the run was stopped).
    Withdraw(String),
}

struct Waiting {
    id: String,
    query: HistoryQuery,
    answer: Sender<Outcome>,
}

/// The request the extension is asked to answer, as `ai.history_request`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct HistoryRequestView {
    pub id: String,
    pub queries: Vec<String>,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub domain: Option<String>,
    pub limit: usize,
}

/// The requests that wait for the browser, oldest first. Owned by the owner
/// thread of the core.
#[derive(Default)]
pub(crate) struct HistoryQueue {
    waiting: VecDeque<Waiting>,
}

impl HistoryQueue {
    pub(crate) fn handle(&mut self, message: HistoryMsg) {
        match message {
            HistoryMsg::Request { id, query, answer } => {
                if self.waiting.len() >= MAX_WAITING {
                    let _ = answer.send(Err(HistoryError::Busy));
                } else {
                    self.waiting.push_back(Waiting { id, query, answer });
                }
            }
            HistoryMsg::Withdraw(id) => self.waiting.retain(|waiting| waiting.id != id),
        }
    }

    /// The request the state shows: the oldest, absent when none waits.
    pub(crate) fn view(&self) -> Option<HistoryRequestView> {
        self.waiting.front().map(|waiting| HistoryRequestView {
            id: waiting.id.clone(),
            queries: waiting.query.queries.clone(),
            from_ms: waiting.query.from_ms,
            to_ms: waiting.query.to_ms,
            domain: waiting.query.domain.clone(),
            limit: waiting.query.limit,
        })
    }

    /// Completes the request with this id. `false` when none waits under it
    /// (a second answer, a request that was given up): nothing happens.
    pub(crate) fn complete(&mut self, id: &str, answer: Result<&[Value], &str>) -> bool {
        let Some(position) = self.waiting.iter().position(|waiting| waiting.id == id) else {
            return false;
        };
        let waiting = self.waiting.remove(position).expect("position was found");
        let outcome = match answer {
            Ok(entries) => Ok(clean_answer(entries, &waiting.query)),
            Err(reason) => Err(HistoryError::Failed(history_clean_text(
                reason,
                MAX_ERROR_CHARS,
            ))),
        };
        let _ = waiting.answer.send(outcome);
        true
    }
}

/// The `f64` or integer a JSON number is, when it is finite.
fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| number.is_finite())
}

/// What the browser answered, checked again. At most [`MAX_ENTRIES`]
/// entries are looked at; only `http` and `https` addresses with a host and
/// at most [`MAX_URL_CHARS`] characters stay, with a title cleaned and cut;
/// the domain and the range of time of the query are applied; one entry per
/// address (the newest visit, the most visits); newest first; at most
/// `query.limit`.
pub(crate) fn clean_answer(entries: &[Value], query: &HistoryQuery) -> Vec<HistoryHit> {
    let mut by_address: HashMap<String, HistoryHit> = HashMap::new();
    for entry in entries.iter().take(MAX_ENTRIES) {
        let Some(raw) = entry["url"].as_str() else {
            continue;
        };
        if raw.chars().count() > MAX_URL_CHARS {
            continue;
        }
        let Ok(url) = Url::parse(raw) else { continue };
        if !matches!(url.scheme(), "http" | "https") {
            continue;
        }
        let Some(host) = url.host_str() else { continue };
        if query
            .domain
            .as_deref()
            .is_some_and(|domain| !host_matches(&host.to_lowercase(), domain))
        {
            continue;
        }
        let Some(visited) = number(&entry["last_visit_ms"]).filter(|ms| *ms >= 0.0) else {
            continue;
        };
        let last_visit_ms = visited as i64;
        // Only the start of the range is applied again. The browser gives
        // the time of the last visit of a page, whenever the visit that
        // matched was: a page seen inside the range and again after its end
        // has a last visit later than `to` and still belongs to the answer.
        // A last visit before `from` cannot have a visit inside the range.
        if query.from_ms.is_some_and(|from| last_visit_ms < from) {
            continue;
        }
        let visit_count = number(&entry["visit_count"])
            .filter(|count| *count >= 0.0)
            .map_or(1, |count| (count as u64).max(1));
        let title = entry["title"]
            .as_str()
            .map(history_clean_title)
            .unwrap_or_default();
        let address = url.to_string();
        let hit = HistoryHit {
            url: address.clone(),
            title,
            last_visit_ms,
            visit_count,
        };
        match by_address.get_mut(&address) {
            None => {
                by_address.insert(address, hit);
            }
            Some(known) => {
                known.visit_count = known.visit_count.max(hit.visit_count);
                if hit.last_visit_ms > known.last_visit_ms {
                    known.last_visit_ms = hit.last_visit_ms;
                    if !hit.title.is_empty() {
                        known.title = hit.title;
                    }
                } else if known.title.is_empty() {
                    known.title = hit.title;
                }
            }
        }
    }
    let mut hits: Vec<HistoryHit> = by_address.into_values().collect();
    hits.sort_by(|a, b| {
        b.last_visit_ms
            .cmp(&a.last_visit_ms)
            .then_with(|| a.url.cmp(&b.url))
    });
    hits.truncate(query.limit);
    hits
}

/// The host the runtime's `history_search` asks. It runs on the threads of
/// the runs and only talks to the owner thread through `send`.
pub(crate) struct ShellHistory {
    send: Box<dyn Fn(HistoryMsg) -> bool + Send + Sync>,
    counter: AtomicU64,
}

impl ShellHistory {
    /// `send` hands a message to the owner thread and says whether it got
    /// there.
    pub(crate) fn new(send: impl Fn(HistoryMsg) -> bool + Send + Sync + 'static) -> Self {
        Self {
            send: Box::new(send),
            counter: AtomicU64::new(0),
        }
    }

    /// An id no earlier request of this or an earlier process had: the
    /// extension remembers the ids it answered.
    fn new_id(&self) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis());
        format!("h{now}-{}", self.counter.fetch_add(1, Ordering::AcqRel) + 1)
    }
}

impl HistoryHost for ShellHistory {
    fn search(&self, query: &HistoryQuery, timeout: Duration, cancel: &CancelToken) -> Outcome {
        if cancel.is_cancelled() {
            return Err(HistoryError::Cancelled);
        }
        let id = self.new_id();
        let (answer, receiver) = mpsc::channel();
        let sent = (self.send)(HistoryMsg::Request {
            id: id.clone(),
            query: query.clone(),
            answer,
        });
        if !sent {
            return Err(HistoryError::NoAnswer);
        }
        let deadline = Instant::now() + timeout;
        let given_up = loop {
            if cancel.is_cancelled() {
                break HistoryError::Cancelled;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break HistoryError::NoAnswer;
            }
            match receiver.recv_timeout(left.min(POLL)) {
                Ok(outcome) => return outcome,
                Err(RecvTimeoutError::Timeout) => {}
                // The core ended without answering.
                Err(RecvTimeoutError::Disconnected) => return Err(HistoryError::NoAnswer),
            }
        };
        (self.send)(HistoryMsg::Withdraw(id));
        // An answer that came while this was decided is not thrown away.
        receiver.try_recv().unwrap_or(Err(given_up))
    }
}

#[cfg(test)]
mod tests;
