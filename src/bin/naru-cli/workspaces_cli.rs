//! Read-only named workspace session inspection for `naru-cli`.
//!
//! Reads `<profile>/naru/workspace-sessions.json` through anti-reparse / anti-hardlink
//! checks, never writes to disk, redacts credentials/queries/fragments from tab URLs,
//! and strips control/BiDi/Format characters from all displayed fields.

use naru_browser::{
    browser_extensions::SHELL_EXTENSION_ID,
    channels,
    shell_core::DATA_DIR_NAME,
    workspace_sessions::{
        self, WorkspaceSession, WorkspaceSessionsFile, MAX_WORKSPACE_FILE_BYTES,
        WORKSPACE_SESSIONS_FILE, WORKSPACE_SESSION_VERSION,
    },
};
use serde::Serialize;
use serde_json::json;
use std::{
    io::{Read, Write},
    path::Path,
};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use super::{
    channels_cli::redact_workspace_tab_url, profile_file, verify_single_link_regular_file,
    BAD_ARGS, OUTPUT_ERROR,
};

const BAD_WORKSPACE_ID: &str =
    "워크스페이스 세션 ID가 올바르지 않습니다. workspaces list에서 ID를 확인하세요.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Command {
    List,
    Show(String),
}

fn has_control_or_bidi(text: &str) -> bool {
    text.chars().any(|ch| {
        ch.is_control()
            || matches!(ch.general_category(), GeneralCategory::Format)
            || channels::is_bidi_or_format_char(ch)
    })
}

fn sanitize_text(raw: &str) -> String {
    raw.chars()
        .filter(|&ch| {
            !ch.is_control()
                && !matches!(ch.general_category(), GeneralCategory::Format)
                && !channels::is_bidi_or_format_char(ch)
        })
        .collect()
}

pub(super) fn list_dto(profile: &Path) -> Result<serde_json::Value, String> {
    let file = load_workspace_sessions(profile)?;
    let sessions: Vec<WorkspaceSummaryDto> = file.sessions.iter().map(project_summary).collect();
    Ok(json!({
        "ok": true,
        "total": sessions.len(),
        "sessions": sessions,
    }))
}

pub(super) fn parse(words: &[&str]) -> Result<Command, &'static str> {
    match words {
        ["list"] => Ok(Command::List),
        ["show", id] => {
            if id.is_empty()
                || id.starts_with('-')
                || has_control_or_bidi(id)
                || !workspace_sessions::valid_session_or_group_id(id)
            {
                return Err(BAD_WORKSPACE_ID);
            }
            Ok(Command::Show((*id).to_owned()))
        }
        _ => Err(BAD_ARGS),
    }
}

#[derive(Debug, Serialize)]
struct WorkspaceSummaryDto {
    id: String,
    name: String,
    tab_count: usize,
    group_count: usize,
    created_at_unix: u64,
    updated_at_unix: u64,
}

