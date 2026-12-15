//! Alloy custom-frame permission & JS dialog handlers (`PermissionHandler` + `JsdialogHandler`).
//!
//! Design invariants:
//! - Never invokes CEF callbacks (`MediaAccessCallback`, `PermissionPromptCallback`,
//!   `JsdialogCallback`) while holding any `Mutex` or `RefCell` borrow.
//! - Keeps CEF ref-counted callbacks strictly on the CEF UI thread (`thread_local!`),
//!   while exposing pure-data `Send` snapshots via `Mutex` for `/v1/frame` HTTP reads.
//! - Rejects permissions on internal Chrome panes (`frame::is_chrome_browser`).
//! - Isolates private windows (OTR) completely from `<profile>/naru/site-permissions.json`.

use cef::rc::Rc;
use cef::{
    wrap_jsdialog_handler, wrap_permission_handler, Browser, CefString, ContentSettingTypes,
    ContentSettingValues, Frame, ImplBrowser, ImplJsdialogCallback, ImplJsdialogHandler,
    ImplMediaAccessCallback, ImplPermissionHandler, ImplPermissionPromptCallback, ImplRequestContext,
    JsdialogCallback, JsdialogHandler, JsdialogType, MediaAccessCallback, MediaAccessPermissionTypes,
    PermissionHandler, PermissionPromptCallback, PermissionRequestResult, PermissionRequestTypes,
    WrapJsdialogHandler, WrapPermissionHandler,
};
use naru_browser::browser_site_perms::{
    normalize_web_origin, BrowserPermissionKind, SitePermissionDecision, SitePermissionRule,
    SitePermissionStore,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
fn spawn_native_prompt_dialog<F>(
    hwnd: isize,
    title: String,
    message: String,
    yes_no: bool,
    on_done: F,
) where
    F: FnOnce(bool) + Send + 'static,
{
    let done_slot = std::sync::Arc::new(std::sync::Mutex::new(Some(on_done)));
    let done_worker = std::sync::Arc::clone(&done_slot);
    if std::thread::Builder::new()
        .name("naru-native-dialog".into())
        .spawn(move || {
            #[link(name = "user32")]
            extern "system" {
                fn MessageBoxW(
                    h_wnd: *mut std::ffi::c_void,
                    lp_text: *const u16,
                    lp_caption: *const u16,
                    u_type: u32,
                ) -> i32;
            }
            const MB_OK: u32 = 0x0000_0000;
            const MB_YESNO: u32 = 0x0000_0004;
            const MB_ICONQUESTION: u32 = 0x0000_0020;
            const MB_ICONINFORMATION: u32 = 0x0000_0040;
            const MB_TOPMOST: u32 = 0x0004_0000;
            const IDOK: i32 = 1;
            const IDYES: i32 = 6;
            let text_w: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
            let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let flags = if yes_no {
                MB_YESNO | MB_ICONQUESTION | MB_TOPMOST
            } else {
                MB_OK | MB_ICONINFORMATION | MB_TOPMOST
            };
            // SAFETY: UTF-16 buffers are NUL-terminated and live across the synchronous call.
            let res = unsafe {
                MessageBoxW(
                    hwnd as *mut std::ffi::c_void,
                    text_w.as_ptr(),
                    title_w.as_ptr(),
                    flags,
                )
            };
            let accepted = if yes_no { res == IDYES } else { res == IDOK };
            let _ = crate::ui_thread::post(move || {
                if let Some(cb) = done_worker.lock().ok().and_then(|mut g| g.take()) {
                    cb(accepted);
                }
            });
        })
        .is_err()
    {
        let _ = crate::ui_thread::post(move || {
            if let Some(cb) = done_slot.lock().ok().and_then(|mut g| g.take()) {
                cb(false);
            }
        });
    }
}

#[cfg(not(windows))]
fn spawn_native_prompt_dialog<F>(
    _hwnd: isize,
    _title: String,
    _message: String,
    _yes_no: bool,
    on_done: F,
) where
    F: FnOnce(bool) + Send + 'static,
{
    let _ = crate::ui_thread::post(move || on_done(false));
}

const MAX_DIALOG_MSG_CHARS: usize = 1000;
const MAX_DIALOG_DEFAULT_CHARS: usize = 512;
const MAX_PENDING_PER_WINDOW: usize = 16;

static NEXT_PROMPT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub(crate) struct PendingPermissionSnapshot {
    pub id: u64,
    pub browser_id: i32,
    pub cef_prompt_id: Option<u64>,
    pub requested_mask: u32,
    pub origin: String,
    pub display_origin: String,
    pub labels: Vec<String>,
    pub persistable_kinds: Vec<BrowserPermissionKind>,
    pub can_persist: bool,
}

impl PendingPermissionSnapshot {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "browser_id": self.browser_id,
            "origin": self.origin,
            "display_origin": self.display_origin,
            "labels": self.labels,
            "permissions": self.persistable_kinds.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
            "can_persist": self.can_persist,
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PendingDialogSnapshot {
    pub id: u64,
    pub browser_id: i32,
    pub dialog_type: &'static str,
    pub origin: String,
    pub display_origin: String,
    pub message: String,
    pub default_prompt: String,
    pub is_reload: bool,
}

impl PendingDialogSnapshot {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "browser_id": self.browser_id,
            "dialog_type": self.dialog_type,
            "origin": self.origin,
            "display_origin": self.display_origin,
            "message": self.message,
            "default_prompt": self.default_prompt,
            "is_reload": self.is_reload,
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PendingAuthSnapshot {
    pub id: u64,
    pub browser_id: i32,
    pub origin: String,
    pub display_origin: String,
    pub host: String,
    pub port: i32,
    pub realm: String,
    pub scheme: String,
    pub is_proxy: bool,
}

impl PendingAuthSnapshot {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "browser_id": self.browser_id,
            "origin": self.origin,
            "display_origin": self.display_origin,
            "host": self.host,
            "port": self.port,
            "realm": self.realm,
            "scheme": self.scheme,
            "is_proxy": self.is_proxy,
        })
    }
}

enum PendingPermissionCallback {
    Media(MediaAccessCallback),
    Prompt(PermissionPromptCallback),
}

#[derive(Default)]
struct UiThreadCallbacks {
    permissions: HashMap<u64, PendingPermissionCallback>,
    dialogs: HashMap<u64, JsdialogCallback>,
}

thread_local! {
    static CALLBACKS: RefCell<UiThreadCallbacks> = RefCell::new(UiThreadCallbacks::default());
}

#[derive(Default)]
struct DialogState {
    profile_override: Option<PathBuf>,
    store: Option<SitePermissionStore>,
    otr_rules: HashMap<i32, HashMap<(String, BrowserPermissionKind), SitePermissionDecision>>,
    pending_permissions: HashMap<i32, Vec<PendingPermissionSnapshot>>,
    pending_dialogs: HashMap<i32, Vec<PendingDialogSnapshot>>,
    pending_auth: HashMap<i32, Vec<PendingAuthSnapshot>>,
    active_media_browsers: std::collections::HashSet<i32>,
}

/// Cross-thread store for CEF `AuthCallback`s (`RequestHandler::auth_credentials` runs on IO thread,
/// while resolution/cleanup happens on UI/API threads; `cef::RefGuard` is `Send + Sync`).
fn auth_callbacks() -> &'static Mutex<HashMap<u64, cef::AuthCallback>> {
    static AUTH_CBS: OnceLock<Mutex<HashMap<u64, cef::AuthCallback>>> = OnceLock::new();
    AUTH_CBS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_auth_callbacks() -> MutexGuard<'static, HashMap<u64, cef::AuthCallback>> {
    match auth_callbacks().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn state() -> &'static Mutex<DialogState> {
    static STATE: OnceLock<Mutex<DialogState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(DialogState::default()))
}

fn lock_state() -> MutexGuard<'static, DialogState> {
    match state().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn ensure_store(st: &mut DialogState) -> Option<&mut SitePermissionStore> {
    if st.store.is_none() {
        let dir = st
            .profile_override
            .clone()
            .or_else(|| crate::config::try_get().map(|c| c.profile_dir.clone()));
        if let Some(profile_dir) = dir {
            st.store = Some(SitePermissionStore::load(&profile_dir));
        }
    }
    st.store.as_mut()
}

pub(crate) fn invalidate_site_permissions_cache() {
    lock_state().store = None;
}

