//! Local AI token usage report: what the provider reported in the assistant
//! rows of `<profile>\naru\ai\sessions\<date>_<id>\messages.jsonl`.
//!
//! `profile` is the raw `--profile` directory the CEF shell was started with.
//!
//! Only counts the provider itself gave are summed (`usage` of an assistant
//! row, stored by `agent_rt::provider::openai::usage_of`: `input` is the
//! non-cached input, `cache_read` and `cache_write` are separate, and
//! `total_tokens` is the provider's own total, never recomputed). Rows
//! without `usage` are counted as `unreported_rows`; nothing is estimated and
//! nothing here is a bill. No title, text, tool data or path is returned.
//!
//! Scope and limits:
//! * One account root. A missing root is an empty report; a root that exists
//!   but is not a real folder chain, or a session that cannot be read, makes
//!   the report partial. No other folder is searched. The old structure's
//!   `workspace.json` conversations carry no usage and are not read.
//! * Every folder from the profile down to a session is held open (see
//!   `agent_rt::browser::hold_session_directories`) while it is listed or its
//!   file is read, and the file is opened through `open_session_file`, so a
//!   link cannot be swapped in between check and use.
//! * Branches and side chats/forks copy assistant rows byte for byte. The
//!   identity of a row is the SHA-256 of its whole persisted line (text,
//!   provider response data, usage, timestamp), so two different answers that
//!   happen to share a millisecond and usage stay two rows. Only digests are
//!   kept, never content. A row is counted as often as the file that holds it
//!   most often: identical rows repeated in one session all count, while the
//!   copies in forks do not. A copy that was re-serialised on the way (other
//!   key order or spacing) would not match and would be counted again.
//! * File times are never used to skip a file: a restored or copied file says
//!   nothing about when its rows were made.
//! * Each file is read only up to the length it had when it was opened, so a
//!   run that is writing does not make the report fail; its cut-off last line
//!   is counted as `rows_unterminated`, not as damage.
//! * Sums stay within the exact integer range of JavaScript (2^53 - 1); a sum
//!   that would exceed it is held at that value and the report is partial.
//! * Only one report runs at a time in the process.

use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, Metadata};
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const DAY_MS: i64 = 86_400_000;
const MAX_RANGE_DAYS: i64 = 366;
const MAX_BODY_BYTES: usize = 4096;
const MAX_NAME_CHARS: usize = 128;
/// 2^53 - 1: the largest integer a JavaScript number holds exactly.
const MAX_EXACT: u64 = 9_007_199_254_740_991;

const TOO_LARGE: &str = "요청이 너무 큽니다";
const BAD_REQUEST: &str = "요청 형식이 올바르지 않습니다: {\"from_ms\":정수,\"until_ms\":정수}";
const BAD_RANGE: &str = "기간은 0 <= from_ms < until_ms 이어야 합니다";
const LONG_RANGE: &str = "기간은 366일을 넘을 수 없습니다";
const BUSY: &str = "이미 사용량을 집계하고 있습니다. 잠시 뒤에 다시 시도해 주세요";

struct Limits {
    sessions: usize,
    total_bytes: u64,
    line_bytes: usize,
    keys: usize,
    seen_rows: usize,
    time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            sessions: 20_000,
            total_bytes: 8 * 1024 * 1024 * 1024,
            line_bytes: 8 * 1024 * 1024,
            keys: 20_000,
            // 16 bytes per digest plus a count: about 50 MB at the cap.
            seen_rows: 1_000_000,
            time: Duration::from_secs(20),
        }
    }
}

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Held while a report runs; a second report meanwhile is refused.
struct Running;

