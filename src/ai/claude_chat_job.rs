//! Tool-free Claude CLI processes and the lifetime of their private inputs.

use super::{
    agent_driver, chat_base_args,
    credential_lease::{CredentialLeaseManager, SharedCredentialLease},
    read_pipe_with_echo, Cancel, ChatReply, ChatStream, PipeEvent,
};
use crate::ai::claude_image::{ZeroizingString, MAX_CLAUDE_NDJSON_INPUT_BYTES};
use crate::{
    agent_rt::browser::{hold_session_directories, HeldSessionDirectories},
    agent_timing::RunTiming,
    ai::{
        claude_agent::{
            create_private_chat_directory, verify_chat_credentials_acl,
            verify_private_chat_directory, AgentChild, RunJob,
        },
        deadline_check, AGENT_LIMIT_ERROR,
    },
    profile_family::local_app_data,
};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{
        GetFileInformationByHandle, GetVolumeInformationByHandleW, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ,
    },
};

pub(crate) const CHAT_AUTH_REQUIRED: &str = "나루에서 Claude 구독 계정에 먼저 연결하세요.";
const POLICY_ERROR: &str = "Claude 관리 정책을 확인해 채팅을 안전하게 시작할 수 없습니다.";
const DIRECTORY_ERROR: &str = "Claude 채팅 전용 폴더를 안전하게 열지 못했습니다.";
const PROMPT_ERROR: &str = "Claude 채팅 지침을 보호된 파일에 작성하지 못했습니다.";
const CREDENTIAL_VOLUME_ERROR: &str =
    "Claude 채팅은 Windows 파일 권한을 지원하는 볼륨에 나루 인증 폴더가 있어야 합니다.";
const CREDENTIAL_ACL_ERROR: &str =
    "나루 Claude 인증 폴더나 파일의 Windows 접근 권한이 안전하지 않습니다.";
const PROCESS_ERROR: &str = "공식 Claude CLI를 격리된 프로세스로 시작하지 못했습니다.";
const IO_ERROR: &str = "Claude 채팅 입출력을 완료하지 못했습니다.";
pub(super) const CLEANUP_ERROR: &str =
    "Claude 채팅의 프로세스 또는 인증 파일 정리를 확인하지 못했습니다.";
const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;

#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_chat(
    root: &Path,
    model: &str,
    system: &str,
    effort: Option<&str>,
    input: ZeroizingString,
    expected_user_images: usize,
    cancel: &Cancel,
    delta: impl FnMut(String),
) -> Result<ChatReply, String> {
    cancel.check()?;
    let executable = super::discover()?;
    stream_chat_with_cli(
        executable.path(),
        root,
        model,
        system,
        effort,
        input,
        expected_user_images,
        cancel,
        delta,
    )
}

#[allow(clippy::too_many_arguments)]
fn stream_chat_with_cli(
    executable: &Path,
    root: &Path,
    model: &str,
    system: &str,
    effort: Option<&str>,
    input: ZeroizingString,
    expected_user_images: usize,
    cancel: &Cancel,
    mut delta: impl FnMut(String),
) -> Result<ChatReply, String> {
    cancel.check()?;
    let program_files = agent_driver::program_files().map_err(|_| POLICY_ERROR)?;
    agent_driver::verify_no_managed_policy(&program_files).map_err(|_| POLICY_ERROR)?;
    let _held_auth = hold_credentials(root)?;
    let mut workspace = Workspace::new(system)?;
    let manager = CredentialLeaseManager::for_profile(root)?;
    let mut lease = manager.acquire_shared(root, &workspace.root_path(), cancel, None)?;
    let env = agent_driver::agent_env_with_config_dir(
        lease.config_dir(),
        &workspace.temp(),
        &program_files,
        false,
        std::env::vars_os(),
    );
    let cwd = workspace.work();
    let process = IsolatedProcess::new(executable, &cwd, &env, cancel, None);
    let result = (|| {
        let auth = process.auth_status(root, &mut lease)?;
        if auth["loggedIn"] != true || auth["authMethod"] != "claude.ai" {
            return Err(CHAT_AUTH_REQUIRED.into());
        }
        drop(auth);
        agent_driver::verify_no_managed_policy(&program_files).map_err(|_| POLICY_ERROR)?;
        let mut stream = ChatStream::with_expected_images(expected_user_images);
        let args = chat_args(model, &workspace.prompt_path(), effort);
        let code = process.run(
            &args,
            Some(input),
            expected_user_images,
            180,
            &mut lease,
            |line, _| {
                if !line.trim().is_empty() {
                    if let Some(text) = stream.accept(line)? {
                        delta(text);
                    }
                }
                Ok(())
            },
        )?;
        stream.finish(code)
    })();
    if result.as_ref().is_err_and(|error| error == CLEANUP_ERROR) {
        workspace.preserve_directories();
    }
    if let Err(err) = lease.finish().map_err(|_| CLEANUP_ERROR.to_string()) {
        workspace.preserve_directories();
        return Err(err);
    }
    result
}