fn normal_content_setting(permission: BrowserPermissionKind) -> Option<ContentSettingTypes> {
    use BrowserPermissionKind::*;
    match permission {
        Notifications => Some(ContentSettingTypes::NOTIFICATIONS),
        Camera => Some(ContentSettingTypes::MEDIASTREAM_CAMERA),
        Microphone => Some(ContentSettingTypes::MEDIASTREAM_MIC),
        Geolocation => Some(ContentSettingTypes::GEOLOCATION),
        Clipboard => Some(ContentSettingTypes::CLIPBOARD_READ_WRITE),
        Popups | Autoplay => None,
    }
}

fn reset_normal_content_setting(origin: &str, content_type: ContentSettingTypes) {
    if cef::currently_on(cef::ThreadId::UI) == 0 {
        return;
    }
    // The global and API-handler contexts share the same persistent profile
    // and content settings map. The global context also works without an open tab.
    if let Some(context) = cef::request_context_get_global_context() {
        let origin = CefString::from(origin);
        // Drop Chromium's saved decision so an eligible request reaches Naru's prompt handler.
        context.set_content_setting(
            Some(&origin),
            Some(&origin),
            content_type,
            ContentSettingValues::DEFAULT,
        );
    }
}

fn normal_site_permission_rules(store: &SitePermissionStore) -> Vec<SitePermissionRule> {
    store.rules().into_iter()
        .filter(|rule| normal_content_setting(rule.permission).is_some())
        .collect()
}

pub(crate) fn list_site_permissions() -> Vec<SitePermissionRule> {
    ensure_store(&mut lock_state())
        .map(|store| normal_site_permission_rules(store))
        .unwrap_or_default()
}

pub(crate) fn set_normal_site_permission(
    origin: &str,
    permission: BrowserPermissionKind,
    decision: SitePermissionDecision,
) -> Result<Vec<SitePermissionRule>, String> {
    let content_type = normal_content_setting(permission).ok_or("unsupported_site_permission")?;
    let origin = normalize_web_origin(origin)?;
    let rules = {
        let mut state = lock_state();
        let store = ensure_store(&mut state).ok_or("site_permission_store_unavailable")?;
        store.set(&origin, permission, decision, unix_millis())?;
        normal_site_permission_rules(store)
    };
    reset_normal_content_setting(&origin, content_type);
    crate::frame::notify_revision_bump();
    Ok(rules)
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn format_display_origin(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "현재 페이지".to_string();
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        if let Some(host) = parsed.host_str() {
            if let Some(port) = parsed.port() {
                return format!("{host}:{port}");
            }
            return host.to_string();
        }
    }
    trimmed.chars().take(96).collect()
}

fn sanitize_dialog_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .take(max_chars)
        .collect()
}

struct ParsedPermissionBits {
    labels: Vec<String>,
    persistable_kinds: Vec<BrowserPermissionKind>,
    has_unmapped: bool,
}

fn parse_media_bits(mask: u32) -> ParsedPermissionBits {
    let mut labels = Vec::new();
    let mut persistable_kinds = Vec::new();
    let mut has_unmapped = false;

    let video_bit = MediaAccessPermissionTypes::DEVICE_VIDEO_CAPTURE.get_raw() as u32;
    let audio_bit = MediaAccessPermissionTypes::DEVICE_AUDIO_CAPTURE.get_raw() as u32;
    let desktop_mask = (MediaAccessPermissionTypes::DESKTOP_AUDIO_CAPTURE.get_raw() as u32)
        | (MediaAccessPermissionTypes::DESKTOP_VIDEO_CAPTURE.get_raw() as u32);
    let known_mask = video_bit | audio_bit | desktop_mask;

    if (mask & video_bit) != 0 {
        labels.push("카메라".to_string());
        persistable_kinds.push(BrowserPermissionKind::Camera);
    }
    if (mask & audio_bit) != 0 {
        labels.push("마이크".to_string());
        persistable_kinds.push(BrowserPermissionKind::Microphone);
    }
    if (mask & desktop_mask) != 0 {
        labels.push("화면 공유".to_string());
        has_unmapped = true;
    }
    if (mask & !known_mask) != 0 {
        labels.push("기타 미디어 권한".to_string());
        has_unmapped = true;
    }
    if labels.is_empty() {
        labels.push("미디어 장치".to_string());
        has_unmapped = true;
    }
    ParsedPermissionBits {
        labels,
        persistable_kinds,
        has_unmapped,
    }
}

fn parse_prompt_bits(mask: u32) -> ParsedPermissionBits {
    let mut labels = Vec::new();
    let mut persistable_kinds = Vec::new();
    let mut has_unmapped = false;

    let known_map: &[(u32, &str, Option<BrowserPermissionKind>)] = &[
        (
            PermissionRequestTypes::NOTIFICATIONS.get_raw() as u32,
            "알림",
            Some(BrowserPermissionKind::Notifications),
        ),
        (
            PermissionRequestTypes::CAMERA_STREAM.get_raw() as u32,
            "카메라",
            Some(BrowserPermissionKind::Camera),
        ),
        (
            PermissionRequestTypes::CAMERA_PAN_TILT_ZOOM.get_raw() as u32,
            "카메라 제어",
            None,
        ),
        (
            PermissionRequestTypes::MIC_STREAM.get_raw() as u32,
            "마이크",
            Some(BrowserPermissionKind::Microphone),
        ),
        (
            PermissionRequestTypes::GEOLOCATION.get_raw() as u32,
            "위치 정보",
            Some(BrowserPermissionKind::Geolocation),
        ),
        (
            PermissionRequestTypes::CLIPBOARD.get_raw() as u32,
            "클립보드",
            Some(BrowserPermissionKind::Clipboard),
        ),
        (
            PermissionRequestTypes::MULTIPLE_DOWNLOADS.get_raw() as u32,
            "여러 파일 다운로드",
            None,
        ),
        (
            PermissionRequestTypes::FILE_SYSTEM_ACCESS.get_raw() as u32,
            "로컬 파일 접근",
            None,
        ),
        (
            PermissionRequestTypes::MIDI_SYSEX.get_raw() as u32,
            "MIDI 장치",
            None,
        ),
        (
            PermissionRequestTypes::LOCAL_NETWORK.get_raw() as u32,
            "로컬 네트워크",
            None,
        ),
        (
            PermissionRequestTypes::LOOPBACK_NETWORK.get_raw() as u32,
            "로컬 호스트 연결",
            None,
        ),
        (
            PermissionRequestTypes::LOCAL_FONTS.get_raw() as u32,
            "로컬 글꼴",
            None,
        ),
        (
            PermissionRequestTypes::WINDOW_MANAGEMENT.get_raw() as u32,
            "창 배치 관리",
            None,
        ),
        (
            PermissionRequestTypes::IDLE_DETECTION.get_raw() as u32,
            "유휴 상태 감지",
            None,
        ),
        (
            PermissionRequestTypes::POINTER_LOCK.get_raw() as u32,
            "마우스 포인터 잠금",
            None,
        ),
        (
            PermissionRequestTypes::KEYBOARD_LOCK.get_raw() as u32,
            "키보드 잠금",
            None,
        ),
        (
            PermissionRequestTypes::STORAGE_ACCESS.get_raw() as u32,
            "저장소 접근",
            None,
        ),
        (
            PermissionRequestTypes::TOP_LEVEL_STORAGE_ACCESS.get_raw() as u32,
            "상위 저장소 접근",
            None,
        ),
        (
            PermissionRequestTypes::VR_SESSION.get_raw() as u32,
            "VR 장치",
            None,
        ),
        (
            PermissionRequestTypes::AR_SESSION.get_raw() as u32,
            "AR 장치",
            None,
        ),
        (
            PermissionRequestTypes::SENSORS.get_raw() as u32,
            "기기 센서",
            None,
        ),
    ];

    let mut known_mask = 0u32;
    for (bit, label, mapped) in known_map {
        known_mask |= *bit;
        if (mask & *bit) != 0 {
            if !labels.iter().any(|l| l == label) {
                labels.push((*label).to_string());
            }
            match mapped {
                Some(kind) => {
                    if !persistable_kinds.contains(kind) {
                        persistable_kinds.push(*kind);
                    }
                }
                None => has_unmapped = true,
            }
        }
    }
    if (mask & !known_mask) != 0 {
        has_unmapped = true;
        if !labels.iter().any(|l| l == "기타 브라우저 권한") {
            labels.push("기타 브라우저 권한".to_string());
        }
    }
    if labels.is_empty() {
        labels.push("브라우저 권한".to_string());
        has_unmapped = true;
    }

    ParsedPermissionBits {
        labels,
        persistable_kinds,
        has_unmapped,
    }
}

