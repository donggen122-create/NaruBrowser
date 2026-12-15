//! The profiles of one Naru installation: the default profile (the folder of
//! `--profile=<dir>` the start script passes) and the named profiles the user
//! creates on the built-in profile page (`profiles.html`, CEF host).
//!
//! Layout, derived from the profile folder alone (no registry, no search):
//!
//! ```text
//! <parent>/<default>/                 the default profile; never written here
//! <parent>/<default>.profiles/        family membership and preferences
//!     profiles.json                   {"version":1,"profiles":[{"id","name","created_ms"}]}
//!     developer-settings.json         CLI choice and last ordinary browser activation
//!     profiles.lock                   held (file lock) while the list is read or written
//!     p<14 hex digits>/               one named profile: its own `--profile` folder
//! ```
//!
//! The family folder is a sibling of the default profile, never inside it: the
//! profile folder is CEF's root cache path. A running named profile finds its
//! family because its folder is `<x>.profiles/<id>` and the list there names
//! `<id>`; anything else is a default profile with a family of its own.
//!
//! A profile is chosen by its id, which never changes and is never derived
//! from the name; the page never sees a path. Only folders listed in
//! `profiles.json` (and the default) can be opened, and the family folder and
//! the named profile folders must be plain folders, not links or junctions.
//!
//! Windows opens: `profiles.json` may also hold `"windows_open":"<id>"`, the
//! one profile of this installation that links and documents handed over by
//! Windows (`naru-open.exe`) open in. It is a bare id (no address, file name
//! or path), absent when the MSI default profile is meant, and is read by
//! `windows_open_profile`, which never makes a folder or file and falls back
//! to the default profile whenever anything is missing, damaged, locked or a
//! link. `naru-open.exe` includes this file as a module; keep it free of
//! other crate modules.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The id of the default profile on the page.
pub const DEFAULT_ID: &str = "default";
pub const DEFAULT_NAME: &str = "기본 프로필";
const FAMILY_SUFFIX: &str = ".profiles";
const LIST_FILE: &str = "profiles.json";
const LIST_TEMP: &str = "profiles.json.tmp";
const LOCK_FILE: &str = "profiles.lock";
const LIST_VERSION: u32 = 1;
pub const MAX_PROFILES: usize = 20;
pub const MAX_NAME_CHARS: usize = 40;
const MAX_LIST_BYTES: u64 = 64 * 1024;
pub const MAX_REQUEST_BYTES: usize = 1_024;
// Several windows can save at once on a slow disk. Waiting is bounded on the profile worker.
const LOCK_WAIT: Duration = Duration::from_secs(15);
// An operating-system open must not hang behind a writer: a short wait, then the default profile.
const OPEN_LOCK_WAIT: Duration = Duration::from_millis(750);

const UNAVAILABLE: &str = "이 프로필 폴더에서는 프로필을 관리할 수 없습니다.";
const NOT_LISTED: &str = "지금 프로필이 나루 프로필 목록에 없습니다.";
const BAD_LIST: &str = "프로필 목록 파일을 읽을 수 없습니다. 목록 파일을 고치기 전에는 프로필을 만들거나 열 수 없습니다.";
const BAD_FOLDER: &str = "프로필 폴더가 일반 폴더가 아닙니다(링크 또는 파일).";
const BUSY: &str = "다른 나루 창이 프로필 목록을 쓰는 중입니다. 잠시 뒤 다시 시도해 주세요.";
const NOT_FOUND: &str = "프로필을 찾을 수 없습니다.";
const WINDOWS_OPEN_UNAVAILABLE: &str = "이 프로필 가족은 Windows가 링크를 여는 나루 설치의 기본 프로필 가족이 아니어서 설정할 수 없습니다.";

/// Where the profiles of the running profile's family are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Family {
    root: PathBuf,
    default_dir: PathBuf,
    /// The id of the running profile; `None` for the default profile.
    current: Option<String>,
}

impl Family {
    /// The family of the profile in `profile_dir` (absolute, as `--profile`
    /// resolved it). Nothing on disk is read or made.
    pub fn of(profile_dir: &Path) -> Result<Self, String> {
        let name = profile_dir.file_name().and_then(|name| name.to_str()).ok_or(UNAVAILABLE)?;
        let parent = profile_dir.parent().ok_or(UNAVAILABLE)?;
        let stem = parent
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(FAMILY_SUFFIX))
            .filter(|stem| !stem.is_empty());
        if let (Some(stem), true) = (stem, valid_id(name)) {
            let grand = parent.parent().ok_or(UNAVAILABLE)?;
            return Ok(Self {
                root: parent.to_path_buf(),
                default_dir: grand.join(stem),
                current: Some(name.to_owned()),
            });
        }
        Ok(Self {
            root: parent.join(format!("{name}{FAMILY_SUFFIX}")),
            default_dir: profile_dir.to_path_buf(),
            current: None,
        })
    }

    /// Names and IDs visible to a read-only client configured for this family.
    pub fn listed_profiles(&self) -> Result<Vec<Value>, String> {
        let list = snapshot(self, RequestSource::Cli)?;
        Ok(profiles(Some(self.current_id()), &list))
    }

    /// Resolve a listed ID without launching or creating a profile. Omitting
    /// the ID uses the profile selected when the client started.
    pub fn member_for_read(&self, requested: Option<&str>) -> Result<(String, PathBuf), String> {
        let list = snapshot(self, RequestSource::Cli)?;
        let id = requested.unwrap_or_else(|| self.current_id());
        let folder = target(self, &list, id, true)?;
        if !plain_dir(&folder)? && id != DEFAULT_ID {
            return Err(NOT_FOUND.into());
        }
        Ok((id.to_owned(), folder))
    }

    fn current_id(&self) -> &str {
        self.current.as_deref().unwrap_or(DEFAULT_ID)
    }

    pub fn developer_settings(&self) -> Result<DeveloperSettings, String> {
        self.with_developer_settings(|settings, _| settings)
    }

    fn with_developer_settings<T>(&self, read: impl FnOnce(DeveloperSettings, &List) -> T) -> Result<T, String> {
        let Some((reader, members)) = locked_list(self, read_lock)? else {
            return Ok(read(DeveloperSettings::default(), &List::empty()));
        };
        if reader.is_none() {
            if plain_file_or_missing(&self.root.join(LIST_FILE))?.is_some()
                || plain_file_or_missing(&self.root.join(DEVELOPER_FILE))?.is_some()
            {
                return Err(BAD_LIST.into());
            }
            return Ok(read(DeveloperSettings::default(), &List::empty()));
        }
        Ok(read(read_developer(&self.root)?, &members))
    }

    /// Read-only CLI fallback after command-line overrides. Only Ok(None)
    /// (last_used with no recorded activation) permits the first-use default.
    /// Ok(Some) names a registered member with an existing plain directory.
    pub fn default_cli_member(&self) -> Result<Option<(String, PathBuf)>, DefaultCliMemberError> {
        self.with_developer_settings(|settings, list| self.resolve_cli_member(&settings, list))
            .map_err(DefaultCliMemberError::InvalidFamily)?
    }

    /// The settings page displays the choice, availability and list from one family lock.
    pub fn developer_profile_options(&self) -> Result<DeveloperProfileOptions, String> {
        self.with_developer_settings(|settings, list| {
            let mut profiles = profiles(Some(self.current_id()), list);
            profiles.retain(|profile| {
                profile["id"]
                    .as_str()
                    .is_some_and(|id| self.existing_member_dir(list, id).is_ok())
            });
            let default_profile_available = Self::selected_cli_id(&settings).is_some_and(|id| {
                profiles.iter().any(|profile| profile["id"].as_str() == Some(id))
            });
            DeveloperProfileOptions {
                settings,
                profiles,
                default_profile_available,
            }
        })
    }

    fn selected_cli_id(settings: &DeveloperSettings) -> Option<&str> {
        if settings.default_cli_profile == "last_used" {
            settings.last_used.as_ref().map(|recent| recent.id.as_str())
        } else {
            Some(&settings.default_cli_profile)
        }
    }

    fn resolve_cli_member(&self, settings: &DeveloperSettings, list: &List) -> Result<Option<(String, PathBuf)>, DefaultCliMemberError> {
        let Some(id) = Self::selected_cli_id(settings) else { return Ok(None) };
        self.existing_member_dir(list, id).map(|dir| Some((id.to_owned(), dir)))
    }

    fn existing_member_dir(&self, list: &List, id: &str) -> Result<PathBuf, DefaultCliMemberError> {
        let dir = if id == DEFAULT_ID {
            self.default_dir.clone()
        } else if valid_id(id) && list.get(id).is_some() {
            self.root.join(id)
        } else {
            return Err(DefaultCliMemberError::InvalidFamily(NOT_LISTED.into()));
        };
        if !plain_dir(&dir).map_err(DefaultCliMemberError::InvalidFamily)? {
            return Err(DefaultCliMemberError::MissingDirectory(id.into()));
        }
        Ok(dir)
    }

    /// Called by the ordinary browser window's activation event. Use the event
    /// time so a delayed disk worker cannot replace a later profile's activation.
    pub fn record_browser_activation(&self, activated_at: SystemTime) -> Result<(), String> {
        self.ensure_family_root()?;
        let (_writer, members) = locked_list(self, lock)?.ok_or(UNAVAILABLE)?;
        let id = self.current_id();
        self.existing_member_dir(&members, id)?;
        let mut settings = read_developer(&self.root)?;
        if settings.last_used.as_ref().is_some_and(|last| {
            last.activated_at > activated_at && last.activated_at <= SystemTime::now()
        }) {
            return Ok(());
        }
        settings.last_used = Some(BrowserActivation { id: id.into(), activated_at });
        write_family_file(&self.root, DEVELOPER_FILE, &settings)
    }

    fn ensure_family_root(&self) -> Result<(), String> {
        if !plain_dir(&self.root)? {
            if self.current.is_some() { return Err(NOT_LISTED.into()); }
            match fs::create_dir(&self.root) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(())
    }

    pub fn set_developer_setting(&self, patch: DeveloperPatch<'_>) -> Result<DeveloperSettings, String> {
        if !plain_dir(&self.root)? {
            if self.current.is_some() { return Err(NOT_LISTED.into()); }
            if let DeveloperPatch::DefaultCliProfile(id) = patch {
                if !matches!(id, "last_used" | DEFAULT_ID) { return Err(NOT_FOUND.into()); }
            }
        }
        self.ensure_family_root()?;
        let (_guard, list) = locked_list(self, lock)?.ok_or(UNAVAILABLE)?;
        let mut settings = read_developer(&self.root)?;
        match patch {
            DeveloperPatch::DefaultCliProfile(id) => {
                if id != "last_used" {
                    self.existing_member_dir(&list, id)?;
                }
                settings.default_cli_profile = id.to_owned();
            }
            DeveloperPatch::ExternalMcpEnabled(value) => settings.external_mcp_enabled = value,
        }
        write_family_file(&self.root, DEVELOPER_FILE, &settings)?;
        read_developer(&self.root)
    }
}

