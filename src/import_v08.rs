//! One-time import of a Naru 0.8 (WebView2) profile into a CEF profile:
//! the engine independent preparation step and its state machine
//! (docs/CEF_C3_MIGRATION.md).
//!
//! The 0.8 profile `P` is only ever read. Everything is written below
//! `<Q>\naru` of the CEF profile `Q`:
//!
//! ```text
//! <Q>\naru\ai\...                 AI workspace, Naru-owned DPAPI records, run journals
//! <Q>\naru\import\pending.json    what the built-in extension has to create
//! <Q>\naru\import\state.json      status and counts; its existence means "never again"
//! <Q>\naru\import\v08-*.json      archived originals
//! ```
//!
//! `none -> staged -> claimed -> done | done_with_errors`, or `failed` when
//! the source location is refused. `state.json` is written last by [`stage`],
//! so an interrupted preparation is simply repeated on the next start.

use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::agent_journal::MAX_JOURNAL_BYTES;
use crate::browser_data::HistoryStore;
use crate::model::{BrowserState, GroupColor};

/// Folder below the CEF profile that holds Naru's own data. The same value as
/// `shell_core::DATA_DIR_NAME` (that module is Windows-only).
pub const DATA_DIR_NAME: &str = "naru";
pub const IMPORT_DIR_NAME: &str = "import";
pub const STATE_FILE: &str = "state.json";
pub const PENDING_FILE: &str = "pending.json";

/// Contract limits (the 0.8 stores are smaller: 32 tabs, 10,000 bookmarks,
/// 4,096 visits).
pub const MAX_TABS: usize = 500;
pub const MAX_BOOKMARKS: usize = 5_000;
pub const MAX_HISTORY: usize = 10_000;
/// `pending.json` (the `job` of `GET /v1/import`) is cut at this size.
pub const MAX_JOB_BYTES: usize = 1024 * 1024;
/// Errors of the extension kept in `state.json`.
pub const MAX_RESULT_ERRORS: usize = 20;

const STATE_VERSION: u32 = 1;
// The limits of the 0.8 loaders (their constants are private to the modules).
const MAX_SESSION_BYTES: usize = 8 * 1024 * 1024; // storage.rs
const MAX_HISTORY_BYTES: usize = 64 * 1024 * 1024; // browser_data.rs
const MAX_CREDENTIAL_BYTES: usize = 262_144; // ai/credentials.rs
const MAX_DOWNLOAD_HISTORY_BYTES: usize = 32 * 1024 * 1024; // download_history.rs
const MAX_SETTINGS_BYTES: usize = crate::browser_settings::MAX_SETTINGS_BYTES; // browser_settings.rs
const MAX_REGISTRY_BYTES: usize = 512 * 1024; // extensions.rs
const MAX_MANIFEST_BYTES: usize = 1024 * 1024; // extensions.rs
const MAX_EXTENSIONS: usize = 256; // extensions.rs
const MAX_STATE_BYTES: usize = 1024 * 1024;
const MAX_RUN_FILES: usize = 5_000;
const MAX_TITLE_CHARS: usize = 512;
const MAX_ERROR_CHARS: usize = 300;
const MAX_WARNINGS: usize = 50;
/// Room in the job for the JSON structure around the items.
const JOB_OVERHEAD_BYTES: usize = 4 * 1024;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
/// Serializes the state transitions of this process. Chromium's process
/// singleton keeps other processes away from the same profile.
static TRANSITION: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Staged,
    Claimed,
    Done,
    DoneWithErrors,
    Failed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Staged => "staged",
            Status::Claimed => "claimed",
            Status::Done => "done",
            Status::DoneWithErrors => "done_with_errors",
            Status::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    #[serde(default)]
    pub tabs: u32,
    #[serde(default)]
    pub groups: u32,
    #[serde(default)]
    pub bookmarks: u32,
    #[serde(default)]
    pub history: u32,
}

/// Entries that were not put into the job: not `http`/`https`, invalid,
/// duplicated, or beyond a limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skipped {
    pub tabs: u32,
    pub bookmarks: u32,
    pub history: u32,
}

/// `copied`, `exists` (the target already had one: kept), `missing`,
/// `invalid` (not copied).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyOutcome {
    Copied,
    Exists,
    #[default]
    Missing,
    Invalid,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiReport {
    pub workspace: CopyOutcome,
    /// Conversations and projects of the copied workspace (0 unless `copied`).
    pub conversations: u32,
    pub projects: u32,
    pub openai_account: CopyOutcome,
    pub claude_credentials: CopyOutcome,
    pub runs_copied: u32,
    pub runs_skipped: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionNote {
    pub id: String,
    pub name: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchEngineNote {
    pub id: String,
    pub name: String,
}

/// What stays in 0.8, for the settings page.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotMigrated {
    /// Unpacked extensions of 0.8: the user installs them again.
    pub extensions: Vec<ExtensionNote>,
    /// The 0.8 search engine; `null` when the settings file was unreadable.
    pub search_engine: Option<SearchEngineNote>,
    /// True when `v08-download-history.json` was archived.
    pub download_history_archived: bool,
    /// Always true: cookies, site logins and site permissions are WebView2 data.
    pub cookies_and_logins: bool,
    /// Always true: recently closed tabs are not imported.
    pub closed_tabs: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportState {
    pub version: u32,
    pub status: Status,
    /// The 0.8 profile as it was given (absolute).
    pub source: String,
    /// Why the import was refused (`failed`).
    pub reason: Option<String>,
    pub staged_at_ms: u64,
    pub claimed_at_ms: Option<u64>,
    pub finished_at_ms: Option<u64>,
    /// Present only while `claimed`. Never part of [`ImportState::summary`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// What `pending.json` held.
    pub staged: Counts,
    pub skipped: Skipped,
    pub ai: AiReport,
    /// File names below `<Q>\naru\import`.
    pub archives: Vec<String>,
    pub not_migrated: NotMigrated,
    /// Problems of the preparation step (unreadable source files).
    pub warnings: Vec<String>,
    /// What the extension reported (`done`, `done_with_errors`).
    pub created: Option<Counts>,
    pub errors: Vec<String>,
}

impl ImportState {
    fn new(status: Status, source: &Path) -> Self {
        Self {
            version: STATE_VERSION,
            status,
            source: source.to_string_lossy().into_owned(),
            reason: None,
            staged_at_ms: now_ms(),
            claimed_at_ms: None,
            finished_at_ms: None,
            token: None,
            staged: Counts::default(),
            skipped: Skipped::default(),
            ai: AiReport::default(),
            archives: Vec::new(),
            not_migrated: NotMigrated {
                cookies_and_logins: true,
                closed_tabs: true,
                ..NotMigrated::default()
            },
            warnings: Vec::new(),
            created: None,
            errors: Vec::new(),
        }
    }

    /// The state without the claim token: what pages may see.
    pub fn summary(&self) -> Value {
        let mut public = self.clone();
        public.token = None;
        serde_json::to_value(public).unwrap_or(Value::Null)
    }
}

#[derive(Debug)]
pub enum ImportError {
    /// The CEF profile cannot take the import data (not a folder, a link).
    Target(String),
    /// `state.json` exists but cannot be used. Nothing was changed.
    State(String),
    Io(String),
}

impl fmt::Display for ImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::Target(text) => write!(formatter, "가져오기 대상 프로필 오류: {text}"),
            ImportError::State(text) => write!(formatter, "가져오기 상태 파일 오류: {text}"),
            ImportError::Io(text) => write!(formatter, "가져오기 파일 오류: {text}"),
        }
    }
}

impl std::error::Error for ImportError {}

#[derive(Debug, PartialEq, Eq)]
pub enum StageOutcome {
    /// `state.json` already existed: nothing was read or written.
    Existing(ImportState),
    /// Prepared now; the extension can claim the job.
    Staged(ImportState),
    /// The source location was refused; recorded as `failed`.
    Refused(ImportState),
}

impl StageOutcome {
    pub fn state(&self) -> &ImportState {
        match self {
            StageOutcome::Existing(state)
            | StageOutcome::Staged(state)
            | StageOutcome::Refused(state) => state,
        }
    }
}