fn can_persist_request(parsed: &ParsedPermissionBits, origin: &str) -> bool {
    !parsed.has_unmapped
        && !parsed.persistable_kinds.is_empty()
        && normalize_web_origin(origin).is_ok()
}

fn evaluate_stored_decision(
    st: &mut DialogState,
    window_id: i32,
    is_private: bool,
    origin: &str,
    parsed: &ParsedPermissionBits,
) -> SitePermissionDecision {
    if parsed.has_unmapped || parsed.persistable_kinds.is_empty() {
        return SitePermissionDecision::Ask;
    }
    let Ok(public_origin) = normalize_web_origin(origin) else {
        return SitePermissionDecision::Ask;
    };
    let mut all_allow = true;
    for kind in &parsed.persistable_kinds {
        let dec = if is_private {
            st.otr_rules
                .get(&window_id)
                .and_then(|m| m.get(&(public_origin.clone(), *kind)).copied())
                .unwrap_or(SitePermissionDecision::Ask)
        } else {
            ensure_store(st)
                .map(|s| s.decision(&public_origin, *kind))
                .unwrap_or(SitePermissionDecision::Ask)
        };
        match dec {
            SitePermissionDecision::Block => return SitePermissionDecision::Block,
            SitePermissionDecision::Ask => all_allow = false,
            SitePermissionDecision::Allow => {}
        }
    }
    if all_allow {
        SitePermissionDecision::Allow
    } else {
        SitePermissionDecision::Ask
    }
}

pub(crate) fn snapshot_for_window(
    window_id: i32,
    is_private: bool,
    active_browser_id: Option<i32>,
    split_browser_id: Option<i32>,
    active_url: Option<&str>,
) -> (
    Option<serde_json::Value>,
    Option<serde_json::Value>,
    serde_json::Value,
) {
    let mut st = lock_state();
    let is_visible_browser = |bid: i32| {
        active_browser_id == Some(bid) || split_browser_id == Some(bid)
    };
    let pending_perm = st
        .pending_permissions
        .get(&window_id)
        .and_then(|v| v.iter().find(|p| is_visible_browser(p.browser_id)))
        .map(PendingPermissionSnapshot::to_json);
    let pending_dialog = st
        .pending_dialogs
        .get(&window_id)
        .and_then(|v| v.iter().find(|d| is_visible_browser(d.browser_id)))
        .map(PendingDialogSnapshot::to_json);

    let site_perms = match active_url.and_then(|u| normalize_web_origin(u).ok()) {
        Some(norm) => {
            let mut rules_obj = serde_json::Map::new();
            for kind in BrowserPermissionKind::ALL {
                let dec = if is_private {
                    st.otr_rules
                        .get(&window_id)
                        .and_then(|m| m.get(&(norm.clone(), kind)).copied())
                        .unwrap_or(SitePermissionDecision::Ask)
                } else {
                    ensure_store(&mut st)
                        .map(|s| s.decision(&norm, kind))
                        .unwrap_or(SitePermissionDecision::Ask)
                };
                rules_obj.insert(
                    kind.as_str().to_string(),
                    serde_json::Value::String(dec.as_str().to_string()),
                );
            }
            serde_json::json!({
                "origin": norm,
                "persistable": true,
                "is_private": is_private,
                "rules": rules_obj,
            })
        }
        None => serde_json::json!({
            "origin": serde_json::Value::Null,
            "persistable": false,
            "is_private": is_private,
            "rules": {},
        }),
    };
    (pending_perm, pending_dialog, site_perms)
}

pub(crate) fn resolve_permission(
    window_id: i32,
    prompt_id: u64,
    allow: bool,
    persist: bool,
    is_private: bool,
) -> bool {
    let removed = {
        let mut st = lock_state();
        let Some(queue) = st.pending_permissions.get_mut(&window_id) else {
            return false;
        };
        let Some(pos) = queue.iter().position(|p| p.id == prompt_id) else {
            return false;
        };
        let entry = queue.remove(pos);
        if queue.is_empty() {
            st.pending_permissions.remove(&window_id);
        }

        if persist && entry.can_persist && !entry.persistable_kinds.is_empty() {
            let decision = if allow {
                SitePermissionDecision::Allow
            } else {
                SitePermissionDecision::Block
            };
            if let Ok(public_origin) = normalize_web_origin(&entry.origin) {
                let now_ms = unix_millis();
                if is_private {
                    let map = st.otr_rules.entry(window_id).or_default();
                    for kind in &entry.persistable_kinds {
                        map.insert((public_origin.clone(), *kind), decision);
                    }
                } else if let Some(store) = ensure_store(&mut st) {
                    for kind in &entry.persistable_kinds {
                        if let Err(err) = store.set(&public_origin, *kind, decision, now_ms) {
                            crate::config::host_log(&format!(
                                "frame_dialogs: failed to persist site permission: {err}"
                            ));
                        }
                    }
                }
            }
        }
        entry
    };

    // Never hold Mutex or RefCell borrow across CEF callback invocation.
    let cb_opt = CALLBACKS.with(|c| c.borrow_mut().permissions.remove(&prompt_id));
    if let Some(cb) = cb_opt {
        match cb {
            PendingPermissionCallback::Media(media_cb) => {
                if allow {
                    lock_state().active_media_browsers.insert(removed.browser_id);
                    media_cb.cont(removed.requested_mask);
                } else {
                    media_cb.cancel();
                }
            }
            PendingPermissionCallback::Prompt(prompt_cb) => {
                let result = if allow {
                    if removed.persistable_kinds.iter().any(|k| {
                        matches!(k, BrowserPermissionKind::Camera | BrowserPermissionKind::Microphone)
                    }) {
                        lock_state().active_media_browsers.insert(removed.browser_id);
                    }
                    PermissionRequestResult::ACCEPT
                } else {
                    PermissionRequestResult::DENY
                };
                prompt_cb.cont(result);
            }
        }
    }
    crate::frame::notify_revision_bump();
    true
}

pub(crate) fn is_browser_capturing_media(browser_id: i32) -> bool {
    lock_state().active_media_browsers.contains(&browser_id)
}

pub(crate) fn has_pending_dialog_or_permission(browser_id: i32) -> bool {
    let st = lock_state();
    st.pending_dialogs
        .values()
        .any(|q| q.iter().any(|d| d.browser_id == browser_id))
        || st
            .pending_permissions
            .values()
            .any(|q| q.iter().any(|p| p.browser_id == browser_id))
        || st
            .pending_auth
            .values()
            .any(|q| q.iter().any(|a| a.browser_id == browser_id))
}

pub(crate) fn resolve_dialog(
    window_id: i32,
    dialog_id: u64,
    accept: bool,
    prompt_text: Option<&str>,
) -> bool {
    let (found, cancelled_beforeunload_bid) = {
        let mut st = lock_state();
        let Some(queue) = st.pending_dialogs.get_mut(&window_id) else {
            return false;
        };
        let Some(pos) = queue.iter().position(|d| d.id == dialog_id) else {
            return false;
        };
        let removed = queue.remove(pos);
        let cancel_bid = (removed.dialog_type == "beforeunload" && !accept).then_some(removed.browser_id);
        if queue.is_empty() {
            st.pending_dialogs.remove(&window_id);
        }
        (true, cancel_bid)
    };
    if !found {
        return false;
    }

    let cb_opt = CALLBACKS.with(|c| c.borrow_mut().dialogs.remove(&dialog_id));
    if let Some(cb) = cb_opt {
        let text_owned = prompt_text.map(|s| sanitize_dialog_text(s, MAX_DIALOG_DEFAULT_CHARS));
        let cef_input = text_owned.as_deref().map(CefString::from);
        cb.cont(i32::from(accept), cef_input.as_ref());
    }
    if let Some(bid) = cancelled_beforeunload_bid {
        crate::frame::cancel_workspace_replace_on_beforeunload(bid);
    }
    crate::frame::notify_revision_bump();
    true
}