fn base_args() -> Vec<OsString> {
    [
        "--safe-mode",
        "--setting-sources",
        "",
        "--settings",
        agent_driver::SETTINGS,
        "--no-chrome",
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

fn chat_args(model: &str, system_file: &Path, effort: Option<&str>) -> Vec<OsString> {
    let mut args = base_args();
    args.extend(chat_base_args(model).into_iter().map(OsString::from));
    args.extend([
        "--system-prompt-file".into(),
        system_file.as_os_str().into(),
        "--max-turns".into(),
        "1".into(),
    ]);
    if let Some(level) = effort {
        args.extend(["--effort".into(), level.into()]);
    }
    args
}

pub(super) struct IsolatedProcess<'a> {
    executable: &'a Path,
    cwd: &'a Path,
    env: &'a [(OsString, OsString)],
    cancel: &'a Cancel,
    timing: Option<&'a RunTiming>,
}

impl<'a> IsolatedProcess<'a> {
    pub(super) fn new(
        executable: &'a Path,
        cwd: &'a Path,
        env: &'a [(OsString, OsString)],
        cancel: &'a Cancel,
        timing: Option<&'a RunTiming>,
    ) -> Self {
        Self {
            executable,
            cwd,
            env,
            cancel,
            timing,
        }
    }

    pub(super) fn auth_status(
        &self,
        _root: &Path,
        lease: &mut SharedCredentialLease,
    ) -> Result<serde_json::Value, String> {
        let mut args = base_args();
        args.extend(["auth".into(), "status".into(), "--json".into()]);
        let expected_config = lease.config_dir().to_path_buf();
        read_isolated_status(&expected_config, |line| {
            self.run(&args, None, 0, 20, lease, line)
        })
    }

    fn check(&self, now: Instant) -> Result<(), String> {
        self.cancel.check()?;
        if let Some(timing) = self.timing {
            timing.check(now).map_err(|_| AGENT_LIMIT_ERROR)?;
        }
        Ok(())
    }

    fn run(
        &self,
        args: &[OsString],
        input: Option<ZeroizingString>,
        expected_user_images: usize,
        timeout: u64,
        lease: &mut SharedCredentialLease,
        line: impl FnMut(&str, bool) -> Result<(), String>,
    ) -> Result<i32, String> {
        self.check(Instant::now())?;
        let job = RunJob::new().map_err(|_| PROCESS_ERROR)?;
        lease.require_confirmed_shutdown();
        let mut child = job.spawn_chat(self.executable, self.cwd, args, self.env, self.cancel);
        let result = match &mut child {
            Ok(child) => collect(child, input, expected_user_images, self, timeout, line),
            Err(_) => {
                drop(input);
                self.cancel.check().and(Err(PROCESS_ERROR.into()))
            }
        };
        job.stop_chat(child.as_ref().ok())
            .map_err(|_| CLEANUP_ERROR)?;
        lease.confirm_shutdown();
        self.cancel.check()?;
        result
    }
}

fn read_isolated_status(
    expected_config_dir: &Path,
    run: impl FnOnce(&mut dyn FnMut(&str, bool) -> Result<(), String>) -> Result<i32, String>,
) -> Result<serde_json::Value, String> {
    let mut text = String::new();
    let code = run(&mut |line, stderr| {
        if !stderr {
            if text.len() + line.len() > 65_536 {
                return Err("Claude 상태 응답이 너무 큽니다.".into());
            }
            text.push_str(line);
            text.push('\n');
        }
        Ok(())
    })?;
    if !matches!(code, 0 | 1) {
        return Err("Claude 로그인 상태를 확인하지 못했습니다.".into());
    }
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|_| "Claude 상태 응답 형식이 올바르지 않습니다.")?;
    let actual = value["configDirectory"].as_str().ok_or(
        "설치된 Claude CLI가 인증 경로 검증을 지원하지 않습니다. 최신 공식 CLI가 필요합니다.",
    )?;
    let expected =
        fs::canonicalize(expected_config_dir).map_err(|_| "Claude 인증 경로 오류")?;
    if fs::canonicalize(actual).ok().as_ref() != Some(&expected) {
        return Err("Claude가 나루 전용 인증 경로를 사용하지 않아 중단했습니다.".into());
    }
    Ok(value)
}