#[derive(Debug)]
pub enum Claim {
    /// The job, handed out exactly once. The state is `claimed` from now on.
    Job {
        token: String,
        job: Value,
        state: ImportState,
    },
    /// Nothing to hand out: no import (`None`) or any state but `staged`.
    Other(Option<ImportState>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportResult {
    pub created: Counts,
    pub errors: Vec<String>,
}

#[derive(Debug)]
pub enum FinishError {
    /// No import, or its state is not `claimed`.
    NotClaimed(Option<Status>),
    TokenMismatch,
    Import(ImportError),
}

impl fmt::Display for FinishError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FinishError::NotClaimed(_) => write!(formatter, "가져오기가 진행 중이 아닙니다."),
            FinishError::TokenMismatch => write!(formatter, "가져오기 토큰이 맞지 않습니다."),
            FinishError::Import(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for FinishError {}

#[derive(Clone, Copy, Debug)]
struct Limits {
    tabs: usize,
    bookmarks: usize,
    history: usize,
    job_bytes: usize,
}

const CONTRACT_LIMITS: Limits = Limits {
    tabs: MAX_TABS,
    bookmarks: MAX_BOOKMARKS,
    history: MAX_HISTORY,
    job_bytes: MAX_JOB_BYTES,
};

// ------------------------------------------------------------------ job

#[derive(Serialize)]
struct JobTab {
    url: String,
    title: String,
    pinned: bool,
    /// `id` of one of `groups`; never set for a pinned tab.
    group_id: Option<u64>,
}

#[derive(Serialize)]
struct JobGroup {
    /// The 0.8 group id; only meaningful inside this job.
    id: u64,
    title: String,
    color: GroupColor,
    collapsed: bool,
}

#[derive(Serialize)]
struct JobBookmark {
    title: String,
    url: String,
}

#[derive(Serialize)]
struct JobVisit {
    url: String,
}

#[derive(Serialize)]
struct Job {
    version: u32,
    tabs: Vec<JobTab>,
    groups: Vec<JobGroup>,
    /// Index into `tabs` of the tab that was active in 0.8.
    active_index: Option<usize>,
    bookmarks: Vec<JobBookmark>,
    /// Oldest first.
    history: Vec<JobVisit>,
}

// ---------------------------------------------------------------- paths

pub fn import_dir(cef_profile: &Path) -> PathBuf {
    cef_profile.join(DATA_DIR_NAME).join(IMPORT_DIR_NAME)
}

fn state_path(cef_profile: &Path) -> PathBuf {
    import_dir(cef_profile).join(STATE_FILE)
}

fn pending_path(cef_profile: &Path) -> PathBuf {
    import_dir(cef_profile).join(PENDING_FILE)
}

/// Short on purpose: profile paths can be close to MAX_PATH.
fn short_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

/// Symbolic links, junctions and every other reparse point.
fn is_link(metadata: &Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    false
}

/// `Ok(true)` for a real folder, `Ok(false)` when nothing is there.
fn plain_dir(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if is_link(&metadata) => Err(format!("링크입니다 ({})", path.display())),
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(format!("폴더가 아닙니다 ({})", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("{} ({})", error, path.display())),
    }
}

/// Reads one regular source file with an upper bound. The handle is opened
/// for reading only and shares read, write and delete (std's default), so a
/// running 0.8 is not disturbed. Links are refused, a missing file is `None`.
fn read_source(path: &Path, limit: usize) -> Result<Option<Vec<u8>>, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{} ({})", error, path.display())),
    };
    if is_link(&metadata) || !metadata.is_file() {
        return Err(format!(
            "링크이거나 일반 파일이 아닙니다 ({})",
            path.display()
        ));
    }
    if metadata.len() > limit as u64 {
        return Err(format!(
            "크기 상한 {limit}바이트를 넘습니다 ({})",
            path.display()
        ));
    }
    let file = File::open(path).map_err(|error| format!("{} ({})", error, path.display()))?;
    let mut bytes = Vec::new();
    // Bound the read itself too: the file can grow after the size check.
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{} ({})", error, path.display()))?;
    if bytes.len() > limit {
        return Err(format!(
            "크기 상한 {limit}바이트를 넘습니다 ({})",
            path.display()
        ));
    }
    Ok(Some(bytes))
}

// --------------------------------------------------------------- writes

fn write_temporary(target: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut temporary_name = name.to_os_string();
    temporary_name.push(format!(
        ".tmp-{}-{}",
        short_id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let temporary = target.with_file_name(temporary_name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let written = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(temporary)
}

#[cfg(windows)]
fn move_file(source: &Path, target: &Path, replace: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
        if units.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"));
        }
        units.push(0);
        Ok(units)
    };
    let (source, target) = (wide(source)?, wide(target)?);
    let flags = MOVEFILE_WRITE_THROUGH
        | if replace {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
    // Both files are siblings on one volume: the move is a rename.
    if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), flags) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn move_file(source: &Path, target: &Path, replace: bool) -> io::Result<()> {
    if !replace && fs::symlink_metadata(target).is_ok() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "exists"));
    }
    fs::rename(source, target)
}

/// Temporary sibling, flush, atomic replacement.
fn write_replace(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = write_temporary(target, bytes)?;
    move_file(&temporary, target, true).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

/// Like [`write_replace`], but an existing target is kept: `Ok(false)`.
fn write_new(target: &Path, bytes: &[u8]) -> io::Result<bool> {
    if fs::symlink_metadata(target).is_ok() {
        return Ok(false);
    }
    let temporary = write_temporary(target, bytes)?;
    match move_file(&temporary, target, false) {
        Ok(()) => Ok(true),
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            // Created by someone else in between: keep theirs.
            if fs::symlink_metadata(target).is_ok() {
                Ok(false)
            } else {
                Err(error)
            }
        }
    }
}

fn io_error(what: &str, path: &Path, error: io::Error) -> ImportError {
    ImportError::Io(format!("{what} ({}): {error}", path.display()))
}

fn write_state(cef_profile: &Path, state: &ImportState) -> Result<(), ImportError> {
    let path = state_path(cef_profile);
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|error| ImportError::Io(format!("상태를 직렬화하지 못했습니다: {error}")))?;
    write_replace(&path, &bytes)
        .map_err(|error| io_error("상태 파일을 쓰지 못했습니다", &path, error))
}

/// `Ok(None)` when no import was ever prepared for this profile.
fn read_state(cef_profile: &Path) -> Result<Option<ImportState>, ImportError> {
    let path = state_path(cef_profile);
    let bytes = match read_source(&path, MAX_STATE_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(error) => return Err(ImportError::State(error)),
    };
    let state: ImportState = serde_json::from_slice(&bytes)
        .map_err(|error| ImportError::State(format!("{error} ({})", path.display())))?;
    if state.version != STATE_VERSION {
        return Err(ImportError::State(format!(
            "지원하지 않는 버전 {} ({})",
            state.version,
            path.display()
        )));
    }
    Ok(Some(state))
}

// ---------------------------------------------------------------- stage

/// Prepares the import of the 0.8 profile `source` into the CEF profile
/// `cef_profile`. Synchronous; call it before anything else uses
/// `<cef_profile>\naru`. Does nothing when `state.json` already exists.
pub fn stage(source: &Path, cef_profile: &Path) -> Result<StageOutcome, ImportError> {
    stage_with(source, cef_profile, CONTRACT_LIMITS)
}

fn stage_with(
    source: &Path,
    cef_profile: &Path,
    limits: Limits,
) -> Result<StageOutcome, ImportError> {
    let _guard = TRANSITION.lock().unwrap_or_else(|error| error.into_inner());

    // The target must be able to hold the state file before anything else.
    match fs::metadata(cef_profile) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(ImportError::Target("폴더가 아닙니다.".into())),
        Err(error) => return Err(ImportError::Target(error.to_string())),
    }
    for folder in [cef_profile.join(DATA_DIR_NAME), import_dir(cef_profile)] {
        plain_dir(&folder).map_err(ImportError::Target)?;
    }
    // Once only. Even an unreadable state file means "do not touch".
    if fs::symlink_metadata(state_path(cef_profile)).is_ok() {
        return read_state(cef_profile)?
            .map(StageOutcome::Existing)
            .ok_or_else(|| ImportError::State("상태 파일이 사라졌습니다.".into()));
    }

    let given = std::path::absolute(source).unwrap_or_else(|_| source.to_path_buf());
    if let Err(reason) = check_source_location(&given, cef_profile) {
        let mut state = ImportState::new(Status::Failed, &given);
        state.reason = Some(reason);
        write_state(cef_profile, &state)?;
        return Ok(StageOutcome::Refused(state));
    }

    let directory = import_dir(cef_profile);
    fs::create_dir_all(&directory)
        .map_err(|error| io_error("가져오기 폴더를 만들지 못했습니다", &directory, error))?;
    // Source bytes are parsed from a private copy, so what was validated is
    // exactly what gets stored and the source is opened once per file.
    let scratch = directory.join(format!("verify-{}", short_id()));
    fs::create_dir_all(&scratch)
        .map_err(|error| io_error("임시 폴더를 만들지 못했습니다", &scratch, error))?;
    let mut state = ImportState::new(Status::Staged, &given);
    let prepared = prepare(&given, cef_profile, &scratch, limits, &mut state);
    let _ = fs::remove_dir_all(&scratch);
    prepared?;
    state.warnings.truncate(MAX_WARNINGS);
    // Last: from here on the import is never prepared again.
    write_state(cef_profile, &state)?;
    Ok(StageOutcome::Staged(state))
}

