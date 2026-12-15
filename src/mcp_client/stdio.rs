//! The stdio transport (the specification, 4.6): the user's command runs
//! for the length of one connection, inside a Windows job object, so the
//! whole process tree ends with it.
//!
//! The process is created suspended, put into a job with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and `JOB_OBJECT_LIMIT_JOB_MEMORY`
//! (default 512 MiB, clamped to 128 MiB ..= 2 GiB) and only then resumed: a
//! child it starts is in the job from its first instruction. The job is
//! terminated when the connection ends or breaches frame/queue caps, and the
//! job handle closes with Naru, whatever happens to this thread.
//!
//! The messages are JSON-RPC, one per line (capped at 4 MiB per frame and
//! 16 MiB cumulative unconsumed receive queue). A line that is not JSON is
//! not a message and is skipped: servers do write other things to their output.
//!
//! Three threads serve the pipes of the process, one each. Whoever talks to
//! the server never waits for a pipe itself, only for a line with a time
//! limit: a server that neither reads nor writes holds nobody.

use super::{
    model::{parse_command_line, Values},
    protocol::{
        classify, notification_frame, request_frame, server_request_reply, Incoming, Wire,
        BAD_RESPONSE,
    },
    Failure, FailureKind,
};
use serde_json::Value;
use std::{
    collections::VecDeque,
    ffi::{OsStr, OsString},
    io::{BufRead, BufReader, Read, Write},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, HANDLE},
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_JOB_MEMORY,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
    },
};

/// Specification stream ceiling retained for shared transport constants; the
/// cumulative unconsumed receive queue shares this 16 MiB cap while each
/// individual stdio JSON-RPC frame is further capped at [`MAX_FRAME_BYTES`].
pub(super) const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum byte length of a single JSON-RPC frame on stdio (4 MiB).
pub(super) const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Maximum cumulative bytes buffered across unconsumed incoming lines (16 MiB).
pub(super) const MAX_QUEUED_BYTES: usize = MAX_LINE_BYTES;
const MAX_QUEUED_LINES: usize = 256;
const MAX_PENDING_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_QUEUED_FRAMES: usize = 64;

/// Default committed memory limit for an external MCP server job tree (512 MiB).
pub(super) const DEFAULT_JOB_MEMORY_BYTES: usize = 512 * 1024 * 1024;
/// Minimum configurable committed memory limit for an external MCP server job (128 MiB).
pub(super) const MIN_JOB_MEMORY_BYTES: usize = 128 * 1024 * 1024;
/// Maximum configurable committed memory limit for an external MCP server job (2 GiB).
pub(super) const MAX_JOB_MEMORY_BYTES: usize = 2 * 1024 * 1024 * 1024;

/// Optional server setting keys for overriding Job Object memory within `[128 MiB, 2 GiB]`.
const ENV_JOB_MEMORY_BYTES: &str = "NARU_MCP_JOB_MEMORY_BYTES";
const ENV_JOB_MEMORY_MIB: &str = "NARU_MCP_JOB_MEMORY_MIB";

/// What is kept of the standard error output.
pub(super) const MAX_STDERR_BYTES: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(20);
/// How long the end of the process tree is waited for after it was killed.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_SUSPENDED: u32 = 0x0000_0004;

const CLEANUP_FAILED: &str = "MCP 서버 프로세스의 종료를 확인하지 못했습니다.";
const ISOLATION_FAILED: &str = "MCP 서버 프로세스를 격리하지 못해 실행하지 않았습니다.";
const NOT_STARTED: &str = "MCP 서버를 시작하지 못했습니다.";
const INPUT_BACKLOG: &str = "MCP 서버가 입력을 충분히 읽지 않아 전송을 중단했습니다.";
const FRAME_TOO_LARGE: &str = "MCP 서버의 단일 JSON-RPC 프레임이 너무 큽니다(4MiB 초과).";
const QUEUE_TOO_LARGE: &str = "MCP 서버의 수신 대기 큐가 상한(16MiB)을 초과하여 연결을 종료했습니다.";

#[link(name = "ntdll")]
unsafe extern "system" {
    /// Resumes every thread of a process; here, the one thread of a process
    /// that was created suspended.
    fn NtResumeProcess(process: *mut core::ffi::c_void) -> i32;
}

pub(super) struct Target<'a> {
    pub command: &'a str,
    pub args: &'a [String],
    pub env: &'a Values,
}

pub(super) fn clamp_job_memory_bytes(configured: Option<usize>) -> usize {
    configured
        .unwrap_or(DEFAULT_JOB_MEMORY_BYTES)
        .clamp(MIN_JOB_MEMORY_BYTES, MAX_JOB_MEMORY_BYTES)
}

fn parse_configured_job_memory(configured: &Values) -> Option<usize> {
    for (key, value) in configured {
        if key.eq_ignore_ascii_case(ENV_JOB_MEMORY_BYTES) {
            if let Ok(bytes) = value.trim().parse::<usize>() {
                return Some(bytes);
            }
        }
        if key.eq_ignore_ascii_case(ENV_JOB_MEMORY_MIB) {
            if let Ok(mib) = value.trim().parse::<usize>() {
                return Some(mib.saturating_mul(1024 * 1024));
            }
        }
    }
    None
}

struct Job(OwnedHandle);

