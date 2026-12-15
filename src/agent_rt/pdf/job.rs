//! One program in a process of its own, inside a Windows job object that
//! bounds what it can cost the computer.
//!
//! The process is created inside the job (`PROC_THREAD_ATTRIBUTE_JOB_LIST`),
//! so it never runs outside of it, and the job
//!
//! - limits the memory the process may commit: an allocation beyond it
//!   fails in that process, and nowhere else;
//! - allows one process: what it tries to start does not start, and there
//!   is no flag that lets it leave the job;
//! - ends the process when its last handle closes, which happens at the
//!   latest when this process ends, however it ends;
//! - ends it without an error window when it crashes.
//!
//! Of the handles of this process the new one gets exactly one, the writing
//! end of the pipe that is its standard output
//! (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`). It has no standard input and no
//! standard error, no console window, and of the environment only
//! `SystemRoot`.
//!
//! [`run`] waits on its own thread and starts no other: it takes what is in
//! the pipe, looks at the process, at the stop signal and at the clock, and
//! ends the job when one of them says so. It never waits for the pipe to
//! close. Another thread of this process may start a program of its own at
//! the same moment and hand it this pipe by accident (a process started
//! without a handle list inherits every inheritable handle there is); the
//! end of the output is therefore the end of the process.

use crate::agent_rt::clock::CancelToken;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::time::{Duration, Instant};
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::ReadFile;
use windows::Win32::System::JobObjects::{
    CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY,
};
use windows::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, UpdateProcThreadAttribute, WaitForSingleObject,
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

/// How long the wait sleeps when the process has written nothing new.
const POLL: Duration = Duration::from_millis(10);
/// How long the end of a process is waited for after its job was ended.
/// The system ends it without asking it; this is the time that takes.
const END_TIMEOUT_MS: u32 = 5_000;
/// The exit code of a process that was ended from here. Nobody reads it.
const ENDED_EXIT: u32 = 1;
/// What the pipe is asked to hold, so that a long answer is not passed
/// through it in slices of the poll.
const PIPE_BYTES: u32 = 1024 * 1024;
/// The longest command line Windows takes, in UTF-16 units with the zero.
const MAX_COMMAND_LINE: usize = 32_767;

/// What the process may cost.
#[derive(Clone, Copy, Debug)]
pub(super) struct Caps {
    /// The memory it may commit, in bytes.
    pub memory: usize,
    /// From before its start to its end.
    pub budget: Duration,
    /// The most it may write to its standard output, in bytes.
    pub max_output: usize,
}

/// How a run ended. Whatever it says, the process is gone.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum End {
    /// By itself, with this exit code and with all it wrote.
    Exited {
        code: u32,
        output: Vec<u8>,
        /// The most memory it had committed, as the job counted it.
        #[cfg(test)]
        peak_memory: usize,
    },
    /// Ended from here: it ran longer than its budget.
    TimedOut,
    /// Ended from here: the run was stopped.
    Stopped,
    /// Ended from here: it wrote more than it may.
    TooMuchOutput,
}

/// The process could not be started inside its job. Nothing is running.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct NotStarted;

fn owned(handle: HANDLE) -> Result<OwnedHandle, NotStarted> {
    if handle.is_invalid() {
        return Err(NotStarted);
    }
    // SAFETY: the handle was just returned to this code, which owns it.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

fn wide(text: &OsStr) -> Result<Vec<u16>, NotStarted> {
    let mut value: Vec<u16> = text.encode_wide().collect();
    if value.contains(&0) {
        return Err(NotStarted);
    }
    value.push(0);
    Ok(value)
}

/// `value` between quotes, as the C runtime of the program takes it apart
/// again: a quote gets a backslash, and the backslashes before a quote are
/// doubled.
fn quoted(value: &OsStr, line: &mut Vec<u16>) -> Result<(), NotStarted> {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    line.push(QUOTE);
    let mut backslashes = 0;
    for unit in value.encode_wide() {
        match unit {
            0 => return Err(NotStarted),
            BACKSLASH => backslashes += 1,
            QUOTE => {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2 + 1));
                line.push(QUOTE);
                backslashes = 0;
            }
            other => {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
                line.push(other);
                backslashes = 0;
            }
        }
    }
    line.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2));
    line.push(QUOTE);
    Ok(())
}