fn check_source_location(source: &Path, cef_profile: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(source)
        .map_err(|error| format!("0.8 프로필 폴더를 찾을 수 없습니다: {error}"))?;
    if is_link(&metadata) {
        return Err("0.8 프로필 경로가 링크(심볼릭 링크·정션)입니다.".into());
    }
    if !metadata.is_dir() {
        return Err("0.8 프로필 경로가 폴더가 아닙니다.".into());
    }
    let source = fs::canonicalize(source)
        .map_err(|error| format!("0.8 프로필 경로를 확인하지 못했습니다: {error}"))?;
    let target = fs::canonicalize(cef_profile)
        .map_err(|error| format!("새 프로필 경로를 확인하지 못했습니다: {error}"))?;
    if source == target {
        return Err("0.8 프로필과 새 프로필이 같은 폴더입니다.".into());
    }
    if source.starts_with(&target) || target.starts_with(&source) {
        return Err("0.8 프로필과 새 프로필이 서로의 안에 있습니다.".into());
    }
    Ok(())
}

fn prepare(
    source: &Path,
    cef_profile: &Path,
    scratch: &Path,
    limits: Limits,
    state: &mut ImportState,
) -> Result<(), ImportError> {
    let directory = import_dir(cef_profile);
    copy_ai(source, cef_profile, state)?;

    let mut job = Job {
        version: STATE_VERSION,
        tabs: Vec::new(),
        groups: Vec::new(),
        active_index: None,
        bookmarks: Vec::new(),
        history: Vec::new(),
    };
    let (mut total_tabs, mut total_bookmarks, mut total_history) = (0, 0, 0);

    match read_source(&source.join("session.json"), MAX_SESSION_BYTES) {
        Ok(Some(bytes)) => match serde_json::from_slice::<BrowserState>(&bytes) {
            Ok(session) => {
                (total_tabs, total_bookmarks) = (session.tabs.len(), session.bookmarks.len());
                add_session(session, limits, &mut job);
            }
            Err(error) => state
                .warnings
                .push(format!("session.json을 해석하지 못했습니다: {error}")),
        },
        Ok(None) => state.warnings.push("session.json이 없습니다.".into()),
        Err(error) => state
            .warnings
            .push(format!("session.json을 읽지 못했습니다: {error}")),
    }

    match read_source(&source.join("history.json"), MAX_HISTORY_BYTES) {
        Ok(Some(bytes)) => {
            let copy = scratch.join("history.json");
            write_replace(&copy, &bytes)
                .map_err(|error| io_error("방문 기록 사본을 쓰지 못했습니다", &copy, error))?;
            match HistoryStore::open(scratch) {
                Ok(store) => {
                    total_history = store.len();
                    // The store is newest first; the job wants the newest
                    // `limit` visits, oldest first.
                    let mut visits = store.search("", limits.history);
                    visits.reverse();
                    job.history = visits
                        .into_iter()
                        .filter(|visit| web_url(&visit.url))
                        .map(|visit| JobVisit { url: visit.url })
                        .collect();
                }
                Err(error) => state
                    .warnings
                    .push(format!("history.json을 해석하지 못했습니다: {error}")),
            }
            archive(&directory, "v08-history.json", &bytes, state)?;
        }
        Ok(None) => {}
        Err(error) => state
            .warnings
            .push(format!("history.json을 읽지 못했습니다: {error}")),
    }

    fit_job(&mut job, limits.job_bytes);
    state.staged = Counts {
        tabs: job.tabs.len() as u32,
        groups: job.groups.len() as u32,
        bookmarks: job.bookmarks.len() as u32,
        history: job.history.len() as u32,
    };
    state.skipped = Skipped {
        tabs: total_tabs.saturating_sub(job.tabs.len()) as u32,
        bookmarks: total_bookmarks.saturating_sub(job.bookmarks.len()) as u32,
        history: total_history.saturating_sub(job.history.len()) as u32,
    };

    match read_source(
        &source.join("download-history.json"),
        MAX_DOWNLOAD_HISTORY_BYTES,
    ) {
        Ok(Some(bytes)) => {
            archive(&directory, "v08-download-history.json", &bytes, state)?;
            state.not_migrated.download_history_archived = true;
        }
        Ok(None) => {}
        Err(error) => state
            .warnings
            .push(format!("download-history.json을 읽지 못했습니다: {error}")),
    }

    match read_source(&source.join("browser-settings.json"), MAX_SETTINGS_BYTES) {
        Ok(found) => {
            if let Some(bytes) = &found {
                archive(&directory, "v08-browser-settings.json", bytes, state)?;
            }
            // A missing file is the 0.8 default engine.
            let (settings, problem) = crate::browser_settings::load(source);
            match problem {
                None => {
                    let id = settings.search_engine;
                    let name = crate::browser_settings::engine_by_id(&id)
                        .map(|engine| engine.name.to_string())
                        .unwrap_or_else(|| id.clone());
                    state.not_migrated.search_engine = Some(SearchEngineNote { id, name });
                }
                Some(error) => state.warnings.push(error),
            }
        }
        Err(error) => state
            .warnings
            .push(format!("browser-settings.json을 읽지 못했습니다: {error}")),
    }

    match read_source(&source.join("extensions.json"), MAX_REGISTRY_BYTES) {
        Ok(Some(bytes)) => {
            archive(&directory, "v08-extensions.json", &bytes, state)?;
            match extension_notes(&bytes) {
                Ok(notes) => state.not_migrated.extensions = notes,
                Err(error) => state
                    .warnings
                    .push(format!("extensions.json을 해석하지 못했습니다: {error}")),
            }
        }
        Ok(None) => {}
        Err(error) => state
            .warnings
            .push(format!("extensions.json을 읽지 못했습니다: {error}")),
    }

    let bytes = serde_json::to_vec(&job)
        .map_err(|error| ImportError::Io(format!("작업을 직렬화하지 못했습니다: {error}")))?;
    let path = pending_path(cef_profile);
    write_replace(&path, &bytes)
        .map_err(|error| io_error("작업 파일을 쓰지 못했습니다", &path, error))
}

fn archive(
    directory: &Path,
    name: &str,
    bytes: &[u8],
    state: &mut ImportState,
) -> Result<(), ImportError> {
    let path = directory.join(name);
    write_replace(&path, bytes)
        .map_err(|error| io_error("보관본을 쓰지 못했습니다", &path, error))?;
    state.archives.push(name.to_string());
    Ok(())
}

fn web_url(url: &str) -> bool {
    Url::parse(url)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
}

fn short_title(title: &str, url: &str) -> String {
    let title = title.trim();
    if title.is_empty() {
        return url.chars().take(MAX_TITLE_CHARS).collect();
    }
    title.chars().take(MAX_TITLE_CHARS).collect()
}

fn add_session(mut session: BrowserState, limits: Limits, job: &mut Job) {
    // The repairs 0.8 itself applies when it loads the file: valid addresses,
    // unique bookmarks, pinned tabs first, contiguous groups.
    session.normalize();
    for tab in &session.tabs {
        if job.tabs.len() >= limits.tabs {
            break;
        }
        if !web_url(&tab.url) {
            continue;
        }
        // Groups appear in the job in the order of their first tab.
        let group = tab
            .group_id
            .filter(|_| !tab.pinned)
            .and_then(|id| session.groups.iter().find(|group| group.id == id));
        if let Some(group) = group {
            if !job.groups.iter().any(|known| known.id == group.id) {
                job.groups.push(JobGroup {
                    id: group.id,
                    title: group.title.clone(),
                    color: group.color,
                    collapsed: group.collapsed,
                });
            }
        }
        if tab.id == session.active_id {
            job.active_index = Some(job.tabs.len());
        }
        job.tabs.push(JobTab {
            url: tab.url.clone(),
            title: short_title(&tab.title, &tab.url),
            pinned: tab.pinned,
            group_id: group.map(|group| group.id),
        });
    }
    job.bookmarks = session
        .bookmarks
        .iter()
        .filter(|bookmark| web_url(&bookmark.url))
        .take(limits.bookmarks)
        .map(|bookmark| JobBookmark {
            title: short_title(&bookmark.title, &bookmark.url),
            url: bookmark.url.clone(),
        })
        .collect();
}

fn json_len<T: Serialize>(value: &T) -> usize {
    // One more for the separating comma.
    serde_json::to_vec(value).map_or(usize::MAX / 4, |bytes| bytes.len() + 1)
}

/// Cuts the job at `limit` bytes: tabs and groups first, then bookmarks in
/// their order, then the newest visits. Nothing is split into a second job.
fn fit_job(job: &mut Job, limit: usize) {
    let mut left = limit.saturating_sub(JOB_OVERHEAD_BYTES);
    let mut take = |size: usize| {
        if size <= left {
            left -= size;
            true
        } else {
            false
        }
    };
    let groups: usize = job.groups.iter().map(json_len).sum();
    if !take(groups) {
        job.groups.clear();
        job.tabs.iter_mut().for_each(|tab| tab.group_id = None);
    }
    let kept = job
        .tabs
        .iter()
        .take_while(|tab| take(json_len(tab)))
        .count();
    job.tabs.truncate(kept);
    if job.active_index.is_some_and(|index| index >= kept) {
        job.active_index = None;
    }
    // A group that lost all of its tabs stays out of the job.
    let tabs = &job.tabs;
    job.groups
        .retain(|group| tabs.iter().any(|tab| tab.group_id == Some(group.id)));
    let kept = job
        .bookmarks
        .iter()
        .take_while(|bookmark| take(json_len(bookmark)))
        .count();
    job.bookmarks.truncate(kept);
    // Visits are oldest first: keep the newest that fit.
    let kept = job
        .history
        .iter()
        .rev()
        .take_while(|visit| take(json_len(visit)))
        .count();
    job.history.drain(..job.history.len() - kept);
}

