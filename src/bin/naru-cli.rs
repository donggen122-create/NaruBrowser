//! Console profile, project, conversation and routine commands for the adjacent Naru CEF host.

#[path = "naru-cli/channels_cli.rs"]
mod channels_cli;
#[path = "naru-cli/exec.rs"]
mod exec;
#[path = "naru-cli/mcp.rs"]
mod mcp;
#[cfg(all(test, windows))]
#[path = "naru-cli/mcp_live.rs"]
mod mcp_live;
#[path = "naru-cli/memory_cli.rs"]
mod memory_cli;
#[path = "naru-cli/mcp_stdio.rs"]
mod mcp_stdio;
#[path = "naru-cli/profile_file.rs"]
mod profile_file;
#[path = "naru-cli/remote_cli.rs"]
mod remote_cli;
#[path = "naru-cli/repl.rs"]
mod repl;
#[path = "naru-cli/routines.rs"]
mod routines;
#[path = "naru-cli/session_shell.rs"]
mod session_shell;
#[path = "naru-cli/sessions.rs"]
mod sessions;
#[path = "naru-cli/settings_cli.rs"]
mod settings_cli;
#[path = "naru-cli/skills_cli.rs"]
mod skills_cli;
#[path = "naru-cli/vault_cli.rs"]
mod vault_cli;
#[path = "naru-cli/workspaces_cli.rs"]
mod workspaces_cli;

use naru_browser::agent_rt::runtime::MAX_MESSAGE_CHARS;
use naru_browser::mcp_config::{self, McpClientTarget};
use naru_browser::profile_family::{self, Request, DEFAULT_ID};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    io::{self, BufRead, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::Duration,
};
use uuid::{Uuid, Version};

const HELP: &str = "나루 프로필·프로젝트·대화·루틴·개발자 실행 관리\n\
    사용법\n  \
      naru-cli [--profile <절대 경로>] [--json] exec [--profile-id <ID>] [--session-id <대화 ID>] [--project <프로젝트 ID>] [--provider <openai-codex|claude-code>] [--model <ID>] [--permission-mode <read-only|guard>] [--timeout <초>] (<프롬프트>|--stdin|--file <경로>)\n  \
      naru-cli [--profile <절대 경로>] [--json] repl [--profile-id <ID>] [--binding-id <ID>] [--timeout <1~120>] [--reset] [<스크립트>|--eval <스크립트>|--stdin|--file <경로>]\n  \
      naru-cli [--profile <절대 경로> | --profile-family <절대 경로>] mcp\n  \
      naru-cli [--profile <절대 경로> | --profile-family <절대 경로>] mcp config [--client <generic|claude|codex|cursor>]\n  \
      naru-cli [--profile <절대 경로>] [--json] channels (list|webhooks|replies)\n  \
      naru-cli [--profile <절대 경로>] [--json] remote (status|devices|commands [--device <ID>] [--limit <1~100>]|send --device <ID> --kind <device_info|count_text|share_link|open_url> [--text <문자열>] [--url <https://...>] [--target-profile <ID>]) [--json]\n  \
      naru-cli [--profile <절대 경로>] [--json] vault (status|health|inspect-backup <파일 경로>)\n  \
      naru-cli [--profile <절대 경로>] [--json] skills (list|show <스킬 ID>)\n  \
      naru-cli [--profile <절대 경로>] [--json] workspaces (list|show <세션 ID>)\n  \
      naru-cli [--profile <절대 경로>] [--json] settings (summary|search|adblock|tab-sleep|extensions|shortcuts)\n  \
      naru-cli [--profile <절대 경로>] [--json] profiles list\n  \
      naru-cli [--profile <절대 경로>] [--json] profiles create <이름>\n  \
      naru-cli [--profile <절대 경로>] [--json] profiles rename <ID> <이름>\n  \
      naru-cli [--profile <절대 경로>] [--json] profiles windows-open [<ID>]\n  \
      naru-cli [--profile <절대 경로>] [--json] profiles open <ID>\n  \
      naru-cli [--profile <절대 경로>] [--json] memory [--profile-id <ID>] list [--limit N] [--offset N]\n  \
      naru-cli [--profile <절대 경로>] [--json] memory [--profile-id <ID>] show <memory|episode|topic> <ID>\n  \
      naru-cli [--profile <절대 경로>] [--json] memory [--profile-id <ID>] search <검색 문구> [--limit 1~10]\n  \
      naru-cli [--profile <절대 경로>] [--json] memory [--profile-id <ID>] path <memory|episode|topic>\n  \
      naru-cli [--profile <절대 경로>] [--json] projects list\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions list [--project <프로젝트 ID>] [--archived] [--limit N] [--offset N]\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions inspect <대화 ID> [--limit N] [--offset N]\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions shell <대화 ID>\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions inspect <대화 ID> --latest\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions wait <대화 ID> [--timeout <초>]\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions open <대화 ID>\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions send <대화 ID> <텍스트|--stdin>\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions queue <대화 ID>\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions queue <대화 ID> edit <timestamp> <새 텍스트|--stdin>\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions queue <대화 ID> remove <timestamp>\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions queue <대화 ID> move <timestamp> (--before <timestamp>|--end)\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions queue <대화 ID> send-now <timestamp>\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions stop <대화 ID>\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions archive <대화 ID>\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions restore <대화 ID>\n  \
      naru-cli [--profile <절대 경로>] [--json] sessions delete <대화 ID> [--yes]\n  \
      naru-cli [--profile <절대 경로>] [--json] routines list\n  \
      naru-cli [--profile <절대 경로>] [--json] routines get <루틴 ID>\n  \
      naru-cli [--profile <절대 경로>] [--json] routines pause <루틴 ID>\n  \
      naru-cli [--profile <절대 경로>] [--json] routines resume <루틴 ID>\n  \
      naru-cli [--profile <절대 경로>] [--json] doctor [--bin-dir <경로>] [--require-signed]\n  \
      naru-cli [--json] update check\n  \
      naru-cli [--json] update verify <아티팩트 경로> (--manifest <경로> | --sha256 <64-hex> [--bytes <바이트>] [--thumbprint <64-hex>]) [--allow-unsigned | --require-signed]\n  \
      naru-cli [--json] --help\n\n\
    --profile을 생략하면 Windows 설치의 기본 프로필 모음을 사용합니다.\n\
    sessions list --project에 쓸 프로젝트 ID는 projects list에서 확인하세요.\n\
    sessions wait의 기본 제한 시간은 60초입니다. --timeout 0은 상태를 한 번 확인합니다.\n\
    Windows 링크 설정을 확인하려면 windows-open, 기본 프로필로 되돌리려면\n\
    windows-open default를 사용하세요.\n\
    하이픈으로 시작하는 이름은 바로 앞에 --를 넣어 입력하세요.\n";
const BAD_ARGS: &str = "명령 인수가 올바르지 않습니다. naru-cli --help를 확인하세요.";
const BAD_PROFILE: &str = "--profile에는 프로필 폴더의 절대 경로를 입력하세요.";
const BAD_PROFILE_FAMILY: &str = "--profile-family에는 기본 프로필 폴더의 절대 경로를 입력하세요.";
const OUTPUT_ERROR: &str = "명령 출력을 기록할 수 없습니다.";
const DEFAULT_WAIT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Help,
    WindowsOpenStatus,
    Exec(exec::ExecArgs),
    Repl(repl::ReplArgs),
    Mcp,
    McpConfig(McpClientTarget),
    Channels(channels_cli::Command),
    Remote(remote_cli::Command),
    Vault(vault_cli::Command),
    Skills(skills_cli::Command),
    Workspaces(workspaces_cli::Command),
    Settings(settings_cli::Command),
    Memory {
        command: memory_cli::Command,
        explicit_member: bool,
    },
    Profiles(Request),
    ProjectsList,
    Sessions(SessionCommand),
    SessionShell(String),
    Routines(routines::Command),
    Doctor {
        bin_dir: Option<PathBuf>,
        require_signed: bool,
    },
    Update(UpdateCommand),
}

fn verify_single_link_regular_file(
    file: &std::fs::File,
    subject: &str,
    path: &Path,
) -> Result<(), String> {
    let meta = file
        .metadata()
        .map_err(|err| profile_file::read_error(subject, path, err))?;
    if !meta.is_file() {
        return Err(format!(
            "{subject} 경로가 일반 파일이 아닙니다 ({}).",
            path.display()
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{
                GetFileInformationByHandle, GetFileType, BY_HANDLE_FILE_INFORMATION,
                FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_TYPE_DISK,
            },
        };
        let handle = HANDLE(file.as_raw_handle());
        if unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
            return Err(format!(
                "{subject} 경로가 디스크 일반 파일이 아닙니다 ({}).",
                path.display()
            ));
        }
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(handle, &mut info) }.map_err(|_| {
            format!(
                "{subject} 파일 핸들 정보를 확인하지 못했습니다 ({}).",
                path.display()
            )
        })?;
        if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
            || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
        {
            return Err(format!(
                "{subject} 경로에 링크가 있거나 일반 파일이 아닙니다 ({}).",
                path.display()
            ));
        }
        if info.nNumberOfLinks != 1 {
            return Err(format!(
                "{subject} 파일에 하드링크가 감지되어 거부되었습니다 ({}).",
                path.display()
            ));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(format!(
                "{subject} 파일에 하드링크가 감지되어 거부되었습니다 ({}).",
                path.display()
            ));
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum UpdateCommand {
    Check,
    Verify {
        artifact: PathBuf,
        manifest: Option<PathBuf>,
        sha256: Option<String>,
        bytes: Option<u64>,
        thumbprint: Option<String>,
        allow_unsigned: bool,
        require_signed: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum SessionCommand {
    List {
        project_id: Option<String>,
        archived: bool,
        limit: usize,
        offset: usize,
    },
    Inspect {
        id: String,
        limit: usize,
        offset: usize,
    },
    Latest(String),
    Wait {
        id: String,
        timeout: Duration,
    },
    Send {
        id: String,
        source: MessageText,
    },
    Queue(String),
    QueueChange {
        id: String,
        timestamp: i64,
        action: QueueAction,
    },
    Open(String),
    Stop(String),
    Delete {
        id: String,
        yes: bool,
    },
    Archive {
        id: String,
        archived: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum QueueAction {
    Edit(MessageText),
    Remove,
    Move { before: Option<i64> },
    SendNow,
}

#[derive(PartialEq, Eq)]
enum MessageText {
    Argument(String),
    Stdin,
}

impl std::fmt::Debug for MessageText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Argument(_) => "Argument",
            Self::Stdin => "Stdin",
        })
    }
}

const BAD_QUEUE_TEXT: &str = "대기 메시지에는 공백 이외의 텍스트를 256000자 이내로 입력하세요.";
const BAD_MESSAGE_TEXT: &str = "메시지에는 공백 이외의 텍스트를 256000자 이내로 입력하세요.";

fn queue_text(text: &str) -> Result<&str, &'static str> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > MAX_MESSAGE_CHARS {
        return Err(BAD_QUEUE_TEXT);
    }
    Ok(text)
}

fn message_text(text: &str) -> Result<&str, &'static str> {
    if text.chars().take(MAX_MESSAGE_CHARS + 1).count() > MAX_MESSAGE_CHARS
        || text.trim().is_empty()
    {
        return Err(BAD_MESSAGE_TEXT);
    }
    Ok(text.trim())
}

fn parse_message_text(
    args: &[&str],
    validate: fn(&str) -> Result<&str, &'static str>,
) -> Result<MessageText, &'static str> {
    let text = match args {
        ["--stdin"] => return Ok(MessageText::Stdin),
        ["--", text] => text,
        [text] if !text.starts_with('-') => text,
        _ => return Err(BAD_ARGS),
    };
    Ok(MessageText::Argument(validate(text)?.into()))
}

