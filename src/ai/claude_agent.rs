//! Windows-only transport for the isolated Claude browser MCP companion.
//!
//! This module never opens a profile, invokes a shell, or logs argv, environment,
//! protocol frames, or credentials. The caller owns CLI policy and the credential
//! lease, and MUST finish `shutdown` before releasing that lease.

use super::Cancel;
use crate::{
    agent_contract::{RunKey, ToolRequest, ToolResult, WALL_TIME_LIMIT},
    agent_mcp::{
        ClaudeToolReceipts, McpAction, McpFault, McpSession, ToolSet, MAX_MCP_INPUT, MAX_MCP_OUTPUT,
    },
    agent_timing::{tool_reply_timeout, RunTiming},
};
use serde_json::value::RawValue;
use std::{
    cmp::Ordering as CmpOrdering,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Write},
    mem::size_of,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    core::{BOOL, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            LocalFree, SetHandleInformation, ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF,
            ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED,
            ERROR_SUCCESS, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT, HLOCAL, WAIT_OBJECT_0,
            WAIT_TIMEOUT,
        },
        Globalization::{CompareStringOrdinal, CSTR_EQUAL, CSTR_LESS_THAN},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
            },
            Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG},
            EqualSid, GetAce, GetSecurityDescriptorControl, GetTokenInformation, IsWellKnownSid,
            TokenLogonSid, TokenOwner, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION,
            OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
            SE_DACL_PROTECTED, TOKEN_GROUPS, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER,
        },
        Storage::FileSystem::{
            CreateDirectoryW, CreateFileW, GetFileType, ReadFile, WriteFile, FILE_ALL_ACCESS,
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES,
            FILE_READ_DATA, FILE_SHARE_MODE, FILE_TYPE_PIPE, FILE_WRITE_DATA, OPEN_EXISTING,
            PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, SYNCHRONIZE,
        },
        System::{
            Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
            JobObjects::{
                CreateJobObjectW, IsProcessInJob, JobObjectBasicAccountingInformation,
                JobObjectExtendedLimitInformation, QueryInformationJobObject,
                SetInformationJobObject, TerminateJobObject,
                JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            },
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, CreatePipe, GetNamedPipeClientProcessId,
                GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_TYPE_BYTE, PIPE_WAIT,
            },
            Threading::{
                CreateEventW, CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess,
                GetCurrentProcessId, GetExitCodeProcess, InitializeProcThreadAttributeList,
                OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, ResetEvent,
                UpdateProcThreadAttribute, WaitForSingleObject, CREATE_NO_WINDOW,
                CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
                LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
                STARTF_USESTDHANDLES, STARTUPINFOEXW,
            },
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        },
    },
};

const POLL: Duration = Duration::from_millis(10);
const START_TIMEOUT: Duration = Duration::from_secs(30);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(30);
const PIPE_PREFIX: &str = r"\\.\pipe\NaruBrowser.Mcp.";
const TOKEN_ENV: &str = "NARU_MCP_TOKEN";
const HELLO: &[u8; 8] = b"NARUMCP1";
const ACK: &[u8; 8] = b"NARUOK01";
const CLIENT_ACCESS: u32 =
    FILE_READ_DATA.0 | FILE_WRITE_DATA.0 | FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0;

/// Enqueue a validated request and return its result receiver without waiting.
/// The liveness flag is cleared when the original MCP request is resolved or lost.
pub(crate) type ScopedToolSubmit =
    Box<dyn Fn(ToolRequest, Arc<AtomicBool>) -> Receiver<ToolResult> + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BridgeHealth {
    Starting,
    Ready,
    PeerClosed,
}

/// Deliberately contains no operating-system error text or caller-supplied data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BridgeFailure {
    Cancelled,
    Deadline,
    StartupTimeout,
    HelperUnavailable,
    Security,
    Pipe,
    PeerIdentity,
    Handshake,
    Frame,
    IoTimeout,
    Protocol,
    EffectUnknown,
    PeerCancelled,
    HostDisconnected,
    HostTimeout,
    PeerClosedEarly,
    PeerCloseTimeout,
    Spawn,
    AlreadySpawned,
    Worker,
    Cleanup,
}

impl std::fmt::Display for BridgeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "브라우저 조사 요청이 취소되었습니다.",
            Self::Deadline => "브라우저 조사 실행 기한을 넘었습니다.",
            Self::StartupTimeout => "Claude 브라우저 연결 시작 기한을 넘었습니다.",
            Self::HelperUnavailable => "나루 브라우저 연결 실행 파일을 확인하지 못했습니다.",
            Self::Security | Self::PeerIdentity | Self::Handshake => {
                "Claude 브라우저 연결의 실행 권한을 확인하지 못했습니다."
            }
            Self::Frame | Self::Protocol => "Claude 브라우저 연결 응답 형식이 올바르지 않습니다.",
            Self::EffectUnknown => "브라우저 동작의 효과를 확인할 수 없어 실행을 중단했습니다.",
            Self::IoTimeout => "Claude 브라우저 연결의 입출력이 멈췄습니다.",
            Self::HostDisconnected | Self::HostTimeout => {
                "브라우저 도구 실행 결과를 기한 내 받지 못했습니다."
            }
            Self::PeerCancelled => "Claude가 브라우저 도구 호출을 취소했습니다.",
            Self::PeerClosedEarly | Self::PeerCloseTimeout => {
                "Claude 브라우저 연결이 응답을 완료하기 전에 종료되었습니다."
            }
            Self::Spawn | Self::AlreadySpawned => "격리된 Claude 실행을 시작하지 못했습니다.",
            Self::Cleanup => "Claude 실행 프로세스의 종료를 확인하지 못했습니다.",
            Self::Pipe | Self::Worker => "Claude 브라우저 연결을 유지하지 못했습니다.",
        })
    }
}

impl std::error::Error for BridgeFailure {}

struct Handle(OwnedHandle);
impl Handle {
    unsafe fn from_win(handle: HANDLE) -> Result<Self, BridgeFailure> {
        if handle.is_invalid() {
            return Err(BridgeFailure::Security);
        }
        Ok(Self(OwnedHandle::from_raw_handle(handle.0)))
    }
    fn raw(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }
    fn into_file(self) -> File {
        File::from(self.0)
    }
}

struct Secret([u8; 32]);
impl Secret {
    fn generate() -> Result<Self, BridgeFailure> {
        let mut value = Self([0; 32]);
        unsafe {
            BCryptGenRandom(None, &mut value.0, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
                .ok()
                .map_err(|_| BridgeFailure::Security)?;
        }
        Ok(value)
    }
    fn hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut text = String::with_capacity(64);
        for byte in self.0 {
            text.push(HEX[(byte >> 4) as usize] as char);
            text.push(HEX[(byte & 15) as usize] as char);
        }
        text
    }
    fn matches(&self, candidate: &[u8]) -> bool {
        if candidate.len() != self.0.len() {
            return false;
        }
        let difference = self
            .0
            .iter()
            .zip(candidate)
            .fold(0u8, |difference, (a, b)| difference | (a ^ b));
        difference == 0
    }
}
impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // Do not allow dead-store elimination of capability cleanup.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

