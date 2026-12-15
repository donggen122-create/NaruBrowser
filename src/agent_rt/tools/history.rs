//! `history_search`: the model searches the browsing history of the user
//! (docs/CEF_R12_TOOLS.md, 3).
//!
//! Only the built-in extension of the browser can read the history, so the
//! tool does not read it itself: it hands a [`HistoryQuery`] to the
//! [`HistoryHost`] of the application and waits for the answer there. What
//! comes back is checked once more by the host (`shell_history`); this file
//! only turns arguments into a query and the answer into text.

use super::{prefix_at_boundary, Tool, ToolContext, ToolOutput, OPERATION_ABORTED};
use crate::agent_rt::clock::{CancelToken, Clock};
use crate::agent_rt::permission::HISTORY_SEARCH;
use crate::local_time::{civil_from_days, days_from_civil, DAY_MS};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use url::Url;

/// How long a call waits for the browser. The service worker of the
/// extension may take up to 30 seconds to wake.
pub const HISTORY_TIMEOUT: Duration = Duration::from_secs(40);
pub const MAX_QUERIES: usize = 5;
pub const MAX_QUERY_CHARS: usize = 200;
pub const DEFAULT_LIMIT: usize = 20;
pub const MAX_LIMIT: usize = 50;
pub const NO_MATCH: &str = "No matching history.";
pub const NO_ANSWER: &str = "The browsing history could not be read (no answer from the browser).";
const MAX_TITLE_CHARS: usize = 300;

/// What is searched for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryQuery {
    /// 1 to 5 texts, each 1 to 200 characters, already trimmed.
    pub queries: Vec<String>,
    /// First and last millisecond (UTC, Unix epoch) of the visits wanted.
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    /// A host name in lower case: a hit matches when its host is this name
    /// or a subdomain of it.
    pub domain: Option<String>,
    pub limit: usize,
}

/// One page of the history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryHit {
    pub url: String,
    pub title: String,
    pub last_visit_ms: i64,
    pub visit_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryError {
    /// Too many searches wait already.
    Busy,
    /// The browser did not answer in time.
    NoAnswer,
    /// The run was stopped.
    Cancelled,
    /// The browser answered that it could not search, with its reason.
    Failed(String),
}

/// The runtime's view of the history of the browser.
pub trait HistoryHost: Send + Sync {
    /// Asks the browser and blocks the calling thread until it answered,
    /// `timeout` has passed or `cancel` fires. The hits are in the order
    /// of the answer: newest visit first, at most `query.limit`.
    fn search(
        &self,
        query: &HistoryQuery,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<Vec<HistoryHit>, HistoryError>;
}

pub struct HistorySearch {
    host: Arc<dyn HistoryHost>,
    timeout: Duration,
}

impl HistorySearch {
    pub fn new(host: Arc<dyn HistoryHost>) -> Self {
        Self::with_timeout(host, HISTORY_TIMEOUT)
    }

    pub fn with_timeout(host: Arc<dyn HistoryHost>, timeout: Duration) -> Self {
        Self { host, timeout }
    }
}

/// Whether `host` is `domain` or one of its subdomains. Both in lower case.
pub fn host_matches(host: &str, domain: &str) -> bool {
    let host = host.trim_end_matches('.');
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|rest| rest.ends_with('.'))
}

/// Control characters become spaces, runs of white space one space, the
/// ends are trimmed and the text is cut at `max_chars` characters.
pub fn clean_text(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() || c.is_control() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    match out.char_indices().nth(max_chars) {
        Some((end, _)) => out[..end].trim_end().to_owned(),
        None => out,
    }
}

/// The title of a page as a hit shows it.
pub fn clean_title(title: &str) -> String {
    clean_text(title, MAX_TITLE_CHARS)
}

/// A host name as the `url` crate spells it (lower case, punycode), or
/// `None` when the text is not a bare host name.
fn normalize_domain(text: &str) -> Option<String> {
    let text = text.trim().trim_matches('.');
    if text.is_empty()
        || text.len() > 253
        || text.contains(|c: char| c.is_whitespace() || "/\\:@?#[]%".contains(c))
    {
        return None;
    }
    let url = Url::parse(&format!("http://{text}/")).ok()?;
    url.host_str().map(str::to_lowercase)
}

const BAD_TIME: &str = "must be a date like 2026-11-13 or an RFC 3339 time like \
                        2026-11-13T09:30:00+09:00.";

/// `YYYY-MM-DD` (`Some(days since the epoch)`), digits only.
fn parse_date(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = &text[range];
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    };
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    if !(1..=12).contains(&month) || day < 1 {
        return None;
    }
    let days = days_from_civil(year, month as u32, day as u32);
    // 2026-02-31 would roll over into March.
    (civil_from_days(days) == (year, month as u32, day as u32)).then_some(days)
}

