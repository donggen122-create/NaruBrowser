//! Standalone agent execution and session resume over the DACL-protected profile pipe.

use naru_browser::{
    agent_rt::runtime::MAX_MESSAGE_CHARS,
    profile_control::{self, PipeCommand, PipeRequestError},
    profile_family::{self, Family, DEFAULT_ID},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::VecDeque,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Once,
    },
    thread,
    time::{Duration, Instant},
};
use uuid::{Uuid, Version};

pub const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(300);
pub const MAX_EXEC_TIMEOUT_SECS: u64 = 3_600;
pub const EXIT_OK: u8 = 0;
pub const EXIT_RUNTIME_ERROR: u8 = 1;
pub const EXIT_BAD_ARGS: u8 = 2;
pub const EXIT_TIMEOUT: u8 = 124;
pub const EXIT_CANCELLED: u8 = 130;

const POLL_SLICE: Duration = Duration::from_millis(40);
const BAD_EXEC_ARGS: &str = "exec 명령 인수가 올바르지 않습니다. naru-cli --help를 확인하세요.";
const BAD_PROMPT_TEXT: &str = "프롬프트에는 공백 이외의 텍스트를 256000자 이내로 입력하세요.";

static CTRL_C_FLAG: AtomicBool = AtomicBool::new(false);
static CTRL_C_INIT: Once = Once::new();

#[cfg(windows)]
unsafe extern "system" fn console_ctrl_handler(ctrl_type: u32) -> windows::core::BOOL {
    use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT};
    if matches!(ctrl_type, CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT) {
        CTRL_C_FLAG.store(true, Ordering::Release);
        windows::core::BOOL(1)
    } else {
        windows::core::BOOL(0)
    }
}