#[derive(Default)]
struct State {
    cli: Option<Arc<Handle>>,
    cli_exited_at: Option<Instant>,
    cli_allowed: bool,
    discovered: bool,
    ready: bool,
    peer_closed: Option<Instant>,
    failure: Option<BridgeFailure>,
    receipts: ClaudeToolReceipts,
}
struct Control {
    state: Mutex<State>,
    stop: AtomicBool,
    cancel: Arc<Cancel>,
    start_deadline: Instant,
    wall_deadline: Instant,
    timing: Arc<RunTiming>,
    approve_reads: bool,
}
impl Control {
    fn fail(&self, reason: BridgeFailure) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.cli_allowed = false;
        state.failure.get_or_insert(reason);
    }
    fn check(&self) -> Result<(), BridgeFailure> {
        if self.stop.load(Ordering::Acquire) || self.cancel.cancelled() {
            return Err(BridgeFailure::Cancelled);
        }
        let state = self.state.lock().map_err(|_| BridgeFailure::Worker)?;
        if let Some(reason) = state.failure {
            return Err(reason);
        }
        let now = Instant::now();
        if now >= self.wall_deadline || self.timing.check(now).is_err() {
            return Err(BridgeFailure::Deadline);
        }
        if !state.ready && now >= self.start_deadline {
            return Err(BridgeFailure::StartupTimeout);
        }
        if state
            .peer_closed
            .is_some_and(|at| now.duration_since(at) >= IO_TIMEOUT)
            || state
                .cli_exited_at
                .is_some_and(|at| now.duration_since(at) >= IO_TIMEOUT)
        {
            return Err(BridgeFailure::PeerCloseTimeout);
        }
        Ok(())
    }
    fn discovered(&self) -> Result<(), BridgeFailure> {
        let mut state = self.state.lock().map_err(|_| BridgeFailure::Worker)?;
        state.discovered = true;
        state.ready |= state.cli_allowed && state.failure.is_none() && state.peer_closed.is_none();
        Ok(())
    }
    fn dispatch_tool(
        &self,
        tool: &mut PendingTool,
        dispatch: impl FnOnce(ToolRequest, Arc<AtomicBool>) -> Receiver<ToolResult>,
    ) -> Result<(), BridgeFailure> {
        let Some(request) = tool.request.as_ref() else {
            return Ok(());
        };
        self.check()?;
        if self.cli_exited()? {
            return Err(BridgeFailure::PeerClosedEarly);
        }
        let mut state = self.state.lock().map_err(|_| BridgeFailure::Worker)?;
        if let Some(reason) = state.failure {
            return Err(reason);
        }
        if state.receipts.is_finished() {
            return Err(BridgeFailure::Protocol);
        }
        if !state.ready || !state.cli_allowed || state.peer_closed.is_some() {
            return Ok(());
        }

        let now = Instant::now();
        let receipt_deadline = tool
            .receipt_deadline
            .get_or_insert(now + tool_reply_timeout(false));
        if now >= *receipt_deadline {
            return Err(BridgeFailure::Protocol);
        }
        let id = request
            .provider_call_id
            .as_deref()
            .ok_or(BridgeFailure::Protocol)?;
        if !state
            .receipts
            .consume(id, &tool.digest)
            .map_err(|_| BridgeFailure::Protocol)?
        {
            return Ok(());
        }
        if self.stop.load(Ordering::Acquire) || self.cancel.cancelled() {
            return Err(BridgeFailure::Cancelled);
        }
        let request = tool.request.take().ok_or(BridgeFailure::Protocol)?;
        tool.deadline =
            Some(now + tool_reply_timeout(self.approve_reads || request.requires_approval()));
        // The callback only enqueues a host event. Keep terminal observation
        // and receipt consumption ordered with this submission.
        tool.reply = Some(dispatch(request, tool.live.clone()));
        Ok(())
    }
    fn cli_exited(&self) -> Result<bool, BridgeFailure> {
        let mut state = self.state.lock().map_err(|_| BridgeFailure::Worker)?;
        let Some(cli) = &state.cli else {
            return Ok(false);
        };
        match unsafe { WaitForSingleObject(cli.raw(), 0) } {
            WAIT_TIMEOUT => Ok(false),
            WAIT_OBJECT_0 => {
                state.cli_allowed = false;
                state.cli_exited_at.get_or_insert_with(Instant::now);
                Ok(true)
            }
            _ => Err(BridgeFailure::Worker),
        }
    }
    fn peer_closed(&self, has_pending: bool) -> Result<(), BridgeFailure> {
        let mut state = self.state.lock().map_err(|_| BridgeFailure::Worker)?;
        state.cli_allowed = false;
        if has_pending || !state.ready {
            return Err(BridgeFailure::PeerClosedEarly);
        }
        state.peer_closed.get_or_insert_with(Instant::now);
        drop(state);
        // No reconnection or further dispatch. The caller may collect a valid
        // CLI terminal and exit for at most five seconds before shutdown.
        loop {
            self.check()?;
            thread::sleep(POLL);
        }
    }
}

pub(super) struct RunJob(Handle);
impl RunJob {
    pub(super) fn new() -> Result<Self, BridgeFailure> {
        unsafe {
            let handle = Handle::from_win(
                CreateJobObjectW(None, PCWSTR::null()).map_err(|_| BridgeFailure::Security)?,
            )?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                handle.raw(),
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .map_err(|_| BridgeFailure::Security)?;
            Ok(Self(handle))
        }
    }
    fn terminate(&self) -> Result<(), BridgeFailure> {
        unsafe { TerminateJobObject(self.0.raw(), 1) }.map_err(|_| BridgeFailure::Cleanup)
    }
    fn drain(&self, cli: Option<&Handle>) -> Result<(), BridgeFailure> {
        let deadline = Instant::now() + CLEANUP_TIMEOUT;
        loop {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            unsafe {
                QueryInformationJobObject(
                    Some(self.0.raw()),
                    JobObjectBasicAccountingInformation,
                    (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    None,
                )
                .map_err(|_| BridgeFailure::Cleanup)?;
            }
            let cli_done = cli.is_none_or(|handle| unsafe {
                WaitForSingleObject(handle.raw(), 0) == WAIT_OBJECT_0
            });
            if info.ActiveProcesses == 0 && cli_done {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(BridgeFailure::Cleanup);
            }
            thread::sleep(POLL);
        }
    }

    pub(super) fn spawn_chat(
        &self,
        executable: &Path,
        cwd: &Path,
        args: &[OsString],
        env: &[(OsString, OsString)],
        cancel: &Cancel,
    ) -> Result<AgentChild, BridgeFailure> {
        spawn_in_job(self, executable, cwd, args, env, None, || {
            if cancel.cancelled() {
                Err(BridgeFailure::Cancelled)
            } else {
                Ok(())
            }
        })
    }

    pub(super) fn stop_chat(&self, child: Option<&AgentChild>) -> Result<(), BridgeFailure> {
        let _ = self.terminate();
        self.drain(child.map(|child| child.process.as_ref()))
    }
}

pub(super) struct AgentBridge {
    control: Arc<Control>,
    job: Arc<RunJob>,
    worker: Option<JoinHandle<()>>,
    cli: Option<Arc<Handle>>,
    secret: Arc<Secret>,
    config: String,
    cleaned: bool,
}

pub(super) struct AgentChild {
    process: Arc<Handle>,
    stdio: Option<(File, File, File)>,
}

pub(super) struct BridgeTiming {
    pub(super) wall_deadline: Instant,
    pub(super) run: Arc<RunTiming>,
    pub(super) approve_reads: bool,
}

impl AgentBridge {
    #[cfg(test)]
    pub(super) fn start(
        run: RunKey,
        tools: ToolSet,
        helper_exe: &Path,
        wall_deadline: Instant,
        cancel: Arc<Cancel>,
        dispatch: ScopedToolSubmit,
    ) -> Result<Self, BridgeFailure> {
        Self::start_timed(
            run,
            tools,
            helper_exe,
            BridgeTiming {
                wall_deadline,
                run: Arc::new(RunTiming::new(Instant::now())),
                approve_reads: false,
            },
            cancel,
            dispatch,
        )
    }

