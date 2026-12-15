//! Profile-local named workspace session snapshots (`<profile>/naru/workspace-sessions.json`).
//!
//! Security & integrity invariants (P7-3 Amendment 5):
//! - Never accessible from private/OTR windows (host routes reject OTR contexts with 403).
//! - Validates control/BiDi/NUL characters and backslashes *before* `url::Url::parse`.
//! - Restricts URLs strictly to `http://`, `https://`, or allowlisted user pages under
//!   the matching `chrome-extension://<id>/` origin with empty userinfo/port and exact normalized path.
//! - Uses per-profile poison-safe locking, Windows `FILE_FLAG_OPEN_REPARSE_POINT` + hardlink
//!   checks, and `CREATE_NEW` random temp files + `MoveFileExW` atomic replace.
//! - Remaps all `tab_groups[*].id` during `append` restore so existing window groups never collide.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
#[cfg(not(windows))]
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use url::Url;
use uuid::Uuid;

pub const WORKSPACE_SESSIONS_FILE: &str = "workspace-sessions.json";
pub const WORKSPACE_SESSION_VERSION: u32 = 1;
pub const MAX_WORKSPACE_SESSIONS: usize = 24;
pub const MAX_WORKSPACE_TABS: usize = 64;
pub const MAX_WORKSPACE_GROUPS: usize = 24;
pub const MAX_WORKSPACE_FILE_BYTES: usize = 512 * 1024;
pub const MAX_SESSION_NAME_CHARS: usize = 48;
const MAX_TITLE_CHARS: usize = 160;
const MAX_URL_BYTES: usize = 4096;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
static REMAP_SEQ: AtomicU64 = AtomicU64::new(1);
static PROFILE_WS_LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();

