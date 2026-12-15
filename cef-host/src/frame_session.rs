//! Atomic persistence for custom CEF Views frame session state (`<profile>/naru/frame-session.json`).
//!
//! Stores open tabs, pin state, split view pair, layout flags, window geometry, and 2x3 bookmark
//! tiles. Never called for private (off-the-record) windows. Uses manual `serde_json::Value`
//! serialization so `cef-host` preserves `--offline --locked` without adding a `serde` derive dep.

use crate::config;
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Condvar, Mutex, OnceLock,
    },
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const FRAME_SESSION_FILE: &str = "frame-session.json";
pub(crate) const SESSION_VERSION: u32 = 1;
pub(crate) const MAX_SESSION_BYTES: usize = 256 * 1024;
pub(crate) const MAX_SAVED_TABS: usize = 64;
pub(crate) const MAX_SAVED_BOOKMARKS: usize = 12;
pub(crate) const MAX_TAB_GROUPS: usize = 24;
pub(crate) const DEFAULT_SIDEBAR_WIDTH: i32 = 256;
pub(crate) const MIN_SIDEBAR_WIDTH: i32 = 160;
pub(crate) const MAX_SIDEBAR_WIDTH: i32 = 480;
pub(crate) const DEFAULT_SIDEPANEL_WIDTH: i32 = 420;
pub(crate) const MIN_SIDEPANEL_WIDTH: i32 = 280;
pub(crate) const MAX_SIDEPANEL_WIDTH: i32 = 720;
pub(crate) const DEFAULT_SPLIT_RATIO: i32 = 50;
pub(crate) const MIN_SPLIT_RATIO: i32 = 25;
pub(crate) const MAX_SPLIT_RATIO: i32 = 75;
const MAX_URL_BYTES: usize = 4096;
const MAX_TEXT_CHARS: usize = 160;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static NEXT_SAVE_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn clamp_sidebar_width(width: i32) -> i32 {
    width.clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH)
}

pub(crate) fn clamp_sidepanel_width(width: i32) -> i32 {
    width.clamp(MIN_SIDEPANEL_WIDTH, MAX_SIDEPANEL_WIDTH)
}

pub(crate) fn clamp_split_ratio(ratio: i32) -> i32 {
    ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)
}

pub(crate) fn is_allowed_group_color(color: &str) -> bool {
    matches!(
        color,
        "slate" | "blue" | "teal" | "green" | "amber" | "rose" | "violet"
    )
}

