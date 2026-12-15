//! Interactive ConPTY terminal session manager tool (`pty_session`).
//!
//! Strictly top-level interactive `PermissionMode::Guard`-only, requiring explicit
//! per-session `SuspensionKind::ActionConfirmation` with TOCTOU re-verification,
//! reusing `run_command` binary/argument/path-jail policies, enforcing a hard cap
//! of 2 concurrent sessions, a 32 KiB output ring buffer with UTF-8 boundary repair,
//! full ANSI CSI/OSC stripping + secret scrubbing, Windows Job Object containment,
//! and deadlock-free ConPTY teardown.

use super::run_command::{
    parse_command_spec, sanitized_command_env, scrub_command_output, ParsedCommandSpec, MAX_ARGS,
    MAX_ARG_BYTES, MAX_PROGRAM_BYTES,
};
use super::{ExecutionMode, Tool, ToolContext, ToolOutput};
use crate::agent_contract::{is_id, new_id};
use crate::agent_rt::permission::PermissionRequest;
use crate::agent_rt::session::SuspensionKind;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
#[cfg(windows)]
use std::path::Path;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use std::sync::Condvar;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

pub const PTY_SESSION: &str = "pty_session";
pub const MAX_CONCURRENT_PTY_SESSIONS: usize = 2;
pub const PTY_OUTPUT_RING_BYTES: usize = 32 * 1024;
pub const MAX_PTY_INPUT_BYTES: usize = 4 * 1024;
pub const MIN_PTY_COLS: u16 = 40;
pub const MAX_PTY_COLS: u16 = 240;
pub const MIN_PTY_ROWS: u16 = 10;
pub const MAX_PTY_ROWS: u16 = 80;
pub const DEFAULT_PTY_COLS: u16 = 120;
pub const DEFAULT_PTY_ROWS: u16 = 30;
pub const MAX_PTY_WAIT_MS: u64 = 5_000;
pub const PTY_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

#[cfg(windows)]
const PTY_JOB_ACTIVE_PROCESS_LIMIT: u32 = 16;
#[cfg(windows)]
const PTY_JOB_MEMORY_LIMIT_BYTES: usize = 512 * 1024 * 1024;
#[cfg(windows)]
const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x0002_0016;

const TOOL_DESCRIPTION: &str = "Manage bounded interactive ConPTY terminal sessions inside the \
    active project directory (start, write, read, resize, close, list) with Guard-only approval, \
    binary allowlist/ban checks, Job Object limits, ANSI stripping, and secret scrubbing.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtySpawnRequest {
    pub spec: ParsedCommandSpec,
    pub cols: u16,
    pub rows: u16,
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyReadResult {
    pub output: String,
    pub truncated: bool,
    pub exited: bool,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyStatusSnapshot {
    pub exited: bool,
    pub exit_code: Option<i32>,
}

/// Abstract handle for a single live PTY session so unit tests can exercise bounds,
/// scrubbing, locking, and approval flows deterministically without spawning OS binaries.
pub trait PtyHandle: Send + Sync {
    fn write_input(&self, bytes: &[u8]) -> Result<usize, String>;
    fn read_output(&self, wait: Duration) -> Result<PtyReadResult, String>;
    fn resize(&self, cols: u16, rows: u16) -> Result<(), String>;
    fn status(&self) -> PtyStatusSnapshot;
    fn close(&self);
}

pub trait PtyBackend: Send + Sync {
    fn spawn(&self, req: &PtySpawnRequest) -> Result<Arc<dyn PtyHandle>, String>;
}

/// Fixed-capacity byte ring buffer with UTF-8 leading continuation byte repair.
#[derive(Debug)]
pub struct BoundedRingBuffer {
    cap: usize,
    bytes: VecDeque<u8>,
    truncated: bool,
}

impl BoundedRingBuffer {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            bytes: VecDeque::with_capacity(cap.min(4096)),
            truncated: false,
        }
    }

    pub fn push(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if data.len() >= self.cap {
            self.bytes.clear();
            let start = data.len() - self.cap;
            self.bytes.extend(&data[start..]);
            self.truncated = true;
            return;
        }
        let overflow = self.bytes.len().saturating_add(data.len()).saturating_sub(self.cap);
        if overflow > 0 {
            for _ in 0..overflow {
                let _ = self.bytes.pop_front();
            }
            self.truncated = true;
        }
        self.bytes.extend(data);
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Drains all buffered bytes, skipping any leading UTF-8 continuation bytes (`0x80..=0xBF`)
    /// left behind by ring-buffer eviction, and returns `(text, was_truncated)`.
    pub fn drain_utf8_clean(&mut self) -> (String, bool) {
        let truncated = self.truncated;
        self.truncated = false;
        if self.bytes.is_empty() {
            return (String::new(), truncated);
        }
        let raw: Vec<u8> = self.bytes.drain(..).collect();
        let mut start = 0usize;
        while start < raw.len() && (raw[start] & 0xC0) == 0x80 {
            start += 1;
        }
        let text = String::from_utf8_lossy(&raw[start..]).into_owned();
        (text, truncated)
    }
}