impl Job {
    fn with_memory_limit(configured_bytes: Option<usize>) -> Option<Self> {
        let memory_limit = clamp_job_memory_bytes(configured_bytes);
        unsafe {
            let handle = CreateJobObjectW(None, PCWSTR::null()).ok()?;
            if handle.is_invalid() {
                return None;
            }
            let job = Self(OwnedHandle::from_raw_handle(handle.0));
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_JOB_MEMORY;
            info.JobMemoryLimit = memory_limit;
            SetInformationJobObject(
                job.raw(),
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .ok()?;
            Some(job)
        }
    }

    fn raw(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    fn assign(&self, child: &Child) -> bool {
        unsafe { AssignProcessToJobObject(self.raw(), HANDLE(child.as_raw_handle())) }.is_ok()
    }

    fn terminate(&self) {
        let _ = unsafe { TerminateJobObject(self.raw(), 1) };
    }

    /// Processes of the job that are still alive; `None` when unknown.
    fn active(&self) -> Option<u32> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        unsafe {
            QueryInformationJobObject(
                Some(self.raw()),
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )
        }
        .ok()
        .map(|()| info.ActiveProcesses)
    }
}

enum Line {
    Message(Box<[u8]>),
    TooLong,
    QueueOverflow,
    Eof,
}

struct QueuedLine {
    bytes: Box<[u8]>,
    queued_bytes: Arc<AtomicUsize>,
}

impl QueuedLine {
    fn into_bytes(mut self) -> Box<[u8]> {
        let bytes = std::mem::take(&mut self.bytes);
        self.queued_bytes.fetch_sub(bytes.len(), Ordering::AcqRel);
        bytes
    }
}

impl Drop for QueuedLine {
    fn drop(&mut self) {
        if !self.bytes.is_empty() {
            self.queued_bytes
                .fetch_sub(self.bytes.len(), Ordering::AcqRel);
        }
    }
}

/// Bounded stdout receive queue backed by `mpsc::sync_channel` for slot
/// backpressure (`MAX_QUEUED_LINES`), enforcing `MAX_FRAME_BYTES` (4 MiB) per
/// frame and `MAX_QUEUED_BYTES` (16 MiB) cumulative unconsumed byte ceiling.
struct OutputQueue {
    sender: Mutex<Option<SyncSender<QueuedLine>>>,
    receiver: Mutex<Option<Receiver<QueuedLine>>>,
    queued_bytes: Arc<AtomicUsize>,
    terminal_fault: Mutex<Option<Line>>,
    eof: AtomicBool,
    discarded: AtomicBool,
}

impl Default for OutputQueue {
    fn default() -> Self {
        let (sender, receiver) = mpsc::sync_channel(MAX_QUEUED_LINES);
        Self {
            sender: Mutex::new(Some(sender)),
            receiver: Mutex::new(Some(receiver)),
            queued_bytes: Arc::new(AtomicUsize::new(0)),
            terminal_fault: Mutex::new(None),
            eof: AtomicBool::new(false),
            discarded: AtomicBool::new(false),
        }
    }
}

impl OutputQueue {
    fn trip_fault(&self, fault: Line) {
        {
            let mut slot = self
                .terminal_fault
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if slot.is_none() {
                *slot = Some(fault);
            }
        }
        // Drop the sender first so any blocked `recv_timeout` wakes immediately.
        let _ = self
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        // If no consumer holds `receiver` right now, immediately drop all queued
        // items so host memory returns to 0 even when the session is idle.
        if let Ok(mut receiver) = self.receiver.try_lock() {
            let _ = receiver.take();
        }
    }

    fn push(&self, line: Box<[u8]>) -> bool {
        if self.discarded.load(Ordering::Acquire) {
            return false;
        }
        if line.len() > MAX_FRAME_BYTES {
            self.trip_fault(Line::TooLong);
            return false;
        }
        let len = line.len();
        let mut current = self.queued_bytes.load(Ordering::Acquire);
        loop {
            let Some(next) = current
                .checked_add(len)
                .filter(|&next| next <= MAX_QUEUED_BYTES)
            else {
                self.trip_fault(Line::QueueOverflow);
                return false;
            };
            match self.queued_bytes.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        let item = QueuedLine {
            bytes: line,
            queued_bytes: Arc::clone(&self.queued_bytes),
        };
        let sender = self
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let Some(sender) = sender else {
            return false;
        };
        sender.send(item).is_ok()
    }

    fn finish(&self, end: Line) {
        match end {
            Line::Eof => {
                self.eof.store(true, Ordering::Release);
                let _ = self
                    .sender
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
            }
            Line::TooLong | Line::QueueOverflow => self.trip_fault(end),
            Line::Message(line) => {
                let _ = self.push(line);
            }
        }
    }

    fn take_fault(&self) -> Option<Line> {
        self.terminal_fault
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }

    fn next(&self, timeout: Duration) -> Option<Line> {
        if let Some(fault) = self.take_fault() {
            let _ = self
                .receiver
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            return Some(fault);
        }
        if self.discarded.load(Ordering::Acquire) {
            return None;
        }
        let mut guard = self
            .receiver
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let receiver = guard.as_ref()?;
        match receiver.recv_timeout(timeout) {
            Ok(item) => {
                if let Some(fault) = self.take_fault() {
                    drop(item);
                    let _ = guard.take();
                    return Some(fault);
                }
                Some(Line::Message(item.into_bytes()))
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(fault) = self.take_fault() {
                    let _ = guard.take();
                    return Some(fault);
                }
                None
            }
            Err(RecvTimeoutError::Disconnected) => {
                let _ = guard.take();
                if let Some(fault) = self.take_fault() {
                    return Some(fault);
                }
                if !self.discarded.load(Ordering::Acquire)
                    && self.eof.swap(false, Ordering::AcqRel)
                {
                    Some(Line::Eof)
                } else {
                    None
                }
            }
        }
    }

    fn discard(&self) {
        self.discarded.store(true, Ordering::Release);
        let _ = self
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        let _ = self
            .receiver
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        let _ = self
            .terminal_fault
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
    }

    #[cfg(test)]
    fn queued_bytes(&self) -> usize {
        self.queued_bytes.load(Ordering::Acquire)
    }
}

struct Frame {
    text: String,
    allocated: usize,
    pending_bytes: Arc<AtomicUsize>,
}

impl Drop for Frame {
    fn drop(&mut self) {
        self.pending_bytes
            .fetch_sub(self.allocated, Ordering::Relaxed);
    }
}

enum SendFrameError {
    TooLarge,
    Full,
    Closed,
}

struct FrameSender {
    sender: SyncSender<Frame>,
    pending_bytes: Arc<AtomicUsize>,
}

impl FrameSender {
    fn channel() -> (Self, Receiver<Frame>) {
        let (sender, receiver) = mpsc::sync_channel(MAX_QUEUED_FRAMES);
        let pending_bytes = Arc::new(AtomicUsize::new(0));
        (
            Self {
                sender,
                pending_bytes,
            },
            receiver,
        )
    }