    pub(super) fn start_timed(
        run: RunKey,
        tools: ToolSet,
        helper_exe: &Path,
        limits: BridgeTiming,
        cancel: Arc<Cancel>,
        dispatch: ScopedToolSubmit,
    ) -> Result<Self, BridgeFailure> {
        let helper_exe = checked_exe(helper_exe).map_err(|_| BridgeFailure::HelperUnavailable)?;
        let now = Instant::now();
        let control = Arc::new(Control {
            state: Mutex::new(State {
                receipts: ClaudeToolReceipts::with_extra(tools.extra_names()),
                ..State::default()
            }),
            stop: AtomicBool::new(false),
            cancel,
            start_deadline: (now + START_TIMEOUT).min(limits.wall_deadline),
            wall_deadline: limits.wall_deadline,
            timing: limits.run,
            approve_reads: limits.approve_reads,
        });
        control.check()?;
        let job = Arc::new(RunJob::new()?);
        let secret = Arc::new(Secret::generate()?);
        let pipe_name = format!("{PIPE_PREFIX}{}", uuid::Uuid::new_v4());
        let pipe = Arc::new(create_server_pipe(&pipe_name)?);
        let config = serde_json::json!({"mcpServers":{"naru_browser":{
            "type":"stdio", "command": helper_exe,
            "args":["--pipe", pipe_name, "--server-pid", unsafe { GetCurrentProcessId() }.to_string()],
            "env":{"NARU_MCP_TOKEN":"${NARU_MCP_TOKEN}"}
        }}}).to_string();
        let worker_control = control.clone();
        let worker_job = job.clone();
        let worker_secret = secret.clone();
        let worker = thread::Builder::new()
            .name("naru-claude-mcp".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    bridge_worker(
                        pipe,
                        &worker_job,
                        &helper_exe,
                        &worker_secret,
                        &worker_control,
                        McpSession::for_claude(run, tools),
                        dispatch,
                    )
                }))
                .unwrap_or(Err(BridgeFailure::Worker));
                if let Err(reason) = result {
                    if !worker_control.stop.load(Ordering::Acquire) {
                        worker_control.fail(reason);
                        let _ = worker_job.terminate();
                    }
                }
            })
            .map_err(|_| BridgeFailure::Worker)?;
        Ok(Self {
            control,
            job,
            worker: Some(worker),
            cli: None,
            secret,
            config,
            cleaned: false,
        })
    }

    pub(super) fn mcp_config_json(&self) -> String {
        self.config.clone()
    }

    pub(super) fn spawn_cli(
        &mut self,
        executable: &Path,
        cwd: &Path,
        args: &[OsString],
        env: &[(OsString, OsString)],
    ) -> Result<AgentChild, BridgeFailure> {
        self.control.check()?;
        if self.cli.is_some() {
            return Err(BridgeFailure::AlreadySpawned);
        }
        let result = spawn_in_job(
            &self.job,
            executable,
            cwd,
            args,
            env,
            Some(&self.secret),
            || self.control.check(),
        );
        match result {
            Ok(child) => {
                self.cli = Some(child.process.clone());
                match self.control.state.lock() {
                    Ok(mut state) => state.cli = Some(child.process.clone()),
                    Err(_) => {
                        let _ = self.job.terminate();
                        return Err(BridgeFailure::Worker);
                    }
                }
                // The worker may have failed and terminated an empty job while
                // CreateProcessW was still in progress. Check again after the
                // process is atomically assigned to the job, and kill that job
                // again if startup/cancellation won the race.
                if let Err(reason) = self.control.check() {
                    self.control.fail(reason);
                    let _ = self.job.terminate();
                    return Err(reason);
                }
                Ok(child)
            }
            Err(reason) => {
                self.control.fail(reason);
                Err(reason)
            }
        }
    }

    /// Call only after validating the CLI's exact first system/init permissions.
    pub(super) fn allow_dispatch(&self) {
        if self.control.check().is_err() || self.control.cli_exited().unwrap_or(true) {
            return;
        }
        if let Ok(mut state) = self.control.state.lock() {
            if state.failure.is_none() && state.peer_closed.is_none() {
                state.cli_allowed = true;
                state.ready = state.discovered;
            }
        }
    }

    pub(super) fn observe_tool_use(
        &self,
        id: &str,
        name: &str,
        input: &RawValue,
    ) -> Result<(), BridgeFailure> {
        let mut state = self
            .control
            .state
            .lock()
            .map_err(|_| BridgeFailure::Worker)?;
        if state.receipts.observe(id, name, input).is_err() {
            state.cli_allowed = false;
            state.failure.get_or_insert(BridgeFailure::Protocol);
            return Err(BridgeFailure::Protocol);
        }
        Ok(())
    }

    pub(super) fn retire_tool_observation(&self, id: &str) {
        if let Ok(mut state) = self.control.state.lock() {
            state.receipts.retire(id);
        }
    }

    pub(super) fn finish_tool_observations(&self) -> Result<(), BridgeFailure> {
        let mut state = self
            .control
            .state
            .lock()
            .map_err(|_| BridgeFailure::Worker)?;
        state.receipts.finish();
        Ok(())
    }

    pub(super) fn check(&self) -> Result<BridgeHealth, BridgeFailure> {
        if let Err(reason) = self.control.check() {
            self.control.fail(reason);
            let _ = self.job.terminate();
            return Err(reason);
        }
        // Also closes the dispatch gate when the caller observes CLI exit
        // before the pipe worker does.
        let cli_exited = match self.control.cli_exited() {
            Ok(exited) => exited,
            Err(reason) => {
                self.control.fail(reason);
                let _ = self.job.terminate();
                return Err(reason);
            }
        };
        let state = self
            .control
            .state
            .lock()
            .map_err(|_| BridgeFailure::Worker)?;
        if let Some(reason) = state.failure {
            return Err(reason);
        }
        Ok(if state.peer_closed.is_some() {
            BridgeHealth::PeerClosed
        } else if cli_exited {
            // The worker must account for pending calls and unfinished I/O
            // before confirming quiescence. A previous Ready observation is
            // never sufficient to accept a terminal followed by CLI exit.
            BridgeHealth::Starting
        } else if state.ready {
            BridgeHealth::Ready
        } else {
            BridgeHealth::Starting
        })
    }

    pub(super) fn shutdown(mut self) -> Result<(), BridgeFailure> {
        self.cleanup()
    }

    fn cleanup(&mut self) -> Result<(), BridgeFailure> {
        if self.cleaned {
            return Ok(());
        }
        if let Ok(mut state) = self.control.state.lock() {
            state.cli_allowed = false;
        }
        self.control.stop.store(true, Ordering::Release);
        // Kill before join: the companion may be blocked in a synchronous stdio
        // read/write. Only this run's job is affected, including grandchildren.
        let terminated = self.job.terminate();
        let joined = self.worker.take().map(|worker| worker.join()).transpose();
        let drained = self.job.drain(self.cli.as_deref());
        self.cleaned = drained.is_ok();
        // A successful drain is stronger evidence than a racing terminate error.
        drained?;
        if joined.is_err() {
            return Err(BridgeFailure::Worker);
        }
        let _ = terminated;
        Ok(())
    }
}

impl Drop for AgentBridge {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

impl AgentChild {
    pub(super) fn take_stdio(&mut self) -> Option<(File, File, File)> {
        self.stdio.take()
    }
    pub(super) fn try_wait(&self) -> io::Result<Option<u32>> {
        match unsafe { WaitForSingleObject(self.process.raw(), 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                unsafe { GetExitCodeProcess(self.process.raw(), &mut code) }
                    .map_err(|_| io::Error::last_os_error())?;
                Ok(Some(code))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }
}

fn checked_exe(path: &Path) -> Result<PathBuf, BridgeFailure> {
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        || !path.is_file()
    {
        return Err(BridgeFailure::Spawn);
    }
    std::fs::canonicalize(path).map_err(|_| BridgeFailure::Spawn)
}

fn wide(text: &OsStr) -> Result<Vec<u16>, BridgeFailure> {
    let mut value: Vec<u16> = text.encode_wide().collect();
    if value.contains(&0) {
        return Err(BridgeFailure::Spawn);
    }
    value.push(0);
    Ok(value)
}

struct LocalMemory(*mut std::ffi::c_void);
impl Drop for LocalMemory {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0)));
        }
    }
}

fn token_information(
    class: windows::Win32::Security::TOKEN_INFORMATION_CLASS,
    minimum_size: usize,
) -> Result<Vec<usize>, BridgeFailure> {
    unsafe {
        let mut raw_token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token)
            .map_err(|_| BridgeFailure::Security)?;
        let token = Handle::from_win(raw_token)?;
        let mut needed = 0;
        let _ = GetTokenInformation(token.raw(), class, None, 0, &mut needed);
        if needed < minimum_size as u32 || needed > 65_536 {
            return Err(BridgeFailure::Security);
        }
        // Pointer-aligned backing storage for TOKEN_GROUPS and its SID.
        let mut info = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
        GetTokenInformation(
            token.raw(),
            class,
            Some(info.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
        .map_err(|_| BridgeFailure::Security)?;
        Ok(info)
    }
}

fn logon_sid(info: &[usize]) -> Result<PSID, BridgeFailure> {
    unsafe {
        let groups = &*info.as_ptr().cast::<TOKEN_GROUPS>();
        if groups.GroupCount != 1 {
            return Err(BridgeFailure::Security);
        }
        Ok(groups.Groups[0].Sid)
    }
}

fn logon_sid_text() -> Result<String, BridgeFailure> {
    let info = token_information(TokenLogonSid, size_of::<TOKEN_GROUPS>())?;
    let mut sid = PWSTR::null();
    unsafe {
        ConvertSidToStringSidW(logon_sid(&info)?, &mut sid).map_err(|_| BridgeFailure::Security)?;
        let _sid_memory = LocalMemory(sid.0.cast());
        sid.to_string().map_err(|_| BridgeFailure::Security)
    }
}

pub(super) fn create_private_chat_directory(path: &Path) -> Result<(), BridgeFailure> {
    let sid = logon_sid_text()?;
    let path = wide(path.as_os_str())?;
    let sddl = wide(OsStr::new(&format!("D:P(A;OICI;FA;;;{sid})")))?;
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .map_err(|_| BridgeFailure::Security)?;
        let _descriptor_memory = LocalMemory(descriptor.0);
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: BOOL(0),
        };
        CreateDirectoryW(PCWSTR(path.as_ptr()), Some(&security))
            .map_err(|_| BridgeFailure::Security)
    }
}

