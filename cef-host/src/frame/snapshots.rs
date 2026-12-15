use super::{MAX_CLOSED_HISTORY, MAX_URL_BYTES};
use crate::frame_session;

#[derive(Clone, Debug)]
pub(crate) struct TabSnapshot {
    pub id: i32,
    pub browser_id: Option<i32>,
    pub url: String,
    pub title: String,
    pub custom_title: Option<String>,
    pub favicon_url: Option<String>,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub pinned: bool,
    pub muted: bool,
    pub audible: bool,
    pub zoom_percent: Option<i32>,
    pub is_naru: bool,
    pub group_id: Option<String>,
    pub sleeping: bool,
}

impl TabSnapshot {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "browser_id": self.browser_id,
            "url": self.url,
            "title": self.title,
            "custom_title": self.custom_title,
            "favicon_url": self.favicon_url,
            "loading": self.loading,
            "can_go_back": self.can_go_back,
            "can_go_forward": self.can_go_forward,
            "pinned": self.pinned,
            "muted": self.muted,
            "audible": self.audible,
            "zoom_percent": self.zoom_percent,
            "is_naru": self.is_naru,
            "group_id": self.group_id,
            "sleeping": self.sleeping,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FindSnapshot {
    pub open: bool,
    pub query: String,
    pub count: i32,
    pub active_ordinal: i32,
    pub focus_seq: u64,
}

impl FindSnapshot {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "open": self.open,
            "query": self.query,
            "count": self.count,
            "active_ordinal": self.active_ordinal,
            "focus_seq": self.focus_seq,
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DownloadToastSnapshot {
    pub id: u32,
    pub file_name: String,
    pub received_bytes: i64,
    pub total_bytes: i64,
    pub state: &'static str,
    pub paused: bool,
    pub can_open_folder: bool,
    pub url: Option<String>,
}

pub(crate) fn sanitize_http_download_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_URL_BYTES
        || trimmed
            .chars()
            .any(|c| c.is_control() || naru_browser::channels::is_bidi_or_format_char(c))
    {
        return None;
    }
    let mut parsed = url::Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if (scheme != "http" && scheme != "https") || parsed.host_str().is_none() {
        return None;
    }
    if parsed.set_username("").is_err() || parsed.set_password(None).is_err() {
        return None;
    }
    Some(parsed.to_string())
}

impl DownloadToastSnapshot {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        let safe_url = self.url.as_deref().and_then(sanitize_http_download_url);
        serde_json::json!({
            "id": self.id,
            "file_name": self.file_name,
            "received_bytes": self.received_bytes,
            "total_bytes": self.total_bytes,
            "state": self.state,
            "paused": self.paused,
            "can_open_folder": self.can_open_folder,
            "url": safe_url,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LoginSaveHint {
    pub tab_id: i32,
    pub origin: String,
    pub mode: String,
    pub entry_name: String,
    pub username_label: Option<String>,
}

impl LoginSaveHint {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "tab_id": self.tab_id,
            "origin": self.origin,
            "mode": self.mode,
            "entry_name": self.entry_name,
            "username_label": self.username_label,
        })
    }
}

pub(crate) fn build_vault_save_prompt_fragment(hint: &LoginSaveHint) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    ser.append_pair("mode", &hint.mode);
    ser.append_pair("origin", &hint.origin);
    ser.append_pair("entry", &hint.entry_name);
    if let Some(ref user) = hint.username_label {
        ser.append_pair("username", user);
    }
    format!("save-prompt={}", ser.finish())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingSelectionPrompt {
    pub seq: u64,
    pub kind: String,
    pub prompt: String,
    pub source_title: String,
    pub source_url: String,
}

impl PendingSelectionPrompt {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "seq": self.seq,
            "kind": self.kind,
            "prompt": self.prompt,
            "source_title": self.source_title,
            "source_url": self.source_url,
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct WindowSnapshot {
    pub window_id: i32,
    pub is_private: bool,
    pub is_app_window: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub sidebar_collapsed: bool,
    pub sidepanel_open: bool,
    pub dark_theme: bool,
    pub bookmarks_bar_visible: bool,
    pub sidebar_width: i32,
    pub sidepanel_width: i32,
    pub split_ratio: i32,
    pub active_tab_id: Option<i32>,
    pub split_tab_id: Option<i32>,
    pub tabs: Vec<TabSnapshot>,
    pub mru_tab_ids: Vec<i32>,
    pub tab_groups: Vec<frame_session::SavedTabGroup>,
    pub closed_count: usize,
    pub closed_tabs: Vec<(String, String)>,
    pub omnibox_focus_seq: u64,
    pub command_palette_seq: u64,
    pub overlay_close_seq: u64,
    pub reader_active: bool,
    pub reader_eligible: bool,
    pub inline_media_active: bool,
    pub find: FindSnapshot,
    pub login_save_hint: Option<LoginSaveHint>,
    pub pending_selection_prompt: Option<PendingSelectionPrompt>,
}

impl WindowSnapshot {
    pub(crate) fn to_json(
        &self,
        bookmarks: &[frame_session::SavedBookmarkTile],
        downloads: &[DownloadToastSnapshot],
    ) -> serde_json::Value {
        let controls = super::profile_controls();
        let closed_tabs: Vec<serde_json::Value> = if self.is_private {
            Vec::new()
        } else {
            self.closed_tabs
                .iter()
                .rev()
                .take(MAX_CLOSED_HISTORY)
                .map(|(title, url)| serde_json::json!({ "title": title, "url": url }))
                .collect()
        };
        let bookmark_json: Vec<serde_json::Value> = if self.is_private {
            Vec::new()
        } else {
            bookmarks
                .iter()
                .map(frame_session::SavedBookmarkTile::to_json)
                .collect()
        };
        let downloads_json: Vec<serde_json::Value> = if self.is_private {
            Vec::new()
        } else {
            downloads
                .iter()
                .map(DownloadToastSnapshot::to_json)
                .collect()
        };
        let groups_json: Vec<serde_json::Value> = self
            .tab_groups
            .iter()
            .map(frame_session::SavedTabGroup::to_json)
            .collect();

        let tabs_json: Vec<serde_json::Value> = self
            .tabs
            .iter()
            .map(|t| {
                let mut val = t.to_json();
                if self.is_private {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("favicon_url".to_string(), serde_json::Value::Null);
                    }
                }
                val
            })
            .collect();