pub(crate) fn sanitize_group_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 48 {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

pub(crate) fn clamp_group_title(raw: &str) -> String {
    clamp_text(raw, 40)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedWindowState {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
    pub sidebar_collapsed: bool,
    pub sidepanel_open: bool,
    pub dark_theme: bool,
    pub sidebar_width: i32,
    pub sidepanel_width: i32,
    pub split_ratio: i32,
    pub bookmarks_bar_visible: bool,
}

impl Default for SavedWindowState {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: 1380,
            height: 880,
            maximized: false,
            sidebar_collapsed: false,
            sidepanel_open: false,
            dark_theme: false,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            sidepanel_width: DEFAULT_SIDEPANEL_WIDTH,
            split_ratio: DEFAULT_SPLIT_RATIO,
            bookmarks_bar_visible: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedTabGroup {
    pub id: String,
    pub title: String,
    pub color: String,
    pub collapsed: bool,
}

impl SavedTabGroup {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "title": self.title,
            "color": self.color,
            "collapsed": self.collapsed,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedTab {
    pub url: String,
    pub title: String,
    pub custom_title: Option<String>,
    pub pinned: bool,
    pub group_id: Option<String>,
    pub sleeping: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedBookmarkTile {
    pub id: String,
    pub label: String,
    pub url: String,
}

impl SavedBookmarkTile {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "label": self.label,
            "url": self.url,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FrameSession {
    pub version: u32,
    pub window: SavedWindowState,
    pub active_index: usize,
    pub split_index: Option<usize>,
    pub tabs: Vec<SavedTab>,
    pub tab_groups: Vec<SavedTabGroup>,
    pub bookmarks: Vec<SavedBookmarkTile>,
}

impl Default for FrameSession {
    fn default() -> Self {
        Self {
            version: SESSION_VERSION,
            window: SavedWindowState::default(),
            active_index: 0,
            split_index: None,
            tabs: Vec::new(),
            tab_groups: Vec::new(),
            bookmarks: default_bookmarks(),
        }
    }
}

pub(crate) fn default_bookmarks() -> Vec<SavedBookmarkTile> {
    let origin = config::shell_origin();
    vec![
        SavedBookmarkTile {
            id: "github".to_string(),
            label: "GitHub".to_string(),
            url: "https://github.com".to_string(),
        },
        SavedBookmarkTile {
            id: "youtube".to_string(),
            label: "YouTube".to_string(),
            url: "https://www.youtube.com".to_string(),
        },
        SavedBookmarkTile {
            id: "naver".to_string(),
            label: "Naver".to_string(),
            url: "https://www.naver.com".to_string(),
        },
        SavedBookmarkTile {
            id: "google".to_string(),
            label: "Google".to_string(),
            url: "https://www.google.com".to_string(),
        },
        SavedBookmarkTile {
            id: "vault".to_string(),
            label: "Naru Vault".to_string(),
            url: format!("{origin}/vault.html"),
        },
        SavedBookmarkTile {
            id: "chat".to_string(),
            label: "Naru Chat".to_string(),
            url: format!("{origin}/conversation.html"),
        },
    ]
}

pub(crate) fn session_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("naru").join(FRAME_SESSION_FILE)
}

/// User-browsable Naru internal pages (excludes internal chrome panes like frame-shell/sidepanel).
const ALLOWED_NARU_USER_PAGES: &[&str] = &[
    "newtab.html",
    "conversation.html",
    "vault.html",
    "settings.html",
    "tasks.html",
    "routines.html",
    "context-activity.html",
    "cloud-sync.html",
    "profiles.html",
    "device-management.html",
    "remote-tasks.html",
    "history-visits.html",
    "download-queue.html",
    "tab-tidy.html",
    "bookmark-transfer.html",
    "browser-import.html",
    "usage-report.html",
    "durable-downloads.html",
    "terminal.html",
    "startup-settings.html",
    "privacy-filter.html",
    "password-generator.html",
    "profile-cli.html",
    "conversation-share.html",
];

/// Validates relative extension page names (SSOT shared by `open_naru_page` and session URL filters).
pub(crate) fn is_allowed_naru_user_page_rel(raw: &str) -> bool {
    if raw.is_empty()
        || raw.len() > 256
        || raw.starts_with('/')
        || raw.contains("..")
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
    {
        return false;
    }
    let base = raw.split(['?', '#']).next().unwrap_or("");
    ALLOWED_NARU_USER_PAGES.contains(&base)
}

/// Validates internal Naru extension URLs permitted inside user tabs, bookmarks, and persisted sessions.
/// Excludes host chrome shells (`frame-shell.html`, `sidepanel.html`, `minichat.html`).
pub(crate) fn is_allowed_naru_user_extension_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES || trimmed.chars().any(char::is_control) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    if parsed.scheme() != "chrome-extension"
        || parsed.host_str() != Some(config::SHELL_EXTENSION_ID)
    {
        return false;
    }
    let Some(rel) = parsed.path().strip_prefix('/') else {
        return false;
    };
    is_allowed_naru_user_page_rel(rel)
}

/// Returns true for transient Naru configuration tabs (`settings.html`, `startup-settings.html`)
/// that should not automatically reopen as the initial landing screen across restarts when
/// restoring a previous session.
pub(crate) fn is_transient_settings_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES || trimmed.chars().any(char::is_control) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    let protected_settings = parsed.query().is_none()
        && matches!((parsed.path(), parsed.fragment()),
            ("/vault.html", Some("settings-passwords"))
            | ("/context-activity.html", Some("settings-context")));
    parsed.scheme() == "chrome-extension"
        && parsed.host_str() == Some(config::SHELL_EXTENSION_ID)
        && parsed.port().is_none() && parsed.username().is_empty() && parsed.password().is_none()
        && (matches!(parsed.path(), "/settings.html" | "/startup-settings.html") || protected_settings)
}

/// Filters transient settings/setup tabs out of a restored session snapshot and remaps
/// `active_index` / `split_index` onto surviving tabs. Returns `None` if no non-settings tabs
/// remain so startup opens the normal default/new-tab page instead of trapping the user in Settings.
pub(crate) fn sanitize_restored_session(session: &FrameSession) -> Option<FrameSession> {
    let mut kept: Vec<(usize, SavedTab)> = Vec::with_capacity(session.tabs.len());
    for (idx, tab) in session.tabs.iter().enumerate() {
        if !is_transient_settings_url(&tab.url) {
            kept.push((idx, tab.clone()));
        }
    }
    if kept.is_empty() {
        return None;
    }
    let active_index = kept
        .iter()
        .position(|(old_idx, _)| *old_idx == session.active_index)
        .or_else(|| {
            kept.iter()
                .rposition(|(old_idx, _)| *old_idx < session.active_index)
        })
        .unwrap_or(0);
    let split_index = session
        .split_index
        .and_then(|s_idx| kept.iter().position(|(old_idx, _)| *old_idx == s_idx))
        .filter(|&new_idx| new_idx != active_index);

    Some(FrameSession {
        version: session.version,
        window: session.window.clone(),
        active_index,
        split_index,
        tabs: kept.into_iter().map(|(_, tab)| tab).collect(),
        tab_groups: session.tab_groups.clone(),
        bookmarks: session.bookmarks.clone(),
    })
}

/// Validates persisted tab and bookmark URLs. Blocks script/data/local file schemes and internal panes.
pub(crate) fn is_allowed_session_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES {
        return false;
    }
    if trimmed.chars().any(char::is_control) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "about:blank" {
        return true;
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return url::Url::parse(trimmed).is_ok();
    }
    if lower.starts_with("chrome-extension://") {
        return is_allowed_naru_user_extension_url(trimmed);
    }
    false
}

fn clamp_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|ch| !ch.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn is_reparse_metadata(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

fn has_reparse_point(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    is_reparse_metadata(&meta)
}

fn preserve_corrupt_file(path: &Path) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let backup = path.with_file_name(format!("frame-session.corrupt-{secs}-{seq}.json"));
    if let Err(err) = fs::rename(path, &backup) {
        config::host_log(&format!(
            "frame_session: failed to preserve corrupt session {}: {err}",
            path.display()
        ));
    } else {
        config::host_log(&format!(
            "frame_session: preserved corrupt session as {}",
            backup.display()
        ));
    }
}

fn read_bounded_session(path: &Path) -> Result<Vec<u8>, ReadFault> {
    if has_reparse_point(path) {
        return Err(ReadFault::UnsafePath);
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(ReadFault::NotFound),
        Err(_) => return Err(ReadFault::Io),
    };
    let meta = file.metadata().map_err(|_| ReadFault::UnsafePath)?;
    if is_reparse_metadata(&meta) || !meta.is_file() {
        return Err(ReadFault::UnsafePath);
    }
    if meta.len() > MAX_SESSION_BYTES as u64 {
        return Err(ReadFault::Corrupt);
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(MAX_SESSION_BYTES) + 1);
    (&mut file)
        .take((MAX_SESSION_BYTES as u64) + 1)
        .read_to_end(&mut buf)
        .map_err(|_| ReadFault::Io)?;
    if buf.len() > MAX_SESSION_BYTES {
        return Err(ReadFault::Corrupt);
    }
    Ok(buf)
}

enum ReadFault {
    NotFound,
    UnsafePath,
    Io,
    Corrupt,
}

fn parse_session_json(bytes: &[u8]) -> Result<FrameSession, ()> {
    let json_bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let root: serde_json::Value = serde_json::from_slice(json_bytes).map_err(|_| ())?;
    let obj = root.as_object().ok_or(())?;
    let version = obj
        .get("version")
        .and_then(|v| v.as_u64())
        .ok_or(())?;
    if version != u64::from(SESSION_VERSION) {
        return Err(());
    }

    let mut window = SavedWindowState::default();
    if let Some(win_obj) = obj.get("window").and_then(|v| v.as_object()) {
        window.x = win_obj
            .get("x")
            .and_then(|v| v.as_i64())
            .and_then(|v| i32::try_from(v).ok())
            .map(|v| v.clamp(-2000, 7680));
        window.y = win_obj
            .get("y")
            .and_then(|v| v.as_i64())
            .and_then(|v| i32::try_from(v).ok())
            .map(|v| v.clamp(-2000, 4320));
        window.width = win_obj
            .get("width")
            .and_then(|v| v.as_i64())
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(window.width)
            .clamp(720, 3840);
        window.height = win_obj
            .get("height")
            .and_then(|v| v.as_i64())
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(window.height)
            .clamp(520, 2160);
        window.maximized = win_obj
            .get("maximized")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        window.sidebar_collapsed = win_obj
            .get("sidebar_collapsed")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        window.sidepanel_open = win_obj
            .get("sidepanel_open")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        window.dark_theme = win_obj
            .get("dark_theme")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        window.sidebar_width = win_obj
            .get("sidebar_width")
            .and_then(|v| v.as_i64())
            .and_then(|v| i32::try_from(v).ok())
            .map(clamp_sidebar_width)
            .unwrap_or(DEFAULT_SIDEBAR_WIDTH);
        window.sidepanel_width = win_obj
            .get("sidepanel_width")
            .and_then(|v| v.as_i64())
            .and_then(|v| i32::try_from(v).ok())
            .map(clamp_sidepanel_width)
            .unwrap_or(DEFAULT_SIDEPANEL_WIDTH);
        window.split_ratio = win_obj
            .get("split_ratio")
            .and_then(|v| v.as_i64())
            .and_then(|v| i32::try_from(v).ok())
            .map(clamp_split_ratio)
            .unwrap_or(DEFAULT_SPLIT_RATIO);
        window.bookmarks_bar_visible = win_obj
            .get("bookmarks_bar_visible")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    }

    let mut tab_groups = Vec::new();
    let mut valid_group_ids = std::collections::HashSet::new();
    if let Some(arr) = obj.get("tab_groups").and_then(|v| v.as_array()) {
        for item in arr.iter().take(MAX_TAB_GROUPS) {
            let Some(g_obj) = item.as_object() else {
                continue;
            };
            let Some(id) = g_obj.get("id").and_then(|v| v.as_str()).and_then(sanitize_group_id) else {
                continue;
            };
            if !valid_group_ids.insert(id.clone()) {
                continue;
            }
            let raw_title = g_obj.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let title = clamp_group_title(raw_title);
            let title = if title.is_empty() {
                "그룹".to_string()
            } else {
                title
            };
            let color = g_obj
                .get("color")
                .and_then(|v| v.as_str())
                .filter(|c| is_allowed_group_color(c))
                .unwrap_or("slate")
                .to_string();
            let collapsed = g_obj
                .get("collapsed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            tab_groups.push(SavedTabGroup {
                id,
                title,
                color,
                collapsed,
            });
        }
    }

    let mut tabs = Vec::new();
    if let Some(arr) = obj.get("tabs").and_then(|v| v.as_array()) {
        for item in arr.iter().take(MAX_SAVED_TABS) {
            let Some(tab_obj) = item.as_object() else {
                continue;
            };
            let Some(url) = tab_obj.get("url").and_then(|v| v.as_str()) else {
                continue;
            };
            if !is_allowed_session_url(url) {
                continue;
            }
            let title = tab_obj
                .get("title")
                .and_then(|v| v.as_str())
                .map(|s| clamp_text(s, MAX_TEXT_CHARS))
                .unwrap_or_default();
            let custom_title = tab_obj
                .get("custom_title")
                .and_then(|v| v.as_str())
                .map(|s| clamp_text(s, 80))
                .filter(|s| !s.is_empty());
            let pinned = tab_obj
                .get("pinned")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let group_id = tab_obj
                .get("group_id")
                .and_then(|v| v.as_str())
                .and_then(sanitize_group_id)
                .filter(|gid| valid_group_ids.contains(gid));
            let sleeping = tab_obj
                .get("sleeping")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            tabs.push(SavedTab {
                url: url.trim().to_string(),
                title,
                custom_title,
                pinned,
                group_id,
                sleeping,
            });
        }
    }

    let bookmarks = match obj.get("bookmarks").and_then(|v| v.as_array()) {
        Some(arr) => {
            let mut out = Vec::with_capacity(arr.len().min(MAX_SAVED_BOOKMARKS));
            for (idx, item) in arr.iter().take(MAX_SAVED_BOOKMARKS).enumerate() {
                let Some(bm_obj) = item.as_object() else {
                    continue;
                };
                let Some(url) = bm_obj.get("url").and_then(|v| v.as_str()) else {
                    continue;
                };
                if !is_allowed_session_url(url) {
                    continue;
                }
                let raw_label = bm_obj
                    .get("label")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let label = clamp_text(raw_label, 48);
                if label.is_empty() {
                    continue;
                }
                let id = bm_obj
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| clamp_text(s, 48))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("bm-{idx}"));
                out.push(SavedBookmarkTile {
                    id,
                    label,
                    url: url.trim().to_string(),
                });
            }
            out
        }
        None => default_bookmarks(),
    };

    let active_index = obj
        .get("active_index")
        .and_then(|v| v.as_u64())
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&idx| idx < tabs.len())
        .unwrap_or(0);
    let split_index = obj
        .get("split_index")
        .and_then(|v| v.as_u64())
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&idx| idx < tabs.len() && idx != active_index);

    Ok(FrameSession {
        version: SESSION_VERSION,
        window,
        active_index,
        split_index,
        tabs,
        tab_groups,
        bookmarks,
    })
}