pub(super) fn verify_private_chat_directory(file: &File) -> Result<(), BridgeFailure> {
    let owner_info = token_information(TokenOwner, size_of::<TOKEN_OWNER>())?;
    let logon_info = token_information(TokenLogonSid, size_of::<TOKEN_GROUPS>())?;
    let security = file_security(file)?;
    // Check the held handle after creation in case another user could have
    // replaced the new directory before the handle was opened.
    unsafe {
        let expected_owner = (*owner_info.as_ptr().cast::<TOKEN_OWNER>()).Owner;
        EqualSid(security.owner, expected_owner).map_err(|_| BridgeFailure::Security)?;
        let mut control = 0;
        let mut revision = 0;
        GetSecurityDescriptorControl(security.descriptor, &mut control, &mut revision)
            .map_err(|_| BridgeFailure::Security)?;
        if control & SE_DACL_PROTECTED.0 == 0 || security.ace_count() != 1 {
            return Err(BridgeFailure::Security);
        }
        let (ace, sid) = allowed_ace(security.ace(0)?)?;
        // OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE.
        if ace.Header.AceFlags != 3 || ace.Mask != FILE_ALL_ACCESS.0 {
            return Err(BridgeFailure::Security);
        }
        EqualSid(sid, logon_sid(&logon_info)?).map_err(|_| BridgeFailure::Security)
    }
}

pub(super) fn verify_chat_credentials_acl(file: &File) -> Result<(), BridgeFailure> {
    let user_info = token_information(TokenUser, size_of::<TOKEN_USER>())?;
    let logon_info = token_information(TokenLogonSid, size_of::<TOKEN_GROUPS>())?;
    let user = unsafe { (*user_info.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let logon = logon_sid(&logon_info)?;
    let trusted = |sid| unsafe {
        EqualSid(sid, user).is_ok()
            || EqualSid(sid, logon).is_ok()
            || IsWellKnownSid(sid, WinLocalSystemSid).as_bool()
            || IsWellKnownSid(sid, WinBuiltinAdministratorsSid).as_bool()
    };
    let security = file_security(file)?;
    if !trusted(security.owner) {
        return Err(BridgeFailure::Security);
    }
    for index in 0..security.ace_count() {
        let header = security.ace(index)?;
        if header.AceType == 1 {
            continue; // ACCESS_DENIED_ACE_TYPE grants no access.
        }
        let (entry, sid) = allowed_ace(header)?;
        // Only attributes, control information and synchronization can be
        // exposed to anyone who cannot read or mutate credentials.
        const METADATA_ONLY: u32 = 0x0012_0080;
        if entry.Mask & !METADATA_ONLY != 0 && !trusted(sid) {
            return Err(BridgeFailure::Security);
        }
    }
    Ok(())
}

struct FileSecurity {
    _memory: LocalMemory,
    descriptor: PSECURITY_DESCRIPTOR,
    owner: PSID,
    acl: *mut ACL,
}

impl FileSecurity {
    fn ace_count(&self) -> u32 {
        u32::from(unsafe { (*self.acl).AceCount })
    }

    fn ace(&self, index: u32) -> Result<&ACE_HEADER, BridgeFailure> {
        let mut ace = std::ptr::null_mut();
        unsafe {
            GetAce(self.acl, index, &mut ace).map_err(|_| BridgeFailure::Security)?;
            Ok(&*ace.cast())
        }
    }
}

fn allowed_ace(header: &ACE_HEADER) -> Result<(&ACCESS_ALLOWED_ACE, PSID), BridgeFailure> {
    // ACCESS_ALLOWED_ACE_TYPE, with a variable-length SID starting at SidStart.
    if header.AceType != 0 || usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>() {
        return Err(BridgeFailure::Security);
    }
    let ace = unsafe { &*(std::ptr::from_ref(header).cast::<ACCESS_ALLOWED_ACE>()) };
    let sid = PSID(std::ptr::addr_of!(ace.SidStart).cast_mut().cast());
    Ok((ace, sid))
}

fn file_security(file: &File) -> Result<FileSecurity, BridgeFailure> {
    let mut owner = PSID::default();
    let mut acl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        if GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut acl),
            None,
            Some(&mut descriptor),
        ) != ERROR_SUCCESS
        {
            return Err(BridgeFailure::Security);
        }
        let memory = LocalMemory(descriptor.0);
        if acl.is_null() || owner.0.is_null() {
            return Err(BridgeFailure::Security);
        }
        Ok(FileSecurity {
            _memory: memory,
            descriptor,
            owner,
            acl,
        })
    }
}

fn create_server_pipe(name: &str) -> Result<Handle, BridgeFailure> {
    let sid_text = logon_sid_text()?;
    unsafe {
        // CreateFileW also requires read attributes. Grant only the client
        // access mask, which excludes FILE_CREATE_PIPE_INSTANCE (0x4).
        let sddl = wide(OsStr::new(&format!(
            "D:P(A;;0x{CLIENT_ACCESS:08x};;;{sid_text})"
        )))?;
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .map_err(|_| BridgeFailure::Security)?;
        let _descriptor_memory = LocalMemory(descriptor.0);
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: BOOL(0),
        };
        let name = wide(OsStr::new(name))?;
        Handle::from_win(CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65_536,
            65_536,
            0,
            Some(&security),
        ))
        .map_err(|_| BridgeFailure::Pipe)
    }
}

fn ordinal(a: &[u16], b: &[u16]) -> CmpOrdering {
    match unsafe { CompareStringOrdinal(a, b, true) } {
        CSTR_EQUAL => CmpOrdering::Equal,
        CSTR_LESS_THAN => CmpOrdering::Less,
        _ => CmpOrdering::Greater,
    }
}

struct Environment(Vec<u16>);
impl Drop for Environment {
    fn drop(&mut self) {
        for unit in &mut self.0 {
            unsafe { std::ptr::write_volatile(unit, 0) };
        }
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
    }
}
fn environment_block(
    env: &[(OsString, OsString)],
    secret: Option<&Secret>,
) -> Result<Environment, BridgeFailure> {
    let token_key: Vec<u16> = TOKEN_ENV.encode_utf16().collect();
    let mut entries: Vec<(Vec<u16>, Vec<u16>)> = Vec::with_capacity(env.len() + 1);
    for (key, value) in env {
        let key: Vec<u16> = key.encode_wide().collect();
        let value: Vec<u16> = value.encode_wide().collect();
        if key.is_empty() || key.contains(&0) || key.contains(&(b'=' as u16)) || value.contains(&0)
        {
            return Err(BridgeFailure::Spawn);
        }
        if ordinal(&key, &token_key) == CmpOrdering::Equal {
            continue; // Only this module may supply the capability.
        }
        if let Some(existing) = entries
            .iter_mut()
            .find(|(old, _)| ordinal(old, &key).is_eq())
        {
            *existing = (key, value);
        } else {
            entries.push((key, value));
        }
    }
    if let Some(secret) = secret {
        let mut token = secret.hex();
        entries.push((token_key, token.encode_utf16().collect()));
        // The temporary hex allocation is not allowed to survive CreateProcess.
        unsafe { wipe(token.as_bytes_mut()) };
    }
    entries.sort_by(|(a, _), (b, _)| ordinal(a, b));
    let mut block = Environment(Vec::new());
    for (key, mut value) in entries {
        block.0.extend(key);
        block.0.push(b'=' as u16);
        block.0.extend_from_slice(&value);
        block.0.push(0);
        for unit in &mut value {
            unsafe { std::ptr::write_volatile(unit, 0) };
        }
    }
    if block.0.is_empty() {
        block.0.push(0);
    }
    block.0.push(0);
    Ok(block)
}