pub(crate) fn set_site_permission(
    window_id: i32,
    is_private: bool,
    origin: &str,
    permission: BrowserPermissionKind,
    decision: SitePermissionDecision,
) -> Result<(), String> {
    let norm = normalize_web_origin(origin)?;
    if is_private {
        let mut st = lock_state();
        let map = st.otr_rules.entry(window_id).or_default();
        if decision == SitePermissionDecision::Ask {
            map.remove(&(norm, permission));
        } else {
            map.insert((norm, permission), decision);
        }
    } else {
        let mut st = lock_state();
        let store = ensure_store(&mut st)
            .ok_or_else(|| "프로필 경로가 초기화되지 않아 권한을 저장할 수 없습니다.".to_string())?;
        store.set(&norm, permission, decision, unix_millis())?;
        drop(st);
        if let Some(content_type) = normal_content_setting(permission) {
            reset_normal_content_setting(&norm, content_type);
        }
    }
    crate::frame::notify_revision_bump();
    Ok(())
}

pub(crate) fn clear_for_browser(browser_id: i32) {
    clear_auth_for_browser(browser_id);
    let (removed_perm_ids, removed_dialog_ids) = {
        let mut st = lock_state();
        st.active_media_browsers.remove(&browser_id);
        let mut perm_ids = Vec::new();
        for queue in st.pending_permissions.values_mut() {
            let mut i = 0;
            while i < queue.len() {
                if queue[i].browser_id == browser_id {
                    perm_ids.push(queue.remove(i).id);
                } else {
                    i += 1;
                }
            }
        }
        st.pending_permissions.retain(|_, q| !q.is_empty());

        let mut dialog_ids = Vec::new();
        for queue in st.pending_dialogs.values_mut() {
            let mut i = 0;
            while i < queue.len() {
                if queue[i].browser_id == browser_id {
                    dialog_ids.push(queue.remove(i).id);
                } else {
                    i += 1;
                }
            }
        }
        st.pending_dialogs.retain(|_, q| !q.is_empty());
        (perm_ids, dialog_ids)
    };

    if !removed_perm_ids.is_empty() || !removed_dialog_ids.is_empty() {
        let mut removed_perms = Vec::new();
        let mut removed_dialogs = Vec::new();
        CALLBACKS.with(|c| {
            let mut c = c.borrow_mut();
            for id in &removed_perm_ids {
                if let Some(cb) = c.permissions.remove(id) {
                    removed_perms.push(cb);
                }
            }
            for id in &removed_dialog_ids {
                if let Some(cb) = c.dialogs.remove(id) {
                    removed_dialogs.push(cb);
                }
            }
        });
        // Drop CEF callbacks outside the `CALLBACKS` RefCell borrow to avoid re-entrant borrow panics.
        drop(removed_perms);
        drop(removed_dialogs);
        crate::frame::notify_revision_bump();
    }
}

pub(crate) fn clear_media_permissions_for_browser(browser_id: i32) {
    let removed_perm_ids = {
        let mut st = lock_state();
        st.active_media_browsers.remove(&browser_id);
        let mut perm_ids = Vec::new();
        for queue in st.pending_permissions.values_mut() {
            let mut i = 0;
            while i < queue.len() {
                if queue[i].browser_id == browser_id && queue[i].cef_prompt_id.is_none() {
                    perm_ids.push(queue.remove(i).id);
                } else {
                    i += 1;
                }
            }
        }
        st.pending_permissions.retain(|_, q| !q.is_empty());
        perm_ids
    };
    if !removed_perm_ids.is_empty() {
        let mut removed_perms = Vec::new();
        CALLBACKS.with(|c| {
            let mut c = c.borrow_mut();
            for id in &removed_perm_ids {
                if let Some(cb) = c.permissions.remove(id) {
                    removed_perms.push(cb);
                }
            }
        });
        for cb in removed_perms {
            match cb {
                PendingPermissionCallback::Media(m) => m.cancel(),
                PendingPermissionCallback::Prompt(p) => p.cont(PermissionRequestResult::DENY),
            }
        }
        crate::frame::notify_revision_bump();
    }
}

pub(crate) fn clear_for_window(window_id: i32) {
    clear_auth_for_window(window_id);
    let (removed_perm_ids, removed_dialog_ids) = {
        let mut st = lock_state();
        st.otr_rules.remove(&window_id);
        let perm_ids = st
            .pending_permissions
            .remove(&window_id)
            .unwrap_or_default()
            .into_iter()
            .map(|p| {
                st.active_media_browsers.remove(&p.browser_id);
                p.id
            })
            .collect::<Vec<_>>();
        let dialog_ids = st
            .pending_dialogs
            .remove(&window_id)
            .unwrap_or_default()
            .into_iter()
            .map(|d| d.id)
            .collect::<Vec<_>>();
        (perm_ids, dialog_ids)
    };

    if !removed_perm_ids.is_empty() || !removed_dialog_ids.is_empty() {
        let mut removed_perms = Vec::new();
        let mut removed_dialogs = Vec::new();
        CALLBACKS.with(|c| {
            let mut c = c.borrow_mut();
            for id in &removed_perm_ids {
                if let Some(cb) = c.permissions.remove(id) {
                    removed_perms.push(cb);
                }
            }
            for id in &removed_dialog_ids {
                if let Some(cb) = c.dialogs.remove(id) {
                    removed_dialogs.push(cb);
                }
            }
        });
        drop(removed_perms);
        drop(removed_dialogs);
        crate::frame::notify_revision_bump();
    }
}

/// Releases all pending CEF permission/dialog callbacks and clears dialog state prior to `cef::shutdown()`.
pub(crate) fn release_all() {
    release_all_auth();
    {
        let mut st = lock_state();
        st.pending_permissions.clear();
        st.pending_dialogs.clear();
        st.active_media_browsers.clear();
        st.otr_rules.clear();
        st.store = None;
    }
    let (perms, dialogs) = CALLBACKS.with(|c| {
        let mut c = c.borrow_mut();
        (
            std::mem::take(&mut c.permissions),
            std::mem::take(&mut c.dialogs),
        )
    });
    for (_, cb) in perms {
        match cb {
            PendingPermissionCallback::Media(m) => m.cancel(),
            PendingPermissionCallback::Prompt(p) => p.cont(PermissionRequestResult::DENY),
        }
    }
    for (_, d) in dialogs {
        d.cont(0, None);
    }
}

#[cfg(test)]
pub(crate) fn set_profile_dir_for_tests(path: Option<PathBuf>) {
    {
        let mut st = lock_state();
        st.profile_override = path;
        st.store = None;
        st.otr_rules.clear();
        st.pending_permissions.clear();
        st.pending_dialogs.clear();
        st.pending_auth.clear();
    }
    lock_auth_callbacks().clear();
}