fn read_message_stdin(
    input: impl Read,
    validate: fn(&str) -> Result<&str, &'static str>,
    too_long: &'static str,
) -> Result<String, String> {
    // UTF-8 may use four bytes per scalar, plus an optional three-byte BOM.
    let max_bytes = MAX_MESSAGE_CHARS * 4 + 3;
    let mut bytes = Vec::new();
    input
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "표준 입력을 읽을 수 없습니다.")?;
    if bytes.len() > max_bytes {
        return Err(too_long.into());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "표준 입력을 UTF-8로 전달하세요.")?;
    Ok(validate(text.strip_prefix('\u{feff}').unwrap_or(text))?.to_owned())
}

fn parse_timestamp(stamp: &str) -> Result<i64, &'static str> {
    let timestamp = stamp.parse::<i64>().map_err(|_| BAD_ARGS)?;
    if timestamp.to_string() != stamp {
        return Err(BAD_ARGS);
    }
    Ok(timestamp)
}

fn parse_queue_change(
    id: &str,
    stamp: &str,
    action: QueueAction,
) -> Result<SessionCommand, &'static str> {
    Ok(SessionCommand::QueueChange {
        id: parse_session_id(id)?,
        timestamp: parse_timestamp(stamp)?,
        action,
    })
}

fn page_option(flag: &str, value: &str, limit: &mut Option<usize>, offset: &mut Option<usize>) -> Result<(), &'static str> {
    if !value.bytes().all(|ch| ch.is_ascii_digit()) {
        return Err(BAD_ARGS);
    }
    let n = value.parse::<usize>().map_err(|_| BAD_ARGS)?;
    match flag {
        "--limit" if limit.is_none() && (1..=200).contains(&n) => *limit = Some(n),
        "--offset" if offset.is_none() => *offset = Some(n),
        _ => return Err(BAD_ARGS),
    }
    Ok(())
}

fn parse_sessions(words: &[&str]) -> Result<SessionCommand, &'static str> {
    let (id, mut options) = match words {
        ["send", id, rest @ ..] => {
            return Ok(SessionCommand::Send {
                id: parse_session_id(id)?,
                source: parse_message_text(rest, message_text)?,
            })
        }
        ["queue", id] => return Ok(SessionCommand::Queue(parse_session_id(id)?)),
        ["queue", id, "remove", stamp] => {
            return parse_queue_change(id, stamp, QueueAction::Remove)
        }
        ["queue", id, "send-now", stamp] => {
            return parse_queue_change(id, stamp, QueueAction::SendNow)
        }
        ["queue", id, "move", stamp, "--end"] => {
            return parse_queue_change(id, stamp, QueueAction::Move { before: None })
        }
        ["queue", id, "move", stamp, "--before", anchor] => {
            return parse_queue_change(
                id,
                stamp,
                QueueAction::Move {
                    before: Some(parse_timestamp(anchor)?),
                },
            )
        }
        ["queue", id, "edit", stamp, rest @ ..] => {
            return parse_queue_change(
                id,
                stamp,
                QueueAction::Edit(parse_message_text(rest, queue_text)?),
            )
        }
        ["open", id] => return Ok(SessionCommand::Open(parse_session_id(id)?)),
        ["stop", id] => return Ok(SessionCommand::Stop(parse_session_id(id)?)),
        ["delete", id] => {
            return Ok(SessionCommand::Delete {
                id: parse_session_id(id)?,
                yes: false,
            })
        }
        ["delete", id, "--yes"] | ["delete", "--yes", id] => {
            return Ok(SessionCommand::Delete {
                id: parse_session_id(id)?,
                yes: true,
            })
        }
        [verb @ ("archive" | "restore"), id] => {
            return Ok(SessionCommand::Archive {
                id: parse_session_id(id)?,
                archived: *verb == "archive",
            })
        }
        ["inspect", id, "--latest"] => return Ok(SessionCommand::Latest(parse_session_id(id)?)),
        ["wait", id] => {
            return Ok(SessionCommand::Wait {
                id: parse_session_id(id)?,
                timeout: DEFAULT_WAIT_TIMEOUT,
            })
        }
        ["wait", id, "--timeout", seconds] if seconds.bytes().all(|ch| ch.is_ascii_digit()) => {
            return Ok(SessionCommand::Wait {
                id: parse_session_id(id)?,
                timeout: Duration::from_secs(seconds.parse().map_err(|_| BAD_ARGS)?),
            })
        }
        ["inspect", id, rest @ ..] => (Some(parse_session_id(id)?), rest),
        ["list", rest @ ..] => (None, rest),
        _ => return Err(BAD_ARGS),
    };
    let (mut limit, mut offset, mut archived) = (None, None, false);
    let mut project_id = None;
    while !options.is_empty() {
        match options {
            ["--project", value, rest @ ..] if id.is_none() && project_id.is_none() => {
                if !valid_workspace_id(value) {
                    return Err(
                        "프로젝트 ID가 올바르지 않습니다. projects list에서 ID를 확인하세요.",
                    );
                }
                project_id = Some((*value).to_owned());
                options = rest;
            }
            ["--archived", rest @ ..] if id.is_none() && !archived => {
                archived = true;
                options = rest;
            }
            [flag @ ("--limit" | "--offset"), value, rest @ ..] => {
                page_option(flag, value, &mut limit, &mut offset)?;
                options = rest;
            }
            _ => return Err(BAD_ARGS),
        }
    }
    let (limit, offset) = (limit.unwrap_or(50), offset.unwrap_or(0));
    Ok(match id {
        Some(id) => SessionCommand::Inspect { id, limit, offset },
        None => SessionCommand::List {
            project_id,
            archived,
            limit,
            offset,
        },
    })
}

#[derive(Debug, PartialEq, Eq)]
struct Args {
    profile_dir: Option<PathBuf>,
    profile_family: Option<PathBuf>,
    json: bool,
    action: Action,
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Args, &'static str> {
    let args = args
        .into_iter()
        .map(OsString::into_string)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| BAD_ARGS)?;
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let mut remaining = args.as_slice();
    let mut profile_dir = None;
    let mut profile_family = None;
    let mut json = false;
    loop {
        remaining = match remaining {
            ["--profile", path, rest @ ..]
                if profile_dir.is_none() && profile_family.is_none() =>
            {
                let path = Path::new(path);
                if !path.is_absolute() || path.file_name().is_none() {
                    return Err(BAD_PROFILE);
                }
                profile_dir = Some(std::path::absolute(path).map_err(|_| BAD_PROFILE)?);
                rest
            }
            ["--profile-family", path, rest @ ..]
                if profile_dir.is_none() && profile_family.is_none() =>
            {
                let parsed = Path::new(path);
                if !parsed.is_absolute()
                    || parsed.file_name().is_none()
                    || parsed
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return Err(BAD_PROFILE_FAMILY);
                }
                profile_family = Some(std::path::absolute(parsed).map_err(|_| BAD_PROFILE_FAMILY)?);
                rest
            }
            ["--json", rest @ ..] if !json => {
                json = true;
                rest
            }
            _ => break,
        };
    }

    let action = match remaining {
        ["--help"] if profile_dir.is_none() && profile_family.is_none() => Action::Help,
        ["exec", rest @ ..] => Action::Exec(exec::parse(rest, json)?),
        ["repl", rest @ ..] => Action::Repl(repl::parse(rest, json)?),
        ["mcp"] => Action::Mcp,
        ["mcp", "config"] => Action::McpConfig(McpClientTarget::Generic),
        ["mcp", "config", "--client", raw] => {
            Action::McpConfig(McpClientTarget::parse(raw).ok_or(BAD_ARGS)?)
        }
        ["channels", rest @ ..] => Action::Channels(channels_cli::parse(rest)?),
        ["remote", rest @ ..] => Action::Remote(remote_cli::parse(rest, json)?),
        ["vault", rest @ ..] => Action::Vault(vault_cli::parse(rest)?),
        ["skills", rest @ ..] => Action::Skills(skills_cli::parse(rest)?),
        ["workspaces", rest @ ..] => Action::Workspaces(workspaces_cli::parse(rest)?),
        ["settings", rest @ ..] => Action::Settings(settings_cli::parse(rest)?),
        ["memory", rest @ ..] => Action::Memory {
            command: memory_cli::parse(rest)?,
            explicit_member: rest.first() == Some(&"--profile-id"),
        },
        ["projects", "list"] => Action::ProjectsList,
        ["sessions", "shell", id] => Action::SessionShell(parse_session_id(id)?),
        ["sessions", rest @ ..] => Action::Sessions(parse_sessions(rest)?),
        ["routines", rest @ ..] => Action::Routines(routines::parse(rest)?),
        ["doctor", rest @ ..] => parse_doctor(rest)?,
        ["update", rest @ ..] => Action::Update(parse_update(rest)?),
        ["profiles", "windows-open"] => Action::WindowsOpenStatus,
        ["profiles", parts @ ..] => Action::Profiles(match parts {
            ["list"] => Request::List {},
            ["create", name] if !name.starts_with('-') => Request::Create {
                name: (*name).to_owned(),
            },
            ["create", "--", name] => Request::Create {
                name: (*name).to_owned(),
            },
            ["rename", id, name] if !name.starts_with('-') => Request::Rename {
                id: parse_id(id)?,
                name: (*name).to_owned(),
            },
            ["rename", id, "--", name] => Request::Rename {
                id: parse_id(id)?,
                name: (*name).to_owned(),
            },
            ["windows-open", id] => Request::SetWindowsOpen { id: parse_id(id)? },
            ["open", id] => Request::Open { id: parse_id(id)? },
            _ => return Err(BAD_ARGS),
        }),
        _ => return Err(BAD_ARGS),
    };
    Ok(Args {
        profile_dir,
        profile_family,
        json,
        action,
    })
}

fn parse_cli_path(raw: &str) -> Result<PathBuf, &'static str> {
    if raw.is_empty() {
        return Err(BAD_ARGS);
    }
    let path = Path::new(raw);
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(BAD_ARGS);
    }
    std::path::absolute(path).map_err(|_| BAD_ARGS)
}

fn parse_doctor(mut rest: &[&str]) -> Result<Action, &'static str> {
    let mut bin_dir = None;
    let mut require_signed = false;
    while !rest.is_empty() {
        match rest {
            ["--bin-dir", value, tail @ ..] if bin_dir.is_none() => {
                bin_dir = Some(parse_cli_path(value)?);
                rest = tail;
            }
            ["--require-signed", tail @ ..] if !require_signed => {
                require_signed = true;
                rest = tail;
            }
            _ => return Err(BAD_ARGS),
        }
    }
    Ok(Action::Doctor {
        bin_dir,
        require_signed,
    })
}