fn build_json_from_parts(
    window: &SavedWindowState,
    active_index: usize,
    split_index: Option<usize>,
    tabs: &[SavedTab],
    tab_groups: &[SavedTabGroup],
    bookmarks: &[SavedBookmarkTile],
) -> serde_json::Value {
    let clamped_active = if tabs.is_empty() {
        0
    } else {
        active_index.min(tabs.len() - 1)
    };
    let clamped_split = split_index.filter(|&idx| idx < tabs.len() && idx != clamped_active);
    let tabs_json: Vec<serde_json::Value> = tabs
        .iter()
        .map(|t| {
            let mut obj = serde_json::json!({
                "url": t.url.trim(),
                "title": clamp_text(&t.title, MAX_TEXT_CHARS),
                "pinned": t.pinned,
                "group_id": t.group_id,
            });
            if let Some(ref ct) = t.custom_title {
                let clean = clamp_text(ct, 80);
                if !clean.is_empty() {
                    if let Some(map) = obj.as_object_mut() {
                        map.insert("custom_title".to_string(), serde_json::Value::String(clean));
                    }
                }
            }
            if t.sleeping {
                if let Some(map) = obj.as_object_mut() {
                    map.insert("sleeping".to_string(), serde_json::Value::Bool(true));
                }
            }
            obj
        })
        .collect();
    let groups_json: Vec<serde_json::Value> = tab_groups
        .iter()
        .take(MAX_TAB_GROUPS)
        .map(SavedTabGroup::to_json)
        .collect();
    let bm_json: Vec<serde_json::Value> = bookmarks
        .iter()
        .map(SavedBookmarkTile::to_json)
        .collect();
    serde_json::json!({
        "version": SESSION_VERSION,
        "window": {
            "x": window.x,
            "y": window.y,
            "width": window.width.clamp(720, 3840),
            "height": window.height.clamp(520, 2160),
            "maximized": window.maximized,
            "sidebar_collapsed": window.sidebar_collapsed,
            "sidepanel_open": window.sidepanel_open,
            "dark_theme": window.dark_theme,
            "sidebar_width": clamp_sidebar_width(window.sidebar_width),
            "sidepanel_width": clamp_sidepanel_width(window.sidepanel_width),
            "split_ratio": clamp_split_ratio(window.split_ratio),
            "bookmarks_bar_visible": window.bookmarks_bar_visible,
        },
        "active_index": clamped_active,
        "split_index": clamped_split,
        "tabs": tabs_json,
        "tab_groups": groups_json,
        "bookmarks": bm_json,
    })
}