wrap_permission_handler! {
    pub(crate) struct NaruPermissionHandler;

    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut MediaAccessCallback>,
        ) -> ::std::os::raw::c_int {
            if !crate::frame::enabled() {
                return 0;
            }
            let Some(cb) = callback else {
                return 0;
            };
            let Some(browser) = browser else {
                cb.cancel();
                return 1;
            };
            let browser_id = browser.identifier();
            if crate::frame::is_chrome_browser(browser_id) {
                cb.cancel();
                return 1;
            }
            let Some((window_id, is_private)) = crate::frame::browser_window_context(browser_id) else {
                cb.cancel();
                return 1;
            };

            let origin = requesting_origin.map(ToString::to_string).unwrap_or_default();
            let parsed = parse_media_bits(requested_permissions);
            let pre_decision = {
                let mut st = lock_state();
                evaluate_stored_decision(&mut st, window_id, is_private, &origin, &parsed)
            };
            match pre_decision {
                SitePermissionDecision::Allow => {
                    lock_state().active_media_browsers.insert(browser_id);
                    cb.cont(requested_permissions);
                    return 1;
                }
                SitePermissionDecision::Block => {
                    cb.cancel();
                    return 1;
                }
                SitePermissionDecision::Ask => {}
            }

            let prompt_id = NEXT_PROMPT_ID.fetch_add(1, Ordering::Relaxed);
            let can_persist = can_persist_request(&parsed, &origin);
            let native_disp = format_display_origin(&origin);
            let native_labels = parsed.labels.join(", ");
            let snap = PendingPermissionSnapshot {
                id: prompt_id,
                browser_id,
                cef_prompt_id: None,
                requested_mask: requested_permissions,
                display_origin: native_disp.clone(),
                origin,
                labels: parsed.labels,
                persistable_kinds: parsed.persistable_kinds,
                can_persist,
            };

            let queued = {
                let mut st = lock_state();
                let queue = st.pending_permissions.entry(window_id).or_default();
                if queue.len() >= MAX_PENDING_PER_WINDOW {
                    false
                } else {
                    queue.push(snap);
                    true
                }
            };
            if !queued {
                cb.cancel();
                return 1;
            }
            let cloned_cb = cb.clone();
            CALLBACKS.with(|c| {
                c.borrow_mut()
                    .permissions
                    .insert(prompt_id, PendingPermissionCallback::Media(cloned_cb));
            });
            crate::frame::notify_revision_bump();
            if let Some(hwnd) = crate::frame::window_uses_native_chrome(window_id) {
                spawn_native_prompt_dialog(
                    hwnd,
                    "사이트 권한 요청 - 나루".to_string(),
                    format!("{native_disp}\n\n요청 권한: {native_labels}\n\n허용하시겠습니까?"),
                    true,
                    move |allow| {
                        let _ = resolve_permission(window_id, prompt_id, allow, false, is_private);
                    },
                );
            }
            1
        }

        fn on_show_permission_prompt(
            &self,
            browser: Option<&mut Browser>,
            prompt_id: u64,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut PermissionPromptCallback>,
        ) -> ::std::os::raw::c_int {
            if !crate::frame::enabled() {
                return 0;
            }
            let Some(cb) = callback else {
                return 0;
            };
            let Some(browser) = browser else {
                cb.cont(PermissionRequestResult::DENY);
                return 1;
            };
            let browser_id = browser.identifier();
            if crate::frame::is_chrome_browser(browser_id) {
                cb.cont(PermissionRequestResult::DENY);
                return 1;
            }
            let Some((window_id, is_private)) = crate::frame::browser_window_context(browser_id) else {
                cb.cont(PermissionRequestResult::DENY);
                return 1;
            };

            let origin = requesting_origin.map(ToString::to_string).unwrap_or_default();
            let parsed = parse_prompt_bits(requested_permissions);
            let pre_decision = {
                let mut st = lock_state();
                evaluate_stored_decision(&mut st, window_id, is_private, &origin, &parsed)
            };
            match pre_decision {
                SitePermissionDecision::Allow => {
                    if parsed.persistable_kinds.iter().any(|k| {
                        matches!(k, BrowserPermissionKind::Camera | BrowserPermissionKind::Microphone)
                    }) {
                        lock_state().active_media_browsers.insert(browser_id);
                    }
                    cb.cont(PermissionRequestResult::ACCEPT);
                    return 1;
                }
                SitePermissionDecision::Block => {
                    cb.cont(PermissionRequestResult::DENY);
                    return 1;
                }
                SitePermissionDecision::Ask => {}
            }

            let id = NEXT_PROMPT_ID.fetch_add(1, Ordering::Relaxed);
            let can_persist = can_persist_request(&parsed, &origin);
            let native_disp = format_display_origin(&origin);
            let native_labels = parsed.labels.join(", ");
            let snap = PendingPermissionSnapshot {
                id,
                browser_id,
                cef_prompt_id: Some(prompt_id),
                requested_mask: requested_permissions,
                display_origin: native_disp.clone(),
                origin,
                labels: parsed.labels,
                persistable_kinds: parsed.persistable_kinds,
                can_persist,
            };

            let queued = {
                let mut st = lock_state();
                let queue = st.pending_permissions.entry(window_id).or_default();
                if queue.len() >= MAX_PENDING_PER_WINDOW {
                    false
                } else {
                    queue.push(snap);
                    true
                }
            };
            if !queued {
                cb.cont(PermissionRequestResult::DENY);
                return 1;
            }
            let cloned_cb = cb.clone();
            CALLBACKS.with(|c| {
                c.borrow_mut()
                    .permissions
                    .insert(id, PendingPermissionCallback::Prompt(cloned_cb));
            });
            crate::frame::notify_revision_bump();
            if let Some(hwnd) = crate::frame::window_uses_native_chrome(window_id) {
                spawn_native_prompt_dialog(
                    hwnd,
                    "사이트 권한 요청 - 나루".to_string(),
                    format!("{native_disp}\n\n요청 권한: {native_labels}\n\n허용하시겠습니까?"),
                    true,
                    move |allow| {
                        let _ = resolve_permission(window_id, id, allow, false, is_private);
                    },
                );
            }
            1
        }

        fn on_dismiss_permission_prompt(
            &self,
            browser: Option<&mut Browser>,
            prompt_id: u64,
            _result: PermissionRequestResult,
        ) {
            if !crate::frame::enabled() {
                return;
            }
            let Some(browser) = browser else {
                return;
            };
            let browser_id = browser.identifier();
            let removed_ids = {
                let mut st = lock_state();
                let mut ids = Vec::new();
                for queue in st.pending_permissions.values_mut() {
                    let mut i = 0;
                    while i < queue.len() {
                        if queue[i].browser_id == browser_id
                            && queue[i].cef_prompt_id == Some(prompt_id)
                        {
                            ids.push(queue.remove(i).id);
                        } else {
                            i += 1;
                        }
                    }
                }
                st.pending_permissions.retain(|_, q| !q.is_empty());
                ids
            };
            if !removed_ids.is_empty() {
                let mut removed_perms = Vec::new();
                CALLBACKS.with(|c| {
                    let mut c = c.borrow_mut();
                    for id in &removed_ids {
                        if let Some(cb) = c.permissions.remove(id) {
                            removed_perms.push(cb);
                        }
                    }
                });
                drop(removed_perms);
                crate::frame::notify_revision_bump();
            }
        }
    }
}

