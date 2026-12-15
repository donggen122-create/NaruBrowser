use super::{
    active_search_config, same_origin_url, MAX_DRAG_REGIONS, MAX_TABS_PER_WINDOW, MAX_URL_BYTES,
};
use crate::{config, frame_session};
use cef::{DraggableRegion, Rect};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FrameAction {
    WindowMinimize,
    WindowMaximizeToggle,
    WindowClose,
    NewWindow,
    NewPrivateWindow,
    ToggleSidebar,
    SetSidebarCollapsed(bool),
    ToggleSidePanel,
    SetSidePanelOpen(bool),
    SetThemeDark(bool),
    SetBookmarksBarVisible(bool),
    SetDragRegions(Vec<(i32, i32, i32, i32)>),
    CreateTab {
        url: String,
        activate: bool,
        after_tab_id: Option<i32>,
    },
    ActivateTab { tab_id: i32 },
    CycleMruTab { offset: usize },
    CloseTab { tab_id: i32 },
    CloseOtherTabs { tab_id: i32 },
    CloseTabsBelow { tab_id: i32 },
    DuplicateTab { tab_id: i32 },
    ReloadTab { tab_id: i32 },
    RenameTab {
        tab_id: i32,
        custom_title: Option<String>,
    },
    MuteTab { tab_id: i32, muted: bool },
    MoveTab { tab_id: i32, to_index: usize },
    ReopenTab,
    ReopenClosedIndex { index: usize },
    PinTab { tab_id: i32, pinned: bool },
    ToggleSplit,
    SetSplitTab { tab_id: i32 },
    SwapSplit,
    CloseSplit,
    Navigate { url: String },
    GoBack,
    GoForward,
    Reload,
    FocusOmnibox,
    FocusCommandPalette,
    FocusContent,
    OpenFind,
    Find {
        query: String,
        forward: bool,
        match_case: bool,
        find_next: bool,
    },
    StopFind,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Print,
    AddBookmark { label: String, url: String },
    RemoveBookmark { id: String },
    DismissDownloads,
    OpenNaruPage { page: String },
    ResolvePermission {
        prompt_id: u64,
        allow: bool,
        persist: bool,
    },
    ResolveDialog {
        dialog_id: u64,
        accept: bool,
        prompt_text: Option<String>,
    },
    SetSitePermission {
        origin: String,
        permission: naru_browser::browser_site_perms::BrowserPermissionKind,
        decision: naru_browser::browser_site_perms::SitePermissionDecision,
    },
    SetSearchEngine { engine_id: String },
    CreateTabGroup {
        title: String,
        color: String,
        tab_ids: Vec<i32>,
    },
    UpdateTabGroup {
        group_id: String,
        title: Option<String>,
        color: Option<String>,
        collapsed: Option<bool>,
    },
    AssignTabGroup {
        tab_id: i32,
        group_id: Option<String>,
    },
    DeleteTabGroup {
        group_id: String,
        close_tabs: bool,
    },
    SetPaneWidths {
        sidebar_width: Option<i32>,
        sidepanel_width: Option<i32>,
        split_ratio: Option<i32>,
    },
    DownloadControl {
        id: u32,
        op: String,
    },
    ToggleDevTools,
    OpenMediaWindow { tab_id: i32 },
    UseTabMedia { tab_id: i32 },
    OpenExtensionPopup {
        extension_id: String,
    },
    DetachTab {
        tab_id: i32,
    },
    MergeTab {
        tab_id: i32,
        target_window_id: Option<i32>,
    },
    ResolveAuth {
        auth_id: u64,
        submit: bool,
        username: String,
        password: String,
    },
    SleepTab {
        tab_id: i32,
    },
    WakeTab {
        tab_id: i32,
    },
    UpsertCustomSearchEngine {
        keyword: String,
        name: String,
        url_template: String,
    },
    DeleteCustomSearchEngine {
        keyword: String,
    },
    SuggestLoginSave {
        tab_id: Option<i32>,
        username_label: Option<String>,
    },
    DismissLoginPrompt,
    OpenVaultSavePrompt,
    SleepInactiveTabs,
}

/// Validates popup navigations triggered by web content vs Naru pages.
pub(crate) fn is_allowed_user_popup_url(opener_url: &str, target_url: &str) -> bool {
    let trimmed = target_url.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES || trimmed.chars().any(char::is_control) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    for forbidden in ["javascript:", "data:", "vbscript:", "blob:", "file:"] {
        if lower.starts_with(forbidden) {
            return false;
        }
    }
    if lower == "about:blank" || lower.starts_with("http://") || lower.starts_with("https://") {
        return true;
    }
    // External origins can never open internal extension or chrome:// pages via window.open/_blank.
    if !opener_url.starts_with(config::shell_origin().as_str()) {
        return false;
    }
    frame_session::is_allowed_naru_user_extension_url(trimmed)
}

pub(crate) fn sanitize_favicon_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(
                    c,
                    '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
                )
        })
    {
        return None;
    }
    let shell_origin = config::shell_origin();
    if trimmed == shell_origin.as_str() || trimmed.starts_with(&format!("{shell_origin}/")) {
        return Some(trimmed.to_string());
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.has_host()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    if naru_browser::browser_site_perms::normalize_web_origin(trimmed).is_err() {
        return None;
    }
    Some(trimmed.to_string())
}

pub(crate) fn sanitize_favicon_url_for_tab(raw: &str, tab_url: &str) -> Option<String> {
    let candidate = sanitize_favicon_url(raw)?;
    let shell_origin = config::shell_origin();
    if candidate == shell_origin.as_str() || candidate.starts_with(&format!("{shell_origin}/")) {
        let on_shell = tab_url == shell_origin.as_str()
            || tab_url.starts_with(&format!("{shell_origin}/"));
        return on_shell.then_some(candidate);
    }
    same_origin_url(tab_url, &candidate).then_some(candidate)
}

/// Validates and normalizes omnibox / URL input using the active profile search engine
/// and custom search engine `!keyword` bang shortcuts.
/// Blocks dangerous schemes (`javascript:`, `data:`, `vbscript:`, `blob:`, `file:`).
pub(crate) fn normalize_omnibox_input(raw: &str) -> Result<String, &'static str> {
    let (engine_id, custom_engines) = active_search_config();
    normalize_omnibox_input_with_settings(raw, &engine_id, &custom_engines)
}