fn parse_update(rest: &[&str]) -> Result<UpdateCommand, &'static str> {
    match rest {
        ["check"] => Ok(UpdateCommand::Check),
        ["verify", artifact_raw, tail @ ..] if !artifact_raw.starts_with('-') => {
            let artifact = parse_cli_path(artifact_raw)?;
            let mut manifest = None;
            let mut sha256 = None;
            let mut bytes = None;
            let mut thumbprint = None;
            let mut allow_unsigned = false;
            let mut require_signed = false;
            let mut opts = tail;
            while !opts.is_empty() {
                match opts {
                    ["--manifest", path, next @ ..] if manifest.is_none() => {
                        manifest = Some(parse_cli_path(path)?);
                        opts = next;
                    }
                    ["--sha256", hex, next @ ..] if sha256.is_none() && !hex.is_empty() => {
                        sha256 = Some((*hex).to_owned());
                        opts = next;
                    }
                    ["--bytes", val, next @ ..]
                        if bytes.is_none() && val.bytes().all(|b| b.is_ascii_digit()) =>
                    {
                        bytes = Some(val.parse::<u64>().map_err(|_| BAD_ARGS)?);
                        opts = next;
                    }
                    ["--thumbprint", pin, next @ ..]
                        if thumbprint.is_none() && !pin.is_empty() =>
                    {
                        thumbprint = Some((*pin).to_owned());
                        opts = next;
                    }
                    ["--allow-unsigned", next @ ..] if !allow_unsigned && !require_signed => {
                        allow_unsigned = true;
                        opts = next;
                    }
                    ["--require-signed", next @ ..] if !require_signed && !allow_unsigned => {
                        require_signed = true;
                        opts = next;
                    }
                    _ => return Err(BAD_ARGS),
                }
            }
            match (&manifest, &sha256) {
                (Some(_), Some(_)) | (None, None) => return Err(BAD_ARGS),
                (Some(_), None) if bytes.is_some() || thumbprint.is_some() => return Err(BAD_ARGS),
                _ => {}
            }
            Ok(UpdateCommand::Verify {
                artifact,
                manifest,
                sha256,
                bytes,
                thumbprint,
                allow_unsigned,
                require_signed,
            })
        }
        _ => Err(BAD_ARGS),
    }
}

fn run_doctor(
    profile_arg: ProfileTarget,
    bin_dir: Option<PathBuf>,
    require_signed: bool,
    json_out: bool,
    output: &mut impl Write,
) -> Result<u8, String> {
    let profile = resolve_profile(profile_arg)?;
    let default_exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let exe_dir = bin_dir.or(default_exe_dir);
    let ctx = naru_browser::diagnostics::DiagnosticsContext {
        profile_dir: &profile,
        exe_dir: exe_dir.as_deref(),
        current_version: env!("CARGO_PKG_VERSION"),
        sandbox_posture: naru_browser::diagnostics::SandboxPosture::CliUnverified,
        is_debug_build: cfg!(debug_assertions),
        require_signed_binaries: require_signed
            || naru_browser::integrity::EXPECTED_PUBLISHER_SHA256.is_some(),
    };
    let report = naru_browser::diagnostics::run_diagnostics(&ctx);
    if json_out {
        let serialized =
            serde_json::to_string(&report).map_err(|_| "진단 결과를 직렬화하지 못했습니다.")?;
        writeln!(output, "{serialized}").map_err(|_| OUTPUT_ERROR)?;
    } else {
        for check in &report.checks {
            let tag = match check.status {
                naru_browser::diagnostics::CheckStatus::Pass => "PASS",
                naru_browser::diagnostics::CheckStatus::Warn => "WARN",
                naru_browser::diagnostics::CheckStatus::Fail => "FAIL",
            };
            let detail = terminal_text(&Value::String(check.detail.clone()));
            writeln!(output, "[{tag}]\t{}\t{detail}", check.label).map_err(|_| OUTPUT_ERROR)?;
        }
    }
    Ok(if report.overall == naru_browser::diagnostics::CheckStatus::Fail {
        1
    } else {
        0
    })
}

fn run_update(command: UpdateCommand, json_out: bool, output: &mut impl Write) -> Result<(), String> {
    match command {
        UpdateCommand::Check => {
            let reply = naru_browser::update_check::handle_update_request(
                br#"{"action":"check"}"#,
                naru_browser::update_check::COMPILE_TIME_MANIFEST_URL,
                env!("CARGO_PKG_VERSION"),
            )?;
            if json_out {
                writeln!(output, "{reply}").map_err(|_| OUTPUT_ERROR)?;
            } else {
                let status = reply["status"].as_str().unwrap_or("unknown");
                let cur = reply["currentVersion"]
                    .as_str()
                    .unwrap_or(env!("CARGO_PKG_VERSION"));
                match status {
                    "unconfigured" => {
                        writeln!(
                            output,
                            "업데이트 매니페스트 URL이 구성되어 있지 않습니다 (현재 v{cur})."
                        )
                        .map_err(|_| OUTPUT_ERROR)?;
                    }
                    "up_to_date" => {
                        writeln!(output, "최신 버전입니다 (v{cur}).").map_err(|_| OUTPUT_ERROR)?;
                    }
                    "update_available" => {
                        let latest = reply["latestVersion"].as_str().unwrap_or_default();
                        writeln!(output, "새 버전 사용 가능: v{latest} (현재 v{cur})")
                            .map_err(|_| OUTPUT_ERROR)?;
                    }
                    _ => {
                        writeln!(output, "{reply}").map_err(|_| OUTPUT_ERROR)?;
                    }
                }
            }
            Ok(())
        }
        UpdateCommand::Verify {
            artifact,
            manifest,
            sha256,
            bytes,
            thumbprint,
            allow_unsigned,
            require_signed,
        } => {
            let mut default_policy = naru_browser::integrity::SignaturePolicy::from_build_env();
            if allow_unsigned {
                default_policy.require_signed = false;
            } else if require_signed {
                default_policy.require_signed = true;
            }

            let is_zip = artifact
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
            if is_zip && (require_signed || thumbprint.is_some()) {
                return Err(
                    "ZIP 아티팩트는 Authenticode 서명을 포함하지 않으므로 --require-signed 또는 --thumbprint 검증을 사용할 수 없습니다."
                        .into(),
                );
            }

            let (expected_sha, expected_bytes, manifest_pin) = if let Some(manifest_path) = manifest {
                let parsed = naru_browser::update_check::load_local_manifest(&manifest_path)
                    .map_err(|e| e.user_safe_message())?;
                if is_zip {
                    let (Some(zip_sha), Some(zip_bytes)) = (parsed.zip_sha256, parsed.zip_bytes) else {
                        return Err("매니페스트에 ZIP 아티팩트 검증 정보가 없습니다.".into());
                    };
                    (zip_sha, Some(zip_bytes), parsed.thumbprint_pin)
                } else {
                    (parsed.msi_sha256, Some(parsed.msi_bytes), parsed.thumbprint_pin)
                }
            } else {
                let raw_sha = sha256.ok_or_else(|| BAD_ARGS.to_owned())?;
                (raw_sha, bytes, thumbprint)
            };

            let policy = naru_browser::integrity::SignaturePolicy {
                require_signed: default_policy.require_signed,
                expected_thumbprint: manifest_pin
                    .as_deref()
                    .or(default_policy.expected_thumbprint),
            };
            let verified = naru_browser::update_check::verify_artifact_file(
                &artifact,
                &expected_sha,
                expected_bytes,
                policy,
            )
            .map_err(|e| e.user_safe_message())?;

            if json_out {
                let out = json!({
                    "ok": true,
                    "verification": verified,
                });
                writeln!(output, "{out}").map_err(|_| OUTPUT_ERROR)?;
            } else {
                writeln!(
                    output,
                    "검증 통과\t{}\t{}B\t{}",
                    verified.sha256, verified.bytes, verified.signature
                )
                .map_err(|_| OUTPUT_ERROR)?;
            }
            Ok(())
        }
    }
}

fn parse_id(id: &str) -> Result<String, &'static str> {
    if id == DEFAULT_ID || profile_family::valid_id(id) {
        Ok(id.to_owned())
    } else {
        Err("프로필 ID가 올바르지 않습니다. profiles list에서 ID를 확인하세요.")
    }
}

fn valid_workspace_id(id: &str) -> bool {
    // The workspace requires canonical version-4 UUIDs for conversations and projects.
    Uuid::parse_str(id).is_ok_and(|uuid| {
        uuid.get_version() == Some(Version::Random) && uuid.hyphenated().to_string() == id
    })
}

fn parse_session_id(id: &str) -> Result<String, &'static str> {
    valid_workspace_id(id)
        .then(|| id.to_owned())
        .ok_or("대화 ID가 올바르지 않습니다. sessions list에서 ID를 확인하세요.")
}

enum LaunchTarget<'a> {
    Window,
    Conversation(&'a str),
    ProfileControl,
}

fn launch_browser(profile_dir: &Path, target: LaunchTarget<'_>) -> Result<(), String> {
    const NOT_STARTED: &str = "나루 브라우저를 시작하지 못했습니다.";
    let exe = std::env::current_exe().map_err(|_| NOT_STARTED.to_owned())?;
    let dir = exe.parent().ok_or(NOT_STARTED)?;
    let host = dir.join("naru-cef.exe");
    let extension = dir.join("extension");
    if !host.is_file() {
        return Err("naru-cli와 같은 폴더에 naru-cef.exe가 필요합니다.".into());
    }
    if !extension.join("manifest.json").is_file() {
        return Err("naru-cli와 같은 폴더에 나루 기본 확장이 필요합니다.".into());
    }
    // The CEF host parses its arguments as Unicode strings. Each flag and its
    // path form one argument, even when the profile or install path has spaces.
    let profile = profile_dir.to_str().ok_or(NOT_STARTED)?;
    let extension = extension.to_str().ok_or(NOT_STARTED)?;
    let mut command = Command::new(host);
    command
        .arg(format!("--profile={profile}"))
        .arg(format!("--naru-extension={extension}"));
    match target {
        LaunchTarget::Conversation(id) => {
            if !valid_workspace_id(id) {
                return Err("대화 ID가 올바르지 않습니다.".into());
            }
            command.arg(format!("--url=chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/conversation.html#naru-session={id}"));
        }
        LaunchTarget::ProfileControl => {
            command.arg("--naru-cli-wake");
        }
        LaunchTarget::Window => {}
    }
    command
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|_| NOT_STARTED.into())
}

fn write_reply(
    output: &mut impl Write,
    reply: &Value,
    json: bool,
    windows_status_only: bool,
) -> io::Result<()> {
    if json {
        return writeln!(output, "{reply}");
    }
    for (field, label) in [
        ("created", "만든 프로필"),
        ("renamed", "이름을 바꾼 프로필"),
        ("opened", "연 프로필"),
    ] {
        if let Some(id) = reply[field].as_str() {
            return writeln!(output, "{label}  {id}");
        }
    }
    if !windows_status_only && reply["windows_open_saved"].as_bool() != Some(true) {
        for profile in reply["profiles"].as_array().into_iter().flatten() {
            writeln!(
                output,
                "{}\t{}",
                profile["id"].as_str().unwrap_or_default(),
                profile["name"].as_str().unwrap_or_default(),
            )?;
        }
    }
    let windows = &reply["windows_open"];
    let id = windows["id"].as_str().unwrap_or_default();
    let status = match (windows["applies"].as_bool(), windows["state"].as_str()) {
        (Some(true), Some("chosen")) => "지정됨",
        (Some(true), Some("fallback")) => "기본 프로필로 열림",
        (Some(true), _) => "기본값",
        _ => "이 프로필 모음에는 적용되지 않음",
    };
    writeln!(output, "Windows 링크 프로필  {id} ({status})")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProfileTarget {
    DefaultMsiFamily,
    Family(PathBuf),
    Explicit(PathBuf),
}

impl ProfileTarget {
    fn from_args(profile_dir: Option<PathBuf>, profile_family: Option<PathBuf>) -> Self {
        match (profile_dir, profile_family) {
            (Some(dir), None) => Self::Explicit(dir),
            (None, Some(family)) => Self::Family(family),
            (None, None) => Self::DefaultMsiFamily,
            (Some(_), Some(_)) => unreachable!("parse_args forbids --profile with --profile-family"),
        }
    }
}

pub(crate) fn check_not_family_metadata_dir(dir: &Path) -> Result<(), String> {
    let is_profiles_dir = dir
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            let bytes = name.as_bytes();
            bytes.len() >= 9 && bytes[bytes.len() - 9..].eq_ignore_ascii_case(b".profiles")
        });
    if !is_profiles_dir {
        return Ok(());
    }
    for marker in ["profiles.json", "developer-settings.json", "profiles.lock"] {
        match std::fs::symlink_metadata(dir.join(marker)) {
            Ok(_) => return Err(BAD_PROFILE_FAMILY.to_owned()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(BAD_PROFILE_FAMILY.to_owned()),
        }
    }
    Ok(())
}