pub fn global_cancel_flag() -> &'static AtomicBool {
    CTRL_C_INIT.call_once(|| {
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::System::Console::SetConsoleCtrlHandler(
                Some(console_ctrl_handler),
                true,
            );
        }
    });
    &CTRL_C_FLAG
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecArgs {
    pub profile_id: Option<String>,
    pub session_id: Option<String>,
    pub project_id: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub prompt: ExecPromptSource,
    pub permission_mode: ExecPermissionMode,
    pub timeout: Duration,
    pub stream_jsonl: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub enum ExecPromptSource {
    Inline(String),
    Stdin,
    File(PathBuf),
}

impl std::fmt::Debug for ExecPromptSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Inline(_) => formatter.write_str("Inline(<redacted>)"),
            Self::Stdin => formatter.write_str("Stdin"),
            Self::File(path) => formatter.debug_tuple("File").field(path).finish(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecPermissionMode {
    ReadOnly,
    Guard,
}

impl ExecPermissionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Guard => "guard",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "read-only" => Some(Self::ReadOnly),
            "guard" => Some(Self::Guard),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ExecStreamEvent {
    SessionBound {
        session_id: String,
        turn_id: String,
        resumed: bool,
    },
    Delta {
        seq: u64,
        text: String,
    },
    ToolStatus {
        call_id: String,
        tool: String,
        status: String,
    },
    ApprovalWaiting {
        call_id: String,
        summary: String,
    },
    Completed {
        session_id: String,
        answer: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        usage: Option<Value>,
    },
    Failed {
        code: String,
        message: String,
    },
}

pub trait ExecTransport {
    fn start_or_resume(
        &mut self,
        args: &ExecArgs,
        prompt: &str,
        deadline: Instant,
        cancel_flag: &AtomicBool,
    ) -> Result<ExecHandle, ExecTransportError>;
    fn next_event(
        &mut self,
        handle: &ExecHandle,
        deadline: Instant,
        cancel_flag: &AtomicBool,
    ) -> Result<Option<ExecStreamEvent>, ExecTransportError>;
    fn cancel(&mut self, handle: &ExecHandle) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecHandle {
    pub session_id: String,
    pub run_id: String,
    pub turn_id: String,
    pub resumed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecTransportError {
    Timeout,
    Cancelled,
    Disconnected(String),
    Protocol(String),
}

fn valid_uuid_v4(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|uuid| {
        uuid.get_version() == Some(Version::Random) && uuid.hyphenated().to_string() == id
    })
}

fn valid_provider(provider: &str) -> bool {
    matches!(provider, "openai-codex" | "claude-code")
}

fn valid_model_id(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 128
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn validate_prompt(text: &str) -> Result<String, &'static str> {
    let trimmed = text.trim();
    if trimmed.is_empty() || text.chars().take(MAX_MESSAGE_CHARS + 1).count() > MAX_MESSAGE_CHARS {
        return Err(BAD_PROMPT_TEXT);
    }
    Ok(trimmed.to_owned())
}

pub fn parse(words: &[&str], global_json: bool) -> Result<ExecArgs, &'static str> {
    let mut profile_id = None;
    let mut session_id = None;
    let mut project_id = None;
    let mut provider = None;
    let mut model = None;
    let mut permission_mode = None;
    let mut timeout = None;
    let mut local_json = false;
    let mut prompt: Option<ExecPromptSource> = None;

    let mut rest = words;
    while !rest.is_empty() {
        match rest {
            ["--json", tail @ ..] if !global_json && !local_json => {
                local_json = true;
                rest = tail;
            }
            ["--profile-id", value, tail @ ..] if profile_id.is_none() => {
                if *value != DEFAULT_ID && !profile_family::valid_id(value) {
                    return Err("프로필 ID가 올바르지 않습니다. profiles list에서 ID를 확인하세요.");
                }
                profile_id = Some((*value).to_owned());
                rest = tail;
            }
            ["--session-id", value, tail @ ..] if session_id.is_none() => {
                if !valid_uuid_v4(value) {
                    return Err("세션 ID는 소문자 UUIDv4 형식이어야 합니다.");
                }
                session_id = Some((*value).to_owned());
                rest = tail;
            }
            ["--project" | "--project-id", value, tail @ ..] if project_id.is_none() => {
                if !valid_uuid_v4(value) {
                    return Err("프로젝트 ID가 올바르지 않습니다. projects list에서 ID를 확인하세요.");
                }
                project_id = Some((*value).to_owned());
                rest = tail;
            }
            ["--provider", value, tail @ ..] if provider.is_none() => {
                if !valid_provider(value) {
                    return Err("지원하지 않는 공급자입니다. openai-codex 또는 claude-code를 지정하세요.");
                }
                provider = Some((*value).to_owned());
                rest = tail;
            }
            ["--model", value, tail @ ..] if model.is_none() => {
                if !valid_model_id(value) {
                    return Err("모델 ID 형식이 올바르지 않습니다.");
                }
                model = Some((*value).to_owned());
                rest = tail;
            }
            ["--permission-mode", value, tail @ ..] if permission_mode.is_none() => {
                let Some(parsed) = ExecPermissionMode::parse(value) else {
                    return Err("exec 권한 모드는 read-only 또는 guard만 허용됩니다.");
                };
                permission_mode = Some(parsed);
                rest = tail;
            }
            ["--timeout", secs, tail @ ..] if timeout.is_none() => {
                if secs.is_empty() || !secs.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(BAD_EXEC_ARGS);
                }
                let parsed = secs.parse::<u64>().map_err(|_| BAD_EXEC_ARGS)?;
                if !(1..=MAX_EXEC_TIMEOUT_SECS).contains(&parsed) {
                    return Err("exec 제한 시간은 1초 이상 3600초 이하로 지정하세요.");
                }
                timeout = Some(Duration::from_secs(parsed));
                rest = tail;
            }
            ["--stdin", tail @ ..] if prompt.is_none() => {
                prompt = Some(ExecPromptSource::Stdin);
                rest = tail;
            }
            ["--file", path, tail @ ..] if prompt.is_none() => {
                if path.is_empty() || path.contains('\0') {
                    return Err(BAD_EXEC_ARGS);
                }
                prompt = Some(ExecPromptSource::File(PathBuf::from(path)));
                rest = tail;
            }
            ["--", inline] if prompt.is_none() => {
                prompt = Some(ExecPromptSource::Inline(validate_prompt(inline)?));
                rest = &[];
            }
            [inline, tail @ ..] if !inline.starts_with('-') && prompt.is_none() => {
                prompt = Some(ExecPromptSource::Inline(validate_prompt(inline)?));
                rest = tail;
            }
            _ => return Err(BAD_EXEC_ARGS),
        }
    }

    let Some(prompt) = prompt else {
        return Err(BAD_EXEC_ARGS);
    };

    Ok(ExecArgs {
        profile_id,
        session_id,
        project_id,
        provider,
        model,
        prompt,
        permission_mode: permission_mode.unwrap_or(ExecPermissionMode::ReadOnly),
        timeout: timeout.unwrap_or(DEFAULT_EXEC_TIMEOUT),
        stream_jsonl: global_json || local_json,
    })
}

pub fn load_prompt_source(source: &ExecPromptSource, stdin: impl Read) -> Result<String, String> {
    let max_bytes = MAX_MESSAGE_CHARS * 4 + 3;
    match source {
        ExecPromptSource::Inline(text) => validate_prompt(text).map_err(str::to_owned),
        ExecPromptSource::Stdin => read_bounded_utf8(stdin, max_bytes, "표준 입력"),
        ExecPromptSource::File(path) => {
            let meta = fs::symlink_metadata(path)
                .map_err(|_| "프롬프트 파일을 열 수 없습니다.".to_owned())?;
            if !meta.file_type().is_file() || meta.file_type().is_symlink() {
                return Err("프롬프트 파일은 일반 파일이어야 합니다.".into());
            }
            let file = fs::File::open(path).map_err(|_| "프롬프트 파일을 열 수 없습니다.")?;
            read_bounded_utf8(file, max_bytes, "프롬프트 파일")
        }
    }
}

fn read_bounded_utf8(input: impl Read, max_bytes: usize, label: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    input
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| format!("{label}을 읽을 수 없습니다."))?;
    if bytes.len() > max_bytes {
        return Err(BAD_PROMPT_TEXT.into());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| format!("{label}은 UTF-8 형식이어야 합니다."))?;
    validate_prompt(text.strip_prefix('\u{feff}').unwrap_or(text)).map_err(str::to_owned)
}