    fn send(&mut self, mut text: String) -> Result<(), SendFrameError> {
        if text.len() > MAX_FRAME_BYTES {
            return Err(SendFrameError::TooLarge);
        }
        if text.capacity() > MAX_FRAME_BYTES {
            text.shrink_to_fit();
        }
        let allocated = text.capacity();
        // Only this sender adds bytes. The writer releases them after each
        // frame, including a frame still blocked on the pipe.
        if self
            .pending_bytes
            .load(Ordering::Relaxed)
            .saturating_add(allocated)
            > MAX_PENDING_FRAME_BYTES
        {
            return Err(SendFrameError::Full);
        }
        self.pending_bytes.fetch_add(allocated, Ordering::Relaxed);
        self.sender
            .try_send(Frame {
                text,
                allocated,
                pending_bytes: Arc::clone(&self.pending_bytes),
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => SendFrameError::Full,
                TrySendError::Disconnected(_) => SendFrameError::Closed,
            })
    }
}

/// The last bytes of the standard error output.
#[derive(Default)]
struct Tail(VecDeque<u8>);

impl Tail {
    fn push(&mut self, bytes: &[u8]) {
        self.0.extend(bytes);
        let extra = self.0.len().saturating_sub(MAX_STDERR_BYTES);
        self.0.drain(..extra);
    }
}

struct Process {
    child: Child,
    job: Arc<Job>,
    /// What is written to the standard input, in order; it closes when
    /// this is dropped.
    frames: Option<FrameSender>,
    /// The standard input could not be written to: the server closed it or
    /// is gone.
    input_closed: Arc<AtomicBool>,
    lines: Arc<OutputQueue>,
    tail: Arc<Mutex<Tail>>,
    /// Disconnects once all the pipe threads have finished.
    pipes_done: Receiver<()>,
    cancel: Arc<AtomicBool>,
    /// `initialize` was answered: an exit from now on is not a failed start.
    started: bool,
}

/// `~` and `~/...` with the user's folder in place of the tilde.
fn expand_home(text: &str, home: Option<&Path>) -> String {
    let Some(home) = home else {
        return text.to_owned();
    };
    if text == "~" {
        return home.to_string_lossy().into_owned();
    }
    match text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        Some(rest) => home.join(rest).to_string_lossy().into_owned(),
        None => text.to_owned(),
    }
}

/// The program and its arguments. A stored command that is an explicit
/// absolute path of an existing file is the program as a whole, blanks
/// included; anything else is split like a command line once more without
/// probing CWD. The stored arguments follow.
fn program_and_args(command: &str, args: &[String], home: Option<&Path>) -> (String, Vec<String>) {
    let command = expand_home(command.trim(), home);
    let candidate = Path::new(&command);
    let (program, mut all) = if candidate.is_absolute() && candidate.is_file() {
        (command, Vec::new())
    } else {
        let mut tokens = parse_command_line(&command).into_iter();
        (tokens.next().unwrap_or_default(), tokens.collect())
    };
    all.extend(args.iter().map(|arg| expand_home(arg, home)));
    (program, all)
}

const WINDOWS_MINIMAL_ENV: [&str; 17] = [
    "SystemRoot",
    "WINDIR",
    "SystemDrive",
    "ComSpec",
    "PATH",
    "PATHEXT",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "TEMP",
    "TMP",
];

fn valid_env_entry(key: &OsStr, value: &OsStr) -> bool {
    let key_str = key.to_string_lossy();
    let val_str = value.to_string_lossy();
    !key_str.is_empty() && !key_str.contains('=') && !key_str.contains('\0') && !val_str.contains('\0')
}

/// Keep only the minimal Windows paths common launchers require and overlay
/// the server's explicitly configured (DPAPI-decrypted) settings. Host
/// credentials, proxy variables and runtime loader hooks are never inherited.
fn child_environment(
    configured: &Values,
    mut inherited: impl FnMut(&str) -> Option<OsString>,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = Vec::new();
    let mut upsert = |key: OsString, value: OsString| {
        if !valid_env_entry(&key, &value) {
            return;
        }
        if let Some((existing_key, existing_val)) = env
            .iter_mut()
            .find(|(existing, _)| existing.eq_ignore_ascii_case(&key))
        {
            *existing_key = key;
            *existing_val = value;
        } else {
            env.push((key, value));
        }
    };

    for key in WINDOWS_MINIMAL_ENV {
        if let Some(value) = inherited(key) {
            upsert(OsString::from(key), value);
        }
    }
    for (key, value) in configured {
        if key.eq_ignore_ascii_case(ENV_JOB_MEMORY_BYTES)
            || key.eq_ignore_ascii_case(ENV_JOB_MEMORY_MIB)
        {
            continue;
        }
        upsert(OsString::from(key), OsString::from(value));
    }
    env
}

/// Resolve an explicit absolute path or a bare command name on absolute
/// folders of the child's PATH before spawning. Relative paths, drive-relative
/// paths and relative PATH entries are strictly refused so `CreateProcessW`
/// can never fall back to CWD or the application folder.
#[cfg(test)]
fn resolve_program(command: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    resolve_program_with_pathext(command, path, None)
}

fn resolve_program_with_pathext(
    command: &str,
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Option<PathBuf> {
    if command.is_empty() || command.contains('\0') {
        return None;
    }
    let extensions: Vec<String> = pathext
        .and_then(|raw| {
            let parsed: Vec<String> = raw
                .to_string_lossy()
                .split(';')
                .map(|ext| ext.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|ext| !ext.is_empty() && !ext.contains(['\\', '/', ':']))
                .collect();
            (!parsed.is_empty()).then_some(parsed)
        })
        .unwrap_or_else(|| {
            ["exe", "com", "cmd", "bat"]
                .into_iter()
                .map(String::from)
                .collect()
        });

    let find_file = |base: PathBuf| -> Option<PathBuf> {
        if !base.is_absolute() {
            return None;
        }
        if base.extension().is_some() {
            return base.is_file().then_some(base);
        }
        if let Some(found) = extensions
            .iter()
            .map(|extension| base.with_extension(extension))
            .find(|candidate| candidate.is_file())
        {
            return Some(found);
        }
        base.is_file().then_some(base)
    };

    let plain = Path::new(command);
    if plain.file_name() != Some(plain.as_os_str()) {
        if !plain.is_absolute() {
            return None;
        }
        return find_file(plain.to_path_buf());
    }
    std::env::split_paths(path?)
        .filter(|folder| folder.is_absolute())
        .find_map(|folder| find_file(folder.join(plain)))
}

fn read_lines(stdout: impl Read, lines: &OutputQueue) -> Line {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        let read = (&mut reader)
            .take(MAX_FRAME_BYTES as u64 + 1)
            .read_until(b'\n', &mut line);
        match read {
            Ok(0) | Err(_) => return Line::Eof,
            Ok(_) if line.len() > MAX_FRAME_BYTES => return Line::TooLong,
            Ok(_) if !line.trim_ascii().is_empty() => {
                if !lines.push(line.into_boxed_slice()) {
                    return Line::Eof;
                }
            }
            Ok(_) => {}
        }
    }
}

/// Writes the frames to the standard input of the server, one per line,
/// until there are no more of them; the input closes with the end of this.
fn write_frames(mut input: impl Write, frames: Receiver<Frame>, closed: &AtomicBool) {
    for frame in frames {
        let written = input
            .write_all(frame.text.as_bytes())
            .and_then(|()| input.write_all(b"\n"))
            .and_then(|()| input.flush());
        if written.is_err() {
            closed.store(true, Ordering::Release);
            return;
        }
    }
}

impl Process {
    fn spawn(target: &Target, cancel: Arc<AtomicBool>) -> Result<Self, Failure> {
        let start_failure = |text: String| Failure::new(FailureKind::StdioStart, text);
        let command_failure =
            |error: std::io::Error| start_failure(format!("명령을 실행하지 못했습니다: {error}"));
        let configured_memory = parse_configured_job_memory(target.env);
        let job = Arc::new(
            Job::with_memory_limit(configured_memory)
                .ok_or_else(|| start_failure(ISOLATION_FAILED.into()))?,
        );
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let (program, args) = program_and_args(target.command, target.args, home.as_deref());
        let env = child_environment(target.env, |key| std::env::var_os(key));
        let path = env
            .iter()
            .rev()
            .find(|(key, _)| key.eq_ignore_ascii_case(OsStr::new("PATH")))
            .map(|(_, value)| value.as_os_str());
        let pathext = env
            .iter()
            .rev()
            .find(|(key, _)| key.eq_ignore_ascii_case(OsStr::new("PATHEXT")))
            .map(|(_, value)| value.as_os_str());
        let program = resolve_program_with_pathext(&program, path, pathext).ok_or_else(|| {
            command_failure(std::io::Error::from_raw_os_error(
                ERROR_FILE_NOT_FOUND.0 as i32,
            ))
        })?;
        debug_assert!(program.is_absolute());
        let mut command = Command::new(program);
        command
            .args(args)
            .env_clear()
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        let mut child = command.spawn().map_err(command_failure)?;
        // Still suspended: it has not run and has no children.
        let resumed =
            job.assign(&child) && unsafe { NtResumeProcess(child.as_raw_handle().cast()) } >= 0;
        if !resumed {
            job.terminate();
            let _ = child.kill();
            let _ = child.wait();
            return Err(start_failure(ISOLATION_FAILED.into()));
        }
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let mut stderr = child.stderr.take().expect("stderr is piped");
        let (frame_sender, frames) = FrameSender::channel();
        let lines = Arc::new(OutputQueue::default());
        let stdout_queue = Arc::clone(&lines);
        let stdout_job = Arc::clone(&job);
        let (done, pipes_done) = mpsc::channel::<()>();
        let stdin_done = done.clone();
        let stdout_done = done.clone();
        let tail = Arc::new(Mutex::new(Tail::default()));
        let shared = tail.clone();
        let input_closed = Arc::new(AtomicBool::new(false));
        let closed = input_closed.clone();
        let mut process = Self {
            child,
            job,
            frames: Some(frame_sender),
            input_closed,
            lines,
            tail,
            pipes_done,
            cancel,
            started: false,
        };
        // The threads of the pipes end when the pipes close, which they do
        // at the latest when the job is terminated. A write that a server
        // does not take holds the writer only.
        let readers = std::thread::Builder::new()
            .name("naru-mcp-stdin".into())
            .spawn(move || {
                let _done = stdin_done;
                write_frames(stdin, frames, &closed);
            })
            .and_then(|_| {
                std::thread::Builder::new()
                    .name("naru-mcp-stdout".into())
                    .spawn(move || {
                        let _done = stdout_done;
                        let end = read_lines(stdout, &stdout_queue);
                        let fatal = matches!(end, Line::TooLong | Line::QueueOverflow)
                            || stdout_queue
                                .terminal_fault
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .is_some();
                        stdout_queue.finish(end);
                        if fatal {
                            stdout_job.terminate();
                        }
                    })
            })
            .and_then(|_| {
                std::thread::Builder::new()
                    .name("naru-mcp-stderr".into())
                    .spawn(move || {
                        let _done = done;
                        let mut buffer = [0u8; 4096];
                        while let Ok(read @ 1..) = stderr.read(&mut buffer) {
                            shared
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .push(&buffer[..read]);
                        }
                    })
            });
        if readers.is_err() {
            process.close(Duration::ZERO);
            return Err(start_failure(NOT_STARTED.into()));
        }
        Ok(process)
    }