/// Microsoft CRT/CommandLineToArgvW-compatible quoting, including empty values
/// and a run of backslashes immediately before a quote or the closing quote.
fn quoted_argument(value: &OsStr) -> Result<Vec<u16>, BridgeFailure> {
    let text: Vec<u16> = value.encode_wide().collect();
    if text.contains(&0) {
        return Err(BridgeFailure::Spawn);
    }
    let mut result = vec![b'"' as u16];
    let mut slashes = 0;
    for unit in text {
        if unit == b'\\' as u16 {
            slashes += 1;
            continue;
        }
        if unit == b'"' as u16 {
            result.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
        } else {
            result.extend(std::iter::repeat_n(b'\\' as u16, slashes));
        }
        result.push(unit);
        slashes = 0;
    }
    result.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
    result.push(b'"' as u16);
    Ok(result)
}

struct Attributes {
    _storage: Vec<usize>,
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
}
impl Attributes {
    fn new() -> Result<Self, BridgeFailure> {
        unsafe {
            let mut size = 0;
            let _ = InitializeProcThreadAttributeList(None, 2, None, &mut size);
            if size == 0 || size > 65_536 {
                return Err(BridgeFailure::Spawn);
            }
            let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
            InitializeProcThreadAttributeList(Some(list), 2, None, &mut size)
                .map_err(|_| BridgeFailure::Spawn)?;
            Ok(Self {
                _storage: storage,
                list,
            })
        }
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.list) };
    }
}

fn anonymous_pipe(parent_reads: bool) -> Result<(Handle, Handle), BridgeFailure> {
    unsafe {
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: BOOL(1),
        };
        let mut reader = HANDLE::default();
        let mut writer = HANDLE::default();
        CreatePipe(&mut reader, &mut writer, Some(&security), 0)
            .map_err(|_| BridgeFailure::Spawn)?;
        let reader = Handle::from_win(reader)?;
        let writer = Handle::from_win(writer)?;
        let (parent, child) = if parent_reads {
            (reader, writer)
        } else {
            (writer, reader)
        };
        SetHandleInformation(parent.raw(), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
            .map_err(|_| BridgeFailure::Spawn)?;
        Ok((parent, child))
    }
}

fn spawn_in_job(
    job: &RunJob,
    executable: &Path,
    cwd: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    secret: Option<&Secret>,
    before_spawn: impl FnOnce() -> Result<(), BridgeFailure>,
) -> Result<AgentChild, BridgeFailure> {
    let executable = checked_exe(executable)?;
    if !cwd.is_absolute() || !cwd.is_dir() {
        return Err(BridgeFailure::Spawn);
    }
    let application = wide(executable.as_os_str())?;
    let directory = wide(cwd.as_os_str())?;
    let mut command = quoted_argument(executable.as_os_str())?;
    for arg in args {
        command.push(b' ' as u16);
        command.extend(quoted_argument(arg)?);
    }
    command.push(0);
    if command.len() > 32_767 {
        return Err(BridgeFailure::Spawn);
    }
    let environment = environment_block(env, secret)?;
    let (stdin, child_stdin) = anonymous_pipe(false)?;
    let (stdout, child_stdout) = anonymous_pipe(true)?;
    let (stderr, child_stderr) = anonymous_pipe(true)?;
    let inherited = [child_stdin.raw(), child_stdout.raw(), child_stderr.raw()];
    let jobs = [job.0.raw()];
    let attributes = Attributes::new()?;
    unsafe {
        UpdateProcThreadAttribute(
            attributes.list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(inherited.as_ptr().cast()),
            size_of::<[HANDLE; 3]>(),
            None,
            None,
        )
        .map_err(|_| BridgeFailure::Spawn)?;
        UpdateProcThreadAttribute(
            attributes.list,
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            Some(jobs.as_ptr().cast()),
            size_of::<[HANDLE; 1]>(),
            None,
            None,
        )
        .map_err(|_| BridgeFailure::Spawn)?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = inherited[0];
        startup.StartupInfo.hStdOutput = inherited[1];
        startup.StartupInfo.hStdError = inherited[2];
        startup.lpAttributeList = attributes.list;
        let mut process = PROCESS_INFORMATION::default();
        before_spawn()?;
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            true,
            CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            Some(environment.0.as_ptr().cast()),
            PCWSTR(directory.as_ptr()),
            &startup.StartupInfo,
            &mut process,
        )
        .map_err(|_| BridgeFailure::Spawn)?;
        let process_handle = Arc::new(Handle::from_win(process.hProcess)?);
        let _thread_handle = Handle::from_win(process.hThread)?;
        Ok(AgentChild {
            process: process_handle,
            stdio: Some((stdin.into_file(), stdout.into_file(), stderr.into_file())),
        })
    }
}

/// Each operation owns a stable OVERLAPPED, event, and buffer until completion.
/// Cancellation always collects completion before any of those can be freed.
struct Operation {
    pipe: Arc<Handle>,
    event: Handle,
    overlapped: Box<OVERLAPPED>,
    buffer: Vec<u8>,
    active: bool,
    immediate: Option<usize>,
}
enum IoPoll {
    Pending,
    Done(usize),
    Closed,
}
impl Operation {
    fn new(pipe: Arc<Handle>) -> Result<Self, BridgeFailure> {
        let event = unsafe {
            Handle::from_win(
                CreateEventW(None, true, false, PCWSTR::null()).map_err(|_| BridgeFailure::Pipe)?,
            )?
        };
        let mut overlapped = Box::<OVERLAPPED>::default();
        overlapped.hEvent = event.raw();
        Ok(Self {
            pipe,
            event,
            overlapped,
            buffer: Vec::new(),
            active: false,
            immediate: None,
        })
    }
    fn prepare(&mut self) -> Result<(), BridgeFailure> {
        if self.active || self.immediate.is_some() {
            return Err(BridgeFailure::Pipe);
        }
        unsafe { ResetEvent(self.event.raw()) }.map_err(|_| BridgeFailure::Pipe)?;
        *self.overlapped = OVERLAPPED::default();
        self.overlapped.hEvent = self.event.raw();
        Ok(())
    }
    fn initiated(&mut self, result: windows::core::Result<()>) -> Result<(), BridgeFailure> {
        match result {
            Ok(()) => {
                self.active = true;
                Ok(())
            }
            Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
                self.active = true;
                Ok(())
            }
            Err(error) if is_pipe_closed(error.code()) => {
                self.immediate = Some(0);
                Ok(())
            }
            Err(_) => Err(BridgeFailure::Pipe),
        }
    }
    fn connect(&mut self) -> Result<(), BridgeFailure> {
        self.prepare()?;
        let result = unsafe { ConnectNamedPipe(self.pipe.raw(), Some(&mut *self.overlapped)) };
        if result
            .as_ref()
            .is_err_and(|error| error.code() == ERROR_PIPE_CONNECTED.to_hresult())
        {
            self.immediate = Some(0);
            return Ok(());
        }
        self.initiated(result)
    }
    fn read(&mut self, size: usize) -> Result<(), BridgeFailure> {
        self.prepare()?;
        self.buffer.resize(size, 0);
        let result = unsafe {
            ReadFile(
                self.pipe.raw(),
                Some(&mut self.buffer),
                None,
                Some(&mut *self.overlapped),
            )
        };
        self.initiated(result)
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), BridgeFailure> {
        self.prepare()?;
        self.buffer.clear();
        self.buffer.extend_from_slice(bytes);
        let result = unsafe {
            WriteFile(
                self.pipe.raw(),
                Some(&self.buffer),
                None,
                Some(&mut *self.overlapped),
            )
        };
        self.initiated(result)
    }
    fn poll(&mut self) -> Result<IoPoll, BridgeFailure> {
        if let Some(size) = self.immediate.take() {
            return Ok(IoPoll::Done(size));
        }
        if !self.active {
            return Err(BridgeFailure::Pipe);
        }
        let mut size = 0;
        match unsafe { GetOverlappedResult(self.pipe.raw(), &*self.overlapped, &mut size, false) } {
            Ok(()) => {
                self.active = false;
                Ok(IoPoll::Done(size as usize))
            }
            Err(error) if error.code() == ERROR_IO_INCOMPLETE.to_hresult() => Ok(IoPoll::Pending),
            Err(error) => {
                self.active = false;
                if is_pipe_closed(error.code()) {
                    Ok(IoPoll::Closed)
                } else {
                    Err(BridgeFailure::Pipe)
                }
            }
        }
    }
}
impl Drop for Operation {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                // ERROR_NOT_FOUND means it raced with completion; still collect.
                let _ = CancelIoEx(self.pipe.raw(), Some(&*self.overlapped));
                let mut transferred = 0;
                let _ =
                    GetOverlappedResult(self.pipe.raw(), &*self.overlapped, &mut transferred, true);
            }
            self.active = false;
        }
        wipe(&mut self.buffer);
    }
}
fn is_pipe_closed(code: windows::core::HRESULT) -> bool {
    [ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_HANDLE_EOF]
        .iter()
        .any(|error| code == error.to_hresult())
}