#[derive(Clone, Copy)]
pub enum DeveloperPatch<'a> { DefaultCliProfile(&'a str), ExternalMcpEnabled(bool) }

#[derive(Debug, PartialEq, Eq)]
pub enum DefaultCliMemberError {
    /// Unreadable/damaged family, unregistered ID or unsafe folder.
    InvalidFamily(String),
    /// A registered target (including the default) no longer has a directory.
    MissingDirectory(String),
}

impl std::fmt::Display for DefaultCliMemberError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidFamily(message) => f.write_str(message),
            Self::MissingDirectory(id) => write!(f, "지정한 프로필의 폴더가 사라졌습니다 ({id})."),
        }
    }
}

impl std::error::Error for DefaultCliMemberError {}

impl From<DefaultCliMemberError> for String {
    fn from(error: DefaultCliMemberError) -> Self { error.to_string() }
}

pub struct DeveloperProfileOptions {
    pub settings: DeveloperSettings,
    pub profiles: Vec<Value>,
    pub default_profile_available: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserActivation {
    id: String,
    activated_at: SystemTime,
}

// An omitted field is a legacy record. An explicitly malformed value,
// including null, must never select the first-use CLI fallback.
fn read_activation<'de, D: Deserializer<'de>>(input: D) -> Result<Option<BrowserActivation>, D::Error> {
    BrowserActivation::deserialize(input).map(Some)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeveloperSettings {
    pub default_cli_profile: String,
    pub external_mcp_enabled: bool,
    #[serde(default, deserialize_with = "read_activation", skip_serializing_if = "Option::is_none")]
    last_used: Option<BrowserActivation>,
}
impl Default for DeveloperSettings {
    fn default() -> Self {
        Self { default_cli_profile: "last_used".into(), external_mcp_enabled: true, last_used: None }
    }
}

const DEVELOPER_FILE: &str = "developer-settings.json";

fn read_developer(root: &Path) -> Result<DeveloperSettings, String> {
    let path = root.join(DEVELOPER_FILE);
    if plain_file_or_missing(&path)?.is_none() { return Ok(DeveloperSettings::default()); }
    let mut bytes = Vec::new();
    File::open(path).and_then(|f| f.take(4097).read_to_end(&mut bytes)).map_err(|e| e.to_string())?;
    if bytes.len() > 4096 { return Err(BAD_LIST.into()); }
    let settings: DeveloperSettings = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if !matches!(settings.default_cli_profile.as_str(), "last_used" | DEFAULT_ID) && !valid_id(&settings.default_cli_profile) {
        return Err(BAD_LIST.into());
    }
    if settings.last_used.as_ref().is_some_and(|recent| recent.id != DEFAULT_ID && !valid_id(&recent.id)) {
        return Err(BAD_LIST.into());
    }
    Ok(settings)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    name: String,
    created_ms: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    version: u32,
    profiles: Vec<Entry>,
    /// The profile Windows links and documents open in; absent = default
    /// profile. Lists written before this field existed have none.
    #[serde(default, deserialize_with = "lenient_id", skip_serializing_if = "Option::is_none")]
    windows_open: Option<String>,
}

/// A damaged preference (any non-string) must not make the whole list
/// unreadable: it reads as an id nothing matches, so the default profile is
/// used and the page offers to choose again.
fn lenient_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Ok(match Option::<Value>::deserialize(deserializer)? {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => Some(id),
        Some(_) => Some(String::new()),
    })
}

impl List {
    fn empty() -> Self {
        Self { version: LIST_VERSION, profiles: Vec::new(), windows_open: None }
    }

    /// The listed named profile the preference points at, if it can be
    /// started: a valid id of this family whose folder is a plain folder.
    /// `None` means the default profile.
    fn windows_open_target(&self, root: &Path) -> Option<&str> {
        let id = self.windows_open.as_deref()?;
        (valid_id(id) && self.get(id).is_some() && matches!(plain_dir(&root.join(id)), Ok(true))).then_some(id)
    }

    fn get(&self, id: &str) -> Option<&Entry> {
        self.profiles.iter().find(|entry| entry.id == id)
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    List {},
    Create { name: String },
    Open { id: String },
    Rename { id: String, name: String },
    /// Windows links and documents open in this profile (`default` clears it).
    SetWindowsOpen { id: String },
    ResetWindowsOpen {},
}

/// `p` and 14 lowercase hex digits: the only shape of a named profile's id
/// (and folder name). No separator, dot or drive letter can pass.
pub fn valid_id(id: &str) -> bool {
    id.len() == 15
        && id.starts_with('p')
        && id[1..].bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The trimmed name, or why it cannot be one.
pub fn clean_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    let invisible = |ch: char| {
        ch.is_control()
            || matches!(ch, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS || name.chars().any(invisible) {
        return Err(format!("프로필 이름은 제어 문자 없이 1~{MAX_NAME_CHARS}자로 적어 주세요."));
    }
    Ok(name.to_owned())
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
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

/// `Ok(true)` for a plain folder, `Ok(false)` when nothing is there.
pub(crate) fn plain_dir(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !is_link(&metadata) && metadata.is_dir() => Ok(true),
        Ok(_) => Err(BAD_FOLDER.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(BAD_FOLDER.into()),
    }
}

/// A file of the family folder that is not there or is a plain file.
pub(crate) fn plain_file_or_missing(path: &Path) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !is_link(&metadata) && metadata.is_file() => Ok(Some(metadata)),
        Ok(_) => Err(BAD_LIST.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(BAD_LIST.into()),
    }
}

/// Exclusive while held, across every Naru process of the family; released
/// when dropped (the handle closes, also when a process ends).
pub(crate) struct ListLock(#[allow(dead_code)] File);

fn lock(root: &Path) -> Result<ListLock, String> {
    lock_file(&root.join(LOCK_FILE))
}

pub(crate) fn lock_file(path: &Path) -> Result<ListLock, String> {
    plain_file_or_missing(path).map_err(|_| BUSY.to_owned())?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|_| BUSY.to_owned())?;
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(ListLock(file)),
            Err(fs::TryLockError::WouldBlock) if started.elapsed() < LOCK_WAIT => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return Err(BUSY.into()),
        }
    }
}

/// The lock for reading on behalf of a command or operating-system open: shared, only
/// on a lock file that already exists (nothing is made), waiting briefly.
fn read_lock(root: &Path) -> Result<Option<File>, String> {
    let path = root.join(LOCK_FILE);
    if plain_file_or_missing(&path)?.is_none() {
        return Ok(None);
    }
    let file = OpenOptions::new().read(true).open(&path).map_err(|_| BUSY.to_owned())?;
    let started = Instant::now();
    loop {
        match file.try_lock_shared() {
            Ok(()) => return Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) if started.elapsed() < OPEN_LOCK_WAIT => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return Err(BUSY.into()),
        }
    }
}

/// The profile folder Windows links and documents open in, for the MSI
/// default profile `default_profile`: the chosen named profile of its family,
/// else `default_profile` itself. Read-only: nothing is created, no path
/// comes from the file (only an id that must be listed and name a plain
/// folder). Anything missing, damaged, locked, a link or unlisted gives the
/// default profile.
pub fn windows_open_profile(default_profile: &Path) -> PathBuf {
    chosen_profile(default_profile).unwrap_or_else(|| default_profile.to_path_buf())
}

fn chosen_profile(default_profile: &Path) -> Option<PathBuf> {
    let family = Family::of(default_profile).ok()?;
    if family.current.is_some() || !plain_dir(&family.root).ok()? {
        return None;
    }
    let _guard = read_lock(&family.root).ok()??;
    let list = read_list(&family.root).ok()?;
    list.windows_open_target(&family.root).map(|id| family.root.join(id))
}

/// `%LOCALAPPDATA%` as the known folder (not the environment variable).
#[cfg(windows)]
pub fn local_app_data() -> Option<PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath, KF_FLAG_DEFAULT},
    };
    // SAFETY: the call returns a NUL-terminated string it allocated, which is
    // copied and then freed exactly once.
    let path = unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None).ok()?;
        if raw.is_null() {
            return None;
        }
        let path = PathBuf::from(OsString::from_wide(raw.as_wide()));
        CoTaskMemFree(Some(raw.0.cast()));
        path
    };
    path.is_absolute().then_some(path)
}