/// Strips full ANSI CSI (`ESC [ ...`), OSC (`ESC ] ... BEL/ST`), DCS/APC/PM/SOS,
/// and 2-byte ESC sequences before secret scrubbing so parameters like `[31m` never
/// corrupt output or split secret patterns.
pub fn strip_ansi_sequences(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == 0x1B {
            if i + 1 >= bytes.len() {
                i += 1;
                continue;
            }
            match bytes[i + 1] {
                // CSI: ESC [ <parameter 0x30..=0x3F>* <intermediate 0x20..=0x2F>* <final 0x40..=0x7E>
                b'[' => {
                    let mut j = i + 2;
                    while j < bytes.len() && (0x30..=0x3F).contains(&bytes[j]) {
                        j += 1;
                    }
                    while j < bytes.len() && (0x20..=0x2F).contains(&bytes[j]) {
                        j += 1;
                    }
                    if j < bytes.len() && (0x40..=0x7E).contains(&bytes[j]) {
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                // OSC: ESC ] ... (BEL 0x07 | ST ESC \)
                b']' => {
                    let mut j = i + 2;
                    while j < bytes.len() {
                        if bytes[j] == 0x07 {
                            j += 1;
                            break;
                        }
                        if bytes[j] == 0x1B && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                            j += 2;
                            break;
                        }
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                // String sequences (DCS 'P', SOS 'X', PM '^', APC '_'): terminated by ST (ESC \)
                b'P' | b'X' | b'^' | b'_' => {
                    let mut j = i + 2;
                    while j < bytes.len() {
                        if bytes[j] == 0x1B && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                            j += 2;
                            break;
                        }
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                // Charset designation sequences: ESC ( X, ESC ) X, etc.
                b'(' | b')' | b'*' | b'+' => {
                    i = (i + 3).min(bytes.len());
                    continue;
                }
                // Single-character Fe/Fp/Fs escape sequence.
                0x20..=0x7E => {
                    i += 2;
                    continue;
                }
                _ => {
                    i += 1;
                    continue;
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Strips ANSI sequences and applies `run_command::scrub_command_output`
/// (BiDi/control removal + PEM/Bearer/token/Luhn PAN redaction).
pub fn scrub_pty_output(raw: &str) -> String {
    let no_ansi = strip_ansi_sequences(raw);
    scrub_command_output(&no_ansi)
}

/// Builds the sanitized child environment for PTY sessions, forcing non-interactive
/// pagers/editors (`PAGER=cat`, `GIT_PAGER=cat`, `EDITOR=`).
pub fn pty_sanitized_env() -> Vec<(String, String)> {
    let mut env = sanitized_command_env();
    env.retain(|(k, _)| {
        !k.eq_ignore_ascii_case("PAGER")
            && !k.eq_ignore_ascii_case("GIT_PAGER")
            && !k.eq_ignore_ascii_case("EDITOR")
    });
    env.push(("PAGER".to_owned(), "cat".to_owned()));
    env.push(("GIT_PAGER".to_owned(), "cat".to_owned()));
    env.push(("EDITOR".to_owned(), String::new()));
    env
}

/// Strict Windows `CommandLineToArgvW` quoting for a single argument token.
pub fn quote_windows_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg
            .chars()
            .any(|c| c == ' ' || c == '\t' || c == '"');
    if !needs_quotes {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

pub fn build_windows_command_line(program: &str, args: &[String]) -> String {
    let mut cmdline = quote_windows_arg(program);
    for arg in args {
        cmdline.push(' ');
        cmdline.push_str(&quote_windows_arg(arg));
    }
    cmdline
}

fn validate_pty_input(input: &str) -> Result<(), String> {
    if input.len() > MAX_PTY_INPUT_BYTES {
        return Err(format!(
            "input은 최대 {MAX_PTY_INPUT_BYTES}바이트까지 허용됩니다."
        ));
    }
    for ch in input.chars() {
        if ch == '\0' {
            return Err("input에 NUL 문자는 허용되지 않습니다.".to_owned());
        }
        if matches!(ch.general_category(), GeneralCategory::Format) {
            return Err("input에 BiDi/서식 문자는 허용되지 않습니다.".to_owned());
        }
        if ch.is_control()
            && !matches!(ch, '\r' | '\n' | '\t' | '\x03' | '\x04' | '\x1b')
        {
            return Err("input에 허용되지 않는 제어 문자가 포함되어 있습니다.".to_owned());
        }
    }
    Ok(())
}

fn parse_u16_range(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    default: Option<u16>,
    min: u16,
    max: u16,
) -> Result<u16, String> {
    match obj.get(key) {
        None | Some(Value::Null) => default.ok_or_else(|| format!("{key} 정수가 필요합니다.")),
        Some(v) => {
            let Some(n) = v.as_u64() else {
                return Err(format!("{key}는 정수여야 합니다."));
            };
            let Ok(val) = u16::try_from(n) else {
                return Err(format!("{key}는 {min}~{max} 범위여야 합니다."));
            };
            if !(min..=max).contains(&val) {
                return Err(format!("{key}는 {min}~{max} 범위여야 합니다."));
            }
            Ok(val)
        }
    }
}

fn parse_session_id(obj: &serde_json::Map<String, Value>) -> Result<String, String> {
    let Some(id) = obj.get("session_id").and_then(Value::as_str) else {
        return Err("session_id(UUIDv4)가 필요합니다.".to_owned());
    };
    if !is_id(id) {
        return Err("session_id는 유효한 소문자 UUIDv4여야 합니다.".to_owned());
    }
    Ok(id.to_owned())
}

fn ensure_only_keys(
    obj: &serde_json::Map<String, Value>,
    allowed: &[&str],
) -> Result<(), String> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("이 작업에서 허용되지 않는 인수입니다: {key}"));
        }
    }
    Ok(())
}

struct PtySessionRecord {
    session_id: String,
    owner_session_id: String,
    program: String,
    working_dir: String,
    cols: Mutex<u16>,
    rows: Mutex<u16>,
    last_activity: Mutex<Instant>,
    handle: Arc<dyn PtyHandle>,
}

impl PtySessionRecord {
    fn touch(&self, now: Instant) {
        *self.last_activity.lock().unwrap_or_else(|e| e.into_inner()) = now;
    }

    fn is_idle_expired(&self, now: Instant, idle_timeout: Duration) -> bool {
        let last = *self.last_activity.lock().unwrap_or_else(|e| e.into_inner());
        now.saturating_duration_since(last) >= idle_timeout
    }
}

struct SessionTableState {
    sessions: HashMap<String, Arc<PtySessionRecord>>,
    pending_spawns: usize,
}

struct PendingSpawnGuard<'a> {
    table: &'a Mutex<SessionTableState>,
    committed: bool,
}

impl Drop for PendingSpawnGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let mut guard = self.table.lock().unwrap_or_else(|e| e.into_inner());
            guard.pending_spawns = guard.pending_spawns.saturating_sub(1);
        }
    }
}

pub struct PtySessionManager {
    backend: Arc<dyn PtyBackend>,
    idle_timeout: Duration,
    table: Mutex<SessionTableState>,
}

impl PtySessionManager {
    pub fn new(backend: Arc<dyn PtyBackend>) -> Self {
        Self::with_idle_timeout(backend, PTY_IDLE_TIMEOUT)
    }

    pub fn with_idle_timeout(backend: Arc<dyn PtyBackend>, idle_timeout: Duration) -> Self {
        Self {
            backend,
            idle_timeout,
            table: Mutex::new(SessionTableState {
                sessions: HashMap::new(),
                pending_spawns: 0,
            }),
        }
    }

    /// Reaps exited or idle-expired sessions without holding the global table mutex
    /// while invoking `handle.close()`.
    pub fn reap_expired(&self, now: Instant) {
        let snapshot: Vec<Arc<PtySessionRecord>> = {
            let guard = self.table.lock().unwrap_or_else(|e| e.into_inner());
            guard.sessions.values().cloned().collect()
        };
        let mut stale_ids = Vec::new();
        for rec in &snapshot {
            if rec.is_idle_expired(now, self.idle_timeout) {
                stale_ids.push(rec.session_id.clone());
            }
        }
        if stale_ids.is_empty() {
            return;
        }
        let removed: Vec<Arc<PtySessionRecord>> = {
            let mut guard = self.table.lock().unwrap_or_else(|e| e.into_inner());
            stale_ids
                .into_iter()
                .filter_map(|id| guard.sessions.remove(&id))
                .collect()
        };
        for rec in removed {
            rec.handle.close();
        }
    }

    fn get_owned(
        &self,
        owner_session_id: &str,
        session_id: &str,
    ) -> Result<Arc<PtySessionRecord>, String> {
        let guard = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = guard.sessions.get(session_id) else {
            return Err("지정한 PTY 세션을 찾을 수 없습니다.".to_owned());
        };
        if rec.owner_session_id != owner_session_id {
            return Err("현재 대화 세션에 속한 PTY 세션이 아닙니다.".to_owned());
        }
        Ok(Arc::clone(rec))
    }

    pub fn close_all(&self) {
        let drained: Vec<Arc<PtySessionRecord>> = {
            let mut guard = self.table.lock().unwrap_or_else(|e| e.into_inner());
            guard.sessions.drain().map(|(_, v)| v).collect()
        };
        for rec in drained {
            rec.handle.close();
        }
    }
}

impl Drop for PtySessionManager {
    fn drop(&mut self) {
        self.close_all();
    }
}

pub struct PtySessionTool {
    manager: Arc<PtySessionManager>,
}

impl Default for PtySessionTool {
    fn default() -> Self {
        Self::new()
    }
}

impl PtySessionTool {
    pub fn new() -> Self {
        Self {
            manager: Arc::new(PtySessionManager::new(Arc::new(SystemPtyBackend))),
        }
    }

    pub fn with_manager(manager: Arc<PtySessionManager>) -> Self {
        Self { manager }
    }

    pub fn manager(&self) -> &Arc<PtySessionManager> {
        &self.manager
    }
}

fn format_pty_confirmation_preview(spec: &ParsedCommandSpec, cols: u16, rows: u16) -> String {
    let args_preview = if spec.args.is_empty() {
        "(없음)".to_owned()
    } else {
        serde_json::to_string(&spec.args).unwrap_or_else(|_| "(인수 직렬화 실패)".to_owned())
    };
    format!(
        "다음 대화형 터미널(ConPTY) 세션을 시작할까요?\n- 프로그램: {}\n- 인수: {}\n- 작업 폴더: {}\n- 터미널 크기: {}x{}",
        spec.program,
        args_preview,
        spec.working_dir.display(),
        cols,
        rows
    )
}

fn build_run_command_subset(obj: &serde_json::Map<String, Value>) -> Value {
    let mut sub = serde_json::Map::new();
    for key in ["program", "args", "subdir"] {
        if let Some(v) = obj.get(key) {
            sub.insert(key.to_owned(), v.clone());
        }
    }
    Value::Object(sub)
}

impl Tool for PtySessionTool {
    fn name(&self) -> &str {
        PTY_SESSION
    }

    fn description(&self) -> &str {
        TOOL_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["start", "write", "read", "resize", "close", "list"],
                    "description": "PTY lifecycle operation to perform."
                },
                "program": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_PROGRAM_BYTES,
                    "description": "Executable name or project-relative .exe path (start only)."
                },
                "args": {
                    "type": "array",
                    "maxItems": MAX_ARGS,
                    "items": {
                        "type": "string",
                        "maxLength": MAX_ARG_BYTES
                    },
                    "description": "Tokenized argument array passed directly to the executable (start only)."
                },
                "subdir": {
                    "type": "string",
                    "maxLength": 256,
                    "description": "Optional relative subdirectory inside the active project directory (start only)."
                },
                "cols": {
                    "type": "integer",
                    "minimum": MIN_PTY_COLS,
                    "maximum": MAX_PTY_COLS,
                    "description": "Terminal width in columns (40..=240)."
                },
                "rows": {
                    "type": "integer",
                    "minimum": MIN_PTY_ROWS,
                    "maximum": MAX_PTY_ROWS,
                    "description": "Terminal height in rows (10..=80)."
                },
                "session_id": {
                    "type": "string",
                    "minLength": 36,
                    "maxLength": 36,
                    "description": "Canonical lowercase UUIDv4 PTY session identifier."
                },
                "input": {
                    "type": "string",
                    "maxLength": MAX_PTY_INPUT_BYTES,
                    "description": "UTF-8 input bytes to write to the PTY (write only; NUL rejected)."
                },
                "wait_ms": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": MAX_PTY_WAIT_MS,
                    "description": "Optional wait duration in milliseconds before reading buffered output (0..=5000)."
                }
            },
            "required": ["action"],
            "additionalProperties": false
        })
    }

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Sequential
    }

    fn title(&self, arguments: &Value) -> Option<String> {
        let action = arguments.get("action").and_then(Value::as_str)?;
        Some(match action {
            "start" => {
                let prog = arguments
                    .get("program")
                    .and_then(Value::as_str)
                    .unwrap_or("program");
                format!("PTY 세션 시작: {prog}")
            }
            "write" => "PTY 입력 전송".to_owned(),
            "read" => "PTY 출력 읽기".to_owned(),
            "resize" => "PTY 크기 조정".to_owned(),
            "close" => "PTY 세션 종료".to_owned(),
            "list" => "PTY 세션 목록 조회".to_owned(),
            _ => "PTY 세션".to_owned(),
        })
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let Some(obj) = arguments.as_object() else {
            return Err("pty_session 인수는 JSON 객체여야 합니다.".to_owned());
        };
        let Some(action) = obj.get("action").and_then(Value::as_str) else {
            return Err("action 문자열이 필요합니다.".to_owned());
        };

        let gate_permit = context.gate.permit(
            &PermissionRequest::Tool {
                name: PTY_SESSION,
                args: arguments,
            },
            context.cwd,
        );
        if let Some(denied) = gate_permit.denied {
            return Err(denied);
        }

        let now = Instant::now();
        self.manager.reap_expired(now);

        match action {
            "start" => self.exec_start(obj, arguments, context, now),
            "write" => self.exec_write(obj, context, now),
            "read" => self.exec_read(obj, context, now),
            "resize" => self.exec_resize(obj, context, now),
            "close" => self.exec_close(obj, context),
            "list" => self.exec_list(obj, context),
            _ => Err(format!("지원하지 않는 pty_session 작업입니다: {action}")),
        }
    }
}