pub(super) fn cycle_target(order: naru_browser::settings_controls::TabSwitchOrder,
    tabs: &[i32], mru: &[i32], active: i32, offset: isize) -> Option<i32> {
    use naru_browser::settings_controls::TabSwitchOrder;
    let ids = match order { TabSwitchOrder::Mru => mru, TabSwitchOrder::TabOrder => tabs };
    if ids.len() < 2 { return None; }
    let start = ids.iter().position(|id| *id == active)?;
    let len = ids.len() as isize;
    ids.get((start as isize + offset.rem_euclid(len)).rem_euclid(len) as usize).copied()
}

#[cfg(test)]
pub(crate) fn normalize_omnibox_input_with_engine(
    raw: &str,
    engine_id: &str,
) -> Result<String, &'static str> {
    normalize_omnibox_input_with_settings(raw, engine_id, &[])
}

pub(crate) fn normalize_omnibox_input_with_settings(
    raw: &str,
    engine_id: &str,
    custom_engines: &[naru_browser::browser_settings::CustomSearchEngine],
) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("주소가 비어 있습니다.");
    }
    if trimmed.len() > MAX_URL_BYTES {
        return Err("주소가 너무 깁니다.");
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || naru_browser::channels::is_bidi_or_format_char(c))
    {
        return Err("허용되지 않은 제어 문자가 포함되어 있습니다.");
    }
    let lower = trimmed.to_ascii_lowercase();
    for forbidden in ["javascript:", "data:", "vbscript:", "blob:", "file:"] {
        if lower.starts_with(forbidden) {
            return Err("허용되지 않은 주소 스킴입니다.");
        }
    }
    if lower == "chrome://newtab" || lower == "chrome://newtab/" {
        return Ok(config::shell_new_tab_url());
    }
    let has_whitespace = trimmed.chars().any(char::is_whitespace);
    if lower.starts_with("http://") || lower.starts_with("https://") {
        if let Ok(parsed) = url::Url::parse(trimmed) {
            if matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some() {
                return Ok(if has_whitespace {
                    parsed.to_string()
                } else {
                    trimmed.to_string()
                });
            }
        }
        return Err("주소가 올바르지 않습니다. 호스트와 포트를 확인해 주세요.");
    }
    if !has_whitespace
        && (lower.starts_with("chrome://")
            || lower.starts_with("chrome-extension://")
            || lower.starts_with("about:"))
    {
        return Ok(trimmed.to_string());
    }
    if let Some(bang_res) =
        naru_browser::browser_settings::try_resolve_bang_search(trimmed, custom_engines)
    {
        return bang_res
            .map(|b| b.url)
            .map_err(|_| "검색 키워드 주소가 올바르지 않거나 허용되지 않습니다.");
    }
    if !has_whitespace {
        let authority = trimmed.split(['/', '?', '#']).next().unwrap_or("");
        if let Some(scheme) = implicit_http_scheme(authority) {
            return Ok(format!("{scheme}://{trimmed}"));
        }
    }
    let search = naru_browser::browser_settings::search_url(engine_id, trimmed)
        .or_else(|_| {
            naru_browser::browser_settings::search_url(
                naru_browser::browser_settings::DEFAULT_ENGINE,
                trimmed,
            )
        })
        .map_err(|_| "검색 주소를 생성하지 못했습니다.")?;
    Ok(search)
}

pub(crate) fn resolve_newtab_search_input(raw: &str) -> Result<String, &'static str> {
    let (engine_id, custom_engines) = active_search_config();
    resolve_newtab_search_input_with_settings(raw, &engine_id, &custom_engines)
}

pub(super) fn resolve_newtab_navigate_input_with_settings(
    raw: &str,
    engine_id: &str,
    custom_engines: &[naru_browser::browser_settings::CustomSearchEngine],
) -> Result<String, &'static str> {
    let input = raw.trim();
    if input.is_empty()
        || input.len() > MAX_URL_BYTES
        || raw
            .chars()
            .any(|c| c.is_control() || naru_browser::channels::is_bidi_or_format_char(c))
    {
        return Err("invalid_navigation_input");
    }
    let path = if let Some(quote @ ('"' | '\'')) = input.chars().next() {
        let unquoted = &input[quote.len_utf8()..];
        unquoted.strip_suffix(quote).unwrap_or(unquoted).trim_start()
    } else {
        input
    };
    let file_url = path
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"));
    let drive_path = matches!(
        path.as_bytes(),
        [drive, b':', ..] if drive.is_ascii_alphabetic() && !path[2..].starts_with(char::is_whitespace)
    );
    let slash_path = matches!(
        path.as_bytes(),
        [b'/' | b'\\', ..] | [b'.', b'/' | b'\\', ..] | [b'.', b'.', b'/' | b'\\', ..]
    );
    if file_url || drive_path || slash_path {
        return Err("local_path_not_supported");
    }

    if !input.chars().any(char::is_whitespace) {
        let lower = input.to_ascii_lowercase();
        let non_web_scheme = lower.split_once(':').is_some_and(|(scheme, _)| {
            let mut bytes = scheme.bytes();
            !matches!(scheme, "http" | "https")
                && bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
                && bytes.all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.')
                })
                // A bare hostname with a numeric port is an implicit web URL.
                && implicit_http_scheme(input.split(['/', '?', '#']).next().unwrap_or(""))
                    .is_none()
        });
        if non_web_scheme {
            return Err("unsupported_navigation_scheme");
        }
    }

    let resolved = normalize_omnibox_input_with_settings(input, engine_id, custom_engines)?;
    let url = url::Url::parse(&resolved).map_err(|_| "unsupported_navigation_scheme")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("unsupported_navigation_scheme");
    }
    Ok(resolved)
}