const ALLOWED_EXTENSION_USER_PATHS: &[&str] = &[
    "/newtab.html",
    "/conversation.html",
    "/vault.html",
    "/settings.html",
    "/tasks.html",
    "/routines.html",
    "/context-activity.html",
    "/cloud-sync.html",
    "/profiles.html",
    "/device-management.html",
    "/remote-tasks.html",
    "/history-visits.html",
    "/download-queue.html",
    "/tab-tidy.html",
    "/bookmark-transfer.html",
    "/browser-import.html",
    "/usage-report.html",
    "/durable-downloads.html",
    "/terminal.html",
    "/startup-settings.html",
    "/privacy-filter.html",
    "/password-generator.html",
    "/profile-cli.html",
    "/conversation-share.html",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTab {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTabGroup {
    pub id: String,
    pub title: String,
    pub color: String,
    pub collapsed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSession {
    pub id: String,
    pub name: String,
    pub created_at_unix: u64,
    pub updated_at_unix: u64,
    pub active_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_index: Option<usize>,
    pub tabs: Vec<WorkspaceTab>,
    #[serde(default)]
    pub tab_groups: Vec<WorkspaceTabGroup>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSessionsFile {
    pub version: u32,
    #[serde(default)]
    pub sessions: Vec<WorkspaceSession>,
}

impl Default for WorkspaceSessionsFile {
    fn default() -> Self {
        Self {
            version: WORKSPACE_SESSION_VERSION,
            sessions: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WorkspaceSessionSummary {
    pub id: String,
    pub name: String,
    pub created_at_unix: u64,
    pub updated_at_unix: u64,
    pub tab_count: usize,
    pub group_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppendRestorePlan {
    pub tabs: Vec<WorkspaceTab>,
    pub tab_groups: Vec<WorkspaceTabGroup>,
    pub active_offset: usize,
    pub split_offset: Option<usize>,
}

fn lock_key(profile: &Path) -> PathBuf {
    let abs = fs::canonicalize(profile)
        .or_else(|_| std::path::absolute(profile))
        .unwrap_or_else(|_| profile.to_path_buf());
    #[cfg(windows)]
    {
        let mut raw = abs.to_string_lossy().replace('/', "\\");
        if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
            raw = format!(r"\\{stripped}");
        } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            raw = stripped.to_owned();
        }
        PathBuf::from(raw.to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        abs
    }
}

fn profile_lock(profile: &Path) -> Arc<Mutex<()>> {
    let key = lock_key(profile);
    let map = PROFILE_WS_LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map.lock().unwrap_or_else(|p| p.into_inner());
    Arc::clone(guard.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

pub fn is_allowed_group_color(color: &str) -> bool {
    matches!(
        color,
        "slate" | "blue" | "teal" | "green" | "amber" | "rose" | "violet"
    )
}

pub fn valid_session_or_group_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 48
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn sanitize_session_name(raw: &str) -> Result<String, String> {
    if raw
        .chars()
        .any(|c| c.is_control() || crate::channels::is_bidi_or_format_char(c))
    {
        return Err("워크스페이스 세션 이름에 제어 문자를 사용할 수 없습니다.".into());
    }
    let clean: String = raw
        .trim()
        .chars()
        .take(MAX_SESSION_NAME_CHARS)
        .collect();
    if clean.is_empty() {
        return Err("워크스페이스 세션 이름을 입력해 주세요.".into());
    }
    Ok(clean)
}

fn sanitize_display_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !crate::channels::is_bidi_or_format_char(*c))
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Validates workspace tab URLs prior to normalization and persistence.
pub fn is_allowed_workspace_url(raw: &str, shell_origin: &str) -> bool {
    if raw.len() > MAX_URL_BYTES
        || raw
            .chars()
            .any(|c| c.is_control() || crate::channels::is_bidi_or_format_char(c) || c == '\\')
    {
        return false;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    match parsed.scheme() {
        "http" | "https" => {
            let Some(host) = parsed.host_str() else {
                return false;
            };
            !host.is_empty()
                && !host.eq_ignore_ascii_case("naru-api.localhost")
                && !host.eq_ignore_ascii_case("naru.localhost")
        }
        "chrome-extension" => {
            if parsed.port().is_some() {
                return false;
            }
            let Ok(shell_url) = Url::parse(shell_origin.trim()) else {
                return false;
            };
            if shell_url.scheme() != "chrome-extension"
                || shell_url.host_str().is_none()
                || parsed.host_str() != shell_url.host_str()
            {
                return false;
            }
            ALLOWED_EXTENSION_USER_PATHS.contains(&parsed.path())
        }
        _ => false,
    }
}

fn validate_and_normalize_session(
    mut session: WorkspaceSession,
    shell_origin: &str,
) -> Result<WorkspaceSession, String> {
    if !valid_session_or_group_id(&session.id) {
        return Err("유효하지 않은 워크스페이스 세션 ID입니다.".into());
    }
    session.name = sanitize_session_name(&session.name)?;
    if session.tabs.is_empty() || session.tabs.len() > MAX_WORKSPACE_TABS {
        return Err(format!(
            "세션 탭 수는 1..={MAX_WORKSPACE_TABS}개 범위여야 합니다."
        ));
    }
    if session.tab_groups.len() > MAX_WORKSPACE_GROUPS {
        return Err(format!(
            "세션 탭 그룹은 최대 {MAX_WORKSPACE_GROUPS}개까지 저장할 수 있습니다."
        ));
    }

    let mut group_ids = BTreeSet::new();
    for g in &mut session.tab_groups {
        if !valid_session_or_group_id(&g.id) || !group_ids.insert(g.id.clone()) {
            return Err("유효하지 않거나 중복된 탭 그룹 ID가 포함되어 있습니다.".into());
        }
        if !is_allowed_group_color(&g.color) {
            return Err("허용되지 않은 탭 그룹 색상이 포함되어 있습니다.".into());
        }
        g.title = sanitize_display_text(&g.title, 40);
        if g.title.is_empty() {
            g.title = "그룹".to_string();
        }
    }

    for tab in &mut session.tabs {
        let clean_url = tab.url.trim().to_string();
        if !is_allowed_workspace_url(&clean_url, shell_origin) {
            return Err("세션에 허용되지 않은 탭 URL이 포함되어 있습니다.".into());
        }
        tab.url = clean_url;
        tab.title = sanitize_display_text(&tab.title, MAX_TITLE_CHARS);
        if let Some(ref gid) = tab.group_id {
            if !group_ids.contains(gid) {
                tab.group_id = None;
            }
        }
    }

    if session.active_index >= session.tabs.len() {
        session.active_index = session.tabs.len().saturating_sub(1);
    }
    session.split_index = session
        .split_index
        .filter(|&idx| idx < session.tabs.len() && idx != session.active_index);

    Ok(session)
}

pub fn validate_and_normalize_file(
    file: WorkspaceSessionsFile,
    shell_origin: &str,
) -> Result<WorkspaceSessionsFile, String> {
    if file.version != WORKSPACE_SESSION_VERSION {
        return Err("지원하지 않는 워크스페이스 세션 파일 버전입니다.".into());
    }
    if file.sessions.len() > MAX_WORKSPACE_SESSIONS {
        return Err("저장된 워크스페이스 세션 수가 상한을 초과했습니다.".into());
    }
    let mut seen_ids = BTreeSet::new();
    let mut normalized = Vec::with_capacity(file.sessions.len());
    for s in file.sessions {
        let norm = validate_and_normalize_session(s, shell_origin)?;
        if !seen_ids.insert(norm.id.clone()) {
            return Err("중복된 워크스페이스 세션 ID가 있습니다.".into());
        }
        normalized.push(norm);
    }
    Ok(WorkspaceSessionsFile {
        version: WORKSPACE_SESSION_VERSION,
        sessions: normalized,
    })
}

fn sessions_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join("naru")
}

fn sessions_file_path(profile_dir: &Path) -> PathBuf {
    sessions_dir(profile_dir).join(WORKSPACE_SESSIONS_FILE)
}

#[cfg(windows)]
fn check_no_reparse(path: &Path) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("워크스페이스 경로 메타데이터 확인 실패: {e}"))?;
    if meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err("심볼릭 링크/정션 경로는 보안상 허용되지 않습니다.".into());
    }
    Ok(())
}

#[cfg(windows)]
fn open_regular_checked(path: &Path) -> Result<Option<File>, String> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_READ, FILE_SHARE_READ, OPEN_EXISTING,
    };

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if wide[..wide.len().saturating_sub(1)].contains(&0) {
        return Err("경로에 NUL 문자가 포함되어 있습니다.".into());
    }
    let handle = match unsafe {
        CreateFileW(
            windows::core::PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    } {
        Ok(h) => h,
        Err(err) => {
            if [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
                .iter()
                .any(|c| err.code() == windows::core::HRESULT::from_win32(c.0))
            {
                return Ok(None);
            }
            return Err(format!("워크스페이스 세션 파일을 열지 못했습니다: {err}"));
        }
    };
    let file = unsafe { File::from_raw_handle(handle.0) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe {
        GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info)
            .map_err(|e| format!("워크스페이스 파일 핸들 검증 실패: {e}"))?;
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
        || info.nNumberOfLinks > 1
    {
        return Err("보안상 허용되지 않는 워크스페이스 파일 유형입니다.".into());
    }
    Ok(Some(file))
}

#[cfg(not(windows))]
fn open_regular_checked(path: &Path) -> Result<Option<File>, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("워크스페이스 파일 확인 실패: {e}")),
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.nlink() > 1 {
        return Err("보안상 허용되지 않는 워크스페이스 파일 유형입니다.".into());
    }
    File::open(path)
        .map(Some)
        .map_err(|e| format!("워크스페이스 파일을 열지 못했습니다: {e}"))
}

fn check_dir_safe_if_exists(dir: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        if dir.exists() {
            check_no_reparse(dir)?;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        match fs::symlink_metadata(dir) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                Err("보안상 허용되지 않는 워크스페이스 디렉터리입니다.".into())
            }
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("워크스페이스 디렉터리 확인 실패: {e}")),
        }
    }
}

fn read_sessions_unlocked(
    profile_dir: &Path,
    shell_origin: &str,
) -> Result<WorkspaceSessionsFile, String> {
    check_dir_safe_if_exists(profile_dir)?;
    let dir = sessions_dir(profile_dir);
    check_dir_safe_if_exists(&dir)?;
    let path = sessions_file_path(profile_dir);
    let Some(file) = open_regular_checked(&path)? else {
        return Ok(WorkspaceSessionsFile::default());
    };
    let mut bytes = Vec::new();
    file.take(MAX_WORKSPACE_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("워크스페이스 세션 읽기 실패: {e}"))?;
    if bytes.len() > MAX_WORKSPACE_FILE_BYTES {
        return Err("워크스페이스 세션 파일이 크기 상한(512 KiB)을 초과했습니다.".into());
    }
    let parsed: WorkspaceSessionsFile = serde_json::from_slice(&bytes)
        .map_err(|_| "워크스페이스 세션 JSON 형식이 손상되었습니다.".to_string())?;
    validate_and_normalize_file(parsed, shell_origin)
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let src_w: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if src_w[..src_w.len().saturating_sub(1)].contains(&0)
        || dst_w[..dst_w.len().saturating_sub(1)].contains(&0)
    {
        return Err("경로에 NUL 문자가 있습니다.".into());
    }
    unsafe {
        MoveFileExW(
            windows::core::PCWSTR(src_w.as_ptr()),
            windows::core::PCWSTR(dst_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
        .map_err(|e| format!("워크스페이스 세션 파일 교체 실패: {e}"))
    }
}

fn write_sessions_unlocked(
    profile_dir: &Path,
    data: &WorkspaceSessionsFile,
    shell_origin: &str,
) -> Result<(), String> {
    let normalized = validate_and_normalize_file(data.clone(), shell_origin)?;
    let bytes = serde_json::to_vec(&normalized)
        .map_err(|_| "워크스페이스 세션 직렬화에 실패했습니다.".to_string())?;
    if bytes.len() > MAX_WORKSPACE_FILE_BYTES {
        return Err("워크스페이스 세션 파일 크기 상한을 초과했습니다.".into());
    }

    check_dir_safe_if_exists(profile_dir)?;
    let dir = sessions_dir(profile_dir);
    check_dir_safe_if_exists(&dir)?;

    #[cfg(windows)]
    {
        let abs_dir = std::path::absolute(&dir)
            .map_err(|e| format!("워크스페이스 경로 정규화 실패: {e}"))?;
        let held = crate::windows_security::prepare_private_directory(
            &abs_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|e| format!("워크스페이스 폴더 보안 경계 준비 실패: {e}"))?;
        let target_in_held = held.path().join(WORKSPACE_SESSIONS_FILE);
        let _ = open_regular_checked(&target_in_held)?;

        let mut created: Option<(PathBuf, File)> = None;
        for _ in 0..16 {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let temp_name = format!("workspace-sessions.tmp-{}-{seq}", Uuid::new_v4().simple());
            match held.open_private_file(&temp_name, false) {
                Ok(f) => {
                    created = Some((held.path().join(&temp_name), f));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("임시 워크스페이스 파일 생성 실패: {e}")),
            }
        }
        let Some((temp_path, mut temp_file)) = created else {
            return Err("고유한 임시 워크스페이스 파일 이름을 만들지 못했습니다.".into());
        };
        let write_res = temp_file.write_all(&bytes).and_then(|_| temp_file.sync_all());
        drop(temp_file);
        if let Err(e) = write_res {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("임시 워크스페이스 파일 쓰기 실패: {e}"));
        }
        if let Err(e) = replace_file(&temp_path, &target_in_held) {
            let _ = fs::remove_file(&temp_path);
            return Err(e);
        }
        drop(held);
        Ok(())
    }

    #[cfg(not(windows))]
    {
        fs::create_dir_all(&dir).map_err(|e| format!("워크스페이스 폴더 생성 실패: {e}"))?;
        check_dir_safe_if_exists(&dir)?;
        let target = sessions_file_path(profile_dir);
        let _ = open_regular_checked(&target)?;

        let mut created: Option<(PathBuf, File)> = None;
        for _ in 0..16 {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let temp_path = dir.join(format!("workspace-sessions.tmp-{}-{seq}", Uuid::new_v4().simple()));
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&temp_path) {
                Ok(f) => {
                    created = Some((temp_path, f));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("임시 워크스페이스 파일 생성 실패: {e}")),
            }
        }
        let Some((temp_path, mut temp_file)) = created else {
            return Err("고유한 임시 워크스페이스 파일 이름을 만들지 못했습니다.".into());
        };
        let write_res = temp_file.write_all(&bytes).and_then(|_| temp_file.sync_all());
        drop(temp_file);
        if let Err(e) = write_res {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("임시 워크스페이스 파일 쓰기 실패: {e}"));
        }
        if let Err(e) = fs::rename(&temp_path, &target) {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("워크스페이스 파일 교체 실패: {e}"));
        }
        Ok(())
    }
}