struct StopInputOnDrop(Arc<AtomicBool>);

impl Drop for StopInputOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn collect(
    child: &mut AgentChild,
    input: Option<ZeroizingString>,
    _expected_user_images: usize,
    process: &IsolatedProcess<'_>,
    timeout: u64,
    mut line: impl FnMut(&str, bool) -> Result<(), String>,
) -> Result<i32, String> {
    let (mut stdin, stdout, mut stderr) = child.take_stdio().ok_or(IO_ERROR)?;
    let (sender, events) = mpsc::sync_channel(64);
    let mut input_done = input.is_none();
    let stop_input = Arc::new(AtomicBool::new(false));
    let _stop_guard = StopInputOnDrop(Arc::clone(&stop_input));
    const _: () = assert!(262_144 <= MAX_CLAUDE_NDJSON_INPUT_BYTES + 65_536);
    let echo_limit = Some(
        input
            .as_ref()
            .map_or(262_144, |s| {
                s.len()
                    .saturating_add(65_536)
                    .clamp(262_144, MAX_CLAUDE_NDJSON_INPUT_BYTES + 65_536)
            }),
    );
    if let Some(input) = input {
        let input_status = sender.clone();
        let writer_stop = Arc::clone(&stop_input);
        thread::Builder::new()
            .name("naru-claude-chat-input".into())
            .spawn(move || {
                let mut written = true;
                for chunk in input.as_bytes().chunks(65_536) {
                    if writer_stop.load(Ordering::Acquire) || stdin.write_all(chunk).is_err() {
                        written = false;
                        break;
                    }
                }
                if written && stdin.flush().is_err() {
                    written = false;
                }
                drop(stdin);
                drop(input);
                let _ = input_status.send(PipeEvent::InputDone(written));
            })
            .map_err(|_| IO_ERROR)?;
    } else {
        drop(stdin);
    }
    thread::Builder::new()
        .name("naru-claude-chat-output".into())
        .spawn(move || {
            read_pipe_with_echo(Box::new(stdout), false, echo_limit, sender);
        })
        .map_err(|_| IO_ERROR)?;
    thread::Builder::new()
        .name("naru-claude-chat-stderr".into())
        .spawn(move || {
            let _ = io::copy(&mut stderr, &mut io::sink());
        })
        .map_err(|_| IO_ERROR)?;

    let started = Instant::now();
    let mut stdout_closed = false;
    loop {
        let now = Instant::now();
        process.check(now)?;
        deadline_check(process.cancel, started, timeout)?;
        let poll = Duration::from_millis(30);
        let poll = process.timing.map_or(poll, |timing| {
            poll.min(timing.next_deadline(now).saturating_duration_since(now))
        });
        let event = events.recv_timeout(poll);
        process.check(Instant::now())?;
        match event {
            Ok(PipeEvent::Line(text, stderr)) => line(text.as_str(), stderr)?,
            Ok(PipeEvent::InputDone(true)) => input_done = true,
            Ok(PipeEvent::End) => stdout_closed = true,
            Ok(PipeEvent::InputDone(false) | PipeEvent::Invalid) => return Err(IO_ERROR.into()),
            Err(mpsc::RecvTimeoutError::Disconnected) if !input_done || !stdout_closed => {
                return Err(IO_ERROR.into())
            }
            Err(_) => {}
        }
        if stdout_closed && input_done {
            if let Some(status) = child.try_wait().map_err(|_| IO_ERROR)? {
                return i32::try_from(status).map_err(|_| IO_ERROR.into());
            }
            // A child may close its pipes before it exits.
            thread::sleep(Duration::from_millis(10));
        }
    }
}