impl Running {
    fn enter() -> Option<Self> {
        RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            .then_some(Self)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    from_ms: i64,
    until_ms: i64,
}

#[derive(Deserialize)]
struct RawRow {
    role: Option<String>,
    timestamp: Option<i64>,
    provider: Option<String>,
    model: Option<String>,
    usage: Option<Value>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
struct RawUsage {
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    total_tokens: Option<u64>,
}

impl RawUsage {
    fn any(&self) -> bool {
        self.input.is_some()
            || self.output.is_some()
            || self.cache_read.is_some()
            || self.cache_write.is_some()
            || self.total_tokens.is_some()
    }
}

#[derive(Default)]
struct Agg {
    reported: u64,
    unreported: u64,
    missing_total: u64,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    total: u64,
}

/// `slot + value`, held at `MAX_EXACT`; true when it had to be held.
fn add(slot: &mut u64, value: u64) -> bool {
    let sum = slot.saturating_add(value);
    *slot = sum.min(MAX_EXACT);
    sum > MAX_EXACT
}

#[derive(Default)]
struct Counters {
    sessions_read: u64,
    sessions_skipped: u64,
    malformed: u64,
    no_timestamp: u64,
    bad_usage: u64,
    too_long: u64,
    unterminated: u64,
    duplicate_rows_skipped: u64,
    rows_omitted: u64,
    partial_reasons: Vec<&'static str>,
}

impl Counters {
    fn partial(&mut self, reason: &'static str) {
        if !self.partial_reasons.contains(&reason) {
            self.partial_reasons.push(reason);
        }
    }

    fn skip_row(&mut self, reason: fn(&mut Counters) -> &mut u64) {
        *reason(self) += 1;
        self.partial("rows_skipped");
    }

    fn skip_session(&mut self) {
        self.sessions_skipped += 1;
        self.partial("session_unreadable");
    }
}

fn parse(body: &[u8]) -> Result<(i64, i64), String> {
    if body.len() > MAX_BODY_BYTES {
        return Err(TOO_LARGE.into());
    }
    let request: Request = serde_json::from_slice(body).map_err(|_| BAD_REQUEST.to_owned())?;
    let (from, until) = (request.from_ms, request.until_ms);
    if from < 0 || until <= from {
        return Err(BAD_RANGE.into());
    }
    if until - from > MAX_RANGE_DAYS * DAY_MS {
        return Err(LONG_RANGE.into());
    }
    Ok((from, until))
}

/// Aggregated usage of `profile` (the raw `--profile` directory) for
/// `[from_ms, until_ms)` (UTC epoch milliseconds, at most 366 days). `body`
/// is `{"from_ms":..,"until_ms":..}`. Refused while another report runs.
pub fn report(profile: &Path, body: &[u8]) -> Result<Value, String> {
    parse(body)?;
    let Some(_running) = Running::enter() else {
        return Err(BUSY.into());
    };
    report_with(profile, body, &Limits::default())
}

fn report_with(profile: &Path, body: &[u8], limits: &Limits) -> Result<Value, String> {
    let (from, until) = parse(body)?;
    let mut state = State {
        from,
        until,
        limits,
        started: Instant::now(),
        names: HashMap::new(),
        aggs: BTreeMap::new(),
        seen: HashMap::new(),
        local: HashMap::new(),
        counters: Counters::default(),
        bytes: 0,
    };
    state.scan_root(profile);

    let mut ids: Vec<(&String, u32)> = state.names.iter().map(|(n, i)| (n, *i)).collect();
    ids.sort_by_key(|(_, id)| *id);
    let name_of = |id: u32| ids[id as usize].0.clone();
    let mut keyed: Vec<_> = state
        .aggs
        .iter()
        .map(|((day, provider, model), agg)| ((*day, name_of(*provider), name_of(*model)), agg))
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    let rows: Vec<Value> = keyed
        .into_iter()
        .map(|((day, provider, model), agg)| {
            json!({
                "day": crate::agent_rt::session::local_date(day * DAY_MS, 0),
                "provider": provider,
                "model": model,
                "reported_rows": agg.reported,
                "unreported_rows": agg.unreported,
                "missing_total_rows": agg.missing_total,
                "input": agg.input,
                "output": agg.output,
                "cache_read": agg.cache_read,
                "cache_write": agg.cache_write,
                "total_tokens": agg.total,
            })
        })
        .collect();
    let c = &state.counters;
    Ok(json!({
        "rows": rows,
        "partial": !c.partial_reasons.is_empty(),
        "partial_reasons": c.partial_reasons,
        "sessions_read": c.sessions_read,
        "sessions_skipped": c.sessions_skipped,
        "rows_skipped": {
            "malformed": c.malformed,
            "no_timestamp": c.no_timestamp,
            "bad_usage": c.bad_usage,
            "too_long": c.too_long,
        },
        "rows_unterminated": c.unterminated,
        "duplicate_rows_skipped": c.duplicate_rows_skipped,
        "rows_omitted": c.rows_omitted,
    }))
}

struct State<'a> {
    from: i64,
    until: i64,
    limits: &'a Limits,
    started: Instant,
    names: HashMap<String, u32>,
    aggs: BTreeMap<(i64, u32, u32), Agg>,
    /// Most times a row digest occurs in any one file read so far.
    seen: HashMap<u128, u32>,
    /// Occurrences of row digests in the file being read.
    local: HashMap<u128, u32>,
    counters: Counters,
    bytes: u64,
}

fn is_link(meta: &Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

fn plain_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !is_link(&m))
}

