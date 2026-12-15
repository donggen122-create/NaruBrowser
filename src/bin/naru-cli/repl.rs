//! Ephemeral or persistent isolated JS REPL backed by CEF's 5-layer isolated RequestContext.

use super::exec::{
    resolve_effective_profile, sanitize_terminal, EXIT_BAD_ARGS, EXIT_CANCELLED, EXIT_OK,
    EXIT_RUNTIME_ERROR, EXIT_TIMEOUT,
};
use naru_browser::{
    profile_control::{self, PipeCommand, PipeRequestError},
    profile_family::{self, DEFAULT_ID},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use uuid::Uuid;

pub const MAX_REPL_EXEC_TIMEOUT: Duration = Duration::from_secs(120);
pub const DEFAULT_REPL_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_REPL_SCRIPT_BYTES: usize = 256 * 1024;
pub const MAX_REPL_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

const BAD_REPL_ARGS: &str = "repl 명령 인수가 올바르지 않습니다. naru-cli --help를 확인하세요.";
const BAD_REPL_SCRIPT: &str = "REPL 스크립트에는 공백 이외의 UTF-8 코드를 256KiB 이내로 입력하세요.";
const REPL_GUIDE: &str =
    "격리 JS REPL (최대 120초). /reset 컨텍스트 초기화 · /profile <ID> 프로필 전환(기존 컨텍스트 즉시 파기) · /exit 종료.";

#[derive(Clone, PartialEq, Eq)]
pub enum ReplSource {
    Inline(String),
    File(PathBuf),
    Stdin,
    Interactive,
}

impl std::fmt::Debug for ReplSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Inline(_) => formatter.write_str("Inline(<redacted>)"),
            Self::File(path) => formatter.debug_tuple("File").field(path).finish(),
            Self::Stdin => formatter.write_str("Stdin"),
            Self::Interactive => formatter.write_str("Interactive"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplArgs {
    pub profile_id: Option<String>,
    pub binding_id: Option<String>,
    pub timeout_ms: u64,
    pub reset_context: bool,
    pub source: ReplSource,
    pub as_json: bool,
}

#[derive(Debug, Clone)]
pub struct ReplRequest {
    pub profile_id: Option<String>,
    pub binding_id: Option<String>,
    pub script: String,
    pub timeout_ms: u64,
    pub reset_context: bool,
}

impl ReplRequest {
    pub fn clamped(
        profile_id: Option<String>,
        binding_id: Option<String>,
        script: String,
        timeout_ms: u64,
        reset_context: bool,
    ) -> Self {
        Self {
            profile_id,
            binding_id,
            script,
            timeout_ms: timeout_ms.clamp(1_000, MAX_REPL_EXEC_TIMEOUT.as_millis() as u64),
            reset_context,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ReplOutcome {
    pub ok: bool,
    pub binding_id: String,
    pub profile_id: String,
    pub context_reset: bool,
    pub stdout: String,
    pub value: Option<Value>,
    pub artifacts: Vec<String>,
    pub error: Option<String>,
    pub timed_out: bool,
}

impl ReplOutcome {
    pub fn bounded(mut self) -> Self {
        if self.stdout.len() > MAX_REPL_OUTPUT_BYTES {
            let mut cut = MAX_REPL_OUTPUT_BYTES;
            while cut > 0 && !self.stdout.is_char_boundary(cut) {
                cut -= 1;
            }
            self.stdout.truncate(cut);
            self.stdout.push_str("\n...[출력 2MiB 상한으로 잘림]");
        }
        self
    }
}

pub trait ReplTransport {
    fn eval(&mut self, request: &ReplRequest) -> Result<ReplOutcome, String>;
    fn reset(&mut self, profile_id: Option<&str>, binding_id: Option<&str>) -> Result<bool, String>;
}

/// Fail-closed preflight guard enforcing D-3 5-layer REPL isolation invariants
/// (external module loading and outbound network APIs are strictly forbidden).
pub fn check_isolated_script_policy(script: &str) -> Result<(), &'static str> {
    if script.trim().is_empty() || script.len() > MAX_REPL_SCRIPT_BYTES || script.contains('\0') {
        return Err(BAD_REPL_SCRIPT);
    }
    profile_control::check_d3_isolated_script_policy(script)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveProfileKey {
    Configured,
    Explicit(String),
}

impl ActiveProfileKey {
    fn from_opt(profile_id: Option<&str>) -> Self {
        match profile_id {
            Some(id) => Self::Explicit(id.to_owned()),
            None => Self::Configured,
        }
    }

    fn as_opt(&self) -> Option<&str> {
        match self {
            Self::Configured => None,
            Self::Explicit(id) => Some(id.as_str()),
        }
    }
}

/// Stateful coordinator enforcing immediate context destruction on profile switch or timeout.
#[derive(Debug, Default)]
pub struct ReplSessionCoordinator {
    active_profile: Option<ActiveProfileKey>,
    active_binding_id: Option<String>,
    pending_reset_after_timeout: bool,
}

impl ReplSessionCoordinator {
    pub fn new(initial_binding: Option<String>) -> Self {
        Self {
            active_profile: None,
            active_binding_id: initial_binding,
            pending_reset_after_timeout: false,
        }
    }

    pub fn active_session(&self) -> Option<(Option<&str>, &str)> {
        let binding = self.active_binding_id.as_deref()?;
        let prof = self.active_profile.as_ref().and_then(ActiveProfileKey::as_opt);
        Some((prof, binding))
    }

    pub fn eval(
        &mut self,
        transport: &mut impl ReplTransport,
        profile_id: Option<&str>,
        script: &str,
        timeout_ms: u64,
        explicit_reset: bool,
    ) -> Result<ReplOutcome, String> {
        self.eval_with_binding(transport, profile_id, None, script, timeout_ms, explicit_reset)
    }

    pub fn eval_with_binding(
        &mut self,
        transport: &mut impl ReplTransport,
        profile_id: Option<&str>,
        requested_binding_id: Option<&str>,
        script: &str,
        timeout_ms: u64,
        explicit_reset: bool,
    ) -> Result<ReplOutcome, String> {
        if script.trim().is_empty() || script.len() > MAX_REPL_SCRIPT_BYTES || script.contains('\0')
        {
            return Err(BAD_REPL_SCRIPT.into());
        }

        let next_key = ActiveProfileKey::from_opt(profile_id);
        let switched_profile = self
            .active_profile
            .as_ref()
            .is_some_and(|prev| *prev != next_key);

        if switched_profile {
            if let Some(prev_key) = self.active_profile.take() {
                let _ = transport.reset(prev_key.as_opt(), self.active_binding_id.as_deref());
            }
            self.active_binding_id = None;
        }

        let switched_binding = match (requested_binding_id, self.active_binding_id.as_deref()) {
            (Some(req), Some(active)) if req != active => {
                let prev_prof = self.active_profile.as_ref().and_then(ActiveProfileKey::as_opt);
                let _ = transport.reset(prev_prof, Some(active));
                self.active_binding_id = None;
                true
            }
            _ => false,
        };

        let must_reset = explicit_reset
            || switched_profile
            || switched_binding
            || self.pending_reset_after_timeout;
        let binding_id = requested_binding_id
            .map(str::to_owned)
            .or_else(|| self.active_binding_id.clone())
            .unwrap_or_else(|| format!("repl_{}", Uuid::new_v4().simple()));

        if let Err(policy_msg) = check_isolated_script_policy(script) {
            // Preserve `pending_reset_after_timeout` because no host request was dispatched yet.
            let display_profile = profile_id.unwrap_or(DEFAULT_ID).to_owned();
            return Ok(ReplOutcome {
                ok: false,
                binding_id,
                profile_id: display_profile,
                context_reset: switched_profile || switched_binding,
                stdout: String::new(),
                value: None,
                artifacts: Vec::new(),
                error: Some(policy_msg.to_owned()),
                timed_out: false,
            });
        }

        let requested_binding = binding_id.clone();
        let request = ReplRequest::clamped(
            profile_id.map(str::to_owned),
            Some(binding_id),
            script.to_owned(),
            timeout_ms,
            must_reset,
        );
        let mut outcome = match transport.eval(&request) {
            Ok(outcome) => outcome.bounded(),
            Err(err) => {
                // Ensure an interrupted/cancelled or failed in-flight evaluation immediately
                // tears down the exact `requested_binding` on the host and forces `reset_context`
                // on the next call.
                let _ = transport.reset(profile_id, Some(&requested_binding));
                self.active_binding_id = None;
                self.pending_reset_after_timeout = true;
                return Err(err);
            }
        };
        if must_reset {
            outcome.context_reset = true;
        }
        if outcome.timed_out {
            let _ = transport.reset(profile_id, Some(&requested_binding));
            self.active_binding_id = None;
            self.pending_reset_after_timeout = true;
        } else {
            self.active_profile = Some(next_key);
            self.active_binding_id = Some(outcome.binding_id.clone());
            self.pending_reset_after_timeout = false;
        }
        Ok(outcome)
    }

    pub fn reset(
        &mut self,
        transport: &mut impl ReplTransport,
        profile_id: Option<&str>,
    ) -> Result<bool, String> {
        let reset = transport.reset(profile_id, self.active_binding_id.as_deref())?;
        self.active_binding_id = None;
        self.pending_reset_after_timeout = false;
        Ok(reset)
    }
}

pub fn parse(words: &[&str], global_json: bool) -> Result<ReplArgs, &'static str> {
    let mut profile_id = None;
    let mut binding_id = None;
    let mut timeout_ms = None;
    let mut reset_context = false;
    let mut local_json = false;
    let mut source: Option<ReplSource> = None;

    let mut rest = words;
    while !rest.is_empty() {
        match rest {
            ["--json", tail @ ..] if !global_json && !local_json => {
                local_json = true;
                rest = tail;
            }
            ["--reset", tail @ ..] if !reset_context => {
                reset_context = true;
                rest = tail;
            }
            ["--profile-id", value, tail @ ..] if profile_id.is_none() => {
                if *value != DEFAULT_ID && !profile_family::valid_id(value) {
                    return Err("프로필 ID가 올바르지 않습니다. profiles list에서 ID를 확인하세요.");
                }
                profile_id = Some((*value).to_owned());
                rest = tail;
            }
            ["--binding-id", value, tail @ ..] if binding_id.is_none() => {
                if value.is_empty()
                    || value.len() > 128
                    || !value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    return Err("REPL 바인딩 ID 형식이 올바르지 않습니다.");
                }
                binding_id = Some((*value).to_owned());
                rest = tail;
            }
            ["--timeout", secs, tail @ ..] if timeout_ms.is_none() => {
                if secs.is_empty() || !secs.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(BAD_REPL_ARGS);
                }
                let parsed = secs.parse::<u64>().map_err(|_| BAD_REPL_ARGS)?;
                if !(1..=MAX_REPL_EXEC_TIMEOUT.as_secs()).contains(&parsed) {
                    return Err("REPL 제한 시간은 1초 이상 120초 이하로 지정하세요.");
                }
                timeout_ms = Some(parsed * 1_000);
                rest = tail;
            }
            ["--stdin", tail @ ..] if source.is_none() => {
                source = Some(ReplSource::Stdin);
                rest = tail;
            }
            ["--file", path, tail @ ..] if source.is_none() => {
                if path.is_empty() || path.contains('\0') {
                    return Err(BAD_REPL_ARGS);
                }
                source = Some(ReplSource::File(PathBuf::from(path)));
                rest = tail;
            }
            ["--eval" | "-e", code, tail @ ..] if source.is_none() => {
                validate_script_bounds(code)?;
                source = Some(ReplSource::Inline((*code).to_owned()));
                rest = tail;
            }
            ["--", code] if source.is_none() => {
                validate_script_bounds(code)?;
                source = Some(ReplSource::Inline((*code).to_owned()));
                rest = &[];
            }
            [code, tail @ ..] if !code.starts_with('-') && source.is_none() => {
                validate_script_bounds(code)?;
                source = Some(ReplSource::Inline((*code).to_owned()));
                rest = tail;
            }
            _ => return Err(BAD_REPL_ARGS),
        }
    }

    Ok(ReplArgs {
        profile_id,
        binding_id,
        timeout_ms: timeout_ms.unwrap_or(DEFAULT_REPL_TIMEOUT.as_millis() as u64),
        reset_context,
        source: source.unwrap_or(ReplSource::Interactive),
        as_json: global_json || local_json,
    })
}

fn validate_script_bounds(script: &str) -> Result<(), &'static str> {
    if script.trim().is_empty() || script.len() > MAX_REPL_SCRIPT_BYTES || script.contains('\0') {
        return Err(BAD_REPL_SCRIPT);
    }
    Ok(())
}

fn read_script_bytes(input: impl Read, label: &str) -> Result<String, String> {
    let max = MAX_REPL_SCRIPT_BYTES + 3;
    let mut bytes = Vec::new();
    input
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| format!("{label}을 읽을 수 없습니다."))?;
    if bytes.len() > max {
        return Err(BAD_REPL_SCRIPT.into());
    }
    let text =
        std::str::from_utf8(&bytes).map_err(|_| format!("{label}은 UTF-8 형식이어야 합니다."))?;
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    validate_script_bounds(stripped).map_err(str::to_owned)?;
    Ok(stripped.to_owned())
}