wrap_jsdialog_handler! {
    pub(crate) struct NaruJsDialogHandler;

    impl JsdialogHandler {
        fn on_jsdialog(
            &self,
            browser: Option<&mut Browser>,
            origin_url: Option<&CefString>,
            dialog_type: JsdialogType,
            message_text: Option<&CefString>,
            default_prompt_text: Option<&CefString>,
            callback: Option<&mut JsdialogCallback>,
            suppress_message: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            if !crate::frame::enabled() {
                return 0;
            }
            let Some(cb) = callback else {
                return 0;
            };
            let Some(browser) = browser else {
                if let Some(s) = suppress_message {
                    *s = 1;
                }
                cb.cont(0, None);
                return 1;
            };
            let browser_id = browser.identifier();
            if crate::frame::is_chrome_browser(browser_id) {
                if let Some(s) = suppress_message {
                    *s = 1;
                }
                cb.cont(0, None);
                return 1;
            }
            let Some((window_id, _is_private)) = crate::frame::browser_window_context(browser_id) else {
                if let Some(s) = suppress_message {
                    *s = 1;
                }
                cb.cont(0, None);
                return 1;
            };

            let kind_str = if dialog_type == JsdialogType::CONFIRM {
                "confirm"
            } else if dialog_type == JsdialogType::PROMPT {
                "prompt"
            } else {
                "alert"
            };
            let origin = origin_url.map(ToString::to_string).unwrap_or_default();
            let message = sanitize_dialog_text(
                &message_text.map(ToString::to_string).unwrap_or_default(),
                MAX_DIALOG_MSG_CHARS,
            );
            let default_prompt = sanitize_dialog_text(
                &default_prompt_text.map(ToString::to_string).unwrap_or_default(),
                MAX_DIALOG_DEFAULT_CHARS,
            );

            let id = NEXT_PROMPT_ID.fetch_add(1, Ordering::Relaxed);
            let native_title = format!("{} - 나루", format_display_origin(&origin));
            let native_msg = message.clone();
            let native_default = (dialog_type == JsdialogType::PROMPT).then(|| default_prompt.clone());
            let snap = PendingDialogSnapshot {
                id,
                browser_id,
                dialog_type: kind_str,
                display_origin: format_display_origin(&origin),
                origin,
                message,
                default_prompt,
                is_reload: false,
            };

            let queued = {
                let mut st = lock_state();
                let queue = st.pending_dialogs.entry(window_id).or_default();
                if queue.len() >= MAX_PENDING_PER_WINDOW {
                    false
                } else {
                    queue.push(snap);
                    true
                }
            };
            if !queued {
                if let Some(s) = suppress_message {
                    *s = 1;
                }
                cb.cont(0, None);
                return 1;
            }
            let cloned_cb = cb.clone();
            CALLBACKS.with(|c| {
                c.borrow_mut().dialogs.insert(id, cloned_cb);
            });
            crate::frame::notify_revision_bump();
            if let Some(hwnd) = crate::frame::window_uses_native_chrome(window_id) {
                let yes_no = dialog_type != JsdialogType::ALERT;
                spawn_native_prompt_dialog(hwnd, native_title, native_msg, yes_no, move |accept| {
                    let _ = resolve_dialog(window_id, id, accept, native_default.as_deref());
                });
            }
            1
        }

        fn on_before_unload_dialog(
            &self,
            browser: Option<&mut Browser>,
            message_text: Option<&CefString>,
            is_reload: ::std::os::raw::c_int,
            callback: Option<&mut JsdialogCallback>,
        ) -> ::std::os::raw::c_int {
            if !crate::frame::enabled() {
                return 0;
            }
            let Some(cb) = callback else {
                return 0;
            };
            let Some(browser) = browser else {
                cb.cont(1, None);
                return 1;
            };
            let browser_id = browser.identifier();
            if crate::frame::is_chrome_browser(browser_id) {
                cb.cont(1, None);
                return 1;
            }
            let Some((window_id, _is_private)) = crate::frame::browser_window_context(browser_id) else {
                cb.cont(1, None);
                return 1;
            };

            let raw_msg = message_text.map(ToString::to_string).unwrap_or_default();
            let message = if raw_msg.trim().is_empty() {
                if is_reload != 0 {
                    "페이지를 새로고침하시겠습니까? 저장되지 않은 변경사항이 손실될 수 있습니다."
                        .to_string()
                } else {
                    "이 페이지에서 나가시겠습니까? 저장되지 않은 변경사항이 손실될 수 있습니다."
                        .to_string()
                }
            } else {
                sanitize_dialog_text(&raw_msg, MAX_DIALOG_MSG_CHARS)
            };

            let id = NEXT_PROMPT_ID.fetch_add(1, Ordering::Relaxed);
            let native_title = "페이지 이동 확인 - 나루".to_string();
            let native_msg = message.clone();
            let snap = PendingDialogSnapshot {
                id,
                browser_id,
                dialog_type: "beforeunload",
                origin: String::new(),
                display_origin: "페이지 이동 확인".to_string(),
                message,
                default_prompt: String::new(),
                is_reload: is_reload != 0,
            };

            let queued = {
                let mut st = lock_state();
                let queue = st.pending_dialogs.entry(window_id).or_default();
                if queue.len() >= MAX_PENDING_PER_WINDOW {
                    false
                } else {
                    queue.push(snap);
                    true
                }
            };
            if !queued {
                cb.cont(0, None);
                return 1;
            }
            let cloned_cb = cb.clone();
            CALLBACKS.with(|c| {
                c.borrow_mut().dialogs.insert(id, cloned_cb);
            });
            crate::frame::activate_tab_by_browser(window_id, browser_id);
            crate::frame::notify_workspace_replace_beforeunload(browser_id);
            crate::frame::notify_revision_bump();
            if let Some(hwnd) = crate::frame::window_uses_native_chrome(window_id) {
                spawn_native_prompt_dialog(hwnd, native_title, native_msg, true, move |accept| {
                    let _ = resolve_dialog(window_id, id, accept, None);
                });
            }
            1
        }

        fn on_reset_dialog_state(&self, browser: Option<&mut Browser>) {
            if !crate::frame::enabled() {
                return;
            }
            if let Some(browser) = browser {
                clear_dialogs_for_browser(browser.identifier());
            }
        }

        fn on_dialog_closed(&self, browser: Option<&mut Browser>) {
            if !crate::frame::enabled() {
                return;
            }
            if let Some(browser) = browser {
                clear_dialogs_for_browser(browser.identifier());
            }
        }
    }
}

fn clear_dialogs_for_browser(browser_id: i32) {
    let dialog_ids = {
        let mut st = lock_state();
        let mut ids = Vec::new();
        for queue in st.pending_dialogs.values_mut() {
            let mut i = 0;
            while i < queue.len() {
                if queue[i].browser_id == browser_id {
                    ids.push(queue.remove(i).id);
                } else {
                    i += 1;
                }
            }
        }
        st.pending_dialogs.retain(|_, q| !q.is_empty());
        ids
    };
    if !dialog_ids.is_empty() {
        let mut removed_dialogs = Vec::new();
        CALLBACKS.with(|c| {
            let mut c = c.borrow_mut();
            for id in &dialog_ids {
                if let Some(cb) = c.dialogs.remove(id) {
                    removed_dialogs.push(cb);
                }
            }
        });
        drop(removed_dialogs);
        crate::frame::notify_revision_bump();
    }
}