fn serialize_session_capped_bytes(session: &FrameSession) -> Result<Vec<u8>, String> {
    let mut tabs: Vec<SavedTab> = session
        .tabs
        .iter()
        .take(MAX_SAVED_TABS)
        .filter(|t| is_allowed_session_url(&t.url))
        .cloned()
        .collect();
    let tab_groups: Vec<SavedTabGroup> = session
        .tab_groups
        .iter()
        .take(MAX_TAB_GROUPS)
        .cloned()
        .collect();
    let mut bookmarks: Vec<SavedBookmarkTile> = session
        .bookmarks
        .iter()
        .take(MAX_SAVED_BOOKMARKS)
        .filter(|b| is_allowed_session_url(&b.url))
        .cloned()
        .collect();
    let mut active_idx = if tabs.is_empty() {
        0
    } else {
        session.active_index.min(tabs.len() - 1)
    };
    let mut split_idx = session
        .split_index
        .filter(|&idx| idx < tabs.len() && idx != active_idx);

    loop {
        let json = build_json_from_parts(
            &session.window,
            active_idx,
            split_idx,
            &tabs,
            &tab_groups,
            &bookmarks,
        );
        let bytes = serde_json::to_vec_pretty(&json).map_err(|e| e.to_string())?;
        if bytes.len() <= MAX_SESSION_BYTES {
            return Ok(bytes);
        }
        // Trim non-active, non-pinned tabs from the end first so saved files never exceed MAX_SESSION_BYTES.
        let remove_pos = tabs
            .iter()
            .rposition(|t| !t.pinned)
            .or_else(|| if !tabs.is_empty() { Some(tabs.len() - 1) } else { None });
        if let Some(pos) = remove_pos {
            tabs.remove(pos);
            if active_idx == pos {
                active_idx = active_idx.min(tabs.len().saturating_sub(1));
            } else if active_idx > pos {
                active_idx -= 1;
            }
            split_idx = match split_idx {
                Some(s) if s == pos => None,
                Some(s) if s > pos => Some(s - 1),
                other => other,
            }
            .filter(|&s| s < tabs.len() && s != active_idx);
        } else if !bookmarks.is_empty() {
            bookmarks.pop();
        } else {
            return Err("session exceeds MAX_SESSION_BYTES even after trimming".to_string());
        }
    }
}