/// An RFC 3339 time: `2026-11-13T09:30:00(.5)?(Z|+09:00)`, in UTC
/// milliseconds.
fn parse_rfc3339(text: &str) -> Option<i64> {
    if !text.is_ascii() || text.len() < 20 {
        return None;
    }
    let days = parse_date(&text[..10])?;
    if !matches!(text.as_bytes()[10], b'T' | b't') {
        return None;
    }
    let rest = &text[11..];
    let digits = |s: &str, len: usize| -> Option<i64> {
        (s.len() == len && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    let clock = rest.get(..8)?;
    if clock.as_bytes()[2] != b':' || clock.as_bytes()[5] != b':' {
        return None;
    }
    let (hour, minute, second) = (
        digits(&clock[..2], 2)?,
        digits(&clock[3..5], 2)?,
        digits(&clock[6..], 2)?,
    );
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut rest = &rest[8..];
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let count = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if count == 0 {
            return None;
        }
        let mut padded = fraction[..count.min(3)].to_owned();
        while padded.len() < 3 {
            padded.push('0');
        }
        millis = padded.parse::<i64>().ok()?;
        rest = &fraction[count..];
    }
    let offset_ms = match rest {
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let zone = &rest[1..];
            if zone.len() != 5 || zone.as_bytes()[2] != b':' {
                return None;
            }
            let (h, m) = (digits(&zone[..2], 2)?, digits(&zone[3..], 2)?);
            if h > 23 || m > 59 {
                return None;
            }
            sign * (h * 60 + m) * 60_000
        }
    };
    Some(days * DAY_MS + ((hour * 60 + minute) * 60 + second) * 1_000 + millis - offset_ms)
}

/// The UTC instant at which the local day `days` begins in the zone of the
/// clock. The offset is asked twice: once for the day taken as UTC, then for
/// the instant that gives.
fn local_midnight(clock: &dyn Clock, days: i64) -> i64 {
    let local = days * DAY_MS;
    let guess = local - clock.zone(local).offset_ms;
    local - clock.zone(guess).offset_ms
}

/// `from` or `to` as UTC milliseconds. A date is the start (`from`) or the
/// end (`to`) of that local day.
fn parse_time(clock: &dyn Clock, name: &str, text: &str, end: bool) -> Result<i64, String> {
    if let Some(days) = parse_date(text) {
        return Ok(if end {
            local_midnight(clock, days + 1) - 1
        } else {
            local_midnight(clock, days)
        });
    }
    parse_rfc3339(text).ok_or_else(|| format!("{name} {BAD_TIME}"))
}

/// The arguments of a call as a query.
fn query_of(arguments: &Value, clock: &dyn Clock) -> Result<HistoryQuery, String> {
    let list = arguments["queries"]
        .as_array()
        .filter(|list| (1..=MAX_QUERIES).contains(&list.len()))
        .ok_or_else(|| format!("queries must have 1 to {MAX_QUERIES} texts."))?;
    let mut queries: Vec<String> = Vec::new();
    for item in list {
        let text = item.as_str().map(str::trim).unwrap_or_default();
        let length = text.chars().count();
        if length == 0 || length > MAX_QUERY_CHARS {
            return Err(format!(
                "Every query must have 1 to {MAX_QUERY_CHARS} characters."
            ));
        }
        if !queries.iter().any(|known| known == text) {
            queries.push(text.to_owned());
        }
    }
    let optional = |name: &str| -> Result<Option<&str>, String> {
        match arguments.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.trim()).filter(|text| !text.is_empty())),
            Some(_) => Err(format!("{name} must be a string.")),
        }
    };
    let from_ms = optional("from")?
        .map(|text| parse_time(clock, "from", text, false))
        .transpose()?;
    let to_ms = optional("to")?
        .map(|text| parse_time(clock, "to", text, true))
        .transpose()?;
    if let (Some(from), Some(to)) = (from_ms, to_ms) {
        if from > to {
            return Err("from must not be later than to.".into());
        }
    }
    let domain = optional("domain")?
        .map(|text| {
            normalize_domain(text)
                .ok_or_else(|| "domain must be a host name such as example.com.".to_owned())
        })
        .transpose()?;
    let limit = match arguments.get("limit") {
        None | Some(Value::Null) => DEFAULT_LIMIT,
        Some(value) => match value.as_u64() {
            Some(limit) if (1..=MAX_LIMIT as u64).contains(&limit) => limit as usize,
            _ => {
                return Err(format!(
                    "limit must be a whole number from 1 to {MAX_LIMIT}."
                ))
            }
        },
    };
    Ok(HistoryQuery {
        queries,
        from_ms,
        to_ms,
        domain,
        limit,
    })
}

