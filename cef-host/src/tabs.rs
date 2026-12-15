//! The host's registry of regular browser tabs. UI thread only.

use crate::config;
use cef::*;
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
};

struct Tab {
    browser: Browser,
    title: String,
}

#[derive(Clone, Default)]
pub(crate) struct Focus {
    /// The last tab to get focus, or 0 if unknown.
    pub tab: i32,
    /// The last known top-level browser window, or 0 if unknown.
    pub window: isize,
    pub selected: HashMap<isize, i32>,
    /// Per window: the last selected tab that wasn't a Naru page.
    pub last_page: HashMap<isize, i32>,
}

thread_local! {
    static TABS: RefCell<BTreeMap<i32, Tab>> = const { RefCell::new(BTreeMap::new()) };
    static FOCUS: RefCell<Focus> = RefCell::new(Focus::default());
    static OTR_TABS: RefCell<HashMap<i32, isize>> = RefCell::new(HashMap::new());
}

fn with_tabs<T>(job: impl FnOnce(&mut BTreeMap<i32, Tab>) -> T) -> T {
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    TABS.with(|tabs| job(&mut tabs.borrow_mut()))
}

pub(crate) fn with_focus<T>(job: impl FnOnce(&mut Focus) -> T) -> T {
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    FOCUS.with(|focus| job(&mut focus.borrow_mut()))
}

/// Off-the-record tabs stay out of the registry and never reach either agent.
/// The normal profile can have multiple request contexts sharing its storage.
/// An unknown context is treated as private.
pub(crate) fn is_off_the_record(browser: &Browser) -> bool {
    let Some(context) = browser.host().and_then(|host| host.request_context()) else {
        return true;
    };
    let Some(mut global) = request_context_get_global_context() else {
        return true;
    };
    let cache = |context: &RequestContext| CefString::from(&context.cache_path()).to_string();
    let shares = context.is_sharing_with(Some(&mut global)) != 0;
    let in_memory = cache(&context).is_empty() && !cache(&global).is_empty();
    !shares || in_memory
}

/// Register a regular tab and return its opener id (0 when there is none).
pub(crate) fn add(browser: &Browser) -> Option<i32> {
    let id = browser.identifier();
    if is_off_the_record(browser) {
        config::host_log(&format!("agent tab {id} left out: off-the-record profile"));
        let window = window_of(browser);
        OTR_TABS.with(|otr| otr.borrow_mut().insert(id, window));
        return None;
    }
    let opener = browser.host().map(|host| host.opener_identifier()).unwrap_or(0);
    let tab = Tab { browser: browser.clone(), title: String::new() };
    let previous = with_tabs(|tabs| tabs.insert(id, tab));
    drop(previous);
    Some(opener)
}

pub(crate) fn remove(id: i32) -> bool {
    let otr_removed = OTR_TABS.with(|otr| otr.borrow_mut().remove(&id).is_some());
    if otr_removed {
        let remaining_otr = OTR_TABS.with(|otr| otr.borrow().len());
        if remaining_otr == 0 {
            on_last_otr_window_closed();
        }
    }

    let tab = with_tabs(|tabs| tabs.remove(&id));
    with_focus(|focus| {
        focus.selected.retain(|_, selected| *selected != id);
        focus.last_page.retain(|_, page| *page != id);
    });
    tab.is_some() || otr_removed
}

/// Returns the number of currently open off-the-record tabs.
#[allow(dead_code)]
pub(crate) fn otr_tab_count() -> usize {
    OTR_TABS.with(|otr| otr.borrow().len())
}

/// Returns the number of distinct windows containing off-the-record tabs.
#[allow(dead_code)]
pub(crate) fn otr_window_count() -> usize {
    OTR_TABS.with(|otr| {
        let windows: std::collections::HashSet<_> = otr
            .borrow()
            .values()
            .copied()
            .filter(|&w| w != 0)
            .collect();
        windows.len()
    })
}