/// Loads `<profile>/naru/frame-session.json`. On corrupt/oversized data, preserves the original file
/// with a `.corrupt-*` suffix and returns defaults.
pub(crate) fn load(profile_dir: &Path) -> FrameSession {
    let naru_dir = profile_dir.join("naru");
    if has_reparse_point(&naru_dir) {
        config::host_log("frame_session: refusing reparse point in naru dir");
        return FrameSession::default();
    }
    let path = session_path(profile_dir);
    match read_bounded_session(&path) {
        Ok(bytes) => match parse_session_json(&bytes) {
            Ok(session) => session,
            Err(()) => {
                preserve_corrupt_file(&path);
                FrameSession::default()
            }
        },
        Err(ReadFault::NotFound) => FrameSession::default(),
        Err(ReadFault::UnsafePath) => {
            config::host_log("frame_session: refusing symlink/reparse point session file");
            FrameSession::default()
        }
        Err(ReadFault::Io) => {
            config::host_log("frame_session: transient I/O error reading session; preserving existing file");
            FrameSession::default()
        }
        Err(ReadFault::Corrupt) => {
            preserve_corrupt_file(&path);
            FrameSession::default()
        }
    }
}

fn write_lock() -> &'static Mutex<std::collections::HashMap<std::path::PathBuf, u64>> {
    static WRITE_LOCK: OnceLock<Mutex<std::collections::HashMap<std::path::PathBuf, u64>>> =
        OnceLock::new();
    WRITE_LOCK.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Atomically writes `<profile>/naru/frame-session.json` using temp file + sync_all + `MoveFileExW`.
#[cfg(test)]
pub(crate) fn save(profile_dir: &Path, session: &FrameSession) -> Result<(), String> {
    let seq = NEXT_SAVE_SEQ.fetch_add(1, Ordering::AcqRel);
    save_with_seq(profile_dir, session, seq)
}

fn save_with_seq(profile_dir: &Path, session: &FrameSession, seq: u64) -> Result<(), String> {
    let mut last_written = match write_lock().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let key = profile_dir.to_path_buf();
    if let Some(&prev_seq) = last_written.get(&key) {
        if seq < prev_seq {
            // Stale async writer snapshot arrived after a newer flush_save_sync; discard safely.
            return Ok(());
        }
    }
    save_locked(profile_dir, session)?;
    last_written.insert(key, seq);
    Ok(())
}

fn save_locked(profile_dir: &Path, session: &FrameSession) -> Result<(), String> {
    if has_reparse_point(profile_dir) {
        return Err("refusing to write session inside reparse point profile dir".to_string());
    }
    let naru_dir = profile_dir.join("naru");
    if has_reparse_point(&naru_dir) {
        return Err("refusing to write session into reparse point dir".to_string());
    }
    let bytes = serialize_session_capped_bytes(session)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let pid = std::process::id();

    #[cfg(windows)]
    {
        use naru_browser::windows_security::{prepare_private_directory, AclPolicy};
        let abs_naru = std::path::absolute(&naru_dir)
            .map_err(|e| format!("failed to resolve naru dir: {e}"))?;
        let held = prepare_private_directory(&abs_naru, AclPolicy::default())
            .map_err(|e| format!("failed to prepare private naru dir: {e}"))?;
        let target = held.path().join(FRAME_SESSION_FILE);
        // Check directly with symlink_metadata (not target.exists(), which returns false for dangling symlinks).
        if has_reparse_point(&target) {
            return Err("refusing to overwrite symlink or reparse point session file".to_string());
        }
        let mut created = None;
        for _ in 0..8 {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp_name = format!("{FRAME_SESSION_FILE}.tmp-{pid}-{stamp}-{seq}");
            match held.open_private_file(&tmp_name, false) {
                Ok(file) => {
                    created = Some((held.path().join(&tmp_name), file));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("failed to create private session temp file: {e}")),
            }
        }
        let Some((tmp_path, mut file)) = created else {
            return Err("failed to allocate unique temp frame session file".to_string());
        };
        let write_res = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.to_string());
        }
        let res = replace_file_atomic(&tmp_path, &target);
        drop(held);
        res
    }

    #[cfg(not(windows))]
    {
        let _ = stamp;
        let path = session_path(profile_dir);
        fs::create_dir_all(&naru_dir).map_err(|e| format!("failed to create naru dir: {e}"))?;
        if has_reparse_point(&path) {
            return Err("refusing to overwrite symlink or reparse point session file".to_string());
        }
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = path.with_file_name(format!("{FRAME_SESSION_FILE}.tmp-{pid}-{seq}"));
        let write_res = (|| -> Result<(), String> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)
                .map_err(|e| e.to_string())?;
            file.write_all(&bytes).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        replace_file_atomic(&tmp_path, &path)
    }
}

struct AsyncWriterState {
    pending: Mutex<Option<(u64, PathBuf, FrameSession)>>,
    cv: Condvar,
    spawn_ok: AtomicBool,
}