pub(crate) fn pending_auth_for_window(
    window_id: i32,
    active_browser_id: Option<i32>,
    split_browser_id: Option<i32>,
) -> Option<serde_json::Value> {
    let st = lock_state();
    let is_visible_browser = |bid: i32| {
        active_browser_id == Some(bid) || split_browser_id == Some(bid)
    };
    st.pending_auth
        .get(&window_id)
        .and_then(|v| v.iter().find(|a| is_visible_browser(a.browser_id)))
        .map(PendingAuthSnapshot::to_json)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn enqueue_auth_dialog(
    browser_id: i32,
    origin_url: &str,
    is_proxy: bool,
    host: &str,
    port: i32,
    realm: &str,
    scheme: &str,
    callback: &mut cef::AuthCallback,
) -> bool {
    use cef::ImplAuthCallback as _;
    if !crate::frame::enabled() {
        return false;
    }
    if crate::frame::is_chrome_browser(browser_id) {
        callback.cancel();
        return true;
    }
    let Some((window_id, _is_private)) = crate::frame::browser_window_context(browser_id) else {
        callback.cancel();
        return true;
    };

    let clean_host = sanitize_dialog_text(host.trim(), 256);
    let clean_origin = sanitize_dialog_text(origin_url.trim(), 512);
    let display_origin = if !clean_host.is_empty() {
        let lower_scheme = scheme.trim().to_ascii_lowercase();
        let default_port = (lower_scheme == "https" && port == 443)
            || (lower_scheme == "http" && port == 80);
        if port > 0 && !default_port {
            format!("{clean_host}:{port}")
        } else {
            clean_host.clone()
        }
    } else if !clean_origin.is_empty() {
        format_display_origin(&clean_origin)
    } else {
        String::new()
    };
    let snap = PendingAuthSnapshot {
        id: NEXT_PROMPT_ID.fetch_add(1, Ordering::Relaxed),
        browser_id,
        origin: clean_origin,
        display_origin,
        host: clean_host,
        port,
        realm: sanitize_dialog_text(realm, 256),
        scheme: sanitize_dialog_text(scheme, 64),
        is_proxy,
    };
    let id = snap.id;

    // Insert callback before queue publication so immediate UI resolution never misses it.
    {
        let mut cbs = lock_auth_callbacks();
        cbs.insert(id, callback.clone());
    }
    let queued = if crate::frame::window_uses_native_chrome(window_id).is_some() {
        false
    } else {
        let mut st = lock_state();
        if crate::frame::browser_window_context(browser_id).is_none() {
            false
        } else {
            let queue = st.pending_auth.entry(window_id).or_default();
            if queue.len() >= MAX_PENDING_PER_WINDOW {
                false
            } else {
                queue.push(snap);
                true
            }
        }
    };
    if !queued {
        let removed = lock_auth_callbacks().remove(&id);
        if let Some(cb) = removed {
            cb.cancel();
        } else {
            callback.cancel();
        }
        return true;
    }
    crate::frame::notify_revision_bump();
    true
}

pub(crate) fn resolve_auth_dialog(
    window_id: i32,
    auth_id: u64,
    submit: bool,
    mut username: String,
    mut password: String,
) -> bool {
    use cef::ImplAuthCallback as _;
    let removed_snap = {
        let mut st = lock_state();
        let Some(queue) = st.pending_auth.get_mut(&window_id) else {
            // SAFETY: always zeroize transient credential buffers even when prompt already disappeared.
            unsafe {
                naru_browser::channels::volatile_zeroize(password.as_mut_vec());
                naru_browser::channels::volatile_zeroize(username.as_mut_vec());
            }
            return false;
        };
        let Some(pos) = queue.iter().position(|item| item.id == auth_id) else {
            unsafe {
                naru_browser::channels::volatile_zeroize(password.as_mut_vec());
                naru_browser::channels::volatile_zeroize(username.as_mut_vec());
            }
            return false;
        };
        queue.remove(pos);
        if queue.is_empty() {
            st.pending_auth.remove(&window_id);
        }
        true
    };
    if !removed_snap {
        return false;
    }
    let cb_opt = lock_auth_callbacks().remove(&auth_id);
    if let Some(cb) = cb_opt {
        if submit {
            let u_cef = CefString::from(username.as_str());
            let p_cef = CefString::from(password.as_str());
            cb.cont(Some(&u_cef), Some(&p_cef));
        } else {
            cb.cancel();
        }
    }
    // Zeroize transient credential buffers immediately after passing to CEF.
    unsafe {
        naru_browser::channels::volatile_zeroize(password.as_mut_vec());
        naru_browser::channels::volatile_zeroize(username.as_mut_vec());
    }
    crate::frame::notify_revision_bump();
    true
}

pub(crate) fn clear_auth_for_browser(browser_id: i32) {
    use cef::ImplAuthCallback as _;
    let auth_ids = {
        let mut st = lock_state();
        let mut ids = Vec::new();
        for queue in st.pending_auth.values_mut() {
            let mut i = 0;
            while i < queue.len() {
                if queue[i].browser_id == browser_id {
                    ids.push(queue.remove(i).id);
                } else {
                    i += 1;
                }
            }
        }
        st.pending_auth.retain(|_, q| !q.is_empty());
        ids
    };
    if !auth_ids.is_empty() {
        let mut removed = Vec::with_capacity(auth_ids.len());
        {
            let mut cbs = lock_auth_callbacks();
            for id in &auth_ids {
                if let Some(cb) = cbs.remove(id) {
                    removed.push(cb);
                }
            }
        }
        for cb in removed {
            cb.cancel();
        }
        crate::frame::notify_revision_bump();
    }
}

pub(crate) fn clear_auth_for_window(window_id: i32) {
    use cef::ImplAuthCallback as _;
    let auth_ids = {
        let mut st = lock_state();
        st.pending_auth
            .remove(&window_id)
            .map(|q| q.into_iter().map(|a| a.id).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    if !auth_ids.is_empty() {
        let mut removed = Vec::with_capacity(auth_ids.len());
        {
            let mut cbs = lock_auth_callbacks();
            for id in &auth_ids {
                if let Some(cb) = cbs.remove(id) {
                    removed.push(cb);
                }
            }
        }
        for cb in removed {
            cb.cancel();
        }
    }
}

pub(crate) fn release_all_auth() {
    use cef::ImplAuthCallback as _;
    {
        lock_state().pending_auth.clear();
    }
    let drained: Vec<_> = {
        let mut cbs = lock_auth_callbacks();
        cbs.drain().map(|(_, cb)| cb).collect()
    };
    for cb in drained {
        cb.cancel();
    }
}

#[cfg(test)]
pub(crate) fn site_permissions_dir_ready(profile: &std::path::Path) -> bool {
    !SitePermissionStore::load(profile).is_blocked()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::sync::Mutex as StdMutex;

    #[test]
    fn normal_permissions_map_to_chromium_content_settings() {
        use BrowserPermissionKind::*;
        for (permission, expected) in [
            (Notifications, Some(ContentSettingTypes::NOTIFICATIONS)),
            (Camera, Some(ContentSettingTypes::MEDIASTREAM_CAMERA)),
            (Microphone, Some(ContentSettingTypes::MEDIASTREAM_MIC)),
            (Geolocation, Some(ContentSettingTypes::GEOLOCATION)),
            (Clipboard, Some(ContentSettingTypes::CLIPBOARD_READ_WRITE)),
            (Popups, None),
            (Autoplay, None),
        ] {
            assert_eq!(normal_content_setting(permission), expected);
        }
    }

    static TEST_GUARD: OnceLock<StdMutex<()>> = OnceLock::new();

    pub(crate) fn test_lock() -> MutexGuard<'static, ()> {
        TEST_GUARD.get_or_init(|| StdMutex::new(())).lock().unwrap_or_else(|e| e.into_inner())
    }

    struct NtfsProfileDir(PathBuf);

    impl NtfsProfileDir {
        fn new(tag: &str) -> Self {
            let id = NEXT_PROMPT_ID.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "naru-cef-frame-dialogs-{tag}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("mkdir");
            Self(dir)
        }
    }

    impl Drop for NtfsProfileDir {
        fn drop(&mut self) {
            set_profile_dir_for_tests(None);
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn private_window_site_permissions_never_write_to_disk() {
        let _g = test_lock();
        let profile = NtfsProfileDir::new("otr");
        set_profile_dir_for_tests(Some(profile.0.clone()));

        set_site_permission(
            7,
            true,
            "https://example.com",
            BrowserPermissionKind::Camera,
            SitePermissionDecision::Allow,
        )
        .expect("set otr rule");

        let disk_file = profile.0.join("naru").join("site-permissions.json");
        assert!(!disk_file.exists(), "OTR decision must never persist to disk");

        let (_, _, otr_snap) =
            snapshot_for_window(7, true, None, None, Some("https://example.com/meet"));
        assert_eq!(otr_snap["rules"]["camera"], "allow");

        let (_, _, normal_snap) =
            snapshot_for_window(1, false, None, None, Some("https://example.com/meet"));
        assert_eq!(normal_snap["rules"]["camera"], "ask");

        clear_for_window(7);
        let (_, _, after_clear) =
            snapshot_for_window(7, true, None, None, Some("https://example.com/meet"));
        assert_eq!(after_clear["rules"]["camera"], "ask");
    }

    #[test]
    fn normal_window_persists_site_permissions_and_rejects_local_origins() {
        let _g = test_lock();
        let profile = NtfsProfileDir::new("persist");
        set_profile_dir_for_tests(Some(profile.0.clone()));
        assert!(site_permissions_dir_ready(&profile.0));

        set_site_permission(
            1,
            false,
            "https://Docs.Example.org:443/page",
            BrowserPermissionKind::Notifications,
            SitePermissionDecision::Block,
        )
        .expect("set normal rule");

        let disk_file = profile.0.join("naru").join("site-permissions.json");
        assert!(disk_file.exists(), "normal rule should persist to disk");

        let (_, _, snap) =
            snapshot_for_window(1, false, None, None, Some("https://docs.example.org/other"));
        assert_eq!(snap["origin"], "https://docs.example.org");
        assert_eq!(snap["rules"]["notifications"], "block");

        assert!(set_site_permission(
            1,
            false,
            "https://naru-api.localhost/v1/state",
            BrowserPermissionKind::Camera,
            SitePermissionDecision::Allow,
        )
        .is_err());

        let (_, _, local_snap) =
            snapshot_for_window(1, false, None, None, Some("http://127.0.0.1:8080/"));
        assert_eq!(local_snap["persistable"], false);
        assert!(local_snap["origin"].is_null());
    }

    #[test]
    fn parses_media_and_prompt_permission_bits_and_evaluates_strict_all_allow() {
        let _g = test_lock();
        let profile = NtfsProfileDir::new("bits");
        set_profile_dir_for_tests(Some(profile.0.clone()));

        let media_bits = (MediaAccessPermissionTypes::DEVICE_VIDEO_CAPTURE.get_raw() as u32)
            | (MediaAccessPermissionTypes::DEVICE_AUDIO_CAPTURE.get_raw() as u32);
        let parsed_media = parse_media_bits(media_bits);
        assert_eq!(parsed_media.labels, vec!["카메라", "마이크"]);
        assert!(!parsed_media.has_unmapped);

        set_site_permission(
            1,
            false,
            "https://call.example.com",
            BrowserPermissionKind::Camera,
            SitePermissionDecision::Allow,
        )
        .unwrap();
        {
            let mut st = lock_state();
            // Camera is Allow, Microphone is Ask -> combined must stay Ask.
            assert_eq!(
                evaluate_stored_decision(&mut st, 1, false, "https://call.example.com", &parsed_media),
                SitePermissionDecision::Ask
            );
        }
        set_site_permission(
            1,
            false,
            "https://call.example.com",
            BrowserPermissionKind::Microphone,
            SitePermissionDecision::Block,
        )
        .unwrap();
        {
            let mut st = lock_state();
            // If any kind in combined request is Block -> immediate Block.
            assert_eq!(
                evaluate_stored_decision(&mut st, 1, false, "https://call.example.com", &parsed_media),
                SitePermissionDecision::Block
            );
        }

        let desktop = MediaAccessPermissionTypes::DESKTOP_VIDEO_CAPTURE.get_raw() as u32;
        let parsed_desktop = parse_media_bits(desktop);
        assert!(parsed_desktop.has_unmapped);
        {
            let mut st = lock_state();
            assert_eq!(
                evaluate_stored_decision(&mut st, 1, false, "https://call.example.com", &parsed_desktop),
                SitePermissionDecision::Ask
            );
        }

        let notif_bits = PermissionRequestTypes::NOTIFICATIONS.get_raw() as u32;
        let parsed_notif = parse_prompt_bits(notif_bits);
        assert_eq!(
            parsed_notif.persistable_kinds,
            vec![BrowserPermissionKind::Notifications]
        );
    }

    #[test]
    fn high1_high2_high4_unknown_bits_active_tab_binding_and_can_persist_guards() {
        let _g = test_lock();
        let profile = NtfsProfileDir::new("sec");
        set_profile_dir_for_tests(Some(profile.0.clone()));

        // HIGH-1: Unknown permission bit OR PTZ combined with allowed Notification/Camera must force Ask & has_unmapped
        set_site_permission(
            1,
            false,
            "https://meet.example.com",
            BrowserPermissionKind::Camera,
            SitePermissionDecision::Allow,
        )
        .unwrap();
        set_site_permission(
            1,
            false,
            "https://meet.example.com",
            BrowserPermissionKind::Notifications,
            SitePermissionDecision::Allow,
        )
        .unwrap();

        let unknown_media = (MediaAccessPermissionTypes::DEVICE_VIDEO_CAPTURE.get_raw() as u32) | 0x8000_0000;
        let parsed_unknown_media = parse_media_bits(unknown_media);
        assert!(parsed_unknown_media.has_unmapped);
        assert!(parsed_unknown_media.labels.iter().any(|l| l == "기타 미디어 권한"));

        let unknown_prompt = (PermissionRequestTypes::NOTIFICATIONS.get_raw() as u32) | 0x8000_0000;
        let parsed_unknown_prompt = parse_prompt_bits(unknown_prompt);
        assert!(parsed_unknown_prompt.has_unmapped);
        assert!(parsed_unknown_prompt.labels.iter().any(|l| l == "기타 브라우저 권한"));

        let ptz_only = PermissionRequestTypes::CAMERA_PAN_TILT_ZOOM.get_raw() as u32;
        let parsed_ptz = parse_prompt_bits(ptz_only);
        assert!(parsed_ptz.has_unmapped);
        assert!(parsed_ptz.persistable_kinds.is_empty());

        {
            let mut st = lock_state();
            assert_eq!(
                evaluate_stored_decision(&mut st, 1, false, "https://meet.example.com", &parsed_unknown_media),
                SitePermissionDecision::Ask
            );
            assert_eq!(
                evaluate_stored_decision(&mut st, 1, false, "https://meet.example.com", &parsed_unknown_prompt),
                SitePermissionDecision::Ask
            );
            assert_eq!(
                evaluate_stored_decision(&mut st, 1, false, "https://meet.example.com", &parsed_ptz),
                SitePermissionDecision::Ask
            );

            // HIGH-2: Background tab (202) pending dialog/permission must NOT hijack active tab (101)
            st.pending_dialogs.insert(
                1,
                vec![PendingDialogSnapshot {
                    id: 901,
                    browser_id: 202,
                    dialog_type: "prompt",
                    origin: "https://evil.example".to_string(),
                    display_origin: "evil.example".to_string(),
                    message: "bank.example password?".to_string(),
                    default_prompt: String::new(),
                    is_reload: false,
                }],
            );
            // HIGH-4: Non-persistable permission entry (can_persist=false) must NOT write persistent block
            st.pending_permissions.insert(
                1,
                vec![PendingPermissionSnapshot {
                    id: 902,
                    browser_id: 101,
                    cef_prompt_id: None,
                    origin: "https://meet.example.com".to_string(),
                    display_origin: "meet.example.com".to_string(),
                    labels: vec!["카메라".into(), "화면 공유".into()],
                    persistable_kinds: vec![BrowserPermissionKind::Camera],
                    can_persist: false,
                    requested_mask: unknown_media,
                }],
            );
        }

        let (perm_bg, dlg_bg, _) =
            snapshot_for_window(1, false, Some(101), None, Some("https://meet.example.com"));
        assert!(dlg_bg.is_none(), "background tab dialog must not appear over active tab");
        assert!(perm_bg.is_some());

        // NEW-MED-2: Split-pane visible tab (202) dialog must still appear when in Split View.
        let (_, dlg_split, _) = snapshot_for_window(
            1,
            false,
            Some(101),
            Some(202),
            Some("https://meet.example.com"),
        );
        assert_eq!(
            dlg_split.as_ref().and_then(|v| v["display_origin"].as_str()),
            Some("evil.example")
        );

        let (_, dlg_owner, _) =
            snapshot_for_window(1, false, Some(202), None, Some("https://evil.example"));
        assert_eq!(dlg_owner.as_ref().and_then(|v| v["display_origin"].as_str()), Some("evil.example"));

        assert!(resolve_permission(1, 902, false, true, false));
        let (_, _, snap_after) =
            snapshot_for_window(1, false, Some(101), None, Some("https://meet.example.com"));
        assert_eq!(snap_after["rules"]["camera"], "allow", "can_persist=false must never overwrite camera rule");

        // NEW-MED-3: clear_media_permissions_for_browser clears pending media prompts (cef_prompt_id: None)
        {
            let mut st = lock_state();
            st.pending_permissions.insert(
                1,
                vec![PendingPermissionSnapshot {
                    id: 903,
                    browser_id: 101,
                    cef_prompt_id: None,
                    origin: "https://a.example".to_string(),
                    display_origin: "a.example".to_string(),
                    labels: vec!["카메라".into()],
                    persistable_kinds: vec![BrowserPermissionKind::Camera],
                    can_persist: true,
                    requested_mask: MediaAccessPermissionTypes::DEVICE_VIDEO_CAPTURE.get_raw() as u32,
                }],
            );
        }
        clear_media_permissions_for_browser(101);
        let (perm_nav, _, _) =
            snapshot_for_window(1, false, Some(101), None, Some("https://b.example"));
        assert!(perm_nav.is_none());

        // NEW-MED-4: empty/opaque/local origins must never allow persistence even in private mode
        let parsed_notif = parse_prompt_bits(PermissionRequestTypes::NOTIFICATIONS.get_raw() as u32);
        assert!(!can_persist_request(&parsed_notif, ""));
        assert!(!can_persist_request(&parsed_notif, "null"));
        assert!(!can_persist_request(&parsed_notif, "http://127.0.0.1:8080/"));
        assert!(can_persist_request(&parsed_notif, "https://meet.example.com"));

        release_all();
        let (perm_rel, dlg_rel, _) =
            snapshot_for_window(1, false, Some(101), None, Some("https://meet.example.com"));
        assert!(perm_rel.is_none() && dlg_rel.is_none());
    }

    #[test]
    fn http_auth_enqueue_resolve_isolate_and_cleanup() {
        let _g = test_lock();
        release_all();
        {
            let mut st = lock_state();
            st.pending_auth.insert(
                1,
                vec![PendingAuthSnapshot {
                    id: 7001,
                    browser_id: 202,
                    origin: "https://intranet.example".to_string(),
                    display_origin: "intranet.example".to_string(),
                    host: "intranet.example".to_string(),
                    port: 443,
                    realm: "Corp\u{0007}".to_string(),
                    scheme: "basic".to_string(),
                    is_proxy: false,
                }],
            );
        }
        // Background tab (202) must NOT surface over active tab (101).
        assert!(pending_auth_for_window(1, Some(101), None).is_none());
        // Visible split tab (202) or active tab (202) surfaces cleanly.
        let snap = pending_auth_for_window(1, Some(101), Some(202)).unwrap();
        assert_eq!(snap["display_origin"], "intranet.example");
        assert_eq!(snap["scheme"], "basic");
        // Resolving wrong window returns false cleanly.
        assert!(!resolve_auth_dialog(99, 7001, false, String::new(), String::new()));
        // Resolving right window removes prompt even in headless test without CEF callback.
        assert!(resolve_auth_dialog(
            1,
            7001,
            true,
            "alice".to_string(),
            "secret-pass".to_string()
        ));
        assert!(pending_auth_for_window(1, Some(202), None).is_none());
        release_all();
    }
}