enum ReadPoll {
    Pending,
    Frame(Vec<u8>),
    Closed,
}
struct FrameReader {
    op: Operation,
    bytes: Vec<u8>,
    body_size: Option<usize>,
    pending: bool,
    progress: Option<Instant>,
    maximum: usize,
}
impl FrameReader {
    fn new(pipe: Arc<Handle>, maximum: usize) -> Result<Self, BridgeFailure> {
        Ok(Self {
            op: Operation::new(pipe)?,
            bytes: Vec::new(),
            body_size: None,
            pending: false,
            progress: None,
            maximum,
        })
    }
    fn incomplete(&self) -> bool {
        self.body_size.is_some() || !self.bytes.is_empty()
    }
    fn poll(&mut self) -> Result<ReadPoll, BridgeFailure> {
        if self.progress.is_some_and(|at| at.elapsed() >= IO_TIMEOUT) {
            return Err(BridgeFailure::IoTimeout);
        }
        if !self.pending {
            let target = self.body_size.unwrap_or(4);
            self.op.read(target - self.bytes.len())?;
            self.pending = true;
        }
        let size = match self.op.poll()? {
            IoPoll::Pending => return Ok(ReadPoll::Pending),
            IoPoll::Done(size) => size,
            IoPoll::Closed => 0,
        };
        self.pending = false;
        if size == 0 {
            return if self.bytes.is_empty() && self.body_size.is_none() {
                Ok(ReadPoll::Closed)
            } else {
                Err(BridgeFailure::Frame)
            };
        }
        self.bytes.extend_from_slice(&self.op.buffer[..size]);
        self.progress = Some(Instant::now());
        if self.body_size.is_none() && self.bytes.len() == 4 {
            let size = u32::from_le_bytes(self.bytes[..4].try_into().unwrap()) as usize;
            if size == 0 || size > self.maximum {
                return Err(BridgeFailure::Frame);
            }
            self.bytes.clear();
            self.body_size = Some(size);
        } else if self.body_size == Some(self.bytes.len()) {
            std::str::from_utf8(&self.bytes).map_err(|_| BridgeFailure::Frame)?;
            self.body_size = None;
            self.progress = None;
            return Ok(ReadPoll::Frame(std::mem::take(&mut self.bytes)));
        }
        Ok(ReadPoll::Pending)
    }
}

struct FrameWriter {
    op: Operation,
    bytes: Vec<u8>,
    offset: usize,
    pending: bool,
    progress: Option<Instant>,
    maximum: usize,
}
impl FrameWriter {
    fn new(pipe: Arc<Handle>, maximum: usize) -> Result<Self, BridgeFailure> {
        Ok(Self {
            op: Operation::new(pipe)?,
            bytes: Vec::new(),
            offset: 0,
            pending: false,
            progress: None,
            maximum,
        })
    }
    fn busy(&self) -> bool {
        self.progress.is_some()
    }
    fn enqueue(&mut self, frame: Vec<u8>) -> Result<(), BridgeFailure> {
        if self.busy()
            || frame.is_empty()
            || frame.len() > self.maximum
            || std::str::from_utf8(&frame).is_err()
        {
            return Err(BridgeFailure::Frame);
        }
        self.bytes.clear();
        self.bytes
            .extend_from_slice(&(frame.len() as u32).to_le_bytes());
        self.bytes.extend(frame);
        self.offset = 0;
        self.progress = Some(Instant::now());
        Ok(())
    }
    fn poll(&mut self) -> Result<(), BridgeFailure> {
        if !self.busy() {
            return Ok(());
        }
        if self.progress.is_some_and(|at| at.elapsed() >= IO_TIMEOUT) {
            return Err(BridgeFailure::IoTimeout);
        }
        if !self.pending {
            self.op.write(&self.bytes[self.offset..])?;
            self.pending = true;
        }
        match self.op.poll()? {
            IoPoll::Pending => {}
            IoPoll::Done(0) | IoPoll::Closed => return Err(BridgeFailure::Pipe),
            IoPoll::Done(size) => {
                self.pending = false;
                self.offset += size;
                if self.offset == self.bytes.len() {
                    self.bytes.clear();
                    self.progress = None;
                } else {
                    self.progress = Some(Instant::now());
                }
            }
        }
        Ok(())
    }
}

fn handshake_transfer(
    op: &mut Operation,
    data: &mut [u8],
    write: bool,
    deadline: Instant,
    mut check: impl FnMut() -> Result<(), BridgeFailure>,
) -> Result<(), BridgeFailure> {
    let mut offset = 0;
    while offset < data.len() {
        if write {
            op.write(&data[offset..])?;
        } else {
            op.read(data.len() - offset)?;
        }
        loop {
            check()?;
            if Instant::now() >= deadline {
                return Err(BridgeFailure::Handshake);
            }
            match op.poll()? {
                IoPoll::Pending => thread::sleep(POLL),
                IoPoll::Done(0) | IoPoll::Closed => return Err(BridgeFailure::Handshake),
                IoPoll::Done(size) => {
                    if !write {
                        data[offset..offset + size].copy_from_slice(&op.buffer[..size]);
                    }
                    offset += size;
                    break;
                }
            }
        }
    }
    Ok(())
}

fn authenticate_peer(pipe: &Handle, job: &RunJob, helper: &Path) -> Result<Handle, BridgeFailure> {
    unsafe {
        let mut pid = 0;
        GetNamedPipeClientProcessId(pipe.raw(), &mut pid)
            .map_err(|_| BridgeFailure::PeerIdentity)?;
        let process = Handle::from_win(
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
            .map_err(|_| BridgeFailure::PeerIdentity)?,
        )?;
        let mut inside = BOOL(0);
        IsProcessInJob(process.raw(), Some(job.0.raw()), &mut inside)
            .map_err(|_| BridgeFailure::PeerIdentity)?;
        if !inside.as_bool() || WaitForSingleObject(process.raw(), 0) != WAIT_TIMEOUT {
            return Err(BridgeFailure::PeerIdentity);
        }
        let mut image = vec![0u16; 32_768];
        let mut size = image.len() as u32;
        QueryFullProcessImageNameW(
            process.raw(),
            PROCESS_NAME_WIN32,
            PWSTR(image.as_mut_ptr()),
            &mut size,
        )
        .map_err(|_| BridgeFailure::PeerIdentity)?;
        image.truncate(size as usize);
        let image = std::fs::canonicalize(PathBuf::from(OsString::from_wide(&image)))
            .map_err(|_| BridgeFailure::PeerIdentity)?;
        let expected: Vec<u16> = helper.as_os_str().encode_wide().collect();
        let actual: Vec<u16> = image.as_os_str().encode_wide().collect();
        if ordinal(&actual, &expected) != CmpOrdering::Equal {
            return Err(BridgeFailure::PeerIdentity);
        }
        let mut verified_pid = 0;
        GetNamedPipeClientProcessId(pipe.raw(), &mut verified_pid)
            .map_err(|_| BridgeFailure::PeerIdentity)?;
        if verified_pid != pid || WaitForSingleObject(process.raw(), 0) != WAIT_TIMEOUT {
            return Err(BridgeFailure::PeerIdentity);
        }
        Ok(process)
    }
}

struct PendingTool {
    request: Option<ToolRequest>,
    digest: String,
    reply: Option<Receiver<ToolResult>>,
    receipt_deadline: Option<Instant>,
    deadline: Option<Instant>,
    live: Arc<AtomicBool>,
}

impl Drop for PendingTool {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
    }
}