// Writers append to active transcripts while reports read the length captured at open.
#[cfg(windows)]
fn open_transcript(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = fs::OpenOptions::new()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_link(&meta) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "일반 기록 파일이 아닙니다."));
    }
    Ok(file)
}

#[cfg(not(windows))]
fn open_transcript(path: &Path) -> io::Result<fs::File> {
    crate::agent_rt::browser::open_session_file(path).map_err(io::Error::other)
}

impl State<'_> {
    fn out_of_time(&mut self) -> bool {
        if self.started.elapsed() >= self.limits.time {
            self.counters.partial("time_limit");
            true
        } else {
            false
        }
    }

    fn scan_root(&mut self, profile: &Path) {
        let root = match profile.canonicalize() {
            Ok(root) => root,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(_) => {
                self.counters.partial("root_unsafe");
                return;
            }
        };
        let account = root.join("naru").join("ai");
        let sessions = crate::agent_rt::session::sessions_root(&account);
        match fs::symlink_metadata(&sessions) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(_) => {
                self.counters.partial("root_unsafe");
                return;
            }
        }
        let held = if [root.join("naru"), account, sessions.clone()].iter().all(|p| plain_dir(p)) {
            crate::agent_rt::browser::hold_session_directories(&root, &sessions).ok()
        } else {
            None
        };
        // Kept until the listing is done: the folders cannot be swapped.
        let Some(_held) = held else {
            self.counters.partial("root_unsafe");
            return;
        };
        let Ok(entries) = fs::read_dir(&sessions) else {
            self.counters.skip_session();
            return;
        };
        let mut seen_sessions = 0usize;
        for entry in entries {
            let Ok(entry) = entry else {
                self.counters.skip_session();
                continue;
            };
            let name = entry.file_name();
            if name
                .to_str()
                .and_then(crate::agent_rt::session::id_of_folder)
                .is_none()
            {
                continue;
            }
            if seen_sessions >= self.limits.sessions {
                self.counters.partial("session_limit");
                break;
            }
            if self.out_of_time() {
                break;
            }
            seen_sessions += 1;
            if !self.scan_session(&root, &entry.path()) {
                break;
            }
        }
    }

    /// Returns false when the whole scan must stop (a cap was reached).
    fn scan_session(&mut self, root: &Path, dir: &Path) -> bool {
        // Held from the profile down to the session folder until the file has
        // been read, so no folder on the way can become a link meanwhile.
        let Ok(_held) = crate::agent_rt::browser::hold_session_directories(root, dir) else {
            self.counters.skip_session();
            return true;
        };
        if !plain_dir(dir) {
            self.counters.skip_session();
            return true;
        }
        let path = dir.join(crate::agent_rt::transcript::FILE_NAME);
        match fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return true,
            Err(_) => {
                self.counters.skip_session();
                return true;
            }
        }
        let Ok(file) = open_transcript(&path) else {
            self.counters.skip_session();
            return true;
        };
        let Ok(len) = file.metadata().map(|m| m.len()) else {
            self.counters.skip_session();
            return true;
        };
        if self.bytes.saturating_add(len) > self.limits.total_bytes {
            self.counters.partial("byte_limit");
            return false;
        }
        self.bytes += len;
        self.counters.sessions_read += 1;

        let go_on = self.read_file(BufReader::with_capacity(64 * 1024, file.take(len)));
        // The row copies of other files are measured against this file's count.
        for (digest, count) in self.local.drain() {
            let most = self.seen.entry(digest).or_insert(0);
            *most = (*most).max(count);
        }
        go_on
    }

    fn read_file<R: BufRead>(&mut self, mut reader: R) -> bool {
        let mut line = Vec::new();
        let mut lines = 0u32;
        loop {
            lines = lines.wrapping_add(1);
            if lines.is_multiple_of(1024) && self.out_of_time() {
                return false;
            }
            let (terminated, too_long) = match next_line(&mut reader, &mut line, self.limits.line_bytes) {
                Ok(Some(read)) => read,
                Ok(None) => return true,
                Err(_) => {
                    self.counters.skip_session();
                    return true;
                }
            };
            if too_long {
                self.counters.skip_row(|c| &mut c.too_long);
                continue;
            }
            if !self.row(&line, terminated) {
                return false;
            }
        }
    }

    fn row(&mut self, raw: &[u8], terminated: bool) -> bool {
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        if line.iter().all(u8::is_ascii_whitespace) {
            return true;
        }
        // Rows are written with the role first; the rows of every other role
        // are passed over without being parsed.
        if let Some(rest) = line.strip_prefix(b"{\"role\":\"") {
            if !rest.starts_with(b"assistant\"") {
                return true;
            }
        }
        let Ok(row) = serde_json::from_slice::<RawRow>(line) else {
            // A cut-off last line is a write in progress, not damage.
            if terminated {
                self.counters.skip_row(|c| &mut c.malformed);
            } else {
                self.counters.unterminated += 1;
            }
            return true;
        };
        if row.role.as_deref() != Some("assistant") {
            return true;
        }
        let Some(timestamp) = row.timestamp else {
            self.counters.skip_row(|c| &mut c.no_timestamp);
            return true;
        };
        if timestamp < self.from || timestamp >= self.until {
            return true;
        }
        let usage = match row.usage {
            None | Some(Value::Null) => None,
            Some(value) => match serde_json::from_value::<RawUsage>(value) {
                Ok(usage) if usage.any() => Some(usage),
                Ok(_) => None,
                Err(_) => {
                    self.counters.skip_row(|c| &mut c.bad_usage);
                    return true;
                }
            },
        };

        let digest = Sha256::digest(line);
        let mut head = [0u8; 16];
        head.copy_from_slice(&digest[..16]);
        let digest = u128::from_be_bytes(head);
        if !self.local.contains_key(&digest) && self.local.len() + self.seen.len() >= self.limits.seen_rows {
            self.counters.partial("row_limit");
            return false;
        }
        let times = self.local.entry(digest).or_insert(0);
        *times += 1;
        if *times <= self.seen.get(&digest).copied().unwrap_or(0) {
            self.counters.duplicate_rows_skipped += 1;
            return true;
        }

        let key = (
            timestamp.div_euclid(DAY_MS),
            self.intern(&row.provider.unwrap_or_default()),
            self.intern(&row.model.unwrap_or_default()),
        );
        if !self.aggs.contains_key(&key) && self.aggs.len() >= self.limits.keys {
            self.counters.rows_omitted += 1;
            self.counters.partial("group_limit");
            return true;
        }
        let agg = self.aggs.entry(key).or_default();
        let mut held = false;
        if usage.and_then(|u| u.total_tokens).is_none() {
            agg.missing_total += 1;
        }
        match usage {
            None => agg.unreported += 1,
            Some(u) => {
                agg.reported += 1;
                held |= add(&mut agg.input, u.input.unwrap_or(0));
                held |= add(&mut agg.output, u.output.unwrap_or(0));
                held |= add(&mut agg.cache_read, u.cache_read.unwrap_or(0));
                held |= add(&mut agg.cache_write, u.cache_write.unwrap_or(0));
                held |= add(&mut agg.total, u.total_tokens.unwrap_or(0));
            }
        }
        if held {
            self.counters.partial("token_overflow");
        }
        true
    }

    /// Ids of display names; the id is the position in the sorted-by-id list.
    fn intern(&mut self, raw: &str) -> u32 {
        let clean: String = raw
            .chars()
            .take(MAX_NAME_CHARS)
            .map(|c| if c.is_control() { '?' } else { c })
            .collect();
        let clean = if clean.trim().is_empty() { "unknown".to_owned() } else { clean };
        let next = self.names.len() as u32;
        *self.names.entry(clean).or_insert(next)
    }
}