        serde_json::json!({
            "window_id": self.window_id,
            "is_private": self.is_private,
            "is_app_window": self.is_app_window,
            "maximized": self.maximized,
            "fullscreen": self.fullscreen,
            "sidebar_collapsed": self.sidebar_collapsed,
            "sidepanel_open": if self.is_private { false } else { self.sidepanel_open },
            "dark_theme": self.dark_theme,
            "bookmarks_bar_visible": if self.is_private { false } else { self.bookmarks_bar_visible },
            "sidebar_bookmarks": !self.is_private && controls.sidebar_bookmarks,
            "sidebar_recent_chats": controls.sidebar_recent_chats,
            "tab_switch_order": controls.tab_switch_order,
            "new_tab_position": controls.new_tab_position,
            "sidebar_width": self.sidebar_width,
            "sidepanel_width": self.sidepanel_width,
            "split_ratio": self.split_ratio,
            "active_tab_id": self.active_tab_id,
            "split_tab_id": self.split_tab_id,
            "tabs": tabs_json,
            "mru_tab_ids": self.mru_tab_ids,
            "tab_groups": groups_json,
            "closed_count": if self.is_private { 0 } else { self.closed_count },
            "closed_tabs": closed_tabs,
            "bookmarks": bookmark_json,
            "find": self.find.to_json(),
            "downloads": downloads_json,
            "omnibox_focus_seq": self.omnibox_focus_seq,
            "command_palette_seq": self.command_palette_seq,
            "overlay_close_seq": self.overlay_close_seq,
            "readerActive": self.reader_active,
            "readerEligible": self.reader_eligible,
            "mediaWindowSupported": cfg!(windows) && !self.is_private && !self.is_app_window,
            "inlineMediaActive": self.inline_media_active && !self.is_private && !self.is_app_window,
            "login_save_hint": if self.is_private {
                serde_json::Value::Null
            } else {
                self.login_save_hint
                    .as_ref()
                    .map_or(serde_json::Value::Null, LoginSaveHint::to_json)
            },
        })
    }
}