/// Returns true if the tab id belongs to an off-the-record browser.
pub(crate) fn is_known_off_the_record(id: i32) -> bool {
    OTR_TABS.with(|otr| otr.borrow().contains_key(&id))
}

/// Returns true if the given top-level window handle hosts any known OTR tab.
pub(crate) fn is_known_off_the_record_window(hwnd: isize) -> bool {
    hwnd != 0 && OTR_TABS.with(|otr| otr.borrow().values().any(|&w| w == hwnd))
}

/// Returns true if the given window contains an active Vault page.
pub(crate) fn has_vault_page_in_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    if is_known_off_the_record_window(hwnd) {
        return true;
    }
    let vault_prefix = format!("{}/vault.html", config::shell_origin());
    browsers().into_iter().any(|(_, b)| {
        window_of(&b) == hwnd
            && b.main_frame()
                .map(|f| CefString::from(&f.url()).to_string())
                .is_some_and(|u| u == vault_prefix || u.starts_with(&format!("{vault_prefix}#")))
    })
}

pub(crate) fn root_window_handle(hwnd: isize) -> isize {
    win::root(hwnd)
}

static SENSITIVE_CLIPBOARD_BASELINE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static TAINTED_CLIPBOARD_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn encode_clipboard_seq(seq: u32) -> u64 {
    u64::from(seq) | (1u64 << 32)
}

pub(crate) fn update_clipboard_taint_with_seq(seq: u32, is_sensitive_surface: bool) {
    use std::sync::atomic::Ordering;
    let prev = SENSITIVE_CLIPBOARD_BASELINE.load(Ordering::Acquire);
    if prev != 0 && (prev as u32) != seq {
        TAINTED_CLIPBOARD_SEQ.store(encode_clipboard_seq(seq), Ordering::Release);
    }
    if is_sensitive_surface {
        SENSITIVE_CLIPBOARD_BASELINE.store(encode_clipboard_seq(seq), Ordering::Release);
    } else {
        SENSITIVE_CLIPBOARD_BASELINE.store(0, Ordering::Release);
    }
}

pub(crate) fn check_clipboard_tainted_at_seq(seq: u32) -> bool {
    use std::sync::atomic::Ordering;
    let prev = SENSITIVE_CLIPBOARD_BASELINE.load(Ordering::Acquire);
    if prev != 0 && (prev as u32) != seq {
        let encoded = encode_clipboard_seq(seq);
        TAINTED_CLIPBOARD_SEQ.store(encoded, Ordering::Release);
        SENSITIVE_CLIPBOARD_BASELINE.store(encoded, Ordering::Release);
        return true;
    }
    let tainted = TAINTED_CLIPBOARD_SEQ.load(Ordering::Acquire);
    tainted != 0 && (tainted as u32) == seq
}

pub(crate) fn is_current_clipboard_tainted() -> bool {
    check_clipboard_tainted_at_seq(naru_browser::ai::claude_image::clipboard_sequence_number())
}

#[cfg(test)]
pub(crate) fn reset_clipboard_taint_for_test() {
    use std::sync::atomic::Ordering;
    SENSITIVE_CLIPBOARD_BASELINE.store(0, Ordering::Release);
    TAINTED_CLIPBOARD_SEQ.store(0, Ordering::Release);
}

/// Hook called when the last off-the-record window/tab is closed.
/// Cancels all ephemeral OTR downloads and purges in-memory records.
pub(crate) fn on_last_otr_window_closed() {
    config::host_log("last off-the-record window closed: memory cleared and transfers cancelled");
    crate::rt_download::cancel_all_off_the_record();
}

pub(crate) fn browser(id: i32) -> Option<Browser> {
    with_tabs(|tabs| tabs.get(&id).map(|tab| tab.browser.clone()))
}

pub(crate) fn browsers() -> Vec<(i32, Browser)> {
    with_tabs(|tabs| tabs.iter().map(|(id, tab)| (*id, tab.browser.clone())).collect())
}