fn extension_notes(registry: &[u8]) -> Result<Vec<ExtensionNote>, String> {
    #[derive(Deserialize)]
    struct Registry {
        sources: std::collections::BTreeMap<String, String>,
    }
    let registry: Registry = serde_json::from_slice(registry).map_err(|error| error.to_string())?;
    Ok(registry
        .sources
        .into_iter()
        .take(MAX_EXTENSIONS)
        .filter(|(id, folder)| {
            id.len() <= 64 && folder.len() <= 32_768 && !folder.chars().any(char::is_control)
        })
        .map(|(id, folder)| ExtensionNote {
            name: extension_name(Path::new(&folder)),
            id,
            path: folder,
        })
        .collect())
}

/// The `name` of the unpacked extension's manifest, or the folder name. Only
/// local drive paths are opened (`C:\...`): never a network share.
fn extension_name(folder: &Path) -> String {
    let fallback = || {
        folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| folder.to_string_lossy().into_owned())
    };
    let local = matches!(
        folder.components().next(),
        Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_))
    ) || cfg!(not(windows)) && folder.is_absolute();
    if !local {
        return fallback();
    }
    read_source(&folder.join("manifest.json"), MAX_MANIFEST_BYTES)
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|manifest| {
            manifest
                .get("name")?
                .as_str()
                .map(str::trim)
                .map(String::from)
        })
        .filter(|name| !name.is_empty() && !name.starts_with("__MSG_"))
        .map(|name| name.chars().take(MAX_TITLE_CHARS).collect())
        .unwrap_or_else(fallback)
}

// ------------------------------------------------------------------- AI

fn copy_ai(source: &Path, cef_profile: &Path, state: &mut ImportState) -> Result<(), ImportError> {
    let from = source.join("ai");
    let to = cef_profile.join(DATA_DIR_NAME).join("ai");
    match plain_dir(&from) {
        Ok(true) => {}
        Ok(false) => return Ok(()),
        Err(error) => {
            state
                .warnings
                .push(format!("AI 자료 폴더를 읽지 않았습니다: {error}"));
            return Ok(());
        }
    }
    for folder in [
        to.clone(),
        to.join("openai"),
        to.join("claude"),
        to.join("runs"),
    ] {
        plain_dir(&folder).map_err(ImportError::Target)?;
    }
    let write = |target: &Path, bytes: &[u8]| -> Result<CopyOutcome, ImportError> {
        match write_new(target, bytes) {
            Ok(true) => Ok(CopyOutcome::Copied),
            Ok(false) => Ok(CopyOutcome::Exists),
            Err(error) => Err(io_error("AI 자료를 복사하지 못했습니다", target, error)),
        }
    };

    // Conversations and projects, validated by the loader the shell core uses.
    let workspace_path = from.join("workspace.json");
    match crate::ai_workspace::read_stored(source) {
        Ok(Some(bytes)) => match crate::ai_workspace::parse(&bytes, &workspace_path) {
            Ok(workspace) => {
                state.ai.workspace = write(&to.join("workspace.json"), &bytes)?;
                if state.ai.workspace == CopyOutcome::Copied {
                    state.ai.conversations = workspace.conversations.len() as u32;
                    state.ai.projects = workspace.projects.len() as u32;
                }
            }
            Err(error) => {
                state.ai.workspace = CopyOutcome::Invalid;
                state.warnings.push(error);
            }
        },
        Ok(None) => {}
        Err(error) => {
            state.ai.workspace = CopyOutcome::Invalid;
            state
                .warnings
                .push(format!("AI 작업 공간을 읽지 못했습니다: {error}"));
        }
    }

    // Naru-owned DPAPI records (same Windows user). The plain Claude file
    // `claude\.credentials.json` is never copied.
    let mut sealed = |relative: [&str; 2]| -> Result<CopyOutcome, ImportError> {
        match plain_dir(&from.join(relative[0])) {
            Ok(true) => {}
            Ok(false) => return Ok(CopyOutcome::Missing),
            Err(error) => {
                state
                    .warnings
                    .push(format!("AI 연결 자료를 읽지 않았습니다: {error}"));
                return Ok(CopyOutcome::Invalid);
            }
        }
        let path = from.join(relative[0]).join(relative[1]);
        match read_source(&path, MAX_CREDENTIAL_BYTES) {
            Ok(Some(bytes)) => write(&to.join(relative[0]).join(relative[1]), &bytes),
            Ok(None) => Ok(CopyOutcome::Missing),
            Err(error) => {
                state
                    .warnings
                    .push(format!("AI 연결 자료를 읽지 못했습니다: {error}"));
                Ok(CopyOutcome::Invalid)
            }
        }
    };
    let openai = sealed(["openai", "account.dpapi"])?;
    let claude = sealed(["claude", "credentials.dpapi"])?;
    state.ai.openai_account = openai;
    state.ai.claude_credentials = claude;

    // Agent run journals: a same-named file in the target is kept.
    let runs = from.join("runs");
    match plain_dir(&runs) {
        Ok(true) => {
            let entries = fs::read_dir(&runs)
                .map_err(|error| io_error("실행 기록 폴더를 읽지 못했습니다", &runs, error))?;
            for entry in entries.flatten().take(MAX_RUN_FILES) {
                let name = entry.file_name();
                let Some(name) = name.to_str().filter(|name| run_file_name(name)) else {
                    continue;
                };
                match read_source(&entry.path(), MAX_JOURNAL_BYTES) {
                    Ok(Some(bytes)) => match write(&to.join("runs").join(name), &bytes)? {
                        CopyOutcome::Copied => state.ai.runs_copied += 1,
                        _ => state.ai.runs_skipped += 1,
                    },
                    _ => state.ai.runs_skipped += 1,
                }
            }
        }
        Ok(false) => {}
        Err(error) => state
            .warnings
            .push(format!("실행 기록을 읽지 않았습니다: {error}")),
    }
    Ok(())
}

fn run_file_name(name: &str) -> bool {
    name.strip_suffix(".jsonl").is_some_and(|stem| {
        (1..=128).contains(&stem.len())
            && stem
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    })
}

// ----------------------------------------------------------- transitions

/// The current state, or `None` when no import was prepared. Read-only.
pub fn summary(cef_profile: &Path) -> Result<Option<ImportState>, ImportError> {
    let _guard = TRANSITION.lock().unwrap_or_else(|error| error.into_inner());
    read_state(cef_profile)
}

/// `staged -> claimed`: hands the job out once and records a new token
/// before returning, so a second call can never get the same job.
pub fn claim(cef_profile: &Path) -> Result<Claim, ImportError> {
    let _guard = TRANSITION.lock().unwrap_or_else(|error| error.into_inner());
    let Some(mut state) = read_state(cef_profile)? else {
        return Ok(Claim::Other(None));
    };
    if state.status != Status::Staged {
        return Ok(Claim::Other(Some(state)));
    }
    let path = pending_path(cef_profile);
    let job = read_source(&path, MAX_JOB_BYTES)
        .and_then(|bytes| bytes.ok_or_else(|| format!("파일이 없습니다 ({})", path.display())))
        .and_then(|bytes| {
            serde_json::from_slice::<Value>(&bytes).map_err(|error| error.to_string())
        });
    let job = match job {
        Ok(job) => job,
        Err(error) => {
            state.status = Status::Failed;
            state.reason = Some(format!("준비된 작업을 읽지 못했습니다: {error}"));
            state.finished_at_ms = Some(now_ms());
            write_state(cef_profile, &state)?;
            return Ok(Claim::Other(Some(state)));
        }
    };
    let token = uuid::Uuid::new_v4().simple().to_string();
    state.status = Status::Claimed;
    state.claimed_at_ms = Some(now_ms());
    state.token = Some(token.clone());
    write_state(cef_profile, &state)?;
    Ok(Claim::Job { token, job, state })
}

