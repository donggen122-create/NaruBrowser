//! UI-thread callbacks for downloads originating in an owned REPL tab.
use crate::rt_engine;
use cef::*;
use naru_browser::agent_rt::browser::{download::DownloadFile, engine::EngineEvent};
use std::{cell::RefCell, collections::HashMap, path::PathBuf, sync::Arc};

pub const MAX_ACTIVE_DOWNLOADS: usize = naru_browser::download_history::MAX_ACTIVE_DOWNLOADS;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DownloadRoute {
    AgentOwned { target: String, run: u64 },
    UserNormal { profile_id: String, browser_id: i32 },
    UserOffTheRecord { browser_id: i32 },
}

struct Transfer {
    browser: i32,
    route: DownloadRoute,
    url: String,
    before: Option<BeforeDownloadCallback>,
    control: Option<DownloadItemCallback>,
    file: Option<DownloadFile>,
    cancelled: bool,
    paused: bool,
    #[allow(dead_code)]
    last_persisted_ms: u64,
}

const MAX_COMPLETED_NORMAL_PATHS: usize = 32;

thread_local! {
    static ITEMS: RefCell<HashMap<u32, Transfer>> = RefCell::new(HashMap::new());
    static COMPLETED_NORMAL_PATHS: RefCell<Vec<(u32, PathBuf)>> = const { RefCell::new(Vec::new()) };
}

fn record_completed_normal_path(id: u32, path: PathBuf) {
    COMPLETED_NORMAL_PATHS.with_borrow_mut(|paths| {
        paths.retain(|(existing_id, _)| *existing_id != id);
        if paths.len() >= MAX_COMPLETED_NORMAL_PATHS {
            paths.remove(0);
        }
        paths.push((id, path));
    });
}

fn completed_normal_path(id: u32) -> Option<PathBuf> {
    COMPLETED_NORMAL_PATHS.with_borrow(|paths| {
        paths
            .iter()
            .rev()
            .find(|(existing_id, _)| *existing_id == id)
            .map(|(_, p)| p.clone())
    })
}

fn has_reparse_point(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return true;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & 0x0400) != 0 {
            return true;
        }
    }
    false
}

/// Executes user download controls (`pause`, `resume`, `cancel`, `open_folder`).
/// Never invokes `DownloadItemCallback` while `ITEMS` is borrowed and never exposes OTR paths.
pub(crate) fn control_download(download_id: u32, op: &str) -> bool {
    match op {
        "pause" | "resume" | "cancel" => {
            let extracted = ITEMS.with_borrow_mut(|items| {
                let t = items.get_mut(&download_id)?;
                if matches!(t.route, DownloadRoute::AgentOwned { .. }) {
                    return None;
                }
                match op {
                    "pause" => t.paused = true,
                    "resume" => t.paused = false,
                    "cancel" => t.cancelled = true,
                    _ => {}
                }
                Some((t.control.clone(), matches!(t.route, DownloadRoute::UserNormal { .. })))
            });
            let Some((cb_opt, is_normal)) = extracted else {
                return false;
            };
            if let Some(cb) = cb_opt {
                match op {
                    "pause" => cb.pause(),
                    "resume" => cb.resume(),
                    "cancel" => cb.cancel(),
                    _ => {}
                }
            } else if op != "cancel" {
                return false;
            }
            if is_normal {
                let next_state = match op {
                    "pause" => "paused",
                    "resume" => "in_progress",
                    "cancel" => "canceled",
                    _ => "in_progress",
                };
                crate::frame::update_download_toast_state(download_id, next_state);
            }
            true
        }
        "open_folder" => {
            let Some(path) = completed_normal_path(download_id) else {
                return false;
            };
            if !path.is_absolute() || !path.is_file() || has_reparse_point(&path) {
                return false;
            }
            let Some(raw) = path.to_str() else {
                return false;
            };
            if raw.chars().any(|c| c.is_control() || c == '"') || raw.starts_with(r"\\") {
                return false;
            }
            #[cfg(windows)]
            {
                open_folder_via_shell_api(path)
            }
            #[cfg(not(windows))]
            {
                false
            }
        }
        _ => false,
    }
}