/// Reads one line into `buf` without ever holding more than `cap` bytes.
/// Returns `None` at the end, else `(ended with a line feed, was too long)`.
fn next_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    cap: usize,
) -> io::Result<Option<(bool, bool)>> {
    buf.clear();
    let (mut any, mut too_long) = (false, false);
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(any.then_some((false, too_long)));
        }
        any = true;
        let newline = chunk.iter().position(|b| *b == b'\n');
        let part = &chunk[..newline.unwrap_or(chunk.len())];
        if !too_long {
            if buf.len() + part.len() > cap {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(part);
            }
        }
        let used = newline.map_or(chunk.len(), |p| p + 1);
        reader.consume(used);
        if newline.is_some() {
            return Ok(Some((true, too_long)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;
    use crate::agent_rt::transcript::{
        AssistantContent, AssistantRow, ContentPart, Row, StopReason, Usage, UserRow,
    };

    const T0: i64 = 1_700_000_000_000 - 1_700_000_000_000 % DAY_MS; // a UTC midnight

    fn assistant_with(ts: i64, model: &str, usage: Option<Usage>, text: &str, data: Option<Value>) -> String {
        serde_json::to_string(&Row::Assistant(AssistantRow {
            timestamp: ts,
            content: vec![AssistantContent::text(text)],
            stop_reason: StopReason::Stop,
            error_message: None,
            provider: "openai-codex".into(),
            model: model.into(),
            usage,
            provider_data: data,
        }))
        .unwrap()
    }

    fn assistant(ts: i64, model: &str, usage: Option<Usage>) -> String {
        assistant_with(ts, model, usage, "SECRET-TEXT", None)
    }

    fn usage(input: u64, output: u64, read: u64, write: u64, total: u64) -> Option<Usage> {
        Some(Usage { input: Some(input), output: Some(output), cache_read: Some(read), cache_write: Some(write), total_tokens: Some(total) })
    }

    /// `profile` is the raw profile directory; sessions live below `naru\ai`.
    fn session(profile: &Path, id: &str, lines: &[String]) {
        let dir = profile.join("naru").join("ai").join("sessions").join(format!("2026-11-20_{id}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("messages.jsonl"), lines.join("\n") + "\n").unwrap();
    }

    fn run(profile: &Path, from: i64, until: i64) -> Value {
        let body = format!("{{\"from_ms\":{from},\"until_ms\":{until}}}");
        report_with(profile, body.as_bytes(), &Limits::default()).unwrap()
    }

    fn reasons(out: &Value) -> Vec<&str> {
        out["partial_reasons"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect()
    }

    #[test]
    fn usage_report_sums_provider_counts_and_never_emits_content() {
        let dir = TestDir::new();
        let user = serde_json::to_string(&Row::User(UserRow {
            timestamp: T0 + 1,
            content: vec![ContentPart::text("SECRET-USER")],
            metadata: None,
        }))
        .unwrap();
        session(
            dir.path(),
            "a",
            &[
                user,
                assistant(T0 + 10, "m1", usage(100, 20, 50, 5, 175)),
                assistant(T0 + 20, "m1", usage(1, 2, 3, 4, 10)),
                assistant(T0 + 30, "m1", None),
                format!(r#"{{"role":"assistant","timestamp":{},"provider":"openai-codex","model":"m1","usage":{{"output":0}}}}"#, T0 + 31),
                r#"{"role":"toolResult","timestamp":5,"usage":{"input":999}}"#.into(),
                r#"{"role":"compaction","timestamp":5}"#.into(),
                "garbage".into(),
                // old row: no stopReason/provider, usage object empty
                format!(r#"{{"role":"assistant","timestamp":{},"usage":{{}}}}"#, T0 + 40),
            ],
        );
        let out = run(dir.path(), T0, T0 + DAY_MS);
        let rows = out["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        // sorted by day, provider, model: "openai-codex" before "unknown"
        let m1 = &rows[0];
        assert_eq!(m1["day"], crate::agent_rt::session::local_date(T0, 0));
        assert_eq!((m1["provider"].as_str(), m1["model"].as_str()), (Some("openai-codex"), Some("m1")));
        assert_eq!(m1["reported_rows"], 3);
        assert_eq!(m1["missing_total_rows"], 2);
        assert_eq!(m1["unreported_rows"], 1);
        assert_eq!(
            (m1["input"].as_u64(), m1["output"].as_u64(), m1["cache_read"].as_u64()),
            (Some(101), Some(22), Some(53))
        );
        assert_eq!((m1["cache_write"].as_u64(), m1["total_tokens"].as_u64()), (Some(9), Some(185)));
        // the old row: unknown provider/model, unreported
        assert_eq!(rows[1]["provider"], "unknown");
        assert_eq!(rows[1]["unreported_rows"], 1);
        assert_eq!(out["sessions_read"], 1);
        // the garbage line is damage: counted by reason, report is partial
        assert_eq!(out["rows_skipped"]["malformed"], 1);
        assert_eq!(out["partial"], true);
        assert_eq!(reasons(&out), ["rows_skipped"]);
        let text = out.to_string();
        assert!(!text.contains("SECRET") && !text.contains("2026-11-20_a") && !text.contains("messages.jsonl"));
    }

    #[test]
    fn same_millisecond_rows_with_other_content_or_response_are_not_merged() {
        let dir = TestDir::new();
        let u = usage(10, 1, 0, 0, 11);
        session(
            dir.path(),
            "a",
            &[
                assistant_with(T0 + 5, "m", u.clone(), "answer one", None),
                assistant_with(T0 + 5, "m", u.clone(), "answer two", None),
                assistant_with(T0 + 5, "m", u.clone(), "answer two", Some(json!([{"id":"resp_1"}]))),
                assistant_with(T0 + 5, "m", u.clone(), "answer two", Some(json!([{"id":"resp_2"}]))),
            ],
        );
        let out = run(dir.path(), T0, T0 + DAY_MS);
        assert_eq!(out["rows"][0]["reported_rows"], 4);
        assert_eq!(out["rows"][0]["input"], 40);
        assert_eq!(out["duplicate_rows_skipped"], 0);
        assert_eq!(out["partial"], false);
    }

    #[test]
    fn utc_day_boundaries_and_half_open_range() {
        let dir = TestDir::new();
        session(
            dir.path(),
            "a",
            &[
                assistant(T0 - 1, "m", usage(1, 0, 0, 0, 1)),
                assistant(T0, "m", usage(2, 0, 0, 0, 2)),
                assistant(T0 + DAY_MS - 1, "m", usage(4, 0, 0, 0, 4)),
                assistant(T0 + DAY_MS, "m", usage(8, 0, 0, 0, 8)),
                assistant(T0 + 2 * DAY_MS, "m", usage(16, 0, 0, 0, 16)),
            ],
        );
        let out = run(dir.path(), T0, T0 + 2 * DAY_MS);
        let rows = out["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["input"], 6);
        assert_eq!(rows[1]["input"], 8);
        assert_ne!(rows[0]["day"], rows[1]["day"]);
    }

    #[test]
    fn copied_rows_in_branches_and_forks_are_counted_once_but_repeats_in_a_session_count() {
        let dir = TestDir::new();
        let a = assistant(T0 + 5, "m", usage(10, 1, 2, 3, 16));
        let b = assistant(T0 + 6, "m", usage(20, 1, 2, 3, 26));
        session(dir.path(), "parent", &[a.clone(), b.clone()]);
        // a branch: the same bytes, then a branch row and a new answer
        session(
            dir.path(),
            "branch",
            &[a.clone(), r#"{"role":"session-branch","timestamp":9}"#.into(), assistant(T0 + 9, "m", usage(1, 1, 0, 0, 2))],
        );
        // a fork drops lifecycle rows, so offsets differ
        session(
            dir.path(),
            "fork",
            &[r#"{"role":"turn-lifecycle","timestamp":1}"#.into(), a, b],
        );
        // one session that legitimately holds the identical row twice, and a
        // fork of it that holds it three times: the most any file has counts
        let c = assistant(T0 + 7, "m", usage(100, 0, 0, 0, 100));
        session(dir.path(), "rep", &[c.clone(), c.clone()]);
        session(dir.path(), "rep-fork", &[c.clone(), c.clone(), c]);
        let out = run(dir.path(), T0, T0 + DAY_MS);
        let row = &out["rows"][0];
        assert_eq!(row["reported_rows"], 6);
        assert_eq!(row["input"], 331);
        assert_eq!(out["duplicate_rows_skipped"], 5);
        assert_eq!(out["partial"], false);
    }

    #[test]
    fn only_the_real_root_below_naru_is_read() {
        let dir = TestDir::new();
        // the layout the shell does not use: nothing is read from it
        let wrong = dir.path().join("ai").join("sessions").join("2026-11-20_x");
        fs::create_dir_all(&wrong).unwrap();
        fs::write(wrong.join("messages.jsonl"), assistant(T0 + 1, "m", usage(5, 0, 0, 0, 5)) + "\n").unwrap();
        let out = run(dir.path(), T0, T0 + DAY_MS);
        assert_eq!(out["rows"].as_array().unwrap().len(), 0);
        assert_eq!(out["sessions_read"], 0);
        assert_eq!(out["partial"], false);
        session(dir.path(), "y", &[assistant(T0 + 1, "m", usage(7, 0, 0, 0, 7))]);
        let out = run(dir.path(), T0, T0 + DAY_MS);
        assert_eq!((out["sessions_read"].as_u64(), out["rows"][0]["input"].as_u64()), (Some(1), Some(7)));
    }

    #[test]
    fn invalid_requests_are_refused_in_korean() {
        let dir = TestDir::new();
        for body in [
            r#"{"from_ms":1,"until_ms":1}"#,
            r#"{"from_ms":-1,"until_ms":5}"#,
            r#"{"from_ms":1.5,"until_ms":5}"#,
            r#"{"from_ms":1,"until_ms":5,"x":1}"#,
            r#"{"from_ms":1}"#,
            r#"{"from_ms":0,"until_ms":31622400001}"#,
            "[]",
        ] {
            let error = report(dir.path(), body.as_bytes()).unwrap_err();
            assert!(error.chars().any(|c| ('가'..='힣').contains(&c)), "{body}: {error}");
        }
        assert!(report_with(dir.path(), br#"{"from_ms":0,"until_ms":31622400000}"#, &Limits::default()).is_ok());
        // no root at all: an empty, complete report
        let missing = run(dir.path(), 0, 10);
        assert_eq!(missing["rows"].as_array().unwrap().len(), 0);
        assert_eq!(missing["sessions_read"], 0);
        assert_eq!(missing["partial"], false);
        let gone = dir.path().join("not-there");
        assert_eq!(run(&gone, 0, 10)["partial"], false);
    }

    #[test]
    fn a_second_report_is_refused_while_one_runs() {
        let dir = TestDir::new();
        let body = br#"{"from_ms":0,"until_ms":10}"#;
        // the only test that calls `report` with a valid request
        let guard = Running::enter().unwrap();
        assert_eq!(report(dir.path(), body).unwrap_err(), BUSY);
        drop(guard);
        assert!(report(dir.path(), body).is_ok());
    }

    #[test]
    fn caps_make_the_report_partial() {
        let dir = TestDir::new();
        for id in ["a", "b", "c"] {
            session(dir.path(), id, &[assistant(T0 + id.len() as i64 + id.as_bytes()[0] as i64, "m", usage(1, 1, 0, 0, 2))]);
        }
        let body = format!("{{\"from_ms\":{T0},\"until_ms\":{}}}", T0 + DAY_MS);
        let limits = |f: &dyn Fn(&mut Limits)| {
            let mut l = Limits::default();
            f(&mut l);
            report_with(dir.path(), body.as_bytes(), &l).unwrap()
        };
        let out = limits(&|l| l.sessions = 2);
        assert_eq!(out["partial"], true);
        assert_eq!(out["sessions_read"], 2);
        assert_eq!(out["partial_reasons"][0], "session_limit");
        assert_eq!(limits(&|l| l.time = Duration::ZERO)["partial_reasons"][0], "time_limit");
        assert_eq!(limits(&|l| l.total_bytes = 1)["partial_reasons"][0], "byte_limit");
        assert_eq!(limits(&|l| l.seen_rows = 1)["partial_reasons"][0], "row_limit");
        let out = limits(&|l| l.keys = 0);
        assert_eq!(out["rows_omitted"], 3);
        assert_eq!(out["partial"], true);
        // an over-long line is skipped without parsing, counted, and the rest is read
        session(
            dir.path(),
            "long",
            &["x".repeat(5000), assistant(T0 + 1, "m", usage(7, 0, 0, 0, 7))],
        );
        let out = limits(&|l| l.line_bytes = 1000);
        assert_eq!(out["rows_skipped"]["too_long"], 1);
        assert_eq!(out["partial"], true);
        assert_eq!(reasons(&out), ["rows_skipped"]);
    }

    #[test]
    fn sums_beyond_the_exact_integer_range_are_held_and_partial() {
        let dir = TestDir::new();
        session(
            dir.path(),
            "a",
            &[
                assistant(T0 + 1, "m", usage(MAX_EXACT - 1, 0, 0, 0, 1)),
                assistant(T0 + 2, "m", usage(5, 0, 0, 0, 1)),
            ],
        );
        let out = run(dir.path(), T0, T0 + DAY_MS);
        assert_eq!(out["rows"][0]["input"].as_u64(), Some(MAX_EXACT));
        assert_eq!(out["rows"][0]["total_tokens"], 2);
        assert_eq!(reasons(&out), ["token_overflow"]);
    }

    #[test]
    fn unreadable_sessions_make_the_report_partial() {
        let dir = TestDir::new();
        session(dir.path(), "good", &[assistant(T0 + 1, "m", usage(3, 0, 0, 0, 3))]);
        // a transcript that is a folder cannot be read
        let bad = dir.path().join("naru").join("ai").join("sessions").join("2026-11-20_bad");
        fs::create_dir_all(bad.join("messages.jsonl")).unwrap();
        // a session without a transcript is just empty
        fs::create_dir_all(dir.path().join("naru").join("ai").join("sessions").join("2026-11-20_empty")).unwrap();
        let out = run(dir.path(), T0, T0 + DAY_MS);
        assert_eq!(out["rows"][0]["input"], 3);
        assert_eq!(out["sessions_skipped"], 1);
        assert_eq!(reasons(&out), ["session_unreadable"]);
    }

    #[test]
    fn reading_a_report_does_not_block_a_writer_appending_to_the_transcript() {
        use std::io::Write;
        let dir = TestDir::new();
        let file = dir.path().join("messages.jsonl");
        fs::write(&file, b"first\n").unwrap();
        let reader = open_transcript(&file).unwrap();
        let initial = reader.metadata().unwrap().len();
        fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"next\n").unwrap();
        let mut snapshot = Vec::new();
        reader.take(initial).read_to_end(&mut snapshot).unwrap();
        assert_eq!(&snapshot, b"first\n");
    }

    #[test]
    fn a_row_being_written_is_tolerated_and_old_files_are_still_read() {
        let dir = TestDir::new();
        let path = dir.path().join("naru").join("ai").join("sessions").join("2026-11-20_w");
        fs::create_dir_all(&path).unwrap();
        let full = assistant(T0 + 1, "m", usage(3, 0, 0, 0, 3));
        let torn = &assistant(T0 + 2, "m", usage(9, 0, 0, 0, 9))[..40];
        fs::write(path.join("messages.jsonl"), format!("{full}\n{torn}")).unwrap();
        let out = run(dir.path(), T0, T0 + DAY_MS);
        assert_eq!(out["rows"][0]["input"], 3);
        assert_eq!(out["rows_skipped"]["malformed"], 0);
        assert_eq!(out["rows_unterminated"], 1);
        assert_eq!(out["partial"], false);
        // the file time says nothing about the rows: a range far from "now" is
        // still read through, never skipped by metadata
        let far = T0 + 400 * DAY_MS;
        assert_eq!(run(dir.path(), far, far + DAY_MS)["sessions_read"], 1);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed() {
        let dir = TestDir::new();
        let outside = TestDir::new();
        session(outside.path(), "x", &[assistant(T0 + 1, "m", usage(5, 0, 0, 0, 5))]);
        let sessions = dir.path().join("naru").join("ai").join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("naru").join("ai").join("sessions").join("2026-11-20_x"),
            sessions.join("2026-11-20_x"),
        )
        .unwrap();
        let out = run(dir.path(), T0, T0 + DAY_MS);
        assert_eq!(out["rows"].as_array().unwrap().len(), 0);
        assert_eq!(out["sessions_skipped"], 1);
        assert_eq!(out["partial"], true);
    }
}