/// `claimed -> done | done_with_errors` for the holder of `token`; removes
/// `pending.json`.
pub fn finish(
    cef_profile: &Path,
    token: &str,
    result: &ImportResult,
) -> Result<ImportState, FinishError> {
    let _guard = TRANSITION.lock().unwrap_or_else(|error| error.into_inner());
    let Some(mut state) = read_state(cef_profile).map_err(FinishError::Import)? else {
        return Err(FinishError::NotClaimed(None));
    };
    if state.status != Status::Claimed {
        return Err(FinishError::NotClaimed(Some(state.status)));
    }
    if token.is_empty() || state.token.as_deref() != Some(token) {
        return Err(FinishError::TokenMismatch);
    }
    state.errors = result
        .errors
        .iter()
        .take(MAX_RESULT_ERRORS)
        .map(|error| error.chars().take(MAX_ERROR_CHARS).collect())
        .collect();
    state.status = if result.errors.is_empty() {
        Status::Done
    } else {
        Status::DoneWithErrors
    };
    state.created = Some(result.created);
    state.finished_at_ms = Some(now_ms());
    state.token = None;
    write_state(cef_profile, &state).map_err(FinishError::Import)?;
    // After the state: a leftover job of a finished import is harmless.
    let _ = fs::remove_file(pending_path(cef_profile));
    Ok(state)
}

// ------------------------------------------------------------- host API

/// Status code and JSON body of one host API answer.
#[derive(Debug, PartialEq, Eq)]
pub struct HttpReply {
    pub status: u16,
    pub body: String,
}

fn reply(status: u16, body: Value) -> HttpReply {
    HttpReply {
        status,
        body: body.to_string(),
    }
}

/// `GET /v1/import[?peek=1]`. Without `peek` a staged job is handed out and
/// claimed; with `peek` only the summary is returned and nothing changes.
pub fn http_get(cef_profile: &Path, peek: bool) -> HttpReply {
    let other = |state: Option<ImportState>| {
        reply(
            200,
            serde_json::json!({
                "ok": true,
                "status": state.as_ref().map_or("none", |state| state.status.as_str()),
                "summary": state.as_ref().map(ImportState::summary),
            }),
        )
    };
    let failed = |error: ImportError| {
        reply(
            500,
            serde_json::json!({"ok": false, "error": "import_unavailable", "detail": error.to_string()}),
        )
    };
    if peek {
        return match summary(cef_profile) {
            Ok(state) => other(state),
            Err(error) => failed(error),
        };
    }
    match claim(cef_profile) {
        // "staged" is what the caller got; the stored state is already `claimed`.
        Ok(Claim::Job { token, job, state }) => reply(
            200,
            serde_json::json!({
                "ok": true,
                "status": "staged",
                "token": token,
                "job": job,
                "summary": state.summary(),
            }),
        ),
        Ok(Claim::Other(state)) => other(state),
        Err(error) => failed(error),
    }
}

