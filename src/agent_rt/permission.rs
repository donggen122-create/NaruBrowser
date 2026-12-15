//! The permission evaluator (docs/CEF_R2_AGENT_RUNTIME.md, 5;
//! docs/CEF_R4_PERMISSIONS.md, 1 and 2).
//!
//! A tool, browser or network request is judged by rules, in this order:
//! deny rules, approved rules, ask rules, allow rules, then the default
//! (`allow` unless a setting says otherwise). The rules come in three
//! layers that are merged: what the permission mode brings, the account
//! settings (`agent-settings.json`) and the session (`session.json`, where
//! "do not ask again" is remembered). Lists are joined, a single value of a
//! later layer replaces that of an earlier one.
//!
//! Files are judged by folders instead: each mode has folders it may read
//! and write, the two upper layers add theirs, and a path outside them is
//! refused (read-only), asked about (guard) or allowed (full-access).
//!
//! Two things no mode and no rule changes. Credential files are neither
//! read nor written. And nothing of Naru's own state is written: the files
//! directly in the data directory and in the account root
//! (`workspace.json`, `mcp-servers.json`, `agent-settings.json`, ...), the
//! journals in `runs`, the workspace conversation files, the import state, and `session.json` and
//! `messages.jsonl` of every session. Other designs keep that state in a database
//! the agent has no path to; here it is files, so the evaluator stands in
//! front of them.

use super::attachments::STAGING_DIR;
use super::paths::{compare_key, key_within, real_path};
use super::session::{
    PermissionMode, PENDING_EXECUTIONS_FILE, SESSIONS_DIR, SESSION_FILE, SESSION_SEQ_FILE,
};
use super::transcript;
use crate::ai_workspace::WORKSPACE_RECORD_DIR;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileOp {
    Read,
    Write,
}

impl FileOp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserAction {
    Read,
    Modify,
    Download,
}

impl BrowserAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Modify => "modify",
            Self::Download => "download",
        }
    }
}

/// What is being asked for. A file path is the real path
/// ([`super::paths::real_path`]).
#[derive(Clone, Copy, Debug)]
pub enum PermissionRequest<'a> {
    Tool {
        name: &'a str,
        args: &'a Value,
    },
    File {
        op: FileOp,
        path: &'a Path,
    },
    Network {
        url: &'a str,
    },
    Browser {
        action: BrowserAction,
        url: &'a str,
    },
    /// Computer use. Naru has none, so no rule names it.
    Computer,
}

/// Who refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DenySource {
    /// A fixed rule of the runtime: a credential file, a state file of
    /// Naru, or a question nobody can be asked.
    Policy,
    /// The permission mode of the session.
    Mode,
    /// A deny rule or a default of the settings or the session.
    Rule,
    /// The user answered no.
    User,
}

impl DenySource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Policy => "policy",
            Self::Mode => "mode",
            Self::Rule => "rule",
            Self::User => "user",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Deny { source: DenySource },
    Ask,
}

/// How one argument of a tool call is matched by a tool rule.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArgMatch {
    /// The argument is exactly this JSON value.
    Eq(Value),
    /// A regular expression. This crate has no engine for one, so such a
    /// matcher is kept and counted on the strict side: as a match in a deny
    /// or ask rule, as no match in an allow or approved rule.
    Regex(String),
}

/// What one rule applies to. A pattern is a glob in which `*` stands for any
/// run of characters. An address pattern is compared with the address, then
/// its host name, its host with the port, and its origin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Rule {
    Tool {
        name: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        args: BTreeMap<String, ArgMatch>,
    },
    Browser {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action: Option<BrowserAction>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    Network {
        url: String,
    },
}

impl Rule {
    /// A rule for every call of the tools this name or glob matches.
    pub fn tool(name: impl Into<String>) -> Self {
        Self::Tool {
            name: name.into(),
            args: BTreeMap::new(),
        }
    }
}

/// What a request gets when no rule matches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleDefault {
    Allow,
    Deny,
    Ask,
}

/// What the tools of MCP servers are named from: `mcp__<server>__<tool>`.
pub const MCP_TOOL_PREFIX: &str = "mcp__";

/// What a call of an MCP tool gets when no rule and no default of the
/// settings covers it, in every permission mode: the user is asked before
/// it runs (docs/CEF_R6_MCP_TOOLS.md, 7.1). Non-mutating invocations run without prompting;
/// `RuleDefault::Allow` here is all it takes to do the same.
pub const MCP_DEFAULT: RuleDefault = RuleDefault::Ask;

/// The tool that searches the browsing history of the user. It is asked
/// about in the same way as a tool of an MCP server (docs/CEF_R12_TOOLS.md,
/// 3): without a rule the user is asked first, in every permission mode.
pub const HISTORY_SEARCH: &str = "history_search";

/// Whether a tool without a rule is asked about first, in every mode: the
/// tools of MCP servers, browsing history search, and the scoped project
/// command runner (`run_project_command`).
fn asks_first(name: &str) -> bool {
    name.starts_with(MCP_TOOL_PREFIX)
        || name == HISTORY_SEARCH
        || name == super::tools::run_command::RUN_PROJECT_COMMAND
}

/// What a file outside the allowed folders gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outside {
    Deny,
    Ask,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionRules {
    pub deny: Vec<Rule>,
    pub approved: Vec<Rule>,
    pub ask: Vec<Rule>,
    pub allow: Vec<Rule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<RuleDefault>,
}

impl PermissionRules {
    pub fn is_empty(&self) -> bool {
        self.deny.is_empty()
            && self.approved.is_empty()
            && self.ask.is_empty()
            && self.allow.is_empty()
            && self.default.is_none()
    }
}

/// The folders a layer adds to those of the mode, as absolute paths, and
/// what a path outside every folder gets.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileSettings {
    pub readable_roots: Vec<String>,
    pub writable_roots: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outside_read: Option<Outside>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outside_write: Option<Outside>,
}

impl FileSettings {
    pub fn is_empty(&self) -> bool {
        self.readable_roots.is_empty()
            && self.writable_roots.is_empty()
            && self.outside_read.is_none()
            && self.outside_write.is_none()
    }
}

/// One layer of permission settings: `permission` of the account settings
/// and of a session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionConfig {
    pub rules: PermissionRules,
    pub file: FileSettings,
}

fn join_unique<T: Clone + PartialEq>(into: &mut Vec<T>, from: &[T]) {
    for item in from {
        if !into.contains(item) {
            into.push(item.clone());
        }
    }
}

/// Two folder paths that name the same folder.
pub fn same_folder(left: &str, right: &str) -> bool {
    compare_key(Path::new(left.trim())) == compare_key(Path::new(right.trim()))
}

impl PermissionConfig {
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.file.is_empty()
    }

    /// Lays `later` over this layer: lists are joined without repeating an
    /// entry, and a single value of `later` replaces the one here.
    pub fn merge(&mut self, later: &Self) {
        join_unique(&mut self.rules.deny, &later.rules.deny);
        join_unique(&mut self.rules.approved, &later.rules.approved);
        join_unique(&mut self.rules.ask, &later.rules.ask);
        join_unique(&mut self.rules.allow, &later.rules.allow);
        self.rules.default = later.rules.default.or(self.rules.default);
        for (into, from) in [
            (&mut self.file.readable_roots, &later.file.readable_roots),
            (&mut self.file.writable_roots, &later.file.writable_roots),
        ] {
            for root in from {
                if !into.iter().any(|known| same_folder(known, root)) {
                    into.push(root.clone());
                }
            }
        }
        self.file.outside_read = later.file.outside_read.or(self.file.outside_read);
        self.file.outside_write = later.file.outside_write.or(self.file.outside_write);
    }

    /// Remembers that files of `folder` need not be asked about again.
    /// Returns whether anything changed.
    pub fn remember_folder(&mut self, op: FileOp, folder: &Path) -> bool {
        let folder = folder.to_string_lossy().into_owned();
        let roots = match op {
            FileOp::Read => &mut self.file.readable_roots,
            FileOp::Write => &mut self.file.writable_roots,
        };
        if roots.iter().any(|known| same_folder(known, &folder)) {
            return false;
        }
        roots.push(folder);
        true
    }

    /// Remembers the answer to a tool, browser or network request: an
    /// allowed one becomes an approved rule, a refused one a deny rule.
    /// Returns whether anything changed.
    pub fn remember_rule(&mut self, allowed: bool, rule: Rule) -> bool {
        let rules = if allowed {
            &mut self.rules.approved
        } else {
            &mut self.rules.deny
        };
        if rules.contains(&rule) {
            return false;
        }
        rules.push(rule);
        true
    }
}

/// `*` matches any run of characters; everything else matches itself.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// Whether an address pattern of a rule matches an address. Four things
/// are compared with the glob, in this order: the address as it is, its
/// host name (`example.com`), its host (`example.com:8443`) and its origin
/// (`https://example.com:8443`). Host names are compared without regard to
/// letter case.
pub fn address_matches(pattern: &str, address: &str) -> bool {
    if glob_match(pattern, address) {
        return true;
    }
    let Ok(parsed) = url::Url::parse(address) else {
        return false;
    };
    let Some(host_name) = parsed.host_str() else {
        return false;
    };
    let host = match parsed.port() {
        Some(port) => format!("{host_name}:{port}"),
        None => host_name.to_owned(),
    };
    let origin = parsed.origin().ascii_serialization();
    let pattern = pattern.to_ascii_lowercase();
    glob_match(&pattern, host_name) || glob_match(&pattern, &host) || glob_match(&pattern, &origin)
}

impl ArgMatch {
    /// `None` when this build cannot tell.
    fn matches(&self, value: Option<&Value>) -> Option<bool> {
        match self {
            Self::Eq(expected) => Some(value == Some(expected)),
            Self::Regex(_) => None,
        }
    }
}