pub(crate) fn snapshot() -> Vec<(i32, Browser, String)> {
    with_tabs(|tabs| tabs.iter().map(|(id, tab)| (*id, tab.browser.clone(), tab.title.clone())).collect())
}

pub(crate) fn title(id: i32) -> String {
    with_tabs(|tabs| tabs.get(&id).map(|tab| tab.title.clone()).unwrap_or_default())
}

pub(crate) fn set_title(id: i32, title: String) {
    with_tabs(|tabs| {
        if let Some(tab) = tabs.get_mut(&id) {
            tab.title = title;
        }
    });
}

/// Built-in Naru screens, with the browser's new tab kept as an empty page.
pub(crate) fn is_naru_page(url: &str) -> bool {
    url.strip_prefix(config::shell_origin().as_str()).is_some_and(|rest| rest.starts_with('/'))
        && !url.starts_with(config::shell_new_tab_url().as_str())
}

pub(crate) fn rememberable(url: &str) -> bool {
    !url.is_empty() && url != "about:blank" && !is_naru_page(url)
}

pub(crate) fn got_focus(browser: &Browser) {
    let id = browser.identifier();
    if !with_tabs(|tabs| tabs.contains_key(&id)) {
        return;
    }
    let window = window_of(browser);
    let otr = is_off_the_record(browser);
    let sensitive_surface = otr
        || (window != 0 && has_vault_page_in_window(window))
        || (window != 0 && naru_browser::ai::claude_image::is_window_capture_protected(window));
    update_clipboard_taint_with_seq(
        naru_browser::ai::claude_image::clipboard_sequence_number(),
        sensitive_surface,
    );
    let remember = rememberable(&CefString::from(
        &browser.main_frame().map(|frame| frame.url()).unwrap_or_default(),
    ).to_string());
    with_focus(|focus| {
        focus.tab = id;
        if window != 0 {
            focus.window = window;
            focus.selected.insert(window, id);
            if remember {
                focus.last_page.insert(window, id);
            }
        }
    });
}

pub(crate) fn focus() -> Focus {
    let foreground = win::foreground();
    let ours = foreground != 0 && browsers().iter().any(|(_, browser)| window_of(browser) == foreground);
    with_focus(|focus| {
        if ours {
            focus.window = foreground;
        }
        focus.clone()
    })
}

/// The top-level window shared by all tabs in one Chrome-style window.
pub(crate) fn window_of(browser: &Browser) -> isize {
    if browser.is_valid() == 0 || crate::frame::is_browser_closing(browser.identifier()) {
        return 0;
    }
    browser.host().map(|host| win::root(host.window_handle().0 as isize)).unwrap_or(0)
}

pub(crate) fn private_window_in_foreground() -> bool {
    let hwnd = win::foreground();
    is_known_off_the_record_window(hwnd)
}

pub(crate) fn restore_and_focus(browser: &Browser) -> bool {
    let hwnd = window_of(browser);
    hwnd != 0 && win::activate(hwnd)
}

mod win {
    use std::ffi::c_void;

    const GA_ROOT: u32 = 2;

    #[link(name = "user32")]
    extern "system" {
        fn IsIconic(hwnd: isize) -> i32;
        fn ShowWindow(hwnd: isize, how: i32) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
        fn GetForegroundWindow() -> *mut c_void;
        fn GetAncestor(window: *mut c_void, flags: u32) -> *mut c_void;
    }

    pub fn root(window: isize) -> isize {
        if window == 0 {
            return 0;
        }
        // SAFETY: plain user32 queries; any handle value is accepted.
        let root = unsafe { GetAncestor(window as *mut c_void, GA_ROOT) } as isize;
        if root == 0 { window } else { root }
    }

    pub fn activate(hwnd: isize) -> bool {
        unsafe {
            if IsIconic(hwnd) != 0 { ShowWindow(hwnd, 9); }
            SetForegroundWindow(hwnd) != 0 || foreground() == hwnd
        }
    }

    pub fn foreground() -> isize {
        // SAFETY: no arguments.
        root(unsafe { GetForegroundWindow() } as isize)
    }
}