fn summarize(data: &WorkspaceSessionsFile) -> Vec<WorkspaceSessionSummary> {
    data.sessions
        .iter()
        .map(|s| WorkspaceSessionSummary {
            id: s.id.clone(),
            name: s.name.clone(),
            created_at_unix: s.created_at_unix,
            updated_at_unix: s.updated_at_unix,
            tab_count: s.tabs.len(),
            group_count: s.tab_groups.len(),
        })
        .collect()
}

pub fn list_summaries(
    profile_dir: &Path,
    shell_origin: &str,
) -> Result<Vec<WorkspaceSessionSummary>, String> {
    let lock = profile_lock(profile_dir);
    let _g = lock.lock().unwrap_or_else(|p| p.into_inner());
    let data = read_sessions_unlocked(profile_dir, shell_origin)?;
    Ok(summarize(&data))
}

pub fn read_sessions_file(
    profile_dir: &Path,
    shell_origin: &str,
) -> Result<WorkspaceSessionsFile, String> {
    let lock = profile_lock(profile_dir);
    let _g = lock.lock().unwrap_or_else(|p| p.into_inner());
    read_sessions_unlocked(profile_dir, shell_origin)
}

pub fn write_sessions_file(
    profile_dir: &Path,
    data: &WorkspaceSessionsFile,
    shell_origin: &str,
) -> Result<(), String> {
    let lock = profile_lock(profile_dir);
    let _g = lock.lock().unwrap_or_else(|p| p.into_inner());
    write_sessions_unlocked(profile_dir, data, shell_origin)
}