pub(super) fn sanitize_terminal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for csi in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&csi) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(osc) = chars.next() {
                        if osc == '\x07' {
                            break;
                        }
                        if osc == '\x1b' && chars.peek().copied() == Some('\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if matches!(ch, '\n' | '\t') || !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

fn write_ndjson_event(output: &mut impl Write, event: &ExecStreamEvent) -> Result<(), String> {
    let line = serde_json::to_string(event).map_err(|_| "스트림 이벤트를 직렬화할 수 없습니다.")?;
    writeln!(output, "{line}")
        .and_then(|()| output.flush())
        .map_err(|_| "명령 출력을 기록할 수 없습니다.".to_owned())
}

pub fn run_with_transport(
    args: &ExecArgs,
    stdin: impl Read,
    transport: &mut impl ExecTransport,
    cancel_flag: &AtomicBool,
    output: &mut impl Write,
    errors: &mut impl Write,
) -> u8 {
    if cancel_flag.load(Ordering::Acquire) {
        let _ = writeln!(errors, "naru-cli: 사용자 요청으로 실행이 취소되었습니다.");
        return EXIT_CANCELLED;
    }

    let prompt = match load_prompt_source(&args.prompt, stdin) {
        Ok(prompt) => prompt,
        Err(err) => {
            if cancel_flag.load(Ordering::Acquire) {
                let _ = writeln!(errors, "naru-cli: 사용자 요청으로 실행이 취소되었습니다.");
                return EXIT_CANCELLED;
            }
            let _ = writeln!(errors, "naru-cli: {err}");
            return EXIT_BAD_ARGS;
        }
    };

    if cancel_flag.load(Ordering::Acquire) {
        let _ = writeln!(errors, "naru-cli: 사용자 요청으로 실행이 취소되었습니다.");
        return EXIT_CANCELLED;
    }

    let deadline = Instant::now() + args.timeout;
    let handle = match transport.start_or_resume(args, &prompt, deadline, cancel_flag) {
        Ok(handle) => handle,
        Err(ExecTransportError::Cancelled) => {
            if args.stream_jsonl {
                let _ = write_ndjson_event(
                    output,
                    &ExecStreamEvent::Failed {
                        code: "cancelled".into(),
                        message: "사용자 중단 신호(SIGINT/Ctrl+C)로 실행을 취소했습니다.".into(),
                    },
                );
            }
            let _ = writeln!(errors, "naru-cli: 실행이 취소되었습니다.");
            return EXIT_CANCELLED;
        }
        Err(ExecTransportError::Timeout) => {
            if args.stream_jsonl {
                let _ = write_ndjson_event(
                    output,
                    &ExecStreamEvent::Failed {
                        code: "timeout".into(),
                        message: "제한 시간 안에 실행 시작 응답을 받지 못했습니다.".into(),
                    },
                );
            }
            let _ = writeln!(errors, "naru-cli: 제한 시간 안에 실행이 시작되지 않았습니다.");
            return EXIT_TIMEOUT;
        }
        Err(ExecTransportError::Disconnected(err) | ExecTransportError::Protocol(err)) => {
            if args.stream_jsonl {
                let _ = write_ndjson_event(
                    output,
                    &ExecStreamEvent::Failed {
                        code: "start_failed".into(),
                        message: err.clone(),
                    },
                );
            }
            let _ = writeln!(errors, "naru-cli: {err}");
            return EXIT_RUNTIME_ERROR;
        }
    };

    if args.stream_jsonl {
        let bound = ExecStreamEvent::SessionBound {
            session_id: handle.session_id.clone(),
            turn_id: handle.turn_id.clone(),
            resumed: handle.resumed,
        };
        if let Err(err) = write_ndjson_event(output, &bound) {
            let _ = transport.cancel(&handle);
            let _ = writeln!(errors, "naru-cli: {err}");
            return EXIT_RUNTIME_ERROR;
        }
    }

    let mut saw_delta = false;

    loop {
        if cancel_flag.load(Ordering::Acquire) {
            let _ = transport.cancel(&handle);
            if args.stream_jsonl {
                let _ = write_ndjson_event(
                    output,
                    &ExecStreamEvent::Failed {
                        code: "cancelled".into(),
                        message: "사용자 중단 신호(SIGINT/Ctrl+C)로 실행을 취소했습니다.".into(),
                    },
                );
            }
            let _ = writeln!(errors, "naru-cli: 실행이 취소되었습니다.");
            return EXIT_CANCELLED;
        }

        let now = Instant::now();
        if now >= deadline {
            let _ = transport.cancel(&handle);
            if args.stream_jsonl {
                let _ = write_ndjson_event(
                    output,
                    &ExecStreamEvent::Failed {
                        code: "timeout".into(),
                        message: "제한 시간 안에 실행이 완료되지 않았습니다.".into(),
                    },
                );
            }
            let _ = writeln!(errors, "naru-cli: 제한 시간 안에 실행이 완료되지 않았습니다.");
            return EXIT_TIMEOUT;
        }

        let step_deadline = deadline.min(now + POLL_SLICE);
        match transport.next_event(&handle, step_deadline, cancel_flag) {
            Ok(Some(event)) => match &event {
                ExecStreamEvent::SessionBound { .. } => {
                    // Already emitted deterministically at binding time when `stream_jsonl` is set.
                }
                ExecStreamEvent::Delta { text, .. } => {
                    if args.stream_jsonl {
                        if let Err(err) = write_ndjson_event(output, &event) {
                            let _ = transport.cancel(&handle);
                            let _ = writeln!(errors, "naru-cli: {err}");
                            return EXIT_RUNTIME_ERROR;
                        }
                    } else if !text.is_empty() {
                        saw_delta = true;
                        let clean = sanitize_terminal(text);
                        if write!(output, "{clean}").and_then(|()| output.flush()).is_err() {
                            let _ = transport.cancel(&handle);
                            let _ = writeln!(errors, "naru-cli: 명령 출력을 기록할 수 없습니다.");
                            return EXIT_RUNTIME_ERROR;
                        }
                    }
                }
                ExecStreamEvent::ToolStatus { .. } | ExecStreamEvent::ApprovalWaiting { .. } => {
                    if args.stream_jsonl {
                        if let Err(err) = write_ndjson_event(output, &event) {
                            let _ = transport.cancel(&handle);
                            let _ = writeln!(errors, "naru-cli: {err}");
                            return EXIT_RUNTIME_ERROR;
                        }
                    }
                }
                ExecStreamEvent::Completed { answer, .. } => {
                    if args.stream_jsonl {
                        if let Err(err) = write_ndjson_event(output, &event) {
                            let _ = writeln!(errors, "naru-cli: {err}");
                            return EXIT_RUNTIME_ERROR;
                        }
                    } else if saw_delta {
                        if writeln!(output).and_then(|()| output.flush()).is_err() {
                            let _ = writeln!(errors, "naru-cli: 명령 출력을 기록할 수 없습니다.");
                            return EXIT_RUNTIME_ERROR;
                        }
                    } else if !answer.is_empty()
                        && writeln!(output, "{}", sanitize_terminal(answer))
                            .and_then(|()| output.flush())
                            .is_err()
                    {
                        let _ = writeln!(errors, "naru-cli: 명령 출력을 기록할 수 없습니다.");
                        return EXIT_RUNTIME_ERROR;
                    }
                    return EXIT_OK;
                }
                ExecStreamEvent::Failed { message, .. } => {
                    if args.stream_jsonl {
                        let _ = write_ndjson_event(output, &event);
                    }
                    let _ = writeln!(errors, "naru-cli: {message}");
                    return EXIT_RUNTIME_ERROR;
                }
            },
            Ok(None) => {
                let msg = "완료 응답 없이 실행 스트림이 종료되었습니다.";
                if args.stream_jsonl {
                    let _ = write_ndjson_event(
                        output,
                        &ExecStreamEvent::Failed {
                            code: "incomplete_stream".into(),
                            message: msg.into(),
                        },
                    );
                }
                let _ = writeln!(errors, "naru-cli: {msg}");
                return EXIT_RUNTIME_ERROR;
            }
            Err(ExecTransportError::Cancelled) => {
                let _ = transport.cancel(&handle);
                if args.stream_jsonl {
                    let _ = write_ndjson_event(
                        output,
                        &ExecStreamEvent::Failed {
                            code: "cancelled".into(),
                            message: "사용자 중단 신호(SIGINT/Ctrl+C)로 실행을 취소했습니다.".into(),
                        },
                    );
                }
                let _ = writeln!(errors, "naru-cli: 실행이 취소되었습니다.");
                return EXIT_CANCELLED;
            }
            Err(ExecTransportError::Timeout) => {
                if Instant::now() >= deadline {
                    let _ = transport.cancel(&handle);
                    if args.stream_jsonl {
                        let _ = write_ndjson_event(
                            output,
                            &ExecStreamEvent::Failed {
                                code: "timeout".into(),
                                message: "제한 시간 안에 실행이 완료되지 않았습니다.".into(),
                            },
                        );
                    }
                    let _ = writeln!(errors, "naru-cli: 제한 시간 안에 실행이 완료되지 않았습니다.");
                    return EXIT_TIMEOUT;
                }
            }
            Err(ExecTransportError::Disconnected(msg) | ExecTransportError::Protocol(msg)) => {
                if args.stream_jsonl {
                    let _ = write_ndjson_event(
                        output,
                        &ExecStreamEvent::Failed {
                            code: "pipe_disconnected".into(),
                            message: msg.clone(),
                        },
                    );
                }
                let _ = writeln!(errors, "naru-cli: {msg}");
                return EXIT_RUNTIME_ERROR;
            }
        }
    }
}

pub struct NamedPipeExecTransport<F> {
    source: naru_browser::ai_workspace::ExecSource,
    target_profile: PathBuf,
    wake_host: F,
    after_seq: u64,
    buffered: VecDeque<ExecStreamEvent>,
    stream_done: bool,
}

impl<F> NamedPipeExecTransport<F>
where
    F: FnMut(&Path) -> Result<(), String>,
{
    pub fn new(
        base_profile: &Path,
        profile_id: Option<&str>,
        wake_host: F,
    ) -> Result<Self, String> {
        Self::with_source(
            base_profile,
            profile_id,
            naru_browser::ai_workspace::ExecSource::Cli,
            wake_host,
        )
    }

    pub(super) fn with_source(
        base_profile: &Path,
        profile_id: Option<&str>,
        source: naru_browser::ai_workspace::ExecSource,
        wake_host: F,
    ) -> Result<Self, String> {
        let (_, target_profile) = resolve_effective_profile(base_profile, profile_id)?;
        Ok(Self {
            source,
            target_profile,
            wake_host,
            after_seq: 0,
            buffered: VecDeque::new(),
            stream_done: false,
        })
    }
}

pub(super) fn resolve_effective_profile(
    base_profile: &Path,
    profile_id: Option<&str>,
) -> Result<(String, PathBuf), String> {
    Family::of(base_profile)?.member_for_read(profile_id)
}

impl<F> ExecTransport for NamedPipeExecTransport<F>
where
    F: FnMut(&Path) -> Result<(), String>,
{
    fn start_or_resume(
        &mut self,
        args: &ExecArgs,
        prompt: &str,
        deadline: Instant,
        cancel_flag: &AtomicBool,
    ) -> Result<ExecHandle, ExecTransportError> {
        let target_id = args
            .session_id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().hyphenated().to_string());
        let command = PipeCommand::ExecStart {
            source: self.source,
            session_id: args.session_id.clone(),
            project_id: args.project_id.clone(),
            provider: args.provider.clone(),
            model: args.model.clone(),
            prompt: prompt.to_owned(),
            permission_mode: args.permission_mode.as_str().into(),
        };
        let profile_dir = self.target_profile.clone();
        let reply = profile_control::request_exec_start_with_deadline(
            &profile_dir,
            &target_id,
            command,
            deadline,
            Some(cancel_flag),
            || (self.wake_host)(&profile_dir),
        )
        .map_err(|error| match error {
            PipeRequestError::Timeout => ExecTransportError::Timeout,
            PipeRequestError::Cancelled => ExecTransportError::Cancelled,
            PipeRequestError::Disconnected(msg) | PipeRequestError::Rejected(msg) => {
                ExecTransportError::Disconnected(msg)
            }
            PipeRequestError::Protocol(msg) => ExecTransportError::Protocol(msg),
        })?;
        self.after_seq = 0;
        self.buffered.clear();
        self.stream_done = false;
        Ok(ExecHandle {
            session_id: reply.session_id,
            run_id: reply.run_id,
            turn_id: reply.turn_id,
            resumed: reply.resumed,
        })
    }

    fn next_event(
        &mut self,
        handle: &ExecHandle,
        deadline: Instant,
        cancel_flag: &AtomicBool,
    ) -> Result<Option<ExecStreamEvent>, ExecTransportError> {
        if let Some(next) = self.buffered.pop_front() {
            return Ok(Some(next));
        }
        if self.stream_done {
            return Ok(None);
        }
        let polled = match profile_control::request_exec_poll_interruptible(
            &self.target_profile,
            &handle.session_id,
            &handle.run_id,
            self.after_seq,
            deadline,
            Some(cancel_flag),
        ) {
            Ok(polled) => polled,
            Err(PipeRequestError::Timeout) => return Err(ExecTransportError::Timeout),
            Err(PipeRequestError::Cancelled) => return Err(ExecTransportError::Cancelled),
            Err(PipeRequestError::Rejected(msg)) if msg == profile_control::BUSY_MESSAGE => {
                let sleep_for = deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(20));
                if !sleep_for.is_zero() {
                    thread::sleep(sleep_for);
                }
                return Err(ExecTransportError::Timeout);
            }
            Err(PipeRequestError::Disconnected(msg) | PipeRequestError::Rejected(msg)) => {
                return Err(ExecTransportError::Disconnected(msg));
            }
            Err(PipeRequestError::Protocol(msg)) => {
                return Err(ExecTransportError::Protocol(msg));
            }
        };

        for raw_event in polled.events {
            if let Some(seq) = raw_event.get("seq").and_then(Value::as_u64) {
                self.after_seq = self.after_seq.max(seq);
            }
            let event: ExecStreamEvent = serde_json::from_value(raw_event).map_err(|_| {
                ExecTransportError::Protocol("호스트에서 알 수 없는 스트림 이벤트 형식을 보냈습니다.".into())
            })?;
            self.buffered.push_back(event);
        }
        self.stream_done = polled.done;

        if let Some(next) = self.buffered.pop_front() {
            return Ok(Some(next));
        }
        if self.stream_done {
            return Ok(None);
        }
        let sleep_for = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(20));
        if !sleep_for.is_zero() {
            thread::sleep(sleep_for);
        }
        Err(ExecTransportError::Timeout)
    }

    fn cancel(&mut self, handle: &ExecHandle) -> Result<(), String> {
        profile_control::request_exec_cancel(
            &self.target_profile,
            &handle.session_id,
            Some(&handle.run_id),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use naru_browser::profile_control::{ExecPollReply, ExecStartReply, PipeReply};
    use serde_json::json;
    use std::io;

    const SESSION_ID: &str = "12345678-1234-4abc-8def-1234567890ab";
    const PROJECT_ID: &str = "abcdef01-2345-4abc-8def-1234567890ab";

    struct FakeExecTransport {
        events: VecDeque<Result<Option<ExecStreamEvent>, ExecTransportError>>,
        cancelled: usize,
        resumed_flag: bool,
        delay_per_poll: Duration,
    }

    impl FakeExecTransport {
        fn new(events: Vec<Result<Option<ExecStreamEvent>, ExecTransportError>>) -> Self {
            Self {
                events: events.into(),
                cancelled: 0,
                resumed_flag: false,
                delay_per_poll: Duration::ZERO,
            }
        }
    }

    impl ExecTransport for FakeExecTransport {
        fn start_or_resume(
            &mut self,
            args: &ExecArgs,
            _prompt: &str,
            _deadline: Instant,
            _cancel_flag: &AtomicBool,
        ) -> Result<ExecHandle, ExecTransportError> {
            let resumed = args.session_id.is_some() || self.resumed_flag;
            Ok(ExecHandle {
                session_id: args
                    .session_id
                    .clone()
                    .unwrap_or_else(|| SESSION_ID.to_owned()),
                run_id: "run_1".into(),
                turn_id: "turn_1".into(),
                resumed,
            })
        }

        fn next_event(
            &mut self,
            _handle: &ExecHandle,
            _deadline: Instant,
            _cancel_flag: &AtomicBool,
        ) -> Result<Option<ExecStreamEvent>, ExecTransportError> {
            if !self.delay_per_poll.is_zero() {
                thread::sleep(self.delay_per_poll);
            }
            self.events.pop_front().unwrap_or(Ok(None))
        }

        fn cancel(&mut self, _handle: &ExecHandle) -> Result<(), String> {
            self.cancelled += 1;
            Ok(())
        }
    }

    #[test]
    fn parses_exec_flags_and_blocks_full_access_or_malformed_ids() {
        let parsed = parse(
            &[
                "--session-id",
                SESSION_ID,
                "--project",
                PROJECT_ID,
                "--provider",
                "claude-code",
                "--model",
                "claude-sonnet-4-6",
                "--permission-mode",
                "guard",
                "--timeout",
                "90",
                "--json",
                "안녕 세계",
            ],
            false,
        )
        .unwrap();
        assert_eq!(parsed.session_id.as_deref(), Some(SESSION_ID));
        assert_eq!(parsed.project_id.as_deref(), Some(PROJECT_ID));
        assert_eq!(parsed.permission_mode, ExecPermissionMode::Guard);
        assert_eq!(parsed.timeout, Duration::from_secs(90));
        assert!(parsed.stream_jsonl);
        assert!(!format!("{parsed:?}").contains("안녕 세계"));

        for bad in [
            &[][..],
            &["--permission-mode", "full-access", "질문"],
            &["--permission-mode", "bypass", "질문"],
            &["--provider", "unknown-llm", "질문"],
            &["--session-id", "NOT-A-UUID", "질문"],
            &["--timeout", "0", "질문"],
            &["--timeout", "3601", "질문"],
            &["--stdin", "중복 프롬프트"],
            &["   "],
        ] {
            assert!(parse(bad, false).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn streams_ndjson_events_and_supports_session_resume_over_named_pipe() {
        let profile = std::env::temp_dir().join(format!("naru-exec-pipe-{}", Uuid::new_v4()));
        fs::create_dir(&profile).unwrap();

        let server = profile_control::serve_with_dev(
            &profile,
            |_, _| Ok(()),
            |cmd, id| match cmd {
                PipeCommand::ExecStart {
                    source, session_id, prompt, ..
                } => {
                    assert_eq!(source, naru_browser::ai_workspace::ExecSource::Cli);
                    assert_eq!(prompt, "이어서 요약해 줘");
                    Ok(PipeReply::ExecStarted(ExecStartReply {
                        session_id: session_id.clone().unwrap_or_else(|| id.to_owned()),
                        run_id: "run_resume".into(),
                        turn_id: "turn_2".into(),
                        resumed: session_id.is_some(),
                    }))
                }
                PipeCommand::ExecPoll { after_seq, .. } => {
                    if after_seq == 0 {
                        Ok(PipeReply::ExecPolled(ExecPollReply {
                            events: vec![
                                json!({"event":"delta","seq":1,"text":"첫 문장 "}),
                                json!({"event":"tool_status","call_id":"c1","tool":"read_file","status":"completed"}),
                            ],
                            done: false,
                        }))
                    } else {
                        Ok(PipeReply::ExecPolled(ExecPollReply {
                            events: vec![
                                json!({"event":"delta","seq":2,"text":"끝."}),
                                json!({"event":"completed","session_id":SESSION_ID,"answer":"첫 문장 끝."}),
                            ],
                            done: true,
                        }))
                    }
                }
                _ => Err("unexpected command".into()),
            },
        )
        .unwrap();

        let args = parse(
            &["--session-id", SESSION_ID, "--json", "이어서 요약해 줘"],
            false,
        )
        .unwrap();
        let mut transport =
            NamedPipeExecTransport::new(&profile, None, |_| panic!("server is up")).unwrap();
        let cancel = AtomicBool::new(false);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let exit = run_with_transport(&args, io::empty(), &mut transport, &cancel, &mut out, &mut err);
        assert_eq!(exit, EXIT_OK, "{}", String::from_utf8_lossy(&err));
        assert!(err.is_empty());

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0]["event"], "session_bound");
        assert_eq!(lines[0]["resumed"], true);
        assert_eq!(lines[1]["event"], "delta");
        assert_eq!(lines[2]["event"], "tool_status");
        assert_eq!(lines[4]["event"], "completed");
        assert_eq!(lines[4]["answer"], "첫 문장 끝.");

        drop(server);
        fs::remove_dir_all(&profile).unwrap();
    }

    #[test]
    fn enforces_exit_codes_for_ctrl_c_cancel_timeout_and_pipe_disconnect() {
        // 1) Ctrl+C cancellation -> cancels over transport and returns 130
        let args = parse(&["--json", "작업 시작"], false).unwrap();
        let cancel = AtomicBool::new(false);
        let mut transport = FakeExecTransport::new(vec![
            Ok(Some(ExecStreamEvent::Delta {
                seq: 1,
                text: "진행 중".into(),
            })),
            Err(ExecTransportError::Timeout),
        ]);
        cancel.store(true, Ordering::Release);
        // If already cancelled before start, returns 130 immediately.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            run_with_transport(&args, io::empty(), &mut transport, &cancel, &mut out, &mut err),
            EXIT_CANCELLED
        );

        // Cancel mid-stream -> calls `transport.cancel()` and returns 130.
        struct CancelAfterFirstDelta<'a>(&'a AtomicBool, usize);
        impl ExecTransport for CancelAfterFirstDelta<'_> {
            fn start_or_resume(
                &mut self,
                _: &ExecArgs,
                _: &str,
                _: Instant,
                _: &AtomicBool,
            ) -> Result<ExecHandle, ExecTransportError> {
                Ok(ExecHandle {
                    session_id: SESSION_ID.into(),
                    run_id: "r1".into(),
                    turn_id: "t1".into(),
                    resumed: false,
                })
            }
            fn next_event(
                &mut self,
                _: &ExecHandle,
                _: Instant,
                _: &AtomicBool,
            ) -> Result<Option<ExecStreamEvent>, ExecTransportError> {
                self.0.store(true, Ordering::Release);
                Ok(Some(ExecStreamEvent::Delta {
                    seq: 1,
                    text: "반쪽".into(),
                }))
            }
            fn cancel(&mut self, _: &ExecHandle) -> Result<(), String> {
                self.1 += 1;
                Ok(())
            }
        }
        let mid_cancel = AtomicBool::new(false);
        let mut mid_transport = CancelAfterFirstDelta(&mid_cancel, 0);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_with_transport(
            &args,
            io::empty(),
            &mut mid_transport,
            &mid_cancel,
            &mut out,
            &mut err,
        );
        assert_eq!(code, EXIT_CANCELLED);
        assert_eq!(mid_transport.1, 1);

        // 2) Timeout -> calls `transport.cancel()` and returns 124.
        let mut timeout_args = parse(&["지연 작업"], false).unwrap();
        timeout_args.timeout = Duration::from_millis(30);
        let mut slow_transport = FakeExecTransport::new(vec![
            Err(ExecTransportError::Timeout),
            Err(ExecTransportError::Timeout),
            Err(ExecTransportError::Timeout),
        ]);
        slow_transport.delay_per_poll = Duration::from_millis(20);
        let never_cancel = AtomicBool::new(false);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            run_with_transport(
                &timeout_args,
                io::empty(),
                &mut slow_transport,
                &never_cancel,
                &mut out,
                &mut err
            ),
            EXIT_TIMEOUT
        );
        assert_eq!(slow_transport.cancelled, 1);

        // 3) Pipe disconnection -> returns 1.
        let mut broken_transport = FakeExecTransport::new(vec![Err(
            ExecTransportError::Disconnected("호스트 파이프 종료".into()),
        )]);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            run_with_transport(
                &args,
                io::empty(),
                &mut broken_transport,
                &never_cancel,
                &mut out,
                &mut err
            ),
            EXIT_RUNTIME_ERROR
        );
    }

    #[test]
    fn unsequenced_tool_status_events_never_skip_subsequent_deltas_and_start_timeout_exits_124() {
        let profile = std::env::temp_dir().join(format!("naru-exec-seq-{}", Uuid::new_v4()));
        fs::create_dir(&profile).unwrap();

        let poll_round = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let poll_round_srv = std::sync::Arc::clone(&poll_round);

        let server = profile_control::serve_with_dev(
            &profile,
            |_, _| Ok(()),
            move |cmd, id| match cmd {
                PipeCommand::ExecStart { session_id, .. } => Ok(PipeReply::ExecStarted(
                    ExecStartReply {
                        session_id: session_id.unwrap_or_else(|| id.to_owned()),
                        run_id: "run_seq".into(),
                        turn_id: "turn_seq".into(),
                        resumed: false,
                    },
                )),
                PipeCommand::ExecPoll { after_seq, .. } => {
                    let round = poll_round_srv.fetch_add(1, Ordering::AcqRel);
                    if round == 0 {
                        assert_eq!(after_seq, 0);
                        Ok(PipeReply::ExecPolled(ExecPollReply {
                            events: vec![
                                json!({"event":"delta","seq":1,"text":"A"}),
                                json!({"event":"tool_status","call_id":"c1","tool":"read_file","status":"running"}),
                                json!({"event":"tool_status","call_id":"c1","tool":"read_file","status":"completed"}),
                            ],
                            done: false,
                        }))
                    } else {
                        // A strict `seq > after_seq` host only emits `seq: 2` if `after_seq == 1`.
                        let mut events = Vec::new();
                        if 2 > after_seq {
                            events.push(json!({"event":"delta","seq":2,"text":"B"}));
                        }
                        if 3 > after_seq {
                            events.push(json!({"event":"delta","seq":3,"text":"C"}));
                        }
                        events.push(json!({
                            "event": "completed",
                            "session_id": SESSION_ID,
                            "answer": ""
                        }));
                        Ok(PipeReply::ExecPolled(ExecPollReply { events, done: true }))
                    }
                }
                _ => Err("unexpected".into()),
            },
        )
        .unwrap();

        let args = parse(&["순서 검증"], false).unwrap();
        let mut transport =
            NamedPipeExecTransport::new(&profile, None, |_| panic!("server up")).unwrap();
        let cancel = AtomicBool::new(false);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_with_transport(&args, io::empty(), &mut transport, &cancel, &mut out, &mut err);
        assert_eq!(code, EXIT_OK, "{}", String::from_utf8_lossy(&err));
        assert_eq!(String::from_utf8(out).unwrap(), "ABC\n");

        // Startup timeout returns EXIT_TIMEOUT (124) rather than hanging for 20s STARTUP_WAIT.
        drop(server);
        let mut quick_timeout_args = parse(&["기동 지연"], false).unwrap();
        quick_timeout_args.timeout = Duration::from_millis(60);
        let mut missing_transport =
            NamedPipeExecTransport::new(&profile, None, |_| Ok(())).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_with_transport(
            &quick_timeout_args,
            io::empty(),
            &mut missing_transport,
            &cancel,
            &mut out,
            &mut err,
        );
        assert_eq!(code, EXIT_TIMEOUT);

        fs::remove_dir_all(&profile).unwrap();
    }
}