pub(super) fn hold_credentials(root: &Path) -> Result<HeldSessionDirectories, String> {
    let auth_dir = root.join("claude");
    let held_auth = hold_path(&auth_dir).map_err(|_| CREDENTIAL_VOLUME_ERROR)?;
    require_acls(&held_auth).map_err(|_| CREDENTIAL_VOLUME_ERROR)?;
    verify_chat_credentials_acl(held_auth.last().ok_or(CREDENTIAL_ACL_ERROR)?)
        .map_err(|_| CREDENTIAL_ACL_ERROR)?;
    for name in [".credentials.json", "credentials.dpapi"] {
        verify_credential_file(&auth_dir.join(name))?;
    }
    Ok(held_auth)
}

fn hold_path(path: &Path) -> Result<HeldSessionDirectories, String> {
    let canonical = path.canonicalize().map_err(|_| DIRECTORY_ERROR)?;
    if crate::agent_rt::paths::compare_key(&canonical)
        != crate::agent_rt::paths::compare_key(path)
    {
        return Err(DIRECTORY_ERROR.into());
    }
    let volume = canonical.ancestors().last().ok_or(DIRECTORY_ERROR)?;
    hold_session_directories(volume, &canonical).map_err(|_| DIRECTORY_ERROR.into())
}

fn require_acls(directories: &[File]) -> Result<(), String> {
    let directory = directories.last().ok_or(DIRECTORY_ERROR)?;
    let mut flags = 0;
    // The directory handle stays open for the query and all later path use.
    unsafe {
        GetVolumeInformationByHandleW(
            HANDLE(directory.as_raw_handle()),
            None,
            None,
            None,
            Some(&mut flags),
            None,
        )
    }
    .map_err(|_| DIRECTORY_ERROR)?;
    (flags & FILE_PERSISTENT_ACLS != 0)
        .then_some(())
        .ok_or_else(|| DIRECTORY_ERROR.into())
}

fn verify_credential_file(path: &Path) -> Result<(), String> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(CREDENTIAL_ACL_ERROR.into()),
    };
    let metadata = file.metadata().map_err(|_| CREDENTIAL_ACL_ERROR)?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(CREDENTIAL_ACL_ERROR.into());
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| CREDENTIAL_ACL_ERROR)?;
    if info.nNumberOfLinks != 1 {
        return Err(CREDENTIAL_ACL_ERROR.into());
    }
    verify_chat_credentials_acl(&file).map_err(|_| CREDENTIAL_ACL_ERROR.into())
}

pub(super) struct Workspace {
    path: PathBuf,
    parent_handles: usize,
    held: HeldSessionDirectories,
    prompt: Option<File>,
    remove_on_drop: bool,
}

impl Workspace {
    pub(super) fn new(system: &str) -> Result<Self, String> {
        let parent = local_app_data()
            .ok_or(DIRECTORY_ERROR)?
            .canonicalize()
            .map_err(|_| DIRECTORY_ERROR)?;
        let held = hold_path(&parent)?;
        require_acls(&held)?;
        let path = parent.join(format!("naru-claude-chat-{}", uuid::Uuid::new_v4()));
        create_private_chat_directory(&path).map_err(|_| DIRECTORY_ERROR)?;
        let mut workspace = Self {
            path,
            parent_handles: held.len(),
            held,
            prompt: None,
            remove_on_drop: false,
        };
        let held = hold_path(&workspace.path)?;
        verify_private_chat_directory(held.last().ok_or(DIRECTORY_ERROR)?)
            .map_err(|_| DIRECTORY_ERROR)?;
        workspace.held = held;
        workspace.remove_on_drop = true;
        fs::create_dir(workspace.work())
            .and_then(|()| fs::create_dir(workspace.temp()))
            .map_err(|_| DIRECTORY_ERROR)?;
        let mut prompt = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
            .open(workspace.prompt_path())
            .map_err(|_| PROMPT_ERROR)?;
        prompt
            .write_all(system.as_bytes())
            .and_then(|()| prompt.flush())
            .map_err(|_| PROMPT_ERROR)?;
        workspace.prompt = Some(prompt);
        Ok(workspace)
    }