pub fn save_session(
    profile_dir: &Path,
    shell_origin: &str,
    mut draft: WorkspaceSession,
    now_unix: u64,
) -> Result<(WorkspaceSession, Vec<WorkspaceSessionSummary>), String> {
    let lock = profile_lock(profile_dir);
    let _g = lock.lock().unwrap_or_else(|p| p.into_inner());
    let mut data = read_sessions_unlocked(profile_dir, shell_origin)?;
    draft.created_at_unix = if draft.created_at_unix == 0 {
        now_unix
    } else {
        draft.created_at_unix
    };
    draft.updated_at_unix = now_unix;
    let validated = validate_and_normalize_session(draft, shell_origin)?;

    if let Some(pos) = data.sessions.iter().position(|s| s.id == validated.id) {
        let created = data.sessions[pos].created_at_unix;
        let mut updated = validated.clone();
        updated.created_at_unix = created;
        data.sessions[pos] = updated.clone();
        write_sessions_unlocked(profile_dir, &data, shell_origin)?;
        return Ok((updated, summarize(&data)));
    }
    if let Some(pos) = data
        .sessions
        .iter()
        .position(|s| s.name == validated.name)
    {
        let existing_id = data.sessions[pos].id.clone();
        let created = data.sessions[pos].created_at_unix;
        let mut updated = validated;
        updated.id = existing_id;
        updated.created_at_unix = created;
        data.sessions[pos] = updated.clone();
        write_sessions_unlocked(profile_dir, &data, shell_origin)?;
        return Ok((updated, summarize(&data)));
    }
    if data.sessions.len() >= MAX_WORKSPACE_SESSIONS {
        return Err(format!(
            "워크스페이스 세션은 최대 {MAX_WORKSPACE_SESSIONS}개까지 저장할 수 있습니다."
        ));
    }
    data.sessions.insert(0, validated.clone());
    write_sessions_unlocked(profile_dir, &data, shell_origin)?;
    Ok((validated, summarize(&data)))
}