impl PtySessionTool {
    fn exec_start(
        &self,
        obj: &serde_json::Map<String, Value>,
        raw_args: &Value,
        context: &ToolContext<'_>,
        _now: Instant,
    ) -> Result<ToolOutput, String> {
        ensure_only_keys(obj, &["action", "program", "args", "subdir", "cols", "rows"])?;
        let cols = parse_u16_range(obj, "cols", Some(DEFAULT_PTY_COLS), MIN_PTY_COLS, MAX_PTY_COLS)?;
        let rows = parse_u16_range(obj, "rows", Some(DEFAULT_PTY_ROWS), MIN_PTY_ROWS, MAX_PTY_ROWS)?;
        let cmd_args = build_run_command_subset(obj);
        let spec = parse_command_spec(&cmd_args, context.cwd)?;

        // Check permission policy deny rules first.
        let permit = context.gate.permit(
            &PermissionRequest::Tool {
                name: PTY_SESSION,
                args: raw_args,
            },
            &spec.working_dir,
        );
        if let Some(denied) = permit.denied {
            return Err(denied);
        }

        // Reserve concurrency slot BEFORE dropping the table mutex.
        let mut spawn_guard = {
            let mut guard = self.manager.table.lock().unwrap_or_else(|e| e.into_inner());
            if guard.sessions.len().saturating_add(guard.pending_spawns)
                >= MAX_CONCURRENT_PTY_SESSIONS
            {
                return Err(format!(
                    "동시 실행 가능한 PTY 세션 한도({MAX_CONCURRENT_PTY_SESSIONS}개)에 도달했습니다. 기존 세션을 종료한 뒤 다시 시도하세요."
                ));
            }
            guard.pending_spawns += 1;
            PendingSpawnGuard {
                table: &self.manager.table,
                committed: false,
            }
        };

        // Unconditional per-session user confirmation (outside the global table mutex).
        let title = format!("대화형 터미널(PTY) 시작: {}", spec.program);
        let preview = format_pty_confirmation_preview(&spec, cols, rows);
        let confirmation = context.gate.ask(
            SuspensionKind::ActionConfirmation,
            json!({
                "title": title,
                "message": preview,
            }),
        )?;

        match confirmation.get("verdict").and_then(Value::as_str) {
            Some("confirm") => {}
            Some("cancel") => {
                return Err("사용자가 PTY 세션 시작을 승인하지 않았습니다.".to_owned());
            }
            _ => {
                return Err("PTY 세션 시작 확인 응답이 올바르지 않습니다.".to_owned());
            }
        }

        // TOCTOU re-verification immediately after user confirmation.
        let reverified = parse_command_spec(&cmd_args, context.cwd)?;
        if reverified.program != spec.program
            || reverified.args != spec.args
            || reverified.working_dir != spec.working_dir
        {
            return Err(
                "승인 대기 중 명령 대상 경로가 변경되어 PTY 실행이 중단되었습니다.".to_owned(),
            );
        }

        let spawn_req = PtySpawnRequest {
            spec: reverified.clone(),
            cols,
            rows,
            env: pty_sanitized_env(),
        };
        // Re-verify AFTER user confirmation BEFORE resetting `now` for idle timeout.
        let spawn_now = Instant::now();
        // Spawn outside global map mutex.
        let handle = self.manager.backend.spawn(&spawn_req)?;
        let session_id = new_id();
        let record = Arc::new(PtySessionRecord {
            session_id: session_id.clone(),
            owner_session_id: context.session_id.to_owned(),
            program: reverified.program.clone(),
            working_dir: reverified.working_dir.display().to_string(),
            cols: Mutex::new(cols),
            rows: Mutex::new(rows),
            last_activity: Mutex::new(spawn_now),
            handle,
        });

        {
            let mut guard = self.manager.table.lock().unwrap_or_else(|e| e.into_inner());
            guard.pending_spawns = guard.pending_spawns.saturating_sub(1);
            guard.sessions.insert(session_id.clone(), record);
            spawn_guard.committed = true;
        }

        let payload = json!({
            "session_id": session_id,
            "program": reverified.program,
            "working_dir": reverified.working_dir.display().to_string(),
            "cols": cols,
            "rows": rows,
        });
        Ok(ToolOutput::text(payload.to_string()).with_details(payload))
    }