pub(crate) fn resolve_newtab_search_input_with_settings(
    raw: &str,
    engine_id: &str,
    custom_engines: &[naru_browser::browser_settings::CustomSearchEngine],
) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("주소가 비어 있습니다.");
    }
    if trimmed.len() > MAX_URL_BYTES {
        return Err("주소가 너무 깁니다.");
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || naru_browser::channels::is_bidi_or_format_char(c))
    {
        return Err("허용되지 않은 제어 문자가 포함되어 있습니다.");
    }
    if let Some(res) = naru_browser::browser_settings::try_resolve_bang_search(trimmed, custom_engines)
    {
        return res
            .map(|b| b.url)
            .map_err(|_| "검색 키워드 주소가 올바르지 않거나 허용되지 않습니다.");
    }
    naru_browser::browser_settings::search_url(engine_id, trimmed)
        .or_else(|_| {
            naru_browser::browser_settings::search_url(
                naru_browser::browser_settings::DEFAULT_ENGINE,
                trimmed,
            )
        })
        .map_err(|_| "검색 주소를 생성하지 못했습니다.")
}

#[cfg(test)]
pub(crate) fn resolve_newtab_search_input_with_engine(
    raw: &str,
    engine_id: &str,
) -> Result<String, &'static str> {
    resolve_newtab_search_input_with_settings(raw, engine_id, &[])
}

fn implicit_http_scheme(authority: &str) -> Option<&'static str> {
    use std::net::{Ipv4Addr, Ipv6Addr};

    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host_end = if authority.starts_with('[') {
        authority.find(']')? + 1
    } else {
        authority.find(':').unwrap_or(authority.len())
    };
    let (host, port_suffix) = authority.split_at(host_end);
    if !port_suffix.is_empty() {
        let port = port_suffix.strip_prefix(':')?;
        if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
    }

    if let Some(address) = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
    {
        let address = address.parse::<Ipv6Addr>().ok()?;
        return Some(if address.is_loopback() {
            "http"
        } else {
            "https"
        });
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Some("http");
    }
    if let Ok(address) = host.parse::<Ipv4Addr>() {
        return Some(if address == Ipv4Addr::LOCALHOST {
            "http"
        } else {
            "https"
        });
    }

    let (_, tld) = host.rsplit_once('.')?;
    let is_punycode = tld.is_ascii() && tld.len() > 4 && tld[..4].eq_ignore_ascii_case("xn--");
    let is_alphabetic = tld.chars().count() >= 2 && tld.chars().all(char::is_alphabetic);
    let valid_labels = host.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|ch| ch.is_alphanumeric() || ch == '-')
    });
    ((is_punycode || is_alphabetic) && valid_labels).then_some("https")
}

pub(crate) fn sanitize_drag_regions(raw: &[(i32, i32, i32, i32)]) -> Vec<DraggableRegion> {
    raw.iter()
        .filter(|&&(_, _, w, h)| w > 0 && h > 0 && w <= 16_384 && h <= 4_096)
        .take(MAX_DRAG_REGIONS)
        .map(|&(x, y, width, height)| DraggableRegion {
            bounds: Rect {
                x: x.clamp(0, 16_384),
                y: y.clamp(0, 4_096),
                width,
                height,
            },
            draggable: 1,
        })
        .collect()
}