fn command_line(exe: &Path, args: &[OsString]) -> Result<Vec<u16>, NotStarted> {
    let mut line = Vec::new();
    quoted(exe.as_os_str(), &mut line)?;
    for arg in args {
        line.push(b' ' as u16);
        quoted(arg, &mut line)?;
    }
    line.push(0);
    if line.len() > MAX_COMMAND_LINE {
        return Err(NotStarted);
    }
    Ok(line)
}

/// The environment of the process: where Windows is, which parts of the
/// system look up, and nothing of the user.
fn environment() -> Vec<u16> {
    let mut block: Vec<u16> = Vec::new();
    if let Some(root) = std::env::var_os("SystemRoot") {
        let root: Vec<u16> = root.encode_wide().collect();
        if !root.is_empty() && !root.contains(&0) {
            block.extend("SystemRoot=".encode_utf16());
            block.extend(root);
            block.push(0);
        }
    }
    // The block ends with an empty entry; an empty block is two zeros.
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

/// A job for one process that may commit `memory` bytes.
fn job(memory: usize) -> Result<OwnedHandle, NotStarted> {
    // SAFETY: plain calls; the structure outlives the call that reads it.
    unsafe {
        let job = owned(CreateJobObjectW(None, PCWSTR::null()).map_err(|_| NotStarted)?)?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // Neither of the two flags that would let a process leave the job.
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.ProcessMemoryLimit = memory;
        SetInformationJobObject(
            raw(&job),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .map_err(|_| NotStarted)?;
        Ok(job)
    }
}

/// A pipe: the end this process reads, which no other process gets, and
/// the end the new process writes.
fn pipe() -> Result<(OwnedHandle, OwnedHandle), NotStarted> {
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: BOOL(1),
    };
    let (mut reader, mut writer) = (HANDLE::default(), HANDLE::default());
    // SAFETY: both handles are written by the call and owned from then on.
    unsafe {
        CreatePipe(&mut reader, &mut writer, Some(&security), PIPE_BYTES)
            .map_err(|_| NotStarted)?;
        let (reader, writer) = (owned(reader)?, owned(writer)?);
        SetHandleInformation(raw(&reader), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
            .map_err(|_| NotStarted)?;
        Ok((reader, writer))
    }
}

/// The list of what a new process is given besides the defaults.
struct Attributes {
    _storage: Vec<usize>,
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
}

impl Attributes {
    fn new(count: u32) -> Result<Self, NotStarted> {
        // SAFETY: the first call only reports the size; the storage is
        // pointer-aligned, at least that large and lives as long as the list.
        unsafe {
            let mut size = 0;
            let _ = InitializeProcThreadAttributeList(None, count, None, &mut size);
            if size == 0 || size > 65_536 {
                return Err(NotStarted);
            }
            let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
            InitializeProcThreadAttributeList(Some(list), count, None, &mut size)
                .map_err(|_| NotStarted)?;
            Ok(Self {
                _storage: storage,
                list,
            })
        }
    }

    /// `value` must live until the process was created.
    fn set<T>(&self, attribute: u32, value: &[T]) -> Result<(), NotStarted> {
        // SAFETY: the list was initialized for this many attributes; the
        // caller keeps `value` alive.
        unsafe {
            UpdateProcThreadAttribute(
                self.list,
                0,
                attribute as usize,
                Some(value.as_ptr().cast()),
                size_of_val(value),
                None,
                None,
            )
        }
        .map_err(|_| NotStarted)
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: initialized in `new`, deleted once.
        unsafe { DeleteProcThreadAttributeList(self.list) };
    }
}

/// The running process. Dropping it ends it.
struct Child {
    process: OwnedHandle,
    /// The reading end of its standard output.
    output: OwnedHandle,
    /// Closed last: closing it ends whatever is still in the job.
    job: OwnedHandle,
}

impl Child {
    fn start(exe: &Path, args: &[OsString], memory: usize) -> Result<Self, NotStarted> {
        let folder = exe.parent().ok_or(NotStarted)?;
        let application = wide(exe.as_os_str())?;
        let directory = wide(folder.as_os_str())?;
        let mut command = command_line(exe, args)?;
        let environment = environment();
        let job = job(memory)?;
        let (output, writer) = pipe()?;
        let inherited = [raw(&writer)];
        let jobs = [raw(&job)];
        let attributes = Attributes::new(2)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &inherited)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // Standard input and standard error stay empty: it has neither.
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdOutput = inherited[0];
        startup.lpAttributeList = attributes.list;
        let mut created = PROCESS_INFORMATION::default();
        // SAFETY: every pointer is to a value that lives past the call; the
        // command line is writable, as the call wants it.
        unsafe {
            CreateProcessW(
                PCWSTR(application.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                true,
                CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                Some(environment.as_ptr().cast()),
                PCWSTR(directory.as_ptr()),
                &startup.StartupInfo,
                &mut created,
            )
        }
        .map_err(|_| NotStarted)?;
        // Owned at once, so neither is lost when the other is no handle.
        let thread = owned(created.hThread);
        let process = owned(created.hProcess);
        drop(thread);
        // `writer` closes at the end of this function: from then on the
        // process alone holds the end it writes to.
        Ok(Self {
            process: process?,
            output,
            job,
        })
    }

    /// Whether the process has ended; waits for that up to `wait`.
    fn ended(&self, wait: Duration) -> bool {
        let ms = wait.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: the handle is open as long as `self` is.
        unsafe { WaitForSingleObject(raw(&self.process), ms) == WAIT_OBJECT_0 }
    }

    fn exit_code(&self) -> u32 {
        let mut code = 0;
        // SAFETY: as above; `code` is written by the call.
        match unsafe { GetExitCodeProcess(raw(&self.process), &mut code) } {
            Ok(()) => code,
            // Unknown is not success.
            Err(_) => ENDED_EXIT,
        }
    }

    /// Moves what the pipe holds to `output` until `output` has `limit`
    /// bytes; returns whether it moved anything. Only as much is asked for
    /// as is there, so no read waits.
    fn take_output(&self, output: &mut Vec<u8>, limit: usize) -> bool {
        let mut moved = false;
        loop {
            let mut waiting = 0u32;
            // SAFETY: the handle is open; only the count is written.
            let peeked = unsafe {
                PeekNamedPipe(raw(&self.output), None, 0, None, Some(&mut waiting), None)
            };
            // An error: every writing end is closed and nothing is left.
            let take = (waiting as usize).min(limit.saturating_sub(output.len()));
            if peeked.is_err() || take == 0 {
                return moved;
            }
            let start = output.len();
            output.resize(start + take, 0);
            let mut read = 0u32;
            // SAFETY: the buffer is `take` bytes long and lives past the call.
            let done = unsafe {
                ReadFile(
                    raw(&self.output),
                    Some(&mut output[start..]),
                    Some(&mut read),
                    None,
                )
            };
            let read = if done.is_ok() { read as usize } else { 0 };
            output.truncate(start + read.min(take));
            if read == 0 {
                return moved;
            }
            moved = true;
        }
    }

    /// Ends the process, whatever it is doing, and waits until it is gone.
    fn end(&self) {
        // SAFETY: the handles are open as long as `self` is.
        unsafe {
            let _ = TerminateJobObject(raw(&self.job), ENDED_EXIT);
            let _ = WaitForSingleObject(raw(&self.process), END_TIMEOUT_MS);
        }
    }

    #[cfg(test)]
    fn peak_memory(&self) -> usize {
        use windows::Win32::System::JobObjects::QueryInformationJobObject;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: the structure is as large as the call is told.
        let asked = unsafe {
            QueryInformationJobObject(
                Some(raw(&self.job)),
                JobObjectExtendedLimitInformation,
                (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                None,
            )
        };
        asked.map_or(0, |()| limits.PeakProcessMemoryUsed)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // Nothing of it outlives the call that started it, a panic of the
        // caller included. A process that ended by itself is not touched.
        if !self.ended(Duration::ZERO) {
            self.end();
        }
    }
}

/// Runs `exe` with `args` within `caps` and returns how it ended. `cancel`
/// ends it early. When this returns, the process has ended by itself or
/// its job was ended and its end was waited for, and every handle of it is
/// closed.
pub(super) fn run(
    exe: &Path,
    args: &[OsString],
    caps: &Caps,
    cancel: Option<&CancelToken>,
) -> Result<End, NotStarted> {
    // Starting the process is inside the budget.
    let deadline = Instant::now() + caps.budget;
    // Dropped on every way out of here, which ends what still runs.
    let child = Child::start(exe, args, caps.memory)?;
    let mut output = Vec::new();
    loop {
        // First the process, then the pipe: what a process wrote before it
        // ended is in the pipe by the time it is seen to have ended.
        let ended = child.ended(Duration::ZERO);
        let moved = child.take_output(&mut output, caps.max_output.saturating_add(1));
        if output.len() > caps.max_output {
            return Ok(End::TooMuchOutput);
        }
        if ended {
            return Ok(End::Exited {
                code: child.exit_code(),
                output,
                #[cfg(test)]
                peak_memory: child.peak_memory(),
            });
        }
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Ok(End::Stopped);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(End::TimedOut);
        }
        // While it writes, the pipe is emptied without a pause.
        if !moved {
            child.ended(left.min(POLL));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &[u16]) -> String {
        String::from_utf16(&line[..line.len() - 1]).unwrap()
    }

    #[test]
    fn arguments_are_quoted_as_the_program_takes_them_apart_again() {
        let exe = Path::new(r"C:\Program Files\Naru\naru-pdf-text.exe");
        let args: Vec<OsString> = [
            r"D:\한글 폴더\보고서.pdf",
            r"C:\ends with a backslash\",
            r#"a "quoted" name.pdf"#,
            r#"backslashes before a quote \\" here"#,
            "",
            "42",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(
            parsed(&command_line(exe, &args).unwrap()),
            concat!(
                r#""C:\Program Files\Naru\naru-pdf-text.exe""#,
                r#" "D:\한글 폴더\보고서.pdf""#,
                r#" "C:\ends with a backslash\\""#,
                r#" "a \"quoted\" name.pdf""#,
                r#" "backslashes before a quote \\\\\" here""#,
                r#" """#,
                r#" "42""#,
            )
        );
        // What cannot be handed over is not started.
        assert_eq!(
            command_line(exe, &[OsString::from("a\0b")]),
            Err(NotStarted)
        );
        assert_eq!(
            command_line(exe, &[OsString::from("x".repeat(MAX_COMMAND_LINE))]),
            Err(NotStarted)
        );
    }

    #[test]
    fn the_environment_is_where_windows_is_and_nothing_else() {
        let block = environment();
        let text = String::from_utf16(&block).unwrap();
        let entries: Vec<&str> = text.split('\0').filter(|entry| !entry.is_empty()).collect();
        assert!(entries.len() <= 1, "{entries:?}");
        assert!(
            entries.iter().all(|entry| entry.starts_with("SystemRoot=")),
            "{entries:?}"
        );
        assert!(block.ends_with(&[0, 0]));
    }

    #[test]
    fn a_program_that_is_not_there_is_not_started() {
        let caps = Caps {
            memory: 64 * 1024 * 1024,
            budget: Duration::from_secs(5),
            max_output: 1024,
        };
        let missing = std::env::temp_dir().join("naru-no-such-program.exe");
        assert_eq!(run(&missing, &[], &caps, None), Err(NotStarted));
    }
}