    fn exited(&mut self) -> Failure {
        let limit = Instant::now() + Duration::from_millis(500);
        let text = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    break match status.code() {
                        Some(code) => format!(
                            "MCP 서버가 응답을 마치기 전에 종료되었습니다(종료 코드 {code})."
                        ),
                        None => "MCP 서버가 응답을 마치기 전에 종료되었습니다.".into(),
                    }
                }
                Ok(None) if Instant::now() < limit => std::thread::sleep(POLL),
                _ => break "MCP 서버가 응답을 마치기 전에 출력을 닫았습니다.".into(),
            }
        };
        let kind = if self.started {
            FailureKind::Other
        } else {
            FailureKind::StdioStart
        };
        Failure::new(kind, text)
    }

    /// Hands a frame to the writer of the standard input and does not wait
    /// for the server to take it. A server that is gone is found out here
    /// or, when this frame is the first it did not take, where its answer
    /// is waited for.
    fn send(&mut self, frame: String) -> Result<(), Failure> {
        let Some(frames) = self
            .frames
            .as_mut()
            .filter(|_| !self.input_closed.load(Ordering::Acquire))
        else {
            return Err(self.exited());
        };
        match frames.send(frame) {
            Ok(()) => Ok(()),
            Err(SendFrameError::TooLarge) => {
                self.lines.discard();
                self.job.terminate();
                Err(Failure::other(FRAME_TOO_LARGE))
            }
            Err(SendFrameError::Full) => {
                self.lines.discard();
                self.job.terminate();
                Err(Failure::other(INPUT_BACKLOG))
            }
            Err(SendFrameError::Closed) => Err(self.exited()),
        }
    }

    fn next_line(&mut self, deadline: Instant) -> Result<Box<[u8]>, Failure> {
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(Failure::cancelled());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Failure::timeout());
            }
            match self.lines.next(left.min(POLL)) {
                Some(Line::Message(line)) => return Ok(line),
                Some(Line::TooLong) => {
                    self.lines.discard();
                    self.job.terminate();
                    return Err(Failure::other(FRAME_TOO_LARGE));
                }
                Some(Line::QueueOverflow) => {
                    self.lines.discard();
                    self.job.terminate();
                    return Err(Failure::other(QUEUE_TOO_LARGE));
                }
                Some(Line::Eof) => return Err(self.exited()),
                // What was asked last did not reach the server: its input
                // is closed, and nothing is written after a frame that
                // failed.
                None if self.input_closed.load(Ordering::Acquire) => return Err(self.exited()),
                None => {}
            }
        }
    }

    /// Ends the process tree and returns whether it is known to be gone. A
    /// server that leaves by itself when its input closes gets `grace`.
    fn close(&mut self, grace: Duration) -> bool {
        // The writer closes the input once it has written what it was
        // handed. One that a server holds ends with the job.
        drop(self.frames.take());
        // Drain output during the grace period so the process can finish
        // writing and exit even if the queue filled before close.
        self.lines.discard();
        let limit = Instant::now() + grace;
        while !self.cancel.load(Ordering::Acquire)
            && self.job.active() != Some(0)
            && Instant::now() < limit
        {
            std::thread::sleep(POLL / 2);
        }
        self.job.terminate();
        let limit = Instant::now() + CLEANUP_TIMEOUT;
        loop {
            let reaped = matches!(self.child.try_wait(), Ok(Some(_)));
            if reaped && self.job.active() == Some(0) {
                break;
            }
            if Instant::now() >= limit {
                return false;
            }
            std::thread::sleep(POLL / 2);
        }
        // The server's pipe handles are closed. Let the workers finish and
        // collect remaining stderr before returning the diagnostic tail.
        let _ = self.pipes_done.recv_timeout(Duration::from_secs(1));
        true
    }

    fn tail(&self) -> Vec<u8> {
        self.tail
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .0
            .iter()
            .copied()
            .collect()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.lines.discard();
        self.job.terminate();
    }
}