    fn exec_write(
        &self,
        obj: &serde_json::Map<String, Value>,
        context: &ToolContext<'_>,
        now: Instant,
    ) -> Result<ToolOutput, String> {
        ensure_only_keys(obj, &["action", "session_id", "input"])?;
        let session_id = parse_session_id(obj)?;
        let Some(input) = obj.get("input").and_then(Value::as_str) else {
            return Err("input 문자열이 필요합니다.".to_owned());
        };
        validate_pty_input(input)?;

        let _ = now;
        let rec = self.manager.get_owned(context.session_id, &session_id)?;
        // Global map lock is already released before blocking write.
        let written = rec.handle.write_input(input.as_bytes())?;
        rec.touch(Instant::now());
        let payload = json!({
            "session_id": session_id,
            "bytes_written": written,
        });
        Ok(ToolOutput::text(payload.to_string()).with_details(payload))
    }

    fn exec_read(
        &self,
        obj: &serde_json::Map<String, Value>,
        context: &ToolContext<'_>,
        now: Instant,
    ) -> Result<ToolOutput, String> {
        ensure_only_keys(obj, &["action", "session_id", "wait_ms"])?;
        let session_id = parse_session_id(obj)?;
        let wait_ms = match obj.get("wait_ms") {
            None | Some(Value::Null) => 0u64,
            Some(v) => {
                let Some(ms) = v.as_u64() else {
                    return Err("wait_ms는 정수여야 합니다.".to_owned());
                };
                if ms > MAX_PTY_WAIT_MS {
                    return Err(format!("wait_ms는 0~{MAX_PTY_WAIT_MS} 범위여야 합니다."));
                }
                ms
            }
        };

        let _ = now;
        let rec = self.manager.get_owned(context.session_id, &session_id)?;
        // Global map lock is already released before blocking wait/read.
        let result = rec.handle.read_output(Duration::from_millis(wait_ms))?;
        rec.touch(Instant::now());
        let scrubbed = scrub_pty_output(&result.output);
        if result.exited {
            let removed = {
                let mut guard = self.manager.table.lock().unwrap_or_else(|e| e.into_inner());
                guard.sessions.remove(&session_id)
            };
            if let Some(done) = removed {
                done.handle.close();
            }
        }
        let payload = json!({
            "session_id": session_id,
            "output": scrubbed,
            "truncated": result.truncated,
            "exited": result.exited,
            "exit_code": result.exit_code,
        });
        Ok(ToolOutput::text(payload.to_string()).with_details(payload))
    }

    fn exec_resize(
        &self,
        obj: &serde_json::Map<String, Value>,
        context: &ToolContext<'_>,
        now: Instant,
    ) -> Result<ToolOutput, String> {
        ensure_only_keys(obj, &["action", "session_id", "cols", "rows"])?;
        let session_id = parse_session_id(obj)?;
        let cols = parse_u16_range(obj, "cols", None, MIN_PTY_COLS, MAX_PTY_COLS)?;
        let rows = parse_u16_range(obj, "rows", None, MIN_PTY_ROWS, MAX_PTY_ROWS)?;

        let _ = now;
        let rec = self.manager.get_owned(context.session_id, &session_id)?;
        rec.handle.resize(cols, rows)?;
        *rec.cols.lock().unwrap_or_else(|e| e.into_inner()) = cols;
        *rec.rows.lock().unwrap_or_else(|e| e.into_inner()) = rows;
        rec.touch(Instant::now());
        let payload = json!({
            "session_id": session_id,
            "cols": cols,
            "rows": rows,
        });
        Ok(ToolOutput::text(payload.to_string()).with_details(payload))
    }

    fn exec_close(
        &self,
        obj: &serde_json::Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<ToolOutput, String> {
        ensure_only_keys(obj, &["action", "session_id"])?;
        let session_id = parse_session_id(obj)?;
        let removed = {
            let mut guard = self.manager.table.lock().unwrap_or_else(|e| e.into_inner());
            match guard.sessions.get(&session_id) {
                Some(rec) if rec.owner_session_id == context.session_id => {
                    guard.sessions.remove(&session_id)
                }
                Some(_) => {
                    return Err("현재 대화 세션에 속한 PTY 세션이 아닙니다.".to_owned());
                }
                None => {
                    return Err("지정한 PTY 세션을 찾을 수 없습니다.".to_owned());
                }
            }
        };
        // Global map lock is released BEFORE blocking close/teardown.
        if let Some(rec) = removed {
            rec.handle.close();
        }
        let payload = json!({
            "session_id": session_id,
            "closed": true,
        });
        Ok(ToolOutput::text(payload.to_string()).with_details(payload))
    }

    fn exec_list(
        &self,
        obj: &serde_json::Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<ToolOutput, String> {
        ensure_only_keys(obj, &["action"])?;
        let records: Vec<Arc<PtySessionRecord>> = {
            let guard = self.manager.table.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .sessions
                .values()
                .filter(|rec| rec.owner_session_id == context.session_id)
                .cloned()
                .collect()
        };
        let mut items = Vec::with_capacity(records.len());
        for rec in records {
            let status = rec.handle.status();
            let cols = *rec.cols.lock().unwrap_or_else(|e| e.into_inner());
            let rows = *rec.rows.lock().unwrap_or_else(|e| e.into_inner());
            items.push(json!({
                "session_id": rec.session_id,
                "program": rec.program,
                "working_dir": rec.working_dir,
                "cols": cols,
                "rows": rows,
                "exited": status.exited,
                "exit_code": status.exit_code,
            }));
        }
        let payload = json!({
            "count": items.len(),
            "max_sessions": MAX_CONCURRENT_PTY_SESSIONS,
            "sessions": items,
        });
        Ok(ToolOutput::text(payload.to_string()).with_details(payload))
    }
}

/// Real Windows ConPTY backend (`#[cfg(windows)]`) or unsupported stub on non-Windows.
pub struct SystemPtyBackend;

#[cfg(not(windows))]
impl PtyBackend for SystemPtyBackend {
    fn spawn(&self, _req: &PtySpawnRequest) -> Result<Arc<dyn PtyHandle>, String> {
        Err("pty_session 도구는 Windows ConPTY 환경에서만 지원됩니다.".to_owned())
    }
}

#[cfg(windows)]
mod win_conpty {
    use super::*;
    use std::ffi::OsStr;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::thread::{self, JoinHandle};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
    use windows::Win32::System::Console::{
        ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
    };
    use windows::Win32::System::IO::CancelIoEx;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_JOB_MEMORY,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows::Win32::System::Pipes::CreatePipe;
    use windows::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
        InitializeProcThreadAttributeList, TerminateProcess, UpdateProcThreadAttribute,
        WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
        EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
        STARTUPINFOEXW, STARTUPINFOW_FLAGS,
    };

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtResumeProcess(process: *mut core::ffi::c_void) -> i32;
    }

    struct OwnedWinHandle(HANDLE);

    unsafe impl Send for OwnedWinHandle {}
    unsafe impl Sync for OwnedWinHandle {}