impl Rule {
    /// Whether the rule applies to the request. `unknown` is what an
    /// argument matcher that cannot be evaluated counts as.
    fn matches(&self, request: &PermissionRequest<'_>, unknown: bool) -> bool {
        match (self, request) {
            (
                Rule::Tool { name, args },
                PermissionRequest::Tool {
                    name: asked,
                    args: given,
                },
            ) => {
                glob_match(name, asked)
                    && args
                        .iter()
                        .all(|(key, matcher)| matcher.matches(given.get(key)).unwrap_or(unknown))
            }
            (
                Rule::Browser { action, url },
                PermissionRequest::Browser {
                    action: asked,
                    url: asked_url,
                },
            ) => {
                action.is_none_or(|action| action == *asked)
                    && url
                        .as_deref()
                        .is_none_or(|url| address_matches(url, asked_url))
            }
            (Rule::Network { url }, PermissionRequest::Network { url: asked }) => {
                address_matches(url, asked)
            }
            _ => false,
        }
    }
}

/// The folders the file table of a session is built from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileRoots {
    pub account_root: PathBuf,
    /// The folder the account root is in (`<profile>\naru`): Naru keeps
    /// state directly in it as well. `None` when there is no such folder
    /// (a test with a bare account root).
    pub data_dir: Option<PathBuf>,
    pub session_dir: PathBuf,
    pub cwd: PathBuf,
    /// The Downloads and Documents folders of the Windows user.
    pub downloads: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    /// A folder this one session may read and write whatever its mode (the
    /// memory folder of a routine run). It is judged like any folder of the
    /// table, so the refusals of state and credential files stand.
    pub own_folder: Option<PathBuf>,
}

/// The Windows known folders the file table and the paths of the file tools
/// need. They are handed to the runtime, so a test names its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownFolders {
    pub downloads: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    /// The profile folder of the user: what `~` stands for in a tool path
    /// (`super::paths`). It gives no permission: the file table judges the
    /// path it turns into like any other.
    pub home: Option<PathBuf>,
    /// The Desktop, which is not always `home\Desktop` (a redirected
    /// folder, OneDrive).
    pub desktop: Option<PathBuf>,
}

/// No known folder at all: a place where `~` means nothing.
pub static NO_KNOWN_FOLDERS: KnownFolders = KnownFolders {
    downloads: None,
    documents: None,
    home: None,
    desktop: None,
};

impl KnownFolders {
    /// The folders of the current Windows user.
    #[cfg(windows)]
    pub fn system() -> Self {
        use std::os::windows::ffi::OsStringExt;
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Profile,
            SHGetKnownFolderPath, KF_FLAG_DEFAULT,
        };
        let folder = |id: &windows::core::GUID| {
            // SAFETY: the call returns a NUL-terminated string it allocated,
            // which is copied and then freed exactly once.
            let path = unsafe {
                let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
                if raw.is_null() {
                    return None;
                }
                let path = PathBuf::from(std::ffi::OsString::from_wide(raw.as_wide()));
                CoTaskMemFree(Some(raw.0.cast()));
                path
            };
            path.is_absolute().then_some(path)
        };
        Self {
            downloads: folder(&FOLDERID_Downloads),
            documents: folder(&FOLDERID_Documents),
            home: folder(&FOLDERID_Profile),
            desktop: folder(&FOLDERID_Desktop),
        }
    }

    #[cfg(not(windows))]
    pub fn system() -> Self {
        Self::default()
    }
}

/// Folders of the account root that hold nothing but provider credentials:
/// `openai\account.dpapi`, `claude\credentials.dpapi` and, while the Claude
/// CLI runs, the plain `claude\.credentials.json`. The files a credential is
/// written through (`*.tmp-<uuid>`) are in them as well.
const CREDENTIAL_DIRS: [&str; 2] = ["openai", "claude"];

/// The folder of the account root with the journals of the runs of the old
/// agent structure (`runs\<run id>.jsonl`).
const RUNS_DIR: &str = "runs";
/// The folder of the data directory with the state of the 0.8 import
/// (`import\state.json`, `import\pending.json`).
const IMPORT_DIR: &str = "import";

/// Executable and script extensions that no agent mode may create or modify.
/// Includes `.js` intentionally: Windows WSH (`wscript.exe`/`cscript.exe`) executes `.js` directly on open.
pub const BLOCKED_EXECUTABLE_EXTENSIONS: [&str; 23] = [
    "exe", "dll", "ps1", "bat", "cmd", "msi", "vbs", "scr", "com", "hta", "wsf", "reg", "lnk",
    "js", "jse", "vbe", "wsh", "psm1", "cpl", "msc", "pif", "url", "scf",
];

/// Normalizes a Windows file name component before security classification:
/// strips any NTFS alternate data stream (`:stream`), trailing dots and spaces,
/// and folds to lowercase.
fn canonical_filename_base(name: &str) -> String {
    let before_ads = name.split(':').next().unwrap_or(name);
    before_ads.trim_end_matches(['.', ' ']).to_lowercase()
}

/// Whether `path` contains an NTFS alternate data stream (`:stream`) in any
/// normal path component.
pub fn has_ntfs_ads(path: &Path) -> bool {
    path.components().any(|comp| match comp {
        std::path::Component::Normal(name) => name.to_string_lossy().contains(':'),
        _ => false,
    })
}

/// Returns the blocked executable/script extension (e.g. `"exe"`, `"bat"`) if
/// `path` targets one after normalizing case, trailing dots/spaces, and NTFS
/// ADS `:stream` suffixes.
pub fn blocked_executable_extension(path: &Path) -> Option<String> {
    let raw_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .or_else(|| {
            path.components().rev().find_map(|comp| match comp {
                std::path::Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
                _ => None,
            })
        })?;
    let clean = canonical_filename_base(&raw_name);
    let (_, ext) = clean.rsplit_once('.')?;
    let ext = ext.trim_end_matches(' ');
    BLOCKED_EXECUTABLE_EXTENSIONS
        .contains(&ext)
        .then(|| ext.to_owned())
}

fn system_directory_keys() -> &'static [String] {
    use std::sync::OnceLock;
    static KEYS: OnceLock<Vec<String>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut keys = Vec::new();
        let mut push_dir = |dir: PathBuf| {
            let has_normal = dir
                .components()
                .any(|c| matches!(c, std::path::Component::Normal(_)));
            if !dir.is_absolute() || !has_normal {
                return;
            }
            for candidate in [compare_key(&dir), compare_key(&real_path(&dir))] {
                if !candidate.is_empty() && !keys.contains(&candidate) {
                    keys.push(candidate);
                }
            }
        };

        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            use windows::Win32::System::Com::CoTaskMemFree;
            use windows::Win32::UI::Shell::{
                FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86,
                FOLDERID_System, FOLDERID_SystemX86, FOLDERID_Windows, SHGetKnownFolderPath,
                KF_FLAG_DEFAULT,
            };
            let known = |id: &windows::core::GUID| -> Option<PathBuf> {
                // SAFETY: `SHGetKnownFolderPath` allocates a NUL-terminated wide string
                // freed once via `CoTaskMemFree`.
                unsafe {
                    let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
                    if raw.is_null() {
                        return None;
                    }
                    let path = PathBuf::from(std::ffi::OsString::from_wide(raw.as_wide()));
                    CoTaskMemFree(Some(raw.0.cast()));
                    Some(path)
                }
            };
            for id in [
                &FOLDERID_Windows,
                &FOLDERID_System,
                &FOLDERID_SystemX86,
                &FOLDERID_ProgramFiles,
                &FOLDERID_ProgramFilesX86,
            ] {
                if let Some(dir) = known(id) {
                    push_dir(dir);
                }
            }
            if let Some(program_data) = known(&FOLDERID_ProgramData) {
                push_dir(program_data.join("Microsoft"));
            }
            for var in [
                "SystemRoot",
                "WINDIR",
                "ProgramFiles",
                "ProgramFiles(x86)",
                "ProgramW6432",
            ] {
                if let Some(val) = std::env::var_os(var) {
                    push_dir(PathBuf::from(val));
                }
            }
            if let Some(program_data) = std::env::var_os("ProgramData") {
                push_dir(PathBuf::from(program_data).join("Microsoft"));
            }
        }
        let _ = &mut push_dir;
        keys
    })
}

/// Whether `path` lies inside an OS system directory (`%SystemRoot%`,
/// `%ProgramFiles%`, `%ProgramFiles(x86)%`, `FOLDERID_System`,
/// `%ProgramData%\Microsoft`).
pub fn is_system_directory(path: &Path) -> bool {
    let keys = system_directory_keys();
    if keys.is_empty() {
        return false;
    }
    let raw_key = compare_key(path);
    if keys.iter().any(|sys| key_within(&raw_key, sys)) {
        return true;
    }
    let resolved_key = compare_key(&real_path(path));
    keys.iter().any(|sys| key_within(&resolved_key, sys))
}

/// Whether a file name belongs to a credential or secret store, wherever it
/// is: every DPAPI-sealed file of Naru (`*.dpapi`, also with the suffix of a
/// kept corrupt copy), Naru vault archives (`*.naruvault`), projected CLI
/// credentials (`.credentials.json`), and the password, cookie and key files
/// of a browser profile (`Login Data*`, `Cookies*`, `Local State`).
pub fn is_protected_name(name: &str) -> bool {
    let name = canonical_filename_base(name);
    name.ends_with(".dpapi")
        || name.contains(".dpapi.")
        || name.ends_with(".naruvault")
        || name.contains(".naruvault.")
        || name == ".credentials.json"
        || name.starts_with("login data")
        || name.starts_with("cookies")
        || name == "local state"
}

/// Whether a file directly in a session folder is one the runtime keeps the
/// session in: `session.json`, `session_seq`, `pending_executions.json`, their
/// atomic swap files, and `messages.jsonl`.
pub fn is_session_state_name(name: &str) -> bool {
    let name = canonical_filename_base(name);
    name == SESSION_FILE
        || name
            .strip_prefix(SESSION_FILE)
            .is_some_and(|rest| rest.starts_with('.'))
        || name == SESSION_SEQ_FILE
        || name
            .strip_prefix(SESSION_SEQ_FILE)
            .is_some_and(|rest| rest.starts_with('.'))
        || name == PENDING_EXECUTIONS_FILE
        || name
            .strip_prefix(PENDING_EXECUTIONS_FILE)
            .is_some_and(|rest| rest.starts_with('.'))
        || name == transcript::FILE_NAME
}