fn write_outcome(output: &mut impl Write, outcome: &ReplOutcome, as_json: bool) -> Result<(), String> {
    if as_json {
        let text = serde_json::to_string(outcome).map_err(|_| "REPL 응답을 직렬화할 수 없습니다.")?;
        return writeln!(output, "{text}")
            .and_then(|()| output.flush())
            .map_err(|_| "명령 출력을 기록할 수 없습니다.".into());
    }
    if !outcome.stdout.is_empty() {
        let clean_stdout = sanitize_terminal(&outcome.stdout);
        write!(output, "{clean_stdout}").map_err(|_| "명령 출력을 기록할 수 없습니다.")?;
        if !clean_stdout.ends_with('\n') {
            writeln!(output).map_err(|_| "명령 출력을 기록할 수 없습니다.")?;
        }
    }
    if let Some(val) = &outcome.value {
        if !val.is_null() {
            let clean_val = sanitize_terminal(&val.to_string());
            writeln!(output, "{clean_val}").map_err(|_| "명령 출력을 기록할 수 없습니다.")?;
        }
    }
    output
        .flush()
        .map_err(|_| "명령 출력을 기록할 수 없습니다.".into())
}

pub fn run_with_transport(
    args: &ReplArgs,
    mut input: impl BufRead,
    terminal: bool,
    transport: &mut impl ReplTransport,
    cancel_flag: &AtomicBool,
    output: &mut impl Write,
    errors: &mut impl Write,
) -> u8 {
    if cancel_flag.load(Ordering::Acquire) {
        let _ = writeln!(errors, "naru-cli: 사용자 요청으로 실행이 취소되었습니다.");
        return EXIT_CANCELLED;
    }
    let mut coordinator = ReplSessionCoordinator::new(args.binding_id.clone());
    match &args.source {
        ReplSource::Inline(code) => run_single(
            &mut coordinator,
            transport,
            args.profile_id.as_deref(),
            code,
            args.timeout_ms,
            args.reset_context,
            args.as_json,
            cancel_flag,
            output,
            errors,
        ),
        ReplSource::Stdin => match read_script_bytes(input, "표준 입력") {
            Ok(code) => run_single(
                &mut coordinator,
                transport,
                args.profile_id.as_deref(),
                &code,
                args.timeout_ms,
                args.reset_context,
                args.as_json,
                cancel_flag,
                output,
                errors,
            ),
            Err(err) => {
                if cancel_flag.load(Ordering::Acquire) {
                    let _ = writeln!(errors, "naru-cli: 사용자 요청으로 실행이 취소되었습니다.");
                    return EXIT_CANCELLED;
                }
                let _ = writeln!(errors, "naru-cli: {err}");
                EXIT_BAD_ARGS
            }
        },
        ReplSource::File(path) => {
            let meta = match fs::symlink_metadata(path) {
                Ok(meta) => meta,
                Err(_) => {
                    let _ = writeln!(errors, "naru-cli: 스크립트 파일을 열 수 없습니다.");
                    return EXIT_BAD_ARGS;
                }
            };
            if !meta.file_type().is_file() || meta.file_type().is_symlink() {
                let _ = writeln!(errors, "naru-cli: 스크립트 파일은 일반 파일이어야 합니다.");
                return EXIT_BAD_ARGS;
            }
            let file = match fs::File::open(path) {
                Ok(file) => file,
                Err(_) => {
                    let _ = writeln!(errors, "naru-cli: 스크립트 파일을 열 수 없습니다.");
                    return EXIT_BAD_ARGS;
                }
            };
            match read_script_bytes(file, "스크립트 파일") {
                Ok(code) => run_single(
                    &mut coordinator,
                    transport,
                    args.profile_id.as_deref(),
                    &code,
                    args.timeout_ms,
                    args.reset_context,
                    args.as_json,
                    cancel_flag,
                    output,
                    errors,
                ),
                Err(err) => {
                    if cancel_flag.load(Ordering::Acquire) {
                        let _ = writeln!(errors, "naru-cli: 사용자 요청으로 실행이 취소되었습니다.");
                        return EXIT_CANCELLED;
                    }
                    let _ = writeln!(errors, "naru-cli: {err}");
                    EXIT_BAD_ARGS
                }
            }
        }
        ReplSource::Interactive => run_interactive(
            &mut coordinator,
            transport,
            args,
            &mut input,
            terminal,
            cancel_flag,
            output,
            errors,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_single(
    coordinator: &mut ReplSessionCoordinator,
    transport: &mut impl ReplTransport,
    profile_id: Option<&str>,
    script: &str,
    timeout_ms: u64,
    reset_context: bool,
    as_json: bool,
    cancel_flag: &AtomicBool,
    output: &mut impl Write,
    errors: &mut impl Write,
) -> u8 {
    if cancel_flag.load(Ordering::Acquire) {
        let _ = coordinator.reset(transport, profile_id);
        let _ = writeln!(errors, "naru-cli: 실행이 취소되었습니다.");
        return EXIT_CANCELLED;
    }
    match coordinator.eval(transport, profile_id, script, timeout_ms, reset_context) {
        Ok(outcome) => {
            if cancel_flag.load(Ordering::Acquire) {
                let _ = coordinator.reset(transport, profile_id);
                let _ = writeln!(errors, "naru-cli: 실행이 취소되었습니다.");
                return EXIT_CANCELLED;
            }
            if let Err(err) = write_outcome(output, &outcome, as_json) {
                let _ = writeln!(errors, "naru-cli: {err}");
                return EXIT_RUNTIME_ERROR;
            }
            if outcome.timed_out {
                if !as_json {
                    let msg = outcome
                        .error
                        .as_deref()
                        .unwrap_or("격리 REPL 실행이 제한 시간(120초)을 초과했습니다.");
                    let _ = writeln!(errors, "naru-cli: {msg}");
                }
                EXIT_TIMEOUT
            } else if outcome.ok {
                EXIT_OK
            } else {
                if !as_json {
                    let msg = outcome.error.as_deref().unwrap_or("격리 REPL 실행 실패");
                    let _ = writeln!(errors, "naru-cli: {msg}");
                }
                EXIT_RUNTIME_ERROR
            }
        }
        Err(err) => {
            if cancel_flag.load(Ordering::Acquire) || err == profile_control::CANCELLED_MESSAGE {
                let _ = writeln!(errors, "naru-cli: 실행이 취소되었습니다.");
                return EXIT_CANCELLED;
            }
            let _ = writeln!(errors, "naru-cli: {err}");
            EXIT_RUNTIME_ERROR
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_interactive(
    coordinator: &mut ReplSessionCoordinator,
    transport: &mut impl ReplTransport,
    args: &ReplArgs,
    input: &mut impl BufRead,
    terminal: bool,
    cancel_flag: &AtomicBool,
    output: &mut impl Write,
    errors: &mut impl Write,
) -> u8 {
    let mut current_profile = args.profile_id.clone();
    let mut pending_reset = args.reset_context;
    if terminal {
        let _ = writeln!(errors, "{REPL_GUIDE}");
    }
    let max_line = MAX_REPL_SCRIPT_BYTES + 5;
    let mut buf = Vec::new();
    let mut first = true;

    loop {
        if cancel_flag.load(Ordering::Acquire) {
            let _ = coordinator.reset(transport, current_profile.as_deref());
            return EXIT_CANCELLED;
        }
        if terminal {
            let prompt_label = current_profile.as_deref().unwrap_or(DEFAULT_ID);
            if write!(errors, "repl({prompt_label})> ")
                .and_then(|()| errors.flush())
                .is_err()
            {
                let _ = coordinator.reset(transport, current_profile.as_deref());
                return EXIT_RUNTIME_ERROR;
            }
        }

        buf.clear();
        let read = match input
            .by_ref()
            .take(max_line as u64 + 1)
            .read_until(b'\n', &mut buf)
        {
            Ok(read) => read,
            Err(_) => {
                let _ = coordinator.reset(transport, current_profile.as_deref());
                if cancel_flag.load(Ordering::Acquire) {
                    return EXIT_CANCELLED;
                }
                let _ = writeln!(errors, "naru-cli: 표준 입력을 읽을 수 없습니다.");
                return EXIT_RUNTIME_ERROR;
            }
        };

        if cancel_flag.load(Ordering::Acquire) {
            let _ = coordinator.reset(transport, current_profile.as_deref());
            return EXIT_CANCELLED;
        }
        if read == 0 {
            // Clean EOF teardown: release isolated context on host.
            let _ = coordinator.reset(transport, current_profile.as_deref());
            return EXIT_OK;
        }
        if read > max_line {
            if buf.last() != Some(&b'\n') {
                let _ = input.skip_until(b'\n');
            }
            let _ = writeln!(errors, "naru-cli: {BAD_REPL_SCRIPT}");
            if !terminal {
                let _ = coordinator.reset(transport, current_profile.as_deref());
                return EXIT_BAD_ARGS;
            }
            continue;
        }
        let Ok(raw_text) = std::str::from_utf8(&buf) else {
            let _ = writeln!(errors, "naru-cli: 표준 입력을 UTF-8로 전달하세요.");
            if !terminal {
                let _ = coordinator.reset(transport, current_profile.as_deref());
                return EXIT_BAD_ARGS;
            }
            continue;
        };
        let trimmed = if first {
            first = false;
            raw_text.trim_start_matches('\u{feff}').trim()
        } else {
            raw_text.trim()
        };

        match trimmed {
            "" => continue,
            "/exit" | ".exit" => {
                let _ = coordinator.reset(transport, current_profile.as_deref());
                return EXIT_OK;
            }
            "/help" | ".help" => {
                let written = if args.as_json {
                    writeln!(output, "{}", json!({"ok": true, "help": REPL_GUIDE}))
                } else {
                    writeln!(output, "{REPL_GUIDE}")
                };
                if written.and_then(|()| output.flush()).is_err() {
                    let _ = coordinator.reset(transport, current_profile.as_deref());
                    return EXIT_RUNTIME_ERROR;
                }
            }
            "/reset" | ".clear" => {
                match coordinator.reset(transport, current_profile.as_deref()) {
                    Ok(_) => {
                        pending_reset = true;
                        let label = current_profile.as_deref().unwrap_or(DEFAULT_ID);
                        let written = if args.as_json {
                            writeln!(
                                output,
                                "{}",
                                json!({"ok": true, "profile_id": label, "context_reset": true})
                            )
                        } else {
                            writeln!(output, "REPL 컨텍스트를 초기화했습니다.")
                        };
                        if written.and_then(|()| output.flush()).is_err() {
                            return EXIT_RUNTIME_ERROR;
                        }
                    }
                    Err(err) => {
                        let _ = writeln!(errors, "naru-cli: {err}");
                        if !terminal {
                            return EXIT_RUNTIME_ERROR;
                        }
                    }
                }
            }
            line if line.starts_with("/profile ") => {
                let next_id = line["/profile ".len()..].trim();
                if next_id != DEFAULT_ID && !profile_family::valid_id(next_id) {
                    let _ = writeln!(
                        errors,
                        "naru-cli: 프로필 ID가 올바르지 않습니다. profiles list에서 ID를 확인하세요."
                    );
                    if !terminal {
                        let _ = coordinator.reset(transport, current_profile.as_deref());
                        return EXIT_BAD_ARGS;
                    }
                    continue;
                }
                let _ = coordinator.reset(transport, current_profile.as_deref());
                current_profile = Some(next_id.to_owned());
                pending_reset = true;
                let written = if args.as_json {
                    writeln!(
                        output,
                        "{}",
                        json!({"ok": true, "profile_id": next_id, "context_reset": true})
                    )
                } else {
                    writeln!(
                        output,
                        "프로필을 {next_id}(으)로 전환하고 기존 REPL 컨텍스트를 파기했습니다."
                    )
                };
                if written.and_then(|()| output.flush()).is_err() {
                    return EXIT_RUNTIME_ERROR;
                }
            }
            script => {
                let code = run_single(
                    coordinator,
                    transport,
                    current_profile.as_deref(),
                    script,
                    args.timeout_ms,
                    pending_reset,
                    args.as_json,
                    cancel_flag,
                    output,
                    errors,
                );
                pending_reset = false;
                if code == EXIT_CANCELLED {
                    return EXIT_CANCELLED;
                }
                if code != EXIT_OK && !terminal {
                    let _ = coordinator.reset(transport, current_profile.as_deref());
                    return code;
                }
            }
        }
    }
}

pub struct NamedPipeReplTransport<'a, F> {
    base_profile: PathBuf,
    cancel_flag: Option<&'a AtomicBool>,
    wake_host: F,
}

impl<'a, F> NamedPipeReplTransport<'a, F>
where
    F: FnMut(&Path) -> Result<(), String>,
{
    pub fn new(base_profile: PathBuf, wake_host: F) -> Self {
        Self {
            base_profile,
            cancel_flag: None,
            wake_host,
        }
    }

    pub fn with_cancel_flag(
        base_profile: PathBuf,
        cancel_flag: &'a AtomicBool,
        wake_host: F,
    ) -> Self {
        Self {
            base_profile,
            cancel_flag: Some(cancel_flag),
            wake_host,
        }
    }

    fn resolve_target(&self, profile_id: Option<&str>) -> Result<(String, PathBuf), String> {
        resolve_effective_profile(&self.base_profile, profile_id)
    }
}

impl<F> ReplTransport for NamedPipeReplTransport<'_, F>
where
    F: FnMut(&Path) -> Result<(), String>,
{
    fn eval(&mut self, request: &ReplRequest) -> Result<ReplOutcome, String> {
        let (effective_id, dir) = self.resolve_target(request.profile_id.as_deref())?;
        let target_id = Uuid::new_v4().hyphenated().to_string();
        let cmd = PipeCommand::ReplEval {
            profile_id: effective_id.clone(),
            binding_id: request.binding_id.clone(),
            script: request.script.clone(),
            timeout_ms: request.timeout_ms,
            reset_context: request.reset_context,
        };
        let reply = profile_control::request_repl_eval_interruptible(
            &dir,
            &target_id,
            cmd,
            self.cancel_flag,
            || (self.wake_host)(&dir),
        )
        .map_err(|err| match err {
            PipeRequestError::Cancelled => profile_control::CANCELLED_MESSAGE.to_owned(),
            other => other.to_string(),
        })?;
        Ok(ReplOutcome {
            ok: reply.ok,
            binding_id: reply.binding_id,
            profile_id: if reply.profile_id.is_empty() {
                effective_id
            } else {
                reply.profile_id
            },
            context_reset: reply.context_reset,
            stdout: reply.stdout,
            value: reply.value,
            artifacts: reply.artifacts,
            error: reply.error,
            timed_out: reply.timed_out,
        })
    }

    fn reset(&mut self, profile_id: Option<&str>, binding_id: Option<&str>) -> Result<bool, String> {
        let (effective_id, dir) = self.resolve_target(profile_id)?;
        let target_id = Uuid::new_v4().hyphenated().to_string();
        match profile_control::request_repl_reset(&dir, &target_id, &effective_id, binding_id) {
            Ok(reply) => Ok(reply.context_reset),
            // Only treat an absent host listener as an already-clean context; propagate DACL/protocol errors.
            Err(err) if err == profile_control::NOT_RUNNING_MESSAGE => Ok(true),
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct FakeReplHost {
        counters: HashMap<String, i64>,
        resets: Vec<(String, Option<String>)>,
        force_timeout: bool,
    }

    impl ReplTransport for FakeReplHost {
        fn eval(&mut self, request: &ReplRequest) -> Result<ReplOutcome, String> {
            let pid = request
                .profile_id
                .clone()
                .unwrap_or_else(|| DEFAULT_ID.to_owned());
            let binding = request
                .binding_id
                .clone()
                .unwrap_or_else(|| "b_default".into());
            if request.reset_context {
                self.counters.remove(&binding);
            }
            if self.force_timeout {
                return Ok(ReplOutcome {
                    ok: false,
                    binding_id: "corrupted_wrong_id".into(),
                    profile_id: pid,
                    context_reset: true,
                    stdout: String::new(),
                    value: None,
                    artifacts: Vec::new(),
                    error: Some("120초 제한 시간 초과".into()),
                    timed_out: true,
                });
            }
            let entry = self.counters.entry(binding.clone()).or_insert(0);
            *entry += 1;
            Ok(ReplOutcome {
                ok: true,
                binding_id: binding,
                profile_id: pid,
                context_reset: request.reset_context,
                stdout: format!("step={entry}\n"),
                value: Some(json!(*entry)),
                artifacts: Vec::new(),
                error: None,
                timed_out: false,
            })
        }

        fn reset(
            &mut self,
            profile_id: Option<&str>,
            binding_id: Option<&str>,
        ) -> Result<bool, String> {
            if let Some(id) = binding_id {
                self.counters.remove(id);
            }
            self.resets.push((
                profile_id.unwrap_or(DEFAULT_ID).to_owned(),
                binding_id.map(str::to_owned),
            ));
            Ok(true)
        }
    }

    #[test]
    fn parses_repl_options_and_enforces_120s_ceiling() {
        let ok = parse(&["--timeout", "120", "--reset", "--json", "1 + 1"], false).unwrap();
        assert_eq!(ok.timeout_ms, 120_000);
        assert!(ok.reset_context);
        assert!(ok.as_json);
        assert!(!format!("{ok:?}").contains("1 + 1"));

        let interactive = parse(&[], false).unwrap();
        assert_eq!(interactive.source, ReplSource::Interactive);

        for bad in [
            &["--timeout", "0", "1"][..],
            &["--timeout", "121", "1"],
            &["--profile-id", "../bad", "1"],
            &["--stdin", "extra"],
            &["   "],
        ] {
            assert!(parse(bad, false).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn multi_turn_repl_persists_state_resets_on_profile_switch_and_cleans_up_on_eof() {
        let args = parse(&["--json"], false).unwrap();
        let mut host = FakeReplHost::default();
        let cancel = AtomicBool::new(false);
        let script = "counter()\ncounter()\n/profile p0123456789abcd\ncounter()\n";
        let (mut out, mut err) = (Vec::new(), Vec::new());

        let exit = run_with_transport(
            &args,
            script.as_bytes(),
            false,
            &mut host,
            &cancel,
            &mut out,
            &mut err,
        );
        assert_eq!(exit, EXIT_OK, "{}", String::from_utf8_lossy(&err));

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["value"], 1);
        assert_eq!(lines[0]["context_reset"], false);
        assert_eq!(lines[1]["value"], 2);
        // Profile switch notice + reset on next evaluation
        assert_eq!(lines[2]["profile_id"], "p0123456789abcd");
        assert_eq!(lines[2]["context_reset"], true);
        assert_eq!(lines[3]["profile_id"], "p0123456789abcd");
        assert_eq!(lines[3]["context_reset"], true);
        assert_eq!(lines[3]["value"], 1);
        // EOF also triggered a final reset on the active profile.
        assert!(host
            .resets
            .iter()
            .any(|(prof, _)| prof == "p0123456789abcd"));
    }

    #[test]
    fn enforces_120s_timeout_exit_124_and_blocks_d3_network_or_module_escapes() {
        let mut host = FakeReplHost {
            force_timeout: true,
            ..FakeReplHost::default()
        };
        let args = parse(&["--json", "while(true){}"], false).unwrap();
        let cancel = AtomicBool::new(false);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_with_transport(
            &args,
            "".as_bytes(),
            false,
            &mut host,
            &cancel,
            &mut out,
            &mut err,
        );
        assert_eq!(code, EXIT_TIMEOUT);
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["timed_out"], true);
        assert_eq!(parsed["context_reset"], true);

        // D-3 forbidden network/module escape attempts must fail closed.
        host.force_timeout = false;
        for attack in [
            r#"fetch("http://127.0.0.1:8080")"#,
            r#"new WebSocket("ws://127.0.0.1:9222")"#,
            r#"import("node:fs")"#,
            r#"require("child_process")"#,
            r#"new XMLHttpRequest()"#,
        ] {
            let attack_args = parse(&["--json", attack], false).unwrap();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = run_with_transport(
                &attack_args,
                "".as_bytes(),
                false,
                &mut host,
                &cancel,
                &mut out,
                &mut err,
            );
            assert_eq!(code, EXIT_RUNTIME_ERROR, "{attack}");
            let reply: Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(reply["ok"], false);
            assert!(reply["error"].as_str().unwrap().contains("D-3 격리 REPL"));
        }
    }

    #[test]
    fn timeout_resets_actual_requested_binding_preserves_reset_across_policy_denial_and_drains_long_lines() {
        let mut host = FakeReplHost {
            force_timeout: true,
            ..FakeReplHost::default()
        };
        let mut coord = ReplSessionCoordinator::new(Some("bind_real_42".into()));
        let timed_out = coord
            .eval(&mut host, Some("default"), "1 + 1", 2_000, false)
            .unwrap();
        assert!(timed_out.timed_out);
        // Even if the reply carried a fallback/corrupted `binding_id`, coordinator resets `bind_real_42`!
        assert_eq!(
            host.resets.last(),
            Some(&("default".to_owned(), Some("bind_real_42".to_owned())))
        );

        // Policy rejection before host dispatch must NOT clear `pending_reset_after_timeout`.
        host.force_timeout = false;
        let denied = coord
            .eval(&mut host, Some("default"), r#"window.fetch("http://127.0.0.1")"#, 2_000, false)
            .unwrap();
        assert!(!denied.ok);
        assert!(!denied.context_reset);

        let recovered = coord
            .eval(&mut host, Some("default"), "1 + 1", 2_000, false)
            .unwrap();
        assert!(recovered.ok);
        assert!(
            recovered.context_reset,
            "pending_reset_after_timeout must survive preflight policy rejection"
        );

        // Interactive terminal drains remainder of >256KiB lines so trailing bytes are never executed.
        let mut interactive_host = FakeReplHost::default();
        let interactive_args = parse(&["--json"], false).unwrap();
        let cancel = AtomicBool::new(false);
        let huge_line = format!("{}; 999\n1 + 1\n", "a".repeat(MAX_REPL_SCRIPT_BYTES + 64));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let exit = run_with_transport(
            &interactive_args,
            huge_line.as_bytes(),
            true,
            &mut interactive_host,
            &cancel,
            &mut out,
            &mut err,
        );
        assert_eq!(exit, EXIT_OK);
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // Only the clean `1 + 1` line after `\n` executed; the `999` tail of the oversized line was drained!
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["value"], 1);

        // Plain-text output strips ANSI escape sequences.
        let mut plain_out = Vec::new();
        write_outcome(
            &mut plain_out,
            &ReplOutcome {
                ok: true,
                binding_id: "b1".into(),
                profile_id: "default".into(),
                context_reset: false,
                stdout: "\x1b[31m안전출력\x1b[0m\n".into(),
                value: Some(json!("값\x1b]0;악성제목\x07")),
                artifacts: Vec::new(),
                error: None,
                timed_out: false,
            },
            false,
        )
        .unwrap();
        let rendered = String::from_utf8(plain_out).unwrap();
        assert!(!rendered.contains('\x1b'));
        assert!(rendered.contains("안전출력"));
    }

    #[test]
    fn named_profile_base_routes_explicit_default_profile_id_to_default_pipe_without_cross_contamination() {
        use naru_browser::profile_control::{PipeReply, ReplEvalReply, ReplResetReply};
        use naru_browser::profile_family::{handle_cli_request, Family, Request};

        let root = std::env::temp_dir().join(format!("naru-repl-route-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let default_dir = root.join("default-prof");
        let created = handle_cli_request(
            Some(&default_dir),
            Request::Create {
                name: "작업용".into(),
            },
            |_| panic!("must not launch browser"),
        )
        .unwrap();
        let named_id = created["created"].as_str().unwrap().to_owned();
        let family = Family::of(&default_dir).unwrap();
        let (_, named_dir) = family.member_for_read(Some(&named_id)).unwrap();
        fs::create_dir_all(&default_dir).unwrap();
        fs::create_dir_all(&named_dir).unwrap();

        let spawn_host = |dir: &Path, tag: &'static str| {
            profile_control::serve_with_dev(
                dir,
                |_, _| Ok(()),
                move |cmd, id| match cmd {
                    PipeCommand::ReplEval {
                        profile_id,
                        binding_id,
                        reset_context,
                        ..
                    } => Ok(PipeReply::ReplEvaluated(ReplEvalReply {
                        ok: true,
                        binding_id: binding_id.unwrap_or_else(|| id.to_owned()),
                        profile_id,
                        context_reset: reset_context,
                        stdout: String::new(),
                        value: Some(json!(tag)),
                        artifacts: Vec::new(),
                        error: None,
                        timed_out: false,
                    })),
                    PipeCommand::ReplReset {
                        profile_id,
                        binding_id,
                    } => Ok(PipeReply::ReplResetDone(ReplResetReply {
                        binding_id,
                        profile_id,
                        context_reset: true,
                    })),
                    _ => Err("unexpected".into()),
                },
            )
            .unwrap()
        };

        let srv_default = spawn_host(&default_dir, "DEFAULT_HOST");
        let srv_named = spawn_host(&named_dir, "NAMED_HOST");

        // Configure `NamedPipeReplTransport` with `named_dir` as `--profile`:
        let mut transport = NamedPipeReplTransport::new(named_dir.clone(), |_| {
            panic!("hosts are already running")
        });

        // 1) Omitting `--profile-id` (`None`) routes to `NAMED_HOST` with `profile_id == named_id`.
        let implicit_args = parse(&["--json", "1 + 1"], false).unwrap();
        assert_eq!(implicit_args.profile_id, None);
        let cancel = AtomicBool::new(false);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            run_with_transport(
                &implicit_args,
                "".as_bytes(),
                false,
                &mut transport,
                &cancel,
                &mut out,
                &mut err
            ),
            EXIT_OK
        );
        let implicit_res: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(implicit_res["value"], "NAMED_HOST");
        assert_eq!(implicit_res["profile_id"], named_id);

        // 2) Explicitly passing `--profile-id default` while `--profile` points at `named_dir`
        // MUST route to `DEFAULT_HOST`, never `NAMED_HOST`!
        let explicit_default_args =
            parse(&["--profile-id", "default", "--json", "1 + 1"], false).unwrap();
        assert_eq!(explicit_default_args.profile_id.as_deref(), Some("default"));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            run_with_transport(
                &explicit_default_args,
                "".as_bytes(),
                false,
                &mut transport,
                &cancel,
                &mut out,
                &mut err
            ),
            EXIT_OK
        );
        let explicit_res: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(explicit_res["value"], "DEFAULT_HOST");
        assert_eq!(explicit_res["profile_id"], "default");

        drop(srv_default);
        drop(srv_named);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cancellation_during_initial_unbound_eval_resets_generated_binding_and_forces_next_reset() {
        #[derive(Default)]
        struct CancelOnceHost {
            cancel_next: bool,
            observed_eval_bindings: Vec<(Option<String>, bool)>,
            resets: Vec<(Option<String>, Option<String>)>,
        }

        impl ReplTransport for CancelOnceHost {
            fn eval(&mut self, request: &ReplRequest) -> Result<ReplOutcome, String> {
                self.observed_eval_bindings
                    .push((request.binding_id.clone(), request.reset_context));
                if self.cancel_next {
                    self.cancel_next = false;
                    return Err(profile_control::CANCELLED_MESSAGE.to_owned());
                }
                let binding = request
                    .binding_id
                    .clone()
                    .unwrap_or_else(|| "b_fallback".into());
                Ok(ReplOutcome {
                    ok: true,
                    binding_id: binding,
                    profile_id: request
                        .profile_id
                        .clone()
                        .unwrap_or_else(|| DEFAULT_ID.to_owned()),
                    context_reset: request.reset_context,
                    stdout: String::new(),
                    value: Some(json!(1)),
                    artifacts: Vec::new(),
                    error: None,
                    timed_out: false,
                })
            }

            fn reset(
                &mut self,
                profile_id: Option<&str>,
                binding_id: Option<&str>,
            ) -> Result<bool, String> {
                self.resets
                    .push((profile_id.map(str::to_owned), binding_id.map(str::to_owned)));
                Ok(true)
            }
        }

        let mut host = CancelOnceHost {
            cancel_next: true,
            ..CancelOnceHost::default()
        };
        let mut coord = ReplSessionCoordinator::new(None);
        let err = coord
            .eval_with_binding(&mut host, Some("default"), None, "1 + 1", 5_000, false)
            .unwrap_err();
        assert_eq!(err, profile_control::CANCELLED_MESSAGE);

        // Even though `binding_id` was omitted on the first call, `eval_with_binding` generated
        // a concrete `repl_<uuid>` and MUST have passed `Some(generated_binding)` to `reset`!
        let (first_eval_binding, _) = host.observed_eval_bindings[0].clone();
        let generated = first_eval_binding.expect("concrete generated binding id");
        assert!(generated.starts_with("repl_"));
        assert_eq!(
            host.resets,
            vec![(Some("default".to_owned()), Some(generated))]
        );

        // The subsequent evaluation on the same coordinator MUST force `reset_context == true`.
        let next = coord
            .eval_with_binding(&mut host, Some("default"), None, "2 + 2", 5_000, false)
            .unwrap();
        assert!(next.ok);
        assert!(next.context_reset);
        assert!(host.observed_eval_bindings[1].1);
    }
}