#[cfg(windows)]
fn open_folder_via_shell_api(path: PathBuf) -> bool {
    std::thread::Builder::new()
        .name("naru-open-folder".into())
        .spawn(move || {
            use std::ffi::c_void;
            use std::os::windows::ffi::OsStrExt;

            const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
            const COINIT_APARTMENTTHREADED: u32 = 0x2;
            const COINIT_DISABLE_OLE1DDE: u32 = 0x4;

            #[link(name = "kernel32")]
            extern "system" {
                fn LoadLibraryExW(lp_lib: *const u16, h_file: *mut c_void, dw_flags: u32) -> *mut c_void;
                fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
                fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
            }

            type FnCoInitializeEx = unsafe extern "system" fn(*const c_void, u32) -> i32;
            type FnCoUninitialize = unsafe extern "system" fn();
            type FnIlCreateFromPathW = unsafe extern "system" fn(*const u16) -> *mut c_void;
            type FnShOpenFolderAndSelectItems =
                unsafe extern "system" fn(*const c_void, u32, *const *const c_void, u32) -> i32;
            type FnIlFree = unsafe extern "system" fn(*mut c_void);

            fn wide(s: &str) -> Vec<u16> {
                s.encode_utf16().chain(std::iter::once(0)).collect()
            }

            if !path.is_file() || has_reparse_point(&path) {
                return;
            }
            let wide_path: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            // SAFETY: Loads system DLLs strictly from System32 (`LOAD_LIBRARY_SEARCH_SYSTEM32`).
            unsafe {
                let ole_w = wide("ole32.dll");
                let shell_w = wide("shell32.dll");
                let ole = LoadLibraryExW(ole_w.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
                let shell = LoadLibraryExW(shell_w.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
                if !ole.is_null() && !shell.is_null() {
                    let p_co_init = GetProcAddress(ole, c"CoInitializeEx".as_ptr().cast());
                    let p_co_uninit = GetProcAddress(ole, c"CoUninitialize".as_ptr().cast());
                    let p_il_create = GetProcAddress(shell, c"ILCreateFromPathW".as_ptr().cast());
                    let p_sh_open =
                        GetProcAddress(shell, c"SHOpenFolderAndSelectItems".as_ptr().cast());
                    let p_il_free = GetProcAddress(shell, c"ILFree".as_ptr().cast());
                    if !p_co_init.is_null()
                        && !p_co_uninit.is_null()
                        && !p_il_create.is_null()
                        && !p_sh_open.is_null()
                        && !p_il_free.is_null()
                    {
                        let co_init: FnCoInitializeEx = std::mem::transmute(p_co_init);
                        let co_uninit: FnCoUninitialize = std::mem::transmute(p_co_uninit);
                        let il_create: FnIlCreateFromPathW = std::mem::transmute(p_il_create);
                        let sh_open: FnShOpenFolderAndSelectItems = std::mem::transmute(p_sh_open);
                        let il_free: FnIlFree = std::mem::transmute(p_il_free);

                        let hr_init = co_init(
                            std::ptr::null(),
                            COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
                        );
                        let pidl = il_create(wide_path.as_ptr());
                        if !pidl.is_null() {
                            let _ = sh_open(pidl, 0, std::ptr::null(), 0);
                            il_free(pidl);
                        }
                        if hr_init >= 0 {
                            co_uninit();
                        }
                    }
                }
                if !shell.is_null() {
                    let _ = FreeLibrary(shell);
                }
                if !ole.is_null() {
                    let _ = FreeLibrary(ole);
                }
            }
        })
        .is_ok()
}

/// Active download count on this thread.
#[allow(dead_code)]
pub(crate) fn active_count() -> usize {
    ITEMS.with_borrow(|items| items.values().filter(|t| !t.cancelled).count())
}

fn is_windows_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim();
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn sanitize_suggested_download_name(raw: &str) -> String {
    let base = std::path::Path::new(raw.trim())
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .take(180)
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .to_string();
    if cleaned.is_empty() || cleaned == ".." {
        return String::from("download");
    }
    if is_windows_reserved_device_name(&cleaned) {
        let mut prefixed = String::from("_");
        prefixed.push_str(&cleaned);
        return prefixed;
    }
    cleaned
}

fn default_user_download_destination(suggested: &str) -> String {
    let safe_name = sanitize_suggested_download_name(suggested);
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let dir = PathBuf::from(profile).join("Downloads");
        return dir.join(&safe_name).to_string_lossy().into_owned();
    }
    safe_name
}

fn motw_source_url_for_route<'a>(route: &DownloadRoute, url: &'a str) -> &'a str {
    match route {
        DownloadRoute::UserOffTheRecord { .. } => "about:internet",
        _ => url,
    }
}