/// `2026-11-13 15:04` in the zone of the clock.
fn local_stamp(clock: &dyn Clock, utc_ms: i64) -> String {
    let zone = clock.zone(utc_ms);
    let local = utc_ms + zone.offset_ms;
    let (year, month, day) = civil_from_days(local.div_euclid(DAY_MS));
    let minutes = local.rem_euclid(DAY_MS) / 60_000;
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        minutes / 60,
        minutes % 60
    )
}

impl Tool for HistorySearch {
    fn name(&self) -> &str {
        HISTORY_SEARCH
    }

    fn description(&self) -> &str {
        "Search the browsing history of the user: the pages the user visited in this browser. \
         Give 1 to 5 short search texts; a page matches when its title or address contains one \
         of them. Narrow the search with `from` and `to` (a date like 2026-11-13, which means \
         the start of that day for `from` and the end of that day for `to`, or an RFC 3339 \
         time) and with `domain` (a host name; its subdomains match too). Returns the pages \
         newest visit first, one per line, with the title, the address, the time of the last \
         visit and the number of visits. Use it to find a page the user remembers visiting. \
         It needs the permission of the user each time unless a rule allows it."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "queries": {
                    "type": "array", "minItems": 1, "maxItems": MAX_QUERIES,
                    "items": {"type": "string", "minLength": 1, "maxLength": MAX_QUERY_CHARS},
                    "description": "1 to 5 search texts, each up to 200 characters. A page \
                                    matches when its title or address contains one of them."
                },
                "from": {
                    "type": "string",
                    "description": "Only visits from this time on: YYYY-MM-DD (the start of \
                                    that day in the time zone of the computer) or an RFC 3339 \
                                    time."
                },
                "to": {
                    "type": "string",
                    "description": "Only visits up to this time: YYYY-MM-DD (the end of that \
                                    day in the time zone of the computer) or an RFC 3339 \
                                    time."
                },
                "domain": {
                    "type": "string",
                    "description": "Only pages of this host name or of its subdomains, for \
                                    example example.com."
                },
                "limit": {
                    "type": "integer", "minimum": 1, "maximum": MAX_LIMIT,
                    "description": "The most pages to return, 1 to 50; 20 when left out."
                }
            },
            "required": ["queries"],
            "additionalProperties": false
        })
    }

    fn title(&self, arguments: &Value) -> Option<String> {
        let queries: Vec<&str> = arguments["queries"]
            .as_array()?
            .iter()
            .filter_map(|query| query.as_str().map(str::trim))
            .filter(|query| !query.is_empty())
            .collect();
        (!queries.is_empty()).then(|| {
            let joined = queries.join(", ");
            format!("방문 기록 검색: {}", prefix_at_boundary(&joined, 200))
        })
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let query = query_of(arguments, context.clock)?;
        if context.cancel.is_cancelled() {
            return Err(OPERATION_ABORTED.into());
        }
        let hits = match self.host.search(&query, self.timeout, context.cancel) {
            Ok(hits) => hits,
            Err(HistoryError::Cancelled) => return Err(OPERATION_ABORTED.into()),
            Err(HistoryError::NoAnswer) => return Err(NO_ANSWER.into()),
            Err(HistoryError::Busy) => {
                return Err(
                    "The browsing history could not be read (too many searches are \
                            waiting)."
                        .into(),
                )
            }
            Err(HistoryError::Failed(reason)) => {
                let reason = clean_text(&reason, 200);
                return Err(if reason.is_empty() {
                    "The browsing history could not be read.".into()
                } else {
                    format!("The browsing history could not be read ({reason}).")
                });
            }
        };
        let mut hits: Vec<HistoryHit> = hits;
        hits.sort_by_key(|hit| std::cmp::Reverse(hit.last_visit_ms));
        hits.truncate(query.limit);
        let results: Vec<Value> = hits
            .iter()
            .map(|hit| {
                json!({
                    "url": hit.url,
                    "title": hit.title,
                    "lastVisitMs": hit.last_visit_ms,
                    "visitCount": hit.visit_count
                })
            })
            .collect();
        let text = if hits.is_empty() {
            NO_MATCH.to_owned()
        } else {
            hits.iter()
                .map(|hit| {
                    let title = clean_title(&hit.title);
                    let title = if title.is_empty() {
                        "(untitled)"
                    } else {
                        &title
                    };
                    let visits = if hit.visit_count == 1 {
                        "visit"
                    } else {
                        "visits"
                    };
                    format!(
                        "- {title} — {} (last visit {}, {} {visits})",
                        hit.url,
                        local_stamp(context.clock, hit.last_visit_ms),
                        hit.visit_count
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(ToolOutput::text(text).with_details(json!({ "results": results })))
    }
}

#[cfg(test)]
mod tests;