    impl OwnedWinHandle {
        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedWinHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() && !self.0 .0.is_null() {
                let _ = unsafe { CloseHandle(self.0) };
            }
        }
    }

    struct OwnedHpcon(Option<HPCON>);

    unsafe impl Send for OwnedHpcon {}
    unsafe impl Sync for OwnedHpcon {}

    impl OwnedHpcon {
        fn new(handle: HPCON) -> Self {
            Self(Some(handle))
        }

        fn raw(&self) -> Option<HPCON> {
            self.0
        }

        fn close_now(&mut self) {
            if let Some(pc) = self.0.take() {
                if !pc.is_invalid() && pc.0 != 0 {
                    unsafe { ClosePseudoConsole(pc) };
                }
            }
        }
    }

    impl Drop for OwnedHpcon {
        fn drop(&mut self) {
            self.close_now();
        }
    }

    struct ProcThreadAttrList {
        _backing: Vec<usize>,
        list: LPPROC_THREAD_ATTRIBUTE_LIST,
        initialized: bool,
    }

    impl ProcThreadAttrList {
        fn new(count: u32) -> Result<Self, String> {
            let mut needed: usize = 0;
            let _ = unsafe { InitializeProcThreadAttributeList(None, count, Some(0), &mut needed) };
            if needed == 0 || needed > 64 * 1024 {
                return Err("프로세스 속성 목록 크기를 계산하지 못했습니다.".to_owned());
            }
            let words = needed.div_ceil(size_of::<usize>());
            let mut backing = vec![0usize; words];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(backing.as_mut_ptr().cast());
            unsafe { InitializeProcThreadAttributeList(Some(list), count, Some(0), &mut needed) }
                .map_err(|_| "프로세스 속성 목록을 초기화하지 못했습니다.".to_owned())?;
            Ok(Self {
                _backing: backing,
                list,
                initialized: true,
            })
        }

        fn as_raw(&self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
            self.list
        }
    }

    impl Drop for ProcThreadAttrList {
        fn drop(&mut self) {
            if self.initialized {
                unsafe { DeleteProcThreadAttributeList(self.list) };
            }
        }
    }

    fn to_wide_nul(text: &OsStr) -> Result<Vec<u16>, String> {
        let mut wide: Vec<u16> = text.encode_wide().collect();
        if wide.contains(&0) {
            return Err("문자열에 NUL 문자가 포함되어 있습니다.".to_owned());
        }
        wide.push(0);
        Ok(wide)
    }

    fn build_unicode_env_block(env: &[(String, String)]) -> Result<Vec<u16>, String> {
        let mut sorted: Vec<(&str, &str)> = env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        sorted.sort_by_key(|(k, _)| k.to_ascii_uppercase());
        let mut block = Vec::new();
        for (k, v) in sorted {
            if k.is_empty() || k.contains('=') || k.contains('\0') || v.contains('\0') {
                continue;
            }
            let entry = format!("{k}={v}");
            block.extend(OsStr::new(&entry).encode_wide());
            block.push(0);
        }
        block.push(0);
        if block.len() == 1 {
            block.push(0);
        }
        Ok(block)
    }

    fn create_pty_job() -> Result<OwnedWinHandle, String> {
        let raw = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|_| "PTY 작업 객체를 생성하지 못했습니다.".to_owned())?;
        let job = OwnedWinHandle(raw);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_JOB_MEMORY;
        info.BasicLimitInformation.ActiveProcessLimit = PTY_JOB_ACTIVE_PROCESS_LIMIT;
        info.JobMemoryLimit = PTY_JOB_MEMORY_LIMIT_BYTES;
        unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(|_| "PTY 작업 객체 제한을 설정하지 못했습니다.".to_owned())?;
        Ok(job)
    }

    struct OutputState {
        ring: BoundedRingBuffer,
        eof: bool,
    }

    struct OutputChannel {
        state: Mutex<OutputState>,
        ready: Condvar,
    }

    struct ConPtySession {
        closed: AtomicBool,
        output: Arc<OutputChannel>,
        // Separate mutexes prevent blocking read/write/close contention.
        writer: Mutex<Option<OwnedWinHandle>>,
        hpcon: Mutex<Option<OwnedHpcon>>,
        out_read: Arc<OwnedWinHandle>,
        reader_thread: Mutex<Option<JoinHandle<()>>>,
        process: OwnedWinHandle,
        _thread: OwnedWinHandle,
        job: OwnedWinHandle,
    }

    unsafe impl Send for ConPtySession {}
    unsafe impl Sync for ConPtySession {}

    impl ConPtySession {
        fn query_exit(&self) -> PtyStatusSnapshot {
            let wait = unsafe { WaitForSingleObject(self.process.raw(), 0) };
            if wait == WAIT_OBJECT_0 {
                let mut code: u32 = 0;
                let exit_code = if unsafe { GetExitCodeProcess(self.process.raw(), &mut code) }.is_ok() {
                    Some(code as i32)
                } else {
                    None
                };
                PtyStatusSnapshot {
                    exited: true,
                    exit_code,
                }
            } else {
                PtyStatusSnapshot {
                    exited: false,
                    exit_code: None,
                }
            }
        }

        fn teardown(&self) {
            if self.closed.swap(true, Ordering::AcqRel) {
                return;
            }
            // Amendment #2 teardown order:
            // 1) TerminateJobObject -> kills child & all descendants
            let _ = unsafe { TerminateJobObject(self.job.raw(), 1) };
            // 2) Close h_in_write so child/conhost sees stdin EOF
            drop(self.writer.lock().unwrap_or_else(|e| e.into_inner()).take());
            // 3) ClosePseudoConsole WHILE reader thread is STILL draining h_out_read!
            if let Some(mut pc) = self.hpcon.lock().unwrap_or_else(|e| e.into_inner()).take() {
                pc.close_now();
            }
            // 4) Wait briefly for reader thread to observe EOF naturally, with CancelIoEx fallback.
            let deadline = Instant::now() + Duration::from_millis(500);
            {
                let mut state = self.output.state.lock().unwrap_or_else(|e| e.into_inner());
                while !state.eof {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    let (next, wait_res) = self
                        .output
                        .ready
                        .wait_timeout(state, rem)
                        .unwrap_or_else(|e| e.into_inner());
                    state = next;
                    if wait_res.timed_out() {
                        break;
                    }
                }
                if !state.eof && !self.out_read.raw().is_invalid() {
                    let _ = unsafe { CancelIoEx(self.out_read.raw(), None) };
                }
            }
            // 5) Wait a short bounded window after CancelIoEx, then join reader if finished.
            let cancel_deadline = Instant::now() + Duration::from_millis(500);
            let eof_reached = {
                let mut state = self.output.state.lock().unwrap_or_else(|e| e.into_inner());
                while !state.eof {
                    let Some(rem) = cancel_deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    let (next, wait_res) = self
                        .output
                        .ready
                        .wait_timeout(state, rem)
                        .unwrap_or_else(|e| e.into_inner());
                    state = next;
                    if wait_res.timed_out() {
                        break;
                    }
                }
                state.eof
            };
            if eof_reached {
                if let Some(handle) = self
                    .reader_thread
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                {
                    let _ = handle.join();
                }
            }
            // Note: `self.out_read` is shared via `Arc<OwnedWinHandle>` with `naru-conpty-reader`,
            // so `CloseHandle` only executes once BOTH the session and reader thread exit.
        }
    }

    impl Drop for ConPtySession {
        fn drop(&mut self) {
            self.teardown();
        }
    }

    impl PtyHandle for ConPtySession {
        fn write_input(&self, bytes: &[u8]) -> Result<usize, String> {
            if self.closed.load(Ordering::Acquire) {
                return Err("이미 종료된 PTY 세션입니다.".to_owned());
            }
            let guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            let Some(handle) = guard.as_ref() else {
                return Err("PTY 입력 파이프가 닫혀 있습니다.".to_owned());
            };
            let mut total = 0usize;
            while total < bytes.len() {
                let mut written: u32 = 0;
                unsafe { WriteFile(handle.raw(), Some(&bytes[total..]), Some(&mut written), None) }
                    .map_err(|_| "PTY 입력 전송에 실패했습니다.".to_owned())?;
                if written == 0 {
                    break;
                }
                total += written as usize;
            }
            Ok(total)
        }

        fn read_output(&self, wait: Duration) -> Result<PtyReadResult, String> {
            let deadline = Instant::now() + wait;
            let mut state = self.output.state.lock().unwrap_or_else(|e| e.into_inner());
            while state.ring.is_empty() && !state.eof && !self.closed.load(Ordering::Acquire) {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                if rem.is_zero() {
                    break;
                }
                let (next, wait_res) = self
                    .output
                    .ready
                    .wait_timeout(state, rem)
                    .unwrap_or_else(|e| e.into_inner());
                state = next;
                if wait_res.timed_out() {
                    break;
                }
            }
            let status = self.query_exit();
            let (output, truncated, eof) = {
                let (mut first_out, mut first_trunc) = state.ring.drain_utf8_clean();
                let mut cur_eof = state.eof;
                if status.exited && !cur_eof && !self.closed.load(Ordering::Acquire) {
                    // Wait briefly for conhost.exe / reader thread to flush trailing output before EOF.
                    let flush_deadline = Instant::now() + Duration::from_millis(50);
                    while !cur_eof {
                        let Some(rem) = flush_deadline.checked_duration_since(Instant::now()) else {
                            break;
                        };
                        let (next, wait_res) = self
                            .output
                            .ready
                            .wait_timeout(state, rem)
                            .unwrap_or_else(|e| e.into_inner());
                        state = next;
                        cur_eof = state.eof;
                        if wait_res.timed_out() {
                            break;
                        }
                    }
                    let (more_out, more_trunc) = state.ring.drain_utf8_clean();
                    if !more_out.is_empty() {
                        first_out.push_str(&more_out);
                    }
                    first_trunc |= more_trunc;
                }
                drop(state);
                (first_out, first_trunc, cur_eof)
            };

            Ok(PtyReadResult {
                output,
                truncated,
                exited: self.closed.load(Ordering::Acquire) || status.exited || eof,
                exit_code: status.exit_code,
            })
        }

        fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
            if self.closed.load(Ordering::Acquire) {
                return Err("이미 종료된 PTY 세션입니다.".to_owned());
            }
            let guard = self.hpcon.lock().unwrap_or_else(|e| e.into_inner());
            let Some(pc) = guard.as_ref().and_then(OwnedHpcon::raw) else {
                return Err("PTY 콘솔이 이미 닫혀 있습니다.".to_owned());
            };
            let size = COORD {
                X: cols as i16,
                Y: rows as i16,
            };
            unsafe { ResizePseudoConsole(pc, size) }
                .map_err(|_| "PTY 크기 조정에 실패했습니다.".to_owned())
        }

        fn status(&self) -> PtyStatusSnapshot {
            self.query_exit()
        }

        fn close(&self) {
            self.teardown();
        }
    }

    impl PtyBackend for SystemPtyBackend {
        fn spawn(&self, req: &PtySpawnRequest) -> Result<Arc<dyn PtyHandle>, String> {
            // Re-verify canonical executable path right before Win32 spawn.
            let prog_path = Path::new(&req.spec.program);
            if !prog_path.is_absolute() || !prog_path.is_file() {
                return Err("실행 파일 경로가 올바르지 않습니다.".to_owned());
            }

            let mut in_read = HANDLE::default();
            let mut in_write = HANDLE::default();
            unsafe { CreatePipe(&mut in_read, &mut in_write, None, 0) }
                .map_err(|_| "PTY 입력 파이프를 생성하지 못했습니다.".to_owned())?;
            let in_read = OwnedWinHandle(in_read);
            let in_write = OwnedWinHandle(in_write);

            let mut out_read = HANDLE::default();
            let mut out_write = HANDLE::default();
            unsafe { CreatePipe(&mut out_read, &mut out_write, None, 0) }
                .map_err(|_| "PTY 출력 파이프를 생성하지 못했습니다.".to_owned())?;
            let out_read = OwnedWinHandle(out_read);
            let out_write = OwnedWinHandle(out_write);

            let size = COORD {
                X: req.cols as i16,
                Y: req.rows as i16,
            };
            let hpcon = unsafe { CreatePseudoConsole(size, in_read.raw(), out_write.raw(), 0) }
                .map_err(|_| "Windows ConPTY 생성에 실패했습니다.".to_owned())?;

            // CRITICAL (Amendment #2): Immediately close parent's copies of h_in_read and
            // h_out_write right after CreatePseudoConsole succeeds (ConPTY duplicated them).
            drop(in_read);
            drop(out_write);

            let mut hpcon_guard = OwnedHpcon::new(hpcon);
            // Re-bind `out_read` AFTER `hpcon_guard` so reverse drop order on any early `?`
            // closes `out_read` BEFORE `hpcon_guard` invokes `ClosePseudoConsole` (avoiding flush deadlock).
            let out_read = Arc::new(out_read);

            let attr_list = ProcThreadAttrList::new(1)?;

            // CRITICAL (Amendment #2): Pass `hpcon.0` BY VALUE (NOT `&hpcon`!) with size_of::<HPCON>().
            if unsafe {
                UpdateProcThreadAttribute(
                    attr_list.as_raw(),
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                    Some(hpcon.0 as *const core::ffi::c_void),
                    size_of::<HPCON>(),
                    None,
                    None,
                )
            }
            .is_err()
            {
                drop(out_read);
                hpcon_guard.close_now();
                return Err("ConPTY 프로세스 속성 설정에 실패했습니다.".to_owned());
            }

            let job = match create_pty_job() {
                Ok(j) => j,
                Err(err) => {
                    drop(out_read);
                    hpcon_guard.close_now();
                    return Err(err);
                }
            };

            let app_wide = to_wide_nul(OsStr::new(&req.spec.program))?;
            let cmdline_str = build_windows_command_line(&req.spec.program, &req.spec.args);
            let mut cmdline_wide = to_wide_nul(OsStr::new(&cmdline_str))?;
            let cwd_wide = to_wide_nul(req.spec.working_dir.as_os_str())?;
            let env_block = build_unicode_env_block(&req.env)?;

            let mut startup = STARTUPINFOEXW::default();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            // CRITICAL (Amendment #2): NO STARTF_USESTDHANDLES.
            startup.StartupInfo.dwFlags = STARTUPINFOW_FLAGS(0);
            startup.lpAttributeList = attr_list.as_raw();

            let mut pi = PROCESS_INFORMATION::default();
            let flags = CREATE_SUSPENDED
                | EXTENDED_STARTUPINFO_PRESENT
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT;

            let created = unsafe {
                CreateProcessW(
                    PCWSTR(app_wide.as_ptr()),
                    Some(PWSTR(cmdline_wide.as_mut_ptr())),
                    None,
                    None,
                    false, // bInheritHandles = FALSE
                    flags,
                    Some(env_block.as_ptr().cast()),
                    PCWSTR(cwd_wide.as_ptr()),
                    &startup.StartupInfo,
                    &mut pi,
                )
            };

            if created.is_err() {
                drop(out_read);
                hpcon_guard.close_now();
                return Err("ConPTY 자식 프로세스 생성에 실패했습니다.".to_owned());
            }

            let proc_handle = OwnedWinHandle(pi.hProcess);
            let thread_handle = OwnedWinHandle(pi.hThread);

            if unsafe { AssignProcessToJobObject(job.raw(), proc_handle.raw()) }.is_err() {
                let _ = unsafe { TerminateProcess(proc_handle.raw(), 1) };
                let _ = unsafe { TerminateJobObject(job.raw(), 1) };
                drop(out_read);
                hpcon_guard.close_now();
                return Err("ConPTY 자식 프로세스를 작업 객체에 연결하지 못했습니다.".to_owned());
            }

            let resume_status = unsafe { NtResumeProcess(proc_handle.raw().0) };
            if resume_status < 0 {
                let _ = unsafe { TerminateProcess(proc_handle.raw(), 1) };
                let _ = unsafe { TerminateJobObject(job.raw(), 1) };
                drop(out_read);
                hpcon_guard.close_now();
                return Err("ConPTY 자식 프로세스 실행을 재개하지 못했습니다.".to_owned());
            }

            let output = Arc::new(OutputChannel {
                state: Mutex::new(OutputState {
                    ring: BoundedRingBuffer::new(PTY_OUTPUT_RING_BYTES),
                    eof: false,
                }),
                ready: Condvar::new(),
            });
            let reader_output = Arc::clone(&output);
            let reader_out_read = Arc::clone(&out_read);

            let reader_thread = match thread::Builder::new()
                .name("naru-conpty-reader".to_owned())
                .spawn(move || {
                    let handle = reader_out_read.raw();
                    let mut buf = [0u8; 4096];
                    loop {
                        let mut read_bytes: u32 = 0;
                        let ok = unsafe {
                            ReadFile(handle, Some(&mut buf), Some(&mut read_bytes), None)
                        };
                        match ok {
                            Ok(()) if read_bytes > 0 => {
                                let mut state = reader_output
                                    .state
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                state.ring.push(&buf[..(read_bytes as usize)]);
                                reader_output.ready.notify_all();
                            }
                            _ => break,
                        }
                    }
                    let mut state = reader_output
                        .state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    state.eof = true;
                    reader_output.ready.notify_all();
                })
            {
                Ok(handle) => handle,
                Err(_) => {
                    let _ = unsafe { TerminateProcess(proc_handle.raw(), 1) };
                    let _ = unsafe { TerminateJobObject(job.raw(), 1) };
                    drop(out_read);
                    hpcon_guard.close_now();
                    return Err("ConPTY 출력 리더 스레드를 시작하지 못했습니다.".to_owned());
                }
            };

            Ok(Arc::new(ConPtySession {
                closed: AtomicBool::new(false),
                output,
                writer: Mutex::new(Some(in_write)),
                hpcon: Mutex::new(Some(hpcon_guard)),
                out_read,
                reader_thread: Mutex::new(Some(reader_thread)),
                process: proc_handle,
                _thread: thread_handle,
                job,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::gate::{Permit, UserGate, NOBODY_TO_ASK};
    use crate::agent_rt::permission::{PermissionEvaluator, PermissionRules, Verdict};
    use crate::agent_rt::session::PermissionMode;
    use crate::agent_rt::tools::testing::Bench;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct FakePtyHandle {
        ring: Mutex<BoundedRingBuffer>,
        written: Mutex<Vec<u8>>,
        size: Mutex<(u16, u16)>,
        closed: AtomicBool,
        exited: AtomicBool,
        exit_code: Mutex<Option<i32>>,
    }

    impl FakePtyHandle {
        fn new(initial_output: &[u8], cols: u16, rows: u16) -> Self {
            let mut ring = BoundedRingBuffer::new(PTY_OUTPUT_RING_BYTES);
            ring.push(initial_output);
            Self {
                ring: Mutex::new(ring),
                written: Mutex::new(Vec::new()),
                size: Mutex::new((cols, rows)),
                closed: AtomicBool::new(false),
                exited: AtomicBool::new(false),
                exit_code: Mutex::new(None),
            }
        }
    }

    impl PtyHandle for FakePtyHandle {
        fn write_input(&self, bytes: &[u8]) -> Result<usize, String> {
            if self.closed.load(Ordering::Acquire) {
                return Err("closed".to_owned());
            }
            self.written.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn read_output(&self, _wait: Duration) -> Result<PtyReadResult, String> {
            let (output, truncated) = self.ring.lock().unwrap().drain_utf8_clean();
            Ok(PtyReadResult {
                output,
                truncated,
                exited: self.exited.load(Ordering::Acquire),
                exit_code: *self.exit_code.lock().unwrap(),
            })
        }

        fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
            *self.size.lock().unwrap() = (cols, rows);
            Ok(())
        }

        fn status(&self) -> PtyStatusSnapshot {
            PtyStatusSnapshot {
                exited: self.exited.load(Ordering::Acquire),
                exit_code: *self.exit_code.lock().unwrap(),
            }
        }

        fn close(&self) {
            self.closed.store(true, Ordering::Release);
            self.exited.store(true, Ordering::Release);
        }
    }

    struct FakePtyBackend {
        initial: Mutex<Vec<u8>>,
        spawn_count: AtomicUsize,
        last_env: Mutex<Vec<(String, String)>>,
    }

    impl FakePtyBackend {
        fn new(initial: &[u8]) -> Self {
            Self {
                initial: Mutex::new(initial.to_vec()),
                spawn_count: AtomicUsize::new(0),
                last_env: Mutex::new(Vec::new()),
            }
        }
    }

    impl PtyBackend for FakePtyBackend {
        fn spawn(&self, req: &PtySpawnRequest) -> Result<Arc<dyn PtyHandle>, String> {
            self.spawn_count.fetch_add(1, Ordering::SeqCst);
            *self.last_env.lock().unwrap() = req.env.clone();
            let initial = self.initial.lock().unwrap().clone();
            Ok(Arc::new(FakePtyHandle::new(&initial, req.cols, req.rows)))
        }
    }

    struct ScriptedGate {
        evaluator: Arc<PermissionEvaluator>,
        response: Result<Value, String>,
        ask_calls: AtomicUsize,
    }

    impl ScriptedGate {
        fn confirm(evaluator: PermissionEvaluator) -> Self {
            Self {
                evaluator: Arc::new(evaluator),
                response: Ok(json!({"verdict": "confirm"})),
                ask_calls: AtomicUsize::new(0),
            }
        }

        fn cancel(evaluator: PermissionEvaluator) -> Self {
            Self {
                evaluator: Arc::new(evaluator),
                response: Ok(json!({"verdict": "cancel"})),
                ask_calls: AtomicUsize::new(0),
            }
        }
    }

    impl UserGate for ScriptedGate {
        fn evaluator(&self) -> Arc<PermissionEvaluator> {
            Arc::clone(&self.evaluator)
        }

        fn permit(&self, request: &PermissionRequest<'_>, shown: &Path) -> Permit {
            match self.evaluator.evaluate(request) {
                Verdict::Deny { source } => Permit::denied(
                    crate::agent_rt::permission::denial_message(request, shown, source),
                ),
                _ => Permit::allowed(),
            }
        }

        fn ask(&self, kind: SuspensionKind, _request: Value) -> Result<Value, String> {
            assert_eq!(kind, SuspensionKind::ActionConfirmation);
            self.ask_calls.fetch_add(1, Ordering::SeqCst);
            self.response.clone()
        }
    }

    #[test]
    fn pty_session_enforces_guard_only_max2_ring32k_scrubbing_and_binary_policy() {
        // 1. ANSI CSI/OSC stripping + secret scrubbing + UTF-8 ring eviction.
        let mut ring = BoundedRingBuffer::new(PTY_OUTPUT_RING_BYTES);
        // Push multi-byte Korean text that wraps the 32 KiB boundary mid-character.
        let chunk = "가".repeat(12_000); // 36,000 bytes > 32,768 bytes
        ring.push(chunk.as_bytes());
        let (drained, truncated) = ring.drain_utf8_clean();
        assert!(truncated);
        assert!(drained.len() <= PTY_OUTPUT_RING_BYTES);
        assert!(!drained.starts_with('\u{FFFD}'));

        let dirty = "\x1b[31mERROR\x1b[0m \x1b]0;Window Title\x07\x1b]8;;https://ex\x1b\\link\x1b]8;;\x1b\\\n\
            Bearer secret.jwt.token\n-----BEGIN PRIVATE KEY-----\nMIIE...\n-----END PRIVATE KEY-----\n";
        let clean = scrub_pty_output(dirty);
        assert!(!clean.contains("[31m"));
        assert!(!clean.contains("Window Title"));
        assert!(!clean.contains("secret.jwt.token"));
        assert!(!clean.contains("MIIE..."));
        assert!(clean.contains("ERROR"));
        assert!(clean.contains("Bearer [REDACTED]"));

        // 2. Forced PAGER/GIT_PAGER/EDITOR in sanitized env.
        let env = pty_sanitized_env();
        assert!(env.iter().any(|(k, v)| k == "PAGER" && v == "cat"));
        assert!(env.iter().any(|(k, v)| k == "GIT_PAGER" && v == "cat"));
        assert!(env.iter().any(|(k, v)| k == "EDITOR" && v.is_empty()));

        // 3. Windows argv quoting edge cases.
        assert_eq!(quote_windows_arg("simple"), "simple");
        assert_eq!(quote_windows_arg("hello world"), "\"hello world\"");
        assert_eq!(quote_windows_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_windows_arg(r"C:\dir with space\"), r#""C:\dir with space\\""#);

        // 4. Write input validation: allow terminal controls, reject NUL and >4 KiB.
        assert!(validate_pty_input("ls -la\r\n\t\x03\x04\x1b[A").is_ok());
        assert!(validate_pty_input("bad\0nul").is_err());
        assert!(validate_pty_input(&"a".repeat(MAX_PTY_INPUT_BYTES + 1)).is_err());

        // 5. Binary ban, traversal rejection, ActionConfirmation denial, and MAX_CONCURRENT=2 cap.
        let mut bench = Bench::new();
        let backend = Arc::new(FakePtyBackend::new(
            b"\x1b[32mhello\x1b[0m Bearer my_secret_tok\n",
        ));
        let manager = Arc::new(PtySessionManager::new(backend.clone()));
        let tool = PtySessionTool::with_manager(manager);
        assert_eq!(tool.execution_mode(), ExecutionMode::Sequential);
        assert!(tool.description().len() > 40 && tool.description().is_ascii());

        // Banned shells / traversal rejected before confirmation.
        for bad_prog in ["cmd", "powershell.exe", "pwsh", "bash", "../evil.exe"] {
            assert!(
                bench
                    .run(&tool, json!({"action": "start", "program": bad_prog}))
                    .is_err(),
                "expected rejection for {bad_prog}"
            );
        }
        assert!(bench
            .run(
                &tool,
                json!({"action": "start", "program": "where", "subdir": "../outside"})
            )
            .is_err());

        // ClosedGate rejects start.
        assert_eq!(
            bench
                .run(&tool, json!({"action": "start", "program": "where"}))
                .unwrap_err(),
            NOBODY_TO_ASK
        );

        // User cancel denies start.
        bench.gate = Arc::new(ScriptedGate::cancel(
            bench.evaluator(PermissionMode::Guard, PermissionRules::default()),
        ));
        assert!(bench
            .run(&tool, json!({"action": "start", "program": "where"}))
            .is_err());
        assert_eq!(backend.spawn_count.load(Ordering::SeqCst), 0);

        // Confirmed starts: 2 succeed, 3rd hits cap.
        bench.gate = Arc::new(ScriptedGate::confirm(
            bench.evaluator(PermissionMode::Guard, PermissionRules::default()),
        ));
        let s1 = bench
            .run(&tool, json!({"action": "start", "program": "where"}))
            .unwrap();
        let id1 = s1.details["session_id"].as_str().unwrap().to_owned();
        let s2 = bench
            .run(&tool, json!({"action": "start", "program": "where"}))
            .unwrap();
        let id2 = s2.details["session_id"].as_str().unwrap().to_owned();
        assert!(bench
            .run(&tool, json!({"action": "start", "program": "where"}))
            .is_err());

        // Write, read (scrubbed), resize, list, close.
        bench
            .run(
                &tool,
                json!({"action": "write", "session_id": id1, "input": "echo hi\r\n\x03"}),
            )
            .unwrap();
        let read = bench
            .run(&tool, json!({"action": "read", "session_id": id1}))
            .unwrap();
        let out_str = read.details["output"].as_str().unwrap();
        assert!(out_str.contains("hello"));
        assert!(!out_str.contains("my_secret_tok"));
        assert!(!out_str.contains("[32m"));

        bench
            .run(
                &tool,
                json!({"action": "resize", "session_id": id1, "cols": 100, "rows": 40}),
            )
            .unwrap();
        let listed = bench.run(&tool, json!({"action": "list"})).unwrap();
        assert_eq!(listed.details["count"], 2);

        bench
            .run(&tool, json!({"action": "close", "session_id": id1}))
            .unwrap();
        bench
            .run(&tool, json!({"action": "close", "session_id": id2}))
            .unwrap();
        let listed_after = bench.run(&tool, json!({"action": "list"})).unwrap();
        assert_eq!(listed_after.details["count"], 0);

        // M-7: explicit deny rule blocks non-start actions (list/read/write/resize/close).
        let deny_rules = PermissionRules {
            deny: vec![crate::agent_rt::permission::Rule::tool(PTY_SESSION)],
            ..PermissionRules::default()
        };
        bench.gate = Arc::new(ScriptedGate::confirm(
            bench.evaluator(PermissionMode::Guard, deny_rules),
        ));
        for action in [
            json!({"action": "list"}),
            json!({"action": "read", "session_id": id1}),
            json!({"action": "write", "session_id": id1, "input": "x"}),
            json!({"action": "resize", "session_id": id1, "cols": 80, "rows": 24}),
            json!({"action": "close", "session_id": id1}),
        ] {
            assert!(
                bench.run(&tool, action).is_err(),
                "expected deny rule to block non-start action"
            );
        }

        // Fast-exiting command preserves buffered output on read instead of being reaped early.
        let fast_backend = Arc::new(FakePtyBackend::new(b"fast-command-output\n"));
        let fast_manager = Arc::new(PtySessionManager::new(fast_backend));
        let fast_tool = PtySessionTool::with_manager(fast_manager.clone());
        let mut fast_bench = Bench::new();
        fast_bench.gate = Arc::new(ScriptedGate::confirm(
            fast_bench.evaluator(PermissionMode::Guard, PermissionRules::default()),
        ));
        let fast_started = fast_bench
            .run(&fast_tool, json!({"action": "start", "program": "where"}))
            .unwrap();
        let fast_id = fast_started.details["session_id"].as_str().unwrap().to_owned();
        {
            let guard = fast_manager.table.lock().unwrap();
            let rec = guard.sessions.get(&fast_id).unwrap();
            rec.handle.close(); // Sets exited = true while ring still holds "fast-command-output"
        }
        let fast_read = fast_bench
            .run(&fast_tool, json!({"action": "read", "session_id": fast_id}))
            .unwrap();
        assert!(fast_read.details["output"]
            .as_str()
            .unwrap()
            .contains("fast-command-output"));
    }

    #[cfg(windows)]
    #[test]
    fn real_windows_conpty_starts_reads_resizes_and_closes_without_deadlock() {
        let mut bench = Bench::new();
        bench.gate = Arc::new(ScriptedGate::confirm(
            bench.evaluator(PermissionMode::Guard, PermissionRules::default()),
        ));
        let tool = PtySessionTool::new();
        let started = bench
            .run(
                &tool,
                json!({
                    "action": "start",
                    "program": "where",
                    "args": ["where.exe"],
                    "cols": 80,
                    "rows": 24
                }),
            )
            .unwrap();
        let session_id = started.details["session_id"].as_str().unwrap().to_owned();
        let _ = bench.run(
            &tool,
            json!({"action": "resize", "session_id": session_id, "cols": 100, "rows": 30}),
        );
        let read = bench
            .run(
                &tool,
                json!({"action": "read", "session_id": session_id, "wait_ms": 1500}),
            )
            .unwrap();
        let out = read.details["output"].as_str().unwrap_or("");
        assert!(
            out.to_ascii_lowercase().contains("where.exe") || read.details["exited"] == true,
            "unexpected conpty output: {}",
            read.details
        );
        // Close if not already reaped on exit.
        let _ = bench.run(
            &tool,
            json!({"action": "close", "session_id": session_id}),
        );
    }
}