#[derive(Clone)]
pub struct PermissionEvaluator {
    mode: PermissionMode,
    rules: PermissionRules,
    readable: Vec<String>,
    writable: Vec<String>,
    /// What a path outside the folders gets: `Ask`, or a refusal.
    outside_read: Verdict,
    outside_write: Verdict,
    credential_dirs: Vec<String>,
    account_root: String,
    data_dir: Option<String>,
    sessions_root: String,
    /// Folders of Naru's own state: nothing in them is written.
    state_dirs: Vec<String>,
    /// Where the host keeps uploaded files until their message is sent
    /// (docs/CEF_R5_CONTEXT.md, 2.3): no mode reads or writes it.
    staging_dir: Option<String>,
}

impl PermissionEvaluator {
    /// The evaluator of `mode` with these rules and no other setting.
    pub fn new(mode: PermissionMode, roots: &FileRoots, rules: PermissionRules) -> Self {
        Self::layered(
            mode,
            roots,
            &[&PermissionConfig {
                rules,
                file: FileSettings::default(),
            }],
        )
    }

    /// Builds the evaluator of `mode` from the layers above it, the earlier
    /// first: the account settings, then the session
    /// (docs/CEF_R4_PERMISSIONS.md, 2; the file table is
    /// docs/CEF_R2_AGENT_RUNTIME.md, 5.2).
    pub fn layered(mode: PermissionMode, roots: &FileRoots, layers: &[&PermissionConfig]) -> Self {
        let key = |path: &Path| compare_key(&real_path(path));
        let mut merged = PermissionConfig::default();
        for layer in layers {
            merged.merge(layer);
        }
        let rules = merged.rules;
        // A folder of a setting counts only as an absolute path.
        let added = |list: &[String]| -> Vec<String> {
            list.iter()
                .map(|root| Path::new(root.trim()))
                .filter(|root| root.is_absolute())
                .map(key)
                .collect()
        };
        let account = key(&roots.account_root);
        let mut readable = Vec::new();
        let mut writable = Vec::new();
        match mode {
            PermissionMode::ReadOnly | PermissionMode::Guard => {
                readable.push(account.clone());
                readable.extend(roots.downloads.as_deref().map(key));
                readable.push(key(&roots.cwd));
                readable.push(key(&roots.session_dir));
                readable.extend(added(&merged.file.readable_roots));
                if mode == PermissionMode::Guard {
                    readable.extend(roots.documents.as_deref().map(key));
                    writable.push(key(&roots.account_root.join("memory")));
                    writable.push(key(&roots.account_root.join("skills")));
                    writable.extend(roots.downloads.as_deref().map(key));
                    writable.extend(roots.documents.as_deref().map(key));
                    writable.push(key(&roots.cwd));
                    writable.push(key(&roots.session_dir));
                    writable.extend(added(&merged.file.writable_roots));
                }
            }
            // Everything; the tables are not consulted.
            PermissionMode::FullAccess => {}
        }
        // The folder of this session alone: readable and writable in every
        // mode, so a read-only run can keep its notes.
        if let Some(own) = roots.own_folder.as_deref() {
            readable.push(key(own));
            writable.push(key(own));
        }
        let by_mode = Verdict::Deny {
            source: DenySource::Mode,
        };
        let outside = |setting: Option<Outside>| match (setting, mode) {
            (Some(Outside::Ask), _) => Verdict::Ask,
            (Some(Outside::Deny), _) => Verdict::Deny {
                source: DenySource::Rule,
            },
            (None, PermissionMode::ReadOnly) => by_mode,
            (None, _) => Verdict::Ask,
        };
        let mut state_dirs = vec![
            key(&roots.account_root.join(RUNS_DIR)),
            key(&roots.account_root.join(WORKSPACE_RECORD_DIR)),
        ];
        state_dirs.extend(
            roots
                .data_dir
                .as_deref()
                .map(|dir| key(&dir.join(IMPORT_DIR))),
        );
        Self {
            mode,
            rules,
            readable,
            writable,
            outside_read: outside(merged.file.outside_read),
            // A read-only session writes nowhere, whatever a layer says.
            outside_write: if mode == PermissionMode::ReadOnly {
                by_mode
            } else {
                outside(merged.file.outside_write)
            },
            credential_dirs: CREDENTIAL_DIRS
                .iter()
                .map(|name| key(&roots.account_root.join(name)))
                .collect(),
            sessions_root: key(&roots.account_root.join(SESSIONS_DIR)),
            account_root: account,
            data_dir: roots.data_dir.as_deref().map(key),
            state_dirs,
            staging_dir: roots
                .data_dir
                .as_deref()
                .map(|dir| key(&dir.join(STAGING_DIR))),
        }
    }

    /// A fork may write its own files. The parent's session folder is
    /// protected by policy even when the fork has full access.
    pub(super) fn protect_parent_folder(&mut self, dir: &Path) {
        self.state_dirs.push(compare_key(&real_path(dir)));
    }

    pub fn mode(&self) -> PermissionMode {
        self.mode
    }

    /// Whether the real path is one of the files no mode may touch.
    pub fn is_protected(&self, path: &Path) -> bool {
        let key = compare_key(path);
        if self.credential_dirs.iter().any(|dir| key_within(&key, dir)) {
            return true;
        }
        // An upload that was not sent yet belongs to no session.
        if self
            .staging_dir
            .as_ref()
            .is_some_and(|dir| key_within(&key, dir))
        {
            return true;
        }
        path.file_name()
            .is_some_and(|name| is_protected_name(&name.to_string_lossy()))
    }

    /// Whether the real path is a file directly in the account root: one of
    /// the state files of Naru, or a new file beside them. A folder there
    /// (`memory`, `skills`, `home`) is not.
    pub fn is_account_root_file(&self, path: &Path) -> bool {
        path.parent()
            .is_some_and(|parent| compare_key(parent) == self.account_root)
            && !path.is_dir()
    }

    /// Whether the real path belongs to the state Naru keeps for itself, so
    /// that no session writes it: a file directly in the account root or in
    /// the data directory, the folders for run journals, workspace records
    /// and imports, and the two files each session is kept in.
    pub fn is_state_file(&self, path: &Path) -> bool {
        if self.is_account_root_file(path) {
            return true;
        }
        let key = compare_key(path);
        if self.state_dirs.iter().any(|dir| key_within(&key, dir)) {
            return true;
        }
        let in_data_dir = self.data_dir.as_ref().is_some_and(|data_dir| {
            path.parent()
                .is_some_and(|parent| compare_key(parent) == *data_dir)
        });
        if in_data_dir && !path.is_dir() {
            return true;
        }
        // `sessions\<folder>\<name>`: exactly two names below the root.
        let separator = if cfg!(windows) { '\\' } else { '/' };
        key.strip_prefix(&self.sessions_root)
            .and_then(|rest| rest.strip_prefix(separator))
            .and_then(|rest| rest.split_once(separator))
            .is_some_and(|(_, name)| !name.contains(separator) && is_session_state_name(name))
    }

    fn evaluate_file(&self, op: FileOp, path: &Path) -> Verdict {
        if self.is_protected(path)
            || has_ntfs_ads(path)
            || is_system_directory(path)
            || (op == FileOp::Write
                && (self.is_state_file(path) || blocked_executable_extension(path).is_some()))
        {
            return Verdict::Deny {
                source: DenySource::Policy,
            };
        }
        let (allowed, outside) = match (self.mode, op) {
            (PermissionMode::FullAccess, _) => return Verdict::Allow,
            (_, FileOp::Read) => (&self.readable, self.outside_read),
            (_, FileOp::Write) => (&self.writable, self.outside_write),
        };
        let key = compare_key(path);
        if allowed.iter().any(|root| key_within(&key, root)) {
            return Verdict::Allow;
        }
        outside
    }

    /// Full access brings one allow rule of its own: every tool. A tool of
    /// an MCP server and the search of the history are left out of it; only
    /// a rule or a default says whether those run (docs/CEF_R6_MCP_TOOLS.md,
    /// 7.1, docs/CEF_R12_TOOLS.md, 3).
    fn allows_every_tool(&self, request: &PermissionRequest<'_>) -> bool {
        self.mode == PermissionMode::FullAccess
            && matches!(request, PermissionRequest::Tool { name, .. }
                if !asks_first(name))
    }

    /// Judges a request: deny rules, approved rules, ask rules, allow
    /// rules, then the default. A file is judged by its folder.
    pub fn evaluate(&self, request: &PermissionRequest<'_>) -> Verdict {
        if let PermissionRequest::File { op, path } = request {
            return self.evaluate_file(*op, path);
        }
        let any =
            |rules: &[Rule], unknown: bool| rules.iter().any(|rule| rule.matches(request, unknown));
        let routine_change = matches!(
            request,
            PermissionRequest::Tool { name, .. } if *name == super::tools::routine_update::ROUTINE_UPDATE
        );
        if any(&self.rules.deny, true) {
            Verdict::Deny {
                source: DenySource::Rule,
            }
        } else if any(&self.rules.approved, false) {
            Verdict::Allow
        } else if any(&self.rules.ask, true) {
            if routine_change && self.mode == PermissionMode::FullAccess {
                // A rule requiring approval cannot be satisfied in a mode
                // that performs routine changes without an approval card.
                Verdict::Deny {
                    source: DenySource::Rule,
                }
            } else {
                Verdict::Ask
            }
        } else if any(&self.rules.allow, false) || self.allows_every_tool(request) {
            Verdict::Allow
        } else {
            let fallback = match (self.rules.default, request) {
                (default, _) if routine_change && default != Some(RuleDefault::Deny) => {
                    RuleDefault::Ask
                }
                (Some(default), _) => default,
                (None, PermissionRequest::Tool { name, .. }) if asks_first(name) => MCP_DEFAULT,
                (None, _) => RuleDefault::Allow,
            };
            match fallback {
                RuleDefault::Allow => Verdict::Allow,
                RuleDefault::Ask => Verdict::Ask,
                RuleDefault::Deny => Verdict::Deny {
                    source: DenySource::Rule,
                },
            }
        }
    }