type DragRegionRect = (i32, i32, i32, i32);
type ActionParseError = (u16, &'static str);

fn req_tab_id(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<i32, ActionParseError> {
    obj.get("tab_id")
        .and_then(|v| v.as_i64())
        .and_then(|v| i32::try_from(v).ok())
        .ok_or((400, "tab_id가 필요합니다."))
}

fn parse_drag_regions(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<Vec<DragRegionRect>, ActionParseError> {
    let arr = obj
        .get("regions")
        .and_then(|v| v.as_array())
        .ok_or((400, "regions 배열이 필요합니다."))?;
    let mut regions = Vec::with_capacity(arr.len().min(MAX_DRAG_REGIONS));
    for item in arr.iter().take(MAX_DRAG_REGIONS) {
        let x = item.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let y = item.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let w = item.get("width").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let h = item.get("height").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        regions.push((x, y, w, h));
    }
    Ok(regions)
}

pub(crate) fn parse_frame_action(
    body: &[u8],
) -> Result<(Option<i32>, FrameAction), (u16, &'static str)> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| (400, "JSON 형식이 올바르지 않습니다."))?;
    let obj = value
        .as_object()
        .ok_or((400, "요청 본문은 JSON 객체여야 합니다."))?;
    let window_id = obj
        .get("window_id")
        .and_then(|v| v.as_i64())
        .and_then(|v| i32::try_from(v).ok());
    let action_name = obj
        .get("action")
        .and_then(|v| v.as_str())
        .ok_or((400, "action 필드가 필요합니다."))?;

    let action = match action_name {
        "minimize" => FrameAction::WindowMinimize,
        "maximize_toggle" => FrameAction::WindowMaximizeToggle,
        "close_window" => FrameAction::WindowClose,
        "new_window" => FrameAction::NewWindow,
        "new_private_window" => FrameAction::NewPrivateWindow,
        "toggle_sidebar" => FrameAction::ToggleSidebar,
        "set_sidebar_collapsed" => {
            let collapsed = obj
                .get("collapsed")
                .and_then(|v| v.as_bool())
                .ok_or((400, "collapsed 불리언이 필요합니다."))?;
            FrameAction::SetSidebarCollapsed(collapsed)
        }
        "toggle_sidepanel" => FrameAction::ToggleSidePanel,
        "set_sidepanel_open" => {
            let open = obj
                .get("open")
                .and_then(|v| v.as_bool())
                .ok_or((400, "open 불리언이 필요합니다."))?;
            FrameAction::SetSidePanelOpen(open)
        }
        "set_theme" => {
            let dark = obj
                .get("dark")
                .and_then(|v| v.as_bool())
                .ok_or((400, "dark 불리언이 필요합니다."))?;
            FrameAction::SetThemeDark(dark)
        }
        "set_bookmarks_bar_visible" => {
            let visible = obj
                .get("visible")
                .and_then(|v| v.as_bool())
                .ok_or((400, "visible 불리언이 필요합니다."))?;
            FrameAction::SetBookmarksBarVisible(visible)
        }
        "set_drag_regions" => FrameAction::SetDragRegions(parse_drag_regions(obj)?),
        "create_tab" | "open_tab" => {
            let raw_url = obj.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let url = if raw_url.trim().is_empty() {
                config::shell_new_tab_url()
            } else {
                normalize_omnibox_input(raw_url).map_err(|msg| (400, msg))?
            };
            let activate = obj.get("activate").and_then(|v| v.as_bool()).unwrap_or(true);
            let after_tab_id = match obj.get("after_tab_id") {
                None | Some(serde_json::Value::Null) => None,
                Some(v) => {
                    let tid = v
                        .as_i64()
                        .and_then(|n| i32::try_from(n).ok())
                        .filter(|&n| n > 0)
                        .ok_or((400, "유효한 after_tab_id가 필요합니다."))?;
                    Some(tid)
                }
            };
            FrameAction::CreateTab {
                url,
                activate,
                after_tab_id,
            }
        }
        "activate_tab" => FrameAction::ActivateTab {
            tab_id: req_tab_id(obj)?,
        },
        "cycle_mru_tab" => {
            let offset = match obj.get("offset") {
                None | Some(serde_json::Value::Null) => 1,
                Some(v) => v
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or((400, "유효한 offset이 필요합니다."))?,
            };
            FrameAction::CycleMruTab { offset }
        }
        "close_tab" => FrameAction::CloseTab {
            tab_id: req_tab_id(obj)?,
        },
        "close_other_tabs" => FrameAction::CloseOtherTabs {
            tab_id: req_tab_id(obj)?,
        },
        "close_tabs_below" => FrameAction::CloseTabsBelow {
            tab_id: req_tab_id(obj)?,
        },
        "duplicate_tab" => FrameAction::DuplicateTab {
            tab_id: req_tab_id(obj)?,
        },
        "reload_tab" => FrameAction::ReloadTab {
            tab_id: req_tab_id(obj)?,
        },
        "rename_tab" => {
            let tab_id = req_tab_id(obj)?;
            let custom_title = match obj.get("title") {
                None | Some(serde_json::Value::Null) => None,
                Some(v) => {
                    let raw = v.as_str().ok_or((400, "title 문자열이 필요합니다."))?;
                    if raw
                        .chars()
                        .any(|c| c.is_control() || naru_browser::channels::is_bidi_or_format_char(c))
                    {
                        return Err((400, "탭 이름에 허용되지 않은 제어 문자가 포함되어 있습니다."));
                    }
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        None
                    } else if trimmed.chars().count() > 80 {
                        return Err((400, "탭 이름은 80자 이내여야 합니다."));
                    } else {
                        Some(trimmed.to_string())
                    }
                }
            };
            FrameAction::RenameTab {
                tab_id,
                custom_title,
            }
        }
        "mute_tab" => {
            let tab_id = req_tab_id(obj)?;
            let muted = obj
                .get("muted")
                .and_then(|v| v.as_bool())
                .ok_or((400, "muted 불리언이 필요합니다."))?;
            FrameAction::MuteTab { tab_id, muted }
        }
        "move_tab" => {
            let tab_id = req_tab_id(obj)?;
            let to_index = obj
                .get("to_index")
                .and_then(|v| v.as_u64())
                .and_then(|v| usize::try_from(v).ok())
                .ok_or((400, "to_index가 필요합니다."))?;
            FrameAction::MoveTab { tab_id, to_index }
        }
        "reopen_tab" => FrameAction::ReopenTab,
        "reopen_closed_index" => {
            let index = obj
                .get("index")
                .and_then(|v| v.as_u64())
                .and_then(|v| usize::try_from(v).ok())
                .ok_or((400, "index가 필요합니다."))?;
            FrameAction::ReopenClosedIndex { index }
        }
        "pin_tab" => {
            let tab_id = req_tab_id(obj)?;
            let pinned = obj
                .get("pinned")
                .and_then(|v| v.as_bool())
                .ok_or((400, "pinned 불리언이 필요합니다."))?;
            FrameAction::PinTab { tab_id, pinned }
        }
        "toggle_split" => FrameAction::ToggleSplit,
        "set_split_tab" => FrameAction::SetSplitTab {
            tab_id: req_tab_id(obj)?,
        },
        "swap_split" => FrameAction::SwapSplit,
        "close_split" => FrameAction::CloseSplit,
        "navigate" => {
            let raw_url = obj
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or((400, "url이 필요합니다."))?;
            let url = normalize_omnibox_input(raw_url).map_err(|msg| (400, msg))?;
            FrameAction::Navigate { url }
        }
        "back" => FrameAction::GoBack,
        "forward" => FrameAction::GoForward,
        "reload" => FrameAction::Reload,
        "focus_omnibox" => FrameAction::FocusOmnibox,
        "focus_command_palette" => FrameAction::FocusCommandPalette,
        "focus_content" => FrameAction::FocusContent,
        "open_find" => FrameAction::OpenFind,
        "find" => {
            let query = obj
                .get("query")
                .and_then(|v| v.as_str())
                .ok_or((400, "query 문자열이 필요합니다."))?;
            if query.len() > 512 || query.chars().any(char::is_control) {
                return Err((400, "검색어가 올바르지 않습니다."));
            }
            let forward = obj.get("forward").and_then(|v| v.as_bool()).unwrap_or(true);
            let match_case = obj
                .get("match_case")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let find_next = obj
                .get("find_next")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            FrameAction::Find {
                query: query.to_string(),
                forward,
                match_case,
                find_next,
            }
        }
        "stop_find" => FrameAction::StopFind,
        "zoom_in" => FrameAction::ZoomIn,
        "zoom_out" => FrameAction::ZoomOut,
        "zoom_reset" => FrameAction::ZoomReset,
        "print" => FrameAction::Print,
        "add_bookmark" => {
            let label = obj
                .get("label")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty() && s.chars().count() <= 48 && !s.chars().any(char::is_control)
                })
                .ok_or((400, "북마크 이름이 필요합니다."))?;
            let raw_url = obj
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or((400, "url이 필요합니다."))?;
            let url = normalize_omnibox_input(raw_url).map_err(|msg| (400, msg))?;
            if !frame_session::is_allowed_session_url(&url) {
                return Err((400, "북마크로 저장할 수 없는 주소입니다."));
            }
            FrameAction::AddBookmark {
                label: label.to_string(),
                url,
            }
        }
        "remove_bookmark" => {
            let id = obj
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 64)
                .ok_or((400, "북마크 id가 필요합니다."))?;
            FrameAction::RemoveBookmark { id: id.to_string() }
        }
        "dismiss_downloads" => FrameAction::DismissDownloads,
        "open_naru_page" => {
            let page = obj
                .get("page")
                .and_then(|v| v.as_str())
                .ok_or((400, "page가 필요합니다."))?;
            if !frame_session::is_allowed_naru_user_page_rel(page) {
                return Err((400, "허용되지 않은 나루 화면입니다."));
            }
            FrameAction::OpenNaruPage {
                page: page.to_string(),
            }
        }
        "resolve_permission" => {
            let prompt_id = obj
                .get("prompt_id")
                .and_then(|v| v.as_u64())
                .ok_or((400, "prompt_id가 필요합니다."))?;
            let allow = obj
                .get("allow")
                .and_then(|v| v.as_bool())
                .ok_or((400, "allow 불리언이 필요합니다."))?;
            let persist = obj.get("persist").and_then(|v| v.as_bool()).unwrap_or(false);
            FrameAction::ResolvePermission {
                prompt_id,
                allow,
                persist,
            }
        }
        "resolve_dialog" => {
            let dialog_id = obj
                .get("dialog_id")
                .and_then(|v| v.as_u64())
                .ok_or((400, "dialog_id가 필요합니다."))?;
            let accept = obj
                .get("accept")
                .and_then(|v| v.as_bool())
                .ok_or((400, "accept 불리언이 필요합니다."))?;
            let prompt_text = match obj.get("prompt_text").and_then(|v| v.as_str()) {
                Some(raw) => {
                    if raw.chars().count() > 512 {
                        return Err((400, "입력 문자열이 너무 깁니다."));
                    }
                    Some(raw.to_string())
                }
                None => None,
            };
            FrameAction::ResolveDialog {
                dialog_id,
                accept,
                prompt_text,
            }
        }
        "set_site_permission" => {
            let raw_origin = obj
                .get("origin")
                .and_then(|v| v.as_str())
                .ok_or((400, "origin이 필요합니다."))?;
            let origin = naru_browser::browser_site_perms::normalize_web_origin(raw_origin)
                .map_err(|_| (400, "허용되지 않는 사이트 출처입니다."))?;
            let perm_raw = obj
                .get("permission")
                .and_then(|v| v.as_str())
                .ok_or((400, "permission이 필요합니다."))?;
            let permission =
                naru_browser::browser_site_perms::BrowserPermissionKind::from_str(perm_raw)
                    .ok_or((400, "지원하지 않는 권한 종류입니다."))?;
            let decision_raw = obj
                .get("decision")
                .and_then(|v| v.as_str())
                .ok_or((400, "decision이 필요합니다."))?;
            let decision =
                naru_browser::browser_site_perms::SitePermissionDecision::from_str(decision_raw)
                    .ok_or((400, "허용되지 않은 권한 결정입니다."))?;
            FrameAction::SetSitePermission {
                origin,
                permission,
                decision,
            }
        }
        "set_search_engine" => {
            let raw = obj
                .get("engine_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .ok_or((400, "engine_id가 필요합니다."))?;
            if naru_browser::browser_settings::engine_by_id(raw).is_none() {
                return Err((400, "지원하지 않는 검색 엔진입니다."));
            }
            FrameAction::SetSearchEngine {
                engine_id: raw.to_string(),
            }
        }
        "upsert_custom_search_engine" => {
            let keyword = obj
                .get("keyword")
                .and_then(|v| v.as_str())
                .ok_or((400, "검색 키워드가 필요합니다."))?
                .to_string();
            let name = obj
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or((400, "검색 엔진 이름이 필요합니다."))?
                .to_string();
            let url_template = obj
                .get("url_template")
                .and_then(|v| v.as_str())
                .ok_or((400, "검색 URL 템플릿이 필요합니다."))?
                .to_string();
            let validated = naru_browser::browser_settings::validate_custom_engine(
                &naru_browser::browser_settings::CustomSearchEngine {
                    keyword,
                    name,
                    url_template,
                },
            )
            .map_err(|_| (400, "유효하지 않은 사용자 지정 검색 엔진입니다."))?;
            let (_, existing_custom) = active_search_config();
            if !existing_custom
                .iter()
                .any(|e| e.keyword == validated.keyword)
                && existing_custom.len() >= naru_browser::browser_settings::MAX_CUSTOM_ENGINES
            {
                return Err((400, "사용자 지정 검색 엔진은 최대 12개까지 등록할 수 있습니다."));
            }
            FrameAction::UpsertCustomSearchEngine {
                keyword: validated.keyword,
                name: validated.name,
                url_template: validated.url_template,
            }
        }
        "delete_custom_search_engine" => {
            let raw_keyword = obj
                .get("keyword")
                .and_then(|v| v.as_str())
                .ok_or((400, "삭제할 검색 키워드가 필요합니다."))?;
            let keyword = naru_browser::browser_settings::normalize_custom_keyword(raw_keyword)
                .map_err(|_| (400, "유효하지 않은 검색 키워드입니다."))?;
            FrameAction::DeleteCustomSearchEngine { keyword }
        }
        "create_tab_group" => {
            let raw_title = obj.get("title").and_then(|v| v.as_str()).unwrap_or("새 그룹");
            if raw_title.chars().any(char::is_control) {
                return Err((400, "그룹 이름에 허용되지 않은 제어 문자가 있습니다."));
            }
            let title = frame_session::clamp_group_title(raw_title);
            let title = if title.is_empty() {
                "새 그룹".to_string()
            } else {
                title
            };
            let color = obj.get("color").and_then(|v| v.as_str()).unwrap_or("blue");
            if !frame_session::is_allowed_group_color(color) {
                return Err((400, "지원하지 않는 탭 그룹 색상입니다."));
            }
            let tab_ids: Vec<i32> = obj
                .get("tab_ids")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .take(MAX_TABS_PER_WINDOW)
                        .filter_map(|v| v.as_i64().and_then(|n| i32::try_from(n).ok()))
                        .collect()
                })
                .unwrap_or_default();
            FrameAction::CreateTabGroup {
                title,
                color: color.to_string(),
                tab_ids,
            }
        }
        "update_tab_group" => {
            let raw_id = obj
                .get("group_id")
                .and_then(|v| v.as_str())
                .and_then(frame_session::sanitize_group_id)
                .ok_or((400, "유효한 group_id가 필요합니다."))?;
            let title = match obj.get("title").and_then(|v| v.as_str()) {
                Some(raw) => {
                    if raw.chars().any(char::is_control) {
                        return Err((400, "그룹 이름에 허용되지 않은 제어 문자가 있습니다."));
                    }
                    let clean = frame_session::clamp_group_title(raw);
                    if clean.is_empty() {
                        return Err((400, "그룹 이름은 비어 있을 수 없습니다."));
                    }
                    Some(clean)
                }
                None => None,
            };
            let color = match obj.get("color").and_then(|v| v.as_str()) {
                Some(c) => {
                    if !frame_session::is_allowed_group_color(c) {
                        return Err((400, "지원하지 않는 탭 그룹 색상입니다."));
                    }
                    Some(c.to_string())
                }
                None => None,
            };
            let collapsed = obj.get("collapsed").and_then(|v| v.as_bool());
            FrameAction::UpdateTabGroup {
                group_id: raw_id,
                title,
                color,
                collapsed,
            }
        }
        "assign_tab_group" => {
            let tab_id = req_tab_id(obj)?;
            let group_id = match obj.get("group_id") {
                None | Some(serde_json::Value::Null) => None,
                Some(v) => {
                    let s = v.as_str().ok_or((400, "group_id는 문자열이어야 합니다."))?;
                    if s.trim().is_empty() {
                        None
                    } else {
                        Some(
                            frame_session::sanitize_group_id(s)
                                .ok_or((400, "유효하지 않은 group_id입니다."))?,
                        )
                    }
                }
            };
            FrameAction::AssignTabGroup { tab_id, group_id }
        }
        "delete_tab_group" => {
            let group_id = obj
                .get("group_id")
                .and_then(|v| v.as_str())
                .and_then(frame_session::sanitize_group_id)
                .ok_or((400, "유효한 group_id가 필요합니다."))?;
            let close_tabs = obj
                .get("close_tabs")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            FrameAction::DeleteTabGroup {
                group_id,
                close_tabs,
            }
        }
        "set_pane_widths" => {
            let sidebar_width = obj
                .get("sidebar_width")
                .and_then(|v| v.as_i64())
                .and_then(|v| i32::try_from(v).ok())
                .map(frame_session::clamp_sidebar_width);
            let sidepanel_width = obj
                .get("sidepanel_width")
                .and_then(|v| v.as_i64())
                .and_then(|v| i32::try_from(v).ok())
                .map(frame_session::clamp_sidepanel_width);
            let split_ratio = obj
                .get("split_ratio")
                .and_then(|v| v.as_i64())
                .and_then(|v| i32::try_from(v).ok())
                .map(frame_session::clamp_split_ratio);
            if sidebar_width.is_none() && sidepanel_width.is_none() && split_ratio.is_none() {
                return Err((400, "조정할 패널 너비 값이 필요합니다."));
            }
            FrameAction::SetPaneWidths {
                sidebar_width,
                sidepanel_width,
                split_ratio,
            }
        }
        "download_control" => {
            let id = obj
                .get("id")
                .and_then(|v| v.as_u64())
                .and_then(|v| u32::try_from(v).ok())
                .ok_or((400, "다운로드 id가 필요합니다."))?;
            let op = obj
                .get("op")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| matches!(*s, "pause" | "resume" | "cancel" | "open_folder"))
                .ok_or((400, "지원하지 않는 다운로드 동작입니다."))?;
            FrameAction::DownloadControl {
                id,
                op: op.to_string(),
            }
        }
        "toggle_devtools" => FrameAction::ToggleDevTools,
        "open_media_window" | "use_tab_media" => {
            // Only a tab identity. The target comes from the live browser on the CEF UI thread.
            let tab_id = req_tab_id(obj)?;
            if tab_id <= 0 || obj.keys().any(|k| !matches!(k.as_str(), "action" | "window_id" | "tab_id"))
                || (obj.contains_key("window_id") && window_id.is_none_or(|id| id <= 0))
            {
                return Err((400, "영상 창은 현재 탭에서만 열 수 있습니다."));
            }
            if obj.get("action").and_then(|v| v.as_str()) == Some("use_tab_media") {
                FrameAction::UseTabMedia { tab_id }
            } else {
                FrameAction::OpenMediaWindow { tab_id }
            }
        }
        "open_extension_popup" => {
            let extension_id = obj
                .get("extension_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| naru_browser::browser_extensions::is_valid_extension_id(s))
                .ok_or((400, "올바른 확장 프로그램 ID가 필요합니다."))?
                .to_string();
            FrameAction::OpenExtensionPopup { extension_id }
        }
        "detach_tab" => {
            let tab_id = req_tab_id(obj)?;
            if tab_id <= 0 {
                return Err((400, "유효한 tab_id가 필요합니다."));
            }
            FrameAction::DetachTab { tab_id }
        }
        "merge_tab" => {
            let tab_id = req_tab_id(obj)?;
            if tab_id <= 0 {
                return Err((400, "유효한 tab_id가 필요합니다."));
            }
            let target_window_id = match obj.get("target_window_id") {
                Some(tw) if !tw.is_null() => Some(
                    tw.as_i64()
                        .and_then(|n| i32::try_from(n).ok())
                        .filter(|&n| n > 0)
                        .ok_or((400, "대상 창 ID가 올바르지 않습니다."))?,
                ),
                _ => None,
            };
            FrameAction::MergeTab {
                tab_id,
                target_window_id,
            }
        }
        "resolve_auth" => {
            let auth_id = obj
                .get("auth_id")
                .and_then(|v| v.as_u64())
                .ok_or((400, "인증 요청 ID(auth_id)가 필요합니다."))?;
            let submit = obj.get("submit").and_then(|v| v.as_bool()).unwrap_or(true);
            let username = obj
                .get("username")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let password = obj
                .get("password")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if username.len() > 512
                || password.len() > 1024
                || username.chars().any(char::is_control)
                || password
                    .chars()
                    .any(|c| c == '\0' || c == '\r' || c == '\n')
            {
                return Err((400, "인증 입력 값 형식이 올바르지 않습니다."));
            }
            FrameAction::ResolveAuth {
                auth_id,
                submit,
                username,
                password,
            }
        }
        "sleep_tab" => {
            let tab_id = req_tab_id(obj)?;
            if tab_id <= 0 {
                return Err((400, "유효한 tab_id가 필요합니다."));
            }
            FrameAction::SleepTab { tab_id }
        }
        "wake_tab" => {
            let tab_id = req_tab_id(obj)?;
            if tab_id <= 0 {
                return Err((400, "유효한 tab_id가 필요합니다."));
            }
            FrameAction::WakeTab { tab_id }
        }
        "suggest_login_save" => {
            let tab_id = match obj.get("tab_id") {
                None | Some(serde_json::Value::Null) => None,
                Some(v) => Some(
                    v.as_i64()
                        .and_then(|n| i32::try_from(n).ok())
                        .filter(|&n| n > 0)
                        .ok_or((400, "tab_id는 양의 정수여야 합니다."))?,
                ),
            };
            let username_label = match obj.get("username_label") {
                None | Some(serde_json::Value::Null) => None,
                Some(v) => {
                    let raw = v.as_str().ok_or((400, "username_label 형식이 올바르지 않습니다."))?;
                    if raw.chars().any(char::is_control) || raw.chars().count() > 120 {
                        return Err((400, "username_label 형식이 올바르지 않습니다."));
                    }
                    let trimmed = raw.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_owned())
                }
            };
            FrameAction::SuggestLoginSave {
                tab_id,
                username_label,
            }
        }
        "dismiss_login_prompt" => FrameAction::DismissLoginPrompt,
        "open_vault_save_prompt" => FrameAction::OpenVaultSavePrompt,
        "sleep_inactive_tabs" => FrameAction::SleepInactiveTabs,
        _ => return Err((400, "알 수 없는 프레임 동작입니다.")),
    };

    Ok((window_id, action))
}