fn family_base_target(target: ProfileTarget) -> Result<(PathBuf, bool), String> {
    match target {
        ProfileTarget::Explicit(dir) => Ok((dir, false)),
        ProfileTarget::Family(dir) => {
            naru_browser::agent_rt::paths::verify_no_reparse_chain(&dir)
                .map_err(|err| err.to_string())?;
            check_not_family_metadata_dir(&dir)?;
            Ok((dir, true))
        }
        ProfileTarget::DefaultMsiFamily => {
            let dir = profile_family::local_app_data()
                .map(|dir| profile_family::msi_default_profile(&dir))
                .ok_or_else(|| "사용자 로컬 앱 데이터 폴더를 찾지 못했습니다.".to_owned())?;
            Ok((dir, true))
        }
    }
}

fn command_profile(target: ProfileTarget, explicit_member: bool) -> Result<PathBuf, String> {
    let (base, use_family_default) = family_base_target(target)?;
    if use_family_default && !explicit_member {
        let family = profile_family::Family::of(&base)?;
        return Ok(profile_file::select_member(&family, None, true)?.1);
    }
    Ok(base)
}

fn resolve_profile(target: ProfileTarget) -> Result<PathBuf, String> {
    command_profile(target, false)
}

fn session_reply(
    profile: ProfileTarget,
    command: SessionCommand,
    confirm: impl FnOnce(&Path, &str) -> Result<bool, String>,
) -> Result<Value, String> {
    let profile = resolve_profile(profile)?;
    match command {
        SessionCommand::List {
            project_id,
            archived,
            limit,
            offset,
        } => sessions::list(&profile, project_id.as_deref(), archived, limit, offset),
        SessionCommand::Inspect { id, limit, offset } => {
            sessions::inspect(&profile, &id, limit, offset)
        }
        SessionCommand::Latest(id) => sessions::latest(&profile, &id),
        SessionCommand::Wait { id, timeout } => sessions::wait(&profile, &id, timeout),
        SessionCommand::Send { id, source } => {
            #[cfg(windows)]
            {
                let text = match source {
                    MessageText::Argument(text) => text,
                    MessageText::Stdin => {
                        read_message_stdin(io::stdin().lock(), message_text, BAD_MESSAGE_TEXT)?
                    }
                };
                naru_browser::profile_control::request_send_message(&profile, &id, &text, || {
                    sessions::ensure_sendable(&profile, &id)?;
                    launch_browser(&profile, LaunchTarget::ProfileControl)
                })?;
                Ok(json!({"ok":true,"id":id,"message_accepted":true}))
            }
            #[cfg(not(windows))]
            {
                let _ = (id, source);
                Err("대화 메시지 전송은 Windows에서 지원합니다.".into())
            }
        }
        SessionCommand::Queue(id) => sessions::queue(&profile, &id),
        SessionCommand::QueueChange {
            id,
            timestamp,
            action,
        } => {
            #[cfg(windows)]
            {
                let before = match &action {
                    QueueAction::Move { before } => *before,
                    _ => None,
                };
                let sending = matches!(action, QueueAction::SendNow);
                let start = || {
                    sessions::ensure_queued(&profile, &id, timestamp, before, sending)?;
                    launch_browser(&profile, LaunchTarget::ProfileControl)
                };
                match action {
                    QueueAction::Edit(source) => {
                        let text = match source {
                            MessageText::Argument(text) => text,
                            MessageText::Stdin => {
                                read_message_stdin(io::stdin().lock(), queue_text, BAD_QUEUE_TEXT)?
                            }
                        };
                        naru_browser::profile_control::request_queue_edit(
                            &profile, &id, timestamp, &text, start,
                        )?;
                        Ok(json!({"ok":true,"id":id,"updated_timestamp":timestamp}))
                    }
                    QueueAction::Move { before } => {
                        naru_browser::profile_control::request_queue_move(
                            &profile, &id, timestamp, before, start,
                        )?;
                        Ok(
                            json!({"ok":true,"id":id,"moved_timestamp":timestamp,"before_timestamp":before}),
                        )
                    }
                    QueueAction::SendNow => {
                        naru_browser::profile_control::request_queue_send_now(
                            &profile, &id, timestamp, start,
                        )?;
                        Ok(json!({"ok":true,"id":id,"send_requested_timestamp":timestamp}))
                    }
                    QueueAction::Remove => {
                        naru_browser::profile_control::request_queue_remove(
                            &profile, &id, timestamp, start,
                        )?;
                        Ok(json!({"ok":true,"id":id,"removed_timestamp":timestamp}))
                    }
                }
            }
            #[cfg(not(windows))]
            {
                let _ = (id, timestamp, action);
                Err("대기 메시지 변경은 Windows에서 지원합니다.".into())
            }
        }
        SessionCommand::Stop(id) => {
            #[cfg(windows)]
            {
                naru_browser::profile_control::request_stop(&profile, &id)?;
                Ok(json!({"ok": true, "stop_requested": id}))
            }
            #[cfg(not(windows))]
            {
                let _ = id;
                Err("실행 중인 대화 중단은 Windows에서 지원합니다.".into())
            }
        }
        SessionCommand::Archive { id, archived } => {
            #[cfg(windows)]
            {
                naru_browser::profile_control::request_archive(&profile, &id, archived, || {
                    sessions::ensure_listed(&profile, &id)?;
                    launch_browser(&profile, LaunchTarget::ProfileControl)
                })?;
                Ok(json!({"ok": true, "id": id, "archived": archived}))
            }
            #[cfg(not(windows))]
            {
                let _ = (id, archived);
                Err("대화 보관 및 복원은 Windows에서 지원합니다.".into())
            }
        }
        SessionCommand::Delete { id, yes } => {
            if !yes && !confirm(&profile, &id)? {
                return Ok(json!({"ok": true, "cancelled": true, "id": id}));
            }
            #[cfg(windows)]
            {
                naru_browser::profile_control::request_delete(&profile, &id, || {
                    sessions::ensure_listed(&profile, &id)?;
                    launch_browser(&profile, LaunchTarget::ProfileControl)
                })?;
                Ok(json!({"ok": true,"deleted": id}))
            }
            #[cfg(not(windows))]
            {
                Err("대화 삭제는 Windows에서 지원합니다.".into())
            }
        }
        SessionCommand::Open(id) => {
            sessions::openable(&profile, &id)?;
            launch_browser(&profile, LaunchTarget::Conversation(&id))?;
            Ok(json!({"ok":true,"opened":id}))
        }
    }
}

fn terminal_text(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}

fn saved_status_label(status: &str) -> &'static str {
    match status {
        "idle" => "대기",
        "running" => "실행 중",
        "suspended" => "일시 중지",
        "errored" => "오류",
        "interrupted" => "중단",
        "aborted" => "취소",
        _ => "알 수 없음",
    }
}

fn write_session_reply(output: &mut impl Write, value: &Value, as_json: bool) -> io::Result<()> {
    if as_json {
        return writeln!(output, "{value}");
    }
    if let (Some(id), Some(archived)) = (value["id"].as_str(), value["archived"].as_bool()) {
        let message = if archived {
            "대화를 보관했습니다."
        } else {
            "대화를 복원했습니다."
        };
        return writeln!(output, "{message}  {id}");
    }
    if let (Some(id), Some(true)) = (value["id"].as_str(), value["message_accepted"].as_bool()) {
        return writeln!(output, "대화 메시지 전송 요청을 접수했습니다.  {id}");
    }
    if let Some(stamp) = value["send_requested_timestamp"].as_i64() {
        return writeln!(output, "대기 메시지 전송을 요청했습니다.  {stamp}");
    }
    if let Some(stamp) = value["moved_timestamp"].as_i64() {
        return match value["before_timestamp"].as_i64() {
            Some(before) => writeln!(
                output,
                "대기 순서를 바꿨습니다.  {stamp} → {before} 앞"
            ),
            None => writeln!(output, "대기 순서를 바꿨습니다.  {stamp} → 맨 뒤"),
        };
    }
    if let Some(stamp) = value["updated_timestamp"].as_i64() {
        return writeln!(output, "대기 메시지를 수정했습니다.  {stamp}");
    }
    if let Some(stamp) = value["removed_timestamp"].as_i64() {
        return writeln!(output, "대기 메시지를 취소했습니다.  {stamp}");
    }
    if let Some(id) = value["deleted"].as_str() {
        return writeln!(output, "대화를 영구 삭제했습니다.  {id}");
    }
    if value["cancelled"].as_bool() == Some(true) {
        return writeln!(output, "삭제를 취소했습니다.");
    }
    if let Some(id) = value["stop_requested"].as_str() {
        return writeln!(output, "대화 실행 중단 요청을 접수했습니다.  {id}");
    }
    if let Some(id) = value["opened"].as_str() {
        return writeln!(output, "대화 열기를 요청했습니다.  {id}");
    }
    if let Some(queue) = value["queued_messages"].as_array() {
        writeln!(output, "대기 메시지 {}개", queue.len())?;
        for item in queue {
            let text = terminal_text(&item["text"]);
            let display = if text.is_empty() {
                "(텍스트 없음)"
            } else {
                &text
            };
            writeln!(output, "{}\t{display}", item["timestamp"])?;
        }
        return Ok(());
    }
    if let Some(session) = value.get("session") {
        writeln!(output, "{}", terminal_text(&session["title"]))?;
        if let (Some(status), Some(queued)) = (
            session["saved_status"].as_str(),
            session["queued_messages"].as_u64(),
        ) {
            let label = saved_status_label(status);
            writeln!(output, "저장된 상태 {label} · 대기 메시지 {queued}개")?;
        }
    }
    if let Some(answer) = value.get("latest_answer") {
        if answer.is_null() {
            writeln!(output, "표시할 완료 답변이 없습니다.")?;
        } else {
            writeln!(output, "{}", terminal_text(&answer["text"]))?;
        }
    }
    if let Some(rows) = value["sessions"].as_array() {
        for row in rows {
            writeln!(
                output,
                "{}\t{}",
                terminal_text(&row["id"]),
                terminal_text(&row["title"])
            )?;
        }
    } else if let Some(rows) = value["messages"].as_array() {
        for row in rows {
            writeln!(
                output,
                "[{}] {}",
                terminal_text(&row["role"]),
                terminal_text(&row["text"])
            )?;
        }
    }
    if value["incomplete_tail"].as_bool() == Some(true)
        || value["skipped_rows"].as_u64().unwrap_or(0) > 0
    {
        writeln!(
            output,
            "일부 대화 기록을 읽을 수 없어 확인 가능한 메시지만 표시합니다."
        )?;
    }
    if value.get("latest_answer").is_some() {
        return Ok(());
    }
    if let Some(project_id) = value["project_id"].as_str() {
        write!(output, "프로젝트 {project_id} · ")?;
    }
    writeln!(
        output,
        "전체 {}개 · 시작 위치 {}",
        value["total"], value["offset"]
    )
}