fn async_writer() -> &'static AsyncWriterState {
    static WRITER: OnceLock<AsyncWriterState> = OnceLock::new();
    WRITER.get_or_init(|| {
        let state = AsyncWriterState {
            pending: Mutex::new(None),
            cv: Condvar::new(),
            spawn_ok: AtomicBool::new(false),
        };
        match std::thread::Builder::new()
            .name("naru-frame-session-writer".into())
            .spawn(|| loop {
                let job = {
                    let w = async_writer();
                    let mut slot = match w.pending.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    while slot.is_none() {
                        slot = match w.cv.wait(slot) {
                            Ok(g) => g,
                            Err(p) => p.into_inner(),
                        };
                    }
                    slot.take()
                };
                if let Some((seq, profile_dir, session)) = job {
                    if let Err(err) = save_with_seq(&profile_dir, &session, seq) {
                        config::host_log(&format!("frame_session: async save failed: {err}"));
                    }
                }
            }) {
            Ok(_) => state.spawn_ok.store(true, Ordering::Release),
            Err(err) => {
                config::host_log(&format!(
                    "frame_session: failed to spawn async writer thread, falling back to sync: {err}"
                ));
            }
        }
        state
    })
}

/// Coalesces and writes `session` on a dedicated background writer thread so CEF UI thread never
/// stalls on `sync_all()` or `MoveFileExW(WRITE_THROUGH)`.
pub(crate) fn schedule_async_save(profile_dir: PathBuf, session: FrameSession) {
    let w = async_writer();
    let seq = NEXT_SAVE_SEQ.fetch_add(1, Ordering::AcqRel);
    if !w.spawn_ok.load(Ordering::Acquire) {
        if let Err(err) = save_with_seq(&profile_dir, &session, seq) {
            config::host_log(&format!("frame_session: fallback sync save failed: {err}"));
        }
        return;
    }
    let mut slot = match w.pending.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    *slot = Some((seq, profile_dir, session));
    w.cv.notify_one();
}

/// Flushes `session` synchronously (used strictly during final window shutdown).
/// Clears any stale queued job and uses a strictly newer sequence so late async writes cannot overwrite.
pub(crate) fn flush_save_sync(profile_dir: &Path, session: &FrameSession) -> Result<(), String> {
    let seq = {
        let w = async_writer();
        let mut slot = match w.pending.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        *slot = None;
        NEXT_SAVE_SEQ.fetch_add(1, Ordering::AcqRel)
    };
    save_with_seq(profile_dir, session, seq)
}

