//! Profile settings shared by the browser host and CLI. Paths are supplied by the
//! host, never by an IPC request. The shortcut chord belongs to ShortcutStore.
pub use crate::profile_family::{DeveloperPatch, DeveloperSettings, Family};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::Path,
};

const FILE: &str = "settings-controls.json";
pub const BODY_LIMIT: usize = 8192;
pub const DEFAULT_ZOOM_STEPS: &[i32] = &[50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200];
use crate::profile_family::{lock_file, plain_dir, plain_file_or_missing};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TabSwitchOrder {
    Mru,
    #[default]
    TabOrder,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NewTabPosition {
    Top,
    #[default]
    Bottom,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(try_from = "u8", into = "u8")]
pub struct RecentChats(u8);
impl TryFrom<u8> for RecentChats {
    type Error = &'static str;
    fn try_from(count: u8) -> Result<Self, Self::Error> {
        match count {
            3 | 5 | 10 => Ok(Self(count)),
            _ => Err("최근 대화 수는 3, 5, 10 중 하나여야 합니다."),
        }
    }
}
impl From<RecentChats> for u8 {
    fn from(value: RecentChats) -> Self {
        value.0
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ProfileSettings {
    pub screenshot_enabled: bool,
    pub sidebar_bookmarks: bool,
    pub sidebar_recent_chats: RecentChats,
    pub tab_switch_order: TabSwitchOrder,
    pub new_tab_position: NewTabPosition,
    pub save_sessions: bool,
    pub mini_popup_enabled: bool,
}
impl Default for ProfileSettings {
    fn default() -> Self {
        Self {
            screenshot_enabled: true,
            sidebar_bookmarks: true,
            sidebar_recent_chats: RecentChats(5),
            tab_switch_order: TabSwitchOrder::default(),
            new_tab_position: NewTabPosition::default(),
            save_sessions: false,
            mini_popup_enabled: true,
        }
    }
}

/// The profile directory is the same root supplied to Family::of.
pub fn read(profile: &Path) -> Result<ProfileSettings, String> {
    let dir = profile.join("naru");
    let path = dir.join(FILE);
    if !plain_dir(profile)? || !plain_dir(&dir)? || plain_file_or_missing(&path)?.is_none() {
        return Ok(ProfileSettings::default());
    }
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(ProfileSettings::default()),
        Err(err) => return Err(err.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(BODY_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| err.to_string())?;
    if bytes.len() > BODY_LIMIT {
        return Err("설정 파일이 너무 큽니다.".into());
    }
    let json_bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    serde_json::from_slice(json_bytes).map_err(|err| err.to_string())
}

/// Serialize read-modify-write across processes. Readers see one complete revision.
pub fn update(
    profile: &Path,
    patch: impl FnOnce(&mut ProfileSettings),
) -> Result<ProfileSettings, String> {
    if !plain_dir(profile)? {
        return Err("프로필 폴더를 찾을 수 없습니다.".into());
    }
    let dir = profile.join("naru");
    if !plain_dir(&dir)? {
        match std::fs::create_dir(&dir) {
            Err(err) if err.kind() != ErrorKind::AlreadyExists => return Err(err.to_string()),
            _ => (),
        }
        plain_dir(&dir)?;
    }
    let _guard = lock_file(&dir.join("settings-controls.lock"))?;
    let mut current = read(profile)?;
    patch(&mut current);
    let bytes = serde_json::to_vec(&current).map_err(|err| err.to_string())?;
    crate::browser_settings::write_atomic(&dir, FILE, &bytes)?;
    read(profile)
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CookiePolicy {
    Allow,
    BlockAll,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OpenPageTarget {
    BookmarkTransfer,
    BrowserImport,
    ProfileCli,
    Conversation,
    HistoryView,
    HistoryClear,
    StartupSettings,
}

impl OpenPageTarget {
    pub fn relative_path(self) -> &'static str {
        match self {
            Self::BookmarkTransfer => "bookmark-transfer.html",
            Self::BrowserImport => "browser-import.html",
            Self::ProfileCli => "profile-cli.html",
            Self::Conversation => "conversation.html",
            Self::HistoryView => "history-visits.html",
            Self::HistoryClear => "history-visits.html#hv-range-delete-title",
            Self::StartupSettings => "startup-settings.html",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SitePermissionKind {
    Notifications,
    Camera,
    Microphone,
    Geolocation,
    Clipboard,
}

impl From<SitePermissionKind> for crate::browser_site_perms::BrowserPermissionKind {
    fn from(kind: SitePermissionKind) -> Self {
        match kind {
            SitePermissionKind::Notifications => Self::Notifications,
            SitePermissionKind::Camera => Self::Camera,
            SitePermissionKind::Microphone => Self::Microphone,
            SitePermissionKind::Geolocation => Self::Geolocation,
            SitePermissionKind::Clipboard => Self::Clipboard,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(try_from = "i32")]
pub struct DefaultZoomPercent(i32);

impl TryFrom<i32> for DefaultZoomPercent {
    type Error = &'static str;

    fn try_from(percent: i32) -> Result<Self, Self::Error> {
        DEFAULT_ZOOM_STEPS
            .contains(&percent)
            .then_some(Self(percent))
            .ok_or("invalid_zoom")
    }
}

impl From<DefaultZoomPercent> for i32 {
    fn from(percent: DefaultZoomPercent) -> Self {
        percent.0
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(try_from = "i32")]
pub struct DefaultFontSizePx(i32);

impl DefaultFontSizePx {
    pub const MIN: i32 = 9;
    pub const MAX: i32 = 72;
}

impl TryFrom<i32> for DefaultFontSizePx {
    type Error = &'static str;

    fn try_from(size: i32) -> Result<Self, Self::Error> {
        (Self::MIN..=Self::MAX)
            .contains(&size)
            .then_some(Self(size))
            .ok_or("invalid_font_size")
    }
}

impl From<DefaultFontSizePx> for i32 {
    fn from(size: DefaultFontSizePx) -> Self {
        size.0
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    GetAll {},
    SetScreenshotEnabled {
        value: bool,
    },
    SetSidebarBookmarks {
        value: bool,
    },
    SetSidebarRecentChats {
        value: RecentChats,
    },
    SetTabSwitchOrder {
        value: TabSwitchOrder,
    },
    SetNewTabPosition {
        value: NewTabPosition,
    },
    GetLanguageSettings {},
    SetPreferredLanguages {
        value: Vec<String>,
    },
    SetSpellcheckEnabled {
        value: bool,
    },
    GetCookiePolicy {},
    SetThirdPartyCookies {
        value: CookiePolicy,
    },
    GetDeveloperSettings {},
    SetSaveSessions {
        value: bool,
    },
    SetDefaultCliProfile {
        value: String,
    },
    SetExternalMcpEnabled {
        value: bool,
    },
    GetMiniPopup {},
    SetMiniPopupEnabled {
        value: bool,
    },
    OpenPage {
        target: OpenPageTarget,
    },
    GetDefaultZoom {},
    SetDefaultZoom {
        percent: DefaultZoomPercent,
    },
    GetDefaultFontSize {},
    SetDefaultFontSize {
        px: DefaultFontSizePx,
    },
    ListSitePermissions {},
    SetSitePermission {
        origin: String,
        permission: SitePermissionKind,
        decision: crate::browser_site_perms::SitePermissionDecision,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewtabSearch {
    pub text: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NewtabDisposition {
    Current,
    Beside,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewtabNavigate {
    pub input: String,
    pub disposition: NewtabDisposition,
}

#[cfg(test)]
mod browser_settings_controls_tests {
    use super::*;

    #[test]
    fn new_preference_requests_use_strict_fields_and_values() {
        for op in [
            "get_default_zoom",
            "get_default_font_size",
            "list_site_permissions",
        ] {
            assert!(serde_json::from_str::<Request>(&format!(r#"{{"op":"{op}"}}"#)).is_ok());
            assert!(
                serde_json::from_str::<Request>(&format!(r#"{{"op":"{op}","extra":true}}"#))
                    .is_err()
            );
        }
        for percent in DEFAULT_ZOOM_STEPS {
            let request = format!(r#"{{"op":"set_default_zoom","percent":{percent}}}"#);
            assert!(matches!(serde_json::from_str::<Request>(&request),
                Ok(Request::SetDefaultZoom { percent: parsed }) if i32::from(parsed) == *percent));
        }
        for px in [9, 20, 72] {
            let request = format!(r#"{{"op":"set_default_font_size","px":{px}}}"#);
            assert!(matches!(serde_json::from_str::<Request>(&request),
                Ok(Request::SetDefaultFontSize { px: parsed }) if i32::from(parsed) == px));
        }
        for bad in [
            r#"{"op":"get_default_zoom","op":"get_default_font_size"}"#,
            r#"{"op":"set_default_zoom","percent":100,"percent":125}"#,
            r#"{"op":"set_default_zoom","percent":125.0}"#,
            r#"{"op":"set_default_zoom","percent":49}"#,
            r#"{"op":"set_default_zoom","percent":120}"#,
            r#"{"op":"set_default_zoom","percent":201}"#,
            r#"{"op":"set_default_font_size","px":8}"#,
            r#"{"op":"set_default_font_size","px":73}"#,
            r#"{"op":"set_default_font_size","px":"20"}"#,
            r#"{"op":"set_default_font_size","px":20,"px":25}"#,
            r#"{"op":"set_default_font_size","font_size":20}"#,
            r#"{"op":"set_font_size","font_size":20}"#,
        ] {
            assert!(serde_json::from_str::<Request>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn page_targets_and_site_permissions_only_accept_allowlisted_values() {
        use OpenPageTarget::*;

        for (target, expected, path) in [
            ("bookmark_transfer", BookmarkTransfer, "bookmark-transfer.html"),
            ("browser_import", BrowserImport, "browser-import.html"),
            ("profile_cli", ProfileCli, "profile-cli.html"),
            ("conversation", Conversation, "conversation.html"),
            ("history_view", HistoryView, "history-visits.html"),
            ("history_clear", HistoryClear, "history-visits.html#hv-range-delete-title"),
            ("startup_settings", StartupSettings, "startup-settings.html"),
        ] {
            let request = format!(r#"{{"op":"open_page","target":"{target}"}}"#);
            assert!(matches!(serde_json::from_str::<Request>(&request),
                Ok(Request::OpenPage { target: parsed }) if parsed == expected));
            assert_eq!(expected.relative_path(), path);
            let raw_path = format!(r#"{{"op":"open_page","target":"{path}"}}"#);
            assert!(serde_json::from_str::<Request>(&raw_path).is_err(), "{path}");
        }
        for target in [
            "chrome://settings",
            "http://example.test/vault.html",
            "https://example.test/",
            "../vault.html",
            "/vault.html",
            "vault.html?x=1",
            "vault.html",
            "context-activity.html",
            "settings.html",
            "settings.html#extensions",
            "settings.html#site-permissions",
            "settings.html#unknown",
            "history-visits.html#unknown",
            "unknown.html",
        ] {
            let request = format!(r#"{{"op":"open_page","target":"{target}"}}"#);
            assert!(
                serde_json::from_str::<Request>(&request).is_err(),
                "{target}"
            );
        }
        for permission in [
            "notifications",
            "camera",
            "microphone",
            "geolocation",
            "clipboard",
        ] {
            for decision in ["allow", "block", "ask"] {
                let request = format!(
                    r#"{{"op":"set_site_permission","origin":"https://example.test","permission":"{permission}","decision":"{decision}"}}"#
                );
                assert!(serde_json::from_str::<Request>(&request).is_ok());
            }
        }
        for (permission, decision) in [
            ("popups", "allow"),
            ("autoplay", "ask"),
            ("mic", "block"),
            ("camera", "deny"),
        ] {
            let request = format!(
                r#"{{"op":"set_site_permission","origin":"https://example.test","permission":"{permission}","decision":"{decision}"}}"#
            );
            assert!(serde_json::from_str::<Request>(&request).is_err());
        }
        for bad in [
            r#"{"op":"open_page","target":"vault.html","target":"context-activity.html"}"#,
            r#"{"op":"open_page","target":"vault.html","extra":true}"#,
            r#"{"op":"set_site_permission","origin":"https://example.test","permission":"camera","decision":"allow","decision":"ask"}"#,
            r#"{"op":"set_site_permission","origin":"https://example.test","permission":"camera","decision":"allow","extra":true}"#,
        ] {
            assert!(serde_json::from_str::<Request>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn newtab_navigate_requires_one_input_and_one_known_disposition() {
        for disposition in ["current", "beside"] {
            let request = format!(r#"{{"input":"rust","disposition":"{disposition}"}}"#);
            let parsed: NewtabNavigate = serde_json::from_str(&request).unwrap();
            assert_eq!(parsed.input, "rust");
            assert_eq!(
                parsed.disposition == NewtabDisposition::Beside,
                disposition == "beside"
            );
        }
        for bad in [
            r#"{"input":"a","input":"b","disposition":"current"}"#,
            r#"{"input":"a","disposition":"current","disposition":"beside"}"#,
            r#"{"input":"a","disposition":"new_window"}"#,
            r#"{"input":"a","disposition":"current","url":"file:///x"}"#,
            r#"{"input":"a"}"#,
        ] {
            assert!(
                serde_json::from_str::<NewtabNavigate>(bad).is_err(),
                "{bad}"
            );
        }
    }
    #[test]
    fn atomic_patches_and_family_defaults_remain_independent() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let profile = root.join("Profile");
        std::fs::create_dir_all(&profile).unwrap();
        let defaults = read(&profile).unwrap();
        assert!(
            defaults.mini_popup_enabled && defaults.screenshot_enabled && !defaults.save_sessions
        );
        std::thread::scope(|scope| {
            scope.spawn(|| update(&profile, |s| s.save_sessions = true).unwrap());
            scope.spawn(|| update(&profile, |s| s.screenshot_enabled = false).unwrap());
        });
        let saved = read(&profile).unwrap();
        assert!(saved.save_sessions && !saved.screenshot_enabled);
        let family = Family::of(&profile).unwrap();
        assert!(family.developer_settings().unwrap().external_mcp_enabled);
        assert!(family
            .set_developer_setting(DeveloperPatch::DefaultCliProfile("../x"))
            .is_err());
        family
            .set_developer_setting(DeveloperPatch::DefaultCliProfile("default"))
            .unwrap();
        family
            .set_developer_setting(DeveloperPatch::ExternalMcpEnabled(false))
            .unwrap();
        let selected = family.developer_settings().unwrap();
        assert_eq!(selected.default_cli_profile, "default");
        assert!(!selected.external_mcp_enabled);
        let file = profile.join("naru").join(FILE);
        std::fs::write(&file, b"broken").unwrap();
        assert!(update(&profile, |s| s.save_sessions = false).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"broken");
        std::fs::remove_dir_all(root).unwrap();
    }
}