#[cfg(test)]
mod tests {
    use super::{
        normalize_omnibox_input_with_engine, resolve_newtab_search_input_with_engine,
        resolve_newtab_search_input_with_settings, MAX_URL_BYTES,
    };
    use naru_browser::browser_settings::{search_url, CustomSearchEngine, DEFAULT_ENGINE};

    #[test]
    fn newtab_navigate_keeps_local_paths_out_of_search_and_resolves_custom_keywords() {
        use super::resolve_newtab_navigate_input_with_settings;

        let engine = CustomSearchEngine {
            keyword: "docs".into(),
            name: "Docs".into(),
            url_template: "https://example.test/search?q={query}".into(),
        };
        let resolve = |input| {
            resolve_newtab_navigate_input_with_settings(input, "bing", std::slice::from_ref(&engine))
        };
        for (input, expected) in [
            (" https://example.test/docs#topic ", "https://example.test/docs#topic"),
            ("http://localhost:8080/", "http://localhost:8080/"),
            ("localhost:8080/", "http://localhost:8080/"),
            ("example.test:8443/docs", "https://example.test:8443/docs"),
            ("example.test/docs", "https://example.test/docs"),
            ("!docs rust", "https://example.test/search?q=rust"),
        ] {
            assert_eq!(resolve(input), Ok(expected.into()), "{input}");
        }
        for query in [
            "rust release notes",
            "inventory/readme.txt",
            "about:blank 뜻",
            "chrome://settings 사용법",
            "ftp://example.com 사용법",
            "a: spaced query",
            "me@example.com",
            "고래",
            "\"a: spaced query\"",
        ] {
            assert_eq!(
                resolve(query).unwrap(),
                search_url("bing", query).unwrap(),
                "{query:?}"
            );
        }
        for path in [
            "file:///C:/a.html",
            "file:///C:/Example/a%20b.txt",
            "FILE:C:/Example/a.txt",
            "C:",
            "C:cannot-open.txt",
            r"C:\cannot-open.txt",
            r"C:\Work\notes #3.txt",
            "\"C:\\Work\\notes #3.txt\"",
            "C:/Work/notes #3.txt",
            r".\cannot-open.txt",
            "./cannot-open.txt",
            "../cannot-open.txt",
            r"..\cannot-open.txt",
            r"\cannot-open.txt",
            r"\\server\share",
            r"\\server\share\notes 50%.txt",
            r"\\server",
            "//server/share/notes.txt",
            "/etc/passwd",
            "/tmp/notes#3.txt",
            "\"./quoted.txt\"",
            "'  ../quoted.txt'",
            r"'  .\unclosed.txt",
            "\"c:\"",
        ] {
            assert_eq!(resolve(path), Err("local_path_not_supported"), "{path}");
        }
        for rejected in [
            "about:blank",
            "chrome://newtab/",
            "chrome://settings",
            "chrome-extension://example/popup.html",
            "chrome-untrusted://example/",
            "devtools:settings",
            "javascript:alert(1)",
            "data:text/html,hello",
            "ftp://example.com",
            "ftp:example.com",
            "https://user@example.test/",
            "http://:password@example.test/",
            "https://user@example.test/a b",
        ] {
            assert_eq!(resolve(rejected), Err("unsupported_navigation_scheme"), "{rejected}");
        }
        let too_long = "a".repeat(MAX_URL_BYTES + 1);
        for invalid in ["", "   ", "foo\tbar", "foo\n", "foo\u{202e}bar", &too_long] {
            assert_eq!(resolve(invalid), Err("invalid_navigation_input"), "{invalid:?}");
        }
        for rejected in ["javascript: alert(1)", "data:text/html, hello", "https://"] {
            assert!(resolve(rejected).is_err(), "{rejected}");
        }
    }