fn replace_file_atomic(tmp_path: &Path, dst_path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
        const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;

        #[link(name = "kernel32")]
        extern "system" {
            fn MoveFileExW(
                lp_existing_file_name: *const u16,
                lp_new_file_name: *const u16,
                dw_flags: u32,
            ) -> i32;
        }

        let src_wide: Vec<u16> = tmp_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let dst_wide: Vec<u16> = dst_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: Both pointers are valid null-terminated UTF-16 strings for this call.
        let ok = unsafe {
            MoveFileExW(
                src_wide.as_ptr(),
                dst_wide.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            let _ = fs::remove_file(tmp_path);
            return Err(format!("MoveFileExW failed: {err}"));
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        if let Err(err) = fs::rename(tmp_path, dst_path) {
            let _ = fs::remove_file(tmp_path);
            return Err(format!("rename failed: {err}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "naru-frame-session-test-{}-{}-{name}",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn roundtrip_saves_and_restores_session_fields() {
        let dir = temp_dir("roundtrip");
        let session = FrameSession {
            version: SESSION_VERSION,
            window: SavedWindowState {
                x: Some(120),
                y: Some(80),
                width: 1440,
                height: 900,
                maximized: true,
                sidebar_collapsed: true,
                sidepanel_open: true,
                dark_theme: true,
                sidebar_width: 260,
                sidepanel_width: 480,
                split_ratio: 60,
                bookmarks_bar_visible: true,
            },
            active_index: 1,
            split_index: Some(0),
            tabs: vec![
                SavedTab {
                    url: "https://github.com/rust-lang".to_string(),
                    title: "Rust".to_string(),
                    custom_title: Some("공식 러스트".to_string()),
                    pinned: true,
                    group_id: Some("grp-1".to_string()),
                    sleeping: true,
                },
                SavedTab {
                    url: config::shell_new_tab_url(),
                    title: "새 탭".to_string(),
                    custom_title: None,
                    pinned: false,
                    group_id: None,
                    sleeping: false,
                },
            ],
            tab_groups: vec![SavedTabGroup {
                id: "grp-1".to_string(),
                title: "개발".to_string(),
                color: "blue".to_string(),
                collapsed: false,
            }],
            bookmarks: vec![SavedBookmarkTile {
                id: "custom-1".to_string(),
                label: "Docs".to_string(),
                url: "https://docs.rs".to_string(),
            }],
        };

        save(&dir, &session).expect("save session");
        let loaded = load(&dir);
        assert_eq!(loaded, session);
        assert_eq!(loaded.window.sidebar_width, 260);
        assert_eq!(loaded.window.sidepanel_width, 480);
        assert_eq!(loaded.window.split_ratio, 60);
        assert_eq!(loaded.tab_groups.len(), 1);
        assert_eq!(loaded.tabs[0].group_id.as_deref(), Some("grp-1"));

        let oversized_widths = FrameSession {
            window: SavedWindowState {
                sidebar_width: 999,
                sidepanel_width: 100,
                split_ratio: 95,
                ..Default::default()
            },
            ..Default::default()
        };
        let clamped_bytes =
            serialize_session_capped_bytes(&oversized_bytes_helper(&oversized_widths)).unwrap();
        let clamped_parsed = parse_session_json(&clamped_bytes).unwrap();
        assert_eq!(clamped_parsed.window.sidebar_width, MAX_SIDEBAR_WIDTH);
        assert_eq!(clamped_parsed.window.sidepanel_width, MIN_SIDEPANEL_WIDTH);
        assert_eq!(clamped_parsed.window.split_ratio, MAX_SPLIT_RATIO);

        let _ = fs::remove_dir_all(&dir);
    }

    fn oversized_bytes_helper(s: &FrameSession) -> FrameSession {
        s.clone()
    }

    #[test]
    fn filters_dangerous_schemes_internal_chrome_panes_and_clamps_indices() {
        let origin = config::shell_origin();
        assert!(!is_allowed_session_url(&format!("{origin}/frame-shell.html?pane=topbar")));
        assert!(!is_allowed_session_url(&format!("{origin}/sidepanel.html")));
        assert!(!is_allowed_session_url(&format!("{origin}/../secret.html")));
        assert!(is_allowed_session_url(&format!("{origin}/vault.html#passkeys")));

        let raw = serde_json::json!({
            "version": 1,
            "window": { "width": 100, "height": 99999 },
            "active_index": 99,
            "split_index": 0,
            "tabs": [
                { "url": "javascript:alert(1)", "title": "xss", "pinned": false },
                { "url": "data:text/html,bad", "title": "bad", "pinned": false },
                { "url": "file:///C:/Windows/win.ini", "title": "file", "pinned": false },
                { "url": format!("{origin}/frame-shell.html"), "title": "chrome", "pinned": false },
                { "url": "https://example.com/\u{0007}bad", "title": "ctrl", "pinned": false },
                { "url": "https://example.com/safe", "title": "Safe\u{0007}", "pinned": true }
            ],
            "bookmarks": [
                { "id": "bad", "label": "XSS", "url": "javascript:void(0)" },
                { "id": "ok", "label": "Example", "url": "https://example.com" }
            ]
        });
        let parsed = parse_session_json(raw.to_string().as_bytes()).expect("parse filtered session");
        assert_eq!(parsed.window.width, 720);
        assert_eq!(parsed.window.height, 2160);
        assert_eq!(parsed.tabs.len(), 1);
        assert_eq!(parsed.tabs[0].url, "https://example.com/safe");
        assert_eq!(parsed.tabs[0].title, "Safe");
        assert!(parsed.tabs[0].pinned);
        assert_eq!(parsed.active_index, 0);
        assert_eq!(parsed.split_index, None);
        assert_eq!(parsed.bookmarks.len(), 1);
        assert_eq!(parsed.bookmarks[0].url, "https://example.com");

        // Ensure serialize clamps active_index before split_index comparison.
        let un_clamped = FrameSession {
            active_index: 99,
            split_index: Some(0),
            tabs: parsed.tabs.clone(),
            ..Default::default()
        };
        let bytes = serialize_session_capped_bytes(&un_clamped).expect("serialize");
        let reparsed = parse_session_json(&bytes).expect("reparse");
        assert_eq!(reparsed.active_index, 0);
        assert_eq!(reparsed.split_index, None);
    }

    #[test]
    fn save_caps_oversized_session_within_max_session_bytes() {
        let dir = temp_dir("cap");
        let big_url = format!("https://example.com/{}", "a".repeat(3900));
        let tabs: Vec<SavedTab> = (0..64)
            .map(|i| SavedTab {
                url: format!("{big_url}?i={i}"),
                title: "t".repeat(120),
                custom_title: None,
                pinned: false,
                group_id: None,
                sleeping: false,
            })
            .collect();
        let session = FrameSession {
            tabs,
            ..Default::default()
        };
        save(&dir, &session).expect("capped save should succeed");
        let written = fs::read(session_path(&dir)).expect("read saved");
        assert!(written.len() <= MAX_SESSION_BYTES);
        let loaded = load(&dir);
        assert!(!loaded.tabs.is_empty());

        // Stale sequence guard: saving seq=5 after seq=10 must NOT overwrite newer data.
        let newer = FrameSession {
            tabs: vec![SavedTab {
                url: "https://newer.example".to_string(),
                title: "Newer".to_string(),
                custom_title: None,
                pinned: false,
                group_id: None,
                sleeping: false,
            }],
            ..Default::default()
        };
        let stale = FrameSession {
            tabs: vec![SavedTab {
                url: "https://stale.example".to_string(),
                title: "Stale".to_string(),
                custom_title: None,
                pinned: false,
                group_id: None,
                sleeping: false,
            }],
            ..Default::default()
        };
        let seq_stale = NEXT_SAVE_SEQ.fetch_add(1, Ordering::AcqRel);
        let seq_newer = NEXT_SAVE_SEQ.fetch_add(1, Ordering::AcqRel);
        save_with_seq(&dir, &newer, seq_newer).expect("newer save");
        save_with_seq(&dir, &stale, seq_stale).expect("stale save discarded");
        let after_race = load(&dir);
        assert_eq!(after_race.tabs.len(), 1);
        assert_eq!(after_race.tabs[0].url, "https://newer.example");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preserves_corrupt_or_oversized_session_file() {
        let dir = temp_dir("corrupt");
        let naru = dir.join("naru");
        fs::create_dir_all(&naru).expect("mkdir");
        let path = session_path(&dir);
        fs::write(&path, b"{broken json").expect("write corrupt");

        let loaded = load(&dir);
        assert_eq!(loaded.tabs.len(), 0);
        assert!(!path.exists());
        let preserved = fs::read_dir(&naru)
            .expect("readdir")
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().starts_with("frame-session.corrupt-"));
        assert!(preserved, "corrupt file should be preserved");

        fs::write(&path, vec![b' '; MAX_SESSION_BYTES + 8]).expect("write oversized");
        let loaded_big = load(&dir);
        assert_eq!(loaded_big.tabs.len(), 0);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn distinct_profiles_do_not_collide_on_write_sequence() {
        let dir_a = temp_dir("seq-a");
        let dir_b = temp_dir("seq-b");
        let seq_b = NEXT_SAVE_SEQ.fetch_add(1, Ordering::AcqRel);
        let seq_a = NEXT_SAVE_SEQ.fetch_add(1, Ordering::AcqRel);
        let session_a = FrameSession {
            tabs: vec![SavedTab {
                url: "https://a.example".to_string(),
                title: "A".to_string(),
                custom_title: None,
                pinned: false,
                group_id: None,
                sleeping: false,
            }],
            ..Default::default()
        };
        let session_b = FrameSession {
            tabs: vec![SavedTab {
                url: "https://b.example".to_string(),
                title: "B".to_string(),
                custom_title: None,
                pinned: false,
                group_id: None,
                sleeping: false,
            }],
            ..Default::default()
        };
        save_with_seq(&dir_a, &session_a, seq_a).expect("save A");
        save_with_seq(&dir_b, &session_b, seq_b).expect("save B with lower seq");
        let loaded_a = load(&dir_a);
        let loaded_b = load(&dir_b);
        assert_eq!(loaded_a.tabs.len(), 1);
        assert_eq!(loaded_a.tabs[0].url, "https://a.example");
        assert_eq!(loaded_b.tabs.len(), 1);
        assert_eq!(loaded_b.tabs[0].url, "https://b.example");
        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn legacy_session_without_sleeping_field_defaults_false_and_sleeping_roundtrips() {
        let legacy_json = br#"{
            "version": 1,
            "tabs": [
                { "url": "https://legacy.example", "title": "Legacy", "pinned": false },
                { "url": "https://nap.example", "title": "Sleeping", "pinned": false, "sleeping": true }
            ]
        }"#;
        let parsed = parse_session_json(legacy_json).expect("legacy json should parse");
        assert_eq!(parsed.tabs.len(), 2);
        assert!(!parsed.tabs[0].sleeping);
        assert!(parsed.tabs[1].sleeping);
    }

    #[test]
    fn transient_settings_urls_are_filtered_on_session_restore() {
        let origin = config::shell_origin();
        assert!(is_transient_settings_url(&format!("{origin}/settings.html")));
        assert!(is_transient_settings_url(&format!("{origin}/settings.html#devices")));
        assert!(is_transient_settings_url(&format!(
            "{origin}/settings.html?beta-welcome=1#accounts"
        )));
        assert!(is_transient_settings_url(&format!(
            "{origin}/startup-settings.html"
        )));
        assert!(!is_transient_settings_url(&format!("{origin}/newtab.html")));
        assert!(!is_transient_settings_url(&format!("{origin}/vault.html")));
        for (page, fragment) in [("vault", "settings-passwords"), ("context-activity", "settings-context")] {
            assert!(is_transient_settings_url(&format!("{origin}/{page}.html#{fragment}")));
            for other in [format!("{origin}/{page}.html"), format!("{origin}/{page}.html#{fragment}-other"),
                format!("{origin}/{page}.html?a=1#{fragment}"), format!("https://example.org/{page}.html#{fragment}")] {
                assert!(!is_transient_settings_url(&other));
            }
        }
        assert!(!is_transient_settings_url(&format!(
            "{origin}/conversation.html"
        )));
        assert!(!is_transient_settings_url(
            "https://example.com/settings.html"
        ));

        let mixed = FrameSession {
            active_index: 2,
            split_index: Some(0),
            tabs: vec![
                SavedTab {
                    url: "https://www.youtube.com/".to_string(),
                    title: "YouTube".to_string(),
                    custom_title: None,
                    pinned: false,
                    group_id: None,
                    sleeping: false,
                },
                SavedTab {
                    url: format!("{origin}/context-activity.html"),
                    title: "상황 인식".to_string(),
                    custom_title: None,
                    pinned: false,
                    group_id: None,
                    sleeping: false,
                },
                SavedTab {
                    url: format!("{origin}/settings.html#devices"),
                    title: "나루 설정".to_string(),
                    custom_title: None,
                    pinned: false,
                    group_id: None,
                    sleeping: false,
                },
            ],
            ..Default::default()
        };
        let sanitized = sanitize_restored_session(&mixed).expect("surviving tabs remain");
        assert_eq!(sanitized.tabs.len(), 2);
        assert_eq!(sanitized.active_index, 1);
        assert_eq!(sanitized.split_index, Some(0));

        let only_settings = FrameSession {
            active_index: 0,
            tabs: vec![SavedTab {
                url: format!("{origin}/settings.html#general"),
                title: "나루 설정".to_string(),
                custom_title: None,
                pinned: false,
                group_id: None,
                sleeping: false,
            }],
            ..Default::default()
        };
        assert!(sanitize_restored_session(&only_settings).is_none());

        let normal_only = FrameSession {
            active_index: 1,
            split_index: Some(0),
            tabs: mixed.tabs[..2].to_vec(),
            ..Default::default()
        };
        let kept = sanitize_restored_session(&normal_only).expect("normal tabs kept");
        assert_eq!(kept.tabs.len(), 2);
        assert_eq!(kept.active_index, 1);
        assert_eq!(kept.split_index, Some(0));
    }

    #[test]
    fn parse_session_json_accepts_utf8_bom() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(br#"{"version":1,"active_index":0,"tabs":[]}"#);
        let session = parse_session_json(&bytes).expect("BOM session JSON should parse");
        assert_eq!(session.active_index, 0);
        assert!(session.tabs.is_empty());
    }
}