/// `POST /v1/import/result` with
/// `{"token", "created": {"tabs","groups","bookmarks","history"}, "errors": []}`.
pub fn http_result(cef_profile: &Path, body: &[u8]) -> HttpReply {
    #[derive(Deserialize)]
    struct Body {
        token: String,
        #[serde(default)]
        created: Counts,
        #[serde(default)]
        errors: Vec<Value>,
    }
    let Ok(body) = serde_json::from_slice::<Body>(body) else {
        return reply(400, serde_json::json!({"ok": false, "error": "bad_result"}));
    };
    let result = ImportResult {
        created: body.created,
        errors: body
            .errors
            .into_iter()
            .map(|error| match error {
                Value::String(text) => text,
                other => other.to_string(),
            })
            .collect(),
    };
    match finish(cef_profile, &body.token, &result) {
        Ok(state) => reply(
            200,
            serde_json::json!({
                "ok": true,
                "status": state.status.as_str(),
                "summary": state.summary(),
            }),
        ),
        Err(FinishError::NotClaimed(status)) => reply(
            409,
            serde_json::json!({
                "ok": false,
                "error": "not_claimed",
                "status": status.map_or("none", Status::as_str),
            }),
        ),
        Err(FinishError::TokenMismatch) => reply(
            409,
            serde_json::json!({"ok": false, "error": "token_mismatch", "status": "claimed"}),
        ),
        Err(FinishError::Import(error)) => reply(
            500,
            serde_json::json!({"ok": false, "error": "import_unavailable", "detail": error.to_string()}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_workspace::{StoredMessage, Workspace};
    use crate::model::{Bookmark, Tab, TabGroup};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            Self::under(&std::env::temp_dir())
        }

        fn under(root: &Path) -> Self {
            let path = root.join(format!("ni-{}", short_id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn dir(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const RUN_FILE: &str = "0b9c0d7e-6f1a-4d55-9d0e-3f6f6b1f0a11.jsonl";

    fn tab(id: u64, url: &str, pinned: bool, group_id: Option<u64>) -> Tab {
        Tab {
            id,
            title: format!("탭 {id}"),
            url: url.into(),
            pinned,
            group_id,
        }
    }

    fn session() -> BrowserState {
        BrowserState {
            tabs: vec![
                tab(1, "https://mail.example/", true, None),
                tab(2, "https://a.example/1", false, Some(10)),
                tab(3, "https://a.example/2", false, Some(10)),
                tab(4, "about:blank", false, None),
                tab(5, "https://b.example/", false, Some(20)),
                tab(6, "file:///C:/local.html", false, None),
                tab(7, "https://c.example/", false, None),
            ],
            active_id: 7,
            bookmarks: [
                "https://one.example/",
                "ftp://files.example/",
                "https://two.example/",
                "https://one.example/",
                "http://three.example/",
            ]
            .iter()
            .map(|url| Bookmark {
                title: format!("북마크 {url}"),
                url: url.to_string(),
            })
            .collect(),
            next_id: 8,
            groups: vec![
                TabGroup {
                    id: 10,
                    title: "업무".into(),
                    color: GroupColor::Blue,
                    collapsed: false,
                },
                TabGroup {
                    id: 20,
                    title: "읽을거리".into(),
                    color: GroupColor::Red,
                    collapsed: true,
                },
            ],
            closed: Vec::new(),
            next_group_id: 21,
        }
    }

    fn workspace() -> Workspace {
        let mut workspace = Workspace::default();
        let project = workspace.create_project("나루", "짧게 답한다").unwrap();
        for (project, text) in [(Some(project.as_str()), "첫 질문"), (None, "둘째 질문")] {
            let id = workspace
                .create_conversation(project, "openai-codex", "gpt-5.5")
                .unwrap();
            let message = StoredMessage::new("user", text.into(), "complete", None);
            workspace.push_message(&id, message).unwrap();
        }
        workspace
    }

    /// A 0.8 profile, including the flat workspace its writer produced.
    fn make_profile(profile: &Path) {
        crate::storage::save(&profile.join("session.json"), &session()).unwrap();
        let mut history = HistoryStore::open(profile).unwrap();
        for index in 1..=8u64 {
            let url = format!("https://visit.example/{index}");
            history
                .record_visit(&url, &format!("방문 {index}"), index * 1_000)
                .unwrap();
        }
        let ai = profile.join("ai");
        fs::create_dir_all(&ai).unwrap();
        fs::write(
            ai.join("workspace.json"),
            serde_json::to_vec(&workspace()).unwrap(),
        )
        .unwrap();
        for (folder, name, bytes) in [
            ("openai", "account.dpapi", &b"\x01\x02sealed-openai"[..]),
            ("claude", "credentials.dpapi", b"\x03\x04sealed-claude"),
            (
                "claude",
                ".credentials.json",
                b"{\"plain\":\"never copied\"}",
            ),
            ("runs", RUN_FILE, b"{\"sequence\":0}\n"),
            ("runs", "notes.txt", b"not a journal"),
        ] {
            fs::create_dir_all(ai.join(folder)).unwrap();
            fs::write(ai.join(folder).join(name), bytes).unwrap();
        }
        let settings = crate::browser_settings::BrowserSettings {
            search_engine: "naver".into(),
            custom_engines: Vec::new(),
        };
        crate::browser_settings::save(profile, &settings).unwrap();
        fs::write(
            profile.join("download-history.json"),
            br#"{"version":1,"records":[]}"#,
        )
        .unwrap();
        let extension = profile.join("unpacked-demo");
        fs::create_dir_all(&extension).unwrap();
        fs::write(
            extension.join("manifest.json"),
            r#"{"manifest_version":3,"name":"데모 확장","version":"1.0"}"#,
        )
        .unwrap();
        let registry = serde_json::json!({"sources": {
            "abcdefghijklmnopabcdefghijklmnop": extension.to_string_lossy(),
            "ponmlkjihgfedcbaponmlkjihgfedcba": profile.join("gone-extension").to_string_lossy(),
        }});
        fs::write(profile.join("extensions.json"), registry.to_string()).unwrap();
    }

    fn tree(root: &Path) -> BTreeMap<String, String> {
        fn walk(root: &Path, folder: &Path, out: &mut BTreeMap<String, String>) {
            for entry in fs::read_dir(folder).unwrap().flatten() {
                let path = entry.path();
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if path.is_dir() {
                    out.insert(format!("{name}/"), String::new());
                    walk(root, &path, out);
                } else {
                    let digest = Sha256::digest(fs::read(&path).unwrap());
                    let hex = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                    out.insert(name, hex);
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    fn json(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn urls(list: &Value) -> Vec<&str> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|item| item["url"].as_str().unwrap())
            .collect()
    }

    fn staged(outcome: StageOutcome) -> ImportState {
        match outcome {
            StageOutcome::Staged(state) => state,
            other => panic!("not staged: {other:?}"),
        }
    }

    fn refused(outcome: StageOutcome) -> ImportState {
        match outcome {
            StageOutcome::Refused(state) => state,
            other => panic!("not refused: {other:?}"),
        }
    }

    fn fixture() -> (TestDir, PathBuf, PathBuf) {
        let root = TestDir::new();
        let (source, target) = (root.dir("profile"), root.dir("profile-cef"));
        make_profile(&source);
        (root, source, target)
    }

    fn counts(tabs: u32, groups: u32, bookmarks: u32, history: u32) -> Counts {
        Counts {
            tabs,
            groups,
            bookmarks,
            history,
        }
    }

    fn skipped(tabs: u32, bookmarks: u32, history: u32) -> Skipped {
        Skipped {
            tabs,
            bookmarks,
            history,
        }
    }

    #[test]
    fn staging_filters_copies_and_leaves_the_source_untouched() {
        let (_root, source, target) = fixture();
        let before = tree(&source);
        let state = staged(stage(&source, &target).unwrap());
        assert_eq!(tree(&source), before);

        assert_eq!(state.status, Status::Staged);
        assert_eq!(state.staged, counts(5, 2, 3, 8));
        assert_eq!(state.skipped, skipped(2, 2, 0));
        assert!(state.warnings.is_empty(), "{:?}", state.warnings);
        assert_eq!(read_state(&target).unwrap().unwrap(), state);

        let job = json(&pending_path(&target));
        assert_eq!(
            urls(&job["tabs"]),
            [
                "https://mail.example/",
                "https://a.example/1",
                "https://a.example/2",
                "https://b.example/",
                "https://c.example/"
            ]
        );
        assert_eq!(job["tabs"][0]["pinned"], true);
        assert_eq!(job["tabs"][0]["group_id"], Value::Null);
        assert_eq!(job["tabs"][1]["group_id"], 10);
        assert_eq!(job["tabs"][2]["group_id"], 10);
        assert_eq!(job["tabs"][3]["group_id"], 20);
        assert_eq!(job["tabs"][4]["group_id"], Value::Null);
        assert_eq!(job["tabs"][1]["title"], "탭 2");
        assert_eq!(job["active_index"], 4);
        assert_eq!(
            job["groups"],
            serde_json::json!([
                {"id": 10, "title": "업무", "color": "blue", "collapsed": false},
                {"id": 20, "title": "읽을거리", "color": "red", "collapsed": true}
            ])
        );
        assert_eq!(
            urls(&job["bookmarks"]),
            [
                "https://one.example/",
                "https://two.example/",
                "http://three.example/"
            ]
        );
        // Oldest first.
        let history = urls(&job["history"]);
        assert_eq!(history.len(), 8);
        assert_eq!(history[0], "https://visit.example/1");
        assert_eq!(history[7], "https://visit.example/8");

        // AI data: same relative paths, the plain Claude file stays behind.
        let ai = target.join("naru").join("ai");
        assert_eq!(
            state.ai,
            AiReport {
                workspace: CopyOutcome::Copied,
                conversations: 2,
                projects: 1,
                openai_account: CopyOutcome::Copied,
                claude_credentials: CopyOutcome::Copied,
                runs_copied: 1,
                runs_skipped: 0,
            }
        );
        for relative in [
            "workspace.json",
            "openai/account.dpapi",
            "claude/credentials.dpapi",
            &format!("runs/{RUN_FILE}"),
        ] {
            assert_eq!(
                fs::read(ai.join(relative)).unwrap(),
                fs::read(source.join("ai").join(relative)).unwrap(),
                "{relative}"
            );
        }
        assert!(!ai.join("claude").join(".credentials.json").exists());
        assert!(!ai.join("runs").join("notes.txt").exists());
        let loaded = crate::ai_workspace::load(&target.join("naru")).unwrap();
        assert_eq!(loaded.conversations.len(), 2);

        // Archives and the list of what stays in 0.8.
        let directory = import_dir(&target);
        for (archive, original) in [
            ("v08-history.json", "history.json"),
            ("v08-download-history.json", "download-history.json"),
            ("v08-browser-settings.json", "browser-settings.json"),
            ("v08-extensions.json", "extensions.json"),
        ] {
            assert_eq!(
                fs::read(directory.join(archive)).unwrap(),
                fs::read(source.join(original)).unwrap()
            );
            assert!(state.archives.iter().any(|name| name == archive));
        }
        let not_migrated = &state.not_migrated;
        assert!(not_migrated.download_history_archived);
        assert_eq!(
            not_migrated.search_engine,
            Some(SearchEngineNote {
                id: "naver".into(),
                name: "네이버".into()
            })
        );
        let names: Vec<&str> = not_migrated
            .extensions
            .iter()
            .map(|extension| extension.name.as_str())
            .collect();
        assert_eq!(names, ["데모 확장", "gone-extension"]);
        assert!(not_migrated.extensions[0].path.ends_with("unpacked-demo"));

        // Nothing temporary is left behind.
        let mut left: Vec<String> = fs::read_dir(&directory)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "pending.json",
                "state.json",
                "v08-browser-settings.json",
                "v08-download-history.json",
                "v08-extensions.json",
                "v08-history.json"
            ]
        );
    }

    #[test]
    fn staging_happens_only_once() {
        let (root, source, target) = fixture();
        let first = staged(stage(&source, &target).unwrap());
        let before = tree(&target);
        // Not even another source is looked at.
        let other = root.dir("other-profile");
        make_profile(&other);
        for source in [&source, &other, &root.0.join("missing")] {
            assert_eq!(
                stage(source, &target).unwrap(),
                StageOutcome::Existing(first.clone())
            );
        }
        assert_eq!(tree(&target), before);

        // Also after the job was claimed and finished.
        let Claim::Job { token, .. } = claim(&target).unwrap() else {
            panic!("no job");
        };
        finish(&target, &token, &ImportResult::default()).unwrap();
        let outcome = stage(&source, &target).unwrap();
        assert_eq!(outcome.state().status, Status::Done);
        assert!(matches!(outcome, StageOutcome::Existing(_)));
        assert!(!pending_path(&target).exists());

        // A damaged state file is not replaced either.
        fs::write(state_path(&target), b"{ broken").unwrap();
        assert!(matches!(
            stage(&source, &target),
            Err(ImportError::State(_))
        ));
        assert_eq!(fs::read(state_path(&target)).unwrap(), b"{ broken");
    }

    #[test]
    fn bad_source_locations_are_refused_and_recorded() {
        let (root, source, _) = fixture();
        let file = root.0.join("a-file");
        fs::write(&file, "x").unwrap();
        let inside = source.join("nested-cef");
        fs::create_dir_all(&inside).unwrap();
        let outer = root.dir("outer");
        let inner_source = outer.join("old");
        fs::create_dir_all(&inner_source).unwrap();
        let before = tree(&source);

        let cases: [(PathBuf, PathBuf); 5] = [
            (root.0.join("missing"), root.dir("q1")),
            (file, root.dir("q2")),
            (root.dir("q3"), root.dir("q3")),
            // The new profile inside the old one, and the other way round.
            (source.clone(), inside.clone()),
            (inner_source, outer.clone()),
        ];
        for (from, to) in cases {
            let state = refused(stage(&from, &to).unwrap());
            assert_eq!(state.status, Status::Failed, "{}", from.display());
            assert!(state.reason.as_deref().is_some_and(|text| !text.is_empty()));
            assert_eq!(json(&state_path(&to))["status"], "failed");
            assert!(!pending_path(&to).exists());
            assert!(!to.join("naru").join("ai").exists());
            // Recorded: a later start does not try again, and there is no job.
            assert!(matches!(
                stage(&source, &to).unwrap(),
                StageOutcome::Existing(_)
            ));
            let reply = http_get(&to, false);
            assert_eq!(reply.status, 200);
            let body: Value = serde_json::from_str(&reply.body).unwrap();
            assert_eq!(body["status"], "failed");
            assert!(body.get("job").is_none());
        }
        // The source only got the refused nested profile's own state file.
        let mut after = tree(&source);
        after.retain(|name, _| name == "nested-cef/" || !name.starts_with("nested-cef/"));
        assert_eq!(after, before);

        // A target that is not a folder cannot even record the refusal.
        let not_a_folder = root.0.join("q-file");
        fs::write(&not_a_folder, "x").unwrap();
        assert!(matches!(
            stage(&source, &not_a_folder),
            Err(ImportError::Target(_))
        ));
        assert!(matches!(
            stage(&source, &root.0.join("q-missing")),
            Err(ImportError::Target(_))
        ));
    }

    /// Junctions need NTFS. The working drive is exFAT, so the test also
    /// tries `NARU_TEST_LINK_DIR` and says so when no folder can hold one.
    #[cfg(windows)]
    fn junction_root() -> Option<TestDir> {
        let mut roots = vec![std::env::temp_dir()];
        roots.extend(std::env::var_os("NARU_TEST_LINK_DIR").map(PathBuf::from));
        for root in roots {
            let directory = TestDir::under(&root);
            let target = directory.dir("probe-target");
            let link = directory.0.join("probe-link");
            if junction(&link, &target) {
                fs::remove_dir(&link).unwrap();
                return Some(directory);
            }
        }
        None
    }

    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) -> bool {
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|output| output.status.success())
            && fs::symlink_metadata(link).is_ok_and(|metadata| is_link(&metadata))
    }

    #[test]
    #[cfg(windows)]
    fn links_are_refused() {
        let Some(root) = junction_root() else {
            eprintln!(
                "links_are_refused SKIPPED: no folder supports junctions; \
                 set NARU_TEST_LINK_DIR to an NTFS folder"
            );
            return;
        };
        eprintln!("links_are_refused: junctions under {}", root.0.display());
        let source = root.dir("profile");
        make_profile(&source);
        let before = tree(&source);
        // Every junction is removed again (only the link, never its target)
        // before the test folder is deleted.
        let mut links = Vec::new();
        let mut link = |link: PathBuf, target: &Path| {
            assert!(junction(&link, target), "{}", link.display());
            links.push(link);
        };

        // The profile path itself is a junction.
        let profile_link = root.0.join("profile-link");
        link(profile_link.clone(), &source);
        let target = root.dir("q-link");
        let state = refused(stage(&profile_link, &target).unwrap());
        assert!(state.reason.unwrap().contains("링크"));
        assert!(!target.join("naru").join("ai").exists());

        // Another name for the new profile is still the same folder.
        let target = root.dir("q-alias");
        let alias = root.0.join("root-link");
        link(alias.clone(), &root.0);
        let state = refused(stage(&alias.join("q-alias"), &target).unwrap());
        assert!(state.reason.unwrap().contains("같은 폴더"));

        // Linked folders inside the profile are not followed.
        let outside = root.dir("outside-ai");
        fs::copy(
            source.join("ai").join("workspace.json"),
            outside.join("workspace.json"),
        )
        .unwrap();
        let linked = root.dir("profile-linked-ai");
        make_profile(&linked);
        fs::remove_dir_all(linked.join("ai")).unwrap();
        link(linked.join("ai"), &outside);
        let target = root.dir("q-linked-ai");
        let state = staged(stage(&linked, &target).unwrap());
        assert_eq!(state.ai, AiReport::default());
        assert!(state
            .warnings
            .iter()
            .any(|warning| warning.contains("링크")));
        assert!(!target.join("naru").join("ai").exists());
        assert_eq!(state.staged.tabs, 5);

        // A linked `naru` folder in the target is not written through.
        let target = root.dir("q-linked-naru");
        link(target.join("naru"), &outside);
        assert!(matches!(
            stage(&source, &target),
            Err(ImportError::Target(_))
        ));
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);

        assert_eq!(tree(&source), before);
        for link in links {
            fs::remove_dir(link).unwrap();
        }
    }

    #[test]
    fn existing_target_files_are_kept() {
        let (_root, source, target) = fixture();
        let ai = target.join("naru").join("ai");
        let mut mine = Workspace::default();
        mine.create_conversation(None, "claude-code", "sonnet")
            .unwrap();
        crate::ai_workspace::save(&target.join("naru"), &mine).unwrap();
        fs::create_dir_all(ai.join("openai")).unwrap();
        fs::write(ai.join("openai").join("account.dpapi"), b"target account").unwrap();
        fs::create_dir_all(ai.join("runs")).unwrap();
        fs::write(ai.join("runs").join(RUN_FILE), b"target run").unwrap();
        let mut expected = tree(&ai);

        let state = staged(stage(&source, &target).unwrap());
        assert_eq!(
            state.ai,
            AiReport {
                workspace: CopyOutcome::Exists,
                conversations: 0,
                projects: 0,
                openai_account: CopyOutcome::Exists,
                claude_credentials: CopyOutcome::Copied,
                runs_copied: 0,
                runs_skipped: 1,
            }
        );
        assert_eq!(
            crate::ai_workspace::load(&target.join("naru")).unwrap(),
            mine
        );
        assert_eq!(
            fs::read(ai.join("openai").join("account.dpapi")).unwrap(),
            b"target account"
        );
        assert_eq!(
            fs::read(ai.join("runs").join(RUN_FILE)).unwrap(),
            b"target run"
        );
        assert!(ai.join("claude").join("credentials.dpapi").exists());
        let credentials = "claude/credentials.dpapi";
        expected.insert("claude/".into(), String::new());
        expected.insert(
            credentials.into(),
            tree(&source.join("ai"))[credentials].clone(),
        );
        assert_eq!(tree(&ai), expected);
    }

    #[test]
    fn staging_can_copy_a_split_source_as_a_portable_workspace() {
        let (_root, source, target) = fixture();
        let workspace = crate::ai_workspace::load(&source).unwrap();
        crate::ai_workspace::save(&source, &workspace).unwrap();
        let before = tree(&source);
        let portable = crate::ai_workspace::read_stored(&source).unwrap().unwrap();

        let state = staged(stage(&source, &target).unwrap());
        let data = target.join(DATA_DIR_NAME);
        assert_eq!(state.ai.workspace, CopyOutcome::Copied);
        assert_eq!(
            state.ai.conversations as usize,
            workspace.conversations.len()
        );
        assert_eq!(fs::read(data.join("ai/workspace.json")).unwrap(), portable);
        assert_eq!(crate::ai_workspace::load(&data).unwrap(), workspace);
        assert_eq!(tree(&source), before);
    }

    #[test]
    fn limits_keep_the_first_tabs_and_bookmarks_and_the_newest_visits() {
        let (_root, source, target) = fixture();
        let limits = Limits {
            tabs: 3,
            bookmarks: 2,
            history: 5,
            job_bytes: MAX_JOB_BYTES,
        };
        let state = staged(stage_with(&source, &target, limits).unwrap());
        assert_eq!(state.staged, counts(3, 1, 2, 5));
        assert_eq!(state.skipped, skipped(4, 3, 3));
        let job = json(&pending_path(&target));
        assert_eq!(job["tabs"][2]["url"], "https://a.example/2");
        // The active tab was cut off.
        assert_eq!(job["active_index"], Value::Null);
        assert_eq!(job["groups"].as_array().unwrap().len(), 1);
        assert_eq!(job["history"][0]["url"], "https://visit.example/4");
        assert_eq!(job["history"][4]["url"], "https://visit.example/8");
    }

    #[test]
    fn the_job_is_cut_at_its_size_limit() {
        let (_root, source, target) = fixture();
        // Room for the tabs, the groups, the bookmarks and a few visits.
        let limits = Limits {
            job_bytes: JOB_OVERHEAD_BYTES + 900,
            ..CONTRACT_LIMITS
        };
        let state = staged(stage_with(&source, &target, limits).unwrap());
        let bytes = fs::read(pending_path(&target)).unwrap();
        assert!(bytes.len() <= limits.job_bytes, "{}", bytes.len());
        assert_eq!(state.staged.tabs, 5);
        assert_eq!(state.staged.bookmarks, 3);
        let kept = state.staged.history;
        assert!(kept > 0 && kept < 8, "{:?}", state.staged);
        assert_eq!(state.skipped.history, 8 - kept);
        // The newest visits survive.
        let job = json(&pending_path(&target));
        assert_eq!(
            urls(&job["history"]).last(),
            Some(&"https://visit.example/8")
        );

        // Contract limit: thousands of long bookmarks never exceed 1 MiB.
        let mut job = Job {
            version: 1,
            tabs: Vec::new(),
            groups: Vec::new(),
            active_index: None,
            bookmarks: (0..5_000)
                .map(|index| JobBookmark {
                    title: "가".repeat(200),
                    url: format!("https://example.com/{index}/{}", "x".repeat(300)),
                })
                .collect(),
            history: (0..4_096)
                .map(|index| JobVisit {
                    url: format!("https://h.example/{index}"),
                })
                .collect(),
        };
        fit_job(&mut job, MAX_JOB_BYTES);
        assert!(serde_json::to_vec(&job).unwrap().len() <= MAX_JOB_BYTES);
        assert!(!job.bookmarks.is_empty() && job.bookmarks.len() < 5_000);

        // Groups whose tabs were all cut are dropped.
        let tab = |group_id| JobTab {
            url: "https://t.example/".into(),
            title: "t".into(),
            pinned: false,
            group_id,
        };
        let group = |id| JobGroup {
            id,
            title: format!("g{id}"),
            color: GroupColor::Grey,
            collapsed: false,
        };
        let mut job = Job {
            version: 1,
            tabs: vec![tab(Some(2)), tab(Some(1)), tab(Some(3))],
            groups: vec![group(1), group(2), group(3)],
            active_index: Some(2),
            bookmarks: Vec::new(),
            history: Vec::new(),
        };
        let two_tabs = JOB_OVERHEAD_BYTES
            + job.groups.iter().map(json_len).sum::<usize>()
            + 2 * json_len(&job.tabs[0]);
        fit_job(&mut job, two_tabs);
        assert_eq!(job.tabs.len(), 2);
        let ids: Vec<u64> = job.groups.iter().map(|group| group.id).collect();
        assert_eq!(ids, [1, 2]);
        assert_eq!(job.active_index, None);
    }

    #[test]
    fn unreadable_source_files_become_warnings() {
        let (root, source, target) = fixture();
        fs::write(source.join("session.json"), b"{ broken").unwrap();
        fs::write(source.join("history.json"), br#"{"version":9,"visits":[]}"#).unwrap();
        fs::write(
            source.join("ai").join("workspace.json"),
            br#"{"version":2,"projects":"x"}"#,
        )
        .unwrap();
        fs::write(source.join("extensions.json"), b"[]").unwrap();
        let before = tree(&source);
        let state = staged(stage(&source, &target).unwrap());
        assert_eq!(tree(&source), before);
        assert_eq!(state.staged, Counts::default());
        assert_eq!(state.ai.workspace, CopyOutcome::Invalid);
        assert_eq!(state.ai.openai_account, CopyOutcome::Copied);
        assert_eq!(state.warnings.len(), 4, "{:?}", state.warnings);
        let ai = target.join("naru").join("ai");
        assert!(!ai.join("workspace.json").exists());
        // The originals are still archived for the user.
        assert!(import_dir(&target).join("v08-history.json").exists());
        let job = json(&pending_path(&target));
        assert_eq!(job["tabs"], serde_json::json!([]));

        // An empty folder is a valid, empty import.
        let empty = root.dir("empty-profile");
        let target = root.dir("q-empty");
        let state = staged(stage(&empty, &target).unwrap());
        assert_eq!(state.staged, Counts::default());
        assert_eq!(state.not_migrated.search_engine.unwrap().id, "duckduckgo");
        assert!(state.not_migrated.extensions.is_empty());
        assert!(!state.not_migrated.download_history_archived);
        assert_eq!(fs::read_dir(&empty).unwrap().count(), 0);
    }

    #[test]
    fn the_job_is_claimed_once_and_finished_by_its_token() {
        let (_root, source, target) = fixture();
        assert!(matches!(claim(&target).unwrap(), Claim::Other(None)));
        assert!(matches!(
            finish(&target, "x", &ImportResult::default()),
            Err(FinishError::NotClaimed(None))
        ));
        stage(&source, &target).unwrap();
        assert!(matches!(
            finish(&target, "x", &ImportResult::default()),
            Err(FinishError::NotClaimed(Some(Status::Staged)))
        ));
        assert_eq!(summary(&target).unwrap().unwrap().status, Status::Staged);

        let Claim::Job { token, job, state } = claim(&target).unwrap() else {
            panic!("no job");
        };
        assert_eq!(state.status, Status::Claimed);
        assert_eq!(job, json(&pending_path(&target)));
        assert_eq!(json(&state_path(&target))["token"], token.as_str());
        assert!(state.summary().get("token").is_none());

        // A second claim gets nothing, and no new token.
        let Claim::Other(Some(again)) = claim(&target).unwrap() else {
            panic!("the job was handed out twice");
        };
        assert_eq!(again.status, Status::Claimed);
        assert_eq!(again.token.as_deref(), Some(token.as_str()));

        for wrong in ["", "nope", &token[1..]] {
            assert!(matches!(
                finish(&target, wrong, &ImportResult::default()),
                Err(FinishError::TokenMismatch)
            ));
        }
        assert!(pending_path(&target).exists());

        let result = ImportResult {
            created: counts(5, 2, 3, 8),
            errors: (0..30)
                .map(|index| format!("오류 {index} {}", "x".repeat(500)))
                .collect(),
        };
        let done = finish(&target, &token, &result).unwrap();
        assert_eq!(done.status, Status::DoneWithErrors);
        assert_eq!(done.created, Some(result.created));
        assert_eq!(done.errors.len(), MAX_RESULT_ERRORS);
        assert!(done
            .errors
            .iter()
            .all(|error| error.chars().count() <= MAX_ERROR_CHARS));
        assert!(done.token.is_none() && done.finished_at_ms.is_some());
        assert!(!pending_path(&target).exists());
        assert!(json(&state_path(&target)).get("token").is_none());

        assert!(matches!(
            finish(&target, &token, &result),
            Err(FinishError::NotClaimed(Some(Status::DoneWithErrors)))
        ));
        assert!(matches!(claim(&target).unwrap(), Claim::Other(Some(_))));
    }

    #[test]
    fn a_staged_import_without_its_job_fails_instead_of_staying_claimable() {
        let (_root, source, target) = fixture();
        stage(&source, &target).unwrap();
        fs::remove_file(pending_path(&target)).unwrap();
        let Claim::Other(Some(state)) = claim(&target).unwrap() else {
            panic!("a job without a file");
        };
        assert_eq!(state.status, Status::Failed);
        assert_eq!(summary(&target).unwrap().unwrap().status, Status::Failed);
    }

    #[test]
    fn host_api_answers() {
        let (_root, source, target) = fixture();
        let body = |reply: &HttpReply| serde_json::from_str::<Value>(&reply.body).unwrap();

        for peek in [true, false] {
            let reply = http_get(&target, peek);
            assert_eq!(reply.status, 200);
            assert_eq!(
                body(&reply),
                serde_json::json!({"ok": true, "status": "none", "summary": null})
            );
        }
        stage(&source, &target).unwrap();

        // Peeking never takes the job.
        for _ in 0..2 {
            let peeked = body(&http_get(&target, true));
            assert_eq!(peeked["status"], "staged");
            assert!(peeked.get("job").is_none() && peeked.get("token").is_none());
            assert_eq!(peeked["summary"]["staged"]["tabs"], 5);
            assert_eq!(peeked["summary"]["ai"]["conversations"], 2);
            assert_eq!(
                peeked["summary"]["not_migrated"]["search_engine"]["id"],
                "naver"
            );
            assert!(peeked["summary"]["staged_at_ms"].as_u64().unwrap() > 0);
        }

        let first = body(&http_get(&target, false));
        assert_eq!(first["status"], "staged");
        assert_eq!(first["job"]["tabs"].as_array().unwrap().len(), 5);
        assert_eq!(first["summary"]["status"], "claimed");
        assert!(first["summary"].get("token").is_none());
        let token = first["token"].as_str().unwrap().to_string();
        assert_eq!(token.len(), 32);

        for peek in [false, true] {
            let second = body(&http_get(&target, peek));
            assert_eq!(second["status"], "claimed");
            assert!(second.get("job").is_none() && second.get("token").is_none());
            assert!(!second.to_string().contains(&token));
        }

        for bad in [
            &b"not json"[..],
            b"{}",
            br#"{"token":5}"#,
            br#"{"token":"x","errors":"no"}"#,
        ] {
            let reply = http_result(&target, bad);
            assert_eq!(reply.status, 400);
            assert_eq!(
                body(&reply),
                serde_json::json!({"ok": false, "error": "bad_result"})
            );
        }
        let reply = http_result(&target, br#"{"token":"wrong"}"#);
        assert_eq!(reply.status, 409);
        assert_eq!(body(&reply)["error"], "token_mismatch");
        assert_eq!(body(&http_get(&target, true))["status"], "claimed");

        let result = serde_json::json!({
            "token": token,
            "created": {"tabs": 5, "groups": 2, "bookmarks": 3, "history": 8},
            "errors": []
        });
        let reply = http_result(&target, result.to_string().as_bytes());
        assert_eq!(reply.status, 200);
        let done = body(&reply);
        assert_eq!(done["ok"], true);
        assert_eq!(done["status"], "done");
        assert_eq!(done["summary"]["created"]["history"], 8);
        assert!(done["summary"]["finished_at_ms"].as_u64().is_some());

        let reply = http_result(&target, result.to_string().as_bytes());
        assert_eq!(reply.status, 409);
        assert_eq!(
            body(&reply),
            serde_json::json!({"ok": false, "error": "not_claimed", "status": "done"})
        );
        assert_eq!(body(&http_get(&target, false))["status"], "done");

        // Errors of the extension: strings or anything else.
        let (_other_root, source, target) = fixture();
        stage(&source, &target).unwrap();
        let claimed = body(&http_get(&target, false));
        let result = serde_json::json!({
            "token": claimed["token"],
            "errors": ["탭 실패", {"code": 3}]
        });
        let done = body(&http_result(&target, result.to_string().as_bytes()));
        assert_eq!(done["status"], "done_with_errors");
        assert_eq!(
            done["summary"]["errors"],
            serde_json::json!(["탭 실패", "{\"code\":3}"])
        );
        assert_eq!(done["summary"]["created"]["tabs"], 0);

        fs::write(state_path(&target), b"{ broken").unwrap();
        assert_eq!(http_get(&target, true).status, 500);
        assert_eq!(http_get(&target, false).status, 500);
        assert_eq!(http_result(&target, br#"{"token":"x"}"#).status, 500);
    }
}