    #[test]
    fn newtab_search_preserves_url_like_queries_in_selected_engine() {
        for input in [
            "about:blank 뜻",
            "chrome://settings 사용법",
            "about:blank",
            "chrome://settings",
            "chrome-extension://example/settings.html",
            "http://example.com/path",
            "https://example.com/path",
            "inventory/readme.txt",
            "me@example.com",
            "  javascript:void(0) 뜻  ",
        ] {
            let result = resolve_newtab_search_input_with_settings(input, "bing", &[]).unwrap();
            let url = url::Url::parse(&result).unwrap();
            assert_eq!(url.scheme(), "https", "{input:?}");
            assert_eq!(url.host_str(), Some("www.bing.com"), "{input:?}");
            assert_eq!(url.path(), "/search", "{input:?}");
            let query = url.query_pairs().find(|(key, _)| key == "q").unwrap().1;
            assert_eq!(query, input.trim(), "{input:?}");
        }
    }

    #[test]
    fn newtab_search_preserves_bangs_and_fails_closed_for_invalid_custom_bang() {
        let input = "!yt rust async";
        let result = resolve_newtab_search_input_with_settings(input, "bing", &[]).unwrap();
        let url = url::Url::parse(&result).unwrap();
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("www.youtube.com"));
        let query = url
            .query_pairs()
            .find(|(key, _)| key == "search_query")
            .unwrap()
            .1;
        assert_eq!(query, "rust async");