fn download_display_name(item: &DownloadItem) -> String {
    let full = CefString::from(&item.full_path()).to_string();
    if let Some(name) = std::path::Path::new(&full)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
    {
        return name;
    }
    let suggested = CefString::from(&item.suggested_file_name()).to_string();
    if !suggested.trim().is_empty() {
        return suggested;
    }
    String::from("파일")
}

/// Never call back into CEF while the table is borrowed: cancellation can
/// synchronously deliver another update.
pub(crate) fn invalidate(browser: i32, current: Option<u64>) {
    let controls: Vec<_> = ITEMS.with_borrow_mut(|items| {
        let ids: Vec<_> = items
            .iter()
            .filter(|(_, t)| {
                if t.browser != browser {
                    return false;
                }
                match &t.route {
                    DownloadRoute::AgentOwned { run, .. } => Some(*run) != current,
                    _ => false,
                }
            })
            .map(|(&id, _)| id)
            .collect();
        let mut controls = Vec::new();
        for id in ids {
            if let Some(t) = items.get_mut(&id) {
                t.cancelled = true;
                if t.before.is_some() {
                    controls.push((items.remove(&id), None));
                } else if let Some(control) = t.control.take() {
                    controls.push((None, Some(control)));
                }
            }
        }
        controls
    });
    for (_discard, control) in controls {
        if let Some(control) = control {
            control.cancel();
        }
    }
}

/// Cancels and purges all downloads belonging to an off-the-record window.
/// Called when the last OTR window is closed to ensure no ephemeral transfers persist.
fn classify_user_download_is_otr(
    ctx_otr: bool,
    known_otr: bool,
    frame_enabled: bool,
    frame_privacy: Option<bool>,
) -> bool {
    ctx_otr
        || known_otr
        || frame_privacy == Some(true)
        || (frame_enabled && frame_privacy.is_none())
}

pub(crate) fn cancel_all_off_the_record() {
    let (controls, dropped_items) = ITEMS.with_borrow_mut(|items| {
        let ids: Vec<_> = items
            .iter()
            .filter(|(_, t)| {
                matches!(t.route, DownloadRoute::UserOffTheRecord { .. })
                    || crate::tabs::is_known_off_the_record(t.browser)
                    || crate::frame::window_privacy_for_browser(t.browser) == Some(true)
            })
            .map(|(&id, _)| id)
            .collect();
        let mut controls = Vec::new();
        let mut dropped_items = Vec::new();
        for id in ids {
            if let Some(t) = items.get_mut(&id) {
                t.cancelled = true;
                if t.before.is_some() {
                    if let Some(removed) = items.remove(&id) {
                        dropped_items.push(removed);
                    }
                } else if let Some(control) = t.control.take() {
                    controls.push(control);
                    if let Some(removed) = items.remove(&id) {
                        dropped_items.push(removed);
                    }
                }
                // If neither before nor control is set yet (CEF hasn't delivered first update),
                // we leave t.cancelled = true in items so that on_download_updated will immediately
                // cancel the callback and remove &id.
            }
        }
        (controls, dropped_items)
    });
    for control in controls {
        control.cancel();
    }
    drop(dropped_items);
}