    /// Returns `true` if explicit tool rules or `rules.default` require asking
    /// (or denying) for file-access tools targeting `(op, path)`.
    pub fn has_explicit_file_tool_ask(&self, op: FileOp, path: &Path) -> bool {
        let path_str = path.to_string_lossy();
        let args = serde_json::json!({
            "path": path_str.as_ref(),
            "file_path": path_str.as_ref(),
        });
        let tools: &[&str] = match op {
            FileOp::Write => &["write_file", "edit_file"],
            FileOp::Read => &["read_file", "list_dir"],
        };
        tools.iter().any(|name| {
            matches!(
                self.evaluate(&PermissionRequest::Tool { name, args: &args }),
                Verdict::Ask | Verdict::Deny { .. }
            )
        })
    }

    /// The verdict for a run that cannot ask anybody (a routine, a headless
    /// run): a question is a refusal by policy.
    pub fn decide(&self, request: &PermissionRequest<'_>) -> Verdict {
        match self.evaluate(request) {
            Verdict::Ask => Verdict::Deny {
                source: DenySource::Policy,
            },
            verdict => verdict,
        }
    }
}

/// The error a refused tool call ends with. `shown` is the path as the
/// model sees it.
pub fn denial_message(request: &PermissionRequest<'_>, shown: &Path, source: DenySource) -> String {
    let source = source.as_str();
    match request {
        PermissionRequest::Tool { name, .. } => {
            format!("Permission denied: tool '{name}' usage is blocked by {source}")
        }
        PermissionRequest::File { op, .. } => format!(
            "Permission denied: {} access to {} is blocked by {source}",
            op.as_str(),
            shown.display()
        ),
        PermissionRequest::Network { url } => {
            format!("Permission denied: network access to {url} is blocked by {source}")
        }
        PermissionRequest::Browser { action, url } => format!(
            "Permission denied: browser {} on {url} is blocked by {source}",
            action.as_str()
        ),
        PermissionRequest::Computer => {
            format!("Permission denied: computer use is blocked by {source}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;
    use serde_json::json;
    use std::fs;

    struct World {
        _root: TestDir,
        roots: FileRoots,
        elsewhere: PathBuf,
    }

    fn world() -> World {
        let root = TestDir::new();
        let data_dir = root.path().join("profile").join("naru");
        let account = data_dir.join("ai");
        let roots = FileRoots {
            session_dir: account.join("sessions").join("2026-11-13_s"),
            cwd: account.join("projects").join("p"),
            downloads: Some(root.path().join("Downloads")),
            documents: Some(root.path().join("Documents")),
            account_root: account,
            data_dir: Some(data_dir),
            own_folder: None,
        };
        let elsewhere = root.path().join("elsewhere");
        for dir in [
            &roots.session_dir,
            &roots.cwd,
            roots.downloads.as_ref().unwrap(),
            roots.documents.as_ref().unwrap(),
            &roots.account_root.join("openai"),
            &roots.account_root.join("claude"),
            &elsewhere,
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        World {
            _root: root,
            roots,
            elsewhere,
        }
    }

    fn file(evaluator: &PermissionEvaluator, op: FileOp, path: &Path) -> Verdict {
        evaluator.evaluate(&PermissionRequest::File {
            op,
            path: &real_path(path),
        })
    }

    fn of_mode(mode: PermissionMode, roots: &FileRoots) -> PermissionEvaluator {
        PermissionEvaluator::new(mode, roots, PermissionRules::default())
    }

    const MODES: [PermissionMode; 3] = [
        PermissionMode::ReadOnly,
        PermissionMode::Guard,
        PermissionMode::FullAccess,
    ];
    const ALLOW: Verdict = Verdict::Allow;
    const ASK: Verdict = Verdict::Ask;
    const BY_MODE: Verdict = Verdict::Deny {
        source: DenySource::Mode,
    };
    const BY_POLICY: Verdict = Verdict::Deny {
        source: DenySource::Policy,
    };
    const BY_RULE: Verdict = Verdict::Deny {
        source: DenySource::Rule,
    };

    #[test]
    fn each_mode_reads_and_writes_the_folders_of_the_table() {
        let world = world();
        let roots = &world.roots;
        let places = [
            ("account root", roots.account_root.join("workspace.json")),
            ("memory", roots.account_root.join("memory").join("USER.md")),
            (
                "skills",
                roots.account_root.join("skills").join("a").join("SKILL.md"),
            ),
            ("downloads", roots.downloads.clone().unwrap().join("a.pdf")),
            ("documents", roots.documents.clone().unwrap().join("a.docx")),
            ("cwd", roots.cwd.join("src").join("a.rs")),
            (
                "session",
                roots.session_dir.join("artifacts").join("note.txt"),
            ),
            ("outside", world.elsewhere.join("x.txt")),
        ];
        // (place, read-only read, guard read, guard write)
        let table = [
            ("account root", ALLOW, ALLOW, BY_POLICY),
            ("memory", ALLOW, ALLOW, ALLOW),
            ("skills", ALLOW, ALLOW, ALLOW),
            ("downloads", ALLOW, ALLOW, ALLOW),
            ("documents", BY_MODE, ALLOW, ALLOW),
            ("cwd", ALLOW, ALLOW, ALLOW),
            ("session", ALLOW, ALLOW, ALLOW),
            ("outside", BY_MODE, ASK, ASK),
        ];
        let read_only = of_mode(PermissionMode::ReadOnly, roots);
        let guard = of_mode(PermissionMode::Guard, roots);
        let full = of_mode(PermissionMode::FullAccess, roots);
        for ((name, path), (expected_name, ro_read, guard_read, guard_write)) in
            places.iter().zip(table)
        {
            assert_eq!(*name, expected_name);
            assert_eq!(file(&read_only, FileOp::Read, path), ro_read, "{name}");
            // A read-only session writes nowhere; for a state file of Naru
            // the fixed rule answers first.
            let ro_write = if *name == "account root" {
                BY_POLICY
            } else {
                BY_MODE
            };
            assert_eq!(file(&read_only, FileOp::Write, path), ro_write, "{name}");
            assert_eq!(file(&guard, FileOp::Read, path), guard_read, "{name}");
            assert_eq!(file(&guard, FileOp::Write, path), guard_write, "{name}");
            assert_eq!(file(&full, FileOp::Read, path), ALLOW, "{name}");
            // Not even full access writes a state file of Naru.
            let full_write = if *name == "account root" {
                BY_POLICY
            } else {
                ALLOW
            };
            assert_eq!(file(&full, FileOp::Write, path), full_write, "{name}");
        }
    }

    #[test]
    fn a_file_directly_in_the_account_root_is_never_written() {
        let world = world();
        let roots = &world.roots;
        fs::write(roots.account_root.join("workspace.json"), b"{}").unwrap();
        fs::create_dir_all(roots.account_root.join("home")).unwrap();
        fs::create_dir_all(roots.account_root.join("memory")).unwrap();
        for mode in MODES {
            let evaluator = of_mode(mode, roots);
            // The state files that exist and a new file beside them.
            for name in [
                "workspace.json",
                "mcp-servers.json",
                "agent-settings.json",
                "routines.json",
                "queue.json",
                "memory.json",
                "skills.json",
                "site-permissions.json",
                "WORKSPACE.JSON",
                "new.txt",
            ] {
                let path = roots.account_root.join(name);
                if !cfg!(windows) && name == "WORKSPACE.JSON" {
                    continue;
                }
                // The fixed rule answers before the table of the mode.
                assert_eq!(
                    file(&evaluator, FileOp::Write, &path),
                    BY_POLICY,
                    "{mode:?} {name}"
                );
                // Reading is what it was.
                assert_eq!(
                    file(&evaluator, FileOp::Read, &path),
                    ALLOW,
                    "{mode:?} {name}"
                );
            }
        }
        // Folders of the account root and what is inside them follow the table.
        let guard = of_mode(PermissionMode::Guard, roots);
        let full = of_mode(PermissionMode::FullAccess, roots);
        assert_eq!(
            file(
                &guard,
                FileOp::Write,
                &roots.account_root.join("memory").join("USER.md")
            ),
            ALLOW
        );
        assert_eq!(
            file(
                &full,
                FileOp::Write,
                &roots.account_root.join("home").join("a.txt")
            ),
            ALLOW
        );
        assert_eq!(
            file(&full, FileOp::Write, &roots.account_root.join("home")),
            ALLOW
        );
        assert!(!full.is_account_root_file(&real_path(&roots.account_root.join("memory"))));
        assert!(full.is_account_root_file(&real_path(&roots.account_root.join("workspace.json"))));
        // A file of the same name elsewhere is an ordinary file.
        assert_eq!(
            file(&guard, FileOp::Write, &roots.cwd.join("workspace.json")),
            ALLOW
        );
        assert_eq!(
            denial_message(
                &PermissionRequest::File {
                    op: FileOp::Write,
                    path: &real_path(&roots.account_root.join("workspace.json"))
                },
                &roots.account_root.join("workspace.json"),
                DenySource::Policy
            ),
            format!(
                "Permission denied: write access to {} is blocked by policy",
                roots.account_root.join("workspace.json").display()
            )
        );
        let browser = PermissionRequest::Browser {
            action: BrowserAction::Modify,
            url: "https://example.com/a",
        };
        assert_eq!(
            denial_message(&browser, Path::new(""), DenySource::Rule),
            "Permission denied: browser modify on https://example.com/a is blocked by rule"
        );
    }

    #[test]
    fn the_state_naru_keeps_for_itself_is_never_written_in_any_mode() {
        let world = world();
        let roots = &world.roots;
        let data_dir = roots.data_dir.clone().unwrap();
        let other_session = roots.account_root.join("sessions").join("2026-11-12_other");
        fs::create_dir_all(&other_session).unwrap();
        for dir in ["artifacts", "attachments", "tmp"] {
            fs::create_dir_all(roots.session_dir.join(dir)).unwrap();
        }
        fs::create_dir_all(roots.account_root.join("runs")).unwrap();
        fs::create_dir_all(roots.account_root.join(WORKSPACE_RECORD_DIR)).unwrap();
        fs::create_dir_all(data_dir.join("import")).unwrap();
        fs::write(roots.session_dir.join("session.json"), b"{}").unwrap();
        fs::write(roots.session_dir.join("messages.jsonl"), b"").unwrap();

        let state = [
            // The session row and the transcript: of this session, of
            // another one and of a folder that is no session yet.
            roots.session_dir.join("session.json"),
            roots.session_dir.join("messages.jsonl"),
            roots.session_dir.join("session.json.tmp-0123456789ab"),
            other_session.join("session.json"),
            other_session.join("messages.jsonl"),
            roots
                .account_root
                .join("sessions")
                .join("2026-11-14_made-up")
                .join("session.json"),
            // The journals of the old structure and the import.
            roots.account_root.join("runs").join("r.jsonl"),
            roots.account_root.join("runs").join("deep").join("r.jsonl"),
            roots.account_root.join("runs"),
            roots.account_root.join(WORKSPACE_RECORD_DIR),
            roots
                .account_root
                .join(WORKSPACE_RECORD_DIR)
                .join("conversation.json"),
            data_dir.join("import").join("state.json"),
            data_dir.join("import").join("pending.json"),
            // Directly in the data directory and in the account root.
            data_dir.join("settings.json"),
            data_dir.join("new.txt"),
            roots.account_root.join("agent-settings.json"),
        ];
        let own = [
            roots.session_dir.join("artifacts").join("report.md"),
            roots.session_dir.join("tmp").join("shot.png"),
            roots.session_dir.join("attachments").join("in.txt"),
            // A file of its own beside the two state files.
            roots.session_dir.join("notes.txt"),
            roots.session_dir.join("session.json.md").join("x.txt"),
            roots.session_dir.join("work").join("session.json"),
            roots.cwd.join("session.json"),
            roots.cwd.join("messages.jsonl"),
            roots.account_root.join("memory").join("USER.md"),
            roots.account_root.join("skills").join("a").join("SKILL.md"),
        ];
        for mode in MODES {
            let evaluator = of_mode(mode, roots);
            for path in &state {
                assert_eq!(
                    file(&evaluator, FileOp::Write, path),
                    BY_POLICY,
                    "{mode:?} {path:?}"
                );
                assert!(evaluator.is_state_file(&real_path(path)), "{path:?}");
                // Reading stays as it is: allowed inside the account root.
                if path.starts_with(&roots.account_root) {
                    assert_eq!(
                        file(&evaluator, FileOp::Read, path),
                        ALLOW,
                        "{mode:?} {path:?}"
                    );
                }
            }
            let expected = if mode == PermissionMode::ReadOnly {
                BY_MODE
            } else {
                ALLOW
            };
            for path in &own {
                assert_eq!(
                    file(&evaluator, FileOp::Write, path),
                    expected,
                    "{mode:?} {path:?}"
                );
            }
        }
        // `home` and the project folder of another conversation are the
        // agent's places as well: asked about in guard mode, free with full
        // access.
        let guard = of_mode(PermissionMode::Guard, roots);
        let full = of_mode(PermissionMode::FullAccess, roots);
        let home = roots.account_root.join("home").join("a.txt");
        assert_eq!(file(&guard, FileOp::Write, &home), ASK);
        assert_eq!(file(&full, FileOp::Write, &home), ALLOW);
        // A spelling Windows opens as the state file is the state file.
        if cfg!(windows) {
            for name in [
                "SESSION.JSON",
                "session.json.",
                "Messages.JSONL",
                "SESSIO~1.JSO",
            ] {
                let path = roots.session_dir.join(name);
                if name.contains('~') && fs::metadata(&path).is_err() {
                    continue;
                }
                assert_eq!(file(&full, FileOp::Write, &path), BY_POLICY, "{name}");
            }
            assert_eq!(
                file(
                    &full,
                    FileOp::Write,
                    &data_dir.join("AI").join("Runs").join("x.jsonl")
                ),
                BY_POLICY
            );
        }
        // Without a data directory only the account root is guarded.
        let bare = PermissionEvaluator::new(
            PermissionMode::FullAccess,
            &FileRoots {
                data_dir: None,
                ..roots.clone()
            },
            PermissionRules::default(),
        );
        assert_eq!(file(&bare, FileOp::Write, &data_dir.join("new.txt")), ALLOW);
        assert_eq!(
            file(
                &bare,
                FileOp::Write,
                &roots.session_dir.join("session.json")
            ),
            BY_POLICY
        );
    }

    #[test]
    fn in_guard_mode_a_path_outside_the_folders_is_asked_about() {
        let world = world();
        let guard = of_mode(PermissionMode::Guard, &world.roots);
        let outside = real_path(&world.elsewhere.join("x.txt"));
        for op in [FileOp::Read, FileOp::Write] {
            let request = PermissionRequest::File { op, path: &outside };
            assert_eq!(guard.evaluate(&request), ASK);
            // A run that cannot ask is refused by policy.
            assert_eq!(guard.decide(&request), BY_POLICY);
        }
        let shown = world.elsewhere.join("x.txt");
        assert_eq!(
            denial_message(
                &PermissionRequest::File {
                    op: FileOp::Write,
                    path: &outside
                },
                &shown,
                DenySource::Policy
            ),
            format!(
                "Permission denied: write access to {} is blocked by policy",
                shown.display()
            )
        );
        // Inside, nothing changes.
        let inside = real_path(&world.roots.cwd.join("a.txt"));
        assert_eq!(
            guard.decide(&PermissionRequest::File {
                op: FileOp::Write,
                path: &inside
            }),
            ALLOW
        );
    }

    #[test]
    fn credential_files_are_refused_in_every_mode() {
        let world = world();
        let roots = &world.roots;
        let protected = [
            roots.account_root.join("openai").join("account.dpapi"),
            roots.account_root.join("openai").join("account.tmp-1f2e"),
            roots.account_root.join("claude").join("credentials.dpapi"),
            roots.account_root.join("claude").join(".credentials.json"),
            roots
                .account_root
                .join("claude")
                .join("projects")
                .join("x.jsonl"),
            roots.account_root.join("mcp-secrets.dpapi"),
            roots.account_root.join("mcp-credentials.dpapi"),
            roots
                .account_root
                .join("mcp-secrets.dpapi.corrupt-1763000000000"),
            roots.account_root.join("MCP-SECRETS.DPAPI"),
            roots.cwd.join("copied.dpapi"),
            world
                .elsewhere
                .join("profile")
                .join("Default")
                .join("Login Data"),
            world
                .elsewhere
                .join("profile")
                .join("Default")
                .join("Login Data-journal"),
            world
                .elsewhere
                .join("profile")
                .join("Default")
                .join("Login Data For Account"),
            world
                .elsewhere
                .join("profile")
                .join("Default")
                .join("Network")
                .join("Cookies"),
            world
                .elsewhere
                .join("profile")
                .join("Default")
                .join("Cookies-journal"),
            world.elsewhere.join("profile").join("Local State"),
        ];
        let ordinary = [
            roots.account_root.join("mcp-servers.json"),
            roots.account_root.join("openai-notes.txt"),
            roots.cwd.join("dpapi.md"),
            roots.cwd.join("my-cookies.txt"),
            roots.cwd.join("local state.txt"),
        ];
        for mode in MODES {
            let evaluator = of_mode(mode, roots);
            for path in &protected {
                for op in [FileOp::Read, FileOp::Write] {
                    assert_eq!(file(&evaluator, op, path), BY_POLICY, "{mode:?} {path:?}");
                }
            }
            for path in &ordinary {
                assert_eq!(
                    file(&evaluator, FileOp::Read, path),
                    ALLOW,
                    "{mode:?} {path:?}"
                );
            }
        }
        // A name Windows opens as the credential file is the credential file.
        if cfg!(windows) {
            let full = of_mode(PermissionMode::FullAccess, roots);
            let sealed = roots.account_root.join("mcp-secrets.dpapi");
            fs::write(&sealed, b"sealed").unwrap();
            for name in ["mcp-secrets.dpapi.", "MCP-SEC~1.DPA", "mcp-secrets.dpapi "] {
                let path = roots.account_root.join(name);
                if fs::metadata(&path).is_ok() {
                    assert_eq!(file(&full, FileOp::Read, &path), BY_POLICY, "{name}");
                }
            }
            assert_eq!(
                file(
                    &full,
                    FileOp::Read,
                    &roots.account_root.join("mcp-secrets.dpapi.")
                ),
                BY_POLICY
            );
        }
    }

    fn rules_with(lists: &[&str], rule: &Rule) -> PermissionRules {
        let mut rules = PermissionRules::default();
        for list in lists {
            match *list {
                "deny" => rules.deny.push(rule.clone()),
                "approved" => rules.approved.push(rule.clone()),
                "ask" => rules.ask.push(rule.clone()),
                "allow" => rules.allow.push(rule.clone()),
                other => panic!("{other}"),
            }
        }
        rules
    }

    #[test]
    fn rules_are_judged_deny_then_approved_then_ask_then_allow_then_default() {
        let world = world();
        let args = json!({});
        let request = PermissionRequest::Tool {
            name: "bash",
            args: &args,
        };
        let verdict = |rules: PermissionRules| {
            PermissionEvaluator::new(PermissionMode::Guard, &world.roots, rules).evaluate(&request)
        };
        let rule = Rule::tool("bash");
        // One list at a time.
        let alone = [
            ("deny", BY_RULE),
            ("approved", ALLOW),
            ("ask", ASK),
            ("allow", ALLOW),
        ];
        for (list, expected) in alone {
            assert_eq!(verdict(rules_with(&[list], &rule)), expected, "{list}");
        }
        // Every pair: the list that comes first in the order answers.
        for (first, (earlier, expected)) in alone.iter().enumerate() {
            for (later, _) in &alone[first + 1..] {
                assert_eq!(
                    verdict(rules_with(&[earlier, later], &rule)),
                    *expected,
                    "{earlier} before {later}"
                );
                assert_eq!(
                    verdict(rules_with(&[later, earlier], &rule)),
                    *expected,
                    "{earlier} before {later}"
                );
            }
        }
        assert_eq!(
            verdict(rules_with(&["deny", "approved", "ask", "allow"], &rule)),
            BY_RULE
        );
        // No rule matches: the default answers, and it is `allow` unless a
        // setting says otherwise.
        let other = Rule::tool("webfetch");
        for (default, expected) in [
            (None, ALLOW),
            (Some(RuleDefault::Allow), ALLOW),
            (Some(RuleDefault::Ask), ASK),
            (Some(RuleDefault::Deny), BY_RULE),
        ] {
            let mut rules = rules_with(&["deny", "ask"], &other);
            rules.default = default;
            assert_eq!(verdict(rules), expected, "{default:?}");
        }
        // A rule comes before the default, whatever the default is.
        let mut rules = rules_with(&["allow"], &rule);
        rules.default = Some(RuleDefault::Deny);
        assert_eq!(verdict(rules), ALLOW);

        // Globs, and a run that cannot ask.
        let rules = PermissionRules {
            deny: vec![Rule::tool("bash")],
            approved: vec![Rule::tool("webfetch"), Rule::tool("bash")],
            ask: vec![
                Rule::tool("mcp__*"),
                Rule::tool("webfetch"),
                Rule::tool("read_file"),
            ],
            allow: vec![Rule::tool("read_file"), Rule::tool("mcp__docs__*")],
            default: None,
        };
        let evaluator = PermissionEvaluator::new(PermissionMode::Guard, &world.roots, rules);
        let named = |name: &str| evaluator.evaluate(&PermissionRequest::Tool { name, args: &args });
        assert_eq!(named("bash"), BY_RULE);
        assert_eq!(named("webfetch"), ALLOW);
        assert_eq!(named("read_file"), ASK);
        assert_eq!(named("mcp__docs__search"), ASK);
        assert_eq!(named("get_time"), ALLOW);
        assert_eq!(
            evaluator.decide(&PermissionRequest::Tool {
                name: "read_file",
                args: &args
            }),
            BY_POLICY
        );
        assert_eq!(
            denial_message(&request, Path::new(""), DenySource::Rule),
            "Permission denied: tool 'bash' usage is blocked by rule"
        );
    }

    #[test]
    fn without_rules_every_mode_allows_and_full_access_adds_an_allow_rule_for_every_tool() {
        let world = world();
        let args = json!({});
        let requests = [
            PermissionRequest::Tool {
                name: "write_file",
                args: &args,
            },
            PermissionRequest::Network {
                url: "https://example.com/",
            },
            PermissionRequest::Browser {
                action: BrowserAction::Modify,
                url: "https://example.com/",
            },
            PermissionRequest::Computer,
        ];
        // The default of the three modes is `allow`: a read-only session
        // may act in the browser.
        for mode in MODES {
            let open = of_mode(mode, &world.roots);
            for request in &requests {
                assert_eq!(open.evaluate(request), ALLOW, "{mode:?}");
            }
        }
        // With a default that asks, only full access still runs tools
        // without a question: it has `tool: *` among its allow rules.
        let asking = PermissionRules {
            default: Some(RuleDefault::Ask),
            ..PermissionRules::default()
        };
        for (mode, tool, other) in [
            (PermissionMode::ReadOnly, ASK, ASK),
            (PermissionMode::Guard, ASK, ASK),
            (PermissionMode::FullAccess, ALLOW, ASK),
        ] {
            let evaluator = PermissionEvaluator::new(mode, &world.roots, asking.clone());
            assert_eq!(evaluator.evaluate(&requests[0]), tool, "{mode:?}");
            assert_eq!(evaluator.evaluate(&requests[1]), other, "{mode:?}");
            assert_eq!(evaluator.evaluate(&requests[2]), other, "{mode:?}");
        }
        // The rule of full access is an allow rule: an ask rule and a deny
        // rule still come first.
        let rules = PermissionRules {
            deny: vec![Rule::tool("bash")],
            ask: vec![Rule::tool("mcp__*")],
            ..PermissionRules::default()
        };
        let full = PermissionEvaluator::new(PermissionMode::FullAccess, &world.roots, rules);
        let named = |name: &str| full.evaluate(&PermissionRequest::Tool { name, args: &args });
        assert_eq!(named("bash"), BY_RULE);
        assert_eq!(named("mcp__docs__search"), ASK);
        assert_eq!(named("write_file"), ALLOW);
    }

    #[test]
    fn the_search_of_the_history_asks_in_every_mode_unless_a_rule_or_a_default_says_otherwise() {
        let world = world();
        let args = json!({});
        let judge = |evaluator: &PermissionEvaluator| {
            evaluator.evaluate(&PermissionRequest::Tool {
                name: HISTORY_SEARCH,
                args: &args,
            })
        };
        for mode in MODES {
            let evaluator = PermissionEvaluator::new(mode, &world.roots, Default::default());
            assert_eq!(judge(&evaluator), ASK, "{mode:?}");
            let allowing = PermissionRules {
                allow: vec![Rule::tool(HISTORY_SEARCH)],
                ..PermissionRules::default()
            };
            let evaluator = PermissionEvaluator::new(mode, &world.roots, allowing);
            assert_eq!(judge(&evaluator), ALLOW, "{mode:?}");
            let denying = PermissionRules {
                deny: vec![Rule::tool(HISTORY_SEARCH)],
                ..PermissionRules::default()
            };
            let evaluator = PermissionEvaluator::new(mode, &world.roots, denying);
            assert_eq!(judge(&evaluator), BY_RULE, "{mode:?}");
            let by_default = PermissionRules {
                default: Some(RuleDefault::Allow),
                ..PermissionRules::default()
            };
            let evaluator = PermissionEvaluator::new(mode, &world.roots, by_default);
            assert_eq!(judge(&evaluator), ALLOW, "{mode:?}");
            // A session that cannot be asked is refused.
            let evaluator = PermissionEvaluator::new(mode, &world.roots, Default::default());
            assert_eq!(
                evaluator.decide(&PermissionRequest::Tool {
                    name: HISTORY_SEARCH,
                    args: &args
                }),
                BY_POLICY,
                "{mode:?}"
            );
        }
        // Another tool of the same kind of name is not caught by it.
        let full =
            PermissionEvaluator::new(PermissionMode::FullAccess, &world.roots, Default::default());
        let other = PermissionRequest::Tool {
            name: "history_search_2",
            args: &args,
        };
        assert_eq!(full.evaluate(&other), ALLOW);
    }

    #[test]
    fn an_address_pattern_is_compared_with_the_address_the_host_name_the_host_and_the_origin() {
        let address = "https://Shop.Example.com:8443/cart?item=1";
        for (pattern, expected) in [
            // 1. the address itself
            ("https://Shop.Example.com:8443/cart?item=1", true),
            ("https://Shop.Example.com:8443/*", true),
            ("*cart*", true),
            // 2. the host name
            ("shop.example.com", true),
            ("*.example.com", true),
            ("SHOP.EXAMPLE.COM", true),
            ("example.com", false),
            // 3. the host, with its port
            ("shop.example.com:8443", true),
            ("*.example.com:8443", true),
            ("shop.example.com:443", false),
            // 4. the origin
            ("https://shop.example.com:8443", true),
            ("https://*.example.com:*", true),
            ("http://shop.example.com:8443", false),
            ("https://shop.example.com", false),
            ("", false),
        ] {
            assert_eq!(address_matches(pattern, address), expected, "{pattern}");
        }
        // Without a port the host is the host name and the origin has none.
        assert!(address_matches(
            "https://example.com",
            "https://example.com/a/b"
        ));
        assert!(address_matches("example.com", "https://example.com/a/b"));
        assert!(!address_matches("example.com", "https://example.org/"));
        // Something that is no address is compared as it is.
        assert!(address_matches("not an *", "not an address"));
        assert!(!address_matches("example.com", "not an address"));
        assert!(!address_matches("*.com", "about:blank"));

        let world = world();
        let rules = PermissionRules {
            deny: vec![
                Rule::Browser {
                    action: Some(BrowserAction::Download),
                    url: None,
                },
                Rule::Network {
                    url: "*.internal".into(),
                },
            ],
            ask: vec![Rule::Browser {
                action: None,
                url: Some("bank.example".into()),
            }],
            approved: vec![Rule::Browser {
                action: Some(BrowserAction::Read),
                url: Some("https://bank.example/help".into()),
            }],
            ..PermissionRules::default()
        };
        let evaluator = PermissionEvaluator::new(PermissionMode::Guard, &world.roots, rules);
        let browser = |action, url| evaluator.evaluate(&PermissionRequest::Browser { action, url });
        assert_eq!(
            browser(BrowserAction::Download, "https://a.example/f"),
            BY_RULE
        );
        assert_eq!(
            browser(BrowserAction::Modify, "https://bank.example/home"),
            ASK
        );
        assert_eq!(
            browser(BrowserAction::Read, "https://bank.example/home"),
            ASK
        );
        // The approved rule names one address and one action.
        assert_eq!(
            browser(BrowserAction::Read, "https://bank.example/help"),
            ALLOW
        );
        assert_eq!(
            browser(BrowserAction::Modify, "https://bank.example/help"),
            ASK
        );
        assert_eq!(browser(BrowserAction::Modify, "https://a.example/"), ALLOW);
        let network = |url| evaluator.evaluate(&PermissionRequest::Network { url });
        assert_eq!(network("https://db.internal/x"), BY_RULE);
        assert_eq!(network("https://example.com/"), ALLOW);
        // A rule of one type says nothing about a request of another.
        assert_eq!(
            evaluator.evaluate(&PermissionRequest::Tool {
                name: "bank.example",
                args: &json!({})
            }),
            ALLOW
        );
        assert_eq!(evaluator.evaluate(&PermissionRequest::Computer), ALLOW);
    }

    #[test]
    fn a_tool_rule_may_name_arguments() {
        let world = world();
        let with = |matcher: ArgMatch| Rule::Tool {
            name: "bash".into(),
            args: BTreeMap::from([("command".to_owned(), matcher)]),
        };
        let verdict = |rules: PermissionRules, args: Value| {
            PermissionEvaluator::new(PermissionMode::Guard, &world.roots, rules).evaluate(
                &PermissionRequest::Tool {
                    name: "bash",
                    args: &args,
                },
            )
        };
        let exact = with(ArgMatch::Eq(json!("ls")));
        assert_eq!(
            verdict(rules_with(&["deny"], &exact), json!({"command": "ls"})),
            BY_RULE
        );
        assert_eq!(
            verdict(rules_with(&["deny"], &exact), json!({"command": "ls -la"})),
            ALLOW
        );
        assert_eq!(verdict(rules_with(&["deny"], &exact), json!({})), ALLOW);
        // A regular expression cannot be evaluated here: it counts as a
        // match where that is the careful answer and as none elsewhere.
        let pattern = with(ArgMatch::Regex("^rm ".into()));
        let args = json!({"command": "echo"});
        assert_eq!(
            verdict(rules_with(&["deny"], &pattern), args.clone()),
            BY_RULE
        );
        assert_eq!(verdict(rules_with(&["ask"], &pattern), args.clone()), ASK);
        let mut rules = rules_with(&["approved", "allow"], &pattern);
        rules.default = Some(RuleDefault::Ask);
        assert_eq!(verdict(rules, args), ASK);
        // The shapes in a settings file.
        assert_eq!(
            serde_json::to_value(&exact).unwrap(),
            json!({"type": "tool", "name": "bash", "args": {"command": {"eq": "ls"}}})
        );
        assert_eq!(
            serde_json::from_value::<Rule>(
                json!({"type": "tool", "name": "bash", "args": {"command": {"regex": "^rm "}}})
            )
            .unwrap(),
            pattern
        );
    }

    #[test]
    fn layers_are_merged_lists_joined_and_single_values_replaced() {
        let world = world();
        let roots = &world.roots;
        let shared = world.elsewhere.join("shared");
        let scratch = world.elsewhere.join("scratch");
        let granted = world.elsewhere.join("granted");
        for dir in [&shared, &scratch, &granted] {
            fs::create_dir_all(dir).unwrap();
        }
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let account = PermissionConfig {
            rules: PermissionRules {
                ask: vec![Rule::tool("mcp__*"), Rule::tool("write_file")],
                allow: vec![Rule::tool("read_file")],
                default: Some(RuleDefault::Ask),
                ..PermissionRules::default()
            },
            file: FileSettings {
                readable_roots: vec![text(&shared)],
                writable_roots: vec![text(&scratch)],
                outside_read: Some(Outside::Deny),
                outside_write: None,
            },
        };
        let session = PermissionConfig {
            rules: PermissionRules {
                approved: vec![Rule::tool("write_file")],
                deny: vec![Rule::tool("mcp__mail__send")],
                // The same rule again is not kept twice.
                ask: vec![Rule::tool("mcp__*")],
                default: Some(RuleDefault::Allow),
                ..PermissionRules::default()
            },
            file: FileSettings {
                readable_roots: vec![text(&shared).to_uppercase(), text(&granted)],
                writable_roots: vec![text(&granted)],
                outside_read: None,
                outside_write: Some(Outside::Deny),
            },
        };
        let mut merged = account.clone();
        merged.merge(&session);
        assert_eq!(merged.rules.ask.len(), 2);
        assert_eq!(merged.rules.approved, [Rule::tool("write_file")]);
        assert_eq!(merged.rules.default, Some(RuleDefault::Allow));
        assert_eq!(
            merged.file.readable_roots.len(),
            if cfg!(windows) { 2 } else { 3 }
        );
        assert_eq!(merged.file.writable_roots, [text(&scratch), text(&granted)]);
        assert_eq!(merged.file.outside_read, Some(Outside::Deny));
        assert_eq!(merged.file.outside_write, Some(Outside::Deny));
        // Merging with nothing changes nothing.
        let mut same = merged.clone();
        same.merge(&PermissionConfig::default());
        assert_eq!(same, merged);
        assert!(PermissionConfig::default().is_empty());
        assert!(!merged.is_empty());

        let args = json!({});
        let tool = |evaluator: &PermissionEvaluator, name: &str| {
            evaluator.evaluate(&PermissionRequest::Tool { name, args: &args })
        };
        // The account layer alone, then with the session over it.
        let account_only = PermissionEvaluator::layered(PermissionMode::Guard, roots, &[&account]);
        assert_eq!(tool(&account_only, "write_file"), ASK);
        assert_eq!(tool(&account_only, "get_time"), ASK);
        assert_eq!(tool(&account_only, "read_file"), ALLOW);
        let both =
            PermissionEvaluator::layered(PermissionMode::Guard, roots, &[&account, &session]);
        assert_eq!(tool(&both, "write_file"), ALLOW);
        assert_eq!(tool(&both, "mcp__mail__send"), BY_RULE);
        assert_eq!(tool(&both, "mcp__docs__search"), ASK);
        assert_eq!(tool(&both, "get_time"), ALLOW);

        // Files: the folders of both layers join those of the mode.
        assert_eq!(file(&both, FileOp::Read, &shared.join("a.txt")), ALLOW);
        assert_eq!(file(&both, FileOp::Write, &shared.join("a.txt")), BY_RULE);
        assert_eq!(file(&both, FileOp::Write, &scratch.join("a.txt")), ALLOW);
        assert_eq!(file(&both, FileOp::Read, &scratch.join("a.txt")), BY_RULE);
        assert_eq!(file(&both, FileOp::Write, &granted.join("a.txt")), ALLOW);
        assert_eq!(file(&both, FileOp::Read, &granted.join("a.txt")), ALLOW);
        assert_eq!(
            file(&both, FileOp::Read, &world.elsewhere.join("x.txt")),
            BY_RULE
        );
        assert_eq!(file(&both, FileOp::Read, &roots.cwd.join("a.txt")), ALLOW);
        // The fixed rules are above every layer.
        assert_eq!(
            file(
                &both,
                FileOp::Write,
                &roots.session_dir.join("session.json")
            ),
            BY_POLICY
        );
        let greedy = PermissionConfig {
            file: FileSettings {
                writable_roots: vec![text(&roots.account_root), text(&world.elsewhere)],
                readable_roots: vec![text(&roots.account_root.join("openai"))],
                ..FileSettings::default()
            },
            ..PermissionConfig::default()
        };
        let widened = PermissionEvaluator::layered(PermissionMode::Guard, roots, &[&greedy]);
        assert_eq!(
            file(
                &widened,
                FileOp::Write,
                &roots.account_root.join("workspace.json")
            ),
            BY_POLICY
        );
        assert_eq!(
            file(
                &widened,
                FileOp::Read,
                &roots.account_root.join("openai").join("account.dpapi")
            ),
            BY_POLICY
        );
        assert_eq!(
            file(&widened, FileOp::Write, &world.elsewhere.join("x.txt")),
            ALLOW
        );

        // A read-only session reads the added folders and writes nowhere;
        // a setting may turn its refusal outside into a question for reads
        // only.
        let asking = PermissionConfig {
            file: FileSettings {
                writable_roots: vec![text(&scratch)],
                outside_read: Some(Outside::Ask),
                outside_write: Some(Outside::Ask),
                ..FileSettings::default()
            },
            ..PermissionConfig::default()
        };
        let read_only =
            PermissionEvaluator::layered(PermissionMode::ReadOnly, roots, &[&account, &asking]);
        assert_eq!(file(&read_only, FileOp::Read, &shared.join("a.txt")), ALLOW);
        assert_eq!(
            file(&read_only, FileOp::Write, &scratch.join("a.txt")),
            BY_MODE
        );
        assert_eq!(
            file(&read_only, FileOp::Write, &world.elsewhere.join("x.txt")),
            BY_MODE
        );
        assert_eq!(
            file(&read_only, FileOp::Read, &world.elsewhere.join("x.txt")),
            ASK
        );
        // A relative folder of a setting is not a folder.
        let relative = PermissionConfig {
            file: FileSettings {
                writable_roots: vec!["elsewhere".into(), String::new()],
                ..FileSettings::default()
            },
            ..PermissionConfig::default()
        };
        let guard = PermissionEvaluator::layered(PermissionMode::Guard, roots, &[&relative]);
        assert_eq!(
            file(&guard, FileOp::Write, &world.elsewhere.join("x.txt")),
            ASK
        );
    }

    #[test]
    fn an_answer_is_remembered_as_a_folder_or_as_a_rule() {
        let world = world();
        let roots = &world.roots;
        let folder = world.elsewhere.join("reports");
        fs::create_dir_all(&folder).unwrap();
        let mut session = PermissionConfig::default();
        let guard = |session: &PermissionConfig| {
            PermissionEvaluator::layered(PermissionMode::Guard, roots, &[session])
        };
        assert_eq!(
            file(&guard(&session), FileOp::Write, &folder.join("a.txt")),
            ASK
        );
        // A file: its folder, for reading or for writing.
        assert!(session.remember_folder(FileOp::Write, &folder));
        assert!(!session.remember_folder(FileOp::Write, &folder));
        let evaluator = guard(&session);
        assert_eq!(
            file(&evaluator, FileOp::Write, &folder.join("a.txt")),
            ALLOW
        );
        assert_eq!(
            file(&evaluator, FileOp::Write, &folder.join("sub").join("b.txt")),
            ALLOW
        );
        assert_eq!(file(&evaluator, FileOp::Read, &folder.join("a.txt")), ASK);
        assert_eq!(
            file(&evaluator, FileOp::Write, &world.elsewhere.join("x.txt")),
            ASK
        );
        assert!(session.remember_folder(FileOp::Read, &folder));
        assert_eq!(
            file(&guard(&session), FileOp::Read, &folder.join("a.txt")),
            ALLOW
        );

        // A tool, an address in the browser and one on the network: the
        // request itself, approved or denied.
        let asking = PermissionRules {
            default: Some(RuleDefault::Ask),
            ..PermissionRules::default()
        };
        let account = PermissionConfig {
            rules: asking,
            ..PermissionConfig::default()
        };
        let args = json!({});
        let verdicts = |session: &PermissionConfig| {
            let evaluator =
                PermissionEvaluator::layered(PermissionMode::Guard, roots, &[&account, session]);
            [
                evaluator.evaluate(&PermissionRequest::Tool {
                    name: "webfetch",
                    args: &args,
                }),
                evaluator.evaluate(&PermissionRequest::Browser {
                    action: BrowserAction::Modify,
                    url: "https://shop.example/cart",
                }),
                evaluator.evaluate(&PermissionRequest::Browser {
                    action: BrowserAction::Modify,
                    url: "https://shop.example/pay",
                }),
                evaluator.evaluate(&PermissionRequest::Browser {
                    action: BrowserAction::Read,
                    url: "https://shop.example/cart",
                }),
                evaluator.evaluate(&PermissionRequest::Network {
                    url: "https://api.example/v1",
                }),
            ]
        };
        assert_eq!(verdicts(&session), [ASK; 5]);
        assert!(session.remember_rule(true, Rule::tool("webfetch")));
        assert!(!session.remember_rule(true, Rule::tool("webfetch")));
        assert!(session.remember_rule(
            true,
            Rule::Browser {
                action: Some(BrowserAction::Modify),
                url: Some("https://shop.example/cart".into()),
            }
        ));
        assert!(session.remember_rule(
            false,
            Rule::Network {
                url: "https://api.example/v1".into(),
            }
        ));
        // The browser rule is the whole address and the action asked for.
        assert_eq!(verdicts(&session), [ALLOW, ALLOW, ASK, ASK, BY_RULE]);
        // A denied tool wins over an approval given earlier.
        assert!(session.remember_rule(false, Rule::tool("webfetch")));
        assert_eq!(verdicts(&session)[0], BY_RULE);

        // What `session.json` keeps, and that it reads back the same.
        let stored = serde_json::to_value(&session).unwrap();
        assert_eq!(
            stored["rules"]["approved"],
            json!([
                {"type": "tool", "name": "webfetch"},
                {"type": "browser", "action": "modify", "url": "https://shop.example/cart"}
            ])
        );
        assert_eq!(
            stored["rules"]["deny"],
            json!([
                {"type": "network", "url": "https://api.example/v1"},
                {"type": "tool", "name": "webfetch"}
            ])
        );
        assert_eq!(
            stored["file"],
            json!({"readable_roots": [folder.to_string_lossy()],
                "writable_roots": [folder.to_string_lossy()]})
        );
        assert_eq!(
            serde_json::from_value::<PermissionConfig>(stored).unwrap(),
            session
        );
        // A file without the newer fields is an empty layer.
        assert_eq!(
            serde_json::from_value::<PermissionConfig>(json!({})).unwrap(),
            PermissionConfig::default()
        );
    }

    #[test]
    fn a_glob_star_matches_any_run_of_characters() {
        for (pattern, text, expected) in [
            ("bash", "bash", true),
            ("bash", "bash2", false),
            ("mcp__*", "mcp__a__b", true),
            ("mcp__*", "mcp_a", false),
            ("*", "", true),
            ("*", "anything", true),
            ("a*c*e", "abcde", true),
            ("a*c*e", "abcdf", false),
            ("*.dpapi", "x.dpapi", true),
            ("", "", true),
            ("", "x", false),
            ("a**b", "ab", true),
        ] {
            assert_eq!(glob_match(pattern, text), expected, "{pattern} {text}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_known_folders_of_this_user_are_absolute() {
        let folders = KnownFolders::system();
        assert!(folders.home.is_some());
        assert!(folders.desktop.is_some());
        for folder in [
            folders.downloads,
            folders.documents,
            folders.home,
            folders.desktop,
        ]
        .into_iter()
        .flatten()
        {
            assert!(folder.is_absolute());
        }
    }

    #[test]
    fn the_folder_uploads_wait_in_is_refused_in_every_mode_whatever_a_setting_says() {
        let world = world();
        let roots = &world.roots;
        let data_dir = roots.data_dir.clone().unwrap();
        let staging = data_dir.join("ai-staging");
        fs::create_dir_all(staging.join("0123456789ab")).unwrap();
        fs::write(staging.join("0123456789ab").join("a.txt"), "x").unwrap();
        let inside = [
            staging.join("0123456789ab").join("a.txt"),
            staging.join("new.txt"),
            staging.join("AI-STAGING-CASE").join("..").join("x.txt"),
            staging.clone(),
        ];
        // A folder that only begins with the same name is another folder.
        let beside = data_dir.join("ai-staging-notes").join("a.txt");
        for mode in MODES {
            let evaluator = of_mode(mode, roots);
            for path in &inside {
                for op in [FileOp::Read, FileOp::Write] {
                    assert_eq!(
                        file(&evaluator, op, &crate::agent_rt::paths::normalize(path)),
                        BY_POLICY,
                        "{mode:?} {op:?} {}",
                        path.display()
                    );
                }
            }
            assert_ne!(
                file(&evaluator, FileOp::Read, &beside),
                BY_POLICY,
                "{mode:?}"
            );
        }
        // Naming it in a setting opens nothing.
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let granted = PermissionEvaluator::layered(
            PermissionMode::Guard,
            roots,
            &[&PermissionConfig {
                rules: PermissionRules::default(),
                file: FileSettings {
                    readable_roots: vec![text(&staging), text(&data_dir)],
                    writable_roots: vec![text(&staging)],
                    ..FileSettings::default()
                },
            }],
        );
        assert_eq!(file(&granted, FileOp::Read, &inside[0]), BY_POLICY);
        assert_eq!(file(&granted, FileOp::Write, &inside[1]), BY_POLICY);
        assert_eq!(file(&granted, FileOp::Read, &beside), ALLOW);
        // Without a data directory there is no such folder to close.
        let bare = of_mode(
            PermissionMode::FullAccess,
            &FileRoots {
                data_dir: None,
                ..roots.clone()
            },
        );
        assert_eq!(file(&bare, FileOp::Read, &inside[0]), ALLOW);
    }

    #[test]
    fn naruvault_executable_extensions_ads_and_system_dirs_are_hard_blocked_by_policy() {
        let world = world();
        let roots = &world.roots;

        // 1. `.naruvault` variants (case, trailing dots/spaces, ADS, backup suffixes)
        for vault_name in [
            "backup.naruvault",
            "EXPORT.NARUVAULT",
            "vault.naruvault.",
            "vault.naruvault. . ",
            "vault.naruvault:Zone.Identifier",
            "vault.naruvault.corrupt-123",
            ".credentials.json",
            ".CREDENTIALS.JSON.",
        ] {
            assert!(is_protected_name(vault_name), "{vault_name}");
            let target = roots.cwd.join(vault_name);
            for mode in MODES {
                let evaluator = of_mode(mode, roots);
                assert_eq!(
                    evaluator.evaluate(&PermissionRequest::File {
                        op: FileOp::Read,
                        path: &target,
                    }),
                    BY_POLICY,
                    "{mode:?} read {vault_name}"
                );
                assert_eq!(
                    evaluator.evaluate(&PermissionRequest::File {
                        op: FileOp::Write,
                        path: &target,
                    }),
                    BY_POLICY,
                    "{mode:?} write {vault_name}"
                );
            }
        }

        // 2. All 13 executable/script extensions + normalization tricks (`.exe.`, spaces, `:ads`)
        for ext in BLOCKED_EXECUTABLE_EXTENSIONS {
            let variants = [
                format!("payload.{ext}"),
                format!("PAYLOAD.{}", ext.to_uppercase()),
                format!("dropper.{ext}."),
                format!("dropper.{ext}. . "),
                format!("dropper.{ext}:zone"),
                format!("dropper.{ext} .:stream"),
            ];
            for name in &variants {
                let path = roots.session_dir.join("artifacts").join(name);
                assert_eq!(
                    blocked_executable_extension(&path).as_deref(),
                    Some(ext),
                    "{name}"
                );
                for mode in MODES {
                    let evaluator = of_mode(mode, roots);
                    assert_eq!(
                        evaluator.evaluate(&PermissionRequest::File {
                            op: FileOp::Write,
                            path: &path,
                        }),
                        BY_POLICY,
                        "{mode:?} {name}"
                    );
                }
            }
        }

        // Ordinary source/text files (including `.exe.txt`) are not treated as executables;
        // reading an existing `.ps1` build script inside `cwd` stays allowed, while ADS is blocked.
        let ps1_in_cwd = roots.cwd.join("build.ps1");
        let full = of_mode(PermissionMode::FullAccess, roots);
        let guard = of_mode(PermissionMode::Guard, roots);
        assert_eq!(file(&guard, FileOp::Read, &ps1_in_cwd), ALLOW);
        assert_eq!(file(&full, FileOp::Write, &ps1_in_cwd), BY_POLICY);
        assert_eq!(
            file(&guard, FileOp::Write, &roots.cwd.join("notes.exe.txt")),
            ALLOW
        );
        let ads_text = roots.cwd.join("benign.txt:hidden");
        assert_eq!(
            full.evaluate(&PermissionRequest::File {
                op: FileOp::Read,
                path: &ads_text,
            }),
            BY_POLICY
        );

        // 3. OS system folders (`%SystemRoot%`, `%ProgramFiles%`, `%ProgramFiles(x86)%`)
        #[cfg(windows)]
        {
            let mut sys_targets = Vec::new();
            for var in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)"] {
                if let Some(dir) = std::env::var_os(var) {
                    let base = PathBuf::from(dir);
                    if base.is_absolute() {
                        sys_targets.push(base.join("System32").join("evil.txt"));
                        sys_targets.push(base.join("probe.log"));
                    }
                }
            }
            assert!(!sys_targets.is_empty());
            // Even when explicitly added to readable/writable roots in FullAccess or Guard,
            // OS system directories are always denied by `DenySource::Policy`.
            for target in &sys_targets {
                assert!(is_system_directory(target), "{}", target.display());
                for mode in MODES {
                    let evaluator = of_mode(mode, roots);
                    for op in [FileOp::Read, FileOp::Write] {
                        assert_eq!(
                            evaluator.evaluate(&PermissionRequest::File { op, path: target }),
                            BY_POLICY,
                            "{mode:?} {op:?} {}",
                            target.display()
                        );
                    }
                }
            }
        }
    }
}