        let custom = [CustomSearchEngine {
            keyword: "yt".into(),
            name: "Invalid YouTube override".into(),
            url_template: "about:blank?query={query}".into(),
        }];
        assert_eq!(
            resolve_newtab_search_input_with_settings(input, "bing", &custom),
            Err("검색 키워드 주소가 올바르지 않거나 허용되지 않습니다."),
        );
    }

    #[test]
    fn newtab_search_validates_input_and_falls_back_to_default_engine() {
        let too_long = "a".repeat(MAX_URL_BYTES + 1);
        for (input, message) in [
            ("", "주소가 비어 있습니다."),
            (" \t ", "주소가 비어 있습니다."),
            ("rust\x07async", "허용되지 않은 제어 문자가 포함되어 있습니다."),
            ("rust\u{202e}async", "허용되지 않은 제어 문자가 포함되어 있습니다."),
            (too_long.as_str(), "주소가 너무 깁니다."),
        ] {
            assert_eq!(
                resolve_newtab_search_input_with_settings(input, "bing", &[]),
                Err(message),
                "{input:?}",
            );
        }
        assert_eq!(
            resolve_newtab_search_input_with_engine("about:blank 뜻", "unknown-engine").unwrap(),
            search_url(DEFAULT_ENGINE, "about:blank 뜻").unwrap(),
        );
    }

    #[test]
    fn omnibox_searches_spaced_scheme_text_and_navigates_scheme_urls() {
        for input in ["about:blank 뜻", "chrome://settings 사용법"] {
            let result = normalize_omnibox_input_with_engine(input, "bing").unwrap();
            assert_eq!(result, search_url("bing", input).unwrap(), "{input:?}");
            let url = url::Url::parse(&result).unwrap();
            let query = url.query_pairs().find(|(key, _)| key == "q").unwrap().1;
            assert_eq!(query, input, "{input:?}");
        }
        for input in [
            "about:blank",
            "chrome://settings",
            "https://example.com/path",
        ] {
            assert_eq!(
                normalize_omnibox_input_with_engine(input, "bing").unwrap(),
                input,
            );
        }
        assert!(normalize_omnibox_input_with_engine("javascript:alert(1) 뜻", "bing").is_err());
    }

    #[test]
    fn omnibox_navigates_spaced_http_urls() {
        for (input, expected) in [
            (
                "http://127.0.0.1/reports/Q4 plan#review",
                "http://127.0.0.1/reports/Q4%20plan#review",
            ),
            (
                "https://127.0.0.1:8443/reports/Q4 plan?tab=a b#review",
                "https://127.0.0.1:8443/reports/Q4%20plan?tab=a%20b#review",
            ),
        ] {
            assert_eq!(
                normalize_omnibox_input_with_engine(input, "bing").as_deref(),
                Ok(expected),
                "{input:?}",
            );
        }
    }

    #[test]
    fn omnibox_rejects_invalid_http_urls_without_searching() {
        for input in [
            "http://127.0.0.1 secret",
            "http://example.org:99999",
            "https://",
        ] {
            assert_eq!(
                normalize_omnibox_input_with_engine(input, "bing"),
                Err("주소가 올바르지 않습니다. 호스트와 포트를 확인해 주세요."),
                "{input:?}",
            );
        }
    }

    #[test]
    fn implicit_host_search_preserves_query_in_selected_engine() {
        for input in [
            "inventory/readme.txt",
            "  inventory/readme.txt  ",
            "docs/v1.0/readme.txt",
            "foo?a=1.2",
            "foo#v1.2",
            "3.14",
            "/example.com",
            "example.com/a b",
            "user@localhost/foo",
            "example..com",
            "-example.com",
            "example-.com",
            "example.com:",
            "example.com:abc",
            "[not:ipv6]:8080",
            "[::1]8080",
        ] {
            assert_eq!(
                normalize_omnibox_input_with_engine(input, "naver").unwrap(),
                search_url("naver", input.trim()).unwrap(),
                "{input:?}",
            );
        }
    }

    #[test]
    fn implicit_hosts_resolve_to_urls() {
        for (input, expected) in [
            ("github.com/naru-browser", "https://github.com/naru-browser"),
            ("example.com/a.html", "https://example.com/a.html"),
            ("localhost:3000/app", "http://localhost:3000/app"),
            ("LOCALHOST?q=1", "http://LOCALHOST?q=1"),
            ("127.0.0.1:8080/a", "http://127.0.0.1:8080/a"),
            ("192.0.2.1/a", "https://192.0.2.1/a"),
            ("[::1]:8080/a", "http://[::1]:8080/a"),
            ("[2001:db8::1]/a", "https://[2001:db8::1]/a"),
            ("한국.kr", "https://한국.kr"),
            ("xn--bcher-kva.de", "https://xn--bcher-kva.de"),
            ("example.xn--p1ai", "https://example.xn--p1ai"),
        ] {
            assert_eq!(
                normalize_omnibox_input_with_engine(input, "naver").unwrap(),
                expected,
                "{input:?}",
            );
        }
    }

    #[test]
    fn bare_email_search_preserves_query_in_selected_engine() {
        for input in ["me@example.com", "a@한국.com", "  a@한국.com  "] {
            let result = normalize_omnibox_input_with_engine(input, "naver").unwrap();
            let url = url::Url::parse(&result).unwrap();
            assert_eq!(url.host_str(), Some("search.naver.com"));
            let query = url.query_pairs().find(|(key, _)| key == "query").unwrap().1;
            assert_eq!(query, input.trim());
        }
    }

    #[test]
    fn at_sign_in_explicit_url_path_or_query_preserves_navigation() {
        for (input, expected) in [
            ("https://me@example.com/", "https://me@example.com/"),
            ("example.com/@me", "https://example.com/@me"),
            ("example.com/?q=a@b", "https://example.com/?q=a@b"),
        ] {
            let result = normalize_omnibox_input_with_engine(input, "naver").unwrap();
            assert_eq!(result, expected);
        }
    }
}