    pub(super) fn root_path(&self) -> PathBuf {
        self.path.clone()
    }
    pub(super) fn work(&self) -> PathBuf {
        self.path.join("work")
    }
    pub(super) fn temp(&self) -> PathBuf {
        self.path.join("temp")
    }
    pub(super) fn prompt_path(&self) -> PathBuf {
        self.path.join("system.txt")
    }

    pub(super) fn preserve_directories(&mut self) {
        self.remove_on_drop = false;
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        drop(self.prompt.take());
        if !self.remove_on_drop {
            return;
        }
        // Recurse only below a verified workspace whose own name is pinned.
        let _ = fs::remove_dir_all(self.work());
        let _ = fs::remove_dir_all(self.temp());
        self.held.truncate(self.parent_handles);
        if fs::symlink_metadata(&self.path).is_ok_and(|metadata| {
            metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
        }) && self.path.canonicalize().is_ok_and(|path| path == self.path)
        {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_agent_auth_budget_returns_before_spawning_the_cli() {
        let workspace = Workspace::new("").unwrap();
        let root = workspace.work();
        fs::create_dir(root.join("claude")).unwrap();
        let executable = root.join("absent-claude.exe");
        let cancel = Cancel::default();
        let timing = RunTiming::new(Instant::now() - crate::agent_contract::ACTIVE_TIME_LIMIT);
        let manager = CredentialLeaseManager::for_profile(&root).unwrap();
        let mut lease = manager
            .acquire_shared(&root, &workspace.root_path(), &cancel, None)
            .unwrap();
        let process = IsolatedProcess::new(&executable, &root, &[], &cancel, Some(&timing));

        assert_eq!(
            process.auth_status(&root, &mut lease).unwrap_err(),
            AGENT_LIMIT_ERROR
        );
        lease.finish().unwrap();
    }

    #[test]
    fn private_prompt_accepts_large_content_and_disappears_on_close() {
        let system = "가나다 special instructions\n".repeat(2_000);
        let workspace = Workspace::new(&system).unwrap();
        let prompt = workspace.prompt_path();
        assert!(workspace.work().is_dir());
        assert_eq!(fs::read_to_string(&prompt).unwrap(), system);
        let moved = workspace.path.with_extension("swap");
        assert!(fs::rename(&workspace.path, moved).is_err());
        let path = workspace.path.clone();
        drop(workspace);
        assert!(!prompt.exists());
        assert!(!path.exists());
    }

    #[test]
    fn contained_chat_arguments_apply_tool_free_policy_and_only_encode_prompt_path() {
        let prompt_path = Path::new("C:/test workspace/system.txt");
        let args = chat_args("sonnet", prompt_path, Some("high"));
        let after = |flag| {
            args.windows(2)
                .find(|pair| pair[0] == flag)
                .map(|pair| &pair[1])
        };
        for flag in [
            "--safe-mode",
            "--no-chrome",
            "--restricted",
            "--disable-slash-commands",
            "--no-session-persistence",
            "--strict-mcp-config",
        ] {
            assert!(args.iter().any(|arg| arg == flag), "{flag}");
        }
        assert_eq!(after("--tools"), Some(&OsString::new()));
        assert_eq!(after("--input-format"), Some(&OsString::from("stream-json")));
        assert_eq!(after("--output-format"), Some(&OsString::from("stream-json")));
        assert_eq!(
            after("--mcp-config"),
            Some(&OsString::from(r#"{"mcpServers":{}}"#))
        );
        assert_eq!(
            after("--system-prompt-file"),
            Some(&prompt_path.as_os_str().to_os_string())
        );
        assert!(after("--system-prompt").is_none());
        assert_eq!(after("--effort"), Some(&OsString::from("high")));
    }

    #[test]
    fn hold_credentials_accepts_non_verbatim_private_path_and_rejects_parent_traversal() {
        let workspace = Workspace::new("").unwrap();
        let root = workspace.work().join("ai");
        fs::create_dir_all(root.join("claude")).unwrap();
        let non_verbatim = crate::agent_rt::paths::without_verbatim(&root);
        let held = hold_credentials(&non_verbatim).unwrap();
        drop(held);
        let traversal = non_verbatim.join("claude").join("..");
        assert!(hold_credentials(&traversal).is_err());
    }
}

#[cfg(test)]
#[path = "../../tests/fixtures/claude-agent/chat_job_tests.rs"]
mod native_tests;