#[cfg(not(windows))]
pub fn local_app_data() -> Option<PathBuf> {
    None
}

/// `%LOCALAPPDATA%\NaruBrowser\Profile`: the default profile of the MSI.
pub fn msi_default_profile(local_app_data: &Path) -> PathBuf {
    local_app_data.join("NaruBrowser").join("Profile")
}

fn same_folder(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => {
            let text = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
            text(a) == text(b)
        }
    }
}

/// The list, checked; an empty one when the file does not exist yet.
fn read_list(root: &Path) -> Result<List, String> {
    let path = root.join(LIST_FILE);
    let Some(metadata) = plain_file_or_missing(&path)? else {
        return Ok(List::empty());
    };
    if metadata.len() > MAX_LIST_BYTES {
        return Err(BAD_LIST.into());
    }
    let mut bytes = Vec::new();
    File::open(&path)
        .and_then(|file| file.take(MAX_LIST_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| BAD_LIST.to_owned())?;
    let list: List = serde_json::from_slice(&bytes).map_err(|_| BAD_LIST.to_owned())?;
    let mut seen: Vec<&Entry> = Vec::new();
    for entry in &list.profiles {
        let fine = valid_id(&entry.id)
            && clean_name(&entry.name).ok().as_deref() == Some(entry.name.as_str())
            && !same_name(&entry.name, DEFAULT_NAME)
            && !seen.iter().any(|other| other.id == entry.id || same_name(&other.name, &entry.name));
        if !fine {
            return Err(BAD_LIST.into());
        }
        seen.push(entry);
    }
    if list.version != LIST_VERSION || list.profiles.len() > MAX_PROFILES {
        return Err(BAD_LIST.into());
    }
    Ok(list)
}

#[cfg(windows)]
fn replace_list_file(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }

    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if source[..source.len() - 1].contains(&0) || target[..target.len() - 1].contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "profiles path contains NUL",
        ));
    }
    // MOVEFILE_REPLACE_EXISTING (0x1) | MOVEFILE_WRITE_THROUGH (0x8)
    if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 0x1 | 0x8) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_list_file(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

/// Written to a unique temporary file next to the list, flushed, then atomically
/// replaced over it using MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH):
/// a reader sees the old list or the new one, never part of one.
fn write_list(root: &Path, list: &List) -> Result<(), String> {
    plain_file_or_missing(&root.join(LIST_TEMP)).map_err(|_| "프로필 목록을 저장하지 못했습니다.".to_owned())?;
    write_family_file(root, LIST_FILE, list)
}

fn write_family_file(root: &Path, name: &str, value: &impl Serialize) -> Result<(), String> {
    const NOT_SAVED: &str = "프로필 목록을 저장하지 못했습니다.";
    let temp = root.join(format!(
        "{name}.tmp-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    plain_file_or_missing(&temp).map_err(|_| NOT_SAVED.to_owned())?;
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| NOT_SAVED.to_owned())?;
    let target = root.join(name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|_| NOT_SAVED.to_owned())?;
    let written = file.write_all(&bytes).and_then(|_| file.sync_all());
    drop(file);
    if let Err(_err) = written.and_then(|_| replace_list_file(&temp, &target)) {
        let _ = fs::remove_file(&temp);
        return Err(NOT_SAVED.to_owned());
    }
    Ok(())
}

/// The list of an existing family folder, read under the lock; also checks
/// that a running named profile is one of its entries.
fn locked_list<G>(family: &Family, acquire: impl FnOnce(&Path) -> Result<G, String>) -> Result<Option<(G, List)>, String> {
    if !plain_dir(&family.root)? {
        return match family.current {
            Some(_) => Err(NOT_LISTED.into()),
            None => Ok(None),
        };
    }
    let guard = acquire(&family.root)?;
    let list = read_list(&family.root)?;
    if let Some(id) = &family.current {
        if list.get(id).is_none() {
            return Err(NOT_LISTED.into());
        }
    }
    Ok(Some((guard, list)))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_millis() as u64)
        .unwrap_or_default()
}

fn create(family: &Family, name: &str, first_msi_run: bool) -> Result<(String, List), String> {
    let name = clean_name(name)?;
    if same_name(&name, DEFAULT_NAME) {
        return Err("같은 이름의 프로필이 이미 있습니다.".into());
    }
    if !plain_dir(&family.root)? {
        if family.current.is_some() {
            return Err(NOT_LISTED.into());
        }
        // An installed CLI may run before the browser has made NaruBrowser
        // under the known folder. For other families the parent must exist.
        // Another process may win the race to make either directory.
        let make_dir = |path: &Path| -> Result<(), String> {
            match fs::create_dir(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                Err(_) => Err("프로필 폴더를 만들지 못했습니다.".into()),
            }
        };
        if first_msi_run {
            make_dir(family.root.parent().ok_or(UNAVAILABLE)?)?;
        }
        make_dir(&family.root)?;
        if !plain_dir(&family.root)? {
            return Err("프로필 폴더를 만들지 못했습니다.".into());
        }
    }
    let (_guard, mut list) = locked_list(family, lock)?.ok_or(UNAVAILABLE)?;
    if list.profiles.iter().any(|entry| same_name(&entry.name, &name)) {
        return Err("같은 이름의 프로필이 이미 있습니다.".into());
    }
    if list.profiles.len() >= MAX_PROFILES {
        return Err(format!("프로필은 {MAX_PROFILES}개까지 만들 수 있습니다."));
    }
    let ms = now_ms() & 0xffff_ffff_ffff;
    // A folder left by an earlier attempt whose list was not saved is never
    // reused: its id is skipped, the folder stays as it is.
    let id = (0u32..=0xff)
        .map(|n| format!("p{ms:012x}{n:02x}"))
        .find(|id| {
            list.get(id).is_none()
                && matches!(fs::symlink_metadata(family.root.join(id)), Err(error) if error.kind() == io::ErrorKind::NotFound)
        })
        .ok_or("잠시 뒤 다시 시도해 주세요.")?;
    let folder = family.root.join(&id);
    fs::create_dir(&folder).map_err(|_| "프로필 폴더를 만들지 못했습니다.".to_owned())?;
    list.profiles.push(Entry { id: id.clone(), name, created_ms: ms });
    if let Err(error) = write_list(&family.root, &list) {
        // Only the empty folder made just now, so no orphan stays behind.
        let _ = fs::remove_dir(&folder);
        return Err(error);
    }
    Ok((id, list))
}

/// Changes only the display label of a listed named profile, under the same
/// lock and atomic list write as `create`. The id, folder and data stay.
fn rename(family: &Family, id: &str, name: &str) -> Result<List, String> {
    let name = clean_name(name)?;
    if id == DEFAULT_ID {
        return Err("기본 프로필의 이름은 바꿀 수 없습니다.".into());
    }
    if !valid_id(id) {
        return Err(NOT_FOUND.into());
    }
    let (_guard, mut list) = locked_list(family, lock)?.ok_or(NOT_FOUND)?;
    let index = list.profiles.iter().position(|entry| entry.id == id).ok_or(NOT_FOUND)?;
    if same_name(&name, DEFAULT_NAME)
        || list.profiles.iter().any(|entry| entry.id != id && same_name(&entry.name, &name))
    {
        return Err("같은 이름의 프로필이 이미 있습니다.".into());
    }
    if list.profiles[index].name != name {
        list.profiles[index].name = name;
        write_list(&family.root, &list)?;
    }
    Ok(list)
}

/// Chooses the profile Windows links and documents open in (`None` = the
/// default profile again), under the same lock and atomic write as `create`.
/// Only a listed profile with a plain folder can be chosen; nothing is made.
fn set_windows_open(family: &Family, id: Option<&str>) -> Result<List, String> {
    if let Some(id) = id {
        if !valid_id(id) {
            return Err(NOT_FOUND.into());
        }
    }
    let Some((_guard, mut list)) = locked_list(family, lock)? else {
        return match id {
            None => Ok(List::empty()),
            Some(_) => Err(NOT_FOUND.into()),
        };
    };
    if let Some(id) = id {
        list.get(id).ok_or(NOT_FOUND)?;
        if !plain_dir(&family.root.join(id))? {
            return Err(NOT_FOUND.into());
        }
    }
    let wanted = id.map(str::to_owned);
    if list.windows_open != wanted {
        list.windows_open = wanted;
        write_list(&family.root, &list)?;
    }
    Ok(list)
}

/// What the page shows of the Windows-open choice: ids and flags only.
/// `state` is `default` (nothing chosen), `chosen` or `fallback` (a choice
/// that cannot be used now, so the default profile opens).
fn windows_open_info(family: &Family, list: &List, applies: bool) -> Value {
    let (state, id) = match (&list.windows_open, list.windows_open_target(&family.root)) {
        (None, _) => ("default", DEFAULT_ID),
        (Some(_), Some(id)) => ("chosen", id),
        (Some(_), None) => ("fallback", DEFAULT_ID),
    };
    json!({ "id": id, "state": state, "applies": applies })
}

/// The folder to start for `id`. The host creates an absent default profile
/// when started from the CLI, as it does from the installer shortcut.
fn target(family: &Family, list: &List, id: &str, allow_new_default: bool) -> Result<PathBuf, String> {
    if id == DEFAULT_ID {
        // The family folder must be the plain sibling it should be, so the
        // default folder named after it is the one this family belongs to.
        if family.current.is_some() && !plain_dir(&family.root)? {
            return Err(NOT_LISTED.into());
        }
        return match fs::metadata(&family.default_dir) {
            Ok(metadata) if metadata.is_dir() => Ok(family.default_dir.clone()),
            Err(error) if allow_new_default && error.kind() == io::ErrorKind::NotFound => Ok(family.default_dir.clone()),
            _ => Err("기본 프로필 폴더를 찾을 수 없습니다.".into()),
        };
    }
    if !valid_id(id) {
        return Err(NOT_FOUND.into());
    }
    list.get(id).ok_or(NOT_FOUND)?;
    let folder = family.root.join(id);
    // A missing folder is made again by the browser when it starts (an empty
    // profile); a link or a file is refused.
    plain_dir(&folder)?;
    Ok(folder)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestSource {
    Page,
    Cli,
}

fn snapshot(family: &Family, source: RequestSource) -> Result<List, String> {
    let list = match source {
        RequestSource::Page => locked_list(family, lock)?.map(|(_, list)| list),
        RequestSource::Cli => locked_list(family, read_lock)?.map(|(_, list)| list),
    };
    Ok(list.unwrap_or_else(List::empty))
}

fn profiles(current: Option<&str>, list: &List) -> Vec<Value> {
    let mut out = vec![json!({
        "id": DEFAULT_ID,
        "name": DEFAULT_NAME,
        "default": true,
        "current": current == Some(DEFAULT_ID),
    })];
    out.extend(list.profiles.iter().map(|entry| {
        json!({
            "id": entry.id,
            "name": entry.name,
            "default": false,
            "current": Some(entry.id.as_str()) == current,
        })
    }));
    out
}

/// One request of the profile page: `{"action":"list"}`,
/// `{"action":"create","name":…}`, `{"action":"rename","id":…,"name":…}` or
/// `{"action":"open","id":…}`. The answer
/// carries ids, names and flags, never a path. `launch` starts the Naru
/// browser on a profile folder (the running binary, fixed arguments); it is
/// called only with the default folder or a listed named folder.
///
/// `{"action":"set_windows_open","id":…}` (`default` clears it) and
/// `{"action":"reset_windows_open"}` store which profile Windows links and
/// documents open in; the answer's `windows_open` holds `id`, `state` and
/// `applies` (false when this family is not the MSI default profile's).
pub fn handle_request(
    profile_dir: &Path,
    body: &[u8],
    launch: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<Value, String> {
    #[cfg(debug_assertions)]
    if std::env::var_os("NARU_TEST_WINDOWS_LINK_FAMILY").as_deref() == Some(std::ffi::OsStr::new("current-profile")) {
        let fixture = Family::of(profile_dir)?.default_dir;
        return handle_request_for(profile_dir, body, launch, Some(&fixture));
    }
    let msi_default = local_app_data().map(|dir| msi_default_profile(&dir));
    handle_request_for(profile_dir, body, launch, msi_default.as_deref())
}

fn handle_request_for(
    profile_dir: &Path,
    body: &[u8],
    launch: impl FnOnce(&Path) -> Result<(), String>,
    msi_default: Option<&Path>,
) -> Result<Value, String> {
    if body.len() > MAX_REQUEST_BYTES {
        return Err("프로필 요청이 너무 큽니다.".into());
    }
    let request: Request =
        serde_json::from_slice(body).map_err(|_| "프로필 요청 형식이 올바르지 않습니다.".to_owned())?;
    execute_request(profile_dir, request, launch, msi_default, RequestSource::Page)
}

/// Runs a CLI command in the selected family. Reads do not create a lock
/// file, and the CLI can launch any listed profile, including `default`.
pub fn handle_cli_request(
    profile_dir: Option<&Path>,
    request: Request,
    launch: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<Value, String> {
    let msi_default = local_app_data().map(|dir| msi_default_profile(&dir));
    let profile_dir = profile_dir
        .or(msi_default.as_deref())
        .ok_or("사용자 로컬 앱 데이터 폴더를 찾지 못했습니다.")?;
    execute_request(profile_dir, request, launch, msi_default.as_deref(), RequestSource::Cli)
}

fn execute_request(
    profile_dir: &Path,
    request: Request,
    launch: impl FnOnce(&Path) -> Result<(), String>,
    msi_default: Option<&Path>,
    source: RequestSource,
) -> Result<Value, String> {
    let family = Family::of(profile_dir)?;
    let applies = msi_default.is_some_and(|msi| same_folder(msi, &family.default_dir));
    let current = (source == RequestSource::Page).then(|| family.current_id());
    let mut reply = json!({ "ok": true });
    // Reply from the snapshot that performed the operation. Once a write or a launch
    // succeeds, contention on another writer must not turn it into a reported failure.
    let list = match request {
        Request::List {} => snapshot(&family, source)?,
        Request::Create { name } => {
            let (id, list) = create(&family, &name, source == RequestSource::Cli && applies)?;
            reply["created"] = json!(id);
            list
        }
        Request::Rename { id, name } => {
            let list = rename(&family, &id, &name)?;
            reply["renamed"] = json!(id);
            list
        }
        Request::SetWindowsOpen { id } => {
            if !applies {
                return Err(WINDOWS_OPEN_UNAVAILABLE.into());
            }
            let list = set_windows_open(&family, (id != DEFAULT_ID).then_some(id.as_str()))?;
            reply["windows_open_saved"] = json!(true);
            list
        }
        Request::ResetWindowsOpen {} => {
            if source == RequestSource::Cli && !applies {
                return Err(WINDOWS_OPEN_UNAVAILABLE.into());
            }
            let list = set_windows_open(&family, None)?;
            reply["windows_open_saved"] = json!(true);
            list
        }
        Request::Open { id } => {
            let list = snapshot(&family, source)?;
            if current == Some(id.as_str()) {
                reply["already_current"] = json!(true);
            } else {
                let folder = target(&family, &list, &id, source == RequestSource::Cli)?;
                launch(&folder)?;
                reply["opened"] = json!(id);
            }
            list
        }
    };
    reply["profiles"] = Value::Array(profiles(current, &list));
    reply["windows_open"] = windows_open_info(&family, &list, applies);
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Barrier,
    };

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            Self::under(&std::env::temp_dir())
        }

        fn under(root: &Path) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = root.join(format!(
                "naru-pf-{}-{}-{}",
                std::process::id(),
                now_ms(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        /// A default profile folder with a marker file that must stay untouched.
        fn default_profile(&self) -> PathBuf {
            let dir = self.0.join("profile-cef");
            fs::create_dir_all(dir.join("Default")).unwrap();
            fs::write(dir.join("Default").join("Preferences"), "{}").unwrap();
            dir
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn call(profile: &Path, body: &str) -> Result<Value, String> {
        handle_request(profile, body.as_bytes(), |_| panic!("no launch expected"))
    }

    fn ids(reply: &Value) -> Vec<(String, String, bool)> {
        reply["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                (
                    entry["id"].as_str().unwrap().to_owned(),
                    entry["name"].as_str().unwrap().to_owned(),
                    entry["current"].as_bool().unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn cli_first_use_and_legacy_settings_have_no_activation() {
        let dir = TestDir::new();
        let family = Family::of(&dir.0.join("Profile")).unwrap();
        assert_eq!(family.default_cli_member(), Ok(None));
        let options = family.developer_profile_options().unwrap();
        assert!(!options.default_profile_available);
        assert!(options.profiles.is_empty());
        assert!(!family.root.exists() && !family.default_dir.exists());

        fs::create_dir(&family.root).unwrap();
        drop(lock(&family.root).unwrap());
        fs::write(family.root.join(DEVELOPER_FILE),
            br#"{"default_cli_profile":"last_used","external_mcp_enabled":false}"#).unwrap();
        assert_eq!(family.default_cli_member(), Ok(None));
        fs::create_dir(&family.default_dir).unwrap();
        family.record_browser_activation(SystemTime::now()).unwrap();
        assert_eq!(family.default_cli_member(), Ok(Some((DEFAULT_ID.into(), family.default_dir.clone()))));
        assert!(!family.developer_settings().unwrap().external_mcp_enabled);
    }

    #[test]
    fn named_activation_survives_reopen_and_out_of_order_writes_and_respects_fixed_choice() {
        let dir = TestDir::new();
        let default = dir.default_profile();
        let family = Family::of(&default).unwrap();
        let (id, _) = create(&family, "Work", false).unwrap();
        let path = family.root.join(&id);
        let named = Family::of(&path).unwrap();
        assert_eq!(named.member_for_read(None).unwrap().1, path);
        assert_eq!(family.default_cli_member(), Ok(None)); // CLI reads do not activate.
        family.set_developer_setting(DeveloperPatch::DefaultCliProfile(DEFAULT_ID)).unwrap();

        let activated_at = SystemTime::now();
        named.record_browser_activation(activated_at).unwrap();
        family.record_browser_activation(activated_at - Duration::from_secs(1)).unwrap();
        let reopened = Family::of(&default).unwrap();
        assert_eq!(reopened.default_cli_member(), Ok(Some((DEFAULT_ID.into(), default.clone()))));
        reopened.set_developer_setting(DeveloperPatch::DefaultCliProfile("last_used")).unwrap();
        assert_eq!(reopened.default_cli_member(), Ok(Some((id, path))));
        assert!(reopened.developer_profile_options().unwrap().default_profile_available);
        assert_eq!(reopened.member_for_read(Some(DEFAULT_ID)).unwrap().1, default);
        reopened.record_browser_activation(SystemTime::now()).unwrap();
        assert_eq!(named.default_cli_member(), Ok(Some((DEFAULT_ID.into(), default))));
    }

    #[test]
    fn cli_reports_stale_directories_for_fixed_and_last_used_without_recreating_them() {
        let dir = TestDir::new();
        let default = dir.default_profile();
        let family = Family::of(&default).unwrap();
        let (id, _) = create(&family, "Work", false).unwrap();
        let path = family.root.join(&id);
        let named = Family::of(&path).unwrap();
        named.record_browser_activation(SystemTime::now()).unwrap();
        family.set_developer_setting(DeveloperPatch::DefaultCliProfile(&id)).unwrap();
        let (unselected_id, _) = create(&family, "Personal", false).unwrap();
        fs::remove_dir(family.root.join(unselected_id)).unwrap();
        let default_option = json!({"id": DEFAULT_ID, "name": DEFAULT_NAME, "default": true, "current": true});
        let options = family.developer_profile_options().unwrap();
        assert!(options.default_profile_available);
        assert_eq!(options.profiles, vec![
            default_option.clone(),
            json!({"id": id, "name": "Work", "default": false, "current": false}),
        ]);
        let named_options = named.developer_profile_options().unwrap();
        assert_eq!(named_options.profiles, vec![
            json!({"id": DEFAULT_ID, "name": DEFAULT_NAME, "default": true, "current": false}),
            json!({"id": id, "name": "Work", "default": false, "current": true}),
        ]);

        fs::remove_dir(&path).unwrap();
        for choice in [id.as_str(), "last_used"] {
            if choice == "last_used" {
                family.set_developer_setting(DeveloperPatch::DefaultCliProfile(choice)).unwrap();
            }
            assert_eq!(family.default_cli_member(), Err(DefaultCliMemberError::MissingDirectory(id.clone())));
            let options = family.developer_profile_options().unwrap();
            assert_eq!(options.settings.default_cli_profile, choice);
            assert!(!options.default_profile_available);
            assert_eq!(options.profiles, vec![default_option.clone()]);
            assert!(named.record_browser_activation(SystemTime::now()).is_err());
            assert!(!path.exists());
        }
        assert!(family.set_developer_setting(DeveloperPatch::DefaultCliProfile(&id)).is_err());
        assert_eq!(family.developer_settings().unwrap().default_cli_profile, "last_used");
        family.set_developer_setting(DeveloperPatch::DefaultCliProfile(DEFAULT_ID)).unwrap();
        fs::rename(&default, dir.0.join("old")).unwrap();
        assert_eq!(family.default_cli_member(), Err(DefaultCliMemberError::MissingDirectory(DEFAULT_ID.into())));
        let options = family.developer_profile_options().unwrap();
        assert_eq!(options.settings.default_cli_profile, DEFAULT_ID);
        assert!(!options.default_profile_available);
        assert!(options.profiles.is_empty());
        assert!(!default.exists());
    }

    #[test]
    fn cli_refuses_unregistered_members_unsafe_directories_and_damaged_records() {
        use DefaultCliMemberError::InvalidFamily;
        let dir = TestDir::new();
        let family = Family::of(&dir.default_profile()).unwrap();
        let (id, _) = create(&family, "Work", false).unwrap();
        let path = family.root.join(&id);
        Family::of(&path).unwrap().record_browser_activation(SystemTime::now()).unwrap();
        fs::remove_dir(&path).unwrap();
        fs::write(&path, b"not a directory").unwrap();
        assert!(matches!(family.default_cli_member(), Err(InvalidFamily(_))));
        let options = family.developer_profile_options().unwrap();
        assert!(!options.default_profile_available);
        assert_eq!(options.profiles, vec![
            json!({"id": DEFAULT_ID, "name": DEFAULT_NAME, "default": true, "current": true}),
        ]);
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        fs::remove_file(family.root.join(LIST_FILE)).unwrap();
        assert!(matches!(family.default_cli_member(), Err(InvalidFamily(_))));
        assert!(!family.developer_profile_options().unwrap().default_profile_available);
        assert!(Family::of(&path).unwrap().record_browser_activation(SystemTime::now()).is_err());
        let prefs = family.root.join(DEVELOPER_FILE);
        for bad in [r#"{"extra":true}"#, r#"{"last_used":null}"#, r#"{"last_used":{"id":"../other"}}"#, "{"] {
            fs::write(&prefs, bad).unwrap();
            assert!(matches!(family.default_cli_member(), Err(InvalidFamily(_))));
            assert!(family.record_browser_activation(SystemTime::now()).is_err());
            assert_eq!(fs::read_to_string(&prefs).unwrap(), bad);
        }
        fs::write(&prefs, "{}").unwrap();
        fs::write(family.root.join(LIST_FILE), b"bad list").unwrap();
        assert!(matches!(family.default_cli_member(), Err(InvalidFamily(_))));
    }

    #[test]
    fn family_layout_is_a_sibling_of_the_default_profile() {
        let default = PathBuf::from(r"D:\naru\profile-cef");
        let family = Family::of(&default).unwrap();
        assert_eq!(family.root, PathBuf::from(r"D:\naru\profile-cef.profiles"));
        assert_eq!(family.default_dir, default);
        assert_eq!(family.current, None);
        assert!(!family.root.starts_with(&default), "never inside the CEF root cache path");

        let named = PathBuf::from(r"D:\naru\profile-cef.profiles\p0123456789abcd");
        let family = Family::of(&named).unwrap();
        assert_eq!(family.root, PathBuf::from(r"D:\naru\profile-cef.profiles"));
        assert_eq!(family.default_dir, default);
        assert_eq!(family.current.as_deref(), Some("p0123456789abcd"));

        // Preview and release keep separate families.
        let preview = Family::of(Path::new(r"D:\naru\profile-preview")).unwrap();
        assert_eq!(preview.root, PathBuf::from(r"D:\naru\profile-preview.profiles"));

        // A folder that only looks similar is a default profile of its own.
        let other = Family::of(Path::new(r"D:\naru\profile-cef.profiles\work")).unwrap();
        assert_eq!(other.current, None);
        assert_eq!(other.root, PathBuf::from(r"D:\naru\profile-cef.profiles\work.profiles"));
        assert!(Family::of(Path::new(r"D:\")).is_err());
    }

    #[test]
    fn ids_and_names_are_bounded() {
        assert!(valid_id("p0123456789abcd"));
        for bad in ["default", "p0123456789ABCD", "p0123456789abc", "p0123456789abcde", "..", r"p\..\..\x", "p01234567/9abcd", "q0123456789abcd"] {
            assert!(!valid_id(bad), "{bad}");
        }
        assert_eq!(clean_name("  업무  ").unwrap(), "업무");
        assert!(clean_name("").is_err());
        assert!(clean_name("a\nb").is_err());
        assert!(clean_name("evil\u{202e}gnp").is_err());
        assert!(clean_name(&"가".repeat(MAX_NAME_CHARS + 1)).is_err());
        assert!(clean_name(&"가".repeat(MAX_NAME_CHARS)).is_ok());
    }

    #[test]
    fn default_profile_lists_itself_without_creating_anything() {
        let dir = TestDir::new();
        let default = dir.default_profile();
        let reply = call(&default, r#"{"action":"list"}"#).unwrap();
        assert_eq!(ids(&reply), vec![(DEFAULT_ID.into(), DEFAULT_NAME.into(), true)]);
        assert!(!dir.0.join("profile-cef.profiles").exists(), "listing makes no folder");
        assert!(!reply.to_string().contains(&*dir.0.to_string_lossy()), "no path in the answer");
    }

    #[test]
    fn create_lists_a_new_named_profile_and_keeps_the_default_intact() {
        let dir = TestDir::new();
        let default = dir.default_profile();
        let reply = call(&default, r#"{"action":"create","name":" 업무 "}"#).unwrap();
        let id = reply["created"].as_str().unwrap().to_owned();
        assert!(valid_id(&id));
        assert_eq!(
            ids(&reply),
            vec![(DEFAULT_ID.into(), DEFAULT_NAME.into(), true), (id.clone(), "업무".into(), false)]
        );
        let root = dir.0.join("profile-cef.profiles");
        assert!(root.join(&id).is_dir());
        assert!(!root.join(LIST_TEMP).exists());
        // The default profile folder holds exactly what it held before.
        let mut names: Vec<_> = fs::read_dir(&default).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, vec![std::ffi::OsString::from("Default")]);
        assert_eq!(fs::read_to_string(default.join("Default").join("Preferences")).unwrap(), "{}");

        // Names are unique (case-insensitive), the default name is reserved.
        for body in [r#"{"action":"create","name":"업무"}"#, r#"{"action":"create","name":"기본 프로필"}"#] {
            assert!(call(&default, body).is_err(), "{body}");
        }
        assert!(call(&default, r#"{"action":"create","name":"A"}"#).is_ok());
        assert!(call(&default, r#"{"action":"create","name":"a"}"#).is_err());
        // Unknown actions and fields are refused.
        assert!(call(&default, r#"{"action":"delete","id":"default"}"#).is_err());
        assert!(call(&default, r#"{"action":"open","id":"default","path":"C:\\"}"#).is_err());
    }

    #[test]
    fn rename_changes_only_the_label_under_the_same_rules_as_create() {
        let dir = TestDir::new();
        let default = dir.default_profile();
        let make = |name: &str| {
            call(&default, &format!(r#"{{"action":"create","name":"{name}"}}"#)).unwrap()["created"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let (a, b) = (make("업무"), make("개인"));
        let root = dir.0.join("profile-cef.profiles");
        fs::write(root.join(&a).join("data.txt"), "keep").unwrap();
        let rename = |from: &Path, id: &str, name: &str| {
            call(from, &format!(r#"{{"action":"rename","id":"{id}","name":"{name}"}}"#))
        };

        let reply = rename(&default, &a, "  회사 ").unwrap();
        assert_eq!(reply["renamed"], a.as_str());
        assert_eq!(
            ids(&reply),
            vec![(DEFAULT_ID.into(), DEFAULT_NAME.into(), true), (a.clone(), "회사".into(), false), (b.clone(), "개인".into(), false)]
        );
        assert_eq!(fs::read_to_string(root.join(&a).join("data.txt")).unwrap(), "keep");
        assert!(!root.join(LIST_TEMP).exists());
        assert!(!reply.to_string().contains(&*dir.0.to_string_lossy()));

        // Same name (also another case) of itself is fine; of another, or the default's, is not.
        assert!(rename(&default, &a, "회사").is_ok());
        assert!(rename(&default, &b, "ABC").is_ok());
        assert!(rename(&default, &b, "abc").is_ok());
        assert!(rename(&default, &a, "ABC").is_err());
        assert!(rename(&default, &a, "기본 프로필").is_err());
        assert!(rename(&default, &a, "").is_err());
        assert!(rename(&default, &a, "a\\nb").is_err());
        // The default profile and unknown or malformed ids are refused.
        for id in [DEFAULT_ID, "p00000000000000", "..", "p0123456789ABCD"] {
            assert!(rename(&default, id, "새").is_err(), "{id}");
        }
        assert!(call(&default, r#"{"action":"rename","id":"x","name":"y","path":"C:\\"}"#).is_err());
        let list = read_list(&root).unwrap();
        assert_eq!(list.get(&a).unwrap().name, "회사");
        assert_eq!(list.get(&b).unwrap().name, "abc");
        assert_eq!(list.profiles.len(), 2);

        // From the renamed profile itself (active named), through its own family.
        let reply = rename(&root.join(&a), &a, "집").unwrap();
        assert_eq!(ids(&reply)[1], (a.clone(), "집".into(), true));
    }

    #[test]
    fn failed_rename_write_keeps_the_old_list() {
        let dir = TestDir::new();
        let default = dir.default_profile();
        let id = call(&default, r#"{"action":"create","name":"업무"}"#).unwrap()["created"]
            .as_str()
            .unwrap()
            .to_owned();
        let root = dir.0.join("profile-cef.profiles");
        let before = fs::read(root.join(LIST_FILE)).unwrap();
        // A folder where the temporary file goes makes the save fail.
        fs::create_dir(root.join(LIST_TEMP)).unwrap();
        let body = format!(r#"{{"action":"rename","id":"{id}","name":"새 이름"}}"#);
        assert!(call(&default, &body).is_err());
        assert_eq!(fs::read(root.join(LIST_FILE)).unwrap(), before);
        fs::remove_dir(root.join(LIST_TEMP)).unwrap();
        assert!(call(&default, &body).is_ok());
    }

    #[test]
    fn a_named_profile_sees_the_same_list_and_can_open_the_default() {
        let dir = TestDir::new();
        let default = dir.default_profile();
        let id = call(&default, r#"{"action":"create","name":"개인"}"#).unwrap()["created"]
            .as_str()
            .unwrap()
            .to_owned();
        let named = dir.0.join("profile-cef.profiles").join(&id);
        let reply = call(&named, r#"{"action":"list"}"#).unwrap();
        assert_eq!(
            ids(&reply),
            vec![(DEFAULT_ID.into(), DEFAULT_NAME.into(), false), (id.clone(), "개인".into(), true)]
        );
        let mut launched = Vec::new();
        let reply = handle_request(&named, br#"{"action":"open","id":"default"}"#, |path| {
            launched.push(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(reply["opened"], "default");
        assert_eq!(launched, vec![default.clone()]);

        // From the default, the named one opens its own folder.
        let mut launched = Vec::new();
        handle_request(&default, format!(r#"{{"action":"open","id":"{id}"}}"#).as_bytes(), |path| {
            launched.push(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(launched, vec![named.clone()]);

        // Opening the running profile starts nothing.
        let reply = call(&named, &format!(r#"{{"action":"open","id":"{id}"}}"#)).unwrap();
        assert_eq!(reply["already_current"], true);
    }

    #[test]
    fn open_refuses_unlisted_ids_and_traversal() {
        let dir = TestDir::new();
        let default = dir.default_profile();
        call(&default, r#"{"action":"create","name":"업무"}"#).unwrap();
        // A folder made by hand in the family folder is not a profile.
        let root = dir.0.join("profile-cef.profiles");
        fs::create_dir(root.join("p00000000000000")).unwrap();
        for id in ["p00000000000000", "..", r"..\\profile-cef", "C:\\\\Windows", "p0123456789abcd", ""] {
            let body = format!(r#"{{"action":"open","id":"{id}"}}"#);
            assert!(call(&default, &body).is_err(), "{id}");
        }
        // A running profile that is not on the list manages nothing.
        let stray = root.join("p00000000000000");
        assert!(call(&stray, r#"{"action":"list"}"#).is_err());
        assert!(call(&stray, r#"{"action":"create","name":"x"}"#).is_err());
    }

    #[test]
    fn failed_launch_changes_nothing_and_can_be_retried() {
        let dir = TestDir::new();
        let default = dir.default_profile();
        let id = call(&default, r#"{"action":"create","name":"업무"}"#).unwrap()["created"]
            .as_str()
            .unwrap()
            .to_owned();
        let before = fs::read(dir.0.join("profile-cef.profiles").join(LIST_FILE)).unwrap();
        let body = format!(r#"{{"action":"open","id":"{id}"}}"#);
        let error = handle_request(&default, body.as_bytes(), |_| Err("launch failed".into())).unwrap_err();
        assert_eq!(error, "launch failed");
        assert_eq!(fs::read(dir.0.join("profile-cef.profiles").join(LIST_FILE)).unwrap(), before);
        assert!(handle_request(&default, body.as_bytes(), |_| Ok(())).is_ok());
    }

    #[test]
    fn a_damaged_list_is_never_overwritten() {
        let dir = TestDir::new();
        let default = dir.default_profile();
        let root = dir.0.join("profile-cef.profiles");
        fs::create_dir(&root).unwrap();
        fs::write(root.join(LIST_FILE), "{not json").unwrap();
        assert!(call(&default, r#"{"action":"list"}"#).is_err());
        assert!(call(&default, r#"{"action":"create","name":"업무"}"#).is_err());
        assert_eq!(fs::read_to_string(root.join(LIST_FILE)).unwrap(), "{not json");
        // A leftover temporary file of an interrupted save does not matter.
        fs::write(root.join(LIST_FILE), r#"{"version":1,"profiles":[]}"#).unwrap();
        fs::write(root.join(LIST_TEMP), "partial").unwrap();
        assert!(call(&default, r#"{"action":"create","name":"업무"}"#).is_ok());
        assert!(read_list(&root).unwrap().profiles.len() == 1);
    }

    #[test]
    fn concurrent_creates_keep_one_entry_per_name() {
        let dir = TestDir::new();
        let default = Arc::new(dir.default_profile());
        let threads = 8;
        let barrier = Arc::new(Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|n| {
                let (default, barrier) = (default.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    // Half of them race for the same name.
                    let name = if n % 2 == 0 { "같은 이름".to_owned() } else { format!("이름 {n}") };
                    call(&default, &format!(r#"{{"action":"create","name":"{name}"}}"#)).is_ok()
                })
            })
            .collect();
        let created = handles.into_iter().map(|h| h.join().unwrap()).filter(|ok| *ok).count();
        let list = read_list(&dir.0.join("profile-cef.profiles")).unwrap();
        assert_eq!(created, list.profiles.len());
        assert_eq!(list.profiles.len(), 1 + threads / 2);
        let mut ids: Vec<_> = list.profiles.iter().map(|e| e.id.clone()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), list.profiles.len());
        for id in ids {
            assert!(dir.0.join("profile-cef.profiles").join(id).is_dir());
        }
    }

    fn call_for(profile: &Path, body: &str, msi: Option<&Path>) -> Result<Value, String> {
        handle_request_for(profile, body.as_bytes(), |_| panic!("no launch expected"), msi)
    }

    /// A default profile with one named profile; returns (default, family root, id).
    fn with_named(dir: &TestDir) -> (PathBuf, PathBuf, String) {
        let default = dir.default_profile();
        let id = call(&default, r#"{"action":"create","name":"업무"}"#).unwrap()["created"]
            .as_str()
            .unwrap()
            .to_owned();
        (default.clone(), dir.0.join("profile-cef.profiles"), id)
    }

    fn set_body(id: &str) -> String {
        format!(r#"{{"action":"set_windows_open","id":"{id}"}}"#)
    }

    #[test]
    fn windows_open_defaults_to_the_msi_profile_without_touching_disk() {
        let dir = TestDir::new();
        let default = dir.default_profile();
        // No family folder: the default profile, and nothing is made.
        assert_eq!(windows_open_profile(&default), default);
        assert!(!dir.0.join("profile-cef.profiles").exists());
        // A family without lock or list file: still the default, still nothing made.
        let root = dir.0.join("profile-cef.profiles");
        fs::create_dir(&root).unwrap();
        assert_eq!(windows_open_profile(&default), default);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        let reply = call_for(&default, r#"{"action":"list"}"#, Some(&default)).unwrap();
        assert_eq!(reply["windows_open"], json!({"id":"default","state":"default","applies":true}));
    }

    #[test]
    fn old_lists_without_the_preference_still_load_and_keep_their_shape() {
        let dir = TestDir::new();
        let (default, root, id) = with_named(&dir);
        let old = format!(r#"{{"version":1,"profiles":[{{"id":"{id}","name":"업무","created_ms":5}}]}}"#);
        fs::write(root.join(LIST_FILE), &old).unwrap();
        let reply = call_for(&default, r#"{"action":"list"}"#, Some(&default)).unwrap();
        assert_eq!(reply["windows_open"]["state"], "default");
        assert_eq!(windows_open_profile(&default), default);
        // A rename rewrites the file; the preference stays absent (not `null`).
        call(&default, &format!(r#"{{"action":"rename","id":"{id}","name":"새"}}"#)).unwrap();
        assert!(!fs::read_to_string(root.join(LIST_FILE)).unwrap().contains("windows_open"));
    }

    #[test]
    fn selecting_resetting_and_renaming_keep_the_chosen_id() {
        let dir = TestDir::new();
        let (default, root, id) = with_named(&dir);
        let msi = Some(default.as_path());
        let reply = call_for(&default, &set_body(&id), msi).unwrap();
        assert_eq!(reply["windows_open"], json!({"id": id, "state": "chosen", "applies": true}));
        assert_eq!(windows_open_profile(&default), root.join(&id));
        // The file holds the id only.
        let text = fs::read_to_string(root.join(LIST_FILE)).unwrap();
        assert!(text.contains(&format!(r#""windows_open": "{id}""#)));
        assert!(!reply.to_string().contains(&*dir.0.to_string_lossy()));
        // Renaming and creating more profiles keep it; so does choosing from the named window.
        call(&default, &format!(r#"{{"action":"rename","id":"{id}","name":"회사"}}"#)).unwrap();
        call(&default, r#"{"action":"create","name":"개인"}"#).unwrap();
        assert_eq!(windows_open_profile(&default), root.join(&id));
        let named = root.join(&id);
        assert_eq!(call_for(&named, r#"{"action":"list"}"#, msi).unwrap()["windows_open"]["id"], id.as_str());
        // Reset (and choosing the default) returns to the MSI profile.
        let reply = call_for(&default, r#"{"action":"reset_windows_open"}"#, msi).unwrap();
        assert_eq!(reply["windows_open"]["state"], "default");
        assert_eq!(windows_open_profile(&default), default);
        assert!(!fs::read_to_string(root.join(LIST_FILE)).unwrap().contains("windows_open"));
        call_for(&default, &set_body(&id), msi).unwrap();
        call_for(&default, &set_body(DEFAULT_ID), msi).unwrap();
        assert_eq!(windows_open_profile(&default), default);
        assert!(!root.join(LIST_TEMP).exists());
    }

    #[test]
    fn cli_preference_round_trip_uses_the_msi_family() {
        let dir = TestDir::new();
        let default = msi_default_profile(&dir.0);
        let call = |profile: &Path, request| {
            execute_request(profile, request, |_| panic!("no launch expected"), Some(&default), RequestSource::Cli)
        };
        let family = Family::of(&default).unwrap();
        assert_eq!(call(&default, Request::List {}).unwrap()["windows_open"], json!({"id": DEFAULT_ID, "state": "default", "applies": true}));
        assert!(!default.parent().unwrap().exists());

        let created = call(&default, Request::Create { name: "업무".into() }).unwrap();
        let id = created["created"].as_str().unwrap();
        let choose = || Request::SetWindowsOpen { id: id.into() };
        let reset = || Request::SetWindowsOpen { id: DEFAULT_ID.into() };
        assert_eq!(call(&default, choose()).unwrap()["windows_open_saved"], true);
        assert_eq!(call(&default, Request::List {}).unwrap()["windows_open"], json!({"id": id, "state": "chosen", "applies": true}));
        assert_eq!(windows_open_profile(&default), family.root.join(id));

        let alternate = dir.0.join("alternate");
        let alternate_family = Family::of(&alternate).unwrap();
        fs::create_dir(&alternate_family.root).unwrap();
        assert_eq!(call(&alternate, Request::List {}).unwrap()["windows_open"]["applies"], false);
        assert_eq!(call(&alternate, choose()).unwrap_err(), WINDOWS_OPEN_UNAVAILABLE);
        assert_eq!(call(&alternate, reset()).unwrap_err(), WINDOWS_OPEN_UNAVAILABLE);
        assert_eq!(fs::read_dir(&alternate_family.root).unwrap().count(), 0);
        assert_eq!(windows_open_profile(&default), family.root.join(id));

        let cleared = call(&default, reset()).unwrap();
        assert_eq!(cleared["windows_open"], json!({"id": DEFAULT_ID, "state": "default", "applies": true}));
        assert_eq!(windows_open_profile(&default), default);
        assert!(!fs::read_to_string(family.root.join(LIST_FILE)).unwrap().contains("windows_open"));
    }

    #[test]
    fn cli_opens_default_and_named_profiles_without_a_current_window() {
        let dir = TestDir::new();
        let default = dir.0.join("Profile");
        let family = Family::of(&default).unwrap();
        let mut launched = None;
        let reply = execute_request(
            &default,
            Request::Open { id: DEFAULT_ID.into() },
            |path| {
                launched = Some(path.to_path_buf());
                Ok(())
            },
            None,
            RequestSource::Cli,
        ).unwrap();
        assert_eq!(launched, Some(default.clone()));
        assert_eq!(reply["opened"], DEFAULT_ID);
        assert_eq!(reply["profiles"][0]["current"], false);
        assert!(!default.exists());
        assert!(!family.root.exists());

        let (listed, _) = create(&family, "업무", false).unwrap();
        let named = family.root.join(&listed);
        let mut launched = None;
        let reply = execute_request(
            &named,
            Request::Open { id: listed.clone() },
            |path| {
                launched = Some(path.to_path_buf());
                Ok(())
            },
            None,
            RequestSource::Cli,
        ).unwrap();
        assert_eq!(launched, Some(named));
        assert_eq!(reply["opened"], listed);
        assert_eq!(reply["profiles"][1]["current"], false);
    }

    #[test]
    fn only_listed_plain_profiles_of_this_install_can_be_chosen() {
        let dir = TestDir::new();
        let (default, root, id) = with_named(&dir);
        let msi = Some(default.as_path());
        fs::create_dir(root.join("p00000000000000")).unwrap();
        for bad in ["p00000000000000", "..", r"..\\profile-cef", "C:\\\\Windows", "p0123456789ABCD", ""] {
            assert!(call_for(&default, &set_body(bad), msi).is_err(), "{bad}");
        }
        assert!(call_for(&default, r#"{"action":"set_windows_open","id":"default","path":"C:\\"}"#, msi).is_err());
        assert!(call_for(&default, r#"{"action":"set_windows_open"}"#, msi).is_err());
        assert_eq!(windows_open_profile(&default), default);
        // A family that is not the installation's MSI profile cannot set it, and says so.
        let other = dir.0.join("elsewhere");
        assert!(call_for(&default, &set_body(&id), Some(&other)).is_err());
        assert!(call_for(&default, &set_body(&id), None).is_err());
        let reply = call_for(&default, r#"{"action":"list"}"#, None).unwrap();
        assert_eq!(reply["windows_open"]["applies"], false);
        assert!(!fs::read_to_string(root.join(LIST_FILE)).unwrap().contains("windows_open"));
        // A choice whose folder is gone is refused.
        fs::remove_dir(root.join(&id)).unwrap();
        assert!(call_for(&default, &set_body(&id), msi).is_err());
        // Nothing chosen and no family folder: clearing makes nothing.
        let fresh = TestDir::new();
        let fresh_default = fresh.default_profile();
        assert!(call_for(&fresh_default, r#"{"action":"reset_windows_open"}"#, Some(&fresh_default)).is_ok());
        assert!(!fresh.0.join("profile-cef.profiles").exists());
        assert!(call_for(&fresh_default, &set_body(&id), Some(&fresh_default)).is_err());
    }

    #[test]
    fn damaged_missing_or_unlisted_choices_fall_back_to_the_default_profile() {
        let dir = TestDir::new();
        let (default, root, id) = with_named(&dir);
        let msi = Some(default.as_path());
        call_for(&default, &set_body(&id), msi).unwrap();
        assert_eq!(windows_open_profile(&default), root.join(&id));
        let list = |windows_open: &str| {
            format!(r#"{{"version":1,"profiles":[{{"id":"{id}","name":"업무","created_ms":5}}],"windows_open":{windows_open}}}"#)
        };
        // Wrong type, bad shapes, traversal, unlisted ids: default, and the page sees a fallback.
        for bad in ["7", "[]", "{}", "\"\"", "\"..\"", "\"p00000000000000\"", "\"default\"", r#""..\\..\\Windows""#, "\"P0123456789ABCD\""] {
            fs::write(root.join(LIST_FILE), list(bad)).unwrap();
            assert_eq!(windows_open_profile(&default), default, "{bad}");
            let reply = call_for(&default, r#"{"action":"list"}"#, msi).unwrap();
            assert_eq!(reply["windows_open"], json!({"id":"default","state":"fallback","applies":true}), "{bad}");
        }
        fs::write(root.join(LIST_FILE), list("null")).unwrap();
        assert_eq!(call_for(&default, r#"{"action":"list"}"#, msi).unwrap()["windows_open"]["state"], "default");
        // A broken list, an unknown field, a bad version and an oversized file.
        for bad in ["{not json".to_owned(), list("\"x\"").replace("\"windows_open\"", "\"other\""), list("\"x\"").replace("\"version\":1", "\"version\":2"), " ".repeat(70_000)] {
            fs::write(root.join(LIST_FILE), bad).unwrap();
            assert_eq!(windows_open_profile(&default), default);
        }
        // A listed choice whose folder was removed.
        fs::write(root.join(LIST_FILE), list(&format!("\"{id}\""))).unwrap();
        assert_eq!(windows_open_profile(&default), root.join(&id));
        fs::remove_dir(root.join(&id)).unwrap();
        assert_eq!(windows_open_profile(&default), default);
        assert_eq!(call_for(&default, r#"{"action":"list"}"#, msi).unwrap()["windows_open"]["state"], "fallback");
        // A file where the folder should be.
        fs::write(root.join(&id), "x").unwrap();
        assert_eq!(windows_open_profile(&default), default);
        // A directory where the list file is.
        fs::remove_file(root.join(&id)).unwrap();
        fs::remove_file(root.join(LIST_FILE)).unwrap();
        fs::create_dir(root.join(LIST_FILE)).unwrap();
        assert_eq!(windows_open_profile(&default), default);
        // A family folder that is a file.
        let other = TestDir::new();
        let other_default = other.default_profile();
        fs::write(other.0.join("profile-cef.profiles"), "x").unwrap();
        assert_eq!(windows_open_profile(&other_default), other_default);
        // A named profile folder is no MSI default.
        assert_eq!(windows_open_profile(&root.join(&id)), root.join(&id));
    }

    #[test]
    fn a_locked_list_falls_back_and_a_shared_reader_does_not_block_readers() {
        let dir = TestDir::new();
        let (default, root, id) = with_named(&dir);
        call_for(&default, &set_body(&id), Some(&default)).unwrap();
        {
            let _writer = lock(&root).unwrap();
            let before = fs::read(root.join(LIST_FILE)).unwrap();
            assert_eq!(windows_open_profile(&default), default);
            assert_eq!(fs::read(root.join(LIST_FILE)).unwrap(), before);
        }
        assert_eq!(windows_open_profile(&default), root.join(&id));
        // Readers share; a writer waits for them (and gives up after its wait, not here).
        let first = read_lock(&root).unwrap().unwrap();
        assert_eq!(windows_open_profile(&default), root.join(&id));
        drop(first);
        assert!(lock(&root).is_ok());
        // A removed lock file is not re-made by a read.
        fs::remove_file(root.join(LOCK_FILE)).unwrap();
        assert_eq!(windows_open_profile(&default), default);
        assert!(!root.join(LOCK_FILE).exists());
    }

    #[cfg(windows)]
    #[test]
    fn linked_choices_fall_back_to_the_default_profile() {
        let mut roots = vec![std::env::temp_dir()];
        roots.extend(std::env::var_os("NARU_TEST_LINK_DIR").map(PathBuf::from));
        for root in roots {
            let dir = TestDir::under(&root);
            let (default, family, id) = with_named(&dir);
            call_for(&default, &set_body(&id), Some(&default)).unwrap();
            let elsewhere = dir.0.join("other-user-data");
            fs::create_dir(&elsewhere).unwrap();
            fs::remove_dir(family.join(&id)).unwrap();
            if !junction(&family.join(&id), &elsewhere) {
                continue;
            }
            assert_eq!(windows_open_profile(&default), default, "junction as the chosen folder");
            fs::remove_dir(family.join(&id)).unwrap();
            fs::create_dir(family.join(&id)).unwrap();
            assert_eq!(windows_open_profile(&default), family.join(&id));
            let moved = dir.0.join("family-real");
            fs::rename(&family, &moved).unwrap();
            assert!(junction(&family, &moved));
            assert_eq!(windows_open_profile(&default), default, "junction as the family folder");
            fs::remove_dir(&family).unwrap();
            return;
        }
        eprintln!("linked_choices_fall_back_to_the_default_profile: no volume for junctions, skipped");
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

    /// Junctions cannot be made on every volume (exFAT); `NARU_TEST_LINK_DIR`
    /// names an NTFS folder for this test. Skipped when none works.
    #[cfg(windows)]
    #[test]
    fn junctions_in_the_family_are_refused() {
        let mut roots = vec![std::env::temp_dir()];
        roots.extend(std::env::var_os("NARU_TEST_LINK_DIR").map(PathBuf::from));
        for root in roots {
            let dir = TestDir::under(&root);
            let default = dir.default_profile();
            let id = call(&default, r#"{"action":"create","name":"업무"}"#).unwrap()["created"]
                .as_str()
                .unwrap()
                .to_owned();
            let family = dir.0.join("profile-cef.profiles");
            let elsewhere = dir.0.join("other-user-data");
            fs::create_dir(&elsewhere).unwrap();
            let folder = family.join(&id);
            fs::remove_dir(&folder).unwrap();
            if !junction(&folder, &elsewhere) {
                continue;
            }
            let body = format!(r#"{{"action":"open","id":"{id}"}}"#);
            assert!(call(&default, &body).is_err(), "a junction profile folder is refused");
            let options = Family::of(&default).unwrap().developer_profile_options().unwrap();
            assert_eq!(options.profiles.len(), 1);
            assert_eq!(options.profiles[0]["id"], DEFAULT_ID);
            fs::remove_dir(&folder).unwrap();

            // The whole family folder as a junction.
            let moved = dir.0.join("family-real");
            fs::rename(&family, &moved).unwrap();
            assert!(junction(&family, &moved));
            assert!(call(&default, r#"{"action":"list"}"#).is_err());
            assert!(call(&default, r#"{"action":"create","name":"새"}"#).is_err());
            fs::remove_dir(&family).unwrap();
            return;
        }
        eprintln!("junctions_in_the_family_are_refused: no volume for junctions, skipped");
    }

    /// EF-S3-02: Damaged profiles.json is preserved without being overwritten or removed.
    #[test]
    fn corrupt_profiles_file_is_preserved_on_failure() {
        let dir = TestDir::new();
        let default = dir.default_profile();
        // Create an initial profile to make the family folder exist.
        assert!(call(&default, r#"{"action":"create","name":"업무"}"#).is_ok());
        let root = dir.0.join("profile-cef.profiles");
        let list_path = root.join(LIST_FILE);

        let corrupt_bytes = b"{\"version\":1,\"profiles\":[INVALID_JSON_CORRUPT_BYTES...";
        fs::write(&list_path, corrupt_bytes).unwrap();

        // Reading or modifying list must fail gracefully.
        let list_res = call(&default, r#"{"action":"list"}"#);
        assert!(list_res.is_err(), "Reading corrupt list must fail");
        assert_eq!(list_res.unwrap_err(), BAD_LIST);

        // Verify the original damaged file was untouched (100% byte preserved).
        let current_bytes = fs::read(&list_path).unwrap();
        assert_eq!(current_bytes, corrupt_bytes, "Corrupt file must be preserved intact");
    }

    /// EF-S3-02: Multithreaded concurrent write_list & create race preserves consistency
    /// via unique temp files and MoveFileExW atomic replacement.
    #[test]
    fn multithreaded_atomic_write_race_preserves_consistency() {
        use std::sync::Arc;
        let dir = Arc::new(TestDir::new());
        let default = dir.default_profile();

        // Pre-create initial profile to ensure directory exists.
        assert!(call(&default, r#"{"action":"create","name":"기본초기"}"#).is_ok());
        let root = dir.0.join("profile-cef.profiles");

        let mut handles = Vec::new();
        for i in 0..8 {
            let default_clone = default.clone();
            let handle = std::thread::spawn(move || {
                let name = format!("동시프로필_{i}");
                let body = format!(r#"{{"action":"create","name":"{name}"}}"#);
                let _ = call(&default_clone, &body);
            });
            handles.push(handle);
        }

        for h in handles {
            let _ = h.join();
        }

        // List must be strictly valid JSON and parseable.
        let list = read_list(&root).expect("List must remain valid and uncorrupted");
        assert!(!list.profiles.is_empty(), "At least initial profile must exist");

        // Verify no leftover tmp files exist.
        for entry in fs::read_dir(&root).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(
                !name.starts_with("profiles.json.tmp-"),
                "No temporary files should be orphaned: {name}"
            );
        }
    }
}