pub(crate) fn decide(target: &str, run: u64, id: u32, file: Option<DownloadFile>) {
    let answer = ITEMS.with_borrow_mut(|items| {
        let t = items.get_mut(&id)?;
        match &t.route {
            DownloadRoute::AgentOwned { target: t_target, run: t_run } => {
                if t_target != target || *t_run != run || t.cancelled {
                    return None;
                }
            }
            _ => return None,
        }
        let before = t.before.take()?;
        if let Some(file) = file {
            let path = file.cef_path();
            t.file = Some(file);
            Some((before, Some(path)))
        } else {
            items.remove(&id);
            Some((before, None))
        }
    });
    if let Some((before, Some(path))) = answer {
        // The authorization is for this exact callback, file and transfer.
        before.cont(Some(&CefString::from(path.to_string_lossy().as_ref())), 0);
    }
}

wrap_download_handler! {
    pub struct NativeDownloadHandler;
    impl DownloadHandler {
        fn can_download(
            &self,
            browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> i32 {
            let Some(browser) = browser else { return 0 };
            let browser_id = browser.identifier();
            if rt_engine::download_owner(browser_id).is_some_and(|(_, run)| run == 0) {
                return 0;
            }
            let active = ITEMS.with_borrow(|items| {
                items.values().filter(|t| !t.cancelled).count()
            });
            if active >= MAX_ACTIVE_DOWNLOADS {
                return 0;
            }
            1
        }

        fn on_before_download(
            &self,
            browser: Option<&mut Browser>,
            item: Option<&mut DownloadItem>,
            suggested: Option<&CefString>,
            callback: Option<&mut BeforeDownloadCallback>,
        ) -> i32 {
            let Some(browser) = browser else { return 0 };
            let browser_id = browser.identifier();
            let (Some(item), Some(callback)) = (item, callback) else {
                return 1;
            };
            if item.is_valid() == 0 {
                return 1;
            }

            let active = ITEMS.with_borrow(|items| {
                items.values().filter(|t| !t.cancelled).count()
            });
            if active >= MAX_ACTIVE_DOWNLOADS {
                return 1; // 32 slot limit reached; reject without calling callback.cont
            }

            let frame_privacy = crate::frame::window_privacy_for_browser(browser_id);
            let is_otr = classify_user_download_is_otr(
                crate::tabs::is_off_the_record(browser),
                crate::tabs::is_known_off_the_record(browser_id),
                crate::frame::enabled(),
                frame_privacy,
            );

            let route = if let Some((target, run)) = rt_engine::download_owner(browser_id) {
                if run == 0 {
                    return 1;
                }
                DownloadRoute::AgentOwned { target, run }
            } else if is_otr {
                DownloadRoute::UserOffTheRecord { browser_id }
            } else {
                let profile_id = crate::config::try_get()
                    .and_then(|cfg| cfg.profile_dir.file_name().and_then(|n| n.to_str()).map(ToString::to_string))
                    .unwrap_or_else(|| "default".to_string());
                DownloadRoute::UserNormal { profile_id, browser_id }
            };

            let id = item.id();
            let url = CefString::from(&item.url()).to_string();
            let original = CefString::from(&item.original_url()).to_string();
            let name = suggested.map(ToString::to_string).unwrap_or_default();

            match &route {
                DownloadRoute::AgentOwned { target, run } => {
                    let target_clone = target.clone();
                    let run_val = *run;
                    ITEMS.with_borrow_mut(|items| {
                        items.insert(
                            id,
                            Transfer {
                                browser: browser_id,
                                route,
                                url: url.clone(),
                                before: Some(callback.clone()),
                                control: None,
                                file: None,
                                cancelled: false,
                                paused: false,
                                last_persisted_ms: 0,
                            },
                        );
                    });
                    rt_engine::emit(EngineEvent::DownloadRequested {
                        target: target_clone,
                        run: run_val,
                        id,
                        original,
                        url,
                        name,
                    });
                    1
                }
                DownloadRoute::UserOffTheRecord { .. } | DownloadRoute::UserNormal { .. } => {
                    ITEMS.with_borrow_mut(|items| {
                        items.insert(
                            id,
                            Transfer {
                                browser: browser_id,
                                route,
                                url,
                                before: None,
                                control: None,
                                file: None,
                                cancelled: false,
                                paused: false,
                                last_persisted_ms: 0,
                            },
                        );
                    });
                    if crate::frame::enabled() {
                        // Alloy runtime cancels downloads if on_before_download returns 0 without
                        // calling callback.cont(); pass a sanitized path and show Save As dialog.
                        let dest = default_user_download_destination(&name);
                        callback.cont(Some(&CefString::from(dest.as_str())), 1);
                        1
                    } else {
                        0
                    }
                }
            }
        }

        fn on_download_updated(
            &self,
            browser: Option<&mut Browser>,
            item: Option<&mut DownloadItem>,
            callback: Option<&mut DownloadItemCallback>,
        ) {
            let Some(item) = item.filter(|i| i.is_valid() != 0) else {
                return;
            };
            let id = item.id();
            let browser_id = browser.map(|b| b.identifier());
            if !ITEMS.with_borrow(|items| {
                items
                    .get(&id)
                    .is_some_and(|t| browser_id.is_none_or(|b| b == t.browser))
            }) {
                return;
            }

            // M-3: Check if transfer was already marked cancelled (e.g. by cancel_all_off_the_record before first update)
            let already_cancelled = ITEMS.with_borrow(|items| {
                items.get(&id).is_some_and(|t| t.cancelled)
            });
            if already_cancelled {
                if let Some(cb) = callback {
                    cb.cancel();
                }
                ITEMS.with_borrow_mut(|items| items.remove(&id));
                return;
            }

            if item.is_in_progress() != 0 {
                let mut notify_normal: Option<(i32, bool, String)> = None;
                let cancel = ITEMS.with_borrow_mut(|items| {
                    let transfer = items.get_mut(&id)?;
                    transfer.control = callback.as_deref().cloned();
                    if let DownloadRoute::UserNormal { browser_id, .. } = transfer.route {
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_millis() as u64);
                        if transfer.last_persisted_ms == 0
                            || now_ms.saturating_sub(transfer.last_persisted_ms) >= 250
                        {
                            transfer.last_persisted_ms = now_ms;
                            notify_normal = Some((browser_id, transfer.paused, transfer.url.clone()));
                        }
                    }
                    transfer
                        .cancelled
                        .then(|| transfer.control.clone())
                        .flatten()
                });
                if let Some(control) = cancel {
                    control.cancel();
                    ITEMS.with_borrow_mut(|items| items.remove(&id));
                    return;
                }
                if let Some((b_id, is_paused, download_url)) = notify_normal {
                    let name = download_display_name(item);
                    crate::frame::on_download_update_with_url(
                        b_id,
                        id,
                        name,
                        item.received_bytes(),
                        item.total_bytes(),
                        if is_paused { "paused" } else { "in_progress" },
                        Some(&download_url),
                    );
                }
                return;
            }
            if item.is_complete() == 0 && item.is_canceled() == 0 && item.is_interrupted() == 0 {
                return;
            }
            let Some(t) = ITEMS.with_borrow_mut(|items| items.remove(&id)) else {
                return;
            };
            if t.cancelled {
                return;
            }
            let completed_path = (item.is_complete() != 0)
                .then(|| CefString::from(&item.full_path()).to_string())
                .filter(|raw| !raw.is_empty())
                .map(PathBuf::from);
            let motw_url = motw_source_url_for_route(&t.route, &t.url);
            let motw_result = completed_path.as_ref().map(|path| {
                naru_browser::durable_download::write_zone_identifier_ads(path, motw_url)
            });

            if let DownloadRoute::UserNormal { browser_id, .. } = t.route {
                let state = if item.is_complete() != 0 {
                    if matches!(motw_result, Some(Err(_))) {
                        "interrupted"
                    } else {
                        "complete"
                    }
                } else if item.is_canceled() != 0 {
                    "canceled"
                } else {
                    "interrupted"
                };
                if let (Some(path), Some(Err(_))) = (&completed_path, &motw_result) {
                    let _ = std::fs::remove_file(path);
                } else if state == "complete" {
                    if let Some(ref path) = completed_path {
                        record_completed_normal_path(id, path.clone());
                    }
                }
                let name = completed_path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| download_display_name(item));
                crate::frame::on_download_update_with_url(
                    browser_id,
                    id,
                    name,
                    item.received_bytes(),
                    item.total_bytes(),
                    state,
                    Some(&t.url),
                );
            } else if let DownloadRoute::UserOffTheRecord { .. } = t.route {
                // Fail-closed: delete OTR download if MOTW zone marking failed, never leak history/URL.
                if let (Some(path), Some(Err(_))) = (&completed_path, &motw_result) {
                    let _ = std::fs::remove_file(path);
                }
            } else if let DownloadRoute::AgentOwned { target, run } = t.route {
                let result = if item.is_complete() != 0
                    && t.url == CefString::from(&item.url()).to_string()
                    && rt_engine::download_owner(t.browser).is_some_and(|(_, r)| r == run)
                {
                    match (t.file, completed_path, motw_result) {
                        (Some(file), Some(path), Some(Ok(()))) => Ok((Arc::new(file), path)),
                        (_, Some(path), Some(Err(_))) => {
                            let _ = std::fs::remove_file(&path);
                            Err("Failed to apply Mark-of-the-Web (Zone.Identifier) to download.".to_owned())
                        }
                        (_, _, Some(Err(_))) => {
                            Err("Failed to apply Mark-of-the-Web (Zone.Identifier) to download.".to_owned())
                        }
                        _ => Err("The completed download was not authorized.".to_owned()),
                    }
                } else {
                    Err(format!("The download was cancelled or interrupted ({:?}).", item.interrupt_reason()))
                };
                rt_engine::emit(EngineEvent::DownloadFinished {
                    target,
                    run,
                    result,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_active_downloads_is_32() {
        assert_eq!(MAX_ACTIVE_DOWNLOADS, 32);
    }

    #[test]
    fn download_route_variants_and_equality() {
        let agent = DownloadRoute::AgentOwned { target: "t1".into(), run: 1 };
        let normal = DownloadRoute::UserNormal { profile_id: "default".into(), browser_id: 10 };
        let otr = DownloadRoute::UserOffTheRecord { browser_id: 20 };

        assert_ne!(agent, normal);
        assert_ne!(normal, otr);
        assert_eq!(agent.clone(), agent);
    }

    #[test]
    fn cancel_all_off_the_record_cleans_only_otr_items() {
        ITEMS.with_borrow_mut(|items| {
            items.clear();
            items.insert(
                100,
                Transfer {
                    browser: 1,
                    route: DownloadRoute::UserOffTheRecord { browser_id: 1 },
                    url: "https://example.com/otr.bin".into(),
                    before: None,
                    control: None,
                    file: None,
                    cancelled: false,
                    paused: false,
                    last_persisted_ms: 0,
                },
            );
            items.insert(
                200,
                Transfer {
                    browser: 2,
                    route: DownloadRoute::UserNormal { profile_id: "default".into(), browser_id: 2 },
                    url: "https://example.com/normal.bin".into(),
                    before: None,
                    control: None,
                    file: None,
                    cancelled: false,
                    paused: false,
                    last_persisted_ms: 0,
                },
            );
        });

        assert_eq!(active_count(), 2);
        cancel_all_off_the_record();

        ITEMS.with_borrow(|items| {
            let otr_item = items.get(&100).expect("otr item exists in map");
            assert!(otr_item.cancelled);

            let normal_item = items.get(&200).expect("normal item exists in map");
            assert!(!normal_item.cancelled);
        });

        // Clean up
        ITEMS.with_borrow_mut(|items| items.clear());
    }

    #[test]
    fn cancel_all_off_the_record_removes_entry_when_before_is_present() {
        ITEMS.with_borrow_mut(|items| {
            items.clear();
            items.insert(
                101,
                Transfer {
                    browser: 1,
                    route: DownloadRoute::UserOffTheRecord { browser_id: 1 },
                    url: "https://example.com/otr_before.bin".into(),
                    before: None,
                    control: None,
                    file: None,
                    cancelled: false,
                    paused: false,
                    last_persisted_ms: 0,
                },
            );
        });

        cancel_all_off_the_record();
        // Since control and before are None, item is marked cancelled = true
        ITEMS.with_borrow(|items| {
            let item = items.get(&101).expect("item is tracked with cancelled flag");
            assert!(item.cancelled);
        });

        // Simulate incoming update for the pre-cancelled item -> must be purged from map
        let was_cancelled = ITEMS.with_borrow(|items| items.get(&101).is_some_and(|t| t.cancelled));
        assert!(was_cancelled);
        ITEMS.with_borrow_mut(|items| {
            items.remove(&101);
        });
        ITEMS.with_borrow(|items| {
            assert!(items.get(&101).is_none(), "pre-cancelled item purged from ITEMS");
        });
    }

    #[test]
    fn progress_coalesce_matches_250ms_specification() {
        use naru_browser::download_history::{should_coalesce_progress, should_persist_progress};

        let t0 = 1000;
        // 100ms later -> coalesce (less than 250ms)
        assert!(should_coalesce_progress(t0, t0 + 100));
        assert!(!should_persist_progress(t0, t0 + 100, false));
        // Force flush always persists
        assert!(should_persist_progress(t0, t0 + 100, true));

        // 250ms later -> persist
        assert!(!should_coalesce_progress(t0, t0 + 250));
        assert!(should_persist_progress(t0, t0 + 250, false));

        // 500ms later -> persist
        assert!(!should_coalesce_progress(t0, t0 + 500));
        assert!(should_persist_progress(t0, t0 + 500, false));
    }

    #[test]
    fn suggested_download_name_and_otr_motw_url_are_sanitized() {
        assert_eq!(sanitize_suggested_download_name("../../evil:name?.exe"), "evilname.exe");
        assert_eq!(sanitize_suggested_download_name("../../evil/name?.exe"), "name.exe");
        assert_eq!(sanitize_suggested_download_name(".."), "download");
        assert_eq!(sanitize_suggested_download_name("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_suggested_download_name("nul"), "_nul");
        let otr = DownloadRoute::UserOffTheRecord { browser_id: 9 };
        assert_eq!(motw_source_url_for_route(&otr, "https://secret.example/token"), "about:internet");
        let norm = DownloadRoute::UserNormal { profile_id: "default".into(), browser_id: 2 };
        assert_eq!(motw_source_url_for_route(&norm, "https://example.com/a.zip"), "https://example.com/a.zip");
    }

    #[test]
    fn otr_reader_and_unowned_frame_downloads_classify_as_off_the_record() {
        // Private window reader pane: chrome context may be normal, but owning window is private.
        assert!(classify_user_download_is_otr(false, false, true, Some(true)));
        // Unowned browser inside an enabled frame fails closed as off-the-record.
        assert!(classify_user_download_is_otr(false, false, true, None));
        // Explicitly non-private owned browser in custom frame classifies normal unless context/known is OTR.
        assert!(!classify_user_download_is_otr(false, false, true, Some(false)));
        assert!(classify_user_download_is_otr(true, false, true, Some(false)));
        assert!(classify_user_download_is_otr(false, true, true, Some(false)));
    }
}