fn confirm_delete(
    id: &str,
    title: &str,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
) -> Result<bool, String> {
    write!(prompt, "{title:?} ({id}) 대화의 메시지, 세션 파일, 연결된 곁대화와 하위 작업을 영구 삭제할까요? [y/N] ")
        .and_then(|()| prompt.flush()).map_err(|_| "삭제 확인 문구를 출력할 수 없습니다.")?;
    let mut answer = String::new();
    input
        .read_line(&mut answer)
        .map_err(|_| "삭제 확인을 읽지 못했습니다.")?;
    let answer = answer.trim();
    Ok(answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes") || answer == "예")
}

fn run_session(
    profile: ProfileTarget,
    command: SessionCommand,
    confirm: impl FnOnce(&Path, &str) -> Result<bool, String>,
    output: &mut impl Write,
    as_json: bool,
) -> Result<u8, String> {
    let waiting = matches!(command, SessionCommand::Wait { .. });
    let reply = session_reply(profile, command, confirm)?;
    let mut code = 0;
    let written = if waiting {
        let timed_out = reply["timed_out"].as_bool() == Some(true);
        let succeeded = !timed_out && reply["ok"].as_bool() == Some(true);
        code = u8::from(!succeeded);
        if as_json {
            writeln!(output, "{reply}")
        } else if timed_out {
            return Err("제한 시간 안에 대화가 완료되지 않았습니다.".into());
        } else if !succeeded {
            let status = match reply["saved_status"].as_str() {
                Some("error") => "오류",
                Some("cancelled") => "취소",
                Some(status) => saved_status_label(status),
                None => "알 수 없음",
            };
            return Err(format!(
                "대화가 완료되지 않았습니다. 저장된 상태는 ‘{status}’입니다."
            ));
        } else if let Some(text) = reply["latest_answer"].get("text") {
            writeln!(output, "{}", terminal_text(text))
        } else {
            Ok(())
        }
    } else {
        write_session_reply(output, &reply, as_json)
    };
    written.and_then(|()| output.flush()).map_err(|_| OUTPUT_ERROR)?;
    Ok(code)
}

fn execute_exec_command(
    profile_target: ProfileTarget,
    exec_args: &exec::ExecArgs,
    output: &mut impl Write,
    errors: &mut impl Write,
) -> u8 {
    let profile = match command_profile(profile_target, exec_args.profile_id.is_some()) {
        Ok(profile) => profile,
        Err(err) => {
            let _ = writeln!(errors, "naru-cli: {err}");
            return exec::EXIT_RUNTIME_ERROR;
        }
    };
    let mut transport = match exec::NamedPipeExecTransport::new(
        &profile,
        exec_args.profile_id.as_deref(),
        |dir| launch_browser(dir, LaunchTarget::ProfileControl),
    ) {
        Ok(transport) => transport,
        Err(err) => {
            let _ = writeln!(errors, "naru-cli: {err}");
            return exec::EXIT_RUNTIME_ERROR;
        }
    };
    exec::run_with_transport(
        exec_args,
        io::stdin().lock(),
        &mut transport,
        exec::global_cancel_flag(),
        output,
        errors,
    )
}

fn execute_repl_command(
    profile_target: ProfileTarget,
    repl_args: &repl::ReplArgs,
    output: &mut impl Write,
    errors: &mut impl Write,
) -> u8 {
    let profile = match command_profile(profile_target, repl_args.profile_id.is_some()) {
        Ok(profile) => profile,
        Err(err) => {
            let _ = writeln!(errors, "naru-cli: {err}");
            return exec::EXIT_RUNTIME_ERROR;
        }
    };
    let cancel_flag = exec::global_cancel_flag();
    let mut transport = repl::NamedPipeReplTransport::with_cancel_flag(profile, cancel_flag, |dir| {
        launch_browser(dir, LaunchTarget::ProfileControl)
    });
    let terminal = io::stdin().is_terminal() && io::stderr().is_terminal();
    repl::run_with_transport(
        repl_args,
        io::stdin().lock(),
        terminal,
        &mut transport,
        cancel_flag,
        output,
        errors,
    )
}

fn run(
    args: Args,
    output: &mut (impl Write + Send),
    confirm: impl FnOnce(&Path, &str) -> Result<bool, String>,
) -> Result<u8, String> {
    if let Some(ref family) = args.profile_family {
        naru_browser::agent_rt::paths::verify_no_reparse_chain(family)
            .map_err(|err| err.to_string())?;
        check_not_family_metadata_dir(family)?;
    }
    let written = match args.action {
        Action::Help if args.json => writeln!(output, "{}", json!({ "ok": true, "help": HELP })),
        Action::Help => write!(output, "{HELP}"),
        Action::Exec(exec_args) => {
            return Ok(execute_exec_command(
                ProfileTarget::from_args(args.profile_dir, args.profile_family),
                &exec_args,
                output,
                &mut io::stderr().lock(),
            ));
        }
        Action::Repl(repl_args) => {
            return Ok(execute_repl_command(
                ProfileTarget::from_args(args.profile_dir, args.profile_family),
                &repl_args,
                output,
                &mut io::stderr().lock(),
            ));
        }
        Action::Mcp => {
            let (profile, use_default) =
                family_base_target(ProfileTarget::from_args(args.profile_dir, args.profile_family))?;
            mcp::serve(
                &profile,
                use_default,
                io::BufReader::new(io::stdin()),
                output,
            )?;
            Ok(())
        }
        Action::McpConfig(client) => {
            let exe = std::env::current_exe().map_err(|_| "나루 CLI 경로를 찾지 못했습니다.")?;
            let binding = match (args.profile_dir.as_deref(), args.profile_family.as_deref()) {
                (Some(path), None) => Some(mcp_config::McpProfileBinding::Profile(
                    path.to_str()
                        .ok_or("프로필 경로가 유효한 UTF-8 문자열이 아닙니다.")?,
                )),
                (None, Some(path)) => Some(mcp_config::McpProfileBinding::Family(
                    path.to_str()
                        .ok_or("프로필 모음 경로가 유효한 UTF-8 문자열이 아닙니다.")?,
                )),
                (None, None) => None,
                (Some(_), Some(_)) => unreachable!(),
            };
            output.write_all(mcp_config::format_config_with_binding(&exe, binding, client)?.as_bytes())
        }
        Action::Channels(command) => {
            let profile =
                resolve_profile(ProfileTarget::from_args(args.profile_dir, args.profile_family))?;
            channels_cli::run(&profile, command, output, args.json)?;
            Ok(())
        }
        Action::Remote(command) => {
            let profile =
                resolve_profile(ProfileTarget::from_args(args.profile_dir, args.profile_family))?;
            remote_cli::run(&profile, command, output)?;
            Ok(())
        }
        Action::Vault(command) => {
            let exit_code = match command {
                vault_cli::Command::InspectBackup(path) => {
                    vault_cli::run_inspect_backup(&path, output, args.json)?
                }
                other => {
                    let profile = resolve_profile(ProfileTarget::from_args(
                        args.profile_dir,
                        args.profile_family,
                    ))?;
                    vault_cli::run(&profile, other, output, args.json)?
                }
            };
            output.flush().map_err(|_| OUTPUT_ERROR)?;
            return Ok(exit_code);
        }
        Action::Skills(command) => {
            let profile =
                resolve_profile(ProfileTarget::from_args(args.profile_dir, args.profile_family))?;
            skills_cli::run(&profile, command, output, args.json)?;
            Ok(())
        }
        Action::Workspaces(command) => {
            let profile =
                resolve_profile(ProfileTarget::from_args(args.profile_dir, args.profile_family))?;
            workspaces_cli::run(&profile, command, output, args.json)?;
            Ok(())
        }
        Action::Settings(command) => {
            let profile =
                resolve_profile(ProfileTarget::from_args(args.profile_dir, args.profile_family))?;
            settings_cli::run(&profile, command, output, args.json)?;
            Ok(())
        }
        Action::Memory {
            command,
            explicit_member,
        } => {
            let profile = command_profile(
                ProfileTarget::from_args(args.profile_dir, args.profile_family),
                explicit_member,
            )?;
            memory_cli::run(&profile, command, output, args.json)?;
            Ok(())
        }
        Action::ProjectsList => {
            let profile =
                resolve_profile(ProfileTarget::from_args(args.profile_dir, args.profile_family))?;
            let projects = sessions::list_projects(&profile)?;
            if args.json {
                writeln!(output, "{}", json!({ "ok": true, "projects": projects }))
            } else if projects.is_empty() {
                writeln!(output, "저장된 프로젝트가 없습니다.")
            } else {
                projects.iter().try_for_each(|project| {
                    let id = terminal_text(&project["id"]);
                    let name = terminal_text(&project["name"]).replace(['\t', '\n'], " ");
                    writeln!(output, "{id}\t{name}")
                })
            }
        }
        Action::Routines(command) => {
            let profile =
                resolve_profile(ProfileTarget::from_args(args.profile_dir, args.profile_family))?;
            routines::run(&profile, command, output, args.json)?;
            Ok(())
        }
        Action::Sessions(command) => {
            return run_session(
                ProfileTarget::from_args(args.profile_dir, args.profile_family),
                command,
                confirm,
                output,
                args.json,
            );
        }
        Action::SessionShell(id) => {
            let profile =
                resolve_profile(ProfileTarget::from_args(args.profile_dir, args.profile_family))?;
            sessions::ensure_listed(&profile, &id)?;
            let terminal = io::stdin().is_terminal() && io::stderr().is_terminal();
            return session_shell::run(
                &id,
                args.json,
                terminal,
                io::stdin().lock(),
                output,
                &mut io::stderr(),
                |command, out| {
                    run_session(
                        ProfileTarget::Explicit(profile.clone()),
                        command,
                        |_, _| Err(BAD_ARGS.into()),
                        out,
                        args.json,
                    )
                },
            );
        }
        Action::Doctor {
            bin_dir,
            require_signed,
        } => {
            let exit_code = run_doctor(
                ProfileTarget::from_args(args.profile_dir, args.profile_family),
                bin_dir,
                require_signed,
                args.json,
                output,
            )?;
            output.flush().map_err(|_| OUTPUT_ERROR)?;
            return Ok(exit_code);
        }
        Action::Update(command) => {
            run_update(command, args.json, output)?;
            output.flush().map_err(|_| OUTPUT_ERROR)?;
            return Ok(0);
        }
        action => {
            let (request, windows_status_only) = match action {
                Action::Help
                | Action::Exec(_)
                | Action::Repl(_)
                | Action::Mcp
                | Action::McpConfig(_)
                | Action::Channels(_)
                | Action::Remote(_)
                | Action::Vault(_)
                | Action::Skills(_)
                | Action::Workspaces(_)
                | Action::Settings(_)
                | Action::Memory { .. }
                | Action::ProjectsList
                | Action::Sessions(_)
                | Action::SessionShell(_)
                | Action::Routines(_)
                | Action::Doctor { .. }
                | Action::Update(_) => {
                    unreachable!()
                }
                Action::WindowsOpenStatus => (Request::List {}, true),
                Action::Profiles(request) => (request, false),
            };
            let reply = profile_family::handle_cli_request(
                args.profile_dir
                    .as_deref()
                    .or(args.profile_family.as_deref()),
                request,
                |profile| launch_browser(profile, LaunchTarget::Window),
            )?;
            write_reply(output, &reply, args.json, windows_status_only)
        }
    };
    written
        .and_then(|()| output.flush())
        .map_err(|_| OUTPUT_ERROR)?;
    Ok(0)
}

fn command_exit(
    args: impl IntoIterator<Item = OsString>,
    output: &mut (impl Write + Send),
    errors: &mut impl Write,
) -> u8 {
    let (code, error) = match parse_args(args) {
        Err(error) => (2, error.to_owned()),
        Ok(args)
            if matches!(
                args.action,
                Action::Sessions(SessionCommand::Delete { yes: false, .. })
            ) && !(io::stdin().is_terminal() && io::stderr().is_terminal()) =>
        {
            (2, "비대화형 삭제에는 --yes가 필요합니다.".to_owned())
        }
        Ok(Args {
            profile_dir,
            profile_family,
            action: Action::Exec(exec_args),
            ..
        }) => {
            return execute_exec_command(
                ProfileTarget::from_args(profile_dir, profile_family),
                &exec_args,
                output,
                errors,
            );
        }
        Ok(Args {
            profile_dir,
            profile_family,
            action: Action::Repl(repl_args),
            ..
        }) => {
            return execute_repl_command(
                ProfileTarget::from_args(profile_dir, profile_family),
                &repl_args,
                output,
                errors,
            );
        }
        Ok(args) => match run(args, output, |profile, id| {
            let title = sessions::title(profile, id)?;
            confirm_delete(id, &title, &mut io::stdin().lock(), errors)
        }) {
            Err(error) => (1, error),
            Ok(code) => return code,
        },
    };
    let _ = writeln!(errors, "naru-cli: {error}");
    code
}

struct SendStdout;

impl Write for SendStdout {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        io::stdout().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}

fn main() -> ExitCode {
    ExitCode::from(command_exit(
        std::env::args_os().skip(1),
        &mut SendStdout,
        &mut io::stderr().lock(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION_ID: &str = "12345678-1234-4abc-8def-1234567890ab";

    fn parse(args: &[&str]) -> Result<Args, &'static str> {
        parse_args(args.iter().copied().map(OsString::from))
    }

    #[test]
    fn queue_edits_parse_timestamp_and_support_utf8_stdin() {
        let expected = |action| {
            Action::Sessions(SessionCommand::QueueChange {
                id: SESSION_ID.into(),
                timestamp: 42,
                action,
            })
        };
        assert_eq!(
            parse(&["sessions", "queue", SESSION_ID, "remove", "42"])
                .unwrap()
                .action,
            expected(QueueAction::Remove)
        );
        assert_eq!(
            parse(&["sessions", "queue", SESSION_ID, "edit", "42", "--stdin"])
                .unwrap()
                .action,
            expected(QueueAction::Edit(MessageText::Stdin))
        );
        assert_eq!(
            parse(&["sessions", "queue", SESSION_ID, "edit", "42", "--", "--stdin"])
                .unwrap()
                .action,
            expected(QueueAction::Edit(MessageText::Argument("--stdin".into())))
        );
        for args in [
            vec!["edit", "0042", "새 문장"],
            vec!["edit", "42", "   "],
            vec!["remove", "42", "여분"],
            vec!["remove", "4.2"],
            vec!["edit", "42", "--unknown"],
        ] {
            let mut words = vec!["sessions", "queue", SESSION_ID];
            words.extend(args);
            assert!(parse(&words).is_err());
        }
        let read_queue_stdin = |input: &[u8]| read_message_stdin(input, queue_text, BAD_QUEUE_TEXT);
        assert_eq!(
            read_queue_stdin("\u{feff}첫 줄\n둘째 줄\r\n".as_bytes()).unwrap(),
            "첫 줄\n둘째 줄"
        );
        assert!(read_queue_stdin(&[0xff][..]).is_err());
        assert!(read_queue_stdin("글".repeat(MAX_MESSAGE_CHARS + 1).as_bytes()).is_err());
    }

    #[test]
    fn send_requires_one_text_argument_or_utf8_stdin() {
        let expected = |source| SessionCommand::Send {
            id: SESSION_ID.into(),
            source,
        };
        let multiline = "첫 줄\n둘째 줄";
        let argument = parse_sessions(&["send", SESSION_ID, multiline]).unwrap();
        assert!(!format!("{argument:?}").contains("첫 줄"));
        assert_eq!(argument, expected(MessageText::Argument(multiline.into())));
        assert_eq!(
            parse_sessions(&["send", SESSION_ID, "--stdin"]).unwrap(),
            expected(MessageText::Stdin)
        );
        assert_eq!(
            parse_sessions(&["send", SESSION_ID, "--", "--stdin"]).unwrap(),
            expected(MessageText::Argument("--stdin".into()))
        );
        for args in [
            &["send", SESSION_ID][..],
            &["send", SESSION_ID, "--"],
            &["send", SESSION_ID, "--model"],
            &["send", SESSION_ID, "--stdin", "extra"],
            &["send", SESSION_ID, "first", "second"],
            &["send", "bad-id", "text"],
        ] {
            assert!(parse_sessions(args).is_err());
        }
        let read_stdin = |input: &[u8]| read_message_stdin(input, message_text, BAD_MESSAGE_TEXT);
        assert_eq!(
            read_stdin("\u{feff}첫 줄\r\n둘째 줄\r\n".as_bytes()).unwrap(),
            "첫 줄\r\n둘째 줄"
        );
        assert!(read_stdin(&[0xff]).is_err());
        let max = "📝".repeat(MAX_MESSAGE_CHARS);
        assert_eq!(read_stdin(max.as_bytes()).unwrap(), max);
        let too_long = format!("{max}줄");
        for input in ["\r\n\t", &too_long] {
            assert_eq!(
                parse_sessions(&["send", SESSION_ID, input]),
                Err(BAD_MESSAGE_TEXT)
            );
            assert_eq!(read_stdin(input.as_bytes()), Err(BAD_MESSAGE_TEXT.into()));
        }
    }

    #[test]
    fn wait_parses_whole_nonnegative_seconds_and_rejects_other_options() {
        for (options, seconds) in [
            (&[][..], 60),
            (&["--timeout", "0"][..], 0),
            (&["--timeout", "0042"][..], 42),
            (&["--timeout", "18446744073709551615"][..], u64::MAX),
        ] {
            let mut words = vec!["--json", "sessions", "wait", SESSION_ID];
            words.extend_from_slice(options);
            let args = parse(&words).unwrap();
            assert!(args.json);
            assert_eq!(
                args.action,
                Action::Sessions(SessionCommand::Wait {
                    id: SESSION_ID.into(),
                    timeout: Duration::from_secs(seconds),
                })
            );
        }
        for words in [
            &["wait"][..],
            &["wait", "invalid"],
            &["wait", SESSION_ID, "--timeout"],
            &["wait", SESSION_ID, "--timeout", ""],
            &["wait", SESSION_ID, "--timeout", "-1"],
            &["wait", SESSION_ID, "--timeout", "+1"],
            &["wait", SESSION_ID, "--timeout", "1.5"],
            &["wait", SESSION_ID, "--timeout", "18446744073709551616"],
            &["wait", SESSION_ID, "--timeout", "1", "--timeout", "2"],
            &["wait", SESSION_ID, "--timeout=0"],
            &["wait", SESSION_ID, "--json"],
            &["wait", "--timeout", "0", SESSION_ID],
        ] {
            let mut args = vec!["sessions"];
            args.extend_from_slice(words);
            let mut output = Vec::new();
            let mut errors = Vec::new();
            assert_eq!(
                command_exit(
                    args.into_iter().map(OsString::from),
                    &mut output,
                    &mut errors,
                ),
                2,
                "{words:?}"
            );
            assert!(output.is_empty());
            assert!(errors.starts_with(b"naru-cli: "));
        }
    }

    #[test]
    fn wait_command_reports_exit_codes_and_output_for_saved_sessions() {
        use naru_browser::{
            agent_rt::{session, transcript},
            shell_core::DATA_DIR_NAME,
        };
        use std::fs;

        struct TestProfile(PathBuf);
        impl Drop for TestProfile {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let root = std::env::temp_dir().join(format!("naru-cli-wait-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let profile = TestProfile(root);
        let run_wait = |as_json| {
            let mut args = vec!["--profile", profile.0.to_str().unwrap()];
            if as_json {
                args.push("--json");
            }
            args.extend(["sessions", "wait", SESSION_ID, "--timeout", "0"]);
            let mut output = Vec::new();
            let mut errors = Vec::new();
            let code = command_exit(
                args.into_iter().map(OsString::from),
                &mut output,
                &mut errors,
            );
            (
                code,
                String::from_utf8(output).unwrap(),
                String::from_utf8(errors).unwrap(),
            )
        };

        let missing = run_wait(true);
        assert_eq!(missing.0, 1);
        assert!(missing.1.is_empty());
        assert!(missing.2.contains("대화를 찾을 수 없습니다"));

        let account = profile.0.join(DATA_DIR_NAME).join("ai");
        let folder = session::folder_name("2026-11-21", SESSION_ID);
        let dir = account.join(session::SESSIONS_DIR).join(&folder);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            account.join("workspace.json"),
            json!({
                "version": 2, "projects": [], "active_id": null,
                "conversations": [{
                    "id": SESSION_ID, "title": "대화 제목", "project_id": null,
                    "provider": "openai-codex", "model": "example", "messages": [],
                    "archived": false, "created_at": 1, "updated_at": 2,
                    "runtime": "v1", "session_dir": folder
                }]
            })
            .to_string(),
        )
        .unwrap();
        let transcript_path = dir.join(transcript::FILE_NAME);
        fs::write(
            &transcript_path,
            format!(
                "{}\n",
                json!({
                    "role": "assistant", "timestamp": 3, "stopReason": "stop",
                    "provider": "openai-codex", "model": "example",
                    "content": [{"type": "text", "text": "첫 줄\n둘째 줄"}]
                })
            ),
        )
        .unwrap();

        for (status, code, timed_out, error) in [
            ("idle", 0, false, ""),
            ("running", 1, true, "제한 시간"),
            ("suspended", 1, true, "제한 시간"),
            ("errored", 1, false, "오류"),
            ("interrupted", 1, false, "중단"),
            ("aborted", 1, false, "취소"),
        ] {
            fs::write(
                dir.join(session::SESSION_FILE),
                json!({
                    "version": session::VERSION, "id": SESSION_ID, "status": status,
                    "permission_mode": "guard", "cwd": "", "parent_id": null,
                    "routine_id": null, "final_confirm": false,
                    "model": { "provider": "openai-codex", "id": "example" },
                    "created_at_ms": 1, "updated_at_ms": 2, "system_prompt": ""
                })
                .to_string(),
            )
            .unwrap();

            let (json_code, output, errors) = run_wait(true);
            assert_eq!(json_code, code, "{status}");
            assert!(errors.is_empty(), "{status} {errors}");
            assert_eq!(output.lines().count(), 1);
            assert!(output.ends_with('\n'));
            let reply: Value = serde_json::from_str(&output).unwrap();
            assert_eq!(reply.as_object().unwrap().len(), 5);
            assert_eq!(reply["id"], SESSION_ID);
            assert_eq!(reply["ok"], code == 0);
            assert_eq!(reply["saved_status"], status);
            assert_eq!(reply["timed_out"], timed_out);
            assert!(reply.get("latest_answer").is_some());

            let (plain_code, output, errors) = run_wait(false);
            assert_eq!(plain_code, code, "{status}");
            if code == 0 {
                assert_eq!(reply["latest_answer"]["text"], "첫 줄\n둘째 줄");
                assert_eq!(output, "첫 줄\n둘째 줄\n");
                assert!(errors.is_empty());
                fs::write(&transcript_path, b"").unwrap();
                assert_eq!(run_wait(false), (0, String::new(), String::new()));
            } else {
                assert!(output.is_empty());
                assert!(errors.contains(error), "{status} {errors}");
            }
        }
    }

    #[test]
    fn send_confirmation_outputs_acceptance_and_id() {
        let value = json!({ "ok": true, "id": SESSION_ID, "message_accepted": true });
        let mut output = Vec::new();
        write_session_reply(&mut output, &value, true).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), value);
        output.clear();
        write_session_reply(&mut output, &value, false).unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap().trim_end(),
            format!("대화 메시지 전송 요청을 접수했습니다.  {SESSION_ID}")
        );
    }

    #[test]
    fn queue_delivery_parses_explicit_positions_and_rejects_ambiguous_requests() {
        let expected = |action| {
            Action::Sessions(SessionCommand::QueueChange {
                id: SESSION_ID.into(),
                timestamp: 7,
                action,
            })
        };
        for (tail, action) in [
            (vec!["send-now", "7"], QueueAction::SendNow),
            (
                vec!["move", "7", "--end"],
                QueueAction::Move { before: None },
            ),
            (
                vec!["move", "7", "--before", "12"],
                QueueAction::Move { before: Some(12) },
            ),
        ] {
            let mut args = vec!["sessions", "queue", SESSION_ID];
            args.extend(tail);
            assert_eq!(parse(&args).unwrap().action, expected(action));
        }
        for tail in [
            vec!["send-now", "7", "--yes"],
            vec!["move", "7"],
            vec!["move", "7", "--before"],
            vec!["move", "7", "--before", "012"],
            vec!["move", "7", "--end", "12"],
        ] {
            let mut args = vec!["sessions", "queue", SESSION_ID];
            args.extend(tail);
            assert!(parse(&args).is_err());
        }
    }

    #[test]
    fn queue_command_preserves_order_and_displays_empty_messages() {
        assert_eq!(
            parse(&["sessions", "queue", SESSION_ID]).unwrap().action,
            Action::Sessions(SessionCommand::Queue(SESSION_ID.into()))
        );
        assert!(parse(&["sessions", "queue", "bad-id"]).is_err());
        assert!(parse(&["sessions", "queue", SESSION_ID, "--yes"]).is_err());
        let mut output = Vec::new();
        let value = json!({"queued_messages":[{"timestamp":10,"text":"첫 메시지"},{"timestamp":11,"text":""}]});
        write_session_reply(&mut output, &value, false).unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "대기 메시지 2개\n10\t첫 메시지\n11\t(텍스트 없음)\n"
        );
    }

    #[test]
    fn delete_requires_explicit_confirmation() {
        for words in [
            ["sessions", "delete", SESSION_ID, "--yes"],
            ["sessions", "delete", "--yes", SESSION_ID],
        ] {
            assert_eq!(
                parse(&words).unwrap().action,
                Action::Sessions(SessionCommand::Delete {
                    id: SESSION_ID.into(),
                    yes: true
                })
            );
        }
        assert!(parse(&["sessions", "delete", SESSION_ID, "--yes", "--yes"]).is_err());
        assert!(parse(&["sessions", "delete", "invalid", "--yes"]).is_err());
        for (answer, expected) in [
            ("", false),
            ("\n", false),
            ("no\n", false),
            ("yes please\n", false),
            ("Y\n", true),
            ("yes\n", true),
            ("예\n", true),
        ] {
            let mut prompt = Vec::new();
            assert_eq!(
                confirm_delete(
                    SESSION_ID,
                    "제목\n둘째 줄",
                    &mut answer.as_bytes(),
                    &mut prompt
                )
                .unwrap(),
                expected
            );
            let message = String::from_utf8(prompt).unwrap();
            assert!(
                message.contains(SESSION_ID)
                    && message.contains("제목\\n둘째 줄")
                    && message.contains("[y/N]")
            );
        }
        let profile = std::env::temp_dir().join(format!("naru-cancel-delete-{}", Uuid::new_v4()));
        let args = parse(&[
            "--profile",
            profile.to_str().unwrap(),
            "--json",
            "sessions",
            "delete",
            SESSION_ID,
        ])
        .unwrap();
        let mut output = Vec::new();
        run(args, &mut output, |dir, id| {
            assert_eq!((dir, id), (profile.as_path(), SESSION_ID));
            Ok(false)
        })
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            json!({"ok":true,"cancelled":true,"id":SESSION_ID})
        );
        assert!(!profile.exists());
    }

    #[test]
    fn exit_codes_distinguish_invalid_commands_and_failed_operations() {
        let profile = std::env::temp_dir().join(format!("naru-cli-exit-{}", Uuid::new_v4()));
        let profile = profile.to_str().unwrap();
        for (args, expected) in [
            (
                ["--profile", "relative", "sessions", "inspect", SESSION_ID],
                2,
            ),
            (["--profile", profile, "sessions", "inspect", "Ab_c-1"], 2),
            (["--profile", profile, "sessions", "inspect", SESSION_ID], 1),
            (
                ["--profile", profile, "profiles", "open", "p0123456789abcd"],
                1,
            ),
        ] {
            let mut output = Vec::new();
            let mut errors = Vec::new();
            let code = command_exit(args.map(OsString::from), &mut output, &mut errors);
            assert_eq!(code, expected, "{args:?}");
            assert!(output.is_empty());
            assert!(errors.starts_with(b"naru-cli: "));
        }

        struct BrokenOutput;
        impl Write for BrokenOutput {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        let mut errors = Vec::new();
        assert_eq!(
            command_exit([OsString::from("--help")], &mut BrokenOutput, &mut errors),
            1
        );
        assert!(errors.starts_with(b"naru-cli: "));
    }

    #[test]
    fn parses_profile_actions_with_strict_arity() {
        let id = "p0123456789abcd";
        for (words, expected) in [
            (vec!["list"], Action::Profiles(Request::List {})),
            (
                vec!["create", "한글 이름"],
                Action::Profiles(Request::Create {
                    name: "한글 이름".into(),
                }),
            ),
            (
                vec!["rename", id, "--", "-새 이름"],
                Action::Profiles(Request::Rename {
                    id: id.into(),
                    name: "-새 이름".into(),
                }),
            ),
            (vec!["windows-open"], Action::WindowsOpenStatus),
            (
                vec!["windows-open", id],
                Action::Profiles(Request::SetWindowsOpen { id: id.into() }),
            ),
            (
                vec!["windows-open", DEFAULT_ID],
                Action::Profiles(Request::SetWindowsOpen {
                    id: DEFAULT_ID.into(),
                }),
            ),
            (
                vec!["open", DEFAULT_ID],
                Action::Profiles(Request::Open {
                    id: DEFAULT_ID.into(),
                }),
            ),
        ] {
            let mut args = vec!["--json", "profiles"];
            args.extend(words);
            let parsed = parse(&args).unwrap();
            assert!(parsed.json);
            assert_eq!(parsed.action, expected);
        }
        for args in [
            vec![],
            vec!["--json", "--json", "--help"],
            vec!["--profile", "relative", "profiles", "list"],
            vec!["--help", "profiles", "list"],
            vec!["profiles"],
            vec!["profiles", "list", "--json"],
            vec!["profiles", "create", "--json"],
            vec!["profiles", "create", "a", "b"],
            vec!["profiles", "rename", id],
            vec!["profiles", "open", "../default"],
            vec!["profiles", "open", "p0123456789ABCD"],
            vec!["profiles", "windows-open", DEFAULT_ID, id],
        ] {
            assert!(parse(&args).is_err(), "accepted {args:?}");
        }
    }

    #[test]
    fn session_commands_validate_ids_and_pagination() {
        assert_eq!(
            parse_sessions(&["list", "--offset", "12", "--archived", "--limit", "200"]).unwrap(),
            SessionCommand::List {
                project_id: None,
                archived: true,
                limit: 200,
                offset: 12
            }
        );
        assert_eq!(
            parse_sessions(&["inspect", SESSION_ID]).unwrap(),
            SessionCommand::Inspect {
                id: SESSION_ID.into(),
                limit: 50,
                offset: 0
            }
        );
        assert_eq!(
            parse_sessions(&["open", SESSION_ID]).unwrap(),
            SessionCommand::Open(SESSION_ID.into())
        );
        assert_eq!(
            parse_sessions(&["stop", SESSION_ID]).unwrap(),
            SessionCommand::Stop(SESSION_ID.into())
        );
        for (verb, archived) in [("archive", true), ("restore", false)] {
            assert_eq!(
                parse_sessions(&[verb, SESSION_ID]).unwrap(),
                SessionCommand::Archive {
                    id: SESSION_ID.into(),
                    archived
                }
            );
            assert!(parse_sessions(&[verb, "bad-id"]).is_err());
            assert!(parse_sessions(&[verb, SESSION_ID, "--archived"]).is_err());
        }
        for args in [
            &["open", "../escape"][..],
            &["open", "Ab_c-1"],
            &["inspect", "12345678-1234-4ABC-8DEF-1234567890AB"],
            &["inspect", "12345678-1234-5abc-8def-1234567890ab"],
            &["open", SESSION_ID, "--limit", "2"],
            &["inspect", SESSION_ID, "--archived"],
            &["inspect", SESSION_ID, "--latest", "--offset", "1"],
            &["list", "--latest"],
            &["list", "--limit", "0"],
            &["list", "--limit", "201"],
            &["list", "--offset", "-1"],
            &["list", "--limit", "3", "--limit", "4"],
            &["list", "--archived", "--archived"],
            &["list", "--project"],
            &["list", "--project", "프로젝트 이름"],
            &["list", "--project", "12345678-1234-4ABC-8DEF-1234567890AB"],
            &["list", "--project", "12345678-1234-5abc-8def-1234567890ab"],
            &["list", "--project", SESSION_ID, "--project", SESSION_ID],
            &["inspect", SESSION_ID, "--project", SESSION_ID],
        ] {
            assert!(parse_sessions(args).is_err(), "accepted {args:?}");
        }
    }

    #[test]
    fn latest_answer_has_compact_text_and_json_output() {
        assert_eq!(
            parse_sessions(&["inspect", SESSION_ID, "--latest"]).unwrap(),
            SessionCommand::Latest(SESSION_ID.into())
        );
        let mut reply = json!({"ok":true, "session":{"title":"저장된 대화", "saved_status":"idle", "queued_messages":2},
            "latest_answer":{"role":"assistant","text":"마지막 답변"}});
        let mut out = Vec::new();
        write_session_reply(&mut out, &reply, false).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "저장된 대화\n저장된 상태 대기 · 대기 메시지 2개\n마지막 답변\n"
        );
        reply["latest_answer"] = Value::Null;
        let mut out = Vec::new();
        write_session_reply(&mut out, &reply, false).unwrap();
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("표시할 완료 답변이 없습니다."));
        let mut out = Vec::new();
        write_session_reply(&mut out, &reply, true).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&out).unwrap(), reply);
    }

    #[cfg(windows)]
    #[test]
    fn accepts_a_unicode_absolute_profile_folder_after_json_option() {
        let path = r"D:\나루 시험\Profile";
        let args = parse(&["--json", "--profile", path, "profiles", "list"]).unwrap();
        assert_eq!(args.profile_dir.as_deref(), Some(Path::new(path)));
        assert!(parse(&["--profile", path, "--profile", path, "profiles", "list"]).is_err());
    }

    #[test]
    fn json_help_and_replies_write_one_document() {
        let mut output = Vec::new();
        let mut errors = Vec::new();
        assert_eq!(
            command_exit(
                ["--json", "--help"].map(OsString::from),
                &mut output,
                &mut errors,
            ),
            0
        );
        assert!(errors.is_empty());
        let parsed: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(parsed, json!({ "ok": true, "help": HELP }));
        assert_eq!(output.iter().filter(|&&byte| byte == b'\n').count(), 1);

        output.clear();
        let reply = json!({ "ok": true, "profiles": [{ "id": "default", "name": "기본 프로필" }] });
        write_reply(&mut output, &reply, true, false).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), reply);
        assert_eq!(output.iter().filter(|&&byte| byte == b'\n').count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn exec_and_repl_subcommands_route_over_profile_pipe_and_enforce_exit_codes() {
        use naru_browser::profile_control::{
            self, ExecPollReply, ExecStartReply, PipeCommand, PipeReply, ReplEvalReply,
        };
        use std::fs;

        let profile = std::env::temp_dir().join(format!("naru-cli-exec-repl-{}", Uuid::new_v4()));
        fs::create_dir(&profile).unwrap();
        let prof_str = profile.to_str().unwrap();

        let server = profile_control::serve_with_dev(
            &profile,
            |_, _| Ok(()),
            |cmd, id| match cmd {
                PipeCommand::ExecStart { session_id, .. } => Ok(PipeReply::ExecStarted(
                    ExecStartReply {
                        session_id: session_id.unwrap_or_else(|| id.to_owned()),
                        run_id: "r_cli".into(),
                        turn_id: "t_cli".into(),
                        resumed: false,
                    },
                )),
                PipeCommand::ExecPoll { .. } => Ok(PipeReply::ExecPolled(ExecPollReply {
                    events: vec![json!({
                        "event": "completed",
                        "session_id": SESSION_ID,
                        "answer": "CLI 응답 완료"
                    })],
                    done: true,
                })),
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
                    value: Some(json!(7)),
                    artifacts: Vec::new(),
                    error: None,
                    timed_out: false,
                })),
                _ => Err("unexpected".into()),
            },
        )
        .unwrap();

        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = command_exit(
            ["--profile", prof_str, "exec", "안녕하세요"].map(OsString::from),
            &mut out,
            &mut err,
        );
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
        assert_eq!(String::from_utf8(out).unwrap(), "CLI 응답 완료\n");

        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = command_exit(
            ["--profile", prof_str, "--json", "repl", "3 + 4"].map(OsString::from),
            &mut out,
            &mut err,
        );
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["value"], 7);

        let (mut out, mut err) = (Vec::new(), Vec::new());
        let bad_code = command_exit(
            [
                "--profile",
                prof_str,
                "exec",
                "--permission-mode",
                "full-access",
                "차단",
            ]
            .map(OsString::from),
            &mut out,
            &mut err,
        );
        assert_eq!(bad_code, 2);

        drop(server);
        fs::remove_dir_all(&profile).unwrap();
    }

    #[test]
    fn doctor_and_update_cli_parse_validate_and_verify_round_trip() {
        use sha2::{Digest, Sha256};
        use std::fs;

        assert_eq!(
            parse(&["--json", "update", "check"]).unwrap().action,
            Action::Update(UpdateCommand::Check)
        );
        assert!(parse(&["update", "unknown"]).is_err());
        assert!(parse(&["update", "verify", "a.msi"]).is_err());
        assert!(parse(&[
            "update",
            "verify",
            "a.msi",
            "--manifest",
            "m.json",
            "--sha256",
            &"a".repeat(64)
        ])
        .is_err());
        assert!(parse(&[
            "update",
            "verify",
            "a.msi",
            "--sha256",
            &"a".repeat(64),
            "--allow-unsigned",
            "--require-signed"
        ])
        .is_err());
        assert!(parse(&["update", "verify", "../evil.msi", "--sha256", &"a".repeat(64)]).is_err());

        let temp_dir = std::env::temp_dir().join(format!("naru-cli-ga-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let profile = temp_dir.join("profile");
        fs::create_dir_all(&profile).unwrap();

        let zip_path = temp_dir.join("bundle.zip");
        let mut zip_bytes = vec![0x5Au8; 4096];
        zip_bytes[..4].copy_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
        fs::write(&zip_path, &zip_bytes).unwrap();
        let zip_sha: String = Sha256::digest(&zip_bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();

        let (mut out, mut err) = (Vec::new(), Vec::new());
        let ok_verify = command_exit(
            [
                OsString::from("--json"),
                OsString::from("update"),
                OsString::from("verify"),
                zip_path.as_os_str().to_os_string(),
                OsString::from("--sha256"),
                OsString::from(&zip_sha),
                OsString::from("--bytes"),
                OsString::from("4096"),
                OsString::from("--allow-unsigned"),
            ],
            &mut out,
            &mut err,
        );
        assert_eq!(ok_verify, 0, "{}", String::from_utf8_lossy(&err));
        let parsed_verify: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed_verify["ok"], true);
        assert_eq!(parsed_verify["verification"]["sha256"], zip_sha);

        let (mut out, mut err) = (Vec::new(), Vec::new());
        let bad_verify = command_exit(
            [
                OsString::from("update"),
                OsString::from("verify"),
                zip_path.as_os_str().to_os_string(),
                OsString::from("--sha256"),
                OsString::from("0".repeat(64)),
                OsString::from("--allow-unsigned"),
            ],
            &mut out,
            &mut err,
        );
        assert_eq!(bad_verify, 1);

        for forbidden_flag in ["--require-signed", "--thumbprint"] {
            let mut argv = vec![
                OsString::from("update"),
                OsString::from("verify"),
                zip_path.as_os_str().to_os_string(),
                OsString::from("--sha256"),
                OsString::from(&zip_sha),
                OsString::from(forbidden_flag),
            ];
            if forbidden_flag == "--thumbprint" {
                argv.push(OsString::from("a".repeat(64)));
            }
            let (mut out, mut err) = (Vec::new(), Vec::new());
            assert_eq!(command_exit(argv, &mut out, &mut err), 1);
        }

        let (mut out, mut err) = (Vec::new(), Vec::new());
        let doc_code = command_exit(
            [
                OsString::from("--profile"),
                profile.as_os_str().to_os_string(),
                OsString::from("--json"),
                OsString::from("doctor"),
                OsString::from("--bin-dir"),
                temp_dir.as_os_str().to_os_string(),
            ],
            &mut out,
            &mut err,
        );
        // Empty temp bin-dir is missing required helper binaries, so overall status is Fail (exit 1).
        assert_eq!(doc_code, 1, "{}", String::from_utf8_lossy(&err));
        let doc_json: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(doc_json["ok"], false);
        assert_eq!(doc_json["checks"].as_array().unwrap().len(), 8);

        fs::remove_dir_all(&temp_dir).unwrap();
    }

    #[test]
    fn profile_family_flag_validates_exclusivity_and_formats_mcp_config() {
        let family_path = std::env::temp_dir().join("NaruFamilyBase");
        let family_str = family_path.to_str().unwrap();

        let parsed = parse(&["--profile-family", family_str, "mcp"]).unwrap();
        assert_eq!(parsed.profile_dir, None);
        assert_eq!(parsed.profile_family.as_deref(), Some(family_path.as_path()));
        assert_eq!(parsed.action, Action::Mcp);

        for invalid in [
            vec!["--profile-family", "relative", "mcp"],
            vec!["--profile-family", family_str, "--help"],
            vec!["--profile", family_str, "--profile-family", family_str, "mcp"],
            vec!["--profile-family", family_str, "--profile", family_str, "mcp"],
            vec![
                "--profile-family",
                family_path.join("..").join("Other").to_str().unwrap(),
                "mcp",
            ],
        ] {
            assert!(parse(&invalid).is_err(), "accepted {invalid:?}");
        }

        // A legitimate profile directory whose basename happens to end with `.profiles`
        // parses and executes cleanly, while passing the `.profiles` metadata dir fails.
        let root = std::env::temp_dir().join(format!("naru-cli-dotprofiles-{}", Uuid::new_v4()));
        let custom_profile = root.join("Work.profiles");
        let metadata_dir = root.join("Work.profiles.profiles");
        std::fs::create_dir_all(&custom_profile).unwrap();
        std::fs::create_dir_all(&metadata_dir).unwrap();
        std::fs::write(
            metadata_dir.join("developer-settings.json"),
            r#"{"default_cli_profile":"last_used","external_mcp_enabled":true}"#,
        )
        .unwrap();
        std::fs::write(metadata_dir.join("profiles.lock"), b"").unwrap();

        let dot_str = custom_profile.to_str().unwrap();
        let meta_str = metadata_dir.to_str().unwrap();
        let parsed_dot = parse(&["--profile-family", dot_str, "mcp"]).unwrap();
        assert_eq!(parsed_dot.profile_family.as_deref(), Some(custom_profile.as_path()));
        let (resolved_base, use_default) =
            family_base_target(ProfileTarget::Family(custom_profile.clone())).unwrap();
        assert_eq!(resolved_base, custom_profile);
        assert!(use_default);
        let err = family_base_target(ProfileTarget::Family(metadata_dir.clone())).unwrap_err();
        assert_eq!(err, BAD_PROFILE_FAMILY);

        let mut mcp_out = Vec::new();
        let mut mcp_err = Vec::new();
        let meta_code = command_exit(
            [
                OsString::from("--profile-family"),
                OsString::from(meta_str),
                OsString::from("mcp"),
            ],
            &mut mcp_out,
            &mut mcp_err,
        );
        assert_eq!(meta_code, 1);
        assert!(String::from_utf8_lossy(&mcp_err).contains(BAD_PROFILE_FAMILY));

        // Real `.profiles` metadata dir is also rejected on `mcp config` and `profiles list`.
        for args in [
            vec!["--profile-family", meta_str, "mcp", "config", "--client", "codex"],
            vec!["--profile-family", meta_str, "profiles", "list"],
        ] {
            mcp_out.clear();
            mcp_err.clear();
            let code = command_exit(args.into_iter().map(OsString::from), &mut mcp_out, &mut mcp_err);
            assert_eq!(code, 1);
            assert!(mcp_out.is_empty());
            assert!(String::from_utf8_lossy(&mcp_err).contains(BAD_PROFILE_FAMILY));
        }

        // Upper/mixed-case `.PROFILES` metadata dir is rejected case-insensitively.
        let upper_meta = root.join("Upper.PROFILES");
        std::fs::create_dir_all(&upper_meta).unwrap();
        std::fs::write(upper_meta.join("profiles.lock"), b"").unwrap();
        assert_eq!(
            check_not_family_metadata_dir(&upper_meta),
            Err(BAD_PROFILE_FAMILY.to_owned())
        );
        mcp_out.clear();
        mcp_err.clear();
        let upper_code = command_exit(
            [
                OsString::from("--profile-family"),
                upper_meta.as_os_str().to_os_string(),
                OsString::from("mcp"),
            ],
            &mut mcp_out,
            &mut mcp_err,
        );
        assert_eq!(upper_code, 1);
        assert!(String::from_utf8_lossy(&mcp_err).contains(BAD_PROFILE_FAMILY));

        // Legitimate `Work.profiles` (without metadata markers inside it) succeeds on `mcp config`.
        mcp_out.clear();
        mcp_err.clear();
        let dot_cfg_code = command_exit(
            [
                OsString::from("--profile-family"),
                OsString::from(dot_str),
                OsString::from("mcp"),
                OsString::from("config"),
                OsString::from("--client"),
                OsString::from("codex"),
            ],
            &mut mcp_out,
            &mut mcp_err,
        );
        assert_eq!(dot_cfg_code, 0, "{}", String::from_utf8_lossy(&mcp_err));
        let dot_cfg_json: Value = serde_json::from_slice(&mcp_out).unwrap();
        assert_eq!(
            dot_cfg_json["mcp_servers"]["naru"]["args"],
            json!(["--profile-family", dot_str, "mcp"])
        );

        mcp_out.clear();
        mcp_err.clear();
        let ok_wire = format!(
            "{}\n{}\n{}\n{}\n",
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion": naru_browser::mcp_client::PROTOCOL_VERSION,
                "capabilities":{},
                "clientInfo":{"name":"t","version":"1"}
            }}),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"projects_list","arguments":{}}})
        );
        mcp::serve(&custom_profile, true, ok_wire.as_bytes(), &mut mcp_out).unwrap();
        let mcp_frames: Vec<Value> = String::from_utf8(mcp_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let list_frame = mcp_frames.iter().find(|f| f["id"] == 2).unwrap();
        assert!(list_frame["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "projects_list"));
        let call_frame = mcp_frames.iter().find(|f| f["id"] == 3).unwrap();
        assert_eq!(call_frame["result"]["isError"], false);
        assert!(mcp::serve(&metadata_dir, true, &b""[..], &mut Vec::new()).is_err());
        std::fs::remove_dir_all(&root).unwrap();

        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = command_exit(
            [
                OsString::from("--profile-family"),
                OsString::from(family_str),
                OsString::from("mcp"),
                OsString::from("config"),
                OsString::from("--client"),
                OsString::from("codex"),
            ],
            &mut out,
            &mut err,
        );
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
        let rendered: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            rendered["mcp_servers"]["naru"]["args"],
            json!(["--profile-family", family_str, "mcp"])
        );
    }
}