fn bridge_worker(
    pipe: Arc<Handle>,
    job: &RunJob,
    helper: &Path,
    secret: &Secret,
    control: &Control,
    mut session: McpSession,
    dispatch: ScopedToolSubmit,
) -> Result<(), BridgeFailure> {
    let mut connect = Operation::new(pipe.clone())?;
    connect.connect()?;
    loop {
        control.check()?;
        match connect.poll()? {
            IoPoll::Pending => thread::sleep(POLL),
            IoPoll::Done(_) => break,
            IoPoll::Closed => return Err(BridgeFailure::PeerIdentity),
        }
    }
    drop(connect);
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    // Keep this handle open until connection teardown to prevent PID reuse.
    let _peer = authenticate_peer(&pipe, job, helper)?;
    let mut hello = [0u8; 40];
    let mut read = Operation::new(pipe.clone())?;
    let mut write = Operation::new(pipe.clone())?;
    let received = handshake_transfer(&mut read, &mut hello, false, deadline, || control.check());
    let authenticated = received.is_ok() && &hello[..8] == HELLO && secret.matches(&hello[8..]);
    wipe(&mut hello);
    received?;
    if !authenticated {
        return Err(BridgeFailure::Handshake);
    }
    let mut ack = *ACK;
    handshake_transfer(&mut write, &mut ack, true, deadline, || control.check())?;
    drop(read);
    drop(write);
    let mut reader = FrameReader::new(pipe.clone(), MAX_MCP_INPUT)?;
    let mut writer = FrameWriter::new(pipe, MAX_MCP_OUTPUT)?;
    let mut inbound = None;
    let mut pending: Option<PendingTool> = None;
    loop {
        control.check()?;
        writer.poll()?;
        let cli_exited = control.cli_exited()?;
        if inbound.is_none() {
            match reader.poll()? {
                ReadPoll::Pending => {}
                ReadPoll::Frame(frame) => inbound = Some(frame),
                ReadPoll::Closed => {
                    return control
                        .peer_closed(pending.is_some() || writer.busy() || inbound.is_some());
                }
            }
        }
        if !writer.busy() {
            if let Some(frame) = inbound.take() {
                match session
                    .accept(&frame)
                    .map_err(|_| BridgeFailure::Protocol)?
                {
                    McpAction::Reply(frame) => writer.enqueue(frame)?,
                    McpAction::Dispatch(request) => {
                        if pending.is_some() {
                            return Err(BridgeFailure::Protocol);
                        }
                        let digest = request
                            .args_digest()
                            .map_err(|_| BridgeFailure::Protocol)?;
                        pending = Some(PendingTool {
                            request: Some(request),
                            digest,
                            reply: None,
                            receipt_deadline: None,
                            deadline: None,
                            live: Arc::new(AtomicBool::new(true)),
                        });
                    }
                    McpAction::CancelPending => return Err(BridgeFailure::PeerCancelled),
                    McpAction::Ignore => {}
                }
                if session.discovery_complete() {
                    control.discovered()?;
                }
            }
        }
        if cli_exited && (pending.is_some() || writer.busy() || inbound.is_some()) {
            return Err(BridgeFailure::PeerClosedEarly);
        }
        // CLI exit closes the dispatch gate, but is not pipe EOF: the helper
        // may still hold a complete final frame in its stdin pump. Keep draining
        // until actual EOF (or the five-second exit grace in Control::check).
        if let Some(tool) = &mut pending {
            control.dispatch_tool(tool, dispatch.as_ref())?;
            if tool
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Err(BridgeFailure::HostTimeout);
            }
            if !writer.busy() {
                if let Some(reply) = &tool.reply {
                    match reply.try_recv() {
                        Ok(result) => {
                            control.check()?;
                            if control.cli_exited()? {
                                return Err(BridgeFailure::PeerClosedEarly);
                            }
                            let frame = session.finish(result).map_err(|fault| match fault {
                                McpFault::EffectUnknown => BridgeFailure::EffectUnknown,
                                _ => BridgeFailure::Protocol,
                            })?;
                            writer.enqueue(frame)?;
                            pending = None;
                        }
                        Err(TryRecvError::Disconnected) => {
                            return Err(BridgeFailure::HostDisconnected)
                        }
                        Err(TryRecvError::Empty) => {}
                    }
                }
            }
        }
        thread::sleep(POLL);
    }
}

fn decode_secret(text: &str) -> Result<Secret, BridgeFailure> {
    if text.len() != 64 {
        return Err(BridgeFailure::Handshake);
    }
    let mut secret = Secret([0; 32]);
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    for (output, &[high, low]) in secret.0.iter_mut().zip(pairs) {
        let digit = |byte| match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            b'A'..=b'F' => Ok(byte - b'A' + 10),
            _ => Err(BridgeFailure::Handshake),
        };
        *output = (digit(high)? << 4) | digit(low)?;
    }
    Ok(secret)
}

fn helper_arguments(args: &[OsString]) -> Result<(String, u32), BridgeFailure> {
    if args.len() != 4 || args[0] != "--pipe" || args[2] != "--server-pid" {
        return Err(BridgeFailure::Handshake);
    }
    let pipe = args[1].to_str().ok_or(BridgeFailure::Handshake)?;
    let suffix = pipe
        .strip_prefix(PIPE_PREFIX)
        .ok_or(BridgeFailure::Handshake)?;
    let id = uuid::Uuid::parse_str(suffix).map_err(|_| BridgeFailure::Handshake)?;
    if suffix != id.hyphenated().to_string() {
        return Err(BridgeFailure::Handshake);
    }
    let pid = args[3].to_str().ok_or(BridgeFailure::Handshake)?;
    if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(BridgeFailure::Handshake);
    }
    let pid: u32 = pid.parse().map_err(|_| BridgeFailure::Handshake)?;
    if pid == 0 {
        return Err(BridgeFailure::Handshake);
    }
    Ok((pipe.to_owned(), pid))
}

/// Bounded line decoder. An unterminated line at EOF is a transport error, never
/// an implicit final frame. Only the single retained line can grow to the cap.
#[derive(Default)]
struct Lines {
    pending: Vec<u8>,
}
impl Lines {
    fn push(&mut self, byte: u8) -> Result<Option<Vec<u8>>, BridgeFailure> {
        if byte == b'\n' {
            if self.pending.last() == Some(&b'\r') {
                self.pending.pop();
            }
            if self.pending.is_empty() || std::str::from_utf8(&self.pending).is_err() {
                return Err(BridgeFailure::Frame);
            }
            return Ok(Some(std::mem::take(&mut self.pending)));
        }
        if self.pending.len() == MAX_MCP_INPUT {
            return Err(BridgeFailure::Frame);
        }
        self.pending.push(byte);
        Ok(None)
    }
    fn finish(&self) -> Result<(), BridgeFailure> {
        if self.pending.is_empty() {
            Ok(())
        } else {
            Err(BridgeFailure::Frame)
        }
    }
}