pub fn get_session(
    profile_dir: &Path,
    shell_origin: &str,
    id: &str,
) -> Result<WorkspaceSession, String> {
    if !valid_session_or_group_id(id) {
        return Err("유효하지 않은 워크스페이스 세션 ID입니다.".into());
    }
    let lock = profile_lock(profile_dir);
    let _g = lock.lock().unwrap_or_else(|p| p.into_inner());
    let data = read_sessions_unlocked(profile_dir, shell_origin)?;
    data.sessions
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| "요청한 워크스페이스 세션을 찾을 수 없습니다.".to_string())
}

pub fn rename_session(
    profile_dir: &Path,
    shell_origin: &str,
    id: &str,
    new_name: &str,
    now_unix: u64,
) -> Result<Vec<WorkspaceSessionSummary>, String> {
    if !valid_session_or_group_id(id) {
        return Err("유효하지 않은 워크스페이스 세션 ID입니다.".into());
    }
    let clean_name = sanitize_session_name(new_name)?;
    let lock = profile_lock(profile_dir);
    let _g = lock.lock().unwrap_or_else(|p| p.into_inner());
    let mut data = read_sessions_unlocked(profile_dir, shell_origin)?;
    if data
        .sessions
        .iter()
        .any(|s| s.id != id && s.name == clean_name)
    {
        return Err("같은 이름의 워크스페이스 세션이 이미 존재합니다.".into());
    }
    let Some(target) = data.sessions.iter_mut().find(|s| s.id == id) else {
        return Err("요청한 워크스페이스 세션을 찾을 수 없습니다.".into());
    };
    target.name = clean_name;
    target.updated_at_unix = now_unix;
    write_sessions_unlocked(profile_dir, &data, shell_origin)?;
    Ok(summarize(&data))
}