#[derive(Debug, Serialize)]
struct WorkspaceTabDto {
    url: String,
    title: String,
    pinned: bool,
    group_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct WorkspaceGroupDto {
    id: String,
    title: String,
    color: String,
    collapsed: bool,
}

#[derive(Debug, Serialize)]
struct WorkspaceDetailDto {
    id: String,
    name: String,
    created_at_unix: u64,
    updated_at_unix: u64,
    active_index: usize,
    split_index: Option<usize>,
    tabs: Vec<WorkspaceTabDto>,
    tab_groups: Vec<WorkspaceGroupDto>,
}

fn load_workspace_sessions(profile: &Path) -> Result<WorkspaceSessionsFile, String> {
    let Some((file, path)) = profile_file::open(
        profile,
        &[DATA_DIR_NAME],
        WORKSPACE_SESSIONS_FILE,
        "워크스페이스 세션 파일",
    )?
    else {
        return Ok(WorkspaceSessionsFile::default());
    };
    verify_single_link_regular_file(&file, "워크스페이스 세션 파일", &path)?;

    let mut bytes = Vec::new();
    file.take((MAX_WORKSPACE_FILE_BYTES as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| profile_file::read_error("워크스페이스 세션 파일", &path, err))?;
    if bytes.len() > MAX_WORKSPACE_FILE_BYTES {
        return Err(format!(
            "워크스페이스 세션 파일 크기가 허용 상한({MAX_WORKSPACE_FILE_BYTES}B)을 초과했습니다 ({}).",
            path.display()
        ));
    }
    let parsed: WorkspaceSessionsFile = serde_json::from_slice(&bytes)
        .map_err(|_| format!("워크스페이스 세션 파일 형식이 손상되었습니다 ({}).", path.display()))?;
    if parsed.version != WORKSPACE_SESSION_VERSION {
        return Err(format!(
            "지원하지 않는 워크스페이스 세션 버전입니다 ({}).",
            parsed.version
        ));
    }
    let shell_origin = format!("chrome-extension://{SHELL_EXTENSION_ID}");
    workspace_sessions::validate_and_normalize_file(parsed, &shell_origin)
}

fn project_summary(session: &WorkspaceSession) -> WorkspaceSummaryDto {
    WorkspaceSummaryDto {
        id: sanitize_text(&session.id),
        name: sanitize_text(&session.name),
        tab_count: session.tabs.len(),
        group_count: session.tab_groups.len(),
        created_at_unix: session.created_at_unix,
        updated_at_unix: session.updated_at_unix,
    }
}

fn project_detail(session: &WorkspaceSession) -> WorkspaceDetailDto {
    WorkspaceDetailDto {
        id: sanitize_text(&session.id),
        name: sanitize_text(&session.name),
        created_at_unix: session.created_at_unix,
        updated_at_unix: session.updated_at_unix,
        active_index: session.active_index,
        split_index: session.split_index,
        tabs: session
            .tabs
            .iter()
            .map(|tab| WorkspaceTabDto {
                url: redact_workspace_tab_url(&tab.url),
                title: sanitize_text(&tab.title),
                pinned: tab.pinned,
                group_id: tab.group_id.as_deref().map(sanitize_text),
            })
            .collect(),
        tab_groups: session
            .tab_groups
            .iter()
            .map(|grp| WorkspaceGroupDto {
                id: sanitize_text(&grp.id),
                title: sanitize_text(&grp.title),
                color: sanitize_text(&grp.color),
                collapsed: grp.collapsed,
            })
            .collect(),
    }
}

pub(super) fn run(
    profile: &Path,
    command: Command,
    output: &mut impl Write,
    as_json: bool,
) -> Result<(), String> {
    let data = load_workspace_sessions(profile)?;
    let write_res: std::io::Result<()> = match command {
        Command::List => {
            let items: Vec<WorkspaceSummaryDto> =
                data.sessions.iter().map(project_summary).collect();
            if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({ "ok": true, "sessions": items, "total": items.len() })
                )
            } else if items.is_empty() {
                writeln!(output, "저장된 워크스페이스 세션이 없습니다.")
            } else {
                items.iter().try_for_each(|item| {
                    writeln!(
                        output,
                        "{}\t{}\t{}탭\t{}그룹",
                        item.id, item.name, item.tab_count, item.group_count
                    )
                })
            }
        }
        Command::Show(id) => {
            let Some(found) = data.sessions.iter().find(|s| s.id == id) else {
                return Err("이 프로필에서 워크스페이스 세션을 찾을 수 없습니다.".to_owned());
            };
            let detail = project_detail(found);
            if as_json {
                writeln!(output, "{}", json!({ "ok": true, "session": detail }))
            } else {
                (|| -> std::io::Result<()> {
                    writeln!(
                        output,
                        "ID\t{}\n이름\t{}\n탭 수\t{}\n그룹 수\t{}",
                        detail.id,
                        detail.name,
                        detail.tabs.len(),
                        detail.tab_groups.len()
                    )?;
                    for (idx, tab) in detail.tabs.iter().enumerate() {
                        let marker = if idx == detail.active_index { "*" } else { " " };
                        writeln!(
                            output,
                            "[{marker}] {}\t{}\t{}",
                            idx + 1,
                            tab.title,
                            tab.url
                        )?;
                    }
                    Ok(())
                })()
            }
        }
    };
    write_res.map_err(|_| OUTPUT_ERROR.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_exit;
    use serde_json::Value;
    use std::{ffi::OsString, fs, path::PathBuf};
    use uuid::Uuid;

    struct TempProfile(PathBuf);
    impl TempProfile {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("naru-workspaces-cli-{}", Uuid::new_v4())))
        }
        fn write_sessions(&self, payload: &Value) {
            let dir = self.0.join(DATA_DIR_NAME);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(WORKSPACE_SESSIONS_FILE), payload.to_string()).unwrap();
        }
        fn invoke(&self, args: &[&str]) -> (u8, String, String) {
            let argv = [OsString::from("--profile"), self.0.as_os_str().to_owned()]
                .into_iter()
                .chain(args.iter().copied().map(OsString::from));
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = command_exit(argv, &mut out, &mut err);
            (
                code,
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            )
        }
    }
    impl Drop for TempProfile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn workspaces_cli_lists_shows_and_redacts_tab_urls_without_writing_profile() {
        let profile = TempProfile::new();
        let (code, out, err) = profile.invoke(&["--json", "workspaces", "list"]);
        assert_eq!(code, 0, "{err}");
        let empty: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(empty["ok"], true);
        assert_eq!(empty["total"], 0);
        assert!(!profile.0.exists());

        profile.write_sessions(&json!({
            "version": 1,
            "sessions": [{
                "id": "ws_work_1",
                "name": "업무세트",
                "created_at_unix": 1000,
                "updated_at_unix": 2000,
                "active_index": 0,
                "split_index": null,
                "tab_groups": [{
                    "id": "grp_dev",
                    "title": "개발\n문서",
                    "color": "blue",
                    "collapsed": false
                }],
                "tabs": [{
                    "url": "https://docs.example.com/private-path/secret-token?token=supersecret#frag",
                    "title": "문서\u{200b}제목",
                    "pinned": true,
                    "group_id": "grp_dev"
                }]
            }]
        }));

        let (code, out, err) = profile.invoke(&["--json", "workspaces", "list"]);
        assert_eq!(code, 0, "{err}");
        let list: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(list["total"], 1);
        assert_eq!(list["sessions"][0]["id"], "ws_work_1");
        assert_eq!(list["sessions"][0]["name"], "업무세트");
        assert_eq!(list["sessions"][0]["tab_count"], 1);
        assert_eq!(list["sessions"][0]["group_count"], 1);

        let (code, out, err) = profile.invoke(&["--json", "workspaces", "show", "ws_work_1"]);
        assert_eq!(code, 0, "{err}");
        assert!(!out.contains("supersecret"));
        assert!(!out.contains("secret-token"));
        assert!(!out.contains("#frag"));
        let show: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(show["session"]["tabs"][0]["url"], "https://docs.example.com");
        assert_eq!(show["session"]["tabs"][0]["title"], "문서제목");
        assert_eq!(show["session"]["tab_groups"][0]["title"], "개발문서");

        // Reject duplicate session IDs just like the runtime store validator.
        profile.write_sessions(&json!({
            "version": 1,
            "sessions": [
                {
                    "id": "ws_dup",
                    "name": "첫째",
                    "created_at_unix": 1000,
                    "updated_at_unix": 1000,
                    "active_index": 0,
                    "split_index": null,
                    "tab_groups": [],
                    "tabs": [{ "url": "https://example.org", "title": "A", "pinned": false }]
                },
                {
                    "id": "ws_dup",
                    "name": "둘째",
                    "created_at_unix": 1000,
                    "updated_at_unix": 1000,
                    "active_index": 0,
                    "split_index": null,
                    "tab_groups": [],
                    "tabs": [{ "url": "https://example.org", "title": "B", "pinned": false }]
                }
            ]
        }));
        let (code, _, _) = profile.invoke(&["--json", "workspaces", "list"]);
        assert_eq!(code, 1, "duplicate workspace IDs must be rejected by shared validator");

        profile.write_sessions(&json!({
            "version": 1,
            "sessions": [{
                "id": "ws_bidi",
                "name": "업무\u{202e}세트",
                "created_at_unix": 1000,
                "updated_at_unix": 1000,
                "active_index": 0,
                "split_index": null,
                "tab_groups": [],
                "tabs": [{ "url": "https://example.org", "title": "A", "pinned": false }]
            }]
        }));
        let (code, _, _) = profile.invoke(&["--json", "workspaces", "list"]);
        assert_eq!(code, 1, "BiDi control chars in workspace name must be rejected");

        for bad in ["../etc", "-flag", "bad/id", "ws\u{202e}1"] {
            let (code, _, _) = profile.invoke(&["workspaces", "show", bad]);
            assert_eq!(code, 2, "must reject invalid id: {bad}");
        }
    }
}