impl Wire for Process {
    fn request(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let deadline = Instant::now() + timeout;
        self.send(request_frame(id, method, &params))?;
        loop {
            let line = self.next_line(deadline)?;
            // Not JSON: not a message.
            let text = String::from_utf8_lossy(&line);
            let Ok(message) = serde_json::from_str::<Value>(text.trim()) else {
                continue;
            };
            match classify(&message, id, method) {
                Incoming::Result(result) => return Ok(result),
                Incoming::Error(error) => return Err(Failure::new(FailureKind::Refused, error)),
                Incoming::ServerRequest { id, method } => {
                    self.send(server_request_reply(&id, &method))?;
                }
                Incoming::Other => {}
                // Only what claims to answer this request can fail it.
                Incoming::Malformed => {
                    if message.get("id").and_then(Value::as_u64) == Some(id) {
                        return Err(Failure::other(BAD_RESPONSE));
                    }
                }
            }
        }
    }

    fn notify(&mut self, method: &str, params: Option<Value>) -> Result<(), Failure> {
        self.send(notification_frame(method, params.as_ref()))
    }

    fn negotiated(&mut self, _version: &str) {
        self.started = true;
    }
}

/// Runs the command, lets `exchange` talk to it and ends the process tree.
/// Returns the result and the end of the standard error output as it came.
pub(super) fn run<T>(
    target: &Target,
    cancel: Arc<AtomicBool>,
    grace: Duration,
    exchange: impl FnOnce(&mut dyn Wire) -> Result<T, Failure>,
) -> (Result<T, Failure>, Vec<u8>) {
    let mut process = match Process::spawn(target, cancel) {
        Ok(process) => process,
        Err(failure) => return (Err(failure), Vec::new()),
    };
    let result = exchange(&mut process);
    let gone = process.close(grace);
    let tail = process.tail();
    match (result, gone) {
        (Ok(_), false) => (Err(Failure::other(CLEANUP_FAILED)), tail),
        (result, _) => (result, tail),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        protocol,
        test_support::{assert_gone, fake_server, FakeMode, TestDir},
    };
    use super::*;
    use serde_json::{json, Map};

    #[test]
    fn a_bare_command_name_is_found_like_the_shell_finds_it() {
        let folder = TestDir::new();
        let other = folder.0.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(folder.0.join("launcher.cmd"), "@echo off\r\n").unwrap();
        std::fs::write(other.join("launcher.exe"), "").unwrap();
        std::fs::write(other.join("tool.bat"), "").unwrap();
        let path = std::env::join_paths([folder.0.clone(), other.clone()]).unwrap();
        let resolve = |command: &str| resolve_program(command, Some(&path));
        // The first folder of PATH wins, whatever the extension.
        assert_eq!(resolve("launcher"), Some(folder.0.join("launcher.cmd")));
        assert_eq!(resolve("tool"), Some(other.join("tool.bat")));
        assert_eq!(resolve("launcher.exe"), Some(other.join("launcher.exe")));
        assert_eq!(resolve("missing"), None);
        assert_eq!(resolve_program("launcher", None), None);
        assert_eq!(resolve_program("launcher", Some(OsStr::new("."))), None);
        assert_eq!(
            resolve_program(&folder.0.join("launcher").to_string_lossy(), None),
            Some(folder.0.join("launcher.cmd"))
        );
    }

    #[test]
    fn resolve_program_rejects_cwd_and_relative_paths_without_spawning() {
        let dir = TestDir::new();
        let canary = dir.0.join("hijacked.txt");
        let decoy = dir.0.join("naru_cwd_hijack_probe.cmd");
        std::fs::write(
            &decoy,
            format!("@echo off\r\necho hijacked > \"{}\"\r\n", canary.display()),
        )
        .unwrap();

        // Relative paths, parent traversal, root-relative and drive-relative paths must be rejected.
        for bad in [
            "",
            ".\\naru_cwd_hijack_probe.cmd",
            "./naru_cwd_hijack_probe.cmd",
            "..\\naru_cwd_hijack_probe.cmd",
            "sub\\naru_cwd_hijack_probe.cmd",
            "\\naru_cwd_hijack_probe.cmd",
            "C:naru_cwd_hijack_probe.cmd",
            "naru_cwd_hijack_probe\0.cmd",
        ] {
            assert_eq!(
                resolve_program(bad, Some(dir.0.as_os_str())),
                None,
                "must reject non-absolute path {bad:?}"
            );
        }

        // Relative PATH entries (`.`, `..`, `sub`) are ignored even if the file exists.
        let relative_paths = std::env::join_paths([Path::new("."), Path::new(".."), Path::new("sub")]).unwrap();
        assert_eq!(
            resolve_program("naru_cwd_hijack_probe", Some(&relative_paths)),
            None
        );

        // `stdio::run` with a missing PATH entry or relative command fails before CreateProcessW.
        for command in [
            "naru_cwd_hijack_probe",
            ".\\naru_cwd_hijack_probe.cmd",
            "C:naru_cwd_hijack_probe.cmd",
        ] {
            let env = Values::from([("PATH".into(), ".".into())]);
            let target = Target {
                command,
                args: &[],
                env: &env,
            };
            let (result, _) = run(
                &target,
                Arc::new(AtomicBool::new(false)),
                Duration::ZERO,
                |_wire| Ok(()),
            );
            let failure = result.expect_err("must fail before CreateProcessW");
            assert_eq!(failure.kind, FailureKind::StdioStart);
            assert!(
                !canary.exists(),
                "CWD hijack canary must never be created for {command:?}"
            );
        }
    }

    #[test]
    fn child_environment_passes_only_windows_defaults_and_explicit_settings() {
        let inherited = Values::from([
            ("PATH".into(), r"C:\bin".into()),
            ("SystemRoot".into(), r"C:\Windows".into()),
            ("WINDIR".into(), r"C:\Windows".into()),
            ("SystemDrive".into(), "C:".into()),
            ("PATHEXT".into(), ".COM;.EXE;.BAT;.CMD".into()),
            ("TEMP".into(), r"D:\tmp".into()),
            ("TMP".into(), r"D:\tmp".into()),
            ("NODE_OPTIONS".into(), "fixture-loader".into()),
            ("PYTHONPATH".into(), "fixture-module-path".into()),
            ("HTTP_PROXY".into(), "http://127.0.0.1:8888".into()),
            ("HTTPS_PROXY".into(), "http://127.0.0.1:8888".into()),
            ("ALL_PROXY".into(), "socks5://127.0.0.1:9999".into()),
            ("OPENAI_API_KEY".into(), "fixture-openai-key".into()),
            ("ANTHROPIC_API_KEY".into(), "fixture-parent-key".into()),
            ("NARU_MCP_TOKEN".into(), "fixture-parent-token".into()),
        ]);
        let configured = Values::from([
            ("Path".into(), r"D:\bin".into()),
            ("NARU_MCP_TOKEN".into(), "fixture-configured-token".into()),
            (ENV_JOB_MEMORY_MIB.into(), "256".into()),
        ]);
        let env = child_environment(&configured, |key| inherited.get(key).map(OsString::from));
        // Case-insensitive override replaces inherited `PATH` in place without duplicates.
        assert_eq!(
            env.iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(OsStr::new("PATH")))
                .count(),
            1
        );
        let mut command = Command::new("fixture.exe");
        command.env_clear().envs(env);
        let value = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| key.eq_ignore_ascii_case(OsStr::new(name)))
                .and_then(|(_, value)| value)
                .and_then(OsStr::to_str)
        };
        assert_eq!(value("PATH"), Some(r"D:\bin"));
        assert_eq!(value("SystemRoot"), Some(r"C:\Windows"));
        assert_eq!(value("WINDIR"), Some(r"C:\Windows"));
        assert_eq!(value("SystemDrive"), Some("C:"));
        assert_eq!(value("PATHEXT"), Some(".COM;.EXE;.BAT;.CMD"));
        assert_eq!(value("TEMP"), Some(r"D:\tmp"));
        assert_eq!(value("TMP"), Some(r"D:\tmp"));
        assert_eq!(value("NARU_MCP_TOKEN"), Some("fixture-configured-token"));
        for blocked in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NODE_OPTIONS",
            "PYTHONPATH",
            ENV_JOB_MEMORY_MIB,
        ] {
            assert_eq!(value(blocked), None, "{blocked} must not leak to child");
        }
    }

    #[test]
    fn real_spawned_child_receives_clean_isolated_environment() {
        let dir = TestDir::new();
        let inspector = dir.0.join("dump_env.cmd");
        std::fs::write(
            &inspector,
            "@echo off\r\n\
             echo SYSROOT=%SystemRoot% 1>&2\r\n\
             echo EXPLICIT=%NARU_EXPLICIT_SECRET% 1>&2\r\n\
             echo LEAK=%CARGO_MANIFEST_DIR% 1>&2\r\n\
             exit /b 7\r\n",
        )
        .unwrap();

        // Confirm our own host test process DOES have CARGO_MANIFEST_DIR set so stripping is proven.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let env = Values::from([("NARU_EXPLICIT_SECRET".into(), "only-for-this-mcp".into())]);
        let command = inspector.to_string_lossy().into_owned();
        let target = Target {
            command: &command,
            args: &[],
            env: &env,
        };
        let (result, raw_stderr) = run(
            &target,
            Arc::new(AtomicBool::new(false)),
            Duration::from_millis(100),
            |wire| wire.request(1, "initialize", json!({}), Duration::from_secs(3)),
        );
        assert!(result.is_err());
        let stderr = String::from_utf8_lossy(&raw_stderr);
        assert!(stderr.contains("EXPLICIT=only-for-this-mcp"), "{stderr}");
        assert!(stderr.contains("LEAK= \r\n") || stderr.contains("LEAK=\r\n"), "{stderr}");
        assert!(!stderr.contains("NaruBrowser"), "{stderr}");
    }

    #[test]
    fn the_job_limits_commit_to_512_mib_by_default_and_clamps_to_128_mib_2_gib() {
        assert_eq!(DEFAULT_JOB_MEMORY_BYTES, 512 * 1024 * 1024);
        assert_eq!(MIN_JOB_MEMORY_BYTES, 128 * 1024 * 1024);
        assert_eq!(MAX_JOB_MEMORY_BYTES, 2 * 1024 * 1024 * 1024);

        assert_eq!(clamp_job_memory_bytes(None), 512 * 1024 * 1024);
        assert_eq!(clamp_job_memory_bytes(Some(0)), 128 * 1024 * 1024);
        assert_eq!(
            clamp_job_memory_bytes(Some(32 * 1024 * 1024)),
            128 * 1024 * 1024
        );
        assert_eq!(
            clamp_job_memory_bytes(Some(768 * 1024 * 1024)),
            768 * 1024 * 1024
        );
        assert_eq!(clamp_job_memory_bytes(Some(usize::MAX)), 2 * 1024 * 1024 * 1024);

        assert_eq!(
            parse_configured_job_memory(&Values::from([(ENV_JOB_MEMORY_MIB.into(), "256".into())])),
            Some(256 * 1024 * 1024)
        );
        assert_eq!(
            parse_configured_job_memory(&Values::from([(
                ENV_JOB_MEMORY_BYTES.into(),
                "300000000".into()
            )])),
            Some(300_000_000)
        );

        let check_kernel_limit = |configured: Option<usize>, expected: usize| {
            let job = Job::with_memory_limit(configured).unwrap();
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            unsafe {
                QueryInformationJobObject(
                    Some(job.raw()),
                    JobObjectExtendedLimitInformation,
                    (&mut info as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    None,
                )
            }
            .unwrap();
            let flags = info.BasicLimitInformation.LimitFlags;
            assert_eq!(
                flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            );
            assert_eq!(
                flags & JOB_OBJECT_LIMIT_JOB_MEMORY,
                JOB_OBJECT_LIMIT_JOB_MEMORY
            );
            assert_eq!(info.JobMemoryLimit, expected);
        };

        check_kernel_limit(None, DEFAULT_JOB_MEMORY_BYTES);
        check_kernel_limit(Some(16 * 1024 * 1024), MIN_JOB_MEMORY_BYTES);
        check_kernel_limit(Some(768 * 1024 * 1024), 768 * 1024 * 1024);
        check_kernel_limit(Some(8 * 1024 * 1024 * 1024), MAX_JOB_MEMORY_BYTES);
    }

    #[test]
    fn a_stored_command_is_a_file_as_a_whole_or_a_command_line() {
        let folder = TestDir::new();
        std::fs::create_dir_all(folder.0.join("bin dir")).unwrap();
        let file = folder.0.join("bin dir").join("my server.cmd");
        std::fs::write(&file, "@echo off\r\n").unwrap();
        let home = Some(folder.0.as_path());
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let args = ["--data".to_owned(), "~/data dir".to_owned(), "~".to_owned()];

        // An absolute path with blanks that exists runs as it is.
        assert_eq!(
            program_and_args(&text(&file), &args, home),
            (
                text(&file),
                vec![
                    "--data".into(),
                    text(&folder.0.join("data dir")),
                    text(&folder.0)
                ]
            )
        );
        // The tilde is the user's folder.
        assert_eq!(
            program_and_args("~/bin dir/my server.cmd", &[], home).0,
            text(&folder.0.join("bin dir/my server.cmd"))
        );
        // Anything else is a command line, split once more.
        assert_eq!(
            program_and_args("npx -y '@example/mcp server'", &["--flag".to_owned()], home),
            (
                "npx".into(),
                vec!["-y".into(), "@example/mcp server".into(), "--flag".into()]
            )
        );
        assert_eq!(
            program_and_args("~other/x", &[], home),
            ("~other/x".into(), Vec::new())
        );
        assert_eq!(expand_home("~/x", None), "~/x");
    }

    #[test]
    fn frames_are_written_one_per_line_until_the_input_fails() {
        /// Takes `limit` bytes and is a broken pipe after that.
        struct Sink(Arc<Mutex<Vec<u8>>>, usize);
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                let mut written = self.0.lock().unwrap();
                if written.len() + bytes.len() > self.1 {
                    return Err(std::io::ErrorKind::BrokenPipe.into());
                }
                written.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let run = |limit: usize| {
            let written = Arc::new(Mutex::new(Vec::new()));
            let closed = AtomicBool::new(false);
            let (mut sender, frames) = FrameSender::channel();
            for frame in ["{\"a\":1}", "{\"b\":2}", "{\"c\":3}"] {
                assert!(sender.send(frame.to_owned()).is_ok());
            }
            drop(sender);
            write_frames(Sink(written.clone(), limit), frames, &closed);
            let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
            (text, closed.load(Ordering::Acquire))
        };
        assert_eq!(
            run(usize::MAX),
            ("{\"a\":1}\n{\"b\":2}\n{\"c\":3}\n".to_owned(), false)
        );
        // The pipe broke at the second frame: nothing more is written.
        assert_eq!(run(10), ("{\"a\":1}\n".to_owned(), true));
    }

    #[test]
    fn stdin_backlog_enforces_4_mib_frame_cap_and_16_mib_pending_cap() {
        let (mut sender, frames) = FrameSender::channel();
        assert!(matches!(
            sender.send("x".repeat(MAX_FRAME_BYTES + 1)),
            Err(SendFrameError::TooLarge)
        ));
        assert_eq!(sender.pending_bytes.load(Ordering::Relaxed), 0);

        for _ in 0..MAX_QUEUED_FRAMES {
            assert!(sender.send("x".to_owned()).is_ok());
        }
        assert!(matches!(
            sender.send("x".to_owned()),
            Err(SendFrameError::Full)
        ));
        drop(frames);
        assert_eq!(sender.pending_bytes.load(Ordering::Relaxed), 0);
        assert!(matches!(
            sender.send("x".to_owned()),
            Err(SendFrameError::Closed)
        ));
        assert_eq!(sender.pending_bytes.load(Ordering::Relaxed), 0);

        // Four 4 MiB frames reach the 16 MiB pending ceiling; even while the
        // writer holds the first popped frame in flight, a 5th byte is refused.
        let (mut sender, frames) = FrameSender::channel();
        for _ in 0..(MAX_PENDING_FRAME_BYTES / MAX_FRAME_BYTES) {
            assert!(sender.send("x".repeat(MAX_FRAME_BYTES)).is_ok());
        }
        let writing = frames.try_recv().unwrap();
        assert!(matches!(
            sender.send("x".to_owned()),
            Err(SendFrameError::Full)
        ));
        drop(writing);
        assert!(sender.send("x".to_owned()).is_ok());
    }

    #[test]
    fn the_tail_keeps_the_last_64_kib_only() {
        let mut tail = Tail::default();
        tail.push(&vec![b'a'; MAX_STDERR_BYTES]);
        tail.push(b"end");
        assert_eq!(tail.0.len(), MAX_STDERR_BYTES);
        assert_eq!(
            tail.0.iter().rev().take(3).copied().collect::<Vec<_>>(),
            b"dne"
        );
    }

    #[test]
    fn lines_are_split_and_a_single_frame_over_4_mib_ends_reading_without_oom() {
        let lines = OutputQueue::default();
        lines.finish(read_lines(&b"{\"a\":1}\r\n\n  {\"b\":2}"[..], &lines));
        for expected in [r#"{"a":1}"#, r#"{"b":2}"#] {
            let Some(Line::Message(line)) = lines.next(Duration::ZERO) else {
                panic!("missing output line");
            };
            assert_eq!(String::from_utf8_lossy(&line).trim(), expected);
        }
        assert!(matches!(lines.next(Duration::ZERO), Some(Line::Eof)));
        assert_eq!(lines.queued_bytes(), 0);

        // Newline-less stream exceeding 4 MiB stops at MAX_FRAME_BYTES + 1.
        let oversized = OutputQueue::default();
        oversized.finish(read_lines(&vec![b'x'; MAX_FRAME_BYTES + 2][..], &oversized));
        assert!(matches!(oversized.next(Duration::ZERO), Some(Line::TooLong)));
        assert_eq!(oversized.queued_bytes(), 0);
    }

    #[test]
    fn cumulative_receive_queue_over_16_mib_trips_overflow_and_frees_memory() {
        let lines = OutputQueue::default();
        // Four 4 MiB frames reach 16 MiB exactly and succeed.
        for _ in 0..4 {
            assert!(lines.push(vec![b'a'; MAX_FRAME_BYTES].into_boxed_slice()));
        }
        assert_eq!(lines.queued_bytes(), MAX_QUEUED_BYTES);

        // One more byte exceeds 16 MiB: rejected immediately, and buffered
        // items are dropped so host RAM returns to 0 even before consumer polls.
        assert!(!lines.push(Box::new(*b"b")));
        assert_eq!(lines.queued_bytes(), 0);
        assert!(matches!(
            lines.next(Duration::ZERO),
            Some(Line::QueueOverflow)
        ));
    }

    #[test]
    fn the_output_queue_backpressures_at_slot_limit_and_close_releases_it() {
        let lines = Arc::new(OutputQueue::default());
        for _ in 0..MAX_QUEUED_LINES {
            assert!(lines.push(Box::new(*b"x")));
        }
        let stdout_queue = Arc::clone(&lines);
        let (entered, pending) = mpsc::channel();
        let (sent, output) = mpsc::channel();
        let producer = std::thread::spawn(move || {
            entered.send(()).unwrap();
            let _ = stdout_queue.push(Box::new(*b"y"));
            sent.send(()).unwrap();
            let _ = stdout_queue.push(Box::new(*b"z"));
        });
        pending.recv_timeout(Duration::from_secs(1)).unwrap();
        let blocked = output.recv_timeout(POLL).is_err();
        let first = lines.next(Duration::ZERO);
        let resumed = output.recv_timeout(Duration::from_secs(1)).is_ok();
        lines.discard();
        producer.join().unwrap();
        assert!(blocked);
        assert!(matches!(first, Some(Line::Message(line)) if line.len() == 1));
        assert!(resumed);
        assert_eq!(lines.queued_bytes(), 0);
        assert!(lines.next(Duration::ZERO).is_none());
    }

    #[test]
    fn oversized_response_from_real_child_kills_job_and_returns_frame_error() {
        let exe = fake_server().to_string_lossy().into_owned();
        let args = [FakeMode::ToolsRich.arg().to_owned()];
        let env = Values::new();
        let target = Target {
            command: &exe,
            args: &args,
            env: &env,
        };
        let mut big_args = Map::new();
        big_args.insert("bytes".into(), json!(MAX_FRAME_BYTES + 256 * 1024));
        let (result, raw_stderr) = run(
            &target,
            Arc::new(AtomicBool::new(false)),
            Duration::from_millis(200),
            |wire| {
                protocol::initialize(wire, Duration::from_secs(10))?;
                protocol::call_tool(wire, 2, "big", &big_args, Duration::from_secs(10))
            },
        );
        let failure = result.expect_err("response > 4 MiB must fail");
        assert_eq!(failure.kind, FailureKind::Other);
        assert_eq!(failure.text, FRAME_TOO_LARGE);
        let stderr = String::from_utf8_lossy(&raw_stderr);
        assert_gone(&stderr, 1);
    }
}