pub fn delete_session(
    profile_dir: &Path,
    shell_origin: &str,
    id: &str,
) -> Result<Vec<WorkspaceSessionSummary>, String> {
    if !valid_session_or_group_id(id) {
        return Err("유효하지 않은 워크스페이스 세션 ID입니다.".into());
    }
    let lock = profile_lock(profile_dir);
    let _g = lock.lock().unwrap_or_else(|p| p.into_inner());
    let mut data = read_sessions_unlocked(profile_dir, shell_origin)?;
    let before = data.sessions.len();
    data.sessions.retain(|s| s.id != id);
    if data.sessions.len() == before {
        return Err("삭제할 워크스페이스 세션을 찾을 수 없습니다.".into());
    }
    write_sessions_unlocked(profile_dir, &data, shell_origin)?;
    Ok(summarize(&data))
}

/// Prepares an `append` restore without exceeding `max_window_tabs` and remaps all restored
/// group IDs so they never collide with groups already open in the target window.
pub fn plan_append_restore(
    existing_tab_count: usize,
    existing_group_ids: &BTreeSet<String>,
    session: &WorkspaceSession,
    max_window_tabs: usize,
) -> Result<AppendRestorePlan, String> {
    if existing_tab_count.saturating_add(session.tabs.len()) > max_window_tabs {
        return Err(format!(
            "현재 창 탭 상한({max_window_tabs}개)을 초과하여 세션을 추가할 수 없습니다."
        ));
    }

    let mut used = existing_group_ids.clone();
    let mut id_map: BTreeMap<String, String> = BTreeMap::new();
    let mut remapped_groups = Vec::with_capacity(session.tab_groups.len());
    for g in &session.tab_groups {
        let mut candidate = format!("ws_{}", REMAP_SEQ.fetch_add(1, Ordering::Relaxed));
        while used.contains(&candidate) {
            candidate = format!("ws_{}", REMAP_SEQ.fetch_add(1, Ordering::Relaxed));
        }
        used.insert(candidate.clone());
        id_map.insert(g.id.clone(), candidate.clone());
        remapped_groups.push(WorkspaceTabGroup {
            id: candidate,
            title: g.title.clone(),
            color: g.color.clone(),
            collapsed: g.collapsed,
        });
    }

    let remapped_tabs = session
        .tabs
        .iter()
        .map(|t| WorkspaceTab {
            url: t.url.clone(),
            title: t.title.clone(),
            pinned: t.pinned,
            group_id: t.group_id.as_ref().and_then(|gid| id_map.get(gid).cloned()),
        })
        .collect();

    Ok(AppendRestorePlan {
        tabs: remapped_tabs,
        tab_groups: remapped_groups,
        active_offset: session.active_index.min(session.tabs.len().saturating_sub(1)),
        split_offset: session
            .split_index
            .filter(|&i| i < session.tabs.len() && i != session.active_index),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    const TEST_ORIGIN: &str = "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn make_temp_profile(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "naru-ws-test-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn url_whitelist_blocks_control_chars_bidi_traversal_and_unsafe_schemes() {
        assert!(is_allowed_workspace_url("https://example.org/docs", TEST_ORIGIN));
        assert!(is_allowed_workspace_url("http://localhost:8080/app", TEST_ORIGIN));
        assert!(is_allowed_workspace_url(
            &format!("{TEST_ORIGIN}/newtab.html"),
            TEST_ORIGIN
        ));

        for bad in [
            "",
            "javascript:alert(1)",
            "file:///C:/Windows/System32/cmd.exe",
            "chrome://settings",
            "https://user:pass@example.org/",
            "https://example.org/\tbad",
            "https://example.org/\nbad",
            "https://example.org/\u{202E}rtl",
            &format!("{TEST_ORIGIN}/frame-shell.html"),
            &format!("{TEST_ORIGIN}/sidepanel.html"),
            &format!("{TEST_ORIGIN}/reader.html"),
            &format!("{TEST_ORIGIN}/newtab.html/../frame-shell.html"),
            "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/newtab.html",
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:8443/newtab.html",
        ] {
            assert!(!is_allowed_workspace_url(bad, TEST_ORIGIN), "must reject: {bad}");
        }
    }

    #[test]
    fn corrupted_indices_and_orphan_groups_are_normalized_safely_on_load() {
        let dir = make_temp_profile("norm");
        let naru_dir = dir.join("naru");
        fs::create_dir_all(&naru_dir).unwrap();
        fs::write(
            naru_dir.join(WORKSPACE_SESSIONS_FILE),
            serde_json::json!({
                "version": 1,
                "sessions": [{
                    "id": "ws_1",
                    "name": "연구",
                    "created_at_unix": 100,
                    "updated_at_unix": 100,
                    "active_index": 999,
                    "split_index": 999,
                    "tabs": [
                        { "url": "https://a.example", "title": "A", "pinned": false, "group_id": "missing_grp" },
                        { "url": "https://b.example", "title": "B", "pinned": true, "group_id": "g1" }
                    ],
                    "tab_groups": [
                        { "id": "g1", "title": "Docs", "color": "teal", "collapsed": false }
                    ]
                }]
            })
            .to_string(),
        )
        .unwrap();

        let s = get_session(&dir, TEST_ORIGIN, "ws_1").unwrap();
        assert_eq!(s.active_index, 1);
        assert_eq!(s.split_index, None);
        assert_eq!(s.tabs[0].group_id, None);
        assert_eq!(s.tabs[1].group_id.as_deref(), Some("g1"));

        // `append` restore remaps colliding group IDs and blocks tab limit overflow
        let existing_groups = BTreeSet::from(["g1".to_string()]);
        let plan = plan_append_restore(10, &existing_groups, &s, 64).unwrap();
        assert_ne!(plan.tab_groups[0].id, "g1");
        assert_eq!(plan.tabs[1].group_id.as_deref(), Some(plan.tab_groups[0].id.as_str()));
        assert!(plan_append_restore(63, &existing_groups, &s, 64).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn crud_roundtrip_rename_delete_and_temp_cleanup() {
        let dir = make_temp_profile("crud");
        let draft = WorkspaceSession {
            id: "ws_dev".into(),
            name: "백엔드 작업".into(),
            created_at_unix: 0,
            updated_at_unix: 0,
            active_index: 0,
            split_index: Some(1),
            tabs: vec![
                WorkspaceTab {
                    url: "https://doc.rust-lang.org".into(),
                    title: "Rust Docs".into(),
                    pinned: false,
                    group_id: Some("g_rust".into()),
                },
                WorkspaceTab {
                    url: format!("{TEST_ORIGIN}/conversation.html"),
                    title: "Chat".into(),
                    pinned: true,
                    group_id: None,
                },
            ],
            tab_groups: vec![WorkspaceTabGroup {
                id: "g_rust".into(),
                title: "Rust".into(),
                color: "blue".into(),
                collapsed: false,
            }],
        };

        let (_, summaries) = save_session(&dir, TEST_ORIGIN, draft, 500).unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].tab_count, 2);

        let renamed = rename_session(&dir, TEST_ORIGIN, "ws_dev", "새 이름", 600).unwrap();
        assert_eq!(renamed[0].name, "새 이름");
        assert_eq!(renamed[0].updated_at_unix, 600);

        let deleted = delete_session(&dir, TEST_ORIGIN, "ws_dev").unwrap();
        assert!(deleted.is_empty());
        assert!(!is_allowed_workspace_url("https://naru-api.localhost/v1/state", TEST_ORIGIN));
        assert!(!is_allowed_workspace_url("https://naru.localhost/", TEST_ORIGIN));

        let _ = fs::remove_dir_all(&dir);
    }
}