fn helper_main() -> Result<(), BridgeFailure> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let (pipe_name, expected_server) = helper_arguments(&args)?;
    let mut token = std::env::var(TOKEN_ENV).map_err(|_| BridgeFailure::Handshake)?;
    // The dedicated companion has not created any threads yet.
    std::env::remove_var(TOKEN_ENV);
    let secret = decode_secret(&token);
    unsafe { wipe(token.as_bytes_mut()) };
    let secret = secret?;
    unsafe {
        for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE] {
            let handle = GetStdHandle(id).map_err(|_| BridgeFailure::Pipe)?;
            if handle.is_invalid() || GetFileType(handle) != FILE_TYPE_PIPE {
                return Err(BridgeFailure::Pipe);
            }
        }
    }
    let name = wide(OsStr::new(&pipe_name))?;
    let pipe = Arc::new(unsafe {
        Handle::from_win(
            CreateFileW(
                PCWSTR(name.as_ptr()),
                CLIENT_ACCESS,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                None,
            )
            .map_err(|_| BridgeFailure::Pipe)?,
        )?
    });
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    unsafe {
        let mut actual_server = 0;
        GetNamedPipeServerProcessId(pipe.raw(), &mut actual_server)
            .map_err(|_| BridgeFailure::PeerIdentity)?;
        if actual_server != expected_server {
            return Err(BridgeFailure::PeerIdentity);
        }
    }
    let mut hello = [0u8; 40];
    hello[..8].copy_from_slice(HELLO);
    hello[8..].copy_from_slice(&secret.0);
    let mut write = Operation::new(pipe.clone())?;
    let result = handshake_transfer(&mut write, &mut hello, true, deadline, || Ok(()));
    wipe(&mut hello);
    result?;
    let mut ack = [0u8; 8];
    let mut read = Operation::new(pipe.clone())?;
    handshake_transfer(&mut read, &mut ack, false, deadline, || Ok(()))?;
    if &ack != ACK {
        return Err(BridgeFailure::Handshake);
    }
    drop(secret);
    drop(write);
    drop(read);

    let (input_tx, input_rx) = mpsc::sync_channel::<Vec<u8>>(1);
    let (input_done_tx, input_done_rx) = mpsc::sync_channel(1);
    let (output_tx, output_rx) = mpsc::sync_channel::<Vec<u8>>(1);
    let (output_done_tx, output_done_rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("naru-mcp-stdin".into())
        .spawn(move || {
            let outcome = (|| -> Result<(), BridgeFailure> {
                let stdin = io::stdin();
                let mut input = stdin.lock();
                let mut decoder = Lines::default();
                let mut bytes = [0u8; 4096];
                loop {
                    let size = input.read(&mut bytes).map_err(|_| BridgeFailure::Pipe)?;
                    if size == 0 {
                        return decoder.finish();
                    }
                    for byte in &bytes[..size] {
                        if let Some(frame) = decoder.push(*byte)? {
                            input_tx.send(frame).map_err(|_| BridgeFailure::Pipe)?;
                        }
                    }
                }
            })();
            let _ = input_done_tx.send(outcome);
        })
        .map_err(|_| BridgeFailure::Worker)?;
    thread::Builder::new()
        .name("naru-mcp-stdout".into())
        .spawn(move || {
            let stdout = io::stdout();
            let mut output = stdout.lock();
            while let Ok(frame) = output_rx.recv() {
                let result = output
                    .write_all(&frame)
                    .and_then(|_| output.write_all(b"\n"))
                    .and_then(|_| output.flush())
                    .map_err(|_| BridgeFailure::Pipe);
                let failed = result.is_err();
                if output_done_tx.send(result).is_err() || failed {
                    break;
                }
            }
        })
        .map_err(|_| BridgeFailure::Worker)?;
    // These pumps intentionally belong to the console companion process. Rust
    // cannot interrupt synchronous inherited pipe I/O; returning from main (or
    // the owner's job termination) reaps them, without unsafe thread termination.
    let mut reader = FrameReader::new(pipe.clone(), MAX_MCP_OUTPUT)?;
    let mut writer = FrameWriter::new(pipe, MAX_MCP_INPUT)?;
    let mut output_pending: Option<Instant> = None;
    let mut input_eof = false;
    let mut input_drained = false;
    // The GUI-owned job enforces the selected run's lower active/wall limits.
    let deadline = Instant::now() + WALL_TIME_LIMIT;
    loop {
        if !input_eof {
            match input_done_rx.try_recv() {
                Ok(outcome) => {
                    outcome?; // A truncated or invalid final line fails immediately.
                    input_eof = true;
                }
                Err(TryRecvError::Disconnected) => return Err(BridgeFailure::Pipe),
                Err(TryRecvError::Empty) => {}
            }
        }
        if Instant::now() >= deadline {
            return Err(BridgeFailure::Deadline);
        }
        writer.poll()?;
        if !writer.busy() {
            match input_rx.try_recv() {
                Ok(frame) => writer.enqueue(frame)?,
                Err(TryRecvError::Disconnected | TryRecvError::Empty) => input_drained = input_eof,
            }
        }
        if let Some(since) = output_pending {
            match output_done_rx.try_recv() {
                Ok(result) => {
                    result?;
                    output_pending = None;
                }
                Err(TryRecvError::Disconnected) => return Err(BridgeFailure::Pipe),
                Err(TryRecvError::Empty) if since.elapsed() >= IO_TIMEOUT => {
                    return Err(BridgeFailure::IoTimeout);
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        // Wait for the synchronous stdout write/flush to complete before
        // receiving another response or accepting peer EOF. This bounds even
        // a single blocked stdout frame and prevents successful early exit
        // from silently discarding a frame still owned by the output pump.
        if output_pending.is_none() {
            match reader.poll()? {
                ReadPoll::Pending => {}
                ReadPoll::Frame(frame) => {
                    output_tx.try_send(frame).map_err(|_| BridgeFailure::Pipe)?;
                    output_pending = Some(Instant::now());
                }
                ReadPoll::Closed => return Ok(()),
            }
        }
        if input_eof
            && input_drained
            && !writer.busy()
            && output_pending.is_none()
            && !reader.incomplete()
        {
            // Clean EOF stops accepting input, but a complete queued frame and
            // an already received response must finish their writes first.
            return Ok(());
        }
        thread::sleep(POLL);
    }
}

/// The console companion's only entry point. stdout is exclusively MCP NDJSON;
/// even early initialization failures are represented by a fixed exit code.
pub fn run_browser_mcp_helper() -> ExitCode {
    match helper_main() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(2),
    }
}

#[cfg(test)]
mod windows_fixtures {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/claude-agent/bridge_tests.rs"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_is_fixed_length_and_never_part_of_config_or_arguments() {
        let secret = Secret([0xa5; 32]);
        let decoded = decode_secret(&secret.hex()).unwrap();
        assert!(decoded.matches(&secret.0));
        assert!(!decoded.matches(&[0xa5; 31]));
        for bad in ["", "NARUMCP1", &"z".repeat(64), &"0".repeat(63)] {
            assert!(decode_secret(bad).is_err());
        }
        assert_eq!(CLIENT_ACCESS & 4, 0); // FILE_CREATE_PIPE_INSTANCE is forbidden.
    }

    #[test]
    fn argv_quoting_preserves_empty_quotes_and_trailing_slashes() {
        let quote =
            |text: &str| String::from_utf16(&quoted_argument(OsStr::new(text)).unwrap()).unwrap();
        assert_eq!(quote(""), "\"\"");
        assert_eq!(quote("a b"), "\"a b\"");
        assert_eq!(quote("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote("a\\"), "\"a\\\\\"");
        assert!(quoted_argument(OsStr::new("a\0b")).is_err());
    }

    #[test]
    fn final_environment_deduplicates_windows_keys_and_overrides_token() {
        let secret = Secret([0x35; 32]);
        let env = environment_block(
            &[
                ("Path".into(), "first".into()),
                ("PATH".into(), "second".into()),
                ("naru_mcp_token".into(), "untrusted".into()),
            ],
            Some(&secret),
        )
        .unwrap();
        let values: Vec<String> = env
            .0
            .split(|unit| *unit == 0)
            .filter(|value| !value.is_empty())
            .map(|value| String::from_utf16(value).unwrap())
            .collect();
        assert_eq!(values.len(), 2);
        assert!(values.contains(&"PATH=second".into()));
        assert!(values.contains(&format!("NARU_MCP_TOKEN={}", secret.hex())));
        assert_eq!(&env.0[env.0.len() - 2..], &[0, 0]);
        assert!(environment_block(&[("BAD=KEY".into(), "x".into())], Some(&secret)).is_err());
    }

    #[test]
    fn bounded_ndjson_rejects_truncation_overflow_and_invalid_utf8() {
        let mut decoder = Lines::default();
        let mut frames = Vec::new();
        for byte in "{\"한글\":true}\r\n{}\n".bytes() {
            if let Some(frame) = decoder.push(byte).unwrap() {
                frames.push(frame);
            }
        }
        assert_eq!(frames.len(), 2);
        decoder.finish().unwrap();
        decoder.push(b'{').unwrap();
        assert!(decoder.finish().is_err());
        let mut decoder = Lines::default();
        for _ in 0..MAX_MCP_INPUT {
            decoder.push(b'x').unwrap();
        }
        assert!(decoder.push(b'x').is_err());
        let mut decoder = Lines::default();
        decoder.push(0xff).unwrap();
        assert!(decoder.push(b'\n').is_err());
    }

    #[test]
    fn helper_routing_accepts_only_canonical_run_pipe_and_nonzero_pid() {
        let name = format!("{PIPE_PREFIX}{}", uuid::Uuid::nil());
        let args = [
            "--pipe".into(),
            name.into(),
            "--server-pid".into(),
            "42".into(),
        ];
        assert_eq!(helper_arguments(&args).unwrap().1, 42);
        let mut bad = args.clone();
        bad[1] = r"\\remote\pipe\NaruBrowser.Mcp.fake".into();
        assert!(helper_arguments(&bad).is_err());
        bad = args;
        bad[3] = "0".into();
        assert!(helper_arguments(&bad).is_err());
    }

    #[test]
    fn server_pipe_cannot_be_created_twice_and_pending_connect_cancels() {
        let name = format!("{PIPE_PREFIX}{}", uuid::Uuid::new_v4());
        let pipe = Arc::new(create_server_pipe(&name).unwrap());
        assert!(create_server_pipe(&name).is_err());
        let mut operation = Operation::new(pipe.clone()).unwrap();
        operation.connect().unwrap();
        assert!(matches!(operation.poll().unwrap(), IoPoll::Pending));
        drop(operation); // CancelIoEx + completion before OVERLAPPED/buffer drop.
        drop(pipe);
        assert!(create_server_pipe(&name).is_ok());
    }
}
