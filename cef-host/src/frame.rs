//! Custom frameless CEF Views window shell for Naru Browser (Option 1 / Option A + C).
//!
//! Creates a top-level frameless Alloy-style CEF Views `Window` hosting:
//! - Left unified sidebar `BrowserView` (`frame-shell.html?pane=sidebar`, 248 DIP, collapsible)
//! - Top slim unified bar `BrowserView` (`frame-shell.html?pane=topbar`, 40 DIP, draggable)
//! - Floating rounded content canvas `Panel` hosting user tab `BrowserView`s
//! - Collapsible right split-view `Panel` for dual-pane side-by-side browsing
//! - Right docked AI side panel `BrowserView` (`sidepanel.html?framed=1`, 344 DIP, collapsible)
//!
//! Thread safety / RefCell re-entrancy invariant:
//! All CEF Views operations run strictly on CEF's UI thread (`ThreadId::UI`), and NO CEF Views,
//! `Window`, `BrowserHost`, or `Panel` mutating call is ever invoked while the thread-local
//! `WINDOWS` `RefCell` is borrowed. Mutations prepare a `Vec<DeferredUiCall>` under the borrow,
//! drop the borrow guard, and execute `exec_ui_calls(...)` afterward so synchronous Win32/CEF
//! callbacks (`on_window_closing`, `on_window_bounds_changed`, `on_browser_created`,
//! `on_browser_closed`) never encounter a `RefCell` re-entrancy borrow panic.

mod actions;
#[cfg(windows)]
pub(crate) mod inline_media;
#[cfg(not(windows))]
mod inline_media {
    pub(super) fn active(_: i32) -> bool { false }
}
mod native_chrome;
mod snapshots;
pub(crate) use actions::*;
pub(crate) use snapshots::*;

pub(crate) fn native_chrome_enabled() -> bool {
    native_chrome::use_native_chrome()
}

pub(crate) fn open_window_count() -> usize {
    WINDOWS.with(|map| map.try_borrow().map_or(1, |w| w.len()))
}

pub(crate) fn window_uses_native_chrome(window_id: i32) -> Option<isize> {
    WINDOWS.with(|map| {
        map.try_borrow().ok().and_then(|m| {
            m.get(&window_id)
                .filter(|fw| !fw.closing && fw.has_native_chrome)
                .map(|fw| fw.window.window_handle().0 as isize)
        })
    })
}

use crate::{branding, config, frame_session, tabs, ui_thread};
use base64::Engine as _;
use cef::*;
use naru_browser::shortcut_store::{self, KeyChord, ShortcutCommand, ShortcutStore};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
        Mutex, MutexGuard, OnceLock,
    },
    time::{Duration, Instant},
};

pub(crate) const SIDEBAR_WIDTH_DIP: i32 = frame_session::DEFAULT_SIDEBAR_WIDTH;
pub(crate) const TOPBAR_HEIGHT_DIP: i32 = 40;
pub(crate) const BOOKMARKS_BAR_HEIGHT_DIP: i32 = 28;
pub(crate) const SIDEPANEL_WIDTH_DIP: i32 = frame_session::DEFAULT_SIDEPANEL_WIDTH;
pub(crate) const CANVAS_GAP_DIP: i32 = 8;
pub(crate) const LEFT_SPLITTER_WIDTH_DIP: i32 = 5;
pub(crate) const RIGHT_SPLITTER_WIDTH_DIP: i32 = 6;
pub(crate) const WORKSPACE_BETWEEN_GAP_DIP: i32 = 4;
pub(crate) const MIN_CONTENT_WIDTH_DIP: i32 = 320;
const SPLITTER_BG_LIGHT: u32 = 0xFFD8_E2EC;
const SPLITTER_BG_DARK: u32 = 0xFF23_2F3E;
const SPLITTER_BG_PRIVATE: u32 = 0xFF3E_2F5D;
pub(crate) const DEFAULT_WINDOW_WIDTH: i32 = 1380;
pub(crate) const DEFAULT_WINDOW_HEIGHT: i32 = 880;
pub(crate) const MAX_TABS_PER_WINDOW: usize = 64;
pub(crate) const AGENT_TAB_GROUP_ID: &str = "naru-agent";
pub(crate) const MAX_CLOSED_HISTORY: usize = 15;
pub(crate) const MAX_DOWNLOAD_TOASTS: usize = 5;
pub(crate) const MAX_DRAG_REGIONS: usize = 16;
pub(super) const MAX_URL_BYTES: usize = 4096;
const SESSION_SAVE_DEBOUNCE: Duration = Duration::from_millis(500);
const SESSION_PERSIST_DEBOUNCE_MS: i64 = 1000;
const SESSION_PERSIST_DEBOUNCE: Duration = Duration::from_millis(1000);
const IDLE_CHROME_UNLOAD_MS: u64 = 20_000;
const BOUNDS_PERSIST_DEBOUNCE_MS: i64 = 600;
const BOUNDS_PERSIST_DEBOUNCE: Duration = Duration::from_millis(600);

use naru_browser::settings_controls::{ProfileSettings, NewTabPosition};
use std::sync::RwLock;

fn controls_cache() -> &'static RwLock<ProfileSettings> {
    static CACHE: OnceLock<RwLock<ProfileSettings>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let settings = config::try_get().map_or_else(ProfileSettings::default, |config| {
            naru_browser::settings_controls::read(&config.profile_dir).unwrap_or_else(|_| ProfileSettings {
                screenshot_enabled: false,
                mini_popup_enabled: false,
                ..ProfileSettings::default()
            })
        });
        RwLock::new(settings)
    })
}

/// Serializes `settings_controls` file writes with in-memory `controls_cache` updates.
/// Whenever both locks are needed, acquire `api::SHORTCUTS_LOCK` before `PROFILE_CONTROLS_LOCK`.
pub(crate) static PROFILE_CONTROLS_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn profile_controls() -> ProfileSettings {
    controls_cache().read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(crate) fn set_profile_controls(settings: ProfileSettings) {
    *controls_cache().write().unwrap_or_else(|e| e.into_inner()) = settings;
    notify_revision_bump();
}

/// Outer frame surface colors matching Harbor Slate & Teal (`--frame: #f1f5f9`), Dark (`--frame: #0f141a`), and Private windows.
const FRAME_BG_LIGHT: u32 = 0xFFF1_F5F9;
const FRAME_BG_DARK: u32 = 0xFF0F_141A;
const FRAME_BG_PRIVATE: u32 = 0xFF18_1622;

// Window keyboard accelerator IDs (registered via `Window::set_accelerator`).
const ACCEL_NEW_TAB: i32 = 1001;
const ACCEL_CLOSE_TAB: i32 = 1002;
const ACCEL_REOPEN_TAB: i32 = 1003;
const ACCEL_NEXT_TAB: i32 = 1004;
const ACCEL_PREV_TAB: i32 = 1005;
const ACCEL_FOCUS_OMNIBOX: i32 = 1006;
const ACCEL_COMMAND_BAR: i32 = 1007;
const ACCEL_RELOAD: i32 = 1008;
const ACCEL_RELOAD_F5: i32 = 1009;
const ACCEL_BACK: i32 = 1010;
const ACCEL_FORWARD: i32 = 1011;
const ACCEL_TOGGLE_SIDEBAR: i32 = 1012;
const ACCEL_TOGGLE_SIDEBAR_BS: i32 = 1013;
const ACCEL_TOGGLE_SIDEPANEL: i32 = 1014;
const ACCEL_FULLSCREEN: i32 = 1015;
const ACCEL_NEW_WINDOW: i32 = 1016;
const ACCEL_DEVTOOLS: i32 = 1017;
const ACCEL_NEW_PRIVATE_WINDOW: i32 = 1018;
const ACCEL_TOGGLE_SPLIT: i32 = 1019;
const ACCEL_FIND: i32 = 1030;
const ACCEL_FIND_NEXT: i32 = 1031;
const ACCEL_FIND_PREV: i32 = 1032;
const ACCEL_ZOOM_IN: i32 = 1033;
const ACCEL_ZOOM_IN_NUM: i32 = 1034;
const ACCEL_ZOOM_OUT: i32 = 1035;
const ACCEL_ZOOM_OUT_NUM: i32 = 1036;
const ACCEL_ZOOM_RESET: i32 = 1037;
const ACCEL_ZOOM_RESET_NUM: i32 = 1038;
const ACCEL_PRINT: i32 = 1039;
const ACCEL_DEVICE_SEARCH: i32 = 1040;
const ACCEL_SWITCH_PREV_TAB: i32 = 1041;
const ACCEL_SWITCH_SPLIT_PANE: i32 = 1042;
const ACCEL_DISMISS_OVERLAY: i32 = 1043;
const ACCEL_OPEN_MINI_POPUP: i32 = 1044;
const ACCEL_EXT_BASE: i32 = 1100;
const ACCEL_EXT_LAST: i32 = 1131;
thread_local! {
    static EXT_ACCEL_MAP: RefCell<HashMap<i32, BTreeMap<i32, String>>> =
        RefCell::new(HashMap::new());
}
const ACCEL_TAB_1: i32 = 1021;
const ACCEL_TAB_9: i32 = 1029;

// Windows Virtual-Key constants used for accelerators.
const VK_BACK: i32 = 0x08;
const VK_TAB: i32 = 0x09;
const VK_RETURN: i32 = 0x0D;
const VK_ESCAPE: i32 = 0x1B;
const VK_SPACE: i32 = 0x20;
const VK_PRIOR: i32 = 0x21;
const VK_NEXT: i32 = 0x22;
const VK_END: i32 = 0x23;
const VK_HOME: i32 = 0x24;
const VK_LEFT: i32 = 0x25;
const VK_UP: i32 = 0x26;
const VK_RIGHT: i32 = 0x27;
const VK_DOWN: i32 = 0x28;
const VK_DELETE: i32 = 0x2E;
const VK_NUMPAD0: i32 = 0x60;
const VK_ADD: i32 = 0x6B;
const VK_SUBTRACT: i32 = 0x6D;
const VK_F1: i32 = 0x70;
#[cfg(test)]
const VK_F3: i32 = 0x72;
const VK_F5: i32 = 0x74;
const VK_F11: i32 = 0x7A;
const VK_F12: i32 = 0x7B;
const VK_OEM_1: i32 = 0xBA;
const VK_OEM_PLUS: i32 = 0xBB;
const VK_OEM_COMMA: i32 = 0xBC;
const VK_OEM_MINUS: i32 = 0xBD;
const VK_OEM_PERIOD: i32 = 0xBE;
const VK_OEM_2: i32 = 0xBF;
const VK_OEM_4: i32 = 0xDB;
const VK_OEM_5: i32 = 0xDC;
const VK_OEM_6: i32 = 0xDD;
const VK_OEM_7: i32 = 0xDE;

const FIRST_WINDOW_ID: i32 = 1;
static NEXT_WINDOW_ID: AtomicI32 = AtomicI32::new(FIRST_WINDOW_ID);
static NEXT_TAB_ID: AtomicI32 = AtomicI32::new(1);
static NEXT_TAB_GROUP_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_BOOKMARK_ID: AtomicU64 = AtomicU64::new(1);
static SNAPSHOT_REVISION: AtomicU64 = AtomicU64::new(1);
static SESSION_RESTORED_ONCE: AtomicBool = AtomicBool::new(false);
static SHORTCUT_RECORDING_BROWSER: AtomicI32 = AtomicI32::new(0);
static CLOSING_BROWSERS: OnceLock<Mutex<HashSet<i32>>> = OnceLock::new();

fn closing_browsers() -> &'static Mutex<HashSet<i32>> {
    CLOSING_BROWSERS.get_or_init(|| Mutex::new(HashSet::new()))
}

pub(crate) fn mark_browser_closing(browser_id: i32) {
    if browser_id > 0 {
        closing_browsers()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(browser_id);
    }
}

pub(crate) fn clear_browser_closing(browser_id: i32) {
    if browser_id > 0 {
        closing_browsers()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&browser_id);
    }
}

pub(crate) fn is_browser_closing(browser_id: i32) -> bool {
    browser_id > 0
        && closing_browsers()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&browser_id)
}

fn frame_rev_sync() -> &'static (Mutex<u64>, std::sync::Condvar) {
    static REV_SYNC: OnceLock<(Mutex<u64>, std::sync::Condvar)> = OnceLock::new();
    REV_SYNC.get_or_init(|| (Mutex::new(1), std::sync::Condvar::new()))
}

pub(crate) fn current_revision() -> u64 {
    SNAPSHOT_REVISION.load(Ordering::Acquire)
}

pub(crate) fn bump_revision() -> u64 {
    let next = SNAPSHOT_REVISION.fetch_add(1, Ordering::AcqRel) + 1;
    let (lock, cvar) = frame_rev_sync();
    if let Ok(mut guard) = lock.lock() {
        *guard = next;
    }
    cvar.notify_all();
    next
}

pub(crate) fn wake_revision_waiters() {
    let (_, cvar) = frame_rev_sync();
    cvar.notify_all();
}

pub(crate) fn wait_for_revision_change(
    since: u64,
    timeout: std::time::Duration,
    cancelled: &AtomicBool,
) -> u64 {
    let (lock, cvar) = frame_rev_sync();
    let deadline = Instant::now() + timeout;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let cur = SNAPSHOT_REVISION.load(Ordering::Acquire);
        if cur != since || cancelled.load(Ordering::Acquire) {
            return cur;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return cur;
        };
        if remaining.is_zero() {
            return cur;
        }
        let (next_guard, wait_res) = cvar
            .wait_timeout(guard, remaining)
            .unwrap_or_else(|e| e.into_inner());
        guard = next_guard;
        if wait_res.timed_out() {
            return SNAPSHOT_REVISION.load(Ordering::Acquire);
        }
    }
}

#[derive(Default)]
struct SharedSnapshots {
    active_window_id: Option<i32>,
    windows: HashMap<i32, WindowSnapshot>,
    chrome_browsers: HashSet<i32>,
    browser_to_window: HashMap<i32, i32>,
    bookmarks_initialized: bool,
    bookmarks: Vec<frame_session::SavedBookmarkTile>,
    downloads: Vec<DownloadToastSnapshot>,
    search_engine_initialized: bool,
    search_engine: String,
    custom_engines: Vec<naru_browser::browser_settings::CustomSearchEngine>,
    history_initialized: bool,
    history_cache: Vec<naru_browser::omnibox::HistorySource>,
    pinned_extensions_cache: Option<Vec<serde_json::Value>>,
}

pub(crate) fn invalidate_pinned_extensions_cache() {
    let mut lock = shared_lock();
    lock.pinned_extensions_cache = None;
}

fn shared() -> &'static Mutex<SharedSnapshots> {
    static SHARED: OnceLock<Mutex<SharedSnapshots>> = OnceLock::new();
    SHARED.get_or_init(|| Mutex::new(SharedSnapshots::default()))
}

fn shared_lock() -> MutexGuard<'static, SharedSnapshots> {
    match shared().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaneRole {
    Sidebar,
    Topbar,
    SidePanel,
    Reader,
    Tab(i32),
}

struct FrameTab {
    id: i32,
    browser_id: Option<i32>,
    view: Option<BrowserView>,
    url: String,
    title: String,
    custom_title: Option<String>,
    favicon_url: Option<String>,
    pending_favicon_url: Option<String>,
    loading: bool,
    can_go_back: bool,
    can_go_forward: bool,
    pinned: bool,
    muted: bool,
    audible: bool,
    zoom_levels: Option<(f64, f64)>,
    in_split_deck: bool,
    group_id: Option<String>,
    sleeping: bool,
    sleeping_url: Option<String>,
    deferred_extension_url: Option<String>,
    agent_marker: Option<u64>,
    agent_popup_opener: Option<(i32, String)>,
    last_active_ms: u64,
    pending_sleep_blank_navs: u32,
}

impl FrameTab {
    fn browser(&self) -> Option<Browser> {
        self.view.as_ref().and_then(|v| v.browser())
    }

    fn host(&self) -> Option<BrowserHost> {
        self.browser().and_then(|b| b.host())
    }
}

#[derive(Clone, Debug)]
enum WorkspaceReplaceOutcome {
    Committed(usize),
    PendingBeforeUnload,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ClosedTabRestoreRecord {
    url: String,
    title: String,
    pinned: bool,
    group_id: Option<String>,
}

struct PendingWorkspaceReplace {
    session: naru_browser::workspace_sessions::WorkspaceSession,
    closing_queue: std::collections::VecDeque<i32>,
    active_closing_browser_id: Option<i32>,
    closed_clean_tabs: Vec<ClosedTabRestoreRecord>,
    waiter: Option<std::sync::mpsc::SyncSender<WorkspaceReplaceOutcome>>,
}

struct FrameWindow {
    window_id: i32,
    is_private: bool,
    is_app_window: bool,
    display_scale_milli: u32,
    closing: bool,
    window: Window,
    root_layout: Option<BoxLayout>,
    workspace_layout: Option<BoxLayout>,
    sidebar_slot: Panel,
    left_splitter: Panel,
    left_splitter_line: Panel,
    sidebar_view: Option<BrowserView>,
    topbar_view: Option<BrowserView>,
    has_native_chrome: bool,
    native_sync_pending: Cell<bool>,
    native_start_ask_mode: bool,
    native_start_panel: Option<Panel>,
    native_omnibox: Option<Textfield>,
    native_start_input: Option<Textfield>,
    content_deck: Panel,
    split_deck: Panel,
    right_splitter: Panel,
    right_splitter_line: Panel,
    sidepanel_slot: Panel,
    sidepanel_view: Option<BrowserView>,
    reader_view: Option<BrowserView>,
    reader_doc: Option<naru_browser::reader_mode::ReaderDocument>,
    reader_tab_id: Option<i32>,
    reader_generation: u64,
    chrome_request_context: Option<RequestContext>,
    content_request_context: Option<RequestContext>,
    client: Option<Client>,
    extension_popups: Vec<Browser>,
    sidebar_collapsed: bool,
    sidepanel_open: bool,
    dark_theme: bool,
    bookmarks_bar_visible: bool,
    sidebar_width: i32,
    sidepanel_width: i32,
    split_ratio: i32,
    maximized: bool,
    fullscreen: bool,
    tabs: Vec<FrameTab>,
    mru_tab_ids: Vec<i32>,
    tab_groups: Vec<frame_session::SavedTabGroup>,
    active_tab_id: Option<i32>,
    prev_active_tab_id: Option<i32>,
    split_tab_id: Option<i32>,
    closed_history: Vec<(String, String)>,
    omnibox_focus_seq: u64,
    command_palette_seq: u64,
    overlay_close_seq: u64,
    find: FindSnapshot,
    custom_drag_regions: bool,
    last_window_size: Option<(i32, i32)>,
    applied_drag_regions: Vec<DraggableRegion>,
    bounds_persist_scheduled: bool,
    last_bounds_event_at: Option<Instant>,
    last_persisted_at: Option<Instant>,
    session_persist_scheduled: bool,
    last_session_dirty_at: Option<Instant>,
    sidebar_collapsed_at_ms: Option<u64>,
    sidepanel_closed_at_ms: Option<u64>,
    pending_workspace_replace: Option<PendingWorkspaceReplace>,
    login_save_hint: Option<LoginSaveHint>,
    pending_selection_prompt: Option<PendingSelectionPrompt>,
    sidepanel_pending_prompt: bool,
}

thread_local! {
    static WINDOWS: RefCell<HashMap<i32, FrameWindow>> = RefCell::new(HashMap::new());
    static NATIVE_CHROME: RefCell<HashMap<i32, native_chrome::NativeChromeUi>> = RefCell::new(HashMap::new());
    static PANE_WIDTHS: RefCell<HashMap<i32, (i32, i32)>> = RefCell::new(HashMap::new());
    static TOPBAR_BM_VISIBLE: RefCell<HashMap<i32, bool>> = RefCell::new(HashMap::new());
    static ACTIVE_WINDOW: RefCell<Option<i32>> = const { RefCell::new(None) };
    static CLIENT_FACTORY: RefCell<Option<Client>> = const { RefCell::new(None) };
    static CONTEXT_FACTORY: RefCell<Option<RequestContext>> = const { RefCell::new(None) };
}

pub(crate) fn cached_sidebar_width(window_id: i32) -> i32 {
    PANE_WIDTHS.with(|m| {
        m.try_borrow()
            .ok()
            .and_then(|map| map.get(&window_id).map(|(sb, _)| *sb))
            .unwrap_or(SIDEBAR_WIDTH_DIP)
    })
}

fn set_pane_widths_cache(window_id: i32, sidebar_width: i32, sidepanel_width: i32) {
    PANE_WIDTHS.with(|m| {
        if let Ok(mut map) = m.try_borrow_mut() {
            map.insert(window_id, (sidebar_width, sidepanel_width));
        }
    });
}

fn set_topbar_bookmarks_bar_cache(window_id: i32, visible: bool) {
    TOPBAR_BM_VISIBLE.with(|m| {
        if let Ok(mut map) = m.try_borrow_mut() {
            map.insert(window_id, visible);
        }
    });
}

enum DeferredUiCall {
    Minimize(Window),
    Maximize(Window),
    Restore(Window),
    CloseWindow(Window),
    ActivateWindow(Window),
    SetFullscreen(Window, bool),
    SetDragRegions(Window, Vec<DraggableRegion>),
    WindowLayout(Window),
    InvalidateLayout(View),
    WindowTitle(Window, String),
    PanelLayout(Panel),
    AddChild {
        parent: Panel,
        view: View,
        visible: Option<bool>,
    },
    ReparentView {
        view: View,
        from: Panel,
        to: Panel,
    },
    DetachView {
        view: View,
        from: Panel,
    },
    SetViewVisible(BrowserView, bool),
    SetPanelVisible(Panel, bool),
    SetFlex {
        layout: BoxLayout,
        view: View,
        flex: i32,
    },
    RequestFocus(BrowserView),
    CloseBrowserGraceful(BrowserHost),
    CloseBrowsersForce(Vec<BrowserHost>),
    LoadUrl {
        frame: Frame,
        url: String,
    },
    WakeTabBrowser {
        window_id: i32,
        tab_id: i32,
        url: String,
        focus: bool,
    },
    Reload(Browser),
    GoBack(Browser),
    GoForward(Browser),
    Print(BrowserHost),
    ShowDevTools(BrowserHost),
    CloseDevTools(BrowserHost),
    SetAudioMuted(BrowserHost, bool),
    Zoom(BrowserHost, ZoomCommand),
    Find {
        host: BrowserHost,
        query: String,
        forward: bool,
        match_case: bool,
        find_next: bool,
    },
    StopFind(BrowserHost),
    DownloadFavicon {
        host: BrowserHost,
        tab_id: i32,
        browser_id: i32,
        expected_page_url: String,
        icon_url: String,
    },
    ApplyFrameColors {
        window: Window,
        content_deck: Panel,
        split_deck: Panel,
        left_splitter: Panel,
        left_splitter_line: Panel,
        right_splitter: Panel,
        right_splitter_line: Panel,
        is_private: bool,
        dark: bool,
    },
    OpenMiniPopup,
    NotifySelectionPrompt(BrowserView),
    EnsureSidebarView(i32),
    EnsureSidepanelView {
        window_id: i32,
        notify_selection_prompt: bool,
    },
    RequestTextfieldFocus {
        tf: Textfield,
        select_all: bool,
    },
    InvalidateNativeSidebar(i32),
    UpdateNativeDragRegions(i32),
    ScheduleSessionPersist(i32),
    ShowWindowInitial {
        window: Window,
        bounds: Option<Rect>,
        size: Size,
        maximized: bool,
        regions: Vec<DraggableRegion>,
    },
}

fn exec_ui_calls(calls: Vec<DeferredUiCall>) {
    for call in calls {
        match call {
            DeferredUiCall::Minimize(w) => w.minimize(),
            DeferredUiCall::Maximize(w) => w.maximize(),
            DeferredUiCall::Restore(w) => w.restore(),
            DeferredUiCall::CloseWindow(w) => w.close(),
            DeferredUiCall::ActivateWindow(w) => w.activate(),
            DeferredUiCall::SetFullscreen(w, on) => w.set_fullscreen(i32::from(on)),
            DeferredUiCall::SetDragRegions(w, r) => w.set_draggable_regions(Some(&r)),
            DeferredUiCall::WindowLayout(w) => {
                w.layout();
                #[cfg(windows)]
                inline_media::relayout_all();
            }
            DeferredUiCall::InvalidateLayout(v) => v.invalidate_layout(),
            DeferredUiCall::WindowTitle(w, title) => {
                w.set_title(Some(&CefString::from(title.as_str())));
            }
            DeferredUiCall::PanelLayout(p) => p.layout(),
            DeferredUiCall::AddChild {
                parent,
                mut view,
                visible,
            } => {
                parent.add_child_view(Some(&mut view));
                if let Some(vis) = visible {
                    view.set_visible(i32::from(vis));
                }
            }
            DeferredUiCall::ReparentView {
                mut view,
                from,
                to,
            } => {
                from.remove_child_view(Some(&mut view));
                to.add_child_view(Some(&mut view));
            }
            DeferredUiCall::DetachView { mut view, from } => {
                from.remove_child_view(Some(&mut view));
            }
            DeferredUiCall::SetViewVisible(bv, vis) => bv.set_visible(i32::from(vis)),
            DeferredUiCall::SetPanelVisible(p, vis) => p.set_visible(i32::from(vis)),
            DeferredUiCall::SetFlex {
                layout,
                mut view,
                flex,
            } => layout.set_flex_for_view(Some(&mut view), flex),
            DeferredUiCall::RequestFocus(bv) => {
                #[cfg(windows)]
                if bv.browser().is_some_and(|b| inline_media::focus(b.identifier())) {
                    continue;
                }
                bv.request_focus();
            }
            DeferredUiCall::CloseBrowserGraceful(h) => h.close_browser(0),
            DeferredUiCall::CloseBrowsersForce(hosts) => {
                for h in hosts {
                    h.close_browser(1);
                }
            }
            DeferredUiCall::LoadUrl { frame, url } => {
                frame.load_url(Some(&CefString::from(url.as_str())));
            }
            DeferredUiCall::WakeTabBrowser {
                window_id,
                tab_id,
                url,
                focus,
            } => attach_woken_tab_browser(window_id, tab_id, &url, focus),
            DeferredUiCall::Reload(b) => {
                #[cfg(windows)]
                if inline_media::command(b.identifier(), inline_media::Command::Reload) {
                    continue;
                }
                b.reload();
            }
            DeferredUiCall::GoBack(b) => {
                #[cfg(windows)]
                if inline_media::command(b.identifier(), inline_media::Command::Back) {
                    continue;
                }
                if b.can_go_back() != 0 {
                    b.go_back();
                }
            }
            DeferredUiCall::GoForward(b) => {
                #[cfg(windows)]
                if inline_media::command(b.identifier(), inline_media::Command::Forward) {
                    continue;
                }
                if b.can_go_forward() != 0 {
                    b.go_forward();
                }
            }
            DeferredUiCall::Print(h) => h.print(),
            DeferredUiCall::ShowDevTools(h) => {
                if h.has_dev_tools() != 0 {
                    h.close_dev_tools();
                } else {
                    let info =
                        WindowInfo::default().set_as_popup(Default::default(), "Naru DevTools");
                    let settings = BrowserSettings::default();
                    h.show_dev_tools(Some(&info), None, Some(&settings), None);
                }
            }
            DeferredUiCall::CloseDevTools(h) => {
                if h.has_dev_tools() != 0 {
                    h.close_dev_tools();
                }
            }
            DeferredUiCall::SetAudioMuted(h, muted) => h.set_audio_muted(i32::from(muted)),
            DeferredUiCall::Zoom(host, command) => {
                if host.can_zoom(command) != 0 { host.zoom(command); }
                refresh_content_zoom();
            }
            DeferredUiCall::Find {
                host,
                query,
                forward,
                match_case,
                find_next,
            } => {
                host.find(
                    Some(&CefString::from(query.as_str())),
                    i32::from(forward),
                    i32::from(match_case),
                    i32::from(find_next),
                );
            }
            DeferredUiCall::StopFind(h) => h.stop_finding(1),
            DeferredUiCall::DownloadFavicon {
                host,
                tab_id,
                browser_id,
                expected_page_url,
                icon_url,
            } => {
                let mut cb = NaruDownloadImageCallback::new(
                    tab_id,
                    browser_id,
                    expected_page_url,
                    icon_url.clone(),
                );
                host.download_image(Some(&CefString::from(icon_url.as_str())), 1, 32, 0, Some(&mut cb));
            }
            DeferredUiCall::ApplyFrameColors {
                window,
                content_deck,
                split_deck,
                left_splitter,
                left_splitter_line,
                right_splitter,
                right_splitter_line,
                is_private,
                dark,
            } => apply_frame_colors(
                &window,
                &content_deck,
                &split_deck,
                &[&left_splitter, &right_splitter],
                &[&left_splitter_line, &right_splitter_line],
                is_private,
                dark,
            ),
            DeferredUiCall::OpenMiniPopup => { open_mini_popup_window(); }
            DeferredUiCall::NotifySelectionPrompt(view) => {
                if let Some(frame) = view.browser().and_then(|b| b.main_frame()) {
                    frame.execute_java_script(
                        Some(&CefString::from(
                            "window.dispatchEvent(new CustomEvent('naru:selection-prompt'));",
                        )),
                        Some(&CefString::from("naru://selection-prompt")),
                        0,
                    );
                }
            }
            DeferredUiCall::EnsureSidebarView(window_id) => {
                ensure_sidebar_view_mounted(window_id);
            }
            DeferredUiCall::EnsureSidepanelView {
                window_id,
                notify_selection_prompt,
            } => {
                ensure_sidepanel_view_mounted(window_id, notify_selection_prompt);
            }
            DeferredUiCall::RequestTextfieldFocus { tf, select_all } => {
                tf.request_focus();
                if select_all {
                    tf.select_all(0);
                }
            }
            DeferredUiCall::InvalidateNativeSidebar(window_id) => {
                let w = cached_sidebar_width(window_id);
                NATIVE_CHROME.with(|map| {
                    if let Ok(mut map) = map.try_borrow_mut() {
                        if let Some(nc) = map.get_mut(&window_id) {
                            nc.set_sidebar_width(w);
                        }
                    }
                });
            }
            DeferredUiCall::UpdateNativeDragRegions(window_id) => {
                let _ = ui_thread::post(move || update_native_drag_regions(window_id));
            }
            DeferredUiCall::ScheduleSessionPersist(window_id) => {
                schedule_debounced_session_persist_timer(window_id);
            }
            DeferredUiCall::ShowWindowInitial {
                window,
                bounds,
                size,
                maximized,
                regions,
            } => {
                if let Some(rect) = bounds {
                    window.set_bounds(Some(&rect));
                } else {
                    window.center_window(Some(&size));
                }
                window.set_draggable_regions(Some(&regions));
                window.layout();
                window.show();
                if maximized {
                    window.maximize();
                    window.layout();
                }
            }
        }
    }
}

thread_local! { static MINI_BROWSER: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) }; }

pub(crate) fn open_mini_popup_window() -> bool {
    if !profile_controls().mini_popup_enabled
        || SHORTCUT_RECORDING_BROWSER.load(Ordering::Acquire) != 0
        || crate::tabs::private_window_in_foreground()
    {
        return false;
    }
    let url = format!("{}/minichat.html", config::shell_origin());
    let browsers = crate::tabs::browsers();
    let owner = browsers.iter().find(|(id, b)| {
        b.is_valid() != 0
            && b.is_popup() == 0
            && !is_browser_closing(*id)
            && !crate::tabs::is_off_the_record(b)
            && WINDOWS.with(|windows| match window_for_browser(*id) {
                Some(wid) => windows
                    .borrow()
                    .get(&wid)
                    .is_some_and(|fw| !fw.closing && !fw.is_private && !fw.is_app_window),
                None => !enabled(),
            })
    });
    let Some(owner) = owner.and_then(|(_, b)| b.host()) else {
        return false;
    };
    let own_id = MINI_BROWSER.with(|slot| slot.get());
    if let Some((id, browser)) = browsers.iter().find(|(id, b)| {
        b.is_valid() != 0
            && (own_id == Some(*id)
                || (b.is_popup() != 0
                    && window_for_browser(*id).is_none()
                    && b.main_frame()
                        .is_some_and(|f| CefString::from(&f.url()).to_string() == url)))
    }) {
        return !is_browser_closing(*id)
            && !crate::tabs::is_off_the_record(browser)
            && crate::tabs::restore_and_focus(browser);
    }
    let Some(mut client) = owner.client() else {
        return false;
    };
    let Some(mut ctx) = owner.request_context() else {
        return false;
    };
    let info = WindowInfo {
        bounds: Rect {
            x: 120,
            y: 80,
            width: 420,
            height: 640,
        },
        runtime_style: RuntimeStyle::ALLOY,
        ..Default::default()
    }
    .set_as_popup(Default::default(), "나루 작은 대화 창");
    if let Some(browser) = browser_host_create_browser_sync(
        Some(&info),
        Some(&mut client),
        Some(&CefString::from(url.as_str())),
        Some(&BrowserSettings::default()),
        None,
        Some(&mut ctx),
    ) {
        MINI_BROWSER.with(|slot| slot.set(Some(browser.identifier())));
        return true;
    }
    false
}

/// Returns true when the CEF Views custom frameless window is active.
/// Disabled in `--naru-debug-raw-chromium` or when `NARU_CHROME_FRAME=1` is explicitly set.
pub(crate) fn enabled() -> bool {
    let Some(cfg) = config::try_get() else {
        return false;
    };
    if cfg.raw_chromium {
        return false;
    }
    if std::env::var("NARU_CHROME_FRAME").as_deref() == Ok("1") {
        return false;
    }
    true
}

/// True when `browser_id` belongs to a chrome shell view (sidebar, topbar, or docked side panel).
pub(crate) fn is_chrome_browser(browser_id: i32) -> bool {
    shared_lock().chrome_browsers.contains(&browser_id)
}

/// True when `browser_id` belongs to a private (Off-The-Record) browser window.
pub(crate) fn is_private_browser(browser_id: i32) -> bool {
    let lock = shared_lock();
    lock.browser_to_window
        .get(&browser_id)
        .and_then(|wid| lock.windows.get(wid))
        .is_some_and(|w| w.is_private)
}

/// True when a URL is an internal frame pane (`frame-shell.html` or framed `sidepanel.html`), even
/// before `on_browser_created` finishes adding the ID to `chrome_browsers`.
pub(crate) fn is_chrome_pane_url(url: &str) -> bool {
    if url == "about:blank#naru-private-hidden-pane" {
        return true;
    }
    let Some(rest) = url.strip_prefix(config::shell_origin().as_str()) else {
        return false;
    };
    let path = rest.split(['?', '#']).next().unwrap_or("");
    if path == "/frame-shell.html" || path == "/reader.html" {
        return true;
    }
    if path == "/sidepanel.html" && rest.contains("framed=1") {
        return true;
    }
    false
}

pub(crate) fn notify_revision_bump() {
    let _ = bump_revision();
}

pub(crate) fn activate_tab_by_browser(window_id: i32, browser_id: i32) {
    let calls = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return Vec::new();
        };
        let Some(fw) = map.get_mut(&window_id) else {
            return Vec::new();
        };
        if fw.closing {
            return Vec::new();
        }
        let Some(tab_id) = fw
            .tabs
            .iter()
            .find(|t| t.browser_id == Some(browser_id))
            .map(|t| t.id)
        else {
            return Vec::new();
        };
        if fw.active_tab_id == Some(tab_id) {
            return Vec::new();
        }
        let mut calls = Vec::new();
        set_active_tab(fw, tab_id, &mut calls);
        calls
    });
    if !calls.is_empty() {
        exec_ui_calls(calls);
    }
}

pub(crate) fn browser_window_context(browser_id: i32) -> Option<(i32, bool)> {
    let lock = shared_lock();
    if lock.chrome_browsers.contains(&browser_id) {
        return None;
    }
    let wid = lock.browser_to_window.get(&browser_id).copied()?;
    let is_private = lock.windows.get(&wid).is_some_and(|w| w.is_private);
    Some((wid, is_private))
}

/// Valid only on CEF's UI thread, where FrameWindow and tab ownership are authoritative.
pub(crate) fn normal_content_tab_owner(browser_id: i32) -> Option<(i32, usize, i32)> {
    if browser_id <= 0 || is_browser_closing(browser_id) || currently_on(ThreadId::UI) == 0 {
        return None;
    }
    let window_id = window_for_browser(browser_id)?;
    WINDOWS.with(|map| {
        let map = map.try_borrow().ok()?;
        let fw = map.get(&window_id)?;
        if fw.closing || fw.is_private || fw.is_app_window {
            return None;
        }
        let (index, tab) = fw
            .tabs
            .iter()
            .enumerate()
            .find(|(_, tab)| tab.browser_id == Some(browser_id))?;
        Some((window_id, index, tab.id))
    })
}

pub(crate) struct OpenTargetResult {
    pub(crate) window_id: i32,
    pub(crate) tab_id: i32,
    pub(crate) url: String,
}

pub(crate) fn open_settings_target_for_caller(
    caller_browser_id: i32,
    target: naru_browser::settings_controls::OpenPageTarget,
) -> Result<OpenTargetResult, &'static str> {
    let (window_id, _, _) =
        normal_content_tab_owner(caller_browser_id).ok_or("forbidden_surface")?;
    let url = format!("{}/{}", config::shell_origin(), target.relative_path());
    let base = url.split('#').next();
    let existing = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let fw = map.get_mut(&window_id)?;
        let tab = fw.tabs.iter().find(|tab| {
            tab.sleeping_url.as_deref().unwrap_or(&tab.url).split('#').next() == base
                && !tab.browser_id.is_some_and(is_browser_closing)
                && (tab.sleeping || tab.browser().and_then(|browser| browser.main_frame()).is_some())
        })?;
        let tab_id = tab.id;
        let mut calls = Vec::new();
        // A sleeping tab opens its saved URL when activated.
        if let Some(tab) = fw.tabs.iter_mut().find(|tab| tab.id == tab_id && tab.sleeping) {
            tab.sleeping_url = Some(url.clone());
        }
        if let Some(frame) = fw.tabs.iter().find(|tab| tab.id == tab_id && !tab.sleeping)
            .and_then(|tab| tab.browser()?.main_frame())
        {
            if CefString::from(&frame.url()).to_string() != url {
                calls.push(DeferredUiCall::LoadUrl { frame, url: url.clone() });
            }
        }
        set_active_tab(fw, tab_id, &mut calls);
        Some((tab_id, calls))
    });
    let tab_id = if let Some((tab_id, calls)) = existing {
        exec_ui_calls(calls);
        tab_id
    } else {
        add_tab_to_window(window_id, &url, true).ok_or("tab_creation_failed")?
    };
    Ok(OpenTargetResult { window_id, tab_id, url })
}

pub(crate) struct NewtabNavigateResult {
    pub(crate) window_id: i32,
    pub(crate) tab_id: i32,
    pub(crate) url: String,
}

pub(crate) fn navigate_newtab_for_caller(
    caller_browser_id: i32,
    input: &str,
    beside: bool,
) -> Result<NewtabNavigateResult, &'static str> {
    let owner = normal_content_tab_owner(caller_browser_id).ok_or("forbidden_surface")?;
    let (engine, custom_engines) = active_search_config();
    let url = actions::resolve_newtab_navigate_input_with_settings(input, &engine, &custom_engines)?;
    navigate_newtab_for_owner(owner, url, beside, |url| {
        let browser = tabs::browser(caller_browser_id).ok_or("forbidden_surface")?;
        let frame = browser
            .main_frame()
            .filter(|frame| frame.is_valid() != 0)
            .ok_or("forbidden_surface")?;
        frame.load_url(Some(&CefString::from(url)));
        Ok(())
    })
}

fn navigate_newtab_for_owner(
    (window_id, index, caller_tab_id): (i32, usize, i32),
    url: String,
    beside: bool,
    load_current: impl FnOnce(&str) -> Result<(), &'static str>,
) -> Result<NewtabNavigateResult, &'static str> {
    let tab_id = if beside {
        insert_tab_with_url_policy(window_id, &url, true, InsertPosition::AfterIndex(index), true)
            .ok_or("tab_creation_failed")?
    } else {
        load_current(&url)?;
        caller_tab_id
    };
    Ok(NewtabNavigateResult {
        window_id,
        tab_id,
        url,
    })
}

/// Returns the frame window ID owning `browser_id`, if any.
pub(crate) fn window_for_browser(browser_id: i32) -> Option<i32> {
    shared_lock().browser_to_window.get(&browser_id).copied()
}

/// Returns whether the owning frame window of `browser_id` (including chrome panes like Reader)
/// is an off-the-record private window.
pub(crate) fn window_privacy_for_browser(browser_id: i32) -> Option<bool> {
    let lock = shared_lock();
    let wid = lock.browser_to_window.get(&browser_id).copied()?;
    lock.windows.get(&wid).map(|w| w.is_private)
}

/// Returns a chrome `Browser` (sidebar, topbar, or docked sidepanel) matching `browser_id`. UI thread.
pub(crate) fn chrome_browser(browser_id: i32) -> Option<Browser> {
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    WINDOWS.with(|map| {
        let Ok(map) = map.try_borrow() else {
            return None;
        };
        for fw in map.values() {
            for view in [
                fw.sidebar_view.as_ref(),
                fw.topbar_view.as_ref(),
                fw.sidepanel_view.as_ref(),
                fw.reader_view.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                if let Some(b) = view.browser() {
                    if b.is_valid() != 0 && b.identifier() == browser_id {
                        return Some(b);
                    }
                }
            }
        }
        None
    })
}

/// Returns the active user content `Browser` of the active non-private frame window. UI thread.
pub(crate) fn active_content_browser() -> Option<Browser> {
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    let active_win = ACTIVE_WINDOW.with(|a| *a.borrow());
    WINDOWS.with(|map| {
        let Ok(map) = map.try_borrow() else {
            return None;
        };
        let fw = active_win
            .and_then(|id| map.get(&id))
            .filter(|fw| !fw.is_private && !fw.closing)
            .or_else(|| map.values().find(|fw| !fw.is_private && !fw.closing))?;
        active_tab_browser(fw)
    })
}

/// Returns the active user content `Browser` for a top-level HWND (never private windows). UI thread.
pub(crate) fn active_content_browser_for_hwnd(owner_hwnd: isize) -> Option<Browser> {
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    if owner_hwnd == 0 {
        return None;
    }
    WINDOWS.with(|map| {
        let Ok(map) = map.try_borrow() else {
            return None;
        };
        for fw in map.values() {
            if fw.is_private || fw.closing {
                continue;
            }
            let same_owner = fw.window.window_handle().0 as isize == owner_hwnd
                || fw
                    .sidepanel_view
                    .as_ref()
                    .and_then(|v| v.browser())
                    .map(|b| tabs::window_of(&b) == owner_hwnd)
                    .unwrap_or(false)
                || fw
                    .topbar_view
                    .as_ref()
                    .and_then(|v| v.browser())
                    .map(|b| tabs::window_of(&b) == owner_hwnd)
                    .unwrap_or(false);
            if same_owner {
                return active_tab_browser(fw).filter(|b| b.is_valid() != 0);
            }
        }
        None
    })
}

fn upsert_bookmark(
    bookmarks: &mut Vec<frame_session::SavedBookmarkTile>,
    label: String,
    url: String,
) -> bool {
    if let Some(existing) = bookmarks.iter_mut().find(|b| b.url == url) {
        if existing.label != label && !label.trim().is_empty() {
            existing.label = label;
            return true;
        }
        return false;
    }
    if bookmarks.len() >= frame_session::MAX_SAVED_BOOKMARKS {
        return false;
    }
    let mut candidate = format!(
        "bm-{}",
        NEXT_BOOKMARK_ID.fetch_add(1, Ordering::Relaxed)
    );
    while bookmarks.iter().any(|b| b.id == candidate) {
        candidate = format!(
            "bm-{}",
            NEXT_BOOKMARK_ID.fetch_add(1, Ordering::Relaxed)
        );
    }
    bookmarks.push(frame_session::SavedBookmarkTile {
        id: candidate,
        label,
        url,
    });
    true
}

fn ensure_bookmarks_loaded(session_bookmarks: &[frame_session::SavedBookmarkTile]) {
    let mut lock = shared_lock();
    if !lock.bookmarks_initialized {
        lock.bookmarks = session_bookmarks.to_vec();
        lock.bookmarks_initialized = true;
    }
}

/// Creates a new top-level frameless CEF Views normal window. UI thread.
pub(crate) fn create_window(
    start_url: &str,
    client: Option<Client>,
    request_context: Option<RequestContext>,
) -> bool {
    create_window_internal(start_url, client, request_context, false, false)
}

/// Creates a new top-level frameless standalone PWA app window (`--app=<url>`). UI thread.
pub(crate) fn create_app_window(
    app_url: &str,
    client: Option<Client>,
    request_context: Option<RequestContext>,
) -> bool {
    create_window_internal(app_url, client, request_context, false, true)
}

/// Creates a new top-level frameless Private (OTR) CEF Views window. UI thread.
pub(crate) fn create_private_window(
    client: Option<Client>,
    chrome_request_context: Option<RequestContext>,
) -> bool {
    create_window_internal("about:blank", client, chrome_request_context, true, false)
}

fn create_window_internal(
    start_url: &str,
    client: Option<Client>,
    request_context: Option<RequestContext>,
    is_private: bool,
    force_app_window: bool,
) -> bool {
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    if let Some(ref c) = client {
        CLIENT_FACTORY.with(|slot| *slot.borrow_mut() = Some(c.clone()));
    }
    if let Some(ref ctx) = request_context {
        CONTEXT_FACTORY.with(|slot| *slot.borrow_mut() = Some(ctx.clone()));
    }

    let client = client.or_else(|| CLIENT_FACTORY.with(|c| c.borrow().clone()));
    let chrome_ctx = request_context.or_else(|| CONTEXT_FACTORY.with(|c| c.borrow().clone()));

    let content_ctx = if is_private {
        let otr_settings = RequestContextSettings {
            cache_path: CefString::default(),
            persist_session_cookies: 0,
            ..Default::default()
        };
        let Some(otr) = request_context_create_context(Some(&otr_settings), None) else {
            config::host_log("frame: failed to create isolated OTR RequestContext for private window");
            return false;
        };
        Some(otr)
    } else {
        chrome_ctx.clone()
    };

    let cfg = config::try_get();
    let is_app_window = !is_private && force_app_window;
    let loaded_session = if !is_private && !is_app_window {
        cfg.map(|c| frame_session::load(&c.profile_dir))
    } else {
        None
    };
    if let Some(ref s) = loaded_session {
        ensure_bookmarks_loaded(&s.bookmarks);
    }

    let restore_mode = request_context_get_global_context()
        .or_else(|| chrome_ctx.clone())
        .and_then(|ctx| ctx.preference(Some(&CefString::from("session.restore_on_startup"))))
        .filter(|value| value.get_type() == ValueType::INT)
        .map(|value| value.int());

    let restore_tabs = if !is_private
        && !is_app_window
        && cfg.is_some_and(|c| !c.url_given)
        && should_restore_session_tabs(restore_mode)
        && !SESSION_RESTORED_ONCE.swap(true, Ordering::AcqRel)
    {
        loaded_session
            .as_ref()
            .and_then(frame_session::sanitize_restored_session)
    } else {
        None
    };

    let mut initial_win_state = loaded_session
        .as_ref()
        .map(|s| s.window.clone())
        .unwrap_or_default();
    if is_private {
        initial_win_state.dark_theme = true;
        initial_win_state.sidepanel_open = false;
    }
    if is_app_window {
        initial_win_state.sidebar_collapsed = true;
        initial_win_state.sidepanel_open = false;
    }

    let window_id = NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed);
    let private_query = if is_private { "&private=1" } else { "" };
    let app_query = if is_app_window { "&app=1" } else { "" };

    let sidebar_url = format!(
        "{}/frame-shell.html?pane=sidebar&win={window_id}{private_query}{app_query}",
        config::shell_origin()
    );
    let topbar_url = format!(
        "{}/frame-shell.html?pane=topbar&win={window_id}{private_query}{app_query}",
        config::shell_origin()
    );
    let sidepanel_url = if is_private {
        "about:blank#naru-private-hidden-pane".to_string()
    } else {
        format!(
            "{}/sidepanel.html?framed=1&win={window_id}",
            config::shell_origin()
        )
    };

    let use_native = native_chrome::use_native_chrome();
    let sidebar_view = if !use_native && !initial_win_state.sidebar_collapsed {
        let mut sidebar_client = client.clone();
        let mut sidebar_ctx = chrome_ctx.clone();
        let mut sidebar_delegate = NaruPaneBrowserViewDelegate::new(window_id, PaneRole::Sidebar);
        let Some(bv) = browser_view_create(
            sidebar_client.as_mut(),
            Some(&CefString::from(sidebar_url.as_str())),
            Some(&BrowserSettings::default()),
            None,
            sidebar_ctx.as_mut(),
            Some(&mut sidebar_delegate),
        ) else {
            config::host_log("frame: failed to create sidebar BrowserView");
            return false;
        };
        Some(bv)
    } else {
        let _ = sidebar_url;
        None
    };

    let topbar_view = if !use_native {
        let mut topbar_client = client.clone();
        let mut topbar_ctx = chrome_ctx.clone();
        let mut topbar_delegate = NaruPaneBrowserViewDelegate::new(window_id, PaneRole::Topbar);
        let Some(bv) = browser_view_create(
            topbar_client.as_mut(),
            Some(&CefString::from(topbar_url.as_str())),
            Some(&BrowserSettings::default()),
            None,
            topbar_ctx.as_mut(),
            Some(&mut topbar_delegate),
        ) else {
            config::host_log("frame: failed to create topbar BrowserView");
            return false;
        };
        Some(bv)
    } else {
        let _ = topbar_url;
        None
    };

    let sidepanel_view = if !is_private
        && initial_win_state.sidepanel_open
        && crate::app::is_shell_extension_ready()
    {
        let mut sidepanel_client = client.clone();
        let mut sidepanel_ctx = chrome_ctx.clone();
        let mut sidepanel_delegate = NaruPaneBrowserViewDelegate::new(window_id, PaneRole::SidePanel);
        let Some(bv) = browser_view_create(
            sidepanel_client.as_mut(),
            Some(&CefString::from(sidepanel_url.as_str())),
            Some(&BrowserSettings::default()),
            None,
            sidepanel_ctx.as_mut(),
            Some(&mut sidepanel_delegate),
        ) else {
            config::host_log("frame: failed to create sidepanel BrowserView");
            return false;
        };
        Some(bv)
    } else {
        let _ = sidepanel_url;
        None
    };

    let restore_active_idx = restore_tabs
        .as_ref()
        .map(|r| r.active_index.min(restore_tabs.as_ref().map_or(0, |s| s.tabs.len()).saturating_sub(1)))
        .unwrap_or(0);
    let restore_split_idx = restore_tabs
        .as_ref()
        .and_then(|r| r.split_index)
        .filter(|&idx| {
            idx < restore_tabs.as_ref().map_or(0, |s| s.tabs.len()) && idx != restore_active_idx
        });

    struct RestoredTabSpec {
        url: String,
        title: String,
        custom_title: Option<String>,
        pinned: bool,
        group_id: Option<String>,
        restore_sleeping: bool,
    }

    let tab_specs: Vec<RestoredTabSpec> =
        if let Some(ref restored) = restore_tabs {
            restored
                .tabs
                .iter()
                .enumerate()
                .map(|(idx, t)| {
                    let restore_sleeping = !is_app_window
                        && !t.pinned
                        && idx != restore_active_idx
                        && restore_split_idx != Some(idx)
                        && !naru_browser::tab_sleep::is_internal_or_non_sleepable_url(&t.url);
                    RestoredTabSpec {
                        url: t.url.clone(),
                        title: t.title.clone(),
                        custom_title: t.custom_title.clone(),
                        pinned: t.pinned,
                        group_id: t.group_id.clone(),
                        restore_sleeping,
                    }
                })
                .collect()
        } else if is_private {
            let resolved = resolve_initial_url_for_mode(start_url, true);
            let title = if resolved == "about:blank" {
                "비공개 새 탭".to_string()
            } else {
                initial_title_for_url(&resolved)
            };
            vec![RestoredTabSpec {
                url: resolved,
                title,
                custom_title: None,
                pinned: false,
                group_id: None,
                restore_sleeping: false,
            }]
        } else {
            let resolved = resolve_initial_url_for_mode(start_url, false);
            let title = initial_title_for_url(&resolved);
            vec![RestoredTabSpec {
                url: resolved,
                title,
                custom_title: None,
                pinned: false,
                group_id: None,
                restore_sleeping: false,
            }]
        };

    let now_ms = unix_ms_now();
    let mut built_tabs = Vec::with_capacity(tab_specs.len());
    for RestoredTabSpec {
        url,
        title,
        custom_title,
        pinned,
        group_id,
        restore_sleeping,
    } in tab_specs {
        let tab_id = NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed);
        let (view, sleeping, sleeping_url, deferred_extension_url, loading) = if restore_sleeping {
            // Defer BrowserView/renderer allocation until the sleeping tab is actually woken.
            (None, true, Some(url.clone()), None, false)
        } else if use_native && !is_app_window && config::is_new_tab_url(&url) {
            // Zero-Renderer Start Tab: rendered natively inside `content_deck`.
            (None, false, None, None, false)
        } else {
            let (load_url, deferred) =
                resolve_browser_view_load_url(&url, crate::app::is_shell_extension_ready());
            let mut t_client = client.clone();
            let mut t_ctx = content_ctx.clone();
            let mut t_delegate = NaruPaneBrowserViewDelegate::new(window_id, PaneRole::Tab(tab_id));
            let Some(view) = browser_view_create(
                t_client.as_mut(),
                Some(&CefString::from(load_url)),
                Some(&BrowserSettings::default()),
                None,
                t_ctx.as_mut(),
                Some(&mut t_delegate),
            ) else {
                config::host_log("frame: failed to create tab BrowserView");
                return false;
            };
            (
                Some(view),
                false,
                None,
                deferred.then(|| url.clone()),
                true,
            )
        };
        built_tabs.push(FrameTab {
            id: tab_id,
            browser_id: None,
            view,
            url,
            title,
            custom_title,
            favicon_url: None,
            pending_favicon_url: None,
            loading,
            can_go_back: false,
            can_go_forward: false,
            pinned,
            muted: false,
            audible: false,
            zoom_levels: None,
            in_split_deck: false,
            group_id,
            sleeping,
            sleeping_url,
            deferred_extension_url,
            agent_marker: None,
            agent_popup_opener: None,
            last_active_ms: now_ms,
            pending_sleep_blank_navs: 0,
        });
    }

    let tab_groups = restore_tabs
        .as_ref()
        .map(|r| r.tab_groups.clone())
        .unwrap_or_default();

    let Some(first_tab_id) = built_tabs.first().map(|t| t.id) else {
        return false;
    };
    let (active_tab_id, split_tab_id) = if let Some(ref restored) = restore_tabs {
        let act = built_tabs
            .get(restored.active_index)
            .map(|t| t.id)
            .unwrap_or(first_tab_id);
        let spl = restored
            .split_index
            .and_then(|idx| built_tabs.get(idx))
            .map(|t| t.id)
            .filter(|&id| id != act);
        (act, spl)
    } else {
        (first_tab_id, None)
    };

    let Some(content_deck) = panel_create(None) else {
        config::host_log("frame: failed to create content deck Panel");
        return false;
    };
    let Some(split_deck) = panel_create(None) else {
        config::host_log("frame: failed to create split deck Panel");
        return false;
    };

    let cli_startup = window_id == FIRST_WINDOW_ID && std::env::args_os().any(|arg| arg == "--naru-cli-wake");
    let mut win_delegate = NaruFrameWindowDelegate::new(
        window_id,
        Rc::new(Cell::new(ProfileActivation::for_window(is_private, is_app_window, cli_startup))),
        Rc::new(RefCell::new(Some(WindowBuildPayload {
            is_private,
            is_app_window,
            initial_state: initial_win_state,
            sidebar_view,
            topbar_view,
            content_deck,
            split_deck,
            sidepanel_view,
            tabs: built_tabs,
            tab_groups,
            active_tab_id,
            split_tab_id,
            client,
            chrome_request_context: chrome_ctx,
            content_request_context: content_ctx,
        }))),
    );
    let created = window_create_top_level(Some(&mut win_delegate)).is_some();
    if created {
        config::host_log(&format!(
            "frame: created CEF Views frameless window id={window_id} tab={first_tab_id} private={is_private}"
        ));
    } else {
        config::host_log("frame: window_create_top_level returned None");
    }
    created
}

struct WindowBuildPayload {
    is_private: bool,
    is_app_window: bool,
    initial_state: frame_session::SavedWindowState,
    sidebar_view: Option<BrowserView>,
    topbar_view: Option<BrowserView>,
    content_deck: Panel,
    split_deck: Panel,
    sidepanel_view: Option<BrowserView>,
    tabs: Vec<FrameTab>,
    tab_groups: Vec<frame_session::SavedTabGroup>,
    active_tab_id: i32,
    split_tab_id: Option<i32>,
    client: Option<Client>,
    chrome_request_context: Option<RequestContext>,
    content_request_context: Option<RequestContext>,
}

fn load_window_icon() -> Option<Image> {
    let icon_path = config::get()
        .shell_extension_dir
        .join("notification-icon.png");
    let png = std::fs::read(&icon_path).ok()?;
    let image = image_create()?;
    if image.add_png(1.0, Some(&png)) == 1 {
        Some(image)
    } else {
        None
    }
}

fn box_layout_settings(
    horizontal: bool,
    insets: Insets,
    between: i32,
) -> BoxLayoutSettings {
    BoxLayoutSettings {
        horizontal: if horizontal { 1 } else { 0 },
        inside_border_horizontal_spacing: 0,
        inside_border_vertical_spacing: 0,
        inside_border_insets: insets,
        between_child_spacing: between,
        main_axis_alignment: AxisAlignment::START,
        cross_axis_alignment: AxisAlignment::STRETCH,
        minimum_cross_axis_size: 0,
        default_flex: 0,
        ..BoxLayoutSettings::default()
    }
}

fn default_drag_regions(
    win_width: i32,
    sidebar_collapsed: bool,
    sidebar_width: i32,
) -> Vec<DraggableRegion> {
    let left = if sidebar_collapsed {
        128
    } else {
        frame_session::clamp_sidebar_width(sidebar_width) + 116
    };
    let right_reserved = 420;
    let width = (win_width - left - right_reserved).max(0);
    if width <= 20 {
        return Vec::new();
    }
    vec![DraggableRegion {
        bounds: Rect {
            x: left,
            y: 0,
            width,
            height: TOPBAR_HEIGHT_DIP,
        },
        draggable: 1,
    }]
}

fn dpi_to_scale_milli(dpi: u32) -> Option<u32> {
    if dpi == 0 {
        None
    } else {
        Some((dpi.saturating_mul(1000).saturating_add(48)) / 96)
    }
}

fn query_window_scale_milli(window: &Window) -> u32 {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn GetDpiForWindow(hwnd: *mut std::ffi::c_void) -> u32;
        }
        let hwnd = window.window_handle().0 as *mut std::ffi::c_void;
        if !hwnd.is_null() {
            // SAFETY: Win32 GetDpiForWindow safely returns 0 for invalid handles.
            let dpi = unsafe { GetDpiForWindow(hwnd) };
            if let Some(scale) = dpi_to_scale_milli(dpi) {
                return scale;
            }
        }
    }
    window
        .display()
        .map(|d| (d.device_scale_factor() * 1000.0).round() as u32)
        .unwrap_or(1000)
}

fn drag_regions_eq(a: &[DraggableRegion], b: &[DraggableRegion]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(lhs, rhs)| {
            lhs.bounds.x == rhs.bounds.x
                && lhs.bounds.y == rhs.bounds.y
                && lhs.bounds.width == rhs.bounds.width
                && lhs.bounds.height == rhs.bounds.height
                && lhs.draggable == rhs.draggable
        })
}

fn push_drag_regions_if_changed(
    fw: &mut FrameWindow,
    regions: Vec<DraggableRegion>,
    calls: &mut Vec<DeferredUiCall>,
) {
    if drag_regions_eq(&fw.applied_drag_regions, &regions) {
        return;
    }
    fw.applied_drag_regions = regions.clone();
    calls.push(DeferredUiCall::SetDragRegions(fw.window.clone(), regions));
}

fn apply_frame_colors(
    window: &Window,
    content_deck: &Panel,
    split_deck: &Panel,
    splitter_outers: &[&Panel],
    splitter_lines: &[&Panel],
    is_private: bool,
    dark_theme: bool,
) {
    let (bg, sep) = if is_private {
        (FRAME_BG_PRIVATE, SPLITTER_BG_PRIVATE)
    } else if dark_theme {
        (FRAME_BG_DARK, SPLITTER_BG_DARK)
    } else {
        (FRAME_BG_LIGHT, SPLITTER_BG_LIGHT)
    };
    window.set_background_color(bg);
    content_deck.set_background_color(bg);
    split_deck.set_background_color(bg);
    for outer in splitter_outers {
        View::from(*outer).set_background_color(bg);
    }
    for line in splitter_lines {
        View::from(*line).set_background_color(sep);
    }
}

/// Maps normalized `KeyboardEvent.code` strings used in `ShortcutStore` into Windows virtual key codes.
pub(crate) fn key_chord_to_cef_vk(code: &str) -> Option<i32> {
    let upper = code.trim().to_ascii_uppercase();
    if let Some(ch) = upper.strip_prefix("KEY") {
        if ch.len() == 1 {
            let byte = ch.as_bytes()[0];
            if byte.is_ascii_uppercase() {
                return Some(i32::from(byte));
            }
        }
    }
    if let Some(digit) = upper.strip_prefix("DIGIT") {
        if digit.len() == 1 {
            let byte = digit.as_bytes()[0];
            if byte.is_ascii_digit() {
                return Some(i32::from(byte));
            }
        }
    }
    if let Some(fnum) = upper.strip_prefix('F') {
        if let Ok(n) = fnum.parse::<i32>() {
            if (1..=12).contains(&n) {
                return Some(VK_F1 + n - 1);
            }
        }
    }
    match upper.as_str() {
        "TAB" => Some(VK_TAB),
        "ESCAPE" | "ESC" => Some(VK_ESCAPE),
        "ARROWLEFT" => Some(VK_LEFT),
        "ARROWUP" => Some(VK_UP),
        "ARROWRIGHT" => Some(VK_RIGHT),
        "ARROWDOWN" => Some(VK_DOWN),
        "HOME" => Some(VK_HOME),
        "END" => Some(VK_END),
        "PAGEUP" => Some(VK_PRIOR),
        "PAGEDOWN" => Some(VK_NEXT),
        "SPACE" => Some(VK_SPACE),
        "ENTER" => Some(VK_RETURN),
        "BACKSPACE" => Some(VK_BACK),
        "DELETE" | "DEL" => Some(VK_DELETE),
        "SEMICOLON" => Some(VK_OEM_1),
        "SLASH" => Some(VK_OEM_2),
        "COMMA" => Some(VK_OEM_COMMA),
        "PERIOD" => Some(VK_OEM_PERIOD),
        "MINUS" => Some(VK_OEM_MINUS),
        "EQUAL" => Some(VK_OEM_PLUS),
        "BRACKETLEFT" => Some(VK_OEM_4),
        "BACKSLASH" => Some(VK_OEM_5),
        "BRACKETRIGHT" => Some(VK_OEM_6),
        "QUOTE" => Some(VK_OEM_7),
        _ => None,
    }
}

fn load_effective_bindings() -> BTreeMap<ShortcutCommand, Option<KeyChord>> {
    let Some(cfg) = config::try_get() else {
        return shortcut_store::default_bindings();
    };
    let naru_dir = cfg.profile_dir.join("naru");
    match ShortcutStore::load(&naru_dir) {
        Ok(store) => store.bindings().clone(),
        Err(_) => shortcut_store::default_bindings(),
    }
}

fn set_chord_accelerator(window: &Window, accel_id: i32, chord: Option<&KeyChord>) {
    let Some(chord) = chord else {
        return;
    };
    // Plain unmodified Escape must pass through to web pages and dialogs untouched.
    if accel_id == ACCEL_DISMISS_OVERLAY
        && !chord.modifiers.ctrl
        && !chord.modifiers.alt
        && !chord.modifiers.shift
        && chord.code.eq_ignore_ascii_case("Escape")
    {
        return;
    }
    let Some(vk) = key_chord_to_cef_vk(&chord.code) else {
        return;
    };
    window.set_accelerator(
        accel_id,
        vk,
        i32::from(chord.modifiers.shift),
        i32::from(chord.modifiers.ctrl),
        i32::from(chord.modifiers.alt),
        1,
    );
}

fn register_accelerators(window_id: i32, window: &Window, normal: bool) {
    EXT_ACCEL_MAP.with(|map| map.borrow_mut().remove(&window_id));
    // While Settings is recording a new shortcut chord, omit global accelerators so keydown reaches Settings.
    if SHORTCUT_RECORDING_BROWSER.load(Ordering::Acquire) != 0 {
        return;
    }

    let bindings = load_effective_bindings();
    let get = |cmd: ShortcutCommand| bindings.get(&cmd).and_then(|c| c.as_ref());

    set_chord_accelerator(window, ACCEL_NEW_TAB, get(ShortcutCommand::NewTab));
    set_chord_accelerator(window, ACCEL_CLOSE_TAB, get(ShortcutCommand::CloseTab));
    set_chord_accelerator(window, ACCEL_REOPEN_TAB, get(ShortcutCommand::RestoreClosedTab));
    set_chord_accelerator(window, ACCEL_FOCUS_OMNIBOX, get(ShortcutCommand::FocusAddressBar));
    set_chord_accelerator(window, ACCEL_RELOAD, get(ShortcutCommand::ReloadPage));
    set_chord_accelerator(window, ACCEL_BACK, get(ShortcutCommand::NavigateBack));
    set_chord_accelerator(window, ACCEL_FORWARD, get(ShortcutCommand::NavigateForward));
    set_chord_accelerator(window, ACCEL_FIND, get(ShortcutCommand::FindInPage));
    set_chord_accelerator(window, ACCEL_FIND_NEXT, get(ShortcutCommand::FindNext));
    set_chord_accelerator(window, ACCEL_FIND_PREV, get(ShortcutCommand::FindPrevious));
    set_chord_accelerator(window, ACCEL_DISMISS_OVERLAY, get(ShortcutCommand::DismissOverlay));
    set_chord_accelerator(window, ACCEL_TOGGLE_SIDEPANEL, get(ShortcutCommand::ToggleSidePanel));
    set_chord_accelerator(window, ACCEL_DEVICE_SEARCH, get(ShortcutCommand::OpenDeviceSearch));
    if profile_controls().mini_popup_enabled {
        set_chord_accelerator(window, ACCEL_OPEN_MINI_POPUP, get(ShortcutCommand::OpenMiniPopup));
    }
    set_chord_accelerator(window, ACCEL_SWITCH_PREV_TAB, get(ShortcutCommand::SwitchPreviousTab));
    set_chord_accelerator(window, ACCEL_SWITCH_SPLIT_PANE, get(ShortcutCommand::SwitchSplitPane));
    set_chord_accelerator(window, ACCEL_NEW_PRIVATE_WINDOW, get(ShortcutCommand::OpenInPrivateWindow));

    // Fixed structural chrome accelerators (reserved in api.rs conflict validator):
    window.set_accelerator(ACCEL_NEXT_TAB, VK_TAB, 0, 1, 0, 1);
    window.set_accelerator(ACCEL_PREV_TAB, VK_TAB, 1, 1, 0, 1);
    window.set_accelerator(ACCEL_COMMAND_BAR, 'K' as i32, 0, 1, 0, 1);
    window.set_accelerator(ACCEL_RELOAD_F5, VK_F5, 0, 0, 0, 0);
    window.set_accelerator(ACCEL_TOGGLE_SIDEBAR, 'B' as i32, 0, 1, 0, 1);
    window.set_accelerator(ACCEL_TOGGLE_SIDEBAR_BS, VK_OEM_5, 0, 1, 0, 1);
    window.set_accelerator(ACCEL_TOGGLE_SPLIT, 'S' as i32, 1, 1, 0, 1);
    window.set_accelerator(ACCEL_FULLSCREEN, VK_F11, 0, 0, 0, 1);
    window.set_accelerator(ACCEL_NEW_WINDOW, 'N' as i32, 0, 1, 0, 1);
    window.set_accelerator(ACCEL_PRINT, 'P' as i32, 0, 1, 0, 1);
    window.set_accelerator(ACCEL_ZOOM_IN, VK_OEM_PLUS, 0, 1, 0, 1);
    window.set_accelerator(ACCEL_ZOOM_IN_NUM, VK_ADD, 0, 1, 0, 1);
    window.set_accelerator(ACCEL_ZOOM_OUT, VK_OEM_MINUS, 0, 1, 0, 1);
    window.set_accelerator(ACCEL_ZOOM_OUT_NUM, VK_SUBTRACT, 0, 1, 0, 1);
    window.set_accelerator(ACCEL_ZOOM_RESET, '0' as i32, 0, 1, 0, 1);
    window.set_accelerator(ACCEL_ZOOM_RESET_NUM, VK_NUMPAD0, 0, 1, 0, 1);

    if cfg!(debug_assertions) {
        window.set_accelerator(ACCEL_DEVTOOLS, VK_F12, 0, 0, 0, 1);
    }
    for offset in 0..9 {
        window.set_accelerator(ACCEL_TAB_1 + offset, ('1' as i32) + offset, 0, 1, 0, 1);
    }

    let Some(cfg) = config::try_get().filter(|_| normal) else {
        return;
    };
    let mut used: Vec<KeyChord> = bindings.into_values().flatten().collect();
    used.extend(
        crate::api::extension_reserved_chords_for_profile(ShortcutCommand::OpenMiniPopup, None)
            .into_iter().map(|(_, _, chord)| chord),
    );
    used.extend(
        naru_browser::browser_extensions::enabled_extension_shortcuts(&cfg.profile_dir)
            .into_iter()
            .filter(|(_, command, _)| command != "_execute_action")
            .filter_map(|(_, _, shortcut)| crate::api::parse_extension_shortcut_chord(&shortcut)),
    );
    let mut actions = BTreeMap::new();
    for extension in naru_browser::browser_extensions::enabled_extensions(&cfg.profile_dir) {
        if extension.popup_url.is_none() {
            continue;
        }
        let Some(chord) = crate::api::parse_extension_shortcut_chord(&extension.shortcut) else {
            continue;
        };
        if shortcut_store::is_reserved_system_chord(&chord)
            || used.iter().any(|existing| same_accelerator_chord(existing, &chord))
        {
            continue;
        }
        let id = ACCEL_EXT_BASE + actions.len() as i32;
        if id > ACCEL_EXT_LAST {
            break;
        }
        set_chord_accelerator(window, id, Some(&chord));
        used.push(chord);
        actions.insert(id, extension.id);
    }
    EXT_ACCEL_MAP.with(|map| map.borrow_mut().insert(window_id, actions));
}

pub(crate) fn same_accelerator_chord(left: &KeyChord, right: &KeyChord) -> bool {
    left.modifiers == right.modifiers
        && key_chord_to_cef_vk(&left.code)
            .is_some_and(|vk| key_chord_to_cef_vk(&right.code) == Some(vk))
}

/// Reloads CEF Window keyboard accelerators from `<profile>/naru/shortcuts.json`.
pub(crate) fn reload_shortcuts() {
    if !enabled() || shared_lock().windows.is_empty() {
        return;
    }
    let _ = ui_thread::post(|| {
        let windows = WINDOWS.with(|map| {
            let Ok(map) = map.try_borrow() else {
                return Vec::new();
            };
            map.iter().map(|(&id, fw)| {
                (id, fw.window.clone(), !fw.closing && !fw.is_private && !fw.is_app_window)
            }).collect()
        });
        for (id, win, normal) in windows {
            win.remove_all_accelerators();
            register_accelerators(id, &win, normal);
        }
    });
}

/// Enables/disables temporary accelerator suppression scoped to the recording Settings browser ID.
pub(crate) fn set_shortcut_recording_for_browser(browser_id: Option<i32>, active: bool) {
    if active {
        let target = browser_id.filter(|&id| id > 0).unwrap_or(-1);
        let prev = SHORTCUT_RECORDING_BROWSER.swap(target, Ordering::AcqRel);
        if prev == 0 {
            reload_shortcuts();
        }
    } else {
        let cur = SHORTCUT_RECORDING_BROWSER.load(Ordering::Acquire);
        if cur != 0
            && (browser_id.is_none() || cur == browser_id.unwrap_or(0) || cur < 0)
            && SHORTCUT_RECORDING_BROWSER
                .compare_exchange(cur, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            reload_shortcuts();
        }
    }
}

fn clamp_bounds_against_work_area(x: i32, y: i32, width: i32, height: i32, work: Rect) -> Rect {
    let w = width.clamp(720, work.width.max(720));
    let h = height.clamp(520, work.height.max(520));
    let max_x = work.x.saturating_add(work.width.saturating_sub(w));
    let max_y = work.y.saturating_add(work.height.saturating_sub(h));
    Rect {
        x: x.clamp(work.x, max_x.max(work.x)),
        y: y.clamp(work.y, max_y.max(work.y)),
        width: w,
        height: h,
    }
}

fn build_session_snapshot(fw: &FrameWindow) -> Option<(PathBuf, frame_session::FrameSession)> {
    if fw.is_private || fw.is_app_window {
        return None;
    }
    let cfg = config::try_get()?;
    let bounds = fw.window.bounds();
    let persistable: Vec<(&FrameTab, &str)> = fw
        .tabs
        .iter()
        .filter_map(|t| {
            let effective = if t.sleeping {
                t.sleeping_url.as_deref().unwrap_or(&t.url)
            } else {
                &t.url
            };
            frame_session::is_allowed_session_url(effective).then_some((t, effective))
        })
        .collect();
    let active_index = fw
        .active_tab_id
        .and_then(|id| persistable.iter().position(|(t, _)| t.id == id))
        .unwrap_or(0);
    let split_index = fw
        .split_tab_id
        .and_then(|id| persistable.iter().position(|(t, _)| t.id == id))
        .filter(|&idx| idx != active_index);
    let bookmarks = shared_lock().bookmarks.clone();
    let saved_tabs: Vec<frame_session::SavedTab> = persistable
        .into_iter()
        .map(|(t, effective)| frame_session::SavedTab {
            url: effective.to_string(),
            title: t.title.clone(),
            custom_title: t.custom_title.clone(),
            pinned: t.pinned,
            group_id: t.group_id.clone(),
            sleeping: t.sleeping,
        })
        .collect();
    let session = frame_session::FrameSession {
        version: frame_session::SESSION_VERSION,
        window: frame_session::SavedWindowState {
            x: Some(bounds.x),
            y: Some(bounds.y),
            width: bounds.width.max(720),
            height: bounds.height.max(520),
            maximized: fw.maximized,
            sidebar_collapsed: fw.sidebar_collapsed,
            sidepanel_open: fw.sidepanel_open,
            dark_theme: fw.dark_theme,
            bookmarks_bar_visible: fw.bookmarks_bar_visible,
            sidebar_width: fw.sidebar_width,
            sidepanel_width: fw.sidepanel_width,
            split_ratio: fw.split_ratio,
        },
        active_index,
        split_index,
        tabs: saved_tabs,
        tab_groups: fw.tab_groups.clone(),
        bookmarks,
    };
    Some((cfg.profile_dir.clone(), session))
}

fn schedule_debounced_session_persist_timer(window_id: i32) {
    let should_post = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return false;
        };
        let Some(fw) = map.get_mut(&window_id) else {
            return false;
        };
        if fw.closing || fw.is_private || fw.is_app_window || fw.session_persist_scheduled {
            return false;
        }
        fw.session_persist_scheduled = true;
        true
    });
    if should_post {
        ui_thread::post_delayed(SESSION_PERSIST_DEBOUNCE_MS, move || {
            flush_debounced_session_persist(window_id);
        });
    }
}

fn flush_debounced_session_persist(window_id: i32) {
    let next_delay = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return Some(SESSION_PERSIST_DEBOUNCE_MS);
        };
        let fw = map.get_mut(&window_id)?;
        if fw.closing || fw.is_private || fw.is_app_window {
            fw.session_persist_scheduled = false;
            fw.last_session_dirty_at = None;
            return None;
        }
        match evaluate_bounds_persist(
            fw.last_session_dirty_at,
            fw.last_persisted_at,
            Instant::now(),
            SESSION_PERSIST_DEBOUNCE,
        ) {
            BoundsPersistDecision::Skip => {
                fw.session_persist_scheduled = false;
                fw.last_session_dirty_at = None;
                None
            }
            BoundsPersistDecision::RescheduleMs(delay_ms) => {
                fw.session_persist_scheduled = true;
                Some(delay_ms)
            }
            BoundsPersistDecision::FlushNow => {
                fw.session_persist_scheduled = false;
                fw.last_session_dirty_at = None;
                persist_window_session(fw, true, false);
                None
            }
        }
    });
    if let Some(delay_ms) = next_delay {
        ui_thread::post_delayed(delay_ms, move || {
            flush_debounced_session_persist(window_id);
        });
    }
}

fn revert_failed_tab_wake(window_id: i32, tab_id: i32, fallback_url: &str) {
    WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return;
        };
        let Some(fw) = map.get_mut(&window_id).filter(|w| !w.closing) else {
            return;
        };
        if let Some(tab) = fw.tabs.iter_mut().find(|t| t.id == tab_id && t.view.is_none()) {
            tab.sleeping = true;
            tab.sleeping_url = Some(fallback_url.to_string());
            tab.loading = false;
            publish_window_snapshot(fw);
        }
    });
}

fn ensure_sidebar_view_mounted(window_id: i32) {
    let params = WINDOWS.with(|map| {
        let Ok(map) = map.try_borrow() else {
            return None;
        };
        let fw = map.get(&window_id)?;
        if fw.closing || fw.has_native_chrome || fw.sidebar_collapsed || fw.sidebar_view.is_some() {
            return None;
        }
        Some((
            fw.is_private,
            fw.is_app_window,
            fw.client.clone(),
            fw.chrome_request_context.clone(),
        ))
    });
    let Some((is_private, is_app_window, mut client, mut ctx)) = params else {
        return;
    };
    let private_query = if is_private { "&private=1" } else { "" };
    let app_query = if is_app_window { "&app=1" } else { "" };
    let url = format!(
        "{}/frame-shell.html?pane=sidebar&win={window_id}{private_query}{app_query}",
        config::shell_origin()
    );
    let mut delegate = NaruPaneBrowserViewDelegate::new(window_id, PaneRole::Sidebar);
    let Some(bv) = browser_view_create(
        client.as_mut(),
        Some(&CefString::from(url.as_str())),
        Some(&BrowserSettings::default()),
        None,
        ctx.as_mut(),
        Some(&mut delegate),
    ) else {
        config::host_log("frame: failed to lazily create sidebar BrowserView");
        return;
    };

    let mut abort_host = None;
    let calls = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(fw) = map.get_mut(&window_id) else {
            abort_host = bv.browser().and_then(|b| b.host());
            return Vec::new();
        };
        if fw.closing || fw.has_native_chrome || fw.sidebar_collapsed || fw.sidebar_view.is_some() {
            abort_host = bv.browser().and_then(|b| b.host());
            return Vec::new();
        }
        fw.sidebar_view = Some(bv.clone());
        fw.sidebar_collapsed_at_ms = None;
        let mut calls = vec![DeferredUiCall::AddChild {
            parent: fw.sidebar_slot.clone(),
            view: View::from(&bv),
            visible: Some(true),
        }];
        collect_relayout_chrome(fw, &mut calls);
        publish_window_snapshot(fw);
        calls
    });
    if let Some(host) = abort_host {
        exec_ui_calls(vec![DeferredUiCall::CloseBrowsersForce(vec![host])]);
        return;
    }
    if !calls.is_empty() {
        exec_ui_calls(calls);
    }
    backfill_window_browser_ids(window_id);
}

fn resolve_browser_view_load_url(url: &str, shell_ready: bool) -> (&str, bool) {
    if !shell_ready && url.starts_with(config::shell_origin().as_str()) {
        ("about:blank", true)
    } else {
        (url, false)
    }
}

pub(crate) fn on_shell_extension_ready() {
    const MAX_EXTENSION_READY_RETRIES: u8 = 20;
    thread_local! {
        static SHELL_READY_RETRIES: Cell<u8> = const { Cell::new(0) };
    }
    let mut needs_retry = false;
    let calls = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let mut calls = Vec::new();
        for (&window_id, fw) in map.iter_mut() {
            if fw.closing {
                continue;
            }
            if !fw.is_private && fw.sidepanel_open && fw.sidepanel_view.is_none() {
                let prompt = std::mem::take(&mut fw.sidepanel_pending_prompt);
                calls.push(DeferredUiCall::EnsureSidepanelView {
                    window_id,
                    notify_selection_prompt: prompt,
                });
            }
            for tab in &mut fw.tabs {
                if tab.sleeping {
                    continue;
                }
                if tab.deferred_extension_url.is_some() {
                    if let Some(frame) = tab.browser().and_then(|b| b.main_frame()) {
                        if let Some(url) = tab.deferred_extension_url.take() {
                            calls.push(DeferredUiCall::LoadUrl { frame, url });
                        }
                    } else {
                        needs_retry = true;
                    }
                }
            }
        }
        calls
    });
    if !calls.is_empty() {
        exec_ui_calls(calls);
    }
    if needs_retry {
        let should_schedule = SHELL_READY_RETRIES.with(|r| {
            let cur = r.get();
            if cur < MAX_EXTENSION_READY_RETRIES {
                r.set(cur + 1);
                true
            } else {
                false
            }
        });
        if should_schedule {
            ui_thread::post_delayed(50, on_shell_extension_ready);
        }
    } else {
        SHELL_READY_RETRIES.with(|r| r.set(0));
    }
}

fn ensure_sidepanel_view_mounted(window_id: i32, notify_selection_prompt: bool) {
    if !crate::app::is_shell_extension_ready() {
        let _ = WINDOWS.with(|map| {
            let Ok(mut map) = map.try_borrow_mut() else {
                return false;
            };
            if let Some(fw) = map.get_mut(&window_id).filter(|w| !w.closing) {
                if notify_selection_prompt {
                    fw.sidepanel_pending_prompt = true;
                }
            }
            true
        });
        return;
    }
    let params = WINDOWS.with(|map| {
        let Ok(map) = map.try_borrow() else {
            return None;
        };
        let fw = map.get(&window_id)?;
        if fw.closing || fw.is_private || fw.is_app_window || !fw.sidepanel_open {
            return None;
        }
        if let Some(ref existing) = fw.sidepanel_view {
            return Some((
                Some(existing.clone()),
                fw.client.clone(),
                fw.chrome_request_context.clone(),
            ));
        }
        Some((
            None,
            fw.client.clone(),
            fw.chrome_request_context.clone(),
        ))
    });
    let Some((existing, mut client, mut ctx)) = params else {
        return;
    };
    if let Some(bv) = existing {
        if notify_selection_prompt {
            exec_ui_calls(vec![DeferredUiCall::NotifySelectionPrompt(bv)]);
        }
        return;
    }

    let url = format!(
        "{}/sidepanel.html?framed=1&win={window_id}",
        config::shell_origin()
    );
    let mut delegate = NaruPaneBrowserViewDelegate::new(window_id, PaneRole::SidePanel);
    let Some(bv) = browser_view_create(
        client.as_mut(),
        Some(&CefString::from(url.as_str())),
        Some(&BrowserSettings::default()),
        None,
        ctx.as_mut(),
        Some(&mut delegate),
    ) else {
        config::host_log("frame: failed to lazily create sidepanel BrowserView");
        return;
    };

    let mut abort_host = None;
    let calls = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(fw) = map.get_mut(&window_id) else {
            abort_host = bv.browser().and_then(|b| b.host());
            return Vec::new();
        };
        if fw.closing || fw.is_private || !fw.sidepanel_open || fw.sidepanel_view.is_some() {
            abort_host = bv.browser().and_then(|b| b.host());
            return Vec::new();
        }
        fw.sidepanel_view = Some(bv.clone());
        fw.sidepanel_closed_at_ms = None;
        let mut calls = vec![DeferredUiCall::AddChild {
            parent: fw.sidepanel_slot.clone(),
            view: View::from(&bv),
            visible: Some(true),
        }];
        collect_relayout_chrome(fw, &mut calls);
        if notify_selection_prompt {
            calls.push(DeferredUiCall::NotifySelectionPrompt(bv.clone()));
        }
        publish_window_snapshot(fw);
        calls
    });
    if let Some(host) = abort_host {
        exec_ui_calls(vec![DeferredUiCall::CloseBrowsersForce(vec![host])]);
        return;
    }
    if !calls.is_empty() {
        exec_ui_calls(calls);
    }
    backfill_window_browser_ids(window_id);
}

fn unload_idle_chrome_pane(
    slot: &Panel,
    view_slot: &mut Option<BrowserView>,
    calls: &mut Vec<DeferredUiCall>,
) -> bool {
    let Some(old_view) = view_slot.take() else {
        return false;
    };
    calls.push(DeferredUiCall::DetachView {
        view: View::from(&old_view),
        from: slot.clone(),
    });
    if let Some(browser) = old_view.browser() {
        mark_browser_closing(browser.identifier());
        if let Some(host) = browser.host() {
            if host.has_dev_tools() != 0 {
                calls.push(DeferredUiCall::CloseDevTools(host.clone()));
            }
            calls.push(DeferredUiCall::CloseBrowsersForce(vec![host]));
        }
    }
    true
}

fn should_unload_idle_pane(
    is_closed: bool,
    has_view: bool,
    closed_at_ms: Option<u64>,
    now_ms: u64,
    force_closed: bool,
) -> bool {
    if !is_closed || !has_view {
        return false;
    }
    force_closed || now_ms.saturating_sub(closed_at_ms.unwrap_or(0)) >= IDLE_CHROME_UNLOAD_MS
}

fn reclaim_idle_chrome_panes(
    fw: &mut FrameWindow,
    now_ms: u64,
    force_closed: bool,
    calls: &mut Vec<DeferredUiCall>,
) -> bool {
    let mut reclaimed = false;
    if should_unload_idle_pane(
        fw.sidebar_collapsed,
        fw.sidebar_view.is_some(),
        fw.sidebar_collapsed_at_ms,
        now_ms,
        force_closed,
    ) {
        reclaimed |= unload_idle_chrome_pane(&fw.sidebar_slot, &mut fw.sidebar_view, calls);
    }
    if should_unload_idle_pane(
        !fw.sidepanel_open,
        fw.sidepanel_view.is_some(),
        fw.sidepanel_closed_at_ms,
        now_ms,
        force_closed,
    ) {
        reclaimed |= unload_idle_chrome_pane(&fw.sidepanel_slot, &mut fw.sidepanel_view, calls);
    }
    reclaimed
}

#[cfg(windows)]
fn collect_pid_tree_memory_usage() -> (usize, u64, u64, Option<u64>) {
    use std::ffi::c_void;

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const INVALID_HANDLE: *mut c_void = -1isize as *mut c_void;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[derive(Default)]
    #[repr(C)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }

    // PROCESS_MEMORY_COUNTERS_EX2 has an EX prefix. Older Windows builds may
    // reject the larger buffer or write only the prefix, so detect both cases.
    #[repr(C)]
    struct ProcessMemoryCountersEx2 {
        base: ProcessMemoryCountersEx,
        private_working_set_size: usize,
        shared_commit_usage: u64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
        fn Process32FirstW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> *mut c_void;
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            ppsmem_counters: *mut ProcessMemoryCountersEx2,
            cb: u32,
        ) -> i32;
    }

    let root_pid = unsafe { GetCurrentProcessId() };
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    let mut pairs: Vec<(u32, u32)> = Vec::new();
    if !snap.is_null() && snap != INVALID_HANDLE {
        let mut entry = ProcessEntry32W {
            dw_size: std::mem::size_of::<ProcessEntry32W>() as u32,
            cnt_usage: 0,
            th32_process_id: 0,
            th32_default_heap_id: 0,
            th32_module_id: 0,
            cnt_threads: 0,
            th32_parent_process_id: 0,
            pc_pri_class_base: 0,
            dw_flags: 0,
            sz_exe_file: [0; 260],
        };
        if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
            loop {
                pairs.push((entry.th32_process_id, entry.th32_parent_process_id));
                if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                    break;
                }
            }
        }
        unsafe {
            CloseHandle(snap);
        }
    }

    let mut pids = HashSet::new();
    pids.insert(root_pid);
    loop {
        let before = pids.len();
        for &(pid, ppid) in &pairs {
            if pids.contains(&ppid) {
                pids.insert(pid);
            }
        }
        if pids.len() == before {
            break;
        }
    }

    let mut proc_count = 0usize;
    let mut total_ws = 0u64;
    let mut total_private = 0u64;
    let mut private_ws = Some(0u64);
    for pid in pids {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            continue;
        }
        let mut pmc = ProcessMemoryCountersEx2 {
            base: ProcessMemoryCountersEx {
                cb: std::mem::size_of::<ProcessMemoryCountersEx2>() as u32,
                ..Default::default()
            },
            private_working_set_size: usize::MAX,
            shared_commit_usage: 0,
        };
        let mut ok = unsafe { K32GetProcessMemoryInfo(handle, &mut pmc, pmc.base.cb) };
        if ok == 0 {
            pmc.base.cb = std::mem::size_of::<ProcessMemoryCountersEx>() as u32;
            ok = unsafe { K32GetProcessMemoryInfo(handle, &mut pmc, pmc.base.cb) };
            pmc.private_working_set_size = usize::MAX;
        }
        unsafe {
            CloseHandle(handle);
        }
        if ok != 0 {
            proc_count += 1;
            total_ws = total_ws.saturating_add(pmc.base.working_set_size as u64);
            total_private = total_private.saturating_add(pmc.base.private_usage as u64);
            private_ws = private_ws.and_then(|sum| {
                (pmc.private_working_set_size <= pmc.base.working_set_size)
                    .then(|| sum.saturating_add(pmc.private_working_set_size as u64))
            });
        }
    }
    (proc_count, total_private, total_ws, private_ws.filter(|n| *n > 0))
}

#[cfg(not(windows))]
fn collect_pid_tree_memory_usage() -> (usize, u64, u64, Option<u64>) {
    (1, 0, 0, None)
}

pub(crate) fn memory_stats_snapshot(caller_browser_id: i32) -> serde_json::Value {
    let (process_count, private_bytes, working_set_bytes, private_ws) = collect_pid_tree_memory_usage();
    let (awake_tabs, sleeping_tabs, total_tabs) = {
        let lock = shared_lock();
        let win = lock
            .browser_to_window
            .get(&caller_browser_id)
            .copied()
            .or(lock.active_window_id)
            .and_then(|wid| lock.windows.get(&wid));
        win.map(|w| {
            let total = w.tabs.len();
            let sleeping = w.tabs.iter().filter(|t| t.sleeping).count();
            (total.saturating_sub(sleeping), sleeping, total)
        })
        .unwrap_or((0, 0, 0))
    };
    let sleep_cfg = config::try_get()
        .and_then(|cfg| naru_browser::tab_sleep::load_config(&cfg.profile_dir).ok())
        .unwrap_or_default();
    let round_mb = |bytes: u64| ((bytes as f64 / (1024.0 * 1024.0)) * 10.0).round() / 10.0;
    serde_json::json!({
        "ok": true,
        "process_count": process_count,
        "private_mb": round_mb(private_bytes),
        "private_working_set_mb": private_ws.map(round_mb),
        "working_set_mb": round_mb(working_set_bytes),
        "awake_tabs": awake_tabs,
        "sleeping_tabs": sleeping_tabs,
        "total_tabs": total_tabs,
        "config": {
            "enabled": sleep_cfg.enabled,
            "sleep_after_secs": sleep_cfg.sleep_after_secs,
            "max_awake_tabs": sleep_cfg.max_awake_tabs,
            "ultra_eco_mode": sleep_cfg.ultra_eco_mode,
        },
    })
}

fn persist_window_session(fw: &mut FrameWindow, immediate: bool, sync_flush: bool) {
    if fw.is_private || fw.is_app_window || fw.closing {
        return;
    }
    if !immediate {
        if let Some(last) = fw.last_persisted_at {
            if last.elapsed() < SESSION_SAVE_DEBOUNCE {
                return;
            }
        }
    }
    let Some((profile_dir, session)) = build_session_snapshot(fw) else {
        return;
    };
    fw.last_persisted_at = Some(Instant::now());
    if sync_flush {
        if let Err(err) = frame_session::flush_save_sync(&profile_dir, &session) {
            config::host_log(&format!("frame_session: sync save failed: {err}"));
        }
    } else {
        frame_session::schedule_async_save(profile_dir, session);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundsPersistDecision {
    Skip,
    RescheduleMs(i64),
    FlushNow,
}

fn evaluate_bounds_persist(
    last_bounds_event_at: Option<Instant>,
    last_persisted_at: Option<Instant>,
    now: Instant,
    debounce: Duration,
) -> BoundsPersistDecision {
    let Some(bounds_at) = last_bounds_event_at else {
        return BoundsPersistDecision::Skip;
    };
    if let Some(persisted_at) = last_persisted_at {
        if persisted_at >= bounds_at {
            return BoundsPersistDecision::Skip;
        }
    }
    let elapsed = now.saturating_duration_since(bounds_at);
    if elapsed < debounce {
        let remaining = debounce.saturating_sub(elapsed).as_millis();
        let clamped = remaining.clamp(50, debounce.as_millis()) as i64;
        return BoundsPersistDecision::RescheduleMs(clamped);
    }
    BoundsPersistDecision::FlushNow
}

fn schedule_bounds_persist(fw: &mut FrameWindow, now: Instant) -> bool {
    if fw.is_private || fw.is_app_window || fw.closing {
        return false;
    }
    fw.last_bounds_event_at = Some(now);
    if fw.bounds_persist_scheduled {
        return false;
    }
    fw.bounds_persist_scheduled = true;
    true
}

fn flush_debounced_bounds_persist(window_id: i32) {
    let next_delay = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return Some(BOUNDS_PERSIST_DEBOUNCE_MS);
        };
        let fw = map.get_mut(&window_id)?;
        if fw.closing || fw.is_private || fw.is_app_window {
            fw.bounds_persist_scheduled = false;
            fw.last_bounds_event_at = None;
            return None;
        }
        match evaluate_bounds_persist(
            fw.last_bounds_event_at,
            fw.last_persisted_at,
            Instant::now(),
            BOUNDS_PERSIST_DEBOUNCE,
        ) {
            BoundsPersistDecision::Skip => {
                fw.bounds_persist_scheduled = false;
                fw.last_bounds_event_at = None;
                None
            }
            BoundsPersistDecision::RescheduleMs(delay_ms) => {
                fw.bounds_persist_scheduled = true;
                Some(delay_ms)
            }
            BoundsPersistDecision::FlushNow => {
                fw.bounds_persist_scheduled = false;
                fw.last_bounds_event_at = None;
                persist_window_session(fw, true, false);
                None
            }
        }
    });
    if let Some(delay_ms) = next_delay {
        ui_thread::post_delayed(delay_ms, move || flush_debounced_bounds_persist(window_id));
    }
}

fn exit_reader_mode_in_window(fw: &mut FrameWindow, calls: &mut Vec<DeferredUiCall>) -> bool {
    fw.reader_generation = fw.reader_generation.wrapping_add(1);
    let had_doc = fw.reader_doc.take().is_some();
    let had_tab = fw.reader_tab_id.take().is_some();
    let was_active = had_doc || had_tab;
    if was_active {
        if let Some(ref rv) = fw.reader_view {
            calls.push(DeferredUiCall::SetViewVisible(rv.clone(), false));
            if let Some(frame) = rv.browser().and_then(|b| b.main_frame()) {
                calls.push(DeferredUiCall::LoadUrl {
                    frame,
                    url: "about:blank#naru-private-hidden-pane".to_string(),
                });
            }
        }
    }
    was_active
}

fn prune_mru_tabs(fw: &mut FrameWindow) {
    let valid_ids: HashSet<i32> = fw.tabs.iter().map(|t| t.id).collect();
    let mut seen = HashSet::with_capacity(fw.mru_tab_ids.len());
    fw.mru_tab_ids
        .retain(|id| valid_ids.contains(id) && seen.insert(*id));
    for tab in &fw.tabs {
        if seen.insert(tab.id) {
            fw.mru_tab_ids.push(tab.id);
        }
    }
    if let Some(active_id) = fw.active_tab_id {
        if valid_ids.contains(&active_id) && fw.mru_tab_ids.first().copied() != Some(active_id) {
            fw.mru_tab_ids.retain(|&id| id != active_id);
            fw.mru_tab_ids.insert(0, active_id);
        }
    }
}

fn touch_mru_tab(fw: &mut FrameWindow, tab_id: i32) {
    if !fw.tabs.iter().any(|t| t.id == tab_id) {
        prune_mru_tabs(fw);
        return;
    }
    fw.mru_tab_ids.retain(|&id| id != tab_id);
    fw.mru_tab_ids.insert(0, tab_id);
    prune_mru_tabs(fw);
}

fn switch_prev_mru_tab_id(fw: &mut FrameWindow) -> Option<i32> {
    prune_mru_tabs(fw);
    fw.mru_tab_ids
        .iter()
        .copied()
        .find(|&id| Some(id) != fw.active_tab_id && fw.tabs.iter().any(|t| t.id == id))
        .or_else(|| {
            fw.prev_active_tab_id
                .filter(|&id| Some(id) != fw.active_tab_id && fw.tabs.iter().any(|t| t.id == id))
        })
}

fn publish_window_snapshot(fw: &FrameWindow) {
    let active_tab = fw
        .active_tab_id
        .and_then(|aid| fw.tabs.iter().find(|t| t.id == aid));
    let reader_active = fw.reader_doc.is_some();
    let inline_media_active = active_tab.and_then(|t| t.browser_id).is_some_and(inline_media::active);
    let reader_eligible = !inline_media_active && active_tab
        .is_some_and(|t| !t.sleeping && naru_browser::reader_mode::is_reader_eligible_url(&t.url));
    let valid_ids: HashSet<i32> = fw.tabs.iter().map(|t| t.id).collect();
    let mut seen_mru = HashSet::with_capacity(fw.tabs.len());
    let mut mru_tab_ids: Vec<i32> = fw
        .mru_tab_ids
        .iter()
        .copied()
        .filter(|id| valid_ids.contains(id) && seen_mru.insert(*id))
        .collect();
    for tab in &fw.tabs {
        if seen_mru.insert(tab.id) {
            mru_tab_ids.push(tab.id);
        }
    }
    let snap = WindowSnapshot {
        window_id: fw.window_id,
        is_private: fw.is_private,
        is_app_window: fw.is_app_window,
        maximized: fw.maximized,
        fullscreen: fw.fullscreen,
        sidebar_collapsed: fw.sidebar_collapsed,
        sidepanel_open: if fw.is_private { false } else { fw.sidepanel_open },
        dark_theme: fw.dark_theme,
        bookmarks_bar_visible: fw.bookmarks_bar_visible,
        sidebar_width: fw.sidebar_width,
        sidepanel_width: fw.sidepanel_width,
        split_ratio: fw.split_ratio,
        active_tab_id: fw.active_tab_id,
        split_tab_id: fw.split_tab_id,
        tabs: fw
            .tabs
            .iter()
            .map(|t| TabSnapshot {
                id: t.id,
                browser_id: t.browser_id,
                url: t.url.clone(),
                title: t.custom_title.clone().unwrap_or_else(|| t.title.clone()),
                custom_title: t.custom_title.clone(),
                favicon_url: if fw.is_private { None } else { t.favicon_url.clone() },
                loading: t.loading,
                can_go_back: t.can_go_back,
                can_go_forward: t.can_go_forward,
                pinned: t.pinned,
                muted: t.muted,
                audible: t.audible,
                zoom_percent: t.zoom_levels.map(|(current, _)| display_zoom(current)),
                is_naru: t.url.starts_with(config::shell_origin().as_str()),
                group_id: t.group_id.clone(),
                sleeping: t.sleeping,
            })
            .collect(),
        mru_tab_ids,
        tab_groups: fw.tab_groups.clone(),
        closed_count: if fw.is_private { 0 } else { fw.closed_history.len() },
        closed_tabs: if fw.is_private {
            Vec::new()
        } else {
            fw.closed_history.clone()
        },
        omnibox_focus_seq: fw.omnibox_focus_seq,
        command_palette_seq: fw.command_palette_seq,
        overlay_close_seq: fw.overlay_close_seq,
        reader_active,
        reader_eligible,
        inline_media_active,
        find: fw.find.clone(),
        login_save_hint: if fw.is_private {
            None
        } else {
            fw.login_save_hint.clone()
        },
        pending_selection_prompt: if fw.is_private {
            None
        } else {
            fw.pending_selection_prompt.clone()
        },
    };
    let mut lock = shared_lock();
    lock.windows.insert(fw.window_id, snap);
    #[cfg(windows)]
    inline_media::schedule_layout();
    if lock.active_window_id.is_none() {
        lock.active_window_id = Some(fw.window_id);
    }
    let _ = bump_revision();
    drop(lock);
    if fw.has_native_chrome {
        queue_native_sync_cell(fw.window_id, &fw.native_sync_pending);
    }
}

fn is_start_tab(tab: &FrameTab) -> bool {
    !tab.sleeping && tab.view.is_none() && config::is_new_tab_url(&tab.url)
}

fn collect_sync_tab_visibility(
    fw: &mut FrameWindow,
    focus_active: bool,
    calls: &mut Vec<DeferredUiCall>,
) {
    let active_id = fw.active_tab_id;
    if let Some(sid) = fw.split_tab_id {
        let valid_split = active_id != Some(sid) && fw.tabs.iter().any(|t| t.id == sid);
        if !valid_split {
            fw.split_tab_id = None;
        }
    }
    let split_id = fw.split_tab_id;
    let reader_shown =
        fw.reader_doc.is_some() && fw.reader_view.is_some() && fw.reader_tab_id == active_id;
    let mut window_title = if fw.is_private {
        format!("{} (비공개)", branding::PRODUCT_NAME)
    } else {
        branding::PRODUCT_NAME.to_string()
    };

    for tab in &mut fw.tabs {
        if Some(tab.id) == active_id && !tab.title.is_empty() {
            window_title = if fw.is_private {
                format!("{} - {} (비공개)", tab.title, branding::PRODUCT_NAME)
            } else {
                format!("{} - {}", tab.title, branding::PRODUCT_NAME)
            };
        }
        let Some(ref view) = tab.view else {
            tab.in_split_deck = false;
            continue;
        };
        let want_split = split_id == Some(tab.id);
        if want_split && !tab.in_split_deck {
            calls.push(DeferredUiCall::ReparentView {
                view: View::from(view),
                from: fw.content_deck.clone(),
                to: fw.split_deck.clone(),
            });
            tab.in_split_deck = true;
        } else if !want_split && tab.in_split_deck {
            calls.push(DeferredUiCall::ReparentView {
                view: View::from(view),
                from: fw.split_deck.clone(),
                to: fw.content_deck.clone(),
            });
            tab.in_split_deck = false;
        }

        let show = if reader_shown {
            want_split
        } else {
            Some(tab.id) == active_id || want_split
        };
        calls.push(DeferredUiCall::SetViewVisible(view.clone(), show));
    }
    if let Some(ref rv) = fw.reader_view {
        calls.push(DeferredUiCall::SetViewVisible(rv.clone(), reader_shown));
    }
    let active_is_start = !reader_shown
        && fw
            .tabs
            .iter()
            .find(|t| Some(t.id) == active_id)
            .is_some_and(is_start_tab);
    if let Some(ref sp) = fw.native_start_panel {
        calls.push(DeferredUiCall::SetPanelVisible(sp.clone(), active_is_start));
    }

    calls.push(DeferredUiCall::SetPanelVisible(
        fw.split_deck.clone(),
        split_id.is_some(),
    ));
    if let Some(ref wl) = fw.workspace_layout {
        let (left_flex, right_flex) = if split_id.is_some() {
            (fw.split_ratio, 100 - fw.split_ratio)
        } else {
            (1, 0)
        };
        calls.push(DeferredUiCall::SetFlex {
            layout: wl.clone(),
            view: View::from(&fw.content_deck),
            flex: left_flex,
        });
        calls.push(DeferredUiCall::SetFlex {
            layout: wl.clone(),
            view: View::from(&fw.split_deck),
            flex: right_flex,
        });
        calls.push(DeferredUiCall::SetFlex {
            layout: wl.clone(),
            view: View::from(&fw.sidepanel_slot),
            flex: 0,
        });
    }

    calls.push(DeferredUiCall::WindowTitle(fw.window.clone(), window_title));
    calls.push(DeferredUiCall::PanelLayout(fw.content_deck.clone()));
    calls.push(DeferredUiCall::PanelLayout(fw.split_deck.clone()));
    calls.push(DeferredUiCall::WindowLayout(fw.window.clone()));

    if focus_active {
        if reader_shown {
            if let Some(ref rv) = fw.reader_view {
                calls.push(DeferredUiCall::RequestFocus(rv.clone()));
            }
        } else if active_is_start {
            if let Some(ref si) = fw.native_start_input {
                calls.push(DeferredUiCall::RequestTextfieldFocus {
                    tf: si.clone(),
                    select_all: false,
                });
            }
        } else if let Some(view) = fw
            .tabs
            .iter()
            .find(|t| Some(t.id) == active_id)
            .and_then(|t| t.view.as_ref())
        {
            calls.push(DeferredUiCall::RequestFocus(view.clone()));
        }
    }
}

fn set_sidebar_collapsed_in_window(
    fw: &mut FrameWindow,
    collapsed: bool,
    calls: &mut Vec<DeferredUiCall>,
) {
    fw.sidebar_collapsed = collapsed;
    if collapsed {
        fw.sidebar_collapsed_at_ms = Some(unix_ms_now());
    } else {
        fw.sidebar_collapsed_at_ms = None;
        if !fw.has_native_chrome && fw.sidebar_view.is_none() {
            calls.push(DeferredUiCall::EnsureSidebarView(fw.window_id));
        }
    }
    collect_relayout_chrome(fw, calls);
    publish_window_snapshot(fw);
    persist_window_session(fw, true, false);
}

fn set_sidepanel_open_in_window(
    fw: &mut FrameWindow,
    open: bool,
    calls: &mut Vec<DeferredUiCall>,
) {
    if fw.is_private {
        return;
    }
    fw.sidepanel_open = open;
    if open {
        fw.sidepanel_closed_at_ms = None;
        if fw.sidepanel_view.is_none() {
            calls.push(DeferredUiCall::EnsureSidepanelView {
                window_id: fw.window_id,
                notify_selection_prompt: false,
            });
        }
    } else {
        fw.sidepanel_closed_at_ms = Some(unix_ms_now());
    }
    collect_relayout_chrome(fw, calls);
    publish_window_snapshot(fw);
    persist_window_session(fw, true, false);
}

fn collect_relayout_chrome(fw: &mut FrameWindow, calls: &mut Vec<DeferredUiCall>) {
    set_pane_widths_cache(fw.window_id, fw.sidebar_width, fw.sidepanel_width);
    set_topbar_bookmarks_bar_cache(fw.window_id, !fw.is_private && fw.bookmarks_bar_visible);
    let sb_open = !fw.sidebar_collapsed;
    calls.push(DeferredUiCall::SetPanelVisible(
        fw.sidebar_slot.clone(),
        sb_open,
    ));
    calls.push(DeferredUiCall::SetPanelVisible(
        fw.left_splitter.clone(),
        sb_open,
    ));
    if fw.has_native_chrome {
        calls.push(DeferredUiCall::InvalidateNativeSidebar(fw.window_id));
    }
    if let Some(ref view) = fw.sidebar_view {
        calls.push(DeferredUiCall::SetViewVisible(view.clone(), sb_open));
        calls.push(DeferredUiCall::InvalidateLayout(View::from(view)));
    }
    let sp_open = !fw.is_private && fw.sidepanel_open;
    calls.push(DeferredUiCall::SetPanelVisible(
        fw.right_splitter.clone(),
        sp_open,
    ));
    calls.push(DeferredUiCall::SetPanelVisible(
        fw.sidepanel_slot.clone(),
        sp_open,
    ));
    if let Some(ref view) = fw.sidepanel_view {
        calls.push(DeferredUiCall::SetViewVisible(view.clone(), sp_open));
        calls.push(DeferredUiCall::InvalidateLayout(View::from(view)));
    }
    calls.push(DeferredUiCall::SetPanelVisible(
        fw.split_deck.clone(),
        fw.split_tab_id.is_some(),
    ));
    if let Some(ref tb) = fw.topbar_view {
        calls.push(DeferredUiCall::InvalidateLayout(View::from(tb)));
    }
    calls.push(DeferredUiCall::InvalidateLayout(View::from(&fw.sidebar_slot)));
    calls.push(DeferredUiCall::InvalidateLayout(View::from(&fw.sidepanel_slot)));
    if let Some(ref layout) = fw.root_layout {
        calls.push(DeferredUiCall::SetFlex {
            layout: layout.clone(),
            view: View::from(&fw.sidebar_slot),
            flex: 0,
        });
        calls.push(DeferredUiCall::SetFlex {
            layout: layout.clone(),
            view: View::from(&fw.left_splitter),
            flex: 0,
        });
    }
    if let Some(ref layout) = fw.workspace_layout {
        let (left_flex, right_flex) = if fw.split_tab_id.is_some() {
            (fw.split_ratio, 100 - fw.split_ratio)
        } else {
            (1, 0)
        };
        calls.push(DeferredUiCall::SetFlex {
            layout: layout.clone(),
            view: View::from(&fw.content_deck),
            flex: left_flex,
        });
        calls.push(DeferredUiCall::SetFlex {
            layout: layout.clone(),
            view: View::from(&fw.split_deck),
            flex: right_flex,
        });
        calls.push(DeferredUiCall::SetFlex {
            layout: layout.clone(),
            view: View::from(&fw.right_splitter),
            flex: 0,
        });
        calls.push(DeferredUiCall::SetFlex {
            layout: layout.clone(),
            view: View::from(&fw.sidepanel_slot),
            flex: 0,
        });
    }
    calls.push(DeferredUiCall::WindowLayout(fw.window.clone()));
    if !fw.custom_drag_regions {
        if fw.has_native_chrome {
            calls.push(DeferredUiCall::UpdateNativeDragRegions(fw.window_id));
        } else {
            let size = fw.window.size();
            let regions = default_drag_regions(size.width, fw.sidebar_collapsed, fw.sidebar_width);
            push_drag_regions_if_changed(fw, regions, calls);
        }
    }
}

fn set_active_tab(
    fw: &mut FrameWindow,
    tab_id: i32,
    calls: &mut Vec<DeferredUiCall>,
) {
    if !fw.tabs.iter().any(|t| t.id == tab_id) {
        return;
    }
    let now_ms = unix_ms_now();
    let old_active = fw.active_tab_id;
    if old_active != Some(tab_id) {
        if let Some(old_id) = old_active {
            if let Some(old_tab) = fw.tabs.iter_mut().find(|t| t.id == old_id) {
                old_tab.last_active_ms = now_ms;
            }
        }
        let old_bid = old_active
            .and_then(|oid| fw.tabs.iter().find(|t| t.id == oid))
            .and_then(|t| t.browser_id);
        let rec_bid = SHORTCUT_RECORDING_BROWSER.load(Ordering::Acquire);
        if rec_bid != 0
            && (rec_bid < 0 || old_bid == Some(rec_bid))
            && SHORTCUT_RECORDING_BROWSER
                .compare_exchange(rec_bid, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            reload_shortcuts();
        }
        if let Some(prev) = old_active {
            fw.prev_active_tab_id = Some(prev);
        }
        let had_split = fw.split_tab_id.is_some();
        if fw.split_tab_id == Some(tab_id) {
            fw.split_tab_id = old_active.filter(|&id| id != tab_id);
        }
        let exited_reader = exit_reader_mode_in_window(fw, calls);
        fw.active_tab_id = Some(tab_id);
        touch_mru_tab(fw, tab_id);
        let woke = wake_tab_if_sleeping(fw, tab_id, calls);
        if let Some(active_tab) = fw.tabs.iter_mut().find(|t| t.id == tab_id) {
            active_tab.last_active_ms = now_ms;
        }
        if fw.find.open {
            fw.find.count = 0;
            fw.find.active_ordinal = 0;
        }
        let fast_warm_pair = if !had_split
            && !exited_reader
            && !woke
            && fw.split_tab_id.is_none()
            && fw.reader_view.is_none()
        {
            let new_info = fw
                .tabs
                .iter()
                .find(|t| t.id == tab_id && !t.in_split_deck)
                .and_then(|t| t.view.as_ref().map(|v| (v.clone(), t.title.clone())));
            let old_view = old_active
                .and_then(|oid| fw.tabs.iter().find(|t| t.id == oid && !t.in_split_deck))
                .and_then(|t| t.view.as_ref().cloned());
            match (new_info, old_active.is_none() || old_view.is_some()) {
                (Some((new_view, new_title)), true) => Some((old_view, new_view, new_title)),
                _ => None,
            }
        } else {
            None
        };
        if let Some((old_view, new_view, new_title)) = fast_warm_pair {
            if let Some(ov) = old_view {
                calls.push(DeferredUiCall::SetViewVisible(ov, false));
            }
            calls.push(DeferredUiCall::SetViewVisible(new_view.clone(), true));
            let window_title = if new_title.is_empty() {
                if fw.is_private {
                    format!("{} (비공개)", branding::PRODUCT_NAME)
                } else {
                    branding::PRODUCT_NAME.to_string()
                }
            } else if fw.is_private {
                format!("{new_title} - {} (비공개)", branding::PRODUCT_NAME)
            } else {
                format!("{new_title} - {}", branding::PRODUCT_NAME)
            };
            calls.push(DeferredUiCall::WindowTitle(fw.window.clone(), window_title));
            calls.push(DeferredUiCall::PanelLayout(fw.content_deck.clone()));
            calls.push(DeferredUiCall::RequestFocus(new_view));
        } else {
            collect_sync_tab_visibility(fw, true, calls);
        }
        publish_window_snapshot(fw);
        if !fw.is_private && !fw.is_app_window && !fw.closing {
            fw.last_session_dirty_at = Some(Instant::now());
            if !fw.session_persist_scheduled {
                calls.push(DeferredUiCall::ScheduleSessionPersist(fw.window_id));
            }
        }
    }
}

fn allow_devtools_for_url(url: &str) -> bool {
    if cfg!(debug_assertions) {
        return true;
    }
    let mut lower = url.trim().to_ascii_lowercase();
    while let Some(rest) = lower.strip_prefix("view-source:") {
        lower = rest.trim().to_string();
    }
    !lower.starts_with("chrome-extension://")
        && !lower.starts_with("chrome://")
        && !lower.starts_with("devtools://")
}

fn attach_woken_tab_browser(window_id: i32, tab_id: i32, url: &str, focus: bool) {
    let params = WINDOWS.with(|map| {
        let map = map.borrow();
        let fw = map.get(&window_id)?;
        if fw.closing {
            return None;
        }
        let tab = fw.tabs.iter().find(|t| t.id == tab_id)?;
        if tab.sleeping || tab.view.is_some() {
            return None;
        }
        let resolved = sanitize_url_for_window(fw, url)?;
        let ctx = if fw.is_private {
            fw.content_request_context.clone()
        } else {
            fw.chrome_request_context.clone()
        };
        Some((resolved, fw.client.clone(), ctx))
    });
    let Some((resolved, mut client, mut ctx)) = params else {
        revert_failed_tab_wake(window_id, tab_id, url);
        return;
    };

    let (load_url, deferred) =
        resolve_browser_view_load_url(&resolved, crate::app::is_shell_extension_ready());
    let mut delegate = NaruPaneBrowserViewDelegate::new(window_id, PaneRole::Tab(tab_id));
    let Some(view) = browser_view_create(
        client.as_mut(),
        Some(&CefString::from(load_url)),
        Some(&BrowserSettings::default()),
        None,
        ctx.as_mut(),
        Some(&mut delegate),
    ) else {
        config::host_log("frame: failed to recreate BrowserView for woken tab");
        revert_failed_tab_wake(window_id, tab_id, &resolved);
        return;
    };

    let mut abort_host = None;
    let calls = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(fw) = map.get_mut(&window_id).filter(|w| !w.closing) else {
            abort_host = view.browser().and_then(|b| b.host());
            return Vec::new();
        };
        let split_id = fw.split_tab_id;
        let active_id = fw.active_tab_id;
        let content_deck = fw.content_deck.clone();
        let split_deck = fw.split_deck.clone();
        let Some(tab) = fw.tabs.iter_mut().find(|t| t.id == tab_id) else {
            abort_host = view.browser().and_then(|b| b.host());
            return Vec::new();
        };
        if tab.sleeping || tab.view.is_some() {
            abort_host = view.browser().and_then(|b| b.host());
            return Vec::new();
        }
        let in_split = split_id == Some(tab_id);
        tab.view = Some(view.clone());
        tab.browser_id = None;
        tab.deferred_extension_url = deferred.then_some(resolved);
        tab.in_split_deck = in_split;
        let parent = if in_split { split_deck } else { content_deck };
        let mut calls = vec![DeferredUiCall::AddChild {
            parent,
            view: View::from(&view),
            visible: None,
        }];
        if let Some(host) = view.browser().and_then(|b| b.host()) {
            if tab.muted {
                calls.push(DeferredUiCall::SetAudioMuted(host.clone(), true));
            }
        }
        let want_focus = focus && active_id == Some(tab_id);
        collect_sync_tab_visibility(fw, want_focus, &mut calls);
        publish_window_snapshot(fw);
        calls
    });

    if let Some(host) = abort_host {
        exec_ui_calls(vec![DeferredUiCall::CloseBrowsersForce(vec![host])]);
        return;
    }
    if !calls.is_empty() {
        exec_ui_calls(calls);
    }
    backfill_window_browser_ids(window_id);
}

fn wake_tab_if_sleeping(
    fw: &mut FrameWindow,
    tab_id: i32,
    calls: &mut Vec<DeferredUiCall>,
) -> bool {
    let focus = fw.active_tab_id == Some(tab_id);
    let window_id = fw.window_id;
    let Some(tab) = fw.tabs.iter_mut().find(|t| t.id == tab_id) else {
        return false;
    };
    if !tab.sleeping {
        return false;
    }
    let restore_url = tab.sleeping_url.take().unwrap_or_else(|| tab.url.clone());
    tab.sleeping = false;
    tab.url = restore_url.clone();
    tab.loading = true;
    tab.last_active_ms = unix_ms_now();
    tab.pending_sleep_blank_navs = 0;
    if let Some(frame) = tab.browser().and_then(|b| b.main_frame()) {
        calls.push(DeferredUiCall::LoadUrl {
            frame,
            url: restore_url,
        });
    } else if tab.view.is_none() {
        calls.push(DeferredUiCall::WakeTabBrowser {
            window_id,
            tab_id,
            url: restore_url,
            focus,
        });
    }
    true
}

fn sleep_tab_in_window(
    fw: &mut FrameWindow,
    tab_id: i32,
    calls: &mut Vec<DeferredUiCall>,
) -> bool {
    if fw.active_tab_id == Some(tab_id) || fw.split_tab_id == Some(tab_id) {
        return false;
    }
    let content_deck = fw.content_deck.clone();
    let split_deck = fw.split_deck.clone();
    let Some(tab) = fw.tabs.iter_mut().find(|t| t.id == tab_id) else {
        return false;
    };
    if tab.pinned
        || tab.sleeping
        || tab.audible
        || tab.browser_id.is_some_and(sleep_protected)
        || naru_browser::tab_sleep::is_internal_or_non_sleepable_url(&tab.url)
    {
        return false;
    }
    tab.sleeping = true;
    tab.sleeping_url = Some(tab.url.clone());
    tab.loading = false;
    tab.audible = false;
    tab.pending_sleep_blank_navs = 0;

    // Clear `browser_id` before closing the CefBrowser so `on_browser_closed` cleans up shared maps
    // without removing this sleeping `FrameTab` placeholder from `fw.tabs`.
    let dying_bid = tab.browser_id.take();
    if let Some(old_view) = tab.view.take() {
        let from = if tab.in_split_deck {
            split_deck
        } else {
            content_deck
        };
        tab.in_split_deck = false;
        calls.push(DeferredUiCall::DetachView {
            view: View::from(&old_view),
            from,
        });
        if let Some(host) = old_view.browser().and_then(|b| b.host()) {
            if host.has_dev_tools() != 0 {
                calls.push(DeferredUiCall::CloseDevTools(host.clone()));
            }
            calls.push(DeferredUiCall::CloseBrowsersForce(vec![host]));
        }
    }
    if let Some(bid) = dying_bid {
        mark_browser_closing(bid);
        let mut lock = shared_lock();
        lock.chrome_browsers.remove(&bid);
        lock.browser_to_window.remove(&bid);
    }
    true
}

fn execute_extension_action(window_id: i32, extension_id: &str) -> bool {
    let params = WINDOWS.with(|map| {
        let map = map.borrow();
        let window = map.get(&window_id)?;
        if window.closing || window.is_private || window.is_app_window {
            return None;
        }
        let owner_handle = window.window.window_handle();
        if owner_handle.0.is_null() {
            return None;
        }
        Some((
            owner_handle,
            window.client.clone(),
            window.chrome_request_context.clone(),
        ))
    });
    params.is_some_and(|(owner_handle, client, context)| {
        open_extension_popup_window(window_id, owner_handle, extension_id, client, context)
    })
}

fn open_extension_popup_window(
    window_id: i32,
    owner_handle: WindowHandle,
    extension_id: &str,
    mut client: Option<Client>,
    mut chrome_ctx: Option<RequestContext>,
) -> bool {
    if !naru_browser::browser_extensions::is_valid_extension_id(extension_id) {
        return false;
    }
    let Some(cfg) = config::try_get() else {
        return false;
    };
    let exts = naru_browser::browser_extensions::enabled_extensions(&cfg.profile_dir);
    let Some(ext) = exts.into_iter().find(|e| e.id == extension_id) else {
        return false;
    };
    let Some(popup_url) = ext.popup_url else {
        return false;
    };
    let required_prefix = format!("chrome-extension://{extension_id}/");
    if !popup_url.starts_with(&required_prefix) {
        return false;
    }
    let mut info = WindowInfo {
        runtime_style: RuntimeStyle::ALLOY,
        ..Default::default()
    }
    .set_as_popup(owner_handle, &ext.name);
    info.bounds = Rect {
        x: 120,
        y: 80,
        width: 420,
        height: 560,
    };
    let Some(browser) = browser_host_create_browser_sync(
        Some(&info),
        client.as_mut(),
        Some(&CefString::from(popup_url.as_str())),
        Some(&BrowserSettings::default()),
        None,
        chrome_ctx.as_mut(),
    ) else {
        return false;
    };
    if browser.is_valid() == 0 {
        return false;
    }
    // Creation can call back into CEF's window lifecycle before returning.
    let tracked = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(window) = map.get_mut(&window_id).filter(|window| !window.closing) else {
            return false;
        };
        window.extension_popups.retain(|b| b.is_valid() != 0);
        window.extension_popups.push(browser.clone());
        true
    });
    if !tracked {
        if let Some(host) = browser.host() {
            host.close_browser(1);
        }
    }
    tracked
}

fn sanitize_url_for_window(fw: &FrameWindow, url: &str) -> Option<String> {
    let resolved = resolve_initial_url_for_mode(url, fw.is_private);
    let trimmed = resolved.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES || trimmed.chars().any(char::is_control) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    for forbidden in ["javascript:", "data:", "vbscript:", "blob:", "file:"] {
        if lower.starts_with(forbidden) {
            return None;
        }
    }
    if lower.starts_with("chrome-extension://")
        && (fw.is_private || !frame_session::is_allowed_naru_user_extension_url(trimmed))
    {
        return None;
    }
    Some(resolved)
}

/// Synchronously backfills `browser_id` values after `add_child_view` in case CEF created native
/// browsers synchronously (fixing HIGH-4 race between `add_child_view` and `on_browser_created`).
fn backfill_window_browser_ids(window_id: i32) {
    let mut newly_added_chrome = Vec::new();
    let mut newly_added_agent = Vec::new();
    let mut newly_added_popup = Vec::new();
    WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(fw) = map.get_mut(&window_id) else {
            return;
        };
        let mut changed = false;
        let mut lock = shared_lock();
        for view in [
            fw.sidebar_view.as_ref(),
            fw.topbar_view.as_ref(),
            fw.sidepanel_view.as_ref(),
            fw.reader_view.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(b) = view.browser() {
                let bid = b.identifier();
                if lock.chrome_browsers.insert(bid) {
                    newly_added_chrome.push(bid);
                }
                lock.browser_to_window.insert(bid, window_id);
            }
        }
        for tab in &mut fw.tabs {
            if tab.browser_id.is_none() {
                if let Some(b) = tab.browser() {
                    let bid = b.identifier();
                    tab.browser_id = Some(bid);
                    lock.browser_to_window.insert(bid, window_id);
                    if let Some(marker) = tab.agent_marker {
                        newly_added_agent.push((bid, marker));
                    }
                    if let Some((opener_bid, ref popup_url)) = tab.agent_popup_opener {
                        newly_added_popup.push((bid, opener_bid, popup_url.clone()));
                    }
                    changed = true;
                }
            }
        }
        drop(lock);
        if changed {
            publish_window_snapshot(fw);
            schedule_zoom_refresh();
        }
    });
    for bid in newly_added_chrome {
        crate::tabs::remove(bid);
        crate::rt_engine::closed(bid);
    }
    for (bid, marker) in newly_added_agent {
        crate::rt_engine::register_native_agent_tab(bid, marker);
    }
    for (bid, opener_bid, popup_url) in newly_added_popup {
        crate::rt_engine::register_native_agent_popup(bid, opener_bid, popup_url);
    }
}

fn add_tab_to_window(window_id: i32, url: &str, activate: bool) -> Option<i32> {
    insert_tab_into_window(window_id, url, activate, InsertPosition::Bottom)
}

fn add_ordinary_tab(window_id: i32, url: &str, activate: bool) -> Option<i32> {
    let position = match profile_controls().new_tab_position {
        NewTabPosition::Top => InsertPosition::Top,
        NewTabPosition::Bottom => InsertPosition::Bottom,
    };
    insert_tab_into_window(window_id, url, activate, position)
}

#[derive(Clone, Copy)]
enum InsertPosition {
    Top,
    Bottom,
    AfterIndex(usize),
}

fn insert_tab_into_window(
    window_id: i32, url: &str, activate: bool, position: InsertPosition,
) -> Option<i32> {
    insert_tab_with_url_policy(window_id, url, activate, position, false)
}

fn insert_tab_with_url_policy(
    window_id: i32, url: &str, activate: bool, position: InsertPosition, allow_local_file: bool,
) -> Option<i32> {
    let params = WINDOWS.with(|map| {
        let map = map.borrow();
        let fw = map.get(&window_id)?;
        if fw.closing || fw.tabs.len() >= MAX_TABS_PER_WINDOW {
            return None;
        }
        // Local-file input is accepted only from the authenticated New Tab route.
        let resolved = if allow_local_file && !fw.is_private && !fw.is_app_window
            && url.starts_with("file://")
        {
            url.to_owned()
        } else {
            sanitize_url_for_window(fw, url)?
        };
        let ctx = if fw.is_private {
            fw.content_request_context.clone()
        } else {
            fw.chrome_request_context.clone()
        };
        Some((resolved, fw.client.clone(), ctx, fw.is_private, fw.is_app_window, fw.has_native_chrome))
    })?;

    let (resolved, mut client, mut ctx, is_private, is_app_window, has_native_chrome) = params;
    let tab_id = NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed);
    let is_native_start = has_native_chrome && !is_app_window && config::is_new_tab_url(&resolved);
    let (view, deferred_extension_url) = if is_native_start {
        (None, None)
    } else {
        let (load_url, deferred) =
            resolve_browser_view_load_url(&resolved, crate::app::is_shell_extension_ready());
        let mut delegate = NaruPaneBrowserViewDelegate::new(window_id, PaneRole::Tab(tab_id));
        let bv = browser_view_create(
            client.as_mut(),
            Some(&CefString::from(load_url)),
            Some(&BrowserSettings::default()),
            None,
            ctx.as_mut(),
            Some(&mut delegate),
        )?;
        (Some(bv), deferred.then(|| resolved.clone()))
    };

    let calls = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(fw) = map.get_mut(&window_id) else {
            return Vec::new();
        };
        let title = if is_private && resolved == "about:blank" {
            "비공개 새 탭".to_string()
        } else {
            initial_title_for_url(&resolved)
        };
        let index = match position {
            InsertPosition::Top if !fw.is_private => {
                fw.tabs.iter().rposition(|tab| tab.pinned).map_or(0, |index| index + 1)
            }
            InsertPosition::AfterIndex(index) => (index + 1).min(fw.tabs.len()),
            _ => fw.tabs.len(),
        };
        fw.tabs.insert(index, FrameTab {
            id: tab_id,
            browser_id: None,
            view: view.clone(),
            url: resolved,
            title,
            custom_title: None,
            favicon_url: None,
            pending_favicon_url: None,
            loading: view.is_some(),
            can_go_back: false,
            can_go_forward: false,
            pinned: false,
            muted: false,
            audible: false,
            zoom_levels: None,
            in_split_deck: false,
            group_id: None,
            sleeping: false,
            sleeping_url: None,
            deferred_extension_url,
            agent_marker: None,
            agent_popup_opener: None,
            last_active_ms: unix_ms_now(),
            pending_sleep_blank_navs: 0,
        });
        if activate || fw.active_tab_id.is_none() {
            if let Some(prev) = fw.active_tab_id {
                if prev != tab_id {
                    fw.prev_active_tab_id = Some(prev);
                }
            }
            fw.active_tab_id = Some(tab_id);
            touch_mru_tab(fw, tab_id);
        } else {
            prune_mru_tabs(fw);
        }
        let mut calls = Vec::new();
        if let Some(ref bv) = view {
            calls.push(DeferredUiCall::AddChild {
                parent: fw.content_deck.clone(),
                view: View::from(bv),
                visible: None,
            });
        }
        if activate || fw.active_tab_id == Some(tab_id) {
            let _ = exit_reader_mode_in_window(fw, &mut calls);
        }
        collect_sync_tab_visibility(fw, activate, &mut calls);
        publish_window_snapshot(fw);
        persist_window_session(fw, true, false);
        calls
    });

    exec_ui_calls(calls);
    if view.is_some() {
        backfill_window_browser_ids(window_id);
    }
    Some(tab_id)
}

fn should_restore_session_tabs(restore_on_startup: Option<i32>) -> bool {
    restore_on_startup.unwrap_or(1) == 1
}

fn should_replace_last_settings_tab_with_newtab(
    is_private: bool,
    is_app_window: bool,
    tab_count: usize,
    url: &str,
) -> bool {
    !is_private && !is_app_window && tab_count == 1 && frame_session::is_transient_settings_url(url)
}

fn prepare_close_tab(
    fw: &mut FrameWindow,
    tab_id: i32,
    calls: &mut Vec<DeferredUiCall>,
) {
    let Some(pos) = fw.tabs.iter().position(|t| t.id == tab_id) else {
        return;
    };
    if should_replace_last_settings_tab_with_newtab(
        fw.is_private,
        fw.is_app_window,
        fw.tabs.len(),
        &fw.tabs[pos].url,
    ) {
        let newtab_url = config::shell_new_tab_url();
        if fw.has_native_chrome {
            convert_tab_to_native_start(fw, pos, newtab_url, calls);
            collect_sync_tab_visibility(fw, true, calls);
            publish_window_snapshot(fw);
            persist_window_session(fw, true, false);
            return;
        }
        if let Some(frame) = fw.tabs[pos].browser().and_then(|b| b.main_frame()) {
            fw.tabs[pos].url = newtab_url.clone();
            fw.tabs[pos].title = initial_title_for_url(&newtab_url);
            fw.tabs[pos].loading = true;
            calls.push(DeferredUiCall::LoadUrl {
                frame,
                url: newtab_url,
            });
            publish_window_snapshot(fw);
            persist_window_session(fw, true, false);
            return;
        }
    }
    if let Some(host) = fw.tabs[pos].host() {
        // Ask browser gracefully via CEF (`close_browser(0)`). Actual closing/detachment occurs
        // after any `beforeunload` confirmation completes (or in `handle_do_close`/`on_browser_closed`).
        calls.push(DeferredUiCall::CloseBrowserGraceful(host));
        return;
    }
    // Sleeping or uncreated tab: detach (if any) and close immediately.
    let removed = fw.tabs.remove(pos);
    let effective_url = removed.sleeping_url.as_deref().unwrap_or(&removed.url);
    if !fw.is_private
        && !effective_url.is_empty()
        && !config::is_new_tab_url(effective_url)
        && effective_url != "about:blank"
    {
        fw.closed_history
            .push((removed.title.clone(), effective_url.to_string()));
        if fw.closed_history.len() > MAX_CLOSED_HISTORY {
            fw.closed_history.remove(0);
        }
    }
    if let Some(old_view) = removed.view {
        let from = if removed.in_split_deck {
            fw.split_deck.clone()
        } else {
            fw.content_deck.clone()
        };
        calls.push(DeferredUiCall::DetachView {
            view: View::from(&old_view),
            from,
        });
    }
    if fw.split_tab_id == Some(tab_id) {
        fw.split_tab_id = None;
    }
    if fw.prev_active_tab_id == Some(tab_id) {
        fw.prev_active_tab_id = None;
    }
    if fw.reader_tab_id == Some(tab_id) || fw.active_tab_id == Some(tab_id) {
        let _ = exit_reader_mode_in_window(fw, calls);
    }
    if fw.tabs.is_empty() {
        fw.active_tab_id = None;
        fw.mru_tab_ids.clear();
        publish_window_snapshot(fw);
        calls.push(DeferredUiCall::CloseWindow(fw.window.clone()));
        return;
    }
    if fw.active_tab_id == Some(tab_id) {
        let next_idx = pos.min(fw.tabs.len().saturating_sub(1));
        let next_id = fw.tabs.get(next_idx).map(|t| t.id);
        fw.active_tab_id = next_id;
        if let Some(tid) = next_id {
            wake_tab_if_sleeping(fw, tid, calls);
        }
    }
    prune_mru_tabs(fw);
    collect_sync_tab_visibility(fw, true, calls);
    publish_window_snapshot(fw);
    persist_window_session(fw, true, false);
}

fn switch_relative_tab(
    fw: &mut FrameWindow,
    delta: isize,
    calls: &mut Vec<DeferredUiCall>,
) {
    let Some(active) = fw.active_tab_id else { return };
    prune_mru_tabs(fw);
    let ids: Vec<_> = fw.tabs.iter().map(|t| t.id).collect();
    if let Some(tab_id) = cycle_target(profile_controls().tab_switch_order, &ids, &fw.mru_tab_ids, active, delta) {
        set_active_tab(fw, tab_id, calls);
    }
}

fn take_closed_history_url(window_id: i32, rev_index: usize) -> Option<String> {
    WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let fw = map.get_mut(&window_id)?;
        if fw.is_private || fw.closed_history.is_empty() {
            return None;
        }
        let actual_idx = fw.closed_history.len().checked_sub(1 + rev_index)?;
        let (_, url) = fw.closed_history.remove(actual_idx);
        Some(url)
    })
}

fn focus_omnibox(fw: &mut FrameWindow, calls: &mut Vec<DeferredUiCall>) {
    fw.omnibox_focus_seq = fw.omnibox_focus_seq.wrapping_add(1);
    if let Some(ref omni) = fw.native_omnibox {
        calls.push(DeferredUiCall::RequestTextfieldFocus {
            tf: omni.clone(),
            select_all: true,
        });
    } else if let Some(ref tb) = fw.topbar_view {
        calls.push(DeferredUiCall::RequestFocus(tb.clone()));
    }
    publish_window_snapshot(fw);
}

fn focus_command_palette(fw: &mut FrameWindow, calls: &mut Vec<DeferredUiCall>) {
    fw.command_palette_seq = fw.command_palette_seq.wrapping_add(1);
    if let Some(ref tb) = fw.topbar_view {
        calls.push(DeferredUiCall::RequestFocus(tb.clone()));
    } else if let Some(ref omni) = fw.native_omnibox {
        calls.push(DeferredUiCall::RequestTextfieldFocus {
            tf: omni.clone(),
            select_all: true,
        });
    }
    publish_window_snapshot(fw);
}

fn open_find_bar(fw: &mut FrameWindow, calls: &mut Vec<DeferredUiCall>) {
    fw.find.open = true;
    fw.find.focus_seq = fw.find.focus_seq.wrapping_add(1);
    if let Some(ref tb) = fw.topbar_view {
        calls.push(DeferredUiCall::RequestFocus(tb.clone()));
    }
    publish_window_snapshot(fw);
}

fn run_find(
    fw: &mut FrameWindow,
    query: String,
    forward: bool,
    match_case: bool,
    find_next: bool,
    calls: &mut Vec<DeferredUiCall>,
) {
    let trimmed = query.trim();
    fw.find.open = true;
    if trimmed.is_empty() {
        fw.find.query.clear();
        fw.find.count = 0;
        fw.find.active_ordinal = 0;
        if let Some(host) = active_tab_browser(fw).and_then(|b| b.host()) {
            calls.push(DeferredUiCall::StopFind(host));
        }
        publish_window_snapshot(fw);
        return;
    }
    let same = fw.find.query == query;
    fw.find.query = query.clone();
    if let Some(host) = active_tab_browser(fw).and_then(|b| b.host()) {
        calls.push(DeferredUiCall::Find {
            host,
            query,
            forward,
            match_case,
            find_next: find_next && same,
        });
    }
    publish_window_snapshot(fw);
}

fn stop_find(fw: &mut FrameWindow, calls: &mut Vec<DeferredUiCall>) {
    fw.find.open = false;
    fw.find.query.clear();
    fw.find.count = 0;
    fw.find.active_ordinal = 0;
    if let Some(host) = active_tab_browser(fw).and_then(|b| b.host()) {
        calls.push(DeferredUiCall::StopFind(host));
    }
    if let Some(view) = fw
        .active_tab_id
        .and_then(|id| fw.tabs.iter().find(|t| t.id == id))
        .and_then(|t| t.view.as_ref())
    {
        calls.push(DeferredUiCall::RequestFocus(view.clone()));
    }
    publish_window_snapshot(fw);
}

fn focus_active_content(fw: &FrameWindow, calls: &mut Vec<DeferredUiCall>) {
    if fw.tabs.is_empty() {
        return;
    }
    let reader_shown =
        fw.reader_doc.is_some() && fw.reader_view.is_some() && fw.reader_tab_id == fw.active_tab_id;
    if reader_shown {
        if let Some(ref rv) = fw.reader_view {
            calls.push(DeferredUiCall::RequestFocus(rv.clone()));
            return;
        }
    }
    if let Some(view) = fw
        .active_tab_id
        .and_then(|id| fw.tabs.iter().find(|t| t.id == id))
        .and_then(|t| t.view.as_ref())
    {
        calls.push(DeferredUiCall::RequestFocus(view.clone()));
    }
}

pub(crate) fn display_zoom(level: f64) -> i32 {
    (100.0 * 1.2_f64.powf(level)).round() as i32
}

pub(crate) const DEFAULT_ZOOM_PREF: &str = "partition.default_zoom_level";
const PER_HOST_ZOOM_PREF: &str = "partition.per_host_zoom_levels";
pub(crate) const ZOOM_PARTITION: &str = "x";

/// Read the active content host in the calling normal window on the UI thread.
pub(crate) fn active_content_default_zoom(caller_browser_id: i32) -> Option<f64> {
    let (window_id, _, _) = normal_content_tab_owner(caller_browser_id)?;
    let host = WINDOWS.with(|map| {
        active_tab_browser(map.borrow().get(&window_id)?)?.host()
    })?;
    Some(host.default_zoom_level())
}

thread_local! {
    static ZOOM_WATCH: RefCell<Vec<Registration>> = const { RefCell::new(Vec::new()) };
    static ZOOM_REFRESH_PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

wrap_preference_observer! {
    struct FrameZoomObserver;
    impl PreferenceObserver {
        fn on_preference_changed(&self, _name: Option<&CefString>) {
            schedule_zoom_refresh();
        }
    }
}

pub(crate) fn watch_zoom(context: &RequestContext) {
    let mut observer = FrameZoomObserver::new();
    for name in [DEFAULT_ZOOM_PREF, PER_HOST_ZOOM_PREF] {
        let key = CefString::from(name);
        if context.has_preference(Some(&key)) != 0 {
            if let Some(reg) = context.add_preference_observer(Some(&key),Some(&mut observer)) {
                ZOOM_WATCH.with(|watch| watch.borrow_mut().push(reg));
            }
        }
    }
}

fn schedule_zoom_refresh() {
    ZOOM_REFRESH_PENDING.with(|pending| {
        if !pending.replace(true)
            && !ui_thread::post(|| {
                ZOOM_REFRESH_PENDING.with(|p| p.set(false));
                refresh_content_zoom();
            })
        {
            pending.set(false);
        }
    });
}

// A zoom command can update multiple tabs of the same site. Query each host
// in its own context. Chromium owns site overrides, including across wake.
fn refresh_content_zoom() {
    WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        for fw in map.values_mut() {
            let mut changed = false;
            for tab in &mut fw.tabs {
                if tab.sleeping {
                    continue;
                }
                if let Some(host) = tab.host() {
                    let levels = Some((host.zoom_level(), host.default_zoom_level()));
                    changed |= levels != tab.zoom_levels;
                    tab.zoom_levels = levels;
                }
            }
            if changed {
                publish_window_snapshot(fw);
            }
        }
    });
}

fn apply_zoom_step(fw: &mut FrameWindow, delta: i32, reset: bool, calls: &mut Vec<DeferredUiCall>) {
    let Some(tab) = fw.tabs.iter().find(|t| Some(t.id) == fw.active_tab_id) else {
        return;
    };
    if let Some(host) = tab.host() {
        let command = if reset {
            ZoomCommand::RESET
        } else if delta > 0 {
            ZoomCommand::IN
        } else {
            ZoomCommand::OUT
        };
        calls.push(DeferredUiCall::Zoom(host, command));
    }
}

fn toggle_split_view_for_window(window_id: i32) {
    enum SplitPrep {
        Calls(Vec<DeferredUiCall>),
        CreateSplitTab(String),
        None,
    }
    let prep = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(fw) = map.get_mut(&window_id) else {
            return SplitPrep::None;
        };
        let mut calls = Vec::new();
        if fw.split_tab_id.is_some() {
            fw.split_tab_id = None;
            collect_sync_tab_visibility(fw, true, &mut calls);
            publish_window_snapshot(fw);
            persist_window_session(fw, true, false);
            return SplitPrep::Calls(calls);
        }
        let Some(active_id) = fw.active_tab_id else {
            return SplitPrep::None;
        };
        if let Some(other_id) = fw.tabs.iter().find(|t| t.id != active_id).map(|t| t.id) {
            let _ = exit_reader_mode_in_window(fw, &mut calls);
            fw.split_tab_id = Some(other_id);
            wake_tab_if_sleeping(fw, other_id, &mut calls);
            collect_sync_tab_visibility(fw, false, &mut calls);
            publish_window_snapshot(fw);
            persist_window_session(fw, true, false);
            return SplitPrep::Calls(calls);
        }
        let target = if fw.is_private {
            "about:blank".to_string()
        } else {
            config::shell_new_tab_url()
        };
        SplitPrep::CreateSplitTab(target)
    });

    match prep {
        SplitPrep::Calls(calls) => exec_ui_calls(calls),
        SplitPrep::CreateSplitTab(url) => {
            if let Some(new_id) = add_tab_to_window(window_id, &url, false) {
                let calls = WINDOWS.with(|map| {
                    let mut map = map.borrow_mut();
                    let Some(fw) = map.get_mut(&window_id) else {
                        return Vec::new();
                    };
                    let mut calls = Vec::new();
                    let _ = exit_reader_mode_in_window(fw, &mut calls);
                    fw.split_tab_id = Some(new_id);
                    collect_sync_tab_visibility(fw, false, &mut calls);
                    publish_window_snapshot(fw);
                    persist_window_session(fw, true, false);
                    calls
                });
                exec_ui_calls(calls);
            }
        }
        SplitPrep::None => {}
    }
}

pub(crate) fn toggle_split_for_browser(browser_id: i32) -> bool {
    if !enabled() || is_chrome_browser(browser_id) {
        return false;
    }
    let Some(wid) = window_for_browser(browser_id) else {
        return false;
    };
    toggle_split_view_for_window(wid);
    true
}

pub(crate) fn open_link_in_split_for_browser(browser_id: i32, raw_url: &str) -> bool {
    if !enabled() || is_chrome_browser(browser_id) {
        return false;
    }
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_URL_BYTES
        || trimmed.chars().any(char::is_control)
        || !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
    {
        return false;
    }
    let Some(wid) = window_for_browser(browser_id) else {
        return false;
    };
    let Some(new_id) = add_tab_to_window(wid, trimmed, false) else {
        return false;
    };
    let calls = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(fw) = map.get_mut(&wid) else {
            return Vec::new();
        };
        let mut calls = Vec::new();
        let _ = exit_reader_mode_in_window(fw, &mut calls);
        fw.split_tab_id = Some(new_id);
        collect_sync_tab_visibility(fw, false, &mut calls);
        publish_window_snapshot(fw);
        persist_window_session(fw, true, false);
        calls
    });
    exec_ui_calls(calls);
    true
}

pub(crate) fn open_link_in_private_window(raw_url: &str) -> bool {
    if !enabled() {
        return false;
    }
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_URL_BYTES
        || trimmed.chars().any(char::is_control)
        || !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
    {
        return false;
    }
    let client = CLIENT_FACTORY.with(|c| c.borrow().clone());
    let ctx = CONTEXT_FACTORY.with(|c| c.borrow().clone());
    create_window_internal(trimmed, client, ctx, true, false)
}

fn swap_split_panes(fw: &mut FrameWindow, calls: &mut Vec<DeferredUiCall>) {
    let (Some(act), Some(spl)) = (fw.active_tab_id, fw.split_tab_id) else {
        return;
    };
    if act == spl {
        return;
    }
    let now_ms = unix_ms_now();
    fw.prev_active_tab_id = Some(act);
    fw.active_tab_id = Some(spl);
    fw.split_tab_id = Some(act);
    touch_mru_tab(fw, spl);
    wake_tab_if_sleeping(fw, spl, calls);
    for tab in &mut fw.tabs {
        if tab.id == act || tab.id == spl {
            tab.last_active_ms = now_ms;
        }
    }
    collect_sync_tab_visibility(fw, true, calls);
    publish_window_snapshot(fw);
    persist_window_session(fw, true, false);
}

fn move_tab_in_window(fw: &mut FrameWindow, tab_id: i32, to_index: usize) {
    let Some(from) = fw.tabs.iter().position(|t| t.id == tab_id) else {
        return;
    };
    let is_pinned = fw.tabs[from].pinned;
    let pinned_count = fw.tabs.iter().filter(|t| t.pinned).count();
    let tab = fw.tabs.remove(from);
    let clamped = if is_pinned {
        to_index.min(pinned_count.saturating_sub(1))
    } else {
        to_index.clamp(pinned_count, fw.tabs.len())
    };
    fw.tabs.insert(clamped, tab);
    publish_window_snapshot(fw);
    persist_window_session(fw, true, false);
}

fn execute_accelerator(window_id: i32, command_id: i32) -> bool {
    if (ACCEL_EXT_BASE..=ACCEL_EXT_LAST).contains(&command_id) {
        if SHORTCUT_RECORDING_BROWSER.load(Ordering::Acquire) != 0 {
            return false;
        }
        let extension = EXT_ACCEL_MAP.with(|map| {
            map.borrow().get(&window_id)?.get(&command_id).cloned()
        });
        return extension.is_some_and(|id| execute_extension_action(window_id, &id));
    }
    if command_id == ACCEL_NEW_WINDOW {
        let client = CLIENT_FACTORY.with(|c| c.borrow().clone());
        let ctx = CONTEXT_FACTORY.with(|c| c.borrow().clone());
        return create_window(&config::shell_new_tab_url(), client, ctx);
    }
    if command_id == ACCEL_NEW_PRIVATE_WINDOW {
        let client = CLIENT_FACTORY.with(|c| c.borrow().clone());
        let ctx = CONTEXT_FACTORY.with(|c| c.borrow().clone());
        return create_private_window(client, ctx);
    }
    if command_id == ACCEL_NEW_TAB {
        let target = WINDOWS.with(|map| {
            map.borrow().get(&window_id).map(|fw| {
                if fw.is_private {
                    "about:blank".to_string()
                } else {
                    config::shell_new_tab_url()
                }
            })
        });
        return target.is_some_and(|u| add_ordinary_tab(window_id, &u, true).is_some());
    }
    if command_id == ACCEL_REOPEN_TAB {
        if let Some(url) = take_closed_history_url(window_id, 0) {
            let _ = add_tab_to_window(window_id, &url, true);
        }
        return true;
    }
    if command_id == ACCEL_TOGGLE_SPLIT {
        toggle_split_view_for_window(window_id);
        return true;
    }

    let (handled, calls) = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(fw) = map.get_mut(&window_id) else {
            return (false, Vec::new());
        };
        let mut calls = Vec::new();
        let ok = match command_id {
            ACCEL_CLOSE_TAB => {
                if let Some(tid) = fw.active_tab_id {
                    prepare_close_tab(fw, tid, &mut calls);
                }
                true
            }
            ACCEL_NEXT_TAB => {
                switch_relative_tab(fw, 1, &mut calls);
                true
            }
            ACCEL_PREV_TAB => {
                switch_relative_tab(fw, -1, &mut calls);
                true
            }
            ACCEL_SWITCH_PREV_TAB => {
                if let Some(prev) = switch_prev_mru_tab_id(fw) {
                    set_active_tab(fw, prev, &mut calls);
                }
                true
            }
            ACCEL_FOCUS_OMNIBOX => {
                focus_omnibox(fw, &mut calls);
                true
            }
            ACCEL_COMMAND_BAR | ACCEL_DEVICE_SEARCH => {
                focus_command_palette(fw, &mut calls);
                true
            }
            ACCEL_DISMISS_OVERLAY => {
                fw.overlay_close_seq = fw.overlay_close_seq.wrapping_add(1);
                if exit_reader_mode_in_window(fw, &mut calls) {
                    collect_sync_tab_visibility(fw, true, &mut calls);
                }
                if fw.find.open {
                    stop_find(fw, &mut calls);
                } else {
                    publish_window_snapshot(fw);
                }
                true
            }
            ACCEL_OPEN_MINI_POPUP => {
                if !fw.is_private && !fw.closing && profile_controls().mini_popup_enabled {
                    calls.push(DeferredUiCall::OpenMiniPopup);
                }
                true
            }
            ACCEL_RELOAD | ACCEL_RELOAD_F5 => {
                let reader_exited = exit_reader_mode_in_window(fw, &mut calls);
                let woke = fw
                    .active_tab_id
                    .is_some_and(|aid| wake_tab_if_sleeping(fw, aid, &mut calls));
                if reader_exited {
                    collect_sync_tab_visibility(fw, true, &mut calls);
                    publish_window_snapshot(fw);
                }
                if woke {
                    publish_window_snapshot(fw);
                    persist_window_session(fw, false, false);
                } else if let Some(b) = active_tab_browser(fw) {
                    calls.push(DeferredUiCall::Reload(b));
                }
                true
            }
            ACCEL_BACK => {
                if exit_reader_mode_in_window(fw, &mut calls) {
                    collect_sync_tab_visibility(fw, true, &mut calls);
                    publish_window_snapshot(fw);
                }
                if let Some(b) = active_tab_browser(fw) {
                    calls.push(DeferredUiCall::GoBack(b));
                }
                true
            }
            ACCEL_FORWARD => {
                if exit_reader_mode_in_window(fw, &mut calls) {
                    collect_sync_tab_visibility(fw, true, &mut calls);
                    publish_window_snapshot(fw);
                }
                if let Some(b) = active_tab_browser(fw) {
                    calls.push(DeferredUiCall::GoForward(b));
                }
                true
            }
            ACCEL_TOGGLE_SIDEBAR | ACCEL_TOGGLE_SIDEBAR_BS => {
                set_sidebar_collapsed_in_window(fw, !fw.sidebar_collapsed, &mut calls);
                true
            }
            ACCEL_TOGGLE_SIDEPANEL => {
                if !fw.is_private {
                    set_sidepanel_open_in_window(fw, !fw.sidepanel_open, &mut calls);
                }
                true
            }
            ACCEL_SWITCH_SPLIT_PANE => {
                swap_split_panes(fw, &mut calls);
                true
            }
            ACCEL_FIND => {
                open_find_bar(fw, &mut calls);
                true
            }
            ACCEL_FIND_NEXT => {
                if fw.find.query.trim().is_empty() {
                    open_find_bar(fw, &mut calls);
                } else {
                    let q = fw.find.query.clone();
                    run_find(fw, q, true, false, true, &mut calls);
                }
                true
            }
            ACCEL_FIND_PREV => {
                if fw.find.query.trim().is_empty() {
                    open_find_bar(fw, &mut calls);
                } else {
                    let q = fw.find.query.clone();
                    run_find(fw, q, false, false, true, &mut calls);
                }
                true
            }
            ACCEL_ZOOM_IN | ACCEL_ZOOM_IN_NUM => {
                apply_zoom_step(fw, 1, false, &mut calls);
                true
            }
            ACCEL_ZOOM_OUT | ACCEL_ZOOM_OUT_NUM => {
                apply_zoom_step(fw, -1, false, &mut calls);
                true
            }
            ACCEL_ZOOM_RESET | ACCEL_ZOOM_RESET_NUM => {
                apply_zoom_step(fw, 0, true, &mut calls);
                true
            }
            ACCEL_PRINT => {
                if let Some(host) = active_tab_browser(fw).and_then(|b| b.host()) {
                    calls.push(DeferredUiCall::Print(host));
                }
                true
            }
            ACCEL_FULLSCREEN => {
                let next = !fw.fullscreen;
                fw.fullscreen = next;
                calls.push(DeferredUiCall::SetFullscreen(fw.window.clone(), next));
                publish_window_snapshot(fw);
                true
            }
            ACCEL_DEVTOOLS => {
                let allow = fw
                    .active_tab_id
                    .and_then(|aid| fw.tabs.iter().find(|t| t.id == aid))
                    .is_some_and(|t| allow_devtools_for_url(&t.url));
                if allow {
                    if let Some(host) = active_tab_browser(fw).and_then(|b| b.host()) {
                        calls.push(DeferredUiCall::ShowDevTools(host));
                    }
                }
                true
            }
            ACCEL_TAB_1..=ACCEL_TAB_9 => {
                let idx = (command_id - ACCEL_TAB_1) as usize;
                let target_id = if command_id == ACCEL_TAB_9 {
                    fw.tabs.last().map(|t| t.id)
                } else {
                    fw.tabs.get(idx).map(|t| t.id)
                };
                if let Some(id) = target_id {
                    set_active_tab(fw, id, &mut calls);
                }
                true
            }
            _ => false,
        };
        (ok, calls)
    });
    exec_ui_calls(calls);
    handled
}

fn active_tab_browser(fw: &FrameWindow) -> Option<Browser> {
    fw.active_tab_id
        .and_then(|tid| fw.tabs.iter().find(|t| t.id == tid))
        .and_then(|t| t.browser())
}

// ---------------------------------------------------------------- Delegates

fn pane_preferred_size(
    role: PaneRole,
    sidebar_w: i32,
    sidepanel_w: i32,
    bm_open: bool,
) -> Size {
    let topbar_h = TOPBAR_HEIGHT_DIP + if bm_open { BOOKMARKS_BAR_HEIGHT_DIP } else { 0 };
    // CEF's CefViewView::CalculatePreferredSize treats any size with width <= 0 or
    // height <= 0 as empty (gfx::Size::IsEmpty()) and falls back to WebView's default
    // sizing, collapsing Topbar to 0x0 and letting Sidebar swallow the whole window.
    // Return strictly positive width & height for every pane; BoxLayout STRETCH/flex
    // expands the flexible axis.
    match role {
        PaneRole::Sidebar => Size {
            width: sidebar_w.max(1),
            height: 1,
        },
        PaneRole::Topbar => Size {
            width: 1,
            height: topbar_h.max(1),
        },
        PaneRole::SidePanel => Size {
            width: sidepanel_w.max(1),
            height: 1,
        },
        PaneRole::Reader | PaneRole::Tab(_) => Size {
            width: 1,
            height: 1,
        },
    }
}

fn pane_height_for_width(role: PaneRole, bm_open: bool) -> i32 {
    match role {
        PaneRole::Topbar => {
            (TOPBAR_HEIGHT_DIP + if bm_open { BOOKMARKS_BAR_HEIGHT_DIP } else { 0 }).max(1)
        }
        _ => 0,
    }
}

wrap_browser_view_delegate! {
    struct NaruPaneBrowserViewDelegate {
        window_id: i32,
        role: PaneRole,
    }

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            let (sidebar_w, sidepanel_w) = PANE_WIDTHS.with(|m| {
                m.try_borrow()
                    .ok()
                    .and_then(|map| map.get(&self.window_id).copied())
                    .unwrap_or((SIDEBAR_WIDTH_DIP, SIDEPANEL_WIDTH_DIP))
            });
            let bm_open = TOPBAR_BM_VISIBLE.with(|m| {
                m.try_borrow()
                    .ok()
                    .and_then(|map| map.get(&self.window_id).copied())
                    .unwrap_or(false)
            });
            pane_preferred_size(self.role, sidebar_w, sidepanel_w, bm_open)
        }

        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            let (sidebar_w, sidepanel_w) = PANE_WIDTHS.with(|m| {
                m.try_borrow()
                    .ok()
                    .and_then(|map| map.get(&self.window_id).copied())
                    .unwrap_or((SIDEBAR_WIDTH_DIP, SIDEPANEL_WIDTH_DIP))
            });
            let bm_open = TOPBAR_BM_VISIBLE.with(|m| {
                m.try_borrow()
                    .ok()
                    .and_then(|map| map.get(&self.window_id).copied())
                    .unwrap_or(false)
            });
            pane_preferred_size(self.role, sidebar_w, sidepanel_w, bm_open)
        }

        fn height_for_width(
            &self,
            _view: Option<&mut View>,
            _width: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let bm_open = TOPBAR_BM_VISIBLE.with(|m| {
                m.try_borrow()
                    .ok()
                    .and_then(|map| map.get(&self.window_id).copied())
                    .unwrap_or(false)
            });
            pane_height_for_width(self.role, bm_open)
        }
    }

    impl BrowserViewDelegate {
        fn on_browser_created(
            &self,
            _browser_view: Option<&mut BrowserView>,
            browser: Option<&mut Browser>,
        ) {
            let Some(browser) = browser else {
                return;
            };
            let browser_id = browser.identifier();
            let window_id = self.window_id;
            match self.role {
                PaneRole::Sidebar | PaneRole::Topbar | PaneRole::SidePanel | PaneRole::Reader => {
                    let mut lock = shared_lock();
                    lock.chrome_browsers.insert(browser_id);
                    lock.browser_to_window.insert(browser_id, window_id);
                    drop(lock);
                    crate::tabs::remove(browser_id);
                    crate::rt_engine::closed(browser_id);
                }
                PaneRole::Tab(tab_id) => {
                    {
                        let mut lock = shared_lock();
                        lock.browser_to_window.insert(browser_id, window_id);
                    }
                    let mut agent_marker = None;
                    let mut agent_popup_opener = None;
                    let ok = WINDOWS.with(|map| {
                        let Ok(mut map) = map.try_borrow_mut() else {
                            return false;
                        };
                        if let Some(fw) = map.get_mut(&window_id) {
                            if let Some(tab) = fw.tabs.iter_mut().find(|t| t.id == tab_id) {
                                if !tab.sleeping {
                                    tab.browser_id = Some(browser_id);
                                }
                                agent_marker = tab.agent_marker;
                                agent_popup_opener = tab.agent_popup_opener.clone();
                            }
                            publish_window_snapshot(fw);
                        }
                        true
                    });
                    if !ok {
                        let _ = ui_thread::post(move || backfill_window_browser_ids(window_id));
                    } else {
                        if let Some(marker) = agent_marker {
                            crate::rt_engine::register_native_agent_tab(browser_id, marker);
                        }
                        if let Some((opener_bid, popup_url)) = agent_popup_opener {
                            crate::rt_engine::register_native_agent_popup(
                                browser_id,
                                opener_bid,
                                popup_url,
                            );
                        }
                    }
                    schedule_zoom_refresh();
                }
            }
        }

        fn browser_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProfileActivation {
    Excluded,
    ShowingCliWindow,
    AwaitingDeactivation,
    Ordinary,
}

impl ProfileActivation {
    fn for_window(private: bool, app: bool, cli_startup: bool) -> Self {
        if private || app {
            Self::Excluded
        } else if cli_startup {
            Self::ShowingCliWindow
        } else {
            Self::Ordinary
        }
    }

    fn after_cli_show(active: bool) -> Self {
        // The cold host can focus its first window itself inside show/maximize.
        // If it took focus, wait for the next genuine activation of that window.
        if active { Self::AwaitingDeactivation } else { Self::Ordinary }
    }

    fn should_record(state: &Cell<Self>, active: bool) -> bool {
        if !active && state.get() == Self::AwaitingDeactivation {
            state.set(Self::Ordinary);
        }
        active && state.get() == Self::Ordinary
    }
}

// The family lock can be held by a different browser process. Keep its wait
// off the UI thread and capture the activation time before posting the task.
wrap_task! {
    struct RecordBrowserActivation {
        activated_at: std::time::SystemTime,
    }

    impl Task {
        fn execute(&self) {
            let result = naru_browser::profile_family::Family::of(&config::get().profile_dir)
                .and_then(|family| family.record_browser_activation(self.activated_at));
            if let Err(error) = result {
                config::host_log(&format!("frame: could not save browser activation: {error}"));
            }
        }
    }
}

wrap_window_delegate! {
    struct NaruFrameWindowDelegate {
        window_id: i32,
        activation: Rc<Cell<ProfileActivation>>,
        payload: Rc<RefCell<Option<WindowBuildPayload>>>,
    }

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: DEFAULT_WINDOW_WIDTH,
                height: DEFAULT_WINDOW_HEIGHT,
            }
        }
    }

    impl PanelDelegate {}

    impl WindowDelegate {
        fn on_window_created(&self, window: Option<&mut Window>) {
            let Some(window) = window.cloned() else {
                return;
            };
            let Some(mut payload) = self.payload.borrow_mut().take() else {
                return;
            };

            let root_settings = box_layout_settings(
                true,
                Insets { top: 0, left: 0, bottom: 0, right: 0 },
                0,
            );
            let root_layout = window.set_to_box_layout(Some(&root_settings));

            let Some(right_column) = panel_create(None) else {
                return;
            };
            let right_settings = box_layout_settings(
                false,
                Insets { top: 0, left: 0, bottom: 0, right: 0 },
                0,
            );
            let right_layout = right_column.set_to_box_layout(Some(&right_settings));

            let Some(workspace_row) = panel_create(None) else {
                return;
            };
            let workspace_settings = box_layout_settings(
                true,
                Insets {
                    top: 0,
                    left: 0,
                    bottom: CANVAS_GAP_DIP,
                    right: CANVAS_GAP_DIP,
                },
                WORKSPACE_BETWEEN_GAP_DIP,
            );
            let workspace_layout = workspace_row.set_to_box_layout(Some(&workspace_settings));

            let _ = payload.content_deck.set_to_fill_layout();
            let _ = payload.split_deck.set_to_fill_layout();
            let Some(sidebar_slot) = panel_create(None) else {
                return;
            };
            let _ = sidebar_slot.set_to_fill_layout();
            let Some((left_splitter, left_splitter_line)) =
                native_chrome::make_splitter_panel(LEFT_SPLITTER_WIDTH_DIP)
            else {
                return;
            };
            let Some((right_splitter, right_splitter_line)) =
                native_chrome::make_splitter_panel(RIGHT_SPLITTER_WIDTH_DIP)
            else {
                return;
            };
            let Some(sidepanel_slot) = panel_create(None) else {
                return;
            };
            let _ = sidepanel_slot.set_to_fill_layout();

            let sp_open = !payload.is_private && payload.initial_state.sidepanel_open;
            let saved_bounds = payload.initial_state.clone();
            let split_active = payload.split_tab_id.is_some();
            let split_r = frame_session::clamp_split_ratio(saved_bounds.split_ratio);

            // Build setup call list BEFORE inserting `fw` into WINDOWS so WINDOWS is NEVER borrowed during add_child_view.
            let mut setup_calls: Vec<DeferredUiCall> = Vec::new();
            let drag_collapsed = payload.initial_state.sidebar_collapsed;
            if let Some(ref sb) = payload.sidebar_view {
                setup_calls.push(DeferredUiCall::AddChild {
                    parent: sidebar_slot.clone(),
                    view: View::from(sb),
                    visible: Some(!drag_collapsed),
                });
            }
            if let Some(ref sp) = payload.sidepanel_view {
                setup_calls.push(DeferredUiCall::AddChild {
                    parent: sidepanel_slot.clone(),
                    view: View::from(sp),
                    visible: Some(sp_open),
                });
            }
            for tab in &mut payload.tabs {
                let want_split = payload.split_tab_id == Some(tab.id);
                let visible = Some(tab.id) == Some(payload.active_tab_id) || want_split;
                tab.in_split_deck = want_split;
                if let Some(ref view) = tab.view {
                    setup_calls.push(DeferredUiCall::AddChild {
                        parent: if want_split {
                            payload.split_deck.clone()
                        } else {
                            payload.content_deck.clone()
                        },
                        view: View::from(view),
                        visible: Some(visible),
                    });
                }
            }

            setup_calls.push(DeferredUiCall::AddChild {
                parent: workspace_row.clone(),
                view: View::from(&payload.content_deck),
                visible: None,
            });
            setup_calls.push(DeferredUiCall::AddChild {
                parent: workspace_row.clone(),
                view: View::from(&payload.split_deck),
                visible: Some(split_active),
            });
            setup_calls.push(DeferredUiCall::AddChild {
                parent: workspace_row.clone(),
                view: View::from(&right_splitter),
                visible: Some(sp_open),
            });
            setup_calls.push(DeferredUiCall::AddChild {
                parent: workspace_row.clone(),
                view: View::from(&sidepanel_slot),
                visible: Some(sp_open),
            });
            let (left_flex, right_flex) = if split_active {
                (split_r, 100 - split_r)
            } else {
                (1, 0)
            };
            if let Some(ref wl) = workspace_layout {
                setup_calls.push(DeferredUiCall::SetFlex {
                    layout: wl.clone(),
                    view: View::from(&payload.content_deck),
                    flex: left_flex,
                });
                setup_calls.push(DeferredUiCall::SetFlex {
                    layout: wl.clone(),
                    view: View::from(&payload.split_deck),
                    flex: right_flex,
                });
                setup_calls.push(DeferredUiCall::SetFlex {
                    layout: wl.clone(),
                    view: View::from(&right_splitter),
                    flex: 0,
                });
                setup_calls.push(DeferredUiCall::SetFlex {
                    layout: wl.clone(),
                    view: View::from(&sidepanel_slot),
                    flex: 0,
                });
            }

            let sb_w = frame_session::clamp_sidebar_width(payload.initial_state.sidebar_width);
            let active_is_start = !split_active
                && payload
                    .tabs
                    .iter()
                    .find(|t| t.id == payload.active_tab_id)
                    .is_some_and(is_start_tab);
            let mut built_native_chrome: Option<native_chrome::NativeChromeUi> = None;
            let (has_native_chrome, native_start_panel, native_omnibox, native_start_input) =
                if let Some(ref tb) = payload.topbar_view {
                    setup_calls.push(DeferredUiCall::AddChild {
                        parent: right_column.clone(),
                        view: View::from(tb),
                        visible: None,
                    });
                    setup_calls.push(DeferredUiCall::AddChild {
                        parent: right_column.clone(),
                        view: View::from(&workspace_row),
                        visible: None,
                    });
                    if let Some(ref rl) = right_layout {
                        setup_calls.push(DeferredUiCall::SetFlex {
                            layout: rl.clone(),
                            view: View::from(tb),
                            flex: 0,
                        });
                        setup_calls.push(DeferredUiCall::SetFlex {
                            layout: rl.clone(),
                            view: View::from(&workspace_row),
                            flex: 1,
                        });
                    }
                    (false, None, None, None)
                } else {
                    let Some(nc) = native_chrome::build_native_chrome(
                        self.window_id,
                        sb_w,
                        payload.is_private,
                        payload.initial_state.dark_theme,
                    ) else {
                        config::host_log("frame: failed to build native chrome UI");
                        return;
                    };
                    setup_calls.push(DeferredUiCall::AddChild {
                        parent: sidebar_slot.clone(),
                        view: View::from(&nc.sidebar_panel),
                        visible: Some(true),
                    });
                    setup_calls.push(DeferredUiCall::AddChild {
                        parent: right_column.clone(),
                        view: View::from(&nc.topbar_panel),
                        visible: None,
                    });
                    setup_calls.push(DeferredUiCall::AddChild {
                        parent: right_column.clone(),
                        view: View::from(&workspace_row),
                        visible: None,
                    });
                    if let Some(ref rl) = right_layout {
                        setup_calls.push(DeferredUiCall::SetFlex {
                            layout: rl.clone(),
                            view: View::from(&nc.topbar_panel),
                            flex: 0,
                        });
                        setup_calls.push(DeferredUiCall::SetFlex {
                            layout: rl.clone(),
                            view: View::from(&workspace_row),
                            flex: 1,
                        });
                    }
                    setup_calls.push(DeferredUiCall::AddChild {
                        parent: payload.content_deck.clone(),
                        view: View::from(&nc.start_panel),
                        visible: Some(active_is_start),
                    });
                    let sp = nc.start_panel.clone();
                    let omni = nc.omnibox.clone();
                    let si = nc.start_input.clone();
                    built_native_chrome = Some(nc);
                    (true, Some(sp), Some(omni), Some(si))
                };

            let title = if payload.is_private {
                format!("{} (비공개)", branding::PRODUCT_NAME)
            } else {
                branding::PRODUCT_NAME.to_string()
            };
            window.set_title(Some(&CefString::from(title.as_str())));
            if let Some(mut icon) = load_window_icon() {
                window.set_window_icon(Some(&mut icon));
                window.set_window_app_icon(Some(&mut icon));
            }
            register_accelerators(self.window_id, &window, !payload.is_private && !payload.is_app_window);

            apply_frame_colors(
                &window,
                &payload.content_deck,
                &payload.split_deck,
                &[&left_splitter, &right_splitter],
                &[&left_splitter_line, &right_splitter_line],
                payload.is_private,
                payload.initial_state.dark_theme,
            );

            let sidebar_slot_ref = sidebar_slot.clone();
            let left_splitter_ref = left_splitter.clone();
            let left_splitter_line_ref = left_splitter_line.clone();
            let right_splitter_ref = right_splitter.clone();
            let right_splitter_line_ref = right_splitter_line.clone();
            let content_deck_ref = payload.content_deck.clone();
            let split_deck_ref = payload.split_deck.clone();
            let sp_w = frame_session::clamp_sidepanel_width(payload.initial_state.sidepanel_width);
            set_pane_widths_cache(self.window_id, sb_w, sp_w);
            set_topbar_bookmarks_bar_cache(
                self.window_id,
                !payload.is_private && payload.initial_state.bookmarks_bar_visible,
            );
            let display_scale_milli = query_window_scale_milli(&window);
            let width = saved_bounds.width.clamp(720, 3840);
            let height = saved_bounds.height.clamp(520, 2160);
            let drag_sb_width = sb_w;
            let regions = if has_native_chrome {
                Vec::new()
            } else {
                default_drag_regions(width, drag_collapsed, drag_sb_width)
            };
            let now_ms = unix_ms_now();
            let fw = FrameWindow {
                window_id: self.window_id,
                is_private: payload.is_private,
                is_app_window: payload.is_app_window,
                display_scale_milli,
                closing: false,
                window: window.clone(),
                root_layout: root_layout.clone(),
                workspace_layout,
                sidebar_slot,
                left_splitter,
                left_splitter_line,
                sidebar_view: payload.sidebar_view,
                topbar_view: payload.topbar_view,
                has_native_chrome,
                native_sync_pending: Cell::new(false),
                native_start_ask_mode: false,
                native_start_panel,
                native_omnibox,
                native_start_input,
                content_deck: payload.content_deck,
                split_deck: payload.split_deck,
                right_splitter,
                right_splitter_line,
                sidepanel_slot,
                sidepanel_view: payload.sidepanel_view,
                reader_view: None,
                reader_doc: None,
                reader_tab_id: None,
                reader_generation: 0,
                chrome_request_context: payload.chrome_request_context,
                content_request_context: payload.content_request_context,
                client: payload.client,
                extension_popups: Vec::new(),
                sidebar_collapsed: payload.initial_state.sidebar_collapsed,
                sidepanel_open: sp_open,
                dark_theme: payload.initial_state.dark_theme,
                bookmarks_bar_visible: payload.initial_state.bookmarks_bar_visible,
                sidebar_width: sb_w,
                sidepanel_width: sp_w,
                split_ratio: split_r,
                maximized: payload.initial_state.maximized,
                fullscreen: false,
                tabs: payload.tabs,
                mru_tab_ids: Vec::new(),
                tab_groups: payload.tab_groups,
                active_tab_id: Some(payload.active_tab_id),
                prev_active_tab_id: None,
                split_tab_id: payload.split_tab_id,
                closed_history: Vec::new(),
                omnibox_focus_seq: 0,
                command_palette_seq: 0,
                overlay_close_seq: 0,
                find: FindSnapshot::default(),
                custom_drag_regions: false,
                last_window_size: None,
                applied_drag_regions: regions.clone(),
                bounds_persist_scheduled: false,
                last_bounds_event_at: None,
                last_persisted_at: None,
                session_persist_scheduled: false,
                last_session_dirty_at: None,
                sidebar_collapsed_at_ms: drag_collapsed.then_some(now_ms),
                sidepanel_closed_at_ms: (!sp_open).then_some(now_ms),
                pending_workspace_replace: None,
                login_save_hint: None,
                pending_selection_prompt: None,
                sidepanel_pending_prompt: false,
            };
            let mut fw = fw;
            touch_mru_tab(&mut fw, payload.active_tab_id);
            publish_window_snapshot(&fw);

            // Insert `fw` into WINDOWS BEFORE mounting BrowserViews or calling show() (HIGH-4 fix).
            WINDOWS.with(|map| {
                map.borrow_mut().insert(self.window_id, fw);
            });
            if let Some(nc) = built_native_chrome {
                NATIVE_CHROME.with(|map| {
                    map.borrow_mut().insert(self.window_id, nc);
                });
            }
            ACTIVE_WINDOW.with(|a| *a.borrow_mut() = Some(self.window_id));

            // Add sidebar_slot + left_splitter + right_column directly to Window while WINDOWS is unborrowed.
            let mut side_as_view = View::from(&sidebar_slot_ref);
            side_as_view.set_visible(i32::from(!drag_collapsed));
            window.add_child_view(Some(&mut side_as_view));
            let mut lsplit_as_view = View::from(&left_splitter_ref);
            lsplit_as_view.set_visible(i32::from(!drag_collapsed));
            window.add_child_view(Some(&mut lsplit_as_view));
            let mut right_as_view = View::from(&right_column);
            window.add_child_view(Some(&mut right_as_view));
            if let Some(ref rl) = root_layout {
                let mut s_v = View::from(&sidebar_slot_ref);
                rl.set_flex_for_view(Some(&mut s_v), 0);
                let mut ls_v = View::from(&left_splitter_ref);
                rl.set_flex_for_view(Some(&mut ls_v), 0);
                let mut r_v = View::from(&right_column);
                rl.set_flex_for_view(Some(&mut r_v), 1);
            }

            exec_ui_calls(setup_calls);
            backfill_window_browser_ids(self.window_id);

            let bounds = match (saved_bounds.x, saved_bounds.y) {
                (Some(x), Some(y)) => {
                    let candidate = Rect { x, y, width, height };
                    if let Some(disp) = display_get_matching_bounds(Some(&candidate), 0) {
                        let work = disp.work_area();
                        if work.width >= 320 && work.height >= 240 {
                            Some(clamp_bounds_against_work_area(x, y, width, height, work))
                        } else if (-32768..=32768).contains(&x) && (-32768..=32768).contains(&y) {
                            Some(candidate)
                        } else {
                            None
                        }
                    } else if (-32768..=32768).contains(&x) && (-32768..=32768).contains(&y) {
                        Some(candidate)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            exec_ui_calls(vec![DeferredUiCall::ShowWindowInitial {
                window: window.clone(),
                bounds,
                size: Size { width, height },
                maximized: saved_bounds.maximized,
                regions,
            }]);
            let recolor_dark = saved_bounds.dark_theme;
            apply_frame_colors(
                &window,
                &content_deck_ref,
                &split_deck_ref,
                &[&left_splitter_ref, &right_splitter_ref],
                &[&left_splitter_line_ref, &right_splitter_line_ref],
                payload.is_private,
                recolor_dark,
            );
            let recolor_call = DeferredUiCall::ApplyFrameColors {
                window: window.clone(),
                content_deck: content_deck_ref,
                split_deck: split_deck_ref,
                left_splitter: left_splitter_ref,
                left_splitter_line: left_splitter_line_ref,
                right_splitter: right_splitter_ref,
                right_splitter_line: right_splitter_line_ref,
                is_private: payload.is_private,
                dark: recolor_dark,
            };
            let _ = ui_thread::post(move || exec_ui_calls(vec![recolor_call]));
            #[cfg(windows)]
            install_pane_resize_subclass(self.window_id, &window);
            if has_native_chrome {
                let wid = self.window_id;
                let _ = ui_thread::post(move || sync_native_chrome(wid));
                ui_thread::post_delayed(40, move || update_native_drag_regions(wid));
            }
            if self.activation.get() == ProfileActivation::ShowingCliWindow {
                self.activation.set(ProfileActivation::after_cli_show(window.is_active() != 0));
            }
        }

        fn on_window_activation_changed(&self, _window: Option<&mut Window>, active: i32) {
            let activated_at = ProfileActivation::should_record(&self.activation, active != 0)
                .then(std::time::SystemTime::now);
            if active != 0 {
                ACTIVE_WINDOW.with(|a| *a.borrow_mut() = Some(self.window_id));
                shared_lock().active_window_id = Some(self.window_id);
                #[cfg(windows)]
                inline_media::schedule_layout();
            }
            if let Some(time) = activated_at {
                let mut task = RecordBrowserActivation::new(time);
                if post_task(ThreadId::FILE_USER_VISIBLE, Some(&mut task)) == 0 {
                    config::host_log("frame: could not schedule browser activation");
                }
            }
        }

        fn on_window_bounds_changed(&self, window: Option<&mut Window>, new_bounds: Option<&Rect>) {
            #[cfg(windows)]
            inline_media::schedule_layout();
            let Some(window) = window else {
                return;
            };
            let (width, height) = new_bounds
                .map(|r| (r.width, r.height))
                .unwrap_or_else(|| {
                    let s = window.size();
                    (s.width, s.height)
                });
            let is_max = window.is_maximized() != 0;
            let is_full = window.is_fullscreen() != 0;
            let scale_milli = query_window_scale_milli(window);
            let (calls, need_persist_timer) = WINDOWS.with(|map| {
                let Ok(mut map) = map.try_borrow_mut() else {
                    return (Vec::new(), false);
                };
                let mut calls = Vec::new();
                let mut need_persist_timer = false;
                if let Some(fw) = map.get_mut(&self.window_id) {
                    let size_changed = fw.last_window_size != Some((width, height));
                    fw.last_window_size = Some((width, height));
                    let state_changed = fw.maximized != is_max || fw.fullscreen != is_full;
                    let scale_changed = scale_milli > 0 && fw.display_scale_milli != scale_milli;
                    fw.maximized = is_max;
                    fw.fullscreen = is_full;
                    if scale_changed {
                        fw.display_scale_milli = scale_milli;
                        collect_relayout_chrome(fw, &mut calls);
                    }
                    if size_changed && !fw.custom_drag_regions {
                        if fw.has_native_chrome {
                            calls.push(DeferredUiCall::UpdateNativeDragRegions(self.window_id));
                        } else {
                            let regions =
                                default_drag_regions(width, fw.sidebar_collapsed, fw.sidebar_width);
                            push_drag_regions_if_changed(fw, regions, &mut calls);
                        }
                    }
                    if state_changed {
                        publish_window_snapshot(fw);
                    }
                    need_persist_timer = schedule_bounds_persist(fw, Instant::now());
                }
                (calls, need_persist_timer)
            });
            if !calls.is_empty() {
                exec_ui_calls(calls);
            }
            if need_persist_timer {
                let wid = self.window_id;
                ui_thread::post_delayed(BOUNDS_PERSIST_DEBOUNCE_MS, move || {
                    flush_debounced_bounds_persist(wid);
                });
            }
        }

        fn on_window_closing(&self, _window: Option<&mut Window>) {
            let wid = self.window_id;
            #[cfg(windows)]
            inline_media::close_window(wid);
            let rec_bid = SHORTCUT_RECORDING_BROWSER.load(Ordering::Acquire);
            let (sync_session, hosts, clear_rec) = WINDOWS.with(|map| {
                let Ok(mut map) = map.try_borrow_mut() else {
                    return (None, Vec::new(), false);
                };
                let Some(fw) = map.get_mut(&wid) else {
                    return (None, Vec::new(), false);
                };
                let clear_rec = rec_bid != 0
                    && (rec_bid < 0 || fw.tabs.iter().any(|t| t.browser_id == Some(rec_bid)));
                let snap = build_session_snapshot(fw);
                fw.closing = true;
                fw.bounds_persist_scheduled = false;
                fw.last_bounds_event_at = None;
                fw.session_persist_scheduled = false;
                fw.last_session_dirty_at = None;
                if let Some(mut pending) = fw.pending_workspace_replace.take() {
                    if let Some(tx) = pending.waiter.take() {
                        let _ = tx.try_send(WorkspaceReplaceOutcome::Cancelled);
                    }
                }
                fw.reader_generation = fw.reader_generation.wrapping_add(1);
                fw.reader_doc = None;
                fw.reader_tab_id = None;
                let mut hosts = Vec::new();
                for bv in [
                    fw.sidebar_view.as_ref(),
                    fw.topbar_view.as_ref(),
                    fw.sidepanel_view.as_ref(),
                    fw.reader_view.as_ref(),
                ]
                .into_iter()
                .flatten()
                {
                    if let Some(browser) = bv.browser() {
                        mark_browser_closing(browser.identifier());
                        if let Some(h) = browser.host() {
                            hosts.push(h);
                        }
                    }
                }
                for tab in &fw.tabs {
                    if let Some(bid) = tab.browser_id {
                        mark_browser_closing(bid);
                    }
                    if let Some(browser) = tab.browser() {
                        mark_browser_closing(browser.identifier());
                        if let Some(h) = browser.host() {
                            hosts.push(h);
                        }
                    }
                }
                for browser in fw.extension_popups.drain(..) {
                    if browser.is_valid() != 0 {
                        mark_browser_closing(browser.identifier());
                        if let Some(host) = browser.host() {
                            hosts.push(host);
                        }
                    }
                }
                (snap, hosts, clear_rec)
            });
            if clear_rec
                && SHORTCUT_RECORDING_BROWSER
                    .compare_exchange(rec_bid, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                reload_shortcuts();
            }

            if let Some((profile_dir, session)) = sync_session {
                if let Err(err) = frame_session::flush_save_sync(&profile_dir, &session) {
                    config::host_log(&format!("frame_session: closing save failed: {err}"));
                }
            }
            exec_ui_calls(vec![DeferredUiCall::CloseBrowsersForce(hosts)]);
        }

        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            let wid = self.window_id;
            EXT_ACCEL_MAP.with(|map| map.borrow_mut().remove(&wid));
            let (removed, next_wid, any_private_remaining) = WINDOWS.with(|map| {
                let Ok(mut map) = map.try_borrow_mut() else {
                    return (None, None, true);
                };
                let removed = map.remove(&wid);
                let next_wid = map
                    .iter()
                    .find(|(_, fw)| !fw.is_private)
                    .map(|(id, _)| *id)
                    .or_else(|| map.keys().next().copied());
                let any_priv = map.values().any(|fw| !fw.closing && fw.is_private);
                (removed, next_wid, any_priv)
            });
            let was_private = removed.as_ref().is_some_and(|w| w.is_private);
            drop(removed);
            NATIVE_CHROME.with(|m| {
                if let Ok(mut map) = m.try_borrow_mut() {
                    map.remove(&wid);
                }
            });
            let _ = ui_thread::post(crate::app::check_quit_when_idle);
            if was_private && !any_private_remaining && crate::tabs::otr_tab_count() == 0 {
                crate::rt_download::cancel_all_off_the_record();
            }
            PANE_WIDTHS.with(|m| {
                if let Ok(mut map) = m.try_borrow_mut() {
                    map.remove(&wid);
                }
            });
            crate::frame_dialogs::clear_for_window(wid);
            ACTIVE_WINDOW.with(|a| {
                let mut cur = a.borrow_mut();
                if *cur == Some(wid) || cur.is_none() {
                    *cur = next_wid;
                }
            });
            {
                let mut lock = shared_lock();
                lock.windows.remove(&wid);
                lock.browser_to_window.retain(|_, w| *w != wid);
                if lock.active_window_id == Some(wid) {
                    lock.active_window_id = next_wid;
                }
                let _ = bump_revision();
            }
        }

        fn is_frameless(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_resize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_maximize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_minimize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_close(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn on_accelerator(&self, _window: Option<&mut Window>, command_id: i32) -> i32 {
            if execute_accelerator(self.window_id, command_id) {
                1
            } else {
                0
            }
        }

        fn window_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }
    }
}

// ---------------------------------------------------------------- Host Hooks

fn encode_downloaded_favicon_png(bytes: &[u8]) -> Option<String> {
    const MAX_FAVICON_PNG_BYTES: usize = 32 * 1024;
    if bytes.is_empty()
        || bytes.len() > MAX_FAVICON_PNG_BYTES
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
    {
        return None;
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(format!("data:image/png;base64,{encoded}"))
}

wrap_download_image_callback! {
    struct NaruDownloadImageCallback {
        tab_id: i32,
        browser_id: i32,
        expected_page_url: String,
        icon_url: String,
    }

    impl DownloadImageCallback {
        fn on_download_image_finished(
            &self,
            _image_url: Option<&CefString>,
            http_status_code: ::std::os::raw::c_int,
            image: Option<&mut Image>,
        ) {
            if !(200..300).contains(&http_status_code) {
                return;
            }
            let Some(img) = image else {
                return;
            };
            let Some(bin) = img.as_png(1.0, 1, None, None) else {
                return;
            };
            let size = bin.size();
            if size == 0 || size > 32 * 1024 {
                return;
            }
            let mut buf = vec![0u8; size];
            let read = bin.data(Some(&mut buf), 0);
            buf.truncate(read);
            let Some(data_url) = encode_downloaded_favicon_png(&buf) else {
                return;
            };
            WINDOWS.with(|map| {
                let Ok(mut map) = map.try_borrow_mut() else {
                    return;
                };
                for fw in map.values_mut() {
                    if fw.is_private {
                        continue;
                    }
                    if let Some(tab) = fw.tabs.iter_mut().find(|t| t.id == self.tab_id) {
                        if tab.browser_id == Some(self.browser_id)
                            && same_origin_url(&tab.url, &self.expected_page_url)
                            && tab.pending_favicon_url.as_deref() == Some(self.icon_url.as_str())
                            && tab.favicon_url.as_deref() != Some(data_url.as_str())
                        {
                            tab.favicon_url = Some(data_url);
                            publish_window_snapshot(fw);
                        }
                        return;
                    }
                }
            });
        }
    }
}

fn same_origin_url(a: &str, b: &str) -> bool {
    let Ok(ua) = url::Url::parse(a) else {
        return a == b;
    };
    let Ok(ub) = url::Url::parse(b) else {
        return false;
    };
    ua.origin() == ub.origin()
}

fn unix_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn ensure_search_engine_loaded(
    lock: &mut SharedSnapshots,
) -> (String, Vec<naru_browser::browser_settings::CustomSearchEngine>) {
    if !lock.search_engine_initialized {
        let loaded = config::try_get().map(|cfg| naru_browser::browser_settings::load(&cfg.profile_dir).0);
        let engine = loaded
            .as_ref()
            .map(|s| s.search_engine.clone())
            .filter(|id| naru_browser::browser_settings::engine_by_id(id).is_some())
            .unwrap_or_else(|| naru_browser::browser_settings::DEFAULT_ENGINE.to_string());
        let custom = loaded.map(|s| s.custom_engines).unwrap_or_default();
        lock.search_engine = engine;
        lock.custom_engines = custom;
        lock.search_engine_initialized = true;
    }
    let id = if lock.search_engine.is_empty() {
        naru_browser::browser_settings::DEFAULT_ENGINE.to_string()
    } else {
        lock.search_engine.clone()
    };
    (id, lock.custom_engines.clone())
}

pub(crate) fn active_search_config() -> (String, Vec<naru_browser::browser_settings::CustomSearchEngine>) {
    let mut lock = shared_lock();
    ensure_search_engine_loaded(&mut lock)
}

/// Reloads `browser-settings.json` after `/v1/browser-settings` mutations and wakes subscribed
/// chrome panes immediately with the updated engine + `!bang` catalog.
pub(crate) fn invalidate_browser_settings_cache() {
    let loaded = config::try_get().map(|cfg| naru_browser::browser_settings::load(&cfg.profile_dir).0);
    let mut lock = shared_lock();
    let engine = loaded
        .as_ref()
        .map(|s| s.search_engine.clone())
        .filter(|id| naru_browser::browser_settings::engine_by_id(id).is_some())
        .unwrap_or_else(|| naru_browser::browser_settings::DEFAULT_ENGINE.to_string());
    let custom = loaded.map(|s| s.custom_engines).unwrap_or_default();
    lock.search_engine = engine;
    lock.custom_engines = custom;
    lock.search_engine_initialized = true;
    drop(lock);
    let _ = bump_revision();
}

fn ensure_history_loaded_unlocked() {
    {
        let lock = shared_lock();
        if lock.history_initialized {
            return;
        }
    }
    let Some(cfg) = config::try_get() else {
        shared_lock().history_initialized = true;
        return;
    };
    let loaded = if cfg.profile_dir.join("history.json").is_file() {
        naru_browser::browser_data::HistoryStore::open(&cfg.profile_dir)
            .ok()
            .map(|store| {
                store
                    .search("", 512)
                    .into_iter()
                    .map(|entry| naru_browser::omnibox::HistorySource {
                        url: entry.url,
                        title: entry.title,
                        visit_count: entry.visit_count,
                        last_visit_ms: entry.last_visited,
                    })
                    .collect::<Vec<_>>()
            })
    } else {
        None
    };
    let mut lock = shared_lock();
    if !lock.history_initialized {
        lock.history_initialized = true;
        if let Some(items) = loaded {
            lock.history_cache = items;
        }
    }
}

fn record_session_history_visit(url: &str, title: &str) {
    let Ok(parsed) = url::Url::parse(url) else {
        return;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return;
    }
    if parsed
        .host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case("naru-api.localhost") || h.eq_ignore_ascii_case("naru.localhost"))
    {
        return;
    }
    let clean_title: String = title
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect::<String>()
        .trim()
        .to_string();
    let now_ms = unix_ms_now();
    ensure_history_loaded_unlocked();
    let mut lock = shared_lock();
    if let Some(existing) = lock.history_cache.iter_mut().find(|h| h.url == url) {
        existing.visit_count = existing.visit_count.saturating_add(1);
        existing.last_visit_ms = now_ms;
        if !clean_title.is_empty() {
            existing.title = clean_title;
        }
    } else {
        if lock.history_cache.len() >= 512 {
            lock.history_cache.pop();
        }
        lock.history_cache.insert(
            0,
            naru_browser::omnibox::HistorySource {
                url: url.to_string(),
                title: if clean_title.is_empty() {
                    initial_title_for_url(url)
                } else {
                    clean_title
                },
                visit_count: 1,
                last_visit_ms: now_ms,
            },
        );
    }
}

fn update_session_history_title(url: &str, title: &str) {
    let clean_title: String = title
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect::<String>()
        .trim()
        .to_string();
    if clean_title.is_empty() {
        return;
    }
    let mut lock = shared_lock();
    if let Some(existing) = lock.history_cache.iter_mut().find(|h| h.url == url) {
        existing.title = clean_title;
    }
}

pub(crate) fn on_browser_favicon_change(browser_id: i32, icon_urls: &[String]) {
    if is_chrome_browser(browser_id) {
        return;
    }
    let mut download_call: Option<DeferredUiCall> = None;
    WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return;
        };
        for fw in map.values_mut() {
            let is_private = fw.is_private;
            if let Some(tab) = fw.tabs.iter_mut().find(|t| t.browser_id == Some(browser_id)) {
                if is_private {
                    let changed = tab.favicon_url.take().is_some()
                        || tab.pending_favicon_url.take().is_some();
                    if changed {
                        publish_window_snapshot(fw);
                    }
                    return;
                }
                let next = icon_urls
                    .iter()
                    .find_map(|u| sanitize_favicon_url_for_tab(u, &tab.url));
                match next {
                    None => {
                        let changed = tab.favicon_url.take().is_some()
                            || tab.pending_favicon_url.take().is_some();
                        if changed {
                            publish_window_snapshot(fw);
                        }
                    }
                    Some(candidate) if candidate.starts_with(config::shell_origin().as_str()) => {
                        tab.pending_favicon_url = None;
                        if tab.favicon_url.as_deref() != Some(candidate.as_str()) {
                            tab.favicon_url = Some(candidate);
                            publish_window_snapshot(fw);
                        }
                    }
                    Some(candidate) => {
                        let already_pending =
                            tab.pending_favicon_url.as_deref() == Some(candidate.as_str());
                        if !already_pending || tab.favicon_url.is_none() {
                            tab.pending_favicon_url = Some(candidate.clone());
                            if let Some(host) = tab.host() {
                                download_call = Some(DeferredUiCall::DownloadFavicon {
                                    host,
                                    tab_id: tab.id,
                                    browser_id,
                                    expected_page_url: tab.url.clone(),
                                    icon_url: candidate,
                                });
                            }
                        }
                    }
                }
                return;
            }
        }
    });
    if let Some(call) = download_call {
        exec_ui_calls(vec![call]);
    }
}

fn apply_address_change_sleep_guard(
    sleeping: &mut bool,
    sleeping_url: &mut Option<String>,
    pending_sleep_blank_navs: &mut u32,
    url: &str,
) -> bool {
    let trimmed_url = url.trim();
    let is_blank = trimmed_url.is_empty() || trimmed_url.eq_ignore_ascii_case("about:blank");
    if is_blank && *pending_sleep_blank_navs > 0 {
        *pending_sleep_blank_navs -= 1;
        return true;
    }
    if *sleeping {
        if is_blank {
            return true;
        }
        if *pending_sleep_blank_navs > 0 {
            // A background redirect committed before the queued sleep about:blank unload:
            // update sleeping_url cleanly while preserving sleeping=true until about:blank arrives.
            *sleeping_url = Some(trimmed_url.to_string());
            return true;
        }
        *sleeping = false;
        *sleeping_url = None;
    }
    false
}

pub(crate) fn on_browser_address_change(browser_id: i32, url: &str) {
    #[cfg(windows)]
    if inline_media::on_address(browser_id, url) {
        return;
    }
    apply_tab_address(browser_id, url);
}

fn apply_tab_address(browser_id: i32, url: &str) {
    if is_chrome_browser(browser_id) {
        return;
    }
    schedule_zoom_refresh();
    if SHORTCUT_RECORDING_BROWSER.load(Ordering::Acquire) == browser_id
        && !url.starts_with(&format!("{}/settings.html", config::shell_origin()))
    {
        set_shortcut_recording_for_browser(Some(browser_id), false);
    }
    let (history_visit, cross_origin_navigated, close_devtools_host, extra_calls) = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return (None, false, None, Vec::new());
        };
        for fw in map.values_mut() {
            let mut matched = false;
            let mut cross_origin = false;
            let mut recorded = None;
            let mut close_dt = None;
            let mut exited_reader_id: Option<i32> = None;
            let mut ui_calls = Vec::new();
            let is_private = fw.is_private;
            if let Some(tab) = fw.tabs.iter_mut().find(|t| t.browser_id == Some(browser_id)) {
                if apply_address_change_sleep_guard(
                    &mut tab.sleeping,
                    &mut tab.sleeping_url,
                    &mut tab.pending_sleep_blank_navs,
                    url,
                ) {
                    return (None, false, None, Vec::new());
                }
                tab.last_active_ms = unix_ms_now();
                if tab.deferred_extension_url.is_some() {
                    let trimmed = url.trim();
                    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
                        return (None, false, None, Vec::new());
                    }
                    tab.deferred_extension_url = None;
                }
                if !allow_devtools_for_url(url) {
                    close_dt = tab.host().filter(|h| h.has_dev_tools() != 0);
                }
                if tab.url != url {
                    if !same_origin_url(&tab.url, url) {
                        tab.favicon_url = None;
                        tab.pending_favicon_url = None;
                        tab.audible = false;
                        cross_origin = true;
                        if fw
                            .login_save_hint
                            .as_ref()
                            .is_some_and(|h| h.tab_id == tab.id)
                        {
                            fw.login_save_hint = None;
                        }
                    }
                    tab.url = url.to_string();
                    if tab.title.is_empty() {
                        tab.title = initial_title_for_url(url);
                    }
                    exited_reader_id = Some(tab.id);
                    matched = true;
                }
                if !is_private {
                    recorded = Some((tab.url.clone(), tab.title.clone()));
                }
            }
            if let Some(tid) = exited_reader_id {
                if (fw.active_tab_id == Some(tid) || fw.reader_tab_id == Some(tid))
                    && exit_reader_mode_in_window(fw, &mut ui_calls)
                {
                    collect_sync_tab_visibility(fw, true, &mut ui_calls);
                }
            }
            if matched || close_dt.is_some() {
                if matched {
                    publish_window_snapshot(fw);
                    persist_window_session(fw, false, false);
                }
                return (recorded, cross_origin, close_dt, ui_calls);
            }
        }
        (None, false, None, Vec::new())
    });
    if !extra_calls.is_empty() {
        exec_ui_calls(extra_calls);
    }
    if let Some(host) = close_devtools_host {
        exec_ui_calls(vec![DeferredUiCall::CloseDevTools(host)]);
    }
    if cross_origin_navigated {
        crate::frame_dialogs::clear_media_permissions_for_browser(browser_id);
        crate::frame_dialogs::clear_auth_for_browser(browser_id);
    }
    if let Some((v_url, v_title)) = history_visit {
        record_session_history_visit(&v_url, &v_title);
    }
}

pub(crate) fn on_browser_title_change(browser_id: i32, title: &str) {
    if inline_media::active(browser_id) {
        return;
    }
    apply_tab_title(browser_id, title);
}

fn apply_tab_title(browser_id: i32, title: &str) {
    if is_chrome_browser(browser_id) {
        return;
    }
    let mut win_title_call = None;
    let history_update = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return None;
        };
        for fw in map.values_mut() {
            let mut updated_active = false;
            let mut effective_active_title: Option<String> = None;
            let mut changed = false;
            let mut updated_url = None;
            let is_private = fw.is_private;
            if let Some(tab) = fw.tabs.iter_mut().find(|t| t.browser_id == Some(browser_id)) {
                if tab.sleeping || tab.pending_sleep_blank_navs > 0 {
                    let trimmed_title = title.trim();
                    if trimmed_title.is_empty() || trimmed_title.eq_ignore_ascii_case("about:blank")
                    {
                        return None;
                    }
                }
                if tab.title != title {
                    tab.title = title.to_string();
                    updated_active = fw.active_tab_id == Some(tab.id);
                    if updated_active {
                        effective_active_title = Some(
                            tab.custom_title
                                .as_deref()
                                .unwrap_or(tab.title.as_str())
                                .to_string(),
                        );
                    }
                    changed = true;
                    if !is_private {
                        updated_url = Some(tab.url.clone());
                    }
                }
            }
            if changed {
                publish_window_snapshot(fw);
                persist_window_session(fw, false, false);
            }
            if updated_active {
                if let Some(eff) = effective_active_title.filter(|t| !t.is_empty()) {
                    let win_title = if is_private {
                        format!("{eff} - {} (비공개)", branding::PRODUCT_NAME)
                    } else {
                        format!("{eff} - {}", branding::PRODUCT_NAME)
                    };
                    win_title_call = Some(DeferredUiCall::WindowTitle(fw.window.clone(), win_title));
                }
            }
            if changed {
                return updated_url;
            }
        }
        None
    });
    if let Some(call) = win_title_call {
        exec_ui_calls(vec![call]);
    }
    if let Some(u) = history_update {
        update_session_history_title(&u, title);
    }
}

pub(crate) fn on_browser_loading_state_change(
    browser_id: i32,
    is_loading: bool,
    can_go_back: bool,
    can_go_forward: bool,
) {
    #[cfg(windows)]
    if inline_media::active(browser_id) {
        inline_media::schedule_refresh(browser_id);
        return;
    }
    apply_tab_loading(browser_id, is_loading, can_go_back, can_go_forward);
}

fn apply_tab_loading(browser_id: i32, is_loading: bool, can_go_back: bool, can_go_forward: bool) {
    if is_chrome_browser(browser_id) {
        return;
    }
    WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return;
        };
        for fw in map.values_mut() {
            let mut changed = false;
            if let Some(tab) = fw.tabs.iter_mut().find(|t| t.browser_id == Some(browser_id)) {
                if tab.sleeping && (tab.pending_sleep_blank_navs > 0 || is_loading) {
                    return;
                }
                if !is_loading && !tab.sleeping && tab.pending_sleep_blank_navs > 0 {
                    tab.pending_sleep_blank_navs = 0;
                }
                if tab.loading != is_loading
                    || tab.can_go_back != can_go_back
                    || tab.can_go_forward != can_go_forward
                {
                    tab.loading = is_loading;
                    tab.can_go_back = can_go_back;
                    tab.can_go_forward = can_go_forward;
                    changed = true;
                }
            }
            if changed {
                publish_window_snapshot(fw);
                return;
            }
        }
    });
}

/// Receives find-in-page match counts from `TabFindHandler::on_find_result`. UI thread.
pub(crate) fn on_find_result(
    browser_id: i32,
    count: i32,
    active_match_ordinal: i32,
    _final_update: bool,
) {
    if is_chrome_browser(browser_id) {
        return;
    }
    WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return;
        };
        for fw in map.values_mut() {
            if let Some(tab) = fw.tabs.iter().find(|t| t.browser_id == Some(browser_id)) {
                if fw.active_tab_id == Some(tab.id) && fw.find.open {
                    fw.find.count = count.max(0);
                    fw.find.active_ordinal = active_match_ordinal.max(0);
                    publish_window_snapshot(fw);
                }
                return;
            }
        }
    });
}

/// Records user normal download progress/completion for the custom topbar toast.
/// Never called for off-the-record (private) or agent-owned downloads.
pub(crate) fn on_download_update_with_url(
    browser_id: i32,
    id: u32,
    file_name: String,
    received_bytes: i64,
    total_bytes: i64,
    state: &'static str,
    url: Option<&str>,
) {
    let is_private_win = {
        let lock = shared_lock();
        lock.browser_to_window
            .get(&browser_id)
            .and_then(|wid| lock.windows.get(wid))
            .is_some_and(|w| w.is_private)
    };
    if is_private_win {
        return;
    }
    let clean_name = file_name
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect::<String>();
    let safe_url = url.and_then(sanitize_http_download_url);
    let paused = state == "paused";
    let can_open_folder = state == "complete";
    let mut lock = shared_lock();
    if let Some(existing) = lock.downloads.iter_mut().find(|d| d.id == id) {
        if !clean_name.is_empty() {
            existing.file_name = clean_name;
        }
        existing.received_bytes = received_bytes.max(0);
        existing.total_bytes = total_bytes;
        existing.state = state;
        existing.paused = paused;
        existing.can_open_folder = can_open_folder;
        if safe_url.is_some() {
            existing.url = safe_url;
        }
    } else {
        lock.downloads.push(DownloadToastSnapshot {
            id,
            file_name: if clean_name.is_empty() {
                "파일".to_string()
            } else {
                clean_name
            },
            received_bytes: received_bytes.max(0),
            total_bytes,
            state,
            paused,
            can_open_folder,
            url: safe_url,
        });
        if lock.downloads.len() > MAX_DOWNLOAD_TOASTS {
            lock.downloads.remove(0);
        }
    }
    let _ = bump_revision();
}

pub(crate) fn update_download_toast_state(id: u32, next_state: &'static str) {
    let mut lock = shared_lock();
    if let Some(existing) = lock.downloads.iter_mut().find(|d| d.id == id) {
        existing.state = next_state;
        existing.paused = next_state == "paused";
        existing.can_open_folder = next_state == "complete";
        let _ = bump_revision();
    }
}

pub(crate) fn should_intercept_do_close_for_tab(
    window_closing: bool,
    tab_count: usize,
    replacing_workspace: bool,
    has_attached_view: bool,
) -> bool {
    !window_closing && has_attached_view && (tab_count > 1 || replacing_workspace)
}

/// Intercepts `CefLifeSpanHandler::DoClose` for Alloy `BrowserView` tabs hosted in a
/// multi-tab `FrameWindow`. Returning `false` (`0`) while the view is still parented to
/// `CefWindow` makes CEF close the entire parent window. When other tabs remain (or a
/// workspace replace is active), we detach only this tab's `BrowserView` on the next UI
/// tick and force-close the now-detached browser so only that tab closes.
pub(crate) fn handle_do_close(browser: &Browser) -> bool {
    let browser_id = browser.identifier();
    let detach_task = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return None;
        };
        for fw in map.values_mut() {
            if fw.closing {
                continue;
            }
            let Some(pos) = fw.tabs.iter().position(|t| {
                t.browser_id == Some(browser_id)
                    || t.browser().is_some_and(|b| b.identifier() == browser_id)
            }) else {
                continue;
            };
            let tab_count = fw.tabs.len();
            let replacing = fw.pending_workspace_replace.is_some();
            let has_view = fw.tabs[pos].view.is_some();
            if !should_intercept_do_close_for_tab(fw.closing, tab_count, replacing, has_view) {
                return None;
            }
            let tab = &mut fw.tabs[pos];
            tab.browser_id = Some(browser_id);
            let old_view = tab.view.take()?;
            let from = if tab.in_split_deck {
                fw.split_deck.clone()
            } else {
                fw.content_deck.clone()
            };
            tab.in_split_deck = false;
            return Some((old_view, from));
        }
        None
    });

    let Some((old_view, from)) = detach_task else {
        return false;
    };

    mark_browser_closing(browser_id);
    let host = browser.host();
    let task_view = old_view.clone();
    let task_from = from.clone();
    let posted = ui_thread::post(move || {
        let mut view = View::from(&task_view);
        task_from.remove_child_view(Some(&mut view));
        drop(view);
        drop(task_view);
        if is_browser_closing(browser_id) {
            if let Some(host) = host {
                if host.has_dev_tools() != 0 {
                    host.close_dev_tools();
                }
                host.close_browser(1);
            }
        }
    });
    if !posted {
        let mut view = View::from(&old_view);
        from.remove_child_view(Some(&mut view));
        drop(view);
        drop(old_view);
        return false;
    }
    true
}

/// Cleans up browser tracking AND removes any closed user tab (`window.close()` / `close_browser(0)`).
pub(crate) fn on_browser_closed(browser_id: i32) {
    #[cfg(windows)]
    inline_media::close(browser_id);
    crate::edit_guard::clear(browser_id);
    clear_browser_closing(browser_id);
    {
        let mut lock = shared_lock();
        lock.chrome_browsers.remove(&browser_id);
        lock.browser_to_window.remove(&browser_id);
    }
    crate::frame_dialogs::clear_for_browser(browser_id);
    if SHORTCUT_RECORDING_BROWSER
        .compare_exchange(browser_id, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        reload_shortcuts();
    }

    let result = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return None;
        };
        for fw in map.values_mut() {
            fw.extension_popups
                .retain(|browser| browser.is_valid() != 0 && browser.identifier() != browser_id);
        }
        let mut calls = Vec::new();
        for fw in map.values_mut() {
            if fw.closing {
                continue;
            }
            let Some(pos) = fw.tabs.iter().position(|t| t.browser_id == Some(browser_id)) else {
                continue;
            };
            let removed = fw.tabs.remove(pos);
            let tab_id = removed.id;
            let replacing = fw.pending_workspace_replace.is_some();
            if !replacing
                && !fw.is_private
                && removed.agent_marker.is_none()
                && removed.agent_popup_opener.is_none()
                && !removed.url.is_empty()
                && !config::is_new_tab_url(&removed.url)
                && !removed.url.starts_with("about:blank")
            {
                fw.closed_history.push((removed.title.clone(), removed.url.clone()));
                if fw.closed_history.len() > MAX_CLOSED_HISTORY {
                    fw.closed_history.remove(0);
                }
            }
            if removed.group_id.as_deref() == Some(AGENT_TAB_GROUP_ID)
                && !fw
                    .tabs
                    .iter()
                    .any(|t| t.group_id.as_deref() == Some(AGENT_TAB_GROUP_ID))
            {
                fw.tab_groups.retain(|g| g.id != AGENT_TAB_GROUP_ID);
            }
            if let Some(old_view) = removed.view {
                let from = if removed.in_split_deck {
                    fw.split_deck.clone()
                } else {
                    fw.content_deck.clone()
                };
                calls.push(DeferredUiCall::DetachView {
                    view: View::from(&old_view),
                    from,
                });
            }
            if fw.split_tab_id == Some(tab_id) {
                fw.split_tab_id = None;
            }
            if fw.prev_active_tab_id == Some(tab_id) {
                fw.prev_active_tab_id = None;
            }
            if fw
                .login_save_hint
                .as_ref()
                .is_some_and(|h| h.tab_id == tab_id)
            {
                fw.login_save_hint = None;
            }
            if fw.reader_tab_id == Some(tab_id) || fw.active_tab_id == Some(tab_id) {
                let _ = exit_reader_mode_in_window(fw, &mut calls);
            }

            if let Some(pending) = fw.pending_workspace_replace.as_mut() {
                pending.closing_queue.retain(|&bid| bid != browser_id);
                if pending.active_closing_browser_id == Some(browser_id) {
                    pending.active_closing_browser_id = None;
                }
                pending.closed_clean_tabs.push(ClosedTabRestoreRecord {
                    url: removed.url,
                    title: removed.title,
                    pinned: removed.pinned,
                    group_id: removed.group_id,
                });
                let mut next_close: Option<(i32, BrowserHost)> = None;
                while let Some(next_bid) = pending.closing_queue.pop_front() {
                    if let Some(host) = fw
                        .tabs
                        .iter()
                        .find(|t| t.browser_id == Some(next_bid))
                        .and_then(|t| t.host())
                    {
                        next_close = Some((next_bid, host));
                        break;
                    }
                }
                if let Some((next_bid, host)) = next_close {
                    pending.active_closing_browser_id = Some(next_bid);
                    calls.push(DeferredUiCall::CloseBrowserGraceful(host));
                    publish_window_snapshot(fw);
                    return Some((calls, None));
                }
                let finished = fw.pending_workspace_replace.take();
                let wid = fw.window_id;
                publish_window_snapshot(fw);
                return Some((calls, finished.map(|p| (wid, p))));
            }

            if fw.tabs.is_empty() {
                fw.active_tab_id = None;
                fw.mru_tab_ids.clear();
                publish_window_snapshot(fw);
                calls.push(DeferredUiCall::CloseWindow(fw.window.clone()));
                return Some((calls, None));
            }
            if fw.active_tab_id == Some(tab_id) {
                let next_idx = pos.min(fw.tabs.len().saturating_sub(1));
                let next_id = fw.tabs.get(next_idx).map(|t| t.id);
                fw.active_tab_id = next_id;
                if let Some(tid) = next_id {
                    wake_tab_if_sleeping(fw, tid, &mut calls);
                }
            }
            prune_mru_tabs(fw);
            collect_sync_tab_visibility(fw, true, &mut calls);
            publish_window_snapshot(fw);
            persist_window_session(fw, true, false);
            return Some((calls, None));
        }
        Some((calls, None))
    });

    match result {
        Some((calls, pending_commit)) => {
            exec_ui_calls(calls);
            if let Some((wid, pending)) = pending_commit {
                let _ = commit_pending_workspace_replace(wid, pending);
            }
        }
        None => {
            let _ = ui_thread::post(move || on_browser_closed(browser_id));
        }
    }
}

/// Opens a tab in a specific window (e.g., Private popup stays inside its Private window). UI thread.
pub(crate) fn open_tab_in_window(window_id: Option<i32>, url: &str, activate: bool) -> bool {
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    let Some(wid) = window_id else {
        return open_tab_in_active_window(url, activate);
    };
    let exists = WINDOWS.with(|map| map.borrow().get(&wid).is_some_and(|fw| !fw.closing));
    if !exists {
        return false;
    }
    if add_tab_to_window(wid, url, activate).is_some() {
        if activate {
            let call = WINDOWS.with(|map| {
                map.borrow()
                    .get(&wid)
                    .map(|fw| DeferredUiCall::ActivateWindow(fw.window.clone()))
            });
            if let Some(c) = call {
                exec_ui_calls(vec![c]);
            }
        }
        true
    } else {
        false
    }
}

/// Opens a hidden background tab inside an existing normal frameless window for agent execution.
/// Never changes `active_tab_id`, never brings the window forward, and groups silently in the sidebar.
pub(crate) fn open_agent_background_tab(
    anchor_browser_id: Option<i32>,
    marker: u64,
    url: &str,
) -> bool {
    insert_agent_hidden_tab(
        anchor_browser_id,
        None,
        url,
        "에이전트 작업 중...",
        Some(marker),
        None,
    )
}

/// Opens a popup link triggered by an active agent tab as a silent background tab tracked for cleanup.
pub(crate) fn open_agent_popup_tab(
    opener_browser_id: i32,
    window_id: Option<i32>,
    url: &str,
) -> bool {
    let title = initial_title_for_url(url);
    insert_agent_hidden_tab(
        Some(opener_browser_id),
        window_id,
        url,
        &title,
        None,
        Some((opener_browser_id, url.to_string())),
    )
}

fn insert_agent_hidden_tab(
    anchor_browser_id: Option<i32>,
    fallback_window_id: Option<i32>,
    url: &str,
    title: &str,
    agent_marker: Option<u64>,
    agent_popup_opener: Option<(i32, String)>,
) -> bool {
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    let anchor_wid = anchor_browser_id
        .and_then(window_for_browser)
        .or(fallback_window_id);
    let active_wid = ACTIVE_WINDOW.with(|a| *a.borrow());
    let params = WINDOWS.with(|map| {
        let map = map.borrow();
        let candidate = anchor_wid
            .and_then(|id| map.get(&id))
            .filter(|fw| !fw.closing && !fw.is_private && !fw.is_app_window)
            .or_else(|| {
                active_wid
                    .and_then(|id| map.get(&id))
                    .filter(|fw| !fw.closing && !fw.is_private && !fw.is_app_window)
            })
            .or_else(|| {
                map.values()
                    .find(|fw| !fw.closing && !fw.is_private && !fw.is_app_window)
            })?;
        if candidate.tabs.len() >= MAX_TABS_PER_WINDOW {
            return None;
        }
        let deck_size = View::from(&candidate.content_deck).size();
        Some((
            candidate.window_id,
            candidate.client.clone(),
            candidate.chrome_request_context.clone(),
            deck_size,
        ))
    });
    let Some((window_id, mut client, mut ctx, deck_size)) = params else {
        return false;
    };

    let tab_id = NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed);
    let mut delegate = NaruPaneBrowserViewDelegate::new(window_id, PaneRole::Tab(tab_id));
    let Some(bv) = browser_view_create(
        client.as_mut(),
        Some(&CefString::from(url)),
        Some(&BrowserSettings::default()),
        None,
        ctx.as_mut(),
        Some(&mut delegate),
    ) else {
        config::host_log("frame: failed to create native agent background tab BrowserView");
        return false;
    };

    let mut abort_host = None;
    let calls = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(fw) = map.get_mut(&window_id).filter(|w| !w.closing) else {
            abort_host = bv.browser().and_then(|b| b.host());
            return Vec::new();
        };
        if !fw.tab_groups.iter().any(|g| g.id == AGENT_TAB_GROUP_ID) {
            fw.tab_groups.push(frame_session::SavedTabGroup {
                id: AGENT_TAB_GROUP_ID.to_string(),
                title: "에이전트".to_string(),
                color: "blue".to_string(),
                collapsed: false,
            });
        }
        fw.tabs.push(FrameTab {
            id: tab_id,
            browser_id: None,
            view: Some(bv.clone()),
            url: url.to_string(),
            title: title.to_string(),
            custom_title: None,
            favicon_url: None,
            pending_favicon_url: None,
            loading: true,
            can_go_back: false,
            can_go_forward: false,
            pinned: false,
            muted: false,
            audible: false,
            zoom_levels: None,
            in_split_deck: false,
            group_id: Some(AGENT_TAB_GROUP_ID.to_string()),
            sleeping: false,
            sleeping_url: None,
            deferred_extension_url: None,
            agent_marker,
            agent_popup_opener,
            last_active_ms: unix_ms_now(),
            pending_sleep_blank_navs: 0,
        });
        let mut calls = vec![DeferredUiCall::AddChild {
            parent: fw.content_deck.clone(),
            view: View::from(&bv),
            visible: Some(false),
        }];
        collect_sync_tab_visibility(fw, false, &mut calls);
        publish_window_snapshot(fw);
        calls
    });
    if let Some(host) = abort_host {
        exec_ui_calls(vec![DeferredUiCall::CloseBrowsersForce(vec![host])]);
        return false;
    }
    if !calls.is_empty() {
        exec_ui_calls(calls);
    }
    let init_w = if deck_size.width > 0 { deck_size.width } else { 1024 };
    let init_h = if deck_size.height > 0 { deck_size.height } else { 680 };
    View::from(&bv).set_size(Some(&Size {
        width: init_w,
        height: init_h,
    }));
    backfill_window_browser_ids(window_id);
    true
}

static NEXT_SELECTION_PROMPT_SEQ: AtomicU64 = AtomicU64::new(1);

fn normalize_url_for_audible_match(raw: &str) -> String {
    let trimmed = raw.trim();
    match url::Url::parse(trimmed) {
        Ok(mut parsed) => {
            parsed.set_fragment(None);
            parsed.into()
        }
        Err(_) => trimmed.to_owned(),
    }
}

fn update_audible_flags<'a>(
    items: impl Iterator<Item = (bool, &'a str, &'a mut bool)>,
    audible_urls: &[String],
) -> bool {
    let needles: Vec<String> = audible_urls
        .iter()
        .take(64)
        .map(|u| normalize_url_for_audible_match(u))
        .collect();
    let mut changed = false;
    for (sleeping, url, audible) in items {
        let next = if sleeping {
            false
        } else {
            let tab_norm = normalize_url_for_audible_match(url);
            needles.contains(&tab_norm)
        };
        if *audible != next {
            *audible = next;
            changed = true;
        }
    }
    changed
}

fn apply_audible_urls_to_tabs(tabs: &mut [FrameTab], audible_urls: &[String]) -> bool {
    update_audible_flags(
        tabs.iter_mut()
            .filter(|t| !t.browser_id.is_some_and(inline_media::active))
            .map(|t| (t.sleeping, t.url.as_str(), &mut t.audible)),
        audible_urls,
    )
}

pub(crate) fn sync_audible_urls(urls: Vec<String>) {
    if !enabled() {
        return;
    }
    crate::ui_thread::post(move || {
        WINDOWS.with(|map| {
            let Ok(mut map) = map.try_borrow_mut() else {
                return;
            };
            for fw in map.values_mut() {
                if fw.closing || fw.is_private || fw.is_app_window {
                    continue;
                }
                if apply_audible_urls_to_tabs(&mut fw.tabs, &urls) {
                    publish_window_snapshot(fw);
                }
            }
        });
    });
}

pub(crate) fn queue_selection_prompt_for_browser(
    browser_id: i32,
    kind: &str,
    selection: &str,
    page_url: &str,
    page_title: &str,
) -> bool {
    let Some((clean_kind, prompt_text)) =
        crate::split_menu::format_selection_prompt(kind, selection, page_url)
    else {
        return false;
    };
    let clean_title = crate::split_menu::sanitize_selection_excerpt(page_title, 160);
    let clean_url = crate::split_menu::sanitize_selection_excerpt(page_url, 512);
    let calls = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return None;
        };
        for fw in map.values_mut() {
            if fw.closing || fw.is_private || fw.is_app_window {
                continue;
            }
            let Some(tab) = fw.tabs.iter().find(|t| t.browser_id == Some(browser_id)) else {
                continue;
            };
            let resolved_title = if clean_title.is_empty() {
                tab.title.clone()
            } else {
                clean_title
            };
            let seq = NEXT_SELECTION_PROMPT_SEQ.fetch_add(1, Ordering::AcqRel);
            fw.pending_selection_prompt = Some(PendingSelectionPrompt {
                seq,
                kind: clean_kind,
                prompt: prompt_text,
                source_title: resolved_title,
                source_url: clean_url,
            });
            fw.sidepanel_closed_at_ms = None;
            let mut ui_calls = Vec::new();
            if !fw.sidepanel_open {
                fw.sidepanel_open = true;
                collect_relayout_chrome(fw, &mut ui_calls);
                persist_window_session(fw, true, false);
            }
            if let Some(ref view) = fw.sidepanel_view {
                ui_calls.push(DeferredUiCall::NotifySelectionPrompt(view.clone()));
            } else {
                ui_calls.push(DeferredUiCall::EnsureSidepanelView {
                    window_id: fw.window_id,
                    notify_selection_prompt: true,
                });
            }
            publish_window_snapshot(fw);
            return Some(ui_calls);
        }
        None
    });
    match calls {
        Some(ui_calls) => {
            if !ui_calls.is_empty() {
                exec_ui_calls(ui_calls);
            }
            true
        }
        None => false,
    }
}

pub(crate) fn peek_selection_prompt_for_caller(browser_id: i32) -> Option<PendingSelectionPrompt> {
    let lock = shared_lock();
    let target_wid = lock
        .browser_to_window
        .get(&browser_id)
        .copied()
        .or(lock.active_window_id);
    let fw = target_wid
        .and_then(|id| lock.windows.get(&id))
        .filter(|fw| !fw.is_private && !fw.is_app_window)?;
    fw.pending_selection_prompt.clone()
}

pub(crate) fn consume_selection_prompt_for_caller(browser_id: i32, seq: u64) -> bool {
    let consumed_wid = {
        let mut lock = shared_lock();
        let target_wid = lock
            .browser_to_window
            .get(&browser_id)
            .copied()
            .or(lock.active_window_id);
        let Some(wid) = target_wid else {
            return false;
        };
        let Some(fw) = lock.windows.get_mut(&wid) else {
            return false;
        };
        if fw.is_private || fw.is_app_window {
            return false;
        }
        if fw
            .pending_selection_prompt
            .as_ref()
            .is_some_and(|p| p.seq == seq)
        {
            fw.pending_selection_prompt = None;
            let _ = bump_revision();
            Some(wid)
        } else {
            None
        }
    };
    let Some(wid) = consumed_wid else {
        return false;
    };
    if enabled() {
        let _ = crate::ui_thread::post(move || {
            WINDOWS.with(|map| {
                let Ok(mut map) = map.try_borrow_mut() else {
                    return;
                };
                if let Some(fw) = map.get_mut(&wid) {
                    if fw
                        .pending_selection_prompt
                        .as_ref()
                        .is_some_and(|p| p.seq == seq)
                    {
                        fw.pending_selection_prompt = None;
                        publish_window_snapshot(fw);
                    }
                }
            });
        });
    }
    true
}

pub(crate) type NonPrivateWebTabEntry = (i32, String, String);

pub(crate) fn list_non_private_web_tabs(
    caller_browser_id: i32,
) -> Result<Vec<NonPrivateWebTabEntry>, (i32, String)> {
    let lock = shared_lock();
    let target_wid = lock
        .browser_to_window
        .get(&caller_browser_id)
        .copied()
        .or(lock.active_window_id);
    let Some(fw) = target_wid.and_then(|id| lock.windows.get(&id)) else {
        return Ok(Vec::new());
    };
    if fw.is_private {
        return Err((
            403,
            "비공개 창에서는 열린 탭 리서치 비교를 사용할 수 없습니다.".to_owned(),
        ));
    }
    let mut out = Vec::new();
    for tab in &fw.tabs {
        if tab.sleeping {
            continue;
        }
        if tab.url.starts_with("http://") || tab.url.starts_with("https://") {
            out.push((tab.id, tab.title.clone(), tab.url.clone()));
        }
    }
    Ok(out)
}

pub(crate) fn active_web_tab_url_for_caller(
    caller_browser_id: i32,
) -> Option<(String, String, bool)> {
    let lock = shared_lock();
    let target_wid = lock
        .browser_to_window
        .get(&caller_browser_id)
        .copied()
        .or(lock.active_window_id);
    let fw = target_wid.and_then(|id| lock.windows.get(&id))?;
    if fw.is_private {
        return Some((String::new(), String::new(), true));
    }
    let active = fw
        .active_tab_id
        .and_then(|id| fw.tabs.iter().find(|t| t.id == id))
        .or_else(|| fw.tabs.iter().find(|t| !t.sleeping))?;
    Some((active.url.clone(), active.title.clone(), false))
}

/// Opens a new tab in the active non-private frame window (or creates one if none exist). UI thread.
pub(crate) fn open_tab_in_active_window(url: &str, activate: bool) -> bool {
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    let target_wid = ACTIVE_WINDOW.with(|a| *a.borrow());
    let resolved_wid = WINDOWS.with(|map| {
        let map = map.borrow();
        target_wid
            .filter(|wid| {
                map.get(wid)
                    .is_some_and(|fw| !fw.is_private && !fw.is_app_window && !fw.closing)
            })
            .or_else(|| {
                map.iter()
                    .find(|(_, fw)| !fw.is_private && !fw.is_app_window && !fw.closing)
                    .map(|(wid, _)| *wid)
            })
    });
    if let Some(wid) = resolved_wid {
        return open_tab_in_window(Some(wid), url, activate);
    }
    let client = CLIENT_FACTORY.with(|c| c.borrow().clone());
    let ctx = CONTEXT_FACTORY.with(|c| c.borrow().clone());
    create_window(url, client, ctx)
}

static TAB_SLEEP_STARTED: AtomicBool = AtomicBool::new(false);
static TAB_SLEEP_STOP: AtomicBool = AtomicBool::new(false);
const AUTO_TAB_SLEEP_INTERVAL_SECS: u64 = 20;

fn tab_sleep_signal() -> &'static (Mutex<bool>, std::sync::Condvar) {
    static SIGNAL: OnceLock<(Mutex<bool>, std::sync::Condvar)> = OnceLock::new();
    SIGNAL.get_or_init(|| (Mutex::new(false), std::sync::Condvar::new()))
}

fn tab_sleep_thread_slot() -> &'static Mutex<Option<std::thread::JoinHandle<()>>> {
    static SLOT: OnceLock<Mutex<Option<std::thread::JoinHandle<()>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

// This check also runs at the last discard point for individual context-menu actions.
fn sleep_protected(id: i32) -> bool {
    crate::edit_guard::has_edits(id)
        || crate::frame_dialogs::has_pending_dialog_or_permission(id)
        || crate::frame_dialogs::is_browser_capturing_media(id)
        || crate::rt_engine::working(id)
}

fn build_tab_sleep_candidates(fw: &FrameWindow) -> Vec<naru_browser::tab_sleep::TabSleepCandidate> {
    fw.tabs
        .iter()
        .map(|t| naru_browser::tab_sleep::TabSleepCandidate {
            tab_id: u64::try_from(t.id).unwrap_or(0),
            url: t.url.clone(),
            title: t.title.clone(),
            is_active: fw.active_tab_id == Some(t.id),
            is_split_secondary: fw.split_tab_id == Some(t.id),
            pinned: t.pinned
                || t.agent_marker.is_some()
                || t.agent_popup_opener.is_some()
                || t.browser_id.is_some_and(crate::rt_engine::working),
            audible: t.audible,
            capturing_media: t
                .browser_id
                .is_some_and(crate::frame_dialogs::is_browser_capturing_media),
            form_dirty: t.browser_id.is_some_and(|id| {
                crate::edit_guard::has_edits(id)
                    || crate::frame_dialogs::has_pending_dialog_or_permission(id)
            }),
            already_sleeping: t.sleeping,
            last_active_ms: t.last_active_ms,
        })
        .collect()
}

pub(crate) fn run_auto_tab_sleep_sweep_with_config(sleep_cfg: naru_browser::tab_sleep::TabSleepConfig) {
    if TAB_SLEEP_STOP.load(Ordering::Acquire) {
        return;
    }
    let now_ms = unix_ms_now();
    let calls = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return Vec::new();
        };
        let mut calls = Vec::new();
        for fw in map.values_mut() {
            if fw.closing || fw.is_app_window {
                continue;
            }
            let mut changed = reclaim_idle_chrome_panes(fw, now_ms, false, &mut calls);
            if sleep_cfg.enabled && !fw.is_private {
                let candidates = build_tab_sleep_candidates(fw);
                let target_ids =
                    naru_browser::tab_sleep::select_tabs_to_sleep(&sleep_cfg, &candidates, now_ms);
                for raw_id in target_ids {
                    if let Ok(tab_id) = i32::try_from(raw_id) {
                        if sleep_tab_in_window(fw, tab_id, &mut calls) {
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                publish_window_snapshot(fw);
                persist_window_session(fw, false, false);
            }
        }
        calls
    });
    if !calls.is_empty() {
        exec_ui_calls(calls);
    }
}

pub(crate) fn start_auto_tab_sleep_timer_once() {
    if !enabled() {
        return;
    }
    let mut slot = tab_sleep_thread_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if slot.is_some()
        || TAB_SLEEP_STARTED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return;
    }
    TAB_SLEEP_STOP.store(false, Ordering::Release);
    *tab_sleep_signal()
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = false;
    match std::thread::Builder::new()
        .name("naru-tab-sleep-timer".to_string())
        .spawn(|| {
            let (lock, cvar) = tab_sleep_signal();
            let interval = std::time::Duration::from_secs(AUTO_TAB_SLEEP_INTERVAL_SECS);
            loop {
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let (guard, _) = cvar
                    .wait_timeout_while(guard, interval, |stopped| {
                        !*stopped && !TAB_SLEEP_STOP.load(Ordering::Acquire)
                    })
                    .unwrap_or_else(|e| e.into_inner());
                if *guard || TAB_SLEEP_STOP.load(Ordering::Acquire) {
                    break;
                }
                drop(guard);
                let Some(cfg) = config::try_get() else {
                    continue;
                };
                let sleep_cfg = naru_browser::tab_sleep::load_config(&cfg.profile_dir).unwrap_or_default();
                if !crate::ui_thread::post(move || run_auto_tab_sleep_sweep_with_config(sleep_cfg))
                    && TAB_SLEEP_STOP.load(Ordering::Acquire)
                {
                    break;
                }
            }
        }) {
        Ok(handle) => {
            *slot = Some(handle);
        }
        Err(err) => {
            TAB_SLEEP_STARTED.store(false, Ordering::Release);
            config::host_log(&format!("tab_sleep: failed to spawn timer thread: {err}"));
        }
    }
}

pub(crate) fn stop_auto_tab_sleep_timer() {
    TAB_SLEEP_STOP.store(true, Ordering::Release);
    let (lock, cvar) = tab_sleep_signal();
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
    cvar.notify_all();
    let handle_opt = {
        let mut slot = tab_sleep_thread_slot()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        TAB_SLEEP_STARTED.store(false, Ordering::Release);
        slot.take()
    };
    if let Some(handle) = handle_opt {
        let _ = handle.join();
    }
}

/// Drops all held CEF Views references before `cef::shutdown()`. UI thread.
pub(crate) fn release_all() {
    ZOOM_WATCH.with(|watch| watch.borrow_mut().clear());
    stop_auto_tab_sleep_timer();
    wake_revision_waiters();
    let drained = WINDOWS.with(|map| std::mem::take(&mut *map.borrow_mut()));
    drop(drained);
    crate::frame_dialogs::release_all();
    ACTIVE_WINDOW.with(|a| *a.borrow_mut() = None);
    CLIENT_FACTORY.with(|c| *c.borrow_mut() = None);
    CONTEXT_FACTORY.with(|c| *c.borrow_mut() = None);
    let mut lock = shared_lock();
    lock.windows.clear();
    lock.chrome_browsers.clear();
    lock.browser_to_window.clear();
    lock.downloads.clear();
    lock.active_window_id = None;
}

// ---------------------------------------------------------------- API Bridge

/// Strict caller-scoped `/v1/frame` GET snapshot.
/// Non-`FrameChrome` pages only receive `{ "ok": true, "framed": bool }` with zero window/OTR data.
/// `FrameChrome` pages receive ONLY their exact owning window (no cross-window or active-window fallback).
pub(crate) fn snapshot_for_caller(
    caller_browser_id: i32,
    caller_is_frame_chrome: bool,
    vault_summary: impl FnOnce() -> (bool, bool),
) -> serde_json::Value {
    let is_framed = enabled();
    if !caller_is_frame_chrome {
        return serde_json::json!({
            "ok": true,
            "framed": is_framed,
        });
    }

    let mut lock = shared_lock();
    if !lock.bookmarks_initialized {
        if let Some(cfg) = config::try_get() {
            lock.bookmarks = frame_session::load(&cfg.profile_dir).bookmarks;
        } else {
            lock.bookmarks = frame_session::default_bookmarks();
        }
        lock.bookmarks_initialized = true;
    }
    let owner_wid = lock.browser_to_window.get(&caller_browser_id).copied();
    let win = owner_wid.and_then(|id| lock.windows.get(&id)).cloned();
    let bookmarks = lock.bookmarks.clone();
    let downloads = lock.downloads.clone();
    let (search_engine, custom_search_engines) = ensure_search_engine_loaded(&mut lock);
    drop(lock);

    let (vault_enrolled, vault_locked) = if win.as_ref().is_some_and(|w| !w.is_private) {
        vault_summary()
    } else {
        (false, true)
    };
    let window_json = win.as_ref().map(|w| {
        let mut json = w.to_json(&bookmarks, &downloads);
        let active_tab = w
            .active_tab_id
            .and_then(|aid| w.tabs.iter().find(|t| t.id == aid));
        let active_browser_id = active_tab.and_then(|t| t.browser_id);
        let split_browser_id = w
            .split_tab_id
            .and_then(|sid| w.tabs.iter().find(|t| t.id == sid))
            .and_then(|t| t.browser_id);
        let active_url = active_tab.map(|t| t.url.as_str());
        let (pending_perm, pending_dialog, site_perms) = crate::frame_dialogs::snapshot_for_window(
            w.window_id,
            w.is_private,
            active_browser_id,
            split_browser_id,
            active_url,
        );
        let pending_auth = crate::frame_dialogs::pending_auth_for_window(
            w.window_id,
            active_browser_id,
            split_browser_id,
        );
        if let Some(obj) = json.as_object_mut() {
            obj.insert(
                "pending_permission".to_string(),
                pending_perm.unwrap_or(serde_json::Value::Null),
            );
            obj.insert(
                "pending_dialog".to_string(),
                pending_dialog.unwrap_or(serde_json::Value::Null),
            );
            obj.insert(
                "pending_auth".to_string(),
                pending_auth.unwrap_or(serde_json::Value::Null),
            );
            obj.insert("site_permissions".to_string(), site_perms);
        }
        json
    });
    let engines_json: Vec<serde_json::Value> = naru_browser::browser_settings::engines()
        .iter()
        .map(|e| serde_json::json!({ "id": e.id, "name": e.name }))
        .collect();
    let mut bang_engines_json: Vec<serde_json::Value> = custom_search_engines
        .iter()
        .map(|c| {
            serde_json::json!({
                "keyword": c.keyword,
                "name": c.name,
                "custom": true,
                "is_alias": false,
            })
        })
        .collect();
    for entry in naru_browser::browser_settings::builtin_bangs_catalog() {
        if !custom_search_engines
            .iter()
            .any(|c| c.keyword.eq_ignore_ascii_case(entry.keyword))
        {
            bang_engines_json.push(serde_json::json!({
                "keyword": entry.keyword,
                "name": entry.name,
                "custom": false,
                "is_alias": entry.is_alias,
            }));
        }
    }
    let pinned_extensions: Vec<serde_json::Value> =
        if win.as_ref().is_some_and(|w| !w.is_private && !w.is_app_window) {
            let cached = shared_lock().pinned_extensions_cache.clone();
            if let Some(items) = cached {
                items
            } else {
                let items: Vec<serde_json::Value> = config::try_get()
                    .map(|c| {
                        naru_browser::browser_extensions::pinned_toolbar_extensions(&c.profile_dir)
                            .into_iter()
                            .map(|ext| {
                                serde_json::json!({
                                    "id": ext.id,
                                    "name": ext.name,
                                    "title": ext.title,
                                    "shortcut": ext.shortcut,
                                    "popup_url": ext.popup_url,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                shared_lock().pinned_extensions_cache = Some(items.clone());
                items
            }
        } else {
            Vec::new()
        };
    let adblock_engine = naru_browser::adblock::global_engine();
    let sleeping_tabs = win
        .as_ref()
        .map(|w| w.tabs.iter().filter(|t| t.sleeping).count())
        .unwrap_or(0);
    let revision = SNAPSHOT_REVISION.load(Ordering::Acquire);
    serde_json::json!({
        "ok": true,
        "framed": is_framed,
        "revision": revision,
        "search_engine": search_engine,
        "search_engines": engines_json,
        "custom_search_engines": custom_search_engines,
        "bangEngines": bang_engines_json,
        "vault": {
            "enrolled": vault_enrolled,
            "locked": vault_locked,
        },
        "pinned_extensions": pinned_extensions,
        "adblock": {
            "enabled": adblock_engine.is_enabled(),
            "blocked_total": adblock_engine.blocked_count(),
        },
        "sleeping_tabs": sleeping_tabs,
        "window": window_json,
    })
}

/// Strict caller-scoped `/v1/frame-suggest` omnibox suggestion builder.
/// Private windows never include normal-mode bookmarks, closed tabs, or history.
pub(crate) fn suggest_for_caller(caller_browser_id: i32, raw_query: &str) -> serde_json::Value {
    let query: String = raw_query
        .chars()
        .filter(|c| !c.is_control() && !naru_browser::channels::is_bidi_or_format_char(*c))
        .take(256)
        .collect::<String>()
        .trim()
        .to_string();

    ensure_history_loaded_unlocked();
    let mut lock = shared_lock();
    let (engine, custom_engines) = ensure_search_engine_loaded(&mut lock);
    let owner_wid = lock.browser_to_window.get(&caller_browser_id).copied();
    let Some(win) = owner_wid.and_then(|id| lock.windows.get(&id)).cloned() else {
        drop(lock);
        return serde_json::json!({
            "ok": true,
            "query": query,
            "engine": engine,
            "suggestions": [],
        });
    };

    if query.is_empty() {
        drop(lock);
        return serde_json::json!({
            "ok": true,
            "query": query,
            "engine": engine,
            "suggestions": [],
        });
    }

    let tabs = win
        .tabs
        .iter()
        .filter_map(|t| {
            u64::try_from(t.id)
                .ok()
                .map(|id| naru_browser::omnibox::OpenTabSource {
                    id,
                    title: t.title.clone(),
                    url: t.url.clone(),
                })
        })
        .collect();

    let (bookmarks, history, closed) = if win.is_private {
        (Vec::new(), Vec::new(), Vec::new())
    } else {
        if !lock.bookmarks_initialized {
            if let Some(cfg) = config::try_get() {
                lock.bookmarks = frame_session::load(&cfg.profile_dir).bookmarks;
            } else {
                lock.bookmarks = frame_session::default_bookmarks();
            }
            lock.bookmarks_initialized = true;
        }
        let bookmarks = lock
            .bookmarks
            .iter()
            .map(|b| naru_browser::omnibox::BookmarkSource {
                title: b.label.clone(),
                url: b.url.clone(),
            })
            .collect();
        let history = lock.history_cache.clone();
        let closed = win
            .closed_tabs
            .iter()
            .rev()
            .take(MAX_CLOSED_HISTORY)
            .map(|(title, url)| naru_browser::omnibox::ClosedTabSource {
                title: title.clone(),
                url: url.clone(),
            })
            .collect();
        (bookmarks, history, closed)
    };
    drop(lock);

    let sources = naru_browser::omnibox::Sources {
        tabs,
        bookmarks,
        history,
        closed,
        now_ms: unix_ms_now(),
    };
    let suggestions = naru_browser::omnibox::suggest_with_custom_engines(
        &query,
        &sources,
        &engine,
        &custom_engines,
    );
    serde_json::json!({
        "ok": true,
        "query": query,
        "engine": engine,
        "suggestions": suggestions,
    })
}

/// Schedules a parsed frame action on CEF's UI thread.
/// Strictly binds actions to the caller's own frame window (preventing cross-window OTR control).
pub(crate) fn dispatch_action(
    caller_browser_id: i32,
    caller_is_frame_chrome: bool,
    explicit_window_id: Option<i32>,
    action: FrameAction,
) -> bool {
    if !enabled() {
        return false;
    }
    let owner_wid = window_for_browser(caller_browser_id);
    if matches!(action, FrameAction::OpenMediaWindow { .. } | FrameAction::UseTabMedia { .. })
        && (!caller_is_frame_chrome || owner_wid.is_none() || is_private_browser(caller_browser_id))
    {
        return false;
    }
    if (!caller_is_frame_chrome && explicit_window_id.is_some())
        || (caller_is_frame_chrome && explicit_window_id.is_some() && explicit_window_id != owner_wid)
    {
        return false;
    }
    let resolved_wid = owner_wid;
    ui_thread::post(move || {
        apply_action_on_ui(resolved_wid, action);
    })
}

fn apply_action_on_ui(target_wid: Option<i32>, action: FrameAction) {
    #[cfg(not(test))]
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    if matches!(action, FrameAction::NewWindow) {
        let client = CLIENT_FACTORY.with(|c| c.borrow().clone());
        let ctx = CONTEXT_FACTORY.with(|c| c.borrow().clone());
        let _ = create_window(&config::shell_new_tab_url(), client, ctx);
        return;
    }
    if matches!(action, FrameAction::NewPrivateWindow) {
        let client = CLIENT_FACTORY.with(|c| c.borrow().clone());
        let ctx = CONTEXT_FACTORY.with(|c| c.borrow().clone());
        let _ = create_private_window(client, ctx);
        return;
    }
    if let FrameAction::DismissDownloads = action {
        let Some(wid) = target_wid else {
            return;
        };
        let allowed_normal = WINDOWS.with(|map| {
            map.borrow()
                .get(&wid)
                .is_some_and(|w| !w.is_private && !w.closing)
        });
        if !allowed_normal {
            return;
        }
        let mut lock = shared_lock();
        lock.downloads.clear();
        let _ = bump_revision();
        return;
    }
    match action {
        FrameAction::ResolvePermission {
            prompt_id,
            allow,
            persist,
        } => {
            let Some(wid) = target_wid else {
                return;
            };
            let Some(is_private) = WINDOWS.with(|map| {
                map.borrow()
                    .get(&wid)
                    .filter(|w| !w.closing)
                    .map(|w| w.is_private)
            }) else {
                return;
            };
            let _ = crate::frame_dialogs::resolve_permission(
                wid,
                prompt_id,
                allow,
                persist,
                is_private,
            );
            return;
        }
        FrameAction::ResolveDialog {
            dialog_id,
            accept,
            prompt_text,
        } => {
            let Some(wid) = target_wid else {
                return;
            };
            let active_open = WINDOWS.with(|map| {
                map.borrow().get(&wid).is_some_and(|w| !w.closing)
            });
            if !active_open {
                return;
            }
            let _ = crate::frame_dialogs::resolve_dialog(
                wid,
                dialog_id,
                accept,
                prompt_text.as_deref(),
            );
            return;
        }
        FrameAction::ResolveAuth {
            auth_id,
            submit,
            mut username,
            mut password,
        } => {
            let Some(wid) = target_wid else {
                unsafe {
                    naru_browser::channels::volatile_zeroize(password.as_mut_vec());
                    naru_browser::channels::volatile_zeroize(username.as_mut_vec());
                }
                return;
            };
            let active_open = WINDOWS.with(|map| {
                map.borrow().get(&wid).is_some_and(|w| !w.closing)
            });
            if !active_open {
                unsafe {
                    naru_browser::channels::volatile_zeroize(password.as_mut_vec());
                    naru_browser::channels::volatile_zeroize(username.as_mut_vec());
                }
                return;
            }
            let _ = crate::frame_dialogs::resolve_auth_dialog(
                wid,
                auth_id,
                submit,
                username,
                password,
            );
            return;
        }
        FrameAction::OpenExtensionPopup { extension_id } => {
            if let Some(wid) = target_wid {
                let _ = execute_extension_action(wid, &extension_id);
            }
            return;
        }
        FrameAction::DetachTab { tab_id } => {
            let Some(wid) = target_wid else {
                return;
            };
            let detach_info = WINDOWS.with(|map| {
                let map = map.borrow();
                let fw = map.get(&wid)?;
                if fw.closing || fw.is_app_window || fw.tabs.len() <= 1 {
                    return None;
                }
                let tab = fw.tabs.iter().find(|t| t.id == tab_id)?;
                if tab.sleeping {
                    let u = tab.sleeping_url.clone().unwrap_or_else(|| tab.url.clone());
                    return Some((u, fw.is_private, fw.client.clone(), fw.chrome_request_context.clone()));
                }
                Some((
                    tab.url.clone(),
                    fw.is_private,
                    fw.client.clone(),
                    fw.chrome_request_context.clone(),
                ))
            });
            if let Some((url, is_private, client, ctx)) = detach_info {
                if create_window_internal(&url, client, ctx, is_private, false) {
                    let calls = WINDOWS.with(|map| {
                        let mut map = map.borrow_mut();
                        let Some(fw) = map.get_mut(&wid) else {
                            return Vec::new();
                        };
                        let mut calls = Vec::new();
                        prepare_close_tab(fw, tab_id, &mut calls);
                        calls
                    });
                    exec_ui_calls(calls);
                }
            }
            return;
        }
        FrameAction::MergeTab {
            tab_id,
            target_window_id,
        } => {
            let Some(wid) = target_wid else {
                return;
            };
            let merge_info = WINDOWS.with(|map| {
                let map = map.borrow();
                let src = map.get(&wid)?;
                if src.closing || src.is_app_window {
                    return None;
                }
                let tab = src.tabs.iter().find(|t| t.id == tab_id)?;
                let tab_url = if tab.sleeping {
                    tab.sleeping_url.clone().unwrap_or_else(|| tab.url.clone())
                } else {
                    tab.url.clone()
                };
                let dst_wid = if let Some(explicit_dst) = target_window_id {
                    map.get(&explicit_dst)
                        .filter(|w| {
                            w.window_id != wid
                                && !w.closing
                                && !w.is_app_window
                                && w.is_private == src.is_private
                        })
                        .map(|w| w.window_id)
                } else {
                    map.iter()
                        .filter(|(&other_id, w)| {
                            other_id != wid
                                && !w.closing
                                && !w.is_app_window
                                && w.is_private == src.is_private
                        })
                        .map(|(&other_id, _)| other_id)
                        .min()
                }?;
                Some((dst_wid, tab_url))
            });
            if let Some((dst_wid, tab_url)) = merge_info {
                if add_tab_to_window(dst_wid, &tab_url, true).is_some() {
                    let calls = WINDOWS.with(|map| {
                        let mut map = map.borrow_mut();
                        let Some(fw) = map.get_mut(&wid) else {
                            return Vec::new();
                        };
                        let mut calls = Vec::new();
                        prepare_close_tab(fw, tab_id, &mut calls);
                        calls
                    });
                    exec_ui_calls(calls);
                }
            }
            return;
        }
        FrameAction::SetSitePermission {
            origin,
            permission,
            decision,
        } => {
            let Some(wid) = target_wid else {
                return;
            };
            let Some(is_private) = WINDOWS.with(|map| {
                map.borrow()
                    .get(&wid)
                    .filter(|w| !w.closing)
                    .map(|w| w.is_private)
            }) else {
                return;
            };
            if let Err(err) = crate::frame_dialogs::set_site_permission(
                wid,
                is_private,
                &origin,
                permission,
                decision,
            ) {
                config::host_log(&format!("frame: set_site_permission failed: {err}"));
            }
            return;
        }
        FrameAction::SetSearchEngine { engine_id } => {
            let Some(wid) = target_wid else {
                return;
            };
            let allowed_normal = WINDOWS.with(|map| {
                map.borrow()
                    .get(&wid)
                    .is_some_and(|w| !w.is_private && !w.closing)
            });
            if !allowed_normal {
                return;
            }
            let updated_settings = if let Some(cfg) = config::try_get() {
                match naru_browser::browser_settings::mutate_profile_settings(
                    &cfg.profile_dir,
                    |s| s.apply_set_search_engine(&engine_id).map(|_| ()),
                ) {
                    Ok((updated, ())) => updated,
                    Err(err) => {
                        config::host_log(&format!("frame: set_search_engine failed: {err}"));
                        return;
                    }
                }
            } else {
                if naru_browser::browser_settings::engine_by_id(&engine_id).is_none() {
                    return;
                }
                let (_, custom_engines) = active_search_config();
                naru_browser::browser_settings::BrowserSettings {
                    search_engine: engine_id,
                    custom_engines,
                }
            };
            let mut lock = shared_lock();
            lock.search_engine = updated_settings.search_engine;
            lock.custom_engines = updated_settings.custom_engines;
            lock.search_engine_initialized = true;
            let _ = bump_revision();
            return;
        }
        FrameAction::UpsertCustomSearchEngine {
            keyword,
            name,
            url_template,
        } => {
            let Some(wid) = target_wid else {
                return;
            };
            let allowed_normal = WINDOWS.with(|map| {
                map.borrow()
                    .get(&wid)
                    .is_some_and(|w| !w.is_private && !w.closing)
            });
            if !allowed_normal {
                return;
            }
            let engine = naru_browser::browser_settings::CustomSearchEngine {
                keyword,
                name,
                url_template,
            };
            let updated_settings = if let Some(cfg) = config::try_get() {
                match naru_browser::browser_settings::mutate_profile_settings(
                    &cfg.profile_dir,
                    |s| s.apply_upsert_custom_engine(engine).map(|_| ()),
                ) {
                    Ok((updated, ())) => updated,
                    Err(err) => {
                        config::host_log(&format!(
                            "frame: upsert_custom_search_engine failed: {err}"
                        ));
                        return;
                    }
                }
            } else {
                let (current, custom_engines) = active_search_config();
                let mut settings = naru_browser::browser_settings::BrowserSettings {
                    search_engine: current,
                    custom_engines,
                };
                if settings.apply_upsert_custom_engine(engine).is_err() {
                    return;
                }
                settings
            };
            let mut lock = shared_lock();
            lock.search_engine = updated_settings.search_engine;
            lock.custom_engines = updated_settings.custom_engines;
            lock.search_engine_initialized = true;
            let _ = bump_revision();
            return;
        }
        FrameAction::DeleteCustomSearchEngine { keyword } => {
            let Some(wid) = target_wid else {
                return;
            };
            let allowed_normal = WINDOWS.with(|map| {
                map.borrow()
                    .get(&wid)
                    .is_some_and(|w| !w.is_private && !w.closing)
            });
            if !allowed_normal {
                return;
            }
            let updated_settings = if let Some(cfg) = config::try_get() {
                match naru_browser::browser_settings::mutate_profile_settings(
                    &cfg.profile_dir,
                    |s| s.apply_delete_custom_engine(&keyword),
                ) {
                    Ok((updated, true)) => updated,
                    Ok((_, false)) => return,
                    Err(err) => {
                        config::host_log(&format!(
                            "frame: delete_custom_search_engine failed: {err}"
                        ));
                        return;
                    }
                }
            } else {
                let (current, custom_engines) = active_search_config();
                let mut settings = naru_browser::browser_settings::BrowserSettings {
                    search_engine: current,
                    custom_engines,
                };
                if !matches!(settings.apply_delete_custom_engine(&keyword), Ok(true)) {
                    return;
                }
                settings
            };
            let mut lock = shared_lock();
            lock.search_engine = updated_settings.search_engine;
            lock.custom_engines = updated_settings.custom_engines;
            lock.search_engine_initialized = true;
            let _ = bump_revision();
            return;
        }
        FrameAction::DownloadControl { id, op } => {
            let Some(wid) = target_wid else {
                return;
            };
            let allowed_normal = WINDOWS.with(|map| {
                map.borrow()
                    .get(&wid)
                    .is_some_and(|w| !w.is_private && !w.closing)
            });
            if allowed_normal {
                let _ = crate::rt_download::control_download(id, &op);
            }
            return;
        }
        _ => {}
    }
    if let FrameAction::OpenNaruPage { page } = action {
        let target_url = format!("{}/{page}", config::shell_origin());
        let Some(wid) = target_wid else {
            let _ = open_tab_in_active_window(&target_url, true);
            return;
        };
        enum NaruNavPlan {
            SwitchAndLoad { calls: Vec<DeferredUiCall> },
            AddToNormal(Option<i32>),
        }
        let plan = WINDOWS.with(|map| {
            let mut map = map.borrow_mut();
            let Some(fw) = map.get_mut(&wid).filter(|w| !w.closing) else {
                return NaruNavPlan::AddToNormal(None);
            };
            if fw.is_private || fw.is_app_window {
                let normal_wid = map
                    .iter()
                    .find(|(_, w)| !w.is_private && !w.is_app_window && !w.closing)
                    .map(|(id, _)| *id);
                return NaruNavPlan::AddToNormal(normal_wid);
            }
            let base_path = target_url.split(['?', '#']).next().unwrap_or(&target_url);
            if let Some(idx) = fw.tabs.iter().position(|t| {
                t.url.split(['?', '#']).next() == Some(base_path) && page != "newtab.html"
            }) {
                let tid = fw.tabs[idx].id;
                let mut calls = Vec::new();
                if fw.tabs[idx].url != target_url {
                    if let Some(safe_url) = sanitize_url_for_window(fw, &target_url) {
                        if let Some(frame) = fw.tabs[idx].browser().and_then(|b| b.main_frame()) {
                            calls.push(DeferredUiCall::LoadUrl {
                                frame,
                                url: safe_url,
                            });
                        } else if fw.tabs[idx].sleeping || fw.tabs[idx].view.is_none() {
                            fw.tabs[idx].sleeping_url = Some(safe_url);
                        }
                    }
                }
                set_active_tab(fw, tid, &mut calls);
                return NaruNavPlan::SwitchAndLoad { calls };
            }
            NaruNavPlan::AddToNormal(Some(wid))
        });
        match plan {
            NaruNavPlan::SwitchAndLoad { calls } => exec_ui_calls(calls),
            NaruNavPlan::AddToNormal(Some(nwid)) => {
                let _ = open_tab_in_window(Some(nwid), &target_url, true);
            }
            NaruNavPlan::AddToNormal(None) => {
                let _ = open_tab_in_active_window(&target_url, true);
            }
        }
        return;
    }

    let Some(wid) = target_wid else {
        return;
    };

    if matches!(action, FrameAction::ToggleSplit) {
        toggle_split_view_for_window(wid);
        return;
    }
    if let FrameAction::CreateTab {
        url,
        activate,
        after_tab_id,
    } = action
    {
        if let Some(target_id) = after_tab_id {
            let pos_hint = WINDOWS.with(|map| {
                let map = map.borrow();
                let fw = map.get(&wid)?;
                let pos = fw.tabs.iter().position(|t| t.id == target_id)?;
                Some(if fw.tabs[pos].pinned {
                    InsertPosition::Top
                } else {
                    InsertPosition::AfterIndex(pos)
                })
            });
            if let Some(pos) = pos_hint {
                let _ = insert_tab_into_window(wid, &url, activate, pos);
                return;
            }
        }
        let _ = add_ordinary_tab(wid, &url, activate);
        return;
    }
    if let FrameAction::ReopenTab = action {
        if let Some(url) = take_closed_history_url(wid, 0) {
            let _ = add_tab_to_window(wid, &url, true);
        }
        return;
    }
    if let FrameAction::ReopenClosedIndex { index } = action {
        if let Some(url) = take_closed_history_url(wid, index) {
            let _ = add_tab_to_window(wid, &url, true);
        }
        return;
    }
    if let FrameAction::DuplicateTab { tab_id } = action {
        let dup_spec = WINDOWS.with(|map| {
            let map = map.borrow();
            let fw = map.get(&wid)?;
            let pos = fw.tabs.iter().position(|t| t.id == tab_id)?;
            let insert_pos = if fw.tabs[pos].pinned {
                InsertPosition::Top
            } else {
                InsertPosition::AfterIndex(pos)
            };
            Some((fw.tabs[pos].url.clone(), insert_pos))
        });
        if let Some((url, insert_pos)) = dup_spec {
            let _ = insert_tab_into_window(wid, &url, true, insert_pos);
        }
        return;
    }

    enum NavigatePlan {
        Calls(Vec<DeferredUiCall>),
        CreateTab(String),
    }

    let plan = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(fw) = map.get_mut(&wid) else {
            return NavigatePlan::Calls(Vec::new());
        };
        if fw.closing {
            return NavigatePlan::Calls(Vec::new());
        }
        let mut calls = Vec::new();
        match action {
            FrameAction::WindowMinimize => {
                calls.push(DeferredUiCall::Minimize(fw.window.clone()));
            }
            FrameAction::WindowMaximizeToggle => {
                if fw.window.is_maximized() != 0 {
                    calls.push(DeferredUiCall::Restore(fw.window.clone()));
                } else {
                    calls.push(DeferredUiCall::Maximize(fw.window.clone()));
                }
            }
            FrameAction::WindowClose => {
                calls.push(DeferredUiCall::CloseWindow(fw.window.clone()));
            }
            FrameAction::ToggleSidebar => {
                set_sidebar_collapsed_in_window(fw, !fw.sidebar_collapsed, &mut calls);
            }
            FrameAction::SetSidebarCollapsed(collapsed) => {
                if fw.sidebar_collapsed != collapsed {
                    set_sidebar_collapsed_in_window(fw, collapsed, &mut calls);
                }
            }
            FrameAction::ToggleSidePanel => {
                set_sidepanel_open_in_window(fw, !fw.sidepanel_open, &mut calls);
            }
            FrameAction::SetSidePanelOpen(open) => {
                if !fw.is_private && fw.sidepanel_open != open {
                    set_sidepanel_open_in_window(fw, open, &mut calls);
                }
            }
            FrameAction::SetThemeDark(dark) => {
                if !fw.is_private && fw.dark_theme != dark {
                    fw.dark_theme = dark;
                    calls.push(DeferredUiCall::ApplyFrameColors {
                        window: fw.window.clone(),
                        content_deck: fw.content_deck.clone(),
                        split_deck: fw.split_deck.clone(),
                        left_splitter: fw.left_splitter.clone(),
                        left_splitter_line: fw.left_splitter_line.clone(),
                        right_splitter: fw.right_splitter.clone(),
                        right_splitter_line: fw.right_splitter_line.clone(),
                        is_private: false,
                        dark,
                    });
                    publish_window_snapshot(fw);
                    persist_window_session(fw, true, false);
                }
            }
            FrameAction::SetBookmarksBarVisible(visible) => {
                if !fw.is_private && fw.bookmarks_bar_visible != visible {
                    fw.bookmarks_bar_visible = visible;
                    set_topbar_bookmarks_bar_cache(fw.window_id, visible);
                    if let Some(ref tb) = fw.topbar_view {
                        calls.push(DeferredUiCall::InvalidateLayout(View::from(tb)));
                    }
                    calls.push(DeferredUiCall::WindowLayout(fw.window.clone()));
                    publish_window_snapshot(fw);
                    persist_window_session(fw, true, false);
                }
            }
            FrameAction::SetDragRegions(raw_regions) => {
                let x_offset = if fw.sidebar_collapsed {
                    0
                } else {
                    fw.sidebar_width + LEFT_SPLITTER_WIDTH_DIP
                };
                let shifted: Vec<(i32, i32, i32, i32)> = raw_regions
                    .into_iter()
                    .map(|(x, y, w, h)| (x.saturating_add(x_offset), y, w, h))
                    .collect();
                let regions = sanitize_drag_regions(&shifted);
                // Always mark custom_drag_regions = true so empty arrays clear stale drag regions in narrow windows.
                fw.custom_drag_regions = true;
                push_drag_regions_if_changed(fw, regions, &mut calls);
            }
            FrameAction::ActivateTab { tab_id } => {
                set_active_tab(fw, tab_id, &mut calls);
            }
            FrameAction::CycleMruTab { offset } => {
                let step = offset.max(1) % fw.tabs.len().max(1);
                switch_relative_tab(fw, step as isize, &mut calls);
            }
            FrameAction::CloseTab { tab_id } => {
                prepare_close_tab(fw, tab_id, &mut calls);
            }
            FrameAction::CloseOtherTabs { tab_id } => {
                if fw.tabs.iter().any(|t| t.id == tab_id) {
                    let close_ids: Vec<i32> = fw
                        .tabs
                        .iter()
                        .filter(|t| t.id != tab_id && !t.pinned)
                        .map(|t| t.id)
                        .collect();
                    for id in close_ids {
                        prepare_close_tab(fw, id, &mut calls);
                    }
                    set_active_tab(fw, tab_id, &mut calls);
                }
            }
            FrameAction::CloseTabsBelow { tab_id } => {
                if let Some(pos) = fw.tabs.iter().position(|t| t.id == tab_id) {
                    let close_ids: Vec<i32> = fw.tabs[pos + 1..]
                        .iter()
                        .filter(|t| !t.pinned)
                        .map(|t| t.id)
                        .collect();
                    for id in close_ids {
                        prepare_close_tab(fw, id, &mut calls);
                    }
                }
            }
            FrameAction::ReloadTab { tab_id } => {
                let reader_exited =
                    fw.active_tab_id == Some(tab_id) && exit_reader_mode_in_window(fw, &mut calls);
                let woke = wake_tab_if_sleeping(fw, tab_id, &mut calls);
                if reader_exited {
                    collect_sync_tab_visibility(fw, true, &mut calls);
                    publish_window_snapshot(fw);
                }
                if woke {
                    publish_window_snapshot(fw);
                    persist_window_session(fw, false, false);
                } else if let Some(b) = fw
                    .tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .and_then(FrameTab::browser)
                {
                    calls.push(DeferredUiCall::Reload(b));
                }
            }
            FrameAction::RenameTab {
                tab_id,
                custom_title,
            } => {
                let is_private = fw.is_private;
                let is_active = fw.active_tab_id == Some(tab_id);
                if let Some(tab) = fw.tabs.iter_mut().find(|t| t.id == tab_id) {
                    if tab.custom_title != custom_title {
                        tab.custom_title = custom_title;
                        let eff = tab
                            .custom_title
                            .as_deref()
                            .unwrap_or(tab.title.as_str())
                            .to_string();
                        if is_active && !eff.is_empty() {
                            let win_title = if is_private {
                                format!("{eff} - {} (비공개)", branding::PRODUCT_NAME)
                            } else {
                                format!("{eff} - {}", branding::PRODUCT_NAME)
                            };
                            calls.push(DeferredUiCall::WindowTitle(fw.window.clone(), win_title));
                        }
                        publish_window_snapshot(fw);
                        persist_window_session(fw, false, false);
                    }
                }
            }
            FrameAction::MuteTab { tab_id, muted } => {
                if let Some(tab) = fw.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.muted = muted;
                    if let Some(host) = tab.host() {
                        calls.push(DeferredUiCall::SetAudioMuted(host, muted));
                    }
                    publish_window_snapshot(fw);
                }
            }
            FrameAction::MoveTab { tab_id, to_index } => {
                move_tab_in_window(fw, tab_id, to_index);
            }
            FrameAction::PinTab { tab_id, pinned } => {
                if pinned && wake_tab_if_sleeping(fw, tab_id, &mut calls) {
                    publish_window_snapshot(fw);
                    persist_window_session(fw, true, false);
                }
                if let Some(pos) = fw.tabs.iter().position(|t| t.id == tab_id) {
                    if fw.tabs[pos].pinned != pinned {
                        let mut tab = fw.tabs.remove(pos);
                        tab.pinned = pinned;
                        if pinned {
                            tab.group_id = None;
                        }
                        let insert_at = fw.tabs.iter().take_while(|t| t.pinned).count();
                        fw.tabs.insert(insert_at, tab);
                        publish_window_snapshot(fw);
                        persist_window_session(fw, true, false);
                    }
                }
            }
            FrameAction::SetSplitTab { tab_id } => {
                if fw.active_tab_id != Some(tab_id) && fw.tabs.iter().any(|t| t.id == tab_id) {
                    let _ = exit_reader_mode_in_window(fw, &mut calls);
                    fw.split_tab_id = Some(tab_id);
                    wake_tab_if_sleeping(fw, tab_id, &mut calls);
                    collect_sync_tab_visibility(fw, false, &mut calls);
                    publish_window_snapshot(fw);
                    persist_window_session(fw, true, false);
                }
            }
            FrameAction::SwapSplit => {
                swap_split_panes(fw, &mut calls);
            }
            FrameAction::CloseSplit => {
                if fw.split_tab_id.is_some() {
                    fw.split_tab_id = None;
                    collect_sync_tab_visibility(fw, true, &mut calls);
                    publish_window_snapshot(fw);
                    persist_window_session(fw, true, false);
                }
            }
            FrameAction::Navigate { url } => {
                let Some(safe_url) = sanitize_url_for_window(fw, &url) else {
                    return NavigatePlan::Calls(Vec::new());
                };
                if exit_reader_mode_in_window(fw, &mut calls) {
                    collect_sync_tab_visibility(fw, true, &mut calls);
                    publish_window_snapshot(fw);
                }
                if fw.has_native_chrome && !fw.is_app_window && config::is_new_tab_url(&safe_url) {
                    if let Some(aid) = fw.active_tab_id {
                        if let Some(pos) = fw.tabs.iter().position(|t| t.id == aid) {
                            convert_tab_to_native_start(fw, pos, safe_url, &mut calls);
                            collect_sync_tab_visibility(fw, true, &mut calls);
                            publish_window_snapshot(fw);
                            persist_window_session(fw, true, false);
                        } else {
                            return NavigatePlan::CreateTab(safe_url);
                        }
                    } else {
                        return NavigatePlan::CreateTab(safe_url);
                    }
                } else if let Some(frame) = active_tab_browser(fw).and_then(|b| b.main_frame()) {
                    calls.push(DeferredUiCall::LoadUrl {
                        frame,
                        url: safe_url,
                    });
                } else if let Some(aid) = fw.active_tab_id {
                    if let Some(tab) = fw.tabs.iter_mut().find(|t| t.id == aid) {
                        if is_start_tab(tab) {
                            tab.sleeping = false;
                            tab.sleeping_url = None;
                            tab.url = safe_url.clone();
                            tab.title = initial_title_for_url(&safe_url);
                            tab.loading = true;
                            tab.last_active_ms = unix_ms_now();
                            tab.pending_sleep_blank_navs = 0;
                            calls.push(DeferredUiCall::WakeTabBrowser {
                                window_id: fw.window_id,
                                tab_id: aid,
                                url: safe_url,
                                focus: true,
                            });
                        } else {
                            tab.sleeping_url = Some(safe_url);
                            let _ = wake_tab_if_sleeping(fw, aid, &mut calls);
                        }
                        publish_window_snapshot(fw);
                        persist_window_session(fw, false, false);
                    } else {
                        return NavigatePlan::CreateTab(safe_url);
                    }
                } else {
                    return NavigatePlan::CreateTab(safe_url);
                }
            }
            FrameAction::GoBack => {
                if exit_reader_mode_in_window(fw, &mut calls) {
                    collect_sync_tab_visibility(fw, true, &mut calls);
                    publish_window_snapshot(fw);
                }
                if let Some(b) = active_tab_browser(fw) {
                    calls.push(DeferredUiCall::GoBack(b));
                }
            }
            FrameAction::GoForward => {
                if exit_reader_mode_in_window(fw, &mut calls) {
                    collect_sync_tab_visibility(fw, true, &mut calls);
                    publish_window_snapshot(fw);
                }
                if let Some(b) = active_tab_browser(fw) {
                    calls.push(DeferredUiCall::GoForward(b));
                }
            }
            FrameAction::Reload => {
                let reader_exited = exit_reader_mode_in_window(fw, &mut calls);
                let woke = fw
                    .active_tab_id
                    .is_some_and(|aid| wake_tab_if_sleeping(fw, aid, &mut calls));
                if reader_exited {
                    collect_sync_tab_visibility(fw, true, &mut calls);
                    publish_window_snapshot(fw);
                }
                if woke {
                    publish_window_snapshot(fw);
                    persist_window_session(fw, false, false);
                } else if let Some(b) = active_tab_browser(fw) {
                    calls.push(DeferredUiCall::Reload(b));
                }
            }
            FrameAction::FocusOmnibox => focus_omnibox(fw, &mut calls),
            FrameAction::FocusCommandPalette => focus_command_palette(fw, &mut calls),
            FrameAction::FocusContent => focus_active_content(fw, &mut calls),
            FrameAction::OpenFind => open_find_bar(fw, &mut calls),
            FrameAction::Find {
                query,
                forward,
                match_case,
                find_next,
            } => run_find(fw, query, forward, match_case, find_next, &mut calls),
            FrameAction::StopFind => stop_find(fw, &mut calls),
            FrameAction::ZoomIn => apply_zoom_step(fw, 1, false, &mut calls),
            FrameAction::ZoomOut => apply_zoom_step(fw, -1, false, &mut calls),
            FrameAction::ZoomReset => apply_zoom_step(fw, 0, true, &mut calls),
            FrameAction::Print => {
                if let Some(host) = active_tab_browser(fw).and_then(|b| b.host()) {
                    calls.push(DeferredUiCall::Print(host));
                }
            }
            FrameAction::AddBookmark { label, url } => {
                if fw.is_private {
                    return NavigatePlan::Calls(Vec::new());
                }
                let changed = {
                    let mut lock = shared_lock();
                    if upsert_bookmark(&mut lock.bookmarks, label, url) {
                        let _ = bump_revision();
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    persist_window_session(fw, true, false);
                }
            }
            FrameAction::RemoveBookmark { id } => {
                if fw.is_private {
                    return NavigatePlan::Calls(Vec::new());
                }
                {
                    let mut lock = shared_lock();
                    let before = lock.bookmarks.len();
                    lock.bookmarks.retain(|b| b.id != id);
                    if lock.bookmarks.len() != before {
                        let _ = bump_revision();
                    }
                }
                persist_window_session(fw, true, false);
            }
            FrameAction::NewWindow
            | FrameAction::NewPrivateWindow
            | FrameAction::DismissDownloads
            | FrameAction::ToggleSplit
            | FrameAction::CreateTab { .. }
            | FrameAction::ReopenTab
            | FrameAction::ReopenClosedIndex { .. }
            | FrameAction::DuplicateTab { .. }
            | FrameAction::OpenNaruPage { .. }
            | FrameAction::ResolvePermission { .. }
            | FrameAction::ResolveDialog { .. }
            | FrameAction::SetSitePermission { .. }
            | FrameAction::SetSearchEngine { .. }
            | FrameAction::UpsertCustomSearchEngine { .. }
            | FrameAction::DeleteCustomSearchEngine { .. }
            | FrameAction::DownloadControl { .. } => {}
            FrameAction::CreateTabGroup {
                title,
                color,
                tab_ids,
            } => {
                if fw.tab_groups.len() < frame_session::MAX_TAB_GROUPS {
                    let mut gid = format!(
                        "grp-{}",
                        NEXT_TAB_GROUP_ID.fetch_add(1, Ordering::Relaxed)
                    );
                    while fw.tab_groups.iter().any(|g| g.id == gid) {
                        gid = format!(
                            "grp-{}",
                            NEXT_TAB_GROUP_ID.fetch_add(1, Ordering::Relaxed)
                        );
                    }
                    fw.tab_groups.push(frame_session::SavedTabGroup {
                        id: gid.clone(),
                        title,
                        color,
                        collapsed: false,
                    });
                    for t in &mut fw.tabs {
                        if tab_ids.contains(&t.id) {
                            t.group_id = Some(gid.clone());
                        }
                    }
                    publish_window_snapshot(fw);
                    persist_window_session(fw, true, false);
                }
            }
            FrameAction::UpdateTabGroup {
                group_id,
                title,
                color,
                collapsed,
            } => {
                if let Some(g) = fw.tab_groups.iter_mut().find(|g| g.id == group_id) {
                    if let Some(t) = title {
                        g.title = t;
                    }
                    if let Some(c) = color {
                        g.color = c;
                    }
                    if let Some(col) = collapsed {
                        g.collapsed = col;
                    }
                    publish_window_snapshot(fw);
                    persist_window_session(fw, true, false);
                }
            }
            FrameAction::AssignTabGroup { tab_id, group_id } => {
                let valid_group = match group_id {
                    None => true,
                    Some(ref gid) => fw.tab_groups.iter().any(|g| &g.id == gid),
                };
                if valid_group {
                    if let Some(t) = fw.tabs.iter_mut().find(|t| t.id == tab_id) {
                        t.group_id = group_id;
                        publish_window_snapshot(fw);
                        persist_window_session(fw, true, false);
                    }
                }
            }
            FrameAction::DeleteTabGroup {
                group_id,
                close_tabs,
            } => {
                let had_group = fw.tab_groups.iter().any(|g| g.id == group_id);
                if had_group {
                    fw.tab_groups.retain(|g| g.id != group_id);
                    if close_tabs {
                        let target_ids: Vec<i32> = fw
                            .tabs
                            .iter()
                            .filter(|t| t.group_id.as_deref() == Some(group_id.as_str()))
                            .map(|t| t.id)
                            .collect();
                        for t in &mut fw.tabs {
                            if t.group_id.as_deref() == Some(group_id.as_str()) {
                                t.group_id = None;
                            }
                        }
                        for tid in target_ids {
                            prepare_close_tab(fw, tid, &mut calls);
                        }
                    } else {
                        for t in &mut fw.tabs {
                            if t.group_id.as_deref() == Some(group_id.as_str()) {
                                t.group_id = None;
                            }
                        }
                    }
                    publish_window_snapshot(fw);
                    persist_window_session(fw, true, false);
                }
            }
            FrameAction::SetPaneWidths {
                sidebar_width,
                sidepanel_width,
                split_ratio,
            } => {
                let mut changed = false;
                if let Some(w) = sidebar_width {
                    if fw.sidebar_width != w {
                        fw.sidebar_width = w;
                        changed = true;
                    }
                }
                if let Some(w) = sidepanel_width {
                    if fw.sidepanel_width != w {
                        fw.sidepanel_width = w;
                        changed = true;
                    }
                }
                if let Some(r) = split_ratio {
                    if fw.split_ratio != r {
                        fw.split_ratio = r;
                        changed = true;
                    }
                }
                if changed {
                    collect_relayout_chrome(fw, &mut calls);
                    publish_window_snapshot(fw);
                    persist_window_session(fw, true, false);
                }
            }
            FrameAction::OpenMediaWindow { tab_id } => {
                open_media_for_tab(fw, tab_id);
            }
            FrameAction::UseTabMedia { tab_id } => {
                #[cfg(windows)]
                if !fw.closing && !fw.is_private && !fw.is_app_window && fw.reader_tab_id.is_none()
                    && fw.active_tab_id == Some(tab_id)
                {
                    let wid = fw.window_id;
                    ui_thread::post(move || inline_media::request_for_active(wid, tab_id));
                }
            }
            FrameAction::ToggleDevTools => {
                if let Some(host) = active_tab_browser(fw).and_then(|b| b.host()) {
                    let already_open = host.has_dev_tools() != 0;
                    let allow_open = fw
                        .active_tab_id
                        .and_then(|aid| fw.tabs.iter().find(|t| t.id == aid))
                        .is_some_and(|t| allow_devtools_for_url(&t.url));
                    if already_open || allow_open {
                        calls.push(DeferredUiCall::ShowDevTools(host));
                    }
                }
            }
            FrameAction::SleepTab { tab_id } => {
                if sleep_tab_in_window(fw, tab_id, &mut calls) {
                    publish_window_snapshot(fw);
                    persist_window_session(fw, false, false);
                }
            }
            FrameAction::WakeTab { tab_id } => {
                if wake_tab_if_sleeping(fw, tab_id, &mut calls) {
                    publish_window_snapshot(fw);
                    persist_window_session(fw, false, false);
                }
            }
            FrameAction::SleepInactiveTabs => {
                let mut changed = reclaim_idle_chrome_panes(fw, unix_ms_now(), true, &mut calls);
                if !fw.is_private && !fw.is_app_window {
                    let sleep_cfg = config::try_get()
                        .and_then(|cfg| naru_browser::tab_sleep::load_config(&cfg.profile_dir).ok())
                        .unwrap_or_default();
                    let candidates = build_tab_sleep_candidates(fw);
                    // Immediate means zero idle delay. The automatic selector
                    // clamps its timer to at least 30 seconds.
                    let now = unix_ms_now();
                    for candidate in candidates {
                        if !naru_browser::tab_sleep::is_eligible_for_sleep(
                            &candidate, &sleep_cfg.exempt_hosts, 0, now,
                        ) {
                            continue;
                        }
                        let raw_id = candidate.tab_id;
                        if let Ok(tab_id) = i32::try_from(raw_id) {
                            if sleep_tab_in_window(fw, tab_id, &mut calls) {
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    publish_window_snapshot(fw);
                    persist_window_session(fw, false, false);
                }
            }
            FrameAction::SuggestLoginSave {
                tab_id,
                username_label,
            } => {
                if !fw.is_private {
                    let target_tab_id = tab_id.or(fw.active_tab_id);
                    if let Some(tab) = target_tab_id
                        .and_then(|tid| fw.tabs.iter().find(|t| t.id == tid && !t.sleeping))
                    {
                        if let Some(cfg) = config::try_get() {
                            if let Ok(reply) =
                                naru_browser::shell_core::vault::suggest_login_save_metadata(
                                    &cfg.profile_dir,
                                    &tab.url,
                                    username_label.as_deref(),
                                )
                            {
                                if reply.get("isSupportedOrigin").and_then(|v| v.as_bool())
                                    == Some(true)
                                {
                                    let origin = reply
                                        .get("origin")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or_default()
                                        .to_owned();
                                    let mode = reply
                                        .get("mode")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("add")
                                        .to_owned();
                                    let entry_name = reply
                                        .get("suggestedEntryName")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or_default()
                                        .to_owned();
                                    let user = reply
                                        .get("usernameLabel")
                                        .and_then(|v| v.as_str())
                                        .map(ToOwned::to_owned);
                                    if !origin.is_empty() && !entry_name.is_empty() {
                                        fw.login_save_hint = Some(LoginSaveHint {
                                            tab_id: tab.id,
                                            origin,
                                            mode,
                                            entry_name,
                                            username_label: user,
                                        });
                                        publish_window_snapshot(fw);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            FrameAction::DismissLoginPrompt => {
                if fw.login_save_hint.take().is_some() {
                    publish_window_snapshot(fw);
                }
            }
            FrameAction::OpenVaultSavePrompt => {
                if !fw.is_private {
                    if let Some(hint) = fw.login_save_hint.take() {
                        publish_window_snapshot(fw);
                        let fragment = build_vault_save_prompt_fragment(&hint);
                        let vault_url = format!("{}/vault.html#{fragment}", config::shell_origin());
                        return NavigatePlan::CreateTab(vault_url);
                    }
                }
            }
            FrameAction::ResolveAuth { .. }
            | FrameAction::OpenExtensionPopup { .. }
            | FrameAction::DetachTab { .. }
            | FrameAction::MergeTab { .. } => {}
        }
        NavigatePlan::Calls(calls)
    });

    match plan {
        NavigatePlan::Calls(calls) => exec_ui_calls(calls),
        NavigatePlan::CreateTab(url) => {
            let _ = add_tab_to_window(wid, &url, true);
        }
    }
}

const UI_JOB_PENDING: u8 = 0;
const UI_JOB_RUNNING: u8 = 1;
const UI_JOB_TIMED_OUT: u8 = 2;

fn claim_ui_job_start(state: &std::sync::atomic::AtomicU8) -> bool {
    state
        .compare_exchange(
            UI_JOB_PENDING,
            UI_JOB_RUNNING,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
}

fn mark_ui_job_timed_out(state: &std::sync::atomic::AtomicU8) -> bool {
    state
        .compare_exchange(
            UI_JOB_PENDING,
            UI_JOB_TIMED_OUT,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
}

fn run_on_ui_sync<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, (i32, String)> + Send + 'static,
) -> Result<T, (i32, String)> {
    if currently_on(ThreadId::UI) != 0 {
        return f();
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let state = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(UI_JOB_PENDING));
    let state_ui = std::sync::Arc::clone(&state);
    if !ui_thread::post(move || {
        if !claim_ui_job_start(&state_ui) {
            return;
        }
        let _ = tx.send(f());
    }) {
        return Err((503, "UI 스레드에 작업을 전달할 수 없습니다.".to_string()));
    }
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(res) => res,
        Err(_) => {
            if mark_ui_job_timed_out(&state) {
                Err((
                    504,
                    "UI 응답 대기 시간이 초과되어 작업을 취소했습니다.".to_string(),
                ))
            } else {
                // Already executing on the UI thread; give it a brief grace window to finish.
                rx.recv_timeout(Duration::from_secs(3)).map_err(|_| {
                    (
                        504,
                        "UI 작업이 지연되어 완료를 확인할 수 없습니다.".to_string(),
                    )
                })?
            }
        }
    }
}

fn decode_bounded_utf16(units: &[u16], max_utf8_bytes: usize) -> String {
    let mut out = String::with_capacity(units.len().min(max_utf8_bytes));
    for decoded in char::decode_utf16(units.iter().copied()) {
        let ch = decoded.unwrap_or('\u{FFFD}');
        if out.len().saturating_add(ch.len_utf8()) > max_utf8_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

wrap_string_visitor! {
    struct ReaderSourceVisitor {
        tx: std::sync::Arc<Mutex<Option<std::sync::mpsc::SyncSender<String>>>>,
    }

    impl CefStringVisitor {
        fn visit(&self, string: Option<&CefString>) {
            let html = string
                .and_then(|s| s.as_slice())
                .map(|units| {
                    decode_bounded_utf16(units, naru_browser::reader_mode::MAX_READER_INPUT_BYTES)
                })
                .unwrap_or_default();
            if let Ok(mut guard) = self.tx.lock() {
                if let Some(sender) = guard.take() {
                    let _ = sender.try_send(html);
                }
            }
        }
    }
}

pub(crate) fn enter_reader_mode_for_caller(
    caller_browser_id: i32,
) -> Result<serde_json::Value, (i32, String)> {
    if !enabled() {
        return Err((503, "커스텀 프레임이 비활성화되어 있습니다.".to_string()));
    }
    let Some(wid) = window_for_browser(caller_browser_id) else {
        return Err((403, "요청한 브라우저 창을 찾을 수 없습니다.".to_string()));
    };
    let (html_tx, html_rx) = std::sync::mpsc::sync_channel::<String>(1);
    let tx_slot = std::sync::Arc::new(Mutex::new(Some(html_tx)));

    let (tab_id, expected_url, expected_gen) = run_on_ui_sync(move || {
        let prep = WINDOWS.with(|map| {
            let mut map = map.borrow_mut();
            let Some(fw) = map.get_mut(&wid).filter(|w| !w.closing) else {
                return Err((404, "창을 찾을 수 없습니다.".to_string()));
            };
            let Some(tab_id) = fw.active_tab_id else {
                return Err((400, "활성 탭이 없습니다.".to_string()));
            };
            let Some(tab) = fw.tabs.iter().find(|t| t.id == tab_id) else {
                return Err((404, "활성 탭을 찾을 수 없습니다.".to_string()));
            };
            if tab.sleeping || !naru_browser::reader_mode::is_reader_eligible_url(&tab.url) {
                return Err((
                    400,
                    "리더 모드는 활성화된 http/https 웹 페이지에서만 사용할 수 있습니다."
                        .to_string(),
                ));
            }
            let Some(frame) = tab.browser().and_then(|b| b.main_frame()) else {
                return Err((409, "페이지 프레임이 아직 준비되지 않았습니다.".to_string()));
            };
            // Preemptively bump generation so concurrent enter clicks invalidate older captures.
            fw.reader_generation = fw.reader_generation.wrapping_add(1);
            Ok((tab_id, tab.url.clone(), fw.reader_generation, frame))
        })?;
        let (tab_id, expected_url, expected_gen, frame) = prep;
        let mut visitor = ReaderSourceVisitor::new(tx_slot);
        frame.source(Some(&mut visitor));
        Ok((tab_id, expected_url, expected_gen))
    })?;

    let html = html_rx
        .recv_timeout(Duration::from_secs(3))
        .map_err(|_| (504, "페이지 본문 추출 시간이 초과되었습니다.".to_string()))?;
    let doc = naru_browser::reader_mode::extract_reader_document(&html, &expected_url)
        .map_err(|e| (422, e))?;

    let doc_for_ui = doc.clone();
    let is_private = run_on_ui_sync(move || {
        let (create_params, reader_is_private) = WINDOWS.with(|map| {
            let map = map.borrow();
            let Some(fw) = map.get(&wid).filter(|w| !w.closing) else {
                return Err((404, "창을 찾을 수 없습니다.".to_string()));
            };
            let active_ok = fw.active_tab_id == Some(tab_id)
                && fw.reader_generation == expected_gen
                && fw
                    .tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .is_some_and(|t| t.url == expected_url);
            if !active_ok {
                return Err((409, "페이지 상태가 변경되어 리더 모드를 취소했습니다.".to_string()));
            }
            Ok((
                fw.reader_view
                    .is_none()
                    .then(|| (fw.client.clone(), fw.chrome_request_context.clone())),
                fw.is_private,
            ))
        })?;

        let priv_q = if reader_is_private { "&private=1" } else { "" };
        let reader_url = format!("{}/reader.html?win={wid}{priv_q}", config::shell_origin());

        let newly_created = if let Some((mut client, mut ctx)) = create_params {
            let mut delegate = NaruPaneBrowserViewDelegate::new(wid, PaneRole::Reader);
            let bv = browser_view_create(
                client.as_mut(),
                Some(&CefString::from(reader_url.as_str())),
                Some(&BrowserSettings::default()),
                None,
                ctx.as_mut(),
                Some(&mut delegate),
            )
            .ok_or_else(|| (500, "리더 모드 뷰를 생성하지 못했습니다.".to_string()))?;
            Some(bv)
        } else {
            None
        };

        let mut close_orphan_host = None;
        let result = WINDOWS.with(|map| {
            let mut map = map.borrow_mut();
            let Some(fw) = map.get_mut(&wid).filter(|w| !w.closing) else {
                if let Some(bv) = newly_created {
                    close_orphan_host = bv.browser().and_then(|b| b.host());
                }
                return Err((404, "창을 찾을 수 없습니다.".to_string()));
            };
            let active_ok = fw.active_tab_id == Some(tab_id)
                && fw.reader_generation == expected_gen
                && fw
                    .tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .is_some_and(|t| t.url == expected_url);
            if !active_ok {
                if let Some(bv) = newly_created {
                    close_orphan_host = bv.browser().and_then(|b| b.host());
                }
                return Err((409, "페이지 상태가 변경되어 리더 모드를 취소했습니다.".to_string()));
            }

            let mut calls = Vec::new();
            fw.split_tab_id = None;
            let attached_now = if fw.reader_view.is_none() {
                if let Some(bv) = newly_created {
                    calls.push(DeferredUiCall::AddChild {
                        parent: fw.content_deck.clone(),
                        view: View::from(&bv),
                        visible: Some(true),
                    });
                    fw.reader_view = Some(bv);
                    true
                } else {
                    false
                }
            } else {
                if let Some(bv) = newly_created {
                    close_orphan_host = bv.browser().and_then(|b| b.host());
                }
                false
            };

            fw.reader_doc = Some(doc_for_ui);
            fw.reader_tab_id = Some(tab_id);
            if !attached_now {
                if let Some(frame) = fw
                    .reader_view
                    .as_ref()
                    .and_then(|rv| rv.browser())
                    .and_then(|b| b.main_frame())
                {
                    calls.push(DeferredUiCall::LoadUrl {
                        frame,
                        url: reader_url.clone(),
                    });
                }
            }
            collect_sync_tab_visibility(fw, true, &mut calls);
            publish_window_snapshot(fw);
            Ok((fw.is_private, calls))
        });

        if let Some(h) = close_orphan_host {
            exec_ui_calls(vec![DeferredUiCall::CloseBrowsersForce(vec![h])]);
        }
        let (is_private, calls) = result?;
        exec_ui_calls(calls);
        backfill_window_browser_ids(wid);
        Ok(is_private)
    })?;

    Ok(serde_json::json!({
        "ok": true,
        "active": true,
        "isPrivate": is_private,
        "document": doc,
    }))
}

pub(crate) fn exit_reader_mode_for_caller(
    caller_browser_id: i32,
) -> Result<serde_json::Value, (i32, String)> {
    if !enabled() {
        return Err((503, "커스텀 프레임이 비활성화되어 있습니다.".to_string()));
    }
    let Some(wid) = window_for_browser(caller_browser_id) else {
        return Err((403, "요청한 브라우저 창을 찾을 수 없습니다.".to_string()));
    };
    let is_private = run_on_ui_sync(move || {
        let (is_private, calls) = WINDOWS.with(|map| {
            let mut map = map.borrow_mut();
            let Some(fw) = map.get_mut(&wid).filter(|w| !w.closing) else {
                return Err((404, "창을 찾을 수 없습니다.".to_string()));
            };
            let mut calls = Vec::new();
            if exit_reader_mode_in_window(fw, &mut calls) {
                collect_sync_tab_visibility(fw, true, &mut calls);
            }
            publish_window_snapshot(fw);
            Ok((fw.is_private, calls))
        })?;
        exec_ui_calls(calls);
        Ok(is_private)
    })?;

    Ok(serde_json::json!({
        "ok": true,
        "active": false,
        "isPrivate": is_private,
    }))
}

pub(crate) fn current_reader_doc_for_caller(
    caller_browser_id: i32,
) -> Result<serde_json::Value, (i32, String)> {
    if !enabled() {
        return Err((503, "커스텀 프레임이 비활성화되어 있습니다.".to_string()));
    }
    let Some(wid) = window_for_browser(caller_browser_id) else {
        return Err((403, "요청한 브라우저 창을 찾을 수 없습니다.".to_string()));
    };
    let (is_private, doc) = run_on_ui_sync(move || {
        WINDOWS.with(|map| {
            let map = map.borrow();
            let Some(fw) = map.get(&wid).filter(|w| !w.closing) else {
                return Err((404, "창을 찾을 수 없습니다.".to_string()));
            };
            Ok((fw.is_private, fw.reader_doc.clone()))
        })
    })?;

    Ok(serde_json::json!({
        "ok": true,
        "active": doc.is_some(),
        "isPrivate": is_private,
        "document": doc,
    }))
}

pub(crate) fn is_normal_workspace_browser(caller_browser_id: i32) -> bool {
    let lock = shared_lock();
    let Some(wid) = lock.browser_to_window.get(&caller_browser_id).copied() else {
        return false;
    };
    lock.windows
        .get(&wid)
        .is_some_and(|w| !w.is_private && !w.is_app_window)
}

pub(crate) fn snapshot_workspace_session_for_caller(
    caller_browser_id: i32,
    raw_name: &str,
) -> Result<naru_browser::workspace_sessions::WorkspaceSession, (i32, String)> {
    if !enabled() {
        return Err((503, "커스텀 프레임이 비활성화되어 있습니다.".to_string()));
    }
    let clean_name = naru_browser::workspace_sessions::sanitize_session_name(raw_name)
        .map_err(|e| (400, e))?;
    let Some(wid) = window_for_browser(caller_browser_id) else {
        return Err((403, "요청한 브라우저 창을 찾을 수 없습니다.".to_string()));
    };
    let shell_origin = config::shell_origin();
    let now_unix = unix_ms_now() / 1000;
    let id = format!(
        "ws_{now_unix}_{}",
        NEXT_TAB_GROUP_ID.fetch_add(1, Ordering::Relaxed)
    );
    run_on_ui_sync(move || {
        WINDOWS.with(|map| {
            let map = map.borrow();
            let Some(fw) = map.get(&wid).filter(|w| !w.closing) else {
                return Err((404, "창을 찾을 수 없습니다.".to_string()));
            };
            if fw.is_private || fw.is_app_window {
                return Err((
                    403,
                    "비공개 창 또는 앱 창에서는 워크스페이스 세션을 저장할 수 없습니다."
                        .to_string(),
                ));
            }
            let persistable: Vec<(&FrameTab, &str)> = fw
                .tabs
                .iter()
                .filter_map(|t| {
                    let effective = if t.sleeping {
                        t.sleeping_url.as_deref().unwrap_or(&t.url)
                    } else {
                        &t.url
                    };
                    naru_browser::workspace_sessions::is_allowed_workspace_url(
                        effective,
                        &shell_origin,
                    )
                    .then_some((t, effective))
                })
                .collect();
            if persistable.is_empty() {
                return Err((400, "저장할 수 있는 일반 탭이 없습니다.".to_string()));
            }
            let active_index = fw
                .active_tab_id
                .and_then(|aid| persistable.iter().position(|(t, _)| t.id == aid))
                .unwrap_or(0);
            let split_index = fw
                .split_tab_id
                .and_then(|sid| persistable.iter().position(|(t, _)| t.id == sid))
                .filter(|&idx| idx != active_index);
            let tabs = persistable
                .into_iter()
                .map(|(t, effective)| naru_browser::workspace_sessions::WorkspaceTab {
                    url: effective.to_string(),
                    title: t.title.clone(),
                    pinned: t.pinned,
                    group_id: t.group_id.clone(),
                })
                .collect();
            let tab_groups = fw
                .tab_groups
                .iter()
                .map(|g| naru_browser::workspace_sessions::WorkspaceTabGroup {
                    id: g.id.clone(),
                    title: g.title.clone(),
                    color: g.color.clone(),
                    collapsed: g.collapsed,
                })
                .collect();
            Ok(naru_browser::workspace_sessions::WorkspaceSession {
                id,
                name: clean_name,
                created_at_unix: now_unix,
                updated_at_unix: now_unix,
                active_index,
                split_index,
                tabs,
                tab_groups,
            })
        })
    })
}

fn collect_replace_closing_browser_ids(
    tabs: &[(i32, bool, Option<i32>)],
    active_tab_id: Option<i32>,
    split_tab_id: Option<i32>,
) -> std::collections::VecDeque<i32> {
    let mut queue = std::collections::VecDeque::new();
    let mut push_tab = |tid: i32| {
        if let Some((_, sleeping, Some(bid))) = tabs.iter().find(|(id, _, _)| *id == tid) {
            if !*sleeping && !queue.contains(bid) {
                queue.push_back(*bid);
            }
        }
    };
    if let Some(aid) = active_tab_id {
        push_tab(aid);
    }
    if let Some(sid) = split_tab_id {
        push_tab(sid);
    }
    for (tid, sleeping, bid_opt) in tabs {
        if !*sleeping && bid_opt.is_some() {
            push_tab(*tid);
        }
    }
    queue
}

pub(crate) fn notify_workspace_replace_beforeunload(browser_id: i32) {
    WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return;
        };
        for fw in map.values_mut() {
            if let Some(pending) = fw.pending_workspace_replace.as_mut() {
                if pending.active_closing_browser_id == Some(browser_id) {
                    if let Some(tx) = pending.waiter.take() {
                        let _ = tx.try_send(WorkspaceReplaceOutcome::PendingBeforeUnload);
                    }
                    break;
                }
            }
        }
    });
}

pub(crate) fn cancel_workspace_replace_on_beforeunload(browser_id: i32) {
    let cancel_data = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return None;
        };
        for fw in map.values_mut() {
            let matches_pending = fw
                .pending_workspace_replace
                .as_ref()
                .is_some_and(|p| p.active_closing_browser_id == Some(browser_id));
            if !matches_pending {
                continue;
            }
            let Some(mut pending) = fw.pending_workspace_replace.take() else {
                continue;
            };
            if let Some(tx) = pending.waiter.take() {
                let _ = tx.try_send(WorkspaceReplaceOutcome::Cancelled);
            }
            let mut calls = Vec::new();
            if let Some(tid) = fw
                .tabs
                .iter()
                .find(|t| t.browser_id == Some(browser_id))
                .map(|t| t.id)
            {
                set_active_tab(fw, tid, &mut calls);
            }
            publish_window_snapshot(fw);
            return Some((fw.window_id, pending.closed_clean_tabs, calls));
        }
        None
    });

    if let Some((wid, clean_tabs, calls)) = cancel_data {
        exec_ui_calls(calls);
        for rec in clean_tabs {
            let _ = restore_closed_tab_after_replace_cancel(wid, rec);
        }
    }
}

fn restore_closed_tab_after_replace_cancel(
    wid: i32,
    rec: ClosedTabRestoreRecord,
) -> Option<i32> {
    let params = WINDOWS.with(|map| {
        let map = map.borrow();
        let fw = map.get(&wid)?;
        if fw.closing || fw.tabs.len() >= MAX_TABS_PER_WINDOW {
            return None;
        }
        let resolved = sanitize_url_for_window(fw, &rec.url)?;
        let valid_group = rec
            .group_id
            .filter(|gid| fw.tab_groups.iter().any(|g| g.id == *gid));
        Some((
            resolved,
            rec.title,
            rec.pinned,
            valid_group,
            fw.client.clone(),
            fw.chrome_request_context.clone(),
            fw.is_private,
        ))
    })?;
    let (resolved, title_saved, pinned, group_id, mut client, mut ctx, is_private) = params;
    let tab_id = NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed);
    let mut delegate = NaruPaneBrowserViewDelegate::new(wid, PaneRole::Tab(tab_id));
    let load_url = resolve_initial_url_for_mode(&resolved, is_private);
    let (effective_url, deferred) =
        resolve_browser_view_load_url(&load_url, crate::app::is_shell_extension_ready());
    let view = browser_view_create(
        client.as_mut(),
        Some(&CefString::from(effective_url)),
        Some(&BrowserSettings::default()),
        None,
        ctx.as_mut(),
        Some(&mut delegate),
    )?;
    let deferred_extension_url = deferred.then_some(load_url);
    let title = if title_saved.is_empty() {
        initial_title_for_url(&resolved)
    } else {
        title_saved
    };
    let calls = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(fw) = map.get_mut(&wid).filter(|w| !w.closing) else {
            return Vec::new();
        };
        fw.tabs.push(FrameTab {
            id: tab_id,
            browser_id: None,
            view: Some(view.clone()),
            url: resolved,
            title,
            custom_title: None,
            favicon_url: None,
            pending_favicon_url: None,
            loading: true,
            can_go_back: false,
            can_go_forward: false,
            pinned,
            muted: false,
            audible: false,
            zoom_levels: None,
            in_split_deck: false,
            group_id,
            sleeping: false,
            sleeping_url: None,
            deferred_extension_url,
            agent_marker: None,
            agent_popup_opener: None,
            last_active_ms: unix_ms_now(),
            pending_sleep_blank_navs: 0,
        });
        fw.tabs.sort_by_key(|t| !t.pinned);
        let mut calls = vec![DeferredUiCall::AddChild {
            parent: fw.content_deck.clone(),
            view: View::from(&view),
            visible: Some(false),
        }];
        collect_sync_tab_visibility(fw, false, &mut calls);
        publish_window_snapshot(fw);
        persist_window_session(fw, true, false);
        calls
    });
    exec_ui_calls(calls);
    backfill_window_browser_ids(wid);
    Some(tab_id)
}

fn commit_pending_workspace_replace(
    wid: i32,
    mut pending: PendingWorkspaceReplace,
) -> Result<usize, (i32, String)> {
    let session = pending.session.clone();
    let act = session
        .active_index
        .min(session.tabs.len().saturating_sub(1));
    let spl = session
        .split_index
        .filter(|&idx| idx < session.tabs.len() && idx != act);
    let waiter = pending.waiter.take();

    let params = WINDOWS.with(|map| {
        let map = map.borrow();
        let Some(fw) = map
            .get(&wid)
            .filter(|w| !w.closing && !w.is_private && !w.is_app_window)
        else {
            return Err((409, "창 상태가 변경되어 세션 복원을 취소했습니다.".to_string()));
        };
        Ok((fw.client.clone(), fw.chrome_request_context.clone()))
    });
    let (client, ctx) = match params {
        Ok(p) => p,
        Err(err) => {
            if let Some(tx) = waiter {
                let _ = tx.try_send(WorkspaceReplaceOutcome::Cancelled);
            }
            return Err(err);
        }
    };

    let now_ms = unix_ms_now();
    let mut built_tabs = Vec::with_capacity(session.tabs.len());
    for (idx, wt) in session.tabs.iter().enumerate() {
        let is_active = idx == act;
        let is_split = spl == Some(idx);
        let restore_sleeping = !wt.pinned
            && !is_active
            && !is_split
            && !naru_browser::tab_sleep::is_internal_or_non_sleepable_url(&wt.url);
        let tab_id = NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed);
        let (view, sleeping, sleeping_url, deferred_extension_url, loading) = if restore_sleeping {
            (None, true, Some(wt.url.clone()), None, false)
        } else {
            let (load_url, deferred) =
                resolve_browser_view_load_url(&wt.url, crate::app::is_shell_extension_ready());
            let mut t_client = client.clone();
            let mut t_ctx = ctx.clone();
            let mut t_delegate = NaruPaneBrowserViewDelegate::new(wid, PaneRole::Tab(tab_id));
            let Some(view) = browser_view_create(
                t_client.as_mut(),
                Some(&CefString::from(load_url)),
                Some(&BrowserSettings::default()),
                None,
                t_ctx.as_mut(),
                Some(&mut t_delegate),
            ) else {
                let cleanup_hosts: Vec<BrowserHost> = built_tabs
                    .into_iter()
                    .filter_map(|t: FrameTab| t.host())
                    .collect();
                if !cleanup_hosts.is_empty() {
                    exec_ui_calls(vec![DeferredUiCall::CloseBrowsersForce(cleanup_hosts)]);
                }
                if let Some(tx) = waiter {
                    let _ = tx.try_send(WorkspaceReplaceOutcome::Cancelled);
                }
                return Err((500, "워크스페이스 탭 뷰를 생성하지 못했습니다.".to_string()));
            };
            (
                Some(view),
                false,
                None,
                deferred.then(|| wt.url.clone()),
                true,
            )
        };
        let title = if wt.title.is_empty() {
            initial_title_for_url(&wt.url)
        } else {
            wt.title.clone()
        };
        built_tabs.push(FrameTab {
            id: tab_id,
            browser_id: None,
            view,
            url: wt.url.clone(),
            title,
            custom_title: None,
            favicon_url: None,
            pending_favicon_url: None,
            loading,
            can_go_back: false,
            can_go_forward: false,
            pinned: wt.pinned,
            muted: false,
            audible: false,
            zoom_levels: None,
            in_split_deck: false,
            group_id: wt.group_id.clone(),
            sleeping,
            sleeping_url,
            deferred_extension_url,
            agent_marker: None,
            agent_popup_opener: None,
            last_active_ms: now_ms,
            pending_sleep_blank_navs: 0,
        });
    }

    let restored_len = built_tabs.len();
    let new_active_id = built_tabs
        .get(act)
        .map(|t| t.id)
        .or_else(|| built_tabs.first().map(|t| t.id));
    let new_split_id = spl
        .and_then(|i| built_tabs.get(i))
        .map(|t| t.id)
        .filter(|&id| Some(id) != new_active_id);

    let mut abort_hosts = Vec::new();
    let commit_res = WINDOWS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(fw) = map
            .get_mut(&wid)
            .filter(|w| !w.closing && !w.is_private && !w.is_app_window)
        else {
            for t in built_tabs {
                if let Some(h) = t.host() {
                    abort_hosts.push(h);
                }
            }
            return Err((409, "창 상태가 변경되어 세션 복원을 취소했습니다.".to_string()));
        };

        let mut calls = Vec::new();
        let _ = exit_reader_mode_in_window(fw, &mut calls);
        for t in &built_tabs {
            if let Some(ref view) = t.view {
                calls.push(DeferredUiCall::AddChild {
                    parent: fw.content_deck.clone(),
                    view: View::from(view),
                    visible: Some(false),
                });
            }
        }
        // Remaining tabs in `fw.tabs` at commit time are sleeping or uncreated tabs; close cleanly.
        let leftover_tabs = std::mem::take(&mut fw.tabs);
        let mut leftover_hosts = Vec::new();
        for ot in leftover_tabs {
            if let Some(ref old_view) = ot.view {
                calls.push(DeferredUiCall::DetachView {
                    view: View::from(old_view),
                    from: if ot.in_split_deck {
                        fw.split_deck.clone()
                    } else {
                        fw.content_deck.clone()
                    },
                });
            }
            if let Some(h) = ot.host() {
                leftover_hosts.push(h);
            }
        }
        if !leftover_hosts.is_empty() {
            calls.push(DeferredUiCall::CloseBrowsersForce(leftover_hosts));
        }

        fw.tabs = built_tabs;
        fw.tab_groups = session
            .tab_groups
            .iter()
            .map(|g| frame_session::SavedTabGroup {
                id: g.id.clone(),
                title: g.title.clone(),
                color: g.color.clone(),
                collapsed: g.collapsed,
            })
            .collect();
        fw.active_tab_id = new_active_id;
        fw.split_tab_id = new_split_id;
        fw.prev_active_tab_id = None;
        fw.mru_tab_ids.clear();
        if let Some(aid) = new_active_id {
            touch_mru_tab(fw, aid);
        } else {
            prune_mru_tabs(fw);
        }
        collect_sync_tab_visibility(fw, true, &mut calls);
        publish_window_snapshot(fw);
        persist_window_session(fw, true, false);
        Ok(calls)
    });

    if !abort_hosts.is_empty() {
        exec_ui_calls(vec![DeferredUiCall::CloseBrowsersForce(abort_hosts)]);
    }
    match commit_res {
        Ok(calls) => {
            exec_ui_calls(calls);
            backfill_window_browser_ids(wid);
            if let Some(tx) = waiter {
                let _ = tx.try_send(WorkspaceReplaceOutcome::Committed(restored_len));
            }
            Ok(restored_len)
        }
        Err(err) => {
            if let Some(tx) = waiter {
                let _ = tx.try_send(WorkspaceReplaceOutcome::Cancelled);
            }
            Err(err)
        }
    }
}

enum ReplaceStartResult {
    Deferred(std::sync::mpsc::Receiver<WorkspaceReplaceOutcome>),
    Immediate(usize),
}

pub(crate) fn restore_workspace_session_for_caller(
    caller_browser_id: i32,
    session: naru_browser::workspace_sessions::WorkspaceSession,
    mode: &str,
) -> Result<serde_json::Value, (i32, String)> {
    if !enabled() {
        return Err((503, "커스텀 프레임이 비활성화되어 있습니다.".to_string()));
    }
    if mode != "replace" && mode != "append" {
        return Err((400, "복원 모드는 replace 또는 append여야 합니다.".to_string()));
    }
    let Some(wid) = window_for_browser(caller_browser_id) else {
        return Err((403, "요청한 브라우저 창을 찾을 수 없습니다.".to_string()));
    };
    let is_replace = mode == "replace";
    let mode_owned = mode.to_string();

    if is_replace {
        let start_res = run_on_ui_sync(move || {
            let mut immediate_pending: Option<PendingWorkspaceReplace> = None;
            let res = WINDOWS.with(|map| {
                let mut map = map.borrow_mut();
                let Some(fw) = map.get_mut(&wid).filter(|w| !w.closing) else {
                    return Err((404, "창을 찾을 수 없습니다.".to_string()));
                };
                if fw.is_private || fw.is_app_window {
                    return Err((
                        403,
                        "비공개 창 또는 앱 창에서는 워크스페이스 세션을 복원할 수 없습니다."
                            .to_string(),
                    ));
                }
                if fw.pending_workspace_replace.is_some() {
                    return Err((409, "이미 워크스페이스 세션 교체가 진행 중입니다.".to_string()));
                }
                if session.tabs.is_empty() || session.tabs.len() > MAX_TABS_PER_WINDOW {
                    return Err((400, "세션 탭 수가 허용 범위를 벗어났습니다.".to_string()));
                }
                if session.tab_groups.len() > frame_session::MAX_TAB_GROUPS {
                    return Err((400, "세션 탭 그룹 수가 허용 범위를 벗어났습니다.".to_string()));
                }

                let tab_descriptors: Vec<(i32, bool, Option<i32>)> = fw
                    .tabs
                    .iter()
                    .map(|t| (t.id, t.sleeping, t.browser_id))
                    .collect();
                let mut closing_queue = collect_replace_closing_browser_ids(
                    &tab_descriptors,
                    fw.active_tab_id,
                    fw.split_tab_id,
                );
                let mut first_close: Option<(i32, BrowserHost)> = None;
                while let Some(bid) = closing_queue.pop_front() {
                    if let Some(host) = fw
                        .tabs
                        .iter()
                        .find(|t| t.browser_id == Some(bid))
                        .and_then(|t| t.host())
                    {
                        first_close = Some((bid, host));
                        break;
                    }
                }
                if let Some((first_bid, first_host)) = first_close {
                    let (tx, rx) = std::sync::mpsc::sync_channel(2);
                    fw.pending_workspace_replace = Some(PendingWorkspaceReplace {
                        session,
                        closing_queue,
                        active_closing_browser_id: Some(first_bid),
                        closed_clean_tabs: Vec::new(),
                        waiter: Some(tx),
                    });
                    Ok((vec![DeferredUiCall::CloseBrowserGraceful(first_host)], Some(rx)))
                } else {
                    immediate_pending = Some(PendingWorkspaceReplace {
                        session,
                        closing_queue,
                        active_closing_browser_id: None,
                        closed_clean_tabs: Vec::new(),
                        waiter: None,
                    });
                    Ok((Vec::new(), None))
                }
            });
            let (calls, rx_opt) = res?;
            if let Some(rx) = rx_opt {
                exec_ui_calls(calls);
                Ok(ReplaceStartResult::Deferred(rx))
            } else if let Some(pending) = immediate_pending {
                let count = commit_pending_workspace_replace(wid, pending)?;
                Ok(ReplaceStartResult::Immediate(count))
            } else {
                Err((500, "워크스페이스 교체 상태를 초기화하지 못했습니다.".to_string()))
            }
        })?;

        return match start_res {
            ReplaceStartResult::Immediate(count) => Ok(serde_json::json!({
                "ok": true,
                "mode": "replace",
                "status": "committed",
                "restoredTabs": count,
            })),
            ReplaceStartResult::Deferred(rx) => match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(WorkspaceReplaceOutcome::Committed(count)) => Ok(serde_json::json!({
                    "ok": true,
                    "mode": "replace",
                    "status": "committed",
                    "restoredTabs": count,
                })),
                Ok(WorkspaceReplaceOutcome::PendingBeforeUnload)
                | Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(serde_json::json!({
                    "ok": true,
                    "mode": "replace",
                    "status": "pending_beforeunload",
                })),
                Ok(WorkspaceReplaceOutcome::Cancelled) => Err((
                    409,
                    "열린 페이지에서 나가기를 취소하여 워크스페이스 교체를 중단했습니다.".to_string(),
                )),
            },
        };
    }

    let restored_count = run_on_ui_sync(move || {
        let (plan_tabs, plan_groups, active_offset, split_offset, client, ctx) =
            WINDOWS.with(|map| {
                let map = map.borrow();
                let Some(fw) = map.get(&wid).filter(|w| !w.closing) else {
                    return Err((404, "창을 찾을 수 없습니다.".to_string()));
                };
                if fw.is_private || fw.is_app_window {
                    return Err((
                        403,
                        "비공개 창 또는 앱 창에서는 워크스페이스 세션을 복원할 수 없습니다."
                            .to_string(),
                    ));
                }
                let existing_ids: std::collections::BTreeSet<String> =
                    fw.tab_groups.iter().map(|g| g.id.clone()).collect();
                let plan = naru_browser::workspace_sessions::plan_append_restore(
                    fw.tabs.len(),
                    &existing_ids,
                    &session,
                    MAX_TABS_PER_WINDOW,
                )
                .map_err(|e| (400, e))?;
                Ok((
                    plan.tabs,
                    plan.tab_groups,
                    plan.active_offset,
                    plan.split_offset,
                    fw.client.clone(),
                    fw.chrome_request_context.clone(),
                ))
            })?;

        let now_ms = unix_ms_now();
        let mut built_tabs = Vec::with_capacity(plan_tabs.len());
        for (idx, wt) in plan_tabs.into_iter().enumerate() {
            let is_active = idx == active_offset;
            let is_split = split_offset == Some(idx);
            let restore_sleeping = !wt.pinned
                && !is_active
                && !is_split
                && !naru_browser::tab_sleep::is_internal_or_non_sleepable_url(&wt.url);
            let tab_id = NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed);
            let (view, sleeping, sleeping_url, deferred_extension_url, loading) = if restore_sleeping {
                (None, true, Some(wt.url.clone()), None, false)
            } else {
                let (load_url, deferred) =
                    resolve_browser_view_load_url(&wt.url, crate::app::is_shell_extension_ready());
                let mut t_client = client.clone();
                let mut t_ctx = ctx.clone();
                let mut t_delegate = NaruPaneBrowserViewDelegate::new(wid, PaneRole::Tab(tab_id));
                let Some(view) = browser_view_create(
                    t_client.as_mut(),
                    Some(&CefString::from(load_url)),
                    Some(&BrowserSettings::default()),
                    None,
                    t_ctx.as_mut(),
                    Some(&mut t_delegate),
                ) else {
                    let cleanup_hosts: Vec<BrowserHost> = built_tabs
                        .into_iter()
                        .filter_map(|t: FrameTab| t.host())
                        .collect();
                    if !cleanup_hosts.is_empty() {
                        exec_ui_calls(vec![DeferredUiCall::CloseBrowsersForce(cleanup_hosts)]);
                    }
                    return Err((500, "워크스페이스 탭 뷰를 생성하지 못했습니다.".to_string()));
                };
                (
                    Some(view),
                    false,
                    None,
                    deferred.then(|| wt.url.clone()),
                    true,
                )
            };
            let title = if wt.title.is_empty() {
                initial_title_for_url(&wt.url)
            } else {
                wt.title
            };
            built_tabs.push(FrameTab {
                id: tab_id,
                browser_id: None,
                view,
                url: wt.url,
                title,
                custom_title: None,
                favicon_url: None,
                pending_favicon_url: None,
                loading,
                can_go_back: false,
                can_go_forward: false,
                pinned: wt.pinned,
                muted: false,
                audible: false,
                zoom_levels: None,
                in_split_deck: false,
                group_id: wt.group_id,
                sleeping,
                sleeping_url,
                deferred_extension_url,
                agent_marker: None,
                agent_popup_opener: None,
                last_active_ms: now_ms,
                pending_sleep_blank_navs: 0,
            });
        }

        let restored_len = built_tabs.len();
        let new_active_id = built_tabs
            .get(active_offset)
            .map(|t| t.id)
            .or_else(|| built_tabs.first().map(|t| t.id));
        let new_split_id = split_offset
            .and_then(|i| built_tabs.get(i))
            .map(|t| t.id)
            .filter(|&id| Some(id) != new_active_id);

        let mut abort_hosts = Vec::new();
        let commit_res = WINDOWS.with(|map| {
            let mut map = map.borrow_mut();
            let Some(fw) = map.get_mut(&wid).filter(|w| !w.closing && !w.is_private && !w.is_app_window) else {
                for t in built_tabs {
                    if let Some(h) = t.host() {
                        abort_hosts.push(h);
                    }
                }
                return Err((409, "창 상태가 변경되어 세션 복원을 취소했습니다.".to_string()));
            };
            if fw.tabs.len().saturating_add(built_tabs.len()) > MAX_TABS_PER_WINDOW {
                for t in built_tabs {
                    if let Some(h) = t.host() {
                        abort_hosts.push(h);
                    }
                }
                return Err((
                    400,
                    format!("현재 창 탭 상한({MAX_TABS_PER_WINDOW}개)을 초과하여 추가할 수 없습니다."),
                ));
            }

            let mut calls = Vec::new();
            let _ = exit_reader_mode_in_window(fw, &mut calls);
            for t in &built_tabs {
                if let Some(ref view) = t.view {
                    calls.push(DeferredUiCall::AddChild {
                        parent: fw.content_deck.clone(),
                        view: View::from(view),
                        visible: Some(false),
                    });
                }
            }

            let converted_groups: Vec<frame_session::SavedTabGroup> = plan_groups
                .into_iter()
                .map(|g| frame_session::SavedTabGroup {
                    id: g.id,
                    title: g.title,
                    color: g.color,
                    collapsed: g.collapsed,
                })
                .collect();

            let mut allowed_group_ids = HashSet::new();
            for g in converted_groups {
                if fw.tab_groups.len() < frame_session::MAX_TAB_GROUPS {
                    allowed_group_ids.insert(g.id.clone());
                    fw.tab_groups.push(g);
                }
            }
            for mut t in built_tabs {
                if let Some(ref gid) = t.group_id {
                    if !allowed_group_ids.contains(gid) {
                        t.group_id = None;
                    }
                }
                fw.tabs.push(t);
            }
            fw.tabs.sort_by_key(|t| !t.pinned);
            if let Some(aid) = new_active_id {
                fw.active_tab_id = Some(aid);
                touch_mru_tab(fw, aid);
            } else {
                prune_mru_tabs(fw);
            }
            if new_split_id.is_some() {
                fw.split_tab_id = new_split_id;
            }

            collect_sync_tab_visibility(fw, true, &mut calls);
            publish_window_snapshot(fw);
            persist_window_session(fw, true, false);
            Ok(calls)
        });

        if !abort_hosts.is_empty() {
            exec_ui_calls(vec![DeferredUiCall::CloseBrowsersForce(abort_hosts)]);
        }
        let calls = commit_res?;
        exec_ui_calls(calls);
        backfill_window_browser_ids(wid);
        Ok(restored_len)
    })?;

    Ok(serde_json::json!({
        "ok": true,
        "mode": mode_owned,
        "restoredTabs": restored_count,
    }))
}

fn resolve_initial_url_for_mode(url: &str, is_private: bool) -> String {
    if is_private && config::is_new_tab_url(url) {
        "about:blank".to_string()
    } else if config::is_new_tab_url(url) {
        config::shell_new_tab_url()
    } else {
        url.to_string()
    }
}

fn initial_title_for_url(url: &str) -> String {
    if config::is_new_tab_url(url) {
        return "새 탭".to_string();
    }
    if url == "about:blank" {
        return "빈 페이지".to_string();
    }
    if let Some(rest) = url.strip_prefix(config::shell_origin().as_str()) {
        return match rest.split(['?', '#']).next() {
            Some("/conversation.html") => "나루 대화",
            Some("/vault.html") => "나루 Vault",
            Some("/settings.html") => "나루 설정",
            Some("/tasks.html") => "작업",
            Some("/routines.html") => "예약 루틴",
            Some("/context-activity.html") => "상황 인식 · OCR",
            Some("/cloud-sync.html") => "클라우드 동기화",
            Some("/profiles.html") => "프로필",
            Some("/device-management.html") => "기기 관리",
            _ => "나루",
        }
        .to_string();
    }
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "새 탭".to_string())
}

fn convert_tab_to_native_start(
    fw: &mut FrameWindow,
    pos: usize,
    newtab_url: String,
    calls: &mut Vec<DeferredUiCall>,
) {
    let content_deck = fw.content_deck.clone();
    let split_deck = fw.split_deck.clone();
    let Some(tab) = fw.tabs.get_mut(pos) else {
        return;
    };
    tab.url = newtab_url.clone();
    tab.title = initial_title_for_url(&newtab_url);
    tab.custom_title = None;
    tab.favicon_url = None;
    tab.pending_favicon_url = None;
    tab.loading = false;
    tab.can_go_back = false;
    tab.can_go_forward = false;
    tab.audible = false;
    tab.sleeping = false;
    tab.sleeping_url = None;
    tab.pending_sleep_blank_navs = 0;

    let dying_bid = tab.browser_id.take();
    if let Some(old_view) = tab.view.take() {
        let from = if tab.in_split_deck {
            split_deck
        } else {
            content_deck
        };
        tab.in_split_deck = false;
        calls.push(DeferredUiCall::DetachView {
            view: View::from(&old_view),
            from,
        });
        if let Some(host) = old_view.browser().and_then(|b| b.host()) {
            if host.has_dev_tools() != 0 {
                calls.push(DeferredUiCall::CloseDevTools(host.clone()));
            }
            calls.push(DeferredUiCall::CloseBrowsersForce(vec![host]));
        }
    }
    if let Some(bid) = dying_bid {
        mark_browser_closing(bid);
        let mut lock = shared_lock();
        lock.chrome_browsers.remove(&bid);
        lock.browser_to_window.remove(&bid);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NativeMemoryPreset {
    Balanced,
    Ultra,
    Relaxed,
}

fn memory_preset_for_config(cfg: &naru_browser::tab_sleep::TabSleepConfig) -> NativeMemoryPreset {
    if cfg.ultra_eco_mode {
        NativeMemoryPreset::Ultra
    } else if cfg.max_awake_tabs >= 6 || cfg.sleep_after_secs >= 600 {
        NativeMemoryPreset::Relaxed
    } else {
        NativeMemoryPreset::Balanced
    }
}

fn next_memory_preset(cur: NativeMemoryPreset) -> NativeMemoryPreset {
    match cur {
        NativeMemoryPreset::Balanced => NativeMemoryPreset::Ultra,
        NativeMemoryPreset::Ultra => NativeMemoryPreset::Relaxed,
        NativeMemoryPreset::Relaxed => NativeMemoryPreset::Balanced,
    }
}

fn preset_badge(preset: NativeMemoryPreset) -> (&'static str, String) {
    match preset {
        NativeMemoryPreset::Balanced => (
            "균형",
            "메모리 절전: 균형 (활성 탭 4개 · 5분 · GPU 유지 · 클릭 시 전환)".to_string(),
        ),
        NativeMemoryPreset::Ultra => (
            "절약",
            "메모리 절전: 절약 (활성 탭 2개 · 2분 · 프로세스 절약 · 클릭 시 전환)".to_string(),
        ),
        NativeMemoryPreset::Relaxed => (
            "여유",
            "메모리 절전: 여유 (활성 탭 10개 · 15분 · 클릭 시 전환)".to_string(),
        ),
    }
}

fn queue_native_sync_cell(window_id: i32, pending: &Cell<bool>) {
    if !pending.replace(true) {
        let _ = ui_thread::post(move || sync_native_chrome(window_id));
    }
}

fn sync_native_chrome(window_id: i32) {
    let sleep_cfg = config::try_get()
        .and_then(|c| naru_browser::tab_sleep::load_config(&c.profile_dir).ok())
        .unwrap_or_default();
    let preset = memory_preset_for_config(&sleep_cfg);
    let (preset_label, preset_tooltip) = preset_badge(preset);
    let adblock_engine = naru_browser::adblock::global_engine();

    let state = WINDOWS.with(|map| {
        let Ok(map) = map.try_borrow() else {
            return None;
        };
        let fw = map.get(&window_id)?;
        fw.native_sync_pending.set(false);
        if fw.closing || !fw.has_native_chrome {
            return None;
        }
        let active_tab = fw.active_tab_id.and_then(|aid| fw.tabs.iter().find(|t| t.id == aid));
        let active_url = active_tab.map(|t| t.url.clone()).unwrap_or_default();
        let active_is_start = active_tab.is_some_and(is_start_tab);
        let active_loading = active_tab.is_some_and(|t| t.loading);
        let can_go_back = active_tab.is_some_and(|t| t.can_go_back);
        let can_go_forward = active_tab.is_some_and(|t| t.can_go_forward);
        let bookmarked = !fw.is_private
            && !active_url.is_empty()
            && shared_lock()
                .bookmarks
                .iter()
                .any(|b| b.url == active_url);
        let sleeping_tabs = fw.tabs.iter().filter(|t| t.sleeping).count();
        let tabs = fw
            .tabs
            .iter()
            .map(|t| native_chrome::NativeTabItem {
                id: t.id,
                title: t.custom_title.clone().unwrap_or_else(|| t.title.clone()),
                active: Some(t.id) == fw.active_tab_id,
                sleeping: t.sleeping,
                pinned: t.pinned,
                audible: t.audible,
                loading: t.loading,
                is_agent: t.agent_marker.is_some()
                    || t.agent_popup_opener.is_some()
                    || t.group_id.as_deref() == Some(AGENT_TAB_GROUP_ID),
            })
            .collect();
        Some(native_chrome::NativeSyncState {
            is_private: fw.is_private,
            is_app_window: fw.is_app_window,
            dark_theme: fw.dark_theme,
            active_url,
            active_is_start,
            active_loading,
            can_go_back,
            can_go_forward,
            bookmarked,
            adblock_enabled: adblock_engine.is_enabled(),
            adblock_blocked: adblock_engine.blocked_count(),
            sleeping_tabs,
            preset_label,
            preset_tooltip,
            sidepanel_open: !fw.is_private && fw.sidepanel_open,
            start_ask_mode: !fw.is_private && fw.native_start_ask_mode,
            tabs,
        })
    });
    let Some(state) = state else {
        return;
    };
    NATIVE_CHROME.with(|map| {
        if let Ok(mut map) = map.try_borrow_mut() {
            if let Some(nc) = map.get_mut(&window_id) {
                nc.sync(&state);
            }
        }
    });
}

fn force_sync_native_chrome(window_id: i32) {
    let desired_omni = WINDOWS.with(|map| {
        map.try_borrow().ok().and_then(|m| {
            let fw = m.get(&window_id)?;
            if fw.closing || !fw.has_native_chrome {
                return None;
            }
            let active_tab = fw.active_tab_id.and_then(|aid| fw.tabs.iter().find(|t| t.id == aid));
            let active_is_start = active_tab.is_some_and(is_start_tab);
            Some(if active_is_start {
                String::new()
            } else {
                active_tab.map(|t| t.url.clone()).unwrap_or_default()
            })
        })
    });
    if let Some(url) = desired_omni {
        NATIVE_CHROME.with(|map| {
            if let Ok(mut map) = map.try_borrow_mut() {
                if let Some(nc) = map.get_mut(&window_id) {
                    nc.force_omnibox_url(&url);
                }
            }
        });
    }
    sync_native_chrome(window_id);
}

fn escape_native_textfield(window_id: i32) {
    force_sync_native_chrome(window_id);
    let call = WINDOWS.with(|map| {
        let Ok(map) = map.try_borrow() else {
            return None;
        };
        let fw = map.get(&window_id)?;
        if fw.closing {
            return None;
        }
        let active_tab = fw.active_tab_id.and_then(|aid| fw.tabs.iter().find(|t| t.id == aid));
        if active_tab.is_some_and(is_start_tab) {
            fw.native_start_input
                .clone()
                .map(|tf| DeferredUiCall::RequestTextfieldFocus {
                    tf,
                    select_all: false,
                })
        } else {
            active_tab
                .and_then(|t| t.view.clone())
                .map(DeferredUiCall::RequestFocus)
        }
    });
    if let Some(c) = call {
        exec_ui_calls(vec![c]);
    }
}

fn clear_native_sleep_flash(window_id: i32) {
    let sleeping_tabs = WINDOWS.with(|map| {
        map.try_borrow()
            .ok()
            .and_then(|m| m.get(&window_id).map(|fw| fw.tabs.iter().filter(|t| t.sleeping).count()))
    });
    let Some(count) = sleeping_tabs else {
        return;
    };
    NATIVE_CHROME.with(|map| {
        if let Ok(map) = map.try_borrow() {
            if let Some(nc) = map.get(&window_id) {
                nc.clear_sleep_flash(count);
            }
        }
    });
}

fn update_native_drag_regions(window_id: i32) {
    let info = WINDOWS.with(|map| {
        let Ok(map) = map.try_borrow() else {
            return None;
        };
        let fw = map.get(&window_id)?;
        if fw.closing || !fw.has_native_chrome {
            return None;
        }
        Some((fw.window.clone(), fw.tabs.len(), fw.custom_drag_regions))
    });
    let Some((window, tab_count, custom_drag_regions)) = info else {
        return;
    };
    let regions = NATIVE_CHROME.with(|map| {
        map.try_borrow().ok().and_then(|m| {
            m.get(&window_id).map(|nc| {
                nc.relayout_tab_list(tab_count);
                nc.compute_drag_regions(&window)
            })
        })
    });
    if custom_drag_regions {
        return;
    }
    let Some(regions) = regions else {
        return;
    };
    let calls = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return Vec::new();
        };
        let Some(fw) = map.get_mut(&window_id) else {
            return Vec::new();
        };
        if fw.closing || fw.custom_drag_regions {
            return Vec::new();
        }
        let mut calls = Vec::new();
        push_drag_regions_if_changed(fw, regions, &mut calls);
        calls
    });
    if !calls.is_empty() {
        exec_ui_calls(calls);
    }
}

fn handle_native_submit(window_id: i32, is_start_box: bool, text: String) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let ask_mode = WINDOWS.with(|map| {
        map.try_borrow()
            .ok()
            .and_then(|m| {
                m.get(&window_id)
                    .map(|fw| !fw.closing && !fw.is_private && !fw.is_app_window && fw.native_start_ask_mode)
            })
            .unwrap_or(false)
    });
    if is_start_box && ask_mode {
        let calls = WINDOWS.with(|map| {
            let Ok(mut map) = map.try_borrow_mut() else {
                return None;
            };
            let fw = map.get_mut(&window_id)?;
            if fw.closing || fw.is_private || fw.is_app_window {
                return None;
            }
            let prompt: String = trimmed.chars().take(8000).collect();
            let seq = NEXT_SELECTION_PROMPT_SEQ.fetch_add(1, Ordering::AcqRel);
            fw.pending_selection_prompt = Some(PendingSelectionPrompt {
                seq,
                kind: "ask".to_string(),
                prompt,
                source_title: "나루 시작 화면".to_string(),
                source_url: String::new(),
            });
            fw.sidepanel_closed_at_ms = None;
            let mut ui_calls = Vec::new();
            if !fw.sidepanel_open {
                fw.sidepanel_open = true;
                collect_relayout_chrome(fw, &mut ui_calls);
                persist_window_session(fw, true, false);
            }
            if let Some(ref view) = fw.sidepanel_view {
                ui_calls.push(DeferredUiCall::NotifySelectionPrompt(view.clone()));
            } else {
                ui_calls.push(DeferredUiCall::EnsureSidepanelView {
                    window_id: fw.window_id,
                    notify_selection_prompt: true,
                });
            }
            publish_window_snapshot(fw);
            Some(ui_calls)
        });
        if let Some(ui_calls) = calls {
            NATIVE_CHROME.with(|map| {
                if let Ok(map) = map.try_borrow() {
                    if let Some(nc) = map.get(&window_id) {
                        nc.start_input.set_text(Some(&CefString::from("")));
                    }
                }
            });
            if !ui_calls.is_empty() {
                exec_ui_calls(ui_calls);
            }
        }
        return;
    }
    let Ok(url) = normalize_omnibox_input(trimmed) else {
        return;
    };
    if is_start_box {
        NATIVE_CHROME.with(|map| {
            if let Ok(map) = map.try_borrow() {
                if let Some(nc) = map.get(&window_id) {
                    nc.start_input.set_text(Some(&CefString::from("")));
                }
            }
        });
    }
    apply_action_on_ui(Some(window_id), FrameAction::Navigate { url });
}

fn open_media_for_tab(fw: &FrameWindow, tab_id: i32) {
    if fw.closing || fw.is_private || fw.is_app_window || fw.reader_tab_id.is_some()
        || fw.active_tab_id != Some(tab_id)
    {
        return;
    }
    let Some(tab) = fw.tabs.iter().find(|t| t.id == tab_id && !t.sleeping) else { return };
    let Some(browser) = tab.browser() else { return };
    if crate::tabs::is_off_the_record(&browser) { return }
    let Some(frame) = browser.main_frame() else { return };
    let live = CefString::from(&frame.url()).to_string();
    if live == tab.url {
        crate::media_window::open(&live);
    }
}

fn handle_native_action(window_id: i32, action: native_chrome::NativeAction) {
    use native_chrome::NativeAction;
    match action {
        NativeAction::ToggleSidebar => {
            apply_action_on_ui(Some(window_id), FrameAction::ToggleSidebar);
        }
        NativeAction::GoBack => apply_action_on_ui(Some(window_id), FrameAction::GoBack),
        NativeAction::GoForward => apply_action_on_ui(Some(window_id), FrameAction::GoForward),
        NativeAction::Reload => apply_action_on_ui(Some(window_id), FrameAction::Reload),
        NativeAction::OpenMediaWindow => WINDOWS.with(|map| {
            let Ok(map) = map.try_borrow() else { return };
            if let Some(fw) = map.get(&window_id) {
                if let Some(id) = fw.active_tab_id { open_media_for_tab(fw, id); }
            }
        }),
        NativeAction::Minimize => apply_action_on_ui(Some(window_id), FrameAction::WindowMinimize),
        NativeAction::MaximizeRestore => {
            apply_action_on_ui(Some(window_id), FrameAction::WindowMaximizeToggle);
        }
        NativeAction::CloseWindow => apply_action_on_ui(Some(window_id), FrameAction::WindowClose),
        NativeAction::ToggleSidePanel => {
            apply_action_on_ui(Some(window_id), FrameAction::ToggleSidePanel);
        }
        NativeAction::NewTab => {
            let is_private = WINDOWS.with(|map| {
                map.try_borrow()
                    .ok()
                    .and_then(|m| m.get(&window_id).map(|fw| fw.is_private))
                    .unwrap_or(false)
            });
            let url = if is_private {
                "about:blank".to_string()
            } else {
                config::shell_new_tab_url()
            };
            apply_action_on_ui(
                Some(window_id),
                FrameAction::CreateTab {
                    url,
                    activate: true,
                    after_tab_id: None,
                },
            );
        }
        NativeAction::ActivateTab(tab_id) => {
            apply_action_on_ui(Some(window_id), FrameAction::ActivateTab { tab_id });
        }
        NativeAction::CloseTab(tab_id) => {
            apply_action_on_ui(Some(window_id), FrameAction::CloseTab { tab_id });
        }
        NativeAction::OpenNaruPage(page) => {
            apply_action_on_ui(
                Some(window_id),
                FrameAction::OpenNaruPage {
                    page: page.to_string(),
                },
            );
        }
        NativeAction::OpenQuickUrl(url) => {
            apply_action_on_ui(
                Some(window_id),
                FrameAction::Navigate {
                    url: url.to_string(),
                },
            );
        }
        NativeAction::SetStartMode(ask) => {
            let changed = WINDOWS.with(|map| {
                let Ok(mut map) = map.try_borrow_mut() else {
                    return false;
                };
                let Some(fw) = map.get_mut(&window_id) else {
                    return false;
                };
                let next = ask && !fw.is_private;
                if fw.native_start_ask_mode != next {
                    fw.native_start_ask_mode = next;
                    true
                } else {
                    false
                }
            });
            if changed {
                sync_native_chrome(window_id);
            }
        }
        NativeAction::SleepInactiveTabs => {
            apply_action_on_ui(Some(window_id), FrameAction::SleepInactiveTabs);
            NATIVE_CHROME.with(|map| {
                if let Ok(map) = map.try_borrow() {
                    if let Some(nc) = map.get(&window_id) {
                        nc.flash_sleep_done(window_id);
                    }
                }
            });
        }
        NativeAction::ToggleBookmark => {
            let bm_action = WINDOWS.with(|map| {
                let Ok(map) = map.try_borrow() else {
                    return None;
                };
                let fw = map.get(&window_id)?;
                if fw.is_private {
                    return None;
                }
                let active = fw
                    .active_tab_id
                    .and_then(|aid| fw.tabs.iter().find(|t| t.id == aid))?;
                let parsed = url::Url::parse(&active.url).ok()?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return None;
                }
                let url = active.url.clone();
                let label = if active.title.trim().is_empty() {
                    url.clone()
                } else {
                    active.title.clone()
                };
                let existing_id = shared_lock()
                    .bookmarks
                    .iter()
                    .find(|b| b.url == url)
                    .map(|b| b.id.clone());
                Some(match existing_id {
                    Some(id) => FrameAction::RemoveBookmark { id },
                    None => FrameAction::AddBookmark { label, url },
                })
            });
            if let Some(act) = bm_action {
                apply_action_on_ui(Some(window_id), act);
            }
        }
        NativeAction::ToggleAdblock => {
            let allow = WINDOWS.with(|map| {
                map.try_borrow()
                    .ok()
                    .and_then(|m| m.get(&window_id).map(|fw| !fw.closing && !fw.is_private))
                    .unwrap_or(false)
            });
            if !allow {
                return;
            }
            let Some(cfg) = config::try_get() else {
                return;
            };
            let profile_dir = cfg.profile_dir.clone();
            let next_enabled = !naru_browser::adblock::global_engine().is_enabled();
            let body = serde_json::json!({
                "action": "set_enabled",
                "enabled": next_enabled,
            })
            .to_string()
            .into_bytes();
            let _ = std::thread::Builder::new()
                .name("naru-native-adblock".into())
                .spawn(move || {
                    if let Err(err) = naru_browser::adblock::handle_request(&profile_dir, &body) {
                        config::host_log(&format!("native_chrome: adblock toggle failed: {err}"));
                    }
                    let _ = ui_thread::post(move || sync_native_chrome(window_id));
                });
        }
        NativeAction::CycleMemoryPreset => {
            let Some(cfg) = config::try_get() else {
                return;
            };
            let profile_dir = cfg.profile_dir.clone();
            let current = naru_browser::tab_sleep::load_config(&profile_dir).unwrap_or_default();
            let next = next_memory_preset(memory_preset_for_config(&current));
            let body = match next {
                NativeMemoryPreset::Balanced => serde_json::json!({
                    "action": "update",
                    "enabled": true,
                    "sleep_after_secs": 300,
                    "max_awake_tabs": 4,
                    "ultra_eco_mode": false,
                }),
                NativeMemoryPreset::Ultra => serde_json::json!({
                    "action": "update",
                    "enabled": true,
                    "sleep_after_secs": 120,
                    "max_awake_tabs": 2,
                    "ultra_eco_mode": true,
                }),
                NativeMemoryPreset::Relaxed => serde_json::json!({
                    "action": "update",
                    "enabled": true,
                    "sleep_after_secs": 900,
                    "max_awake_tabs": 10,
                    "ultra_eco_mode": false,
                }),
            }
            .to_string()
            .into_bytes();
            let _ = std::thread::Builder::new()
                .name("naru-native-preset".into())
                .spawn(move || {
                    if let Err(err) = naru_browser::tab_sleep::handle_request(&profile_dir, &body) {
                        config::host_log(&format!("native_chrome: preset cycle failed: {err}"));
                    }
                    let _ = ui_thread::post(move || sync_native_chrome(window_id));
                });
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneSplitterKind {
    LeftSidebar,
    RightSidePanel,
}

fn hit_test_pane_splitter(
    x_dip: i32,
    y_dip: i32,
    win_w_dip: i32,
    sidebar_collapsed: bool,
    sidebar_width: i32,
    sidepanel_open: bool,
    sidepanel_width: i32,
) -> Option<PaneSplitterKind> {
    if !sidebar_collapsed
        && y_dip >= 0
        && x_dip >= sidebar_width - 2
        && x_dip <= sidebar_width + LEFT_SPLITTER_WIDTH_DIP + 2
    {
        return Some(PaneSplitterKind::LeftSidebar);
    }
    if sidepanel_open && y_dip >= TOPBAR_HEIGHT_DIP {
        let right_x = win_w_dip - CANVAS_GAP_DIP - sidepanel_width;
        if x_dip >= right_x - RIGHT_SPLITTER_WIDTH_DIP - WORKSPACE_BETWEEN_GAP_DIP * 2
            && x_dip <= right_x + 2
        {
            return Some(PaneSplitterKind::RightSidePanel);
        }
    }
    None
}

fn splitter_grab_offset_dip(
    kind: PaneSplitterKind,
    x_dip: i32,
    win_w_dip: i32,
    sidebar_width: i32,
    sidepanel_width: i32,
) -> i32 {
    let anchor_x = match kind {
        PaneSplitterKind::LeftSidebar => sidebar_width + LEFT_SPLITTER_WIDTH_DIP / 2,
        PaneSplitterKind::RightSidePanel => {
            win_w_dip
                - CANVAS_GAP_DIP
                - WORKSPACE_BETWEEN_GAP_DIP
                - RIGHT_SPLITTER_WIDTH_DIP / 2
                - sidepanel_width
        }
    };
    x_dip.saturating_sub(anchor_x)
}

fn compute_resized_pane_width(
    kind: PaneSplitterKind,
    x_dip: i32,
    win_w_dip: i32,
    sidebar_collapsed: bool,
    sidebar_width: i32,
    sidepanel_open: bool,
    sidepanel_width: i32,
) -> i32 {
    match kind {
        PaneSplitterKind::LeftSidebar => {
            let right_reserved = if sidepanel_open {
                sidepanel_width
                    + RIGHT_SPLITTER_WIDTH_DIP
                    + WORKSPACE_BETWEEN_GAP_DIP * 2
                    + CANVAS_GAP_DIP
            } else {
                CANVAS_GAP_DIP
            };
            let max_allowed = (win_w_dip - right_reserved - MIN_CONTENT_WIDTH_DIP)
                .max(frame_session::MIN_SIDEBAR_WIDTH);
            frame_session::clamp_sidebar_width(
                x_dip.saturating_sub(LEFT_SPLITTER_WIDTH_DIP / 2).min(max_allowed),
            )
        }
        PaneSplitterKind::RightSidePanel => {
            let left_reserved = if sidebar_collapsed {
                0
            } else {
                sidebar_width + LEFT_SPLITTER_WIDTH_DIP
            };
            let max_allowed = (win_w_dip - left_reserved - CANVAS_GAP_DIP - MIN_CONTENT_WIDTH_DIP)
                .max(frame_session::MIN_SIDEPANEL_WIDTH);
            frame_session::clamp_sidepanel_width(
                (win_w_dip
                    - CANVAS_GAP_DIP
                    - x_dip
                    - WORKSPACE_BETWEEN_GAP_DIP
                    - RIGHT_SPLITTER_WIDTH_DIP / 2)
                    .min(max_allowed),
            )
        }
    }
}

fn apply_live_pane_resize(window_id: i32, kind: PaneSplitterKind, width: i32, persist: bool) {
    let calls = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return None;
        };
        let fw = map.get_mut(&window_id)?;
        if fw.closing {
            return Some(Vec::new());
        }
        let mut changed = false;
        match kind {
            PaneSplitterKind::LeftSidebar => {
                if !fw.sidebar_collapsed && fw.sidebar_width != width {
                    fw.sidebar_width = width;
                    changed = true;
                }
            }
            PaneSplitterKind::RightSidePanel => {
                if !fw.is_private && fw.sidepanel_open && fw.sidepanel_width != width {
                    fw.sidepanel_width = width;
                    changed = true;
                }
            }
        }
        let mut calls = Vec::new();
        if changed {
            collect_relayout_chrome(fw, &mut calls);
            if persist {
                publish_window_snapshot(fw);
                persist_window_session(fw, true, false);
            }
        }
        Some(calls)
    });
    match calls {
        Some(c) if !c.is_empty() => exec_ui_calls(c),
        Some(_) => {}
        None => {
            let _ = ui_thread::post(move || apply_live_pane_resize(window_id, kind, width, persist));
        }
    }
}

fn finish_pane_resize(window_id: i32) {
    let ok = WINDOWS.with(|map| {
        let Ok(mut map) = map.try_borrow_mut() else {
            return false;
        };
        if let Some(fw) = map.get_mut(&window_id).filter(|w| !w.closing) {
            publish_window_snapshot(fw);
            persist_window_session(fw, true, false);
        }
        true
    });
    if !ok {
        let _ = ui_thread::post(move || finish_pane_resize(window_id));
    }
}

#[cfg(windows)]
mod win_pane_resize {
    use super::*;
    use std::ffi::c_void;

    const PANE_RESIZE_SUBCLASS_ID: usize = 0x4E41_5255_5253; // "NARURS"
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_CANCELMODE: u32 = 0x001F;
    const WM_SETCURSOR: u32 = 0x0020;
    const WM_NCDESTROY: u32 = 0x0082;
    const WM_CAPTURECHANGED: u32 = 0x0215;
    const HTCLIENT: usize = 1;
    const IDC_SIZEWE: usize = 32644;

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[derive(Clone, Copy)]
    struct ActivePaneDrag {
        window_id: i32,
        kind: PaneSplitterKind,
        grab_offset_dip: i32,
    }

    thread_local! {
        static PANE_DRAG: Cell<Option<ActivePaneDrag>> = const { Cell::new(None) };
    }

    #[link(name = "user32")]
    extern "system" {
        fn LoadCursorW(h_instance: *mut c_void, lp_cursor_name: *const u16) -> *mut c_void;
        fn SetCursor(h_cursor: *mut c_void) -> *mut c_void;
        fn SetCapture(h_wnd: *mut c_void) -> *mut c_void;
        fn ReleaseCapture() -> i32;
        fn GetCursorPos(lp_point: *mut Point) -> i32;
        fn ScreenToClient(h_wnd: *mut c_void, lp_point: *mut Point) -> i32;
        fn GetClientRect(h_wnd: *mut c_void, lp_rect: *mut WinRect) -> i32;
        fn GetDpiForWindow(hwnd: *mut c_void) -> u32;
    }

    #[link(name = "comctl32")]
    extern "system" {
        fn SetWindowSubclass(
            h_wnd: *mut c_void,
            pfn_subclass: unsafe extern "system" fn(
                *mut c_void,
                u32,
                usize,
                isize,
                usize,
                usize,
            ) -> isize,
            u_id_subclass: usize,
            dw_ref_data: usize,
        ) -> i32;
        fn RemoveWindowSubclass(
            h_wnd: *mut c_void,
            pfn_subclass: unsafe extern "system" fn(
                *mut c_void,
                u32,
                usize,
                isize,
                usize,
                usize,
            ) -> isize,
            u_id_subclass: usize,
        ) -> i32;
        fn DefSubclassProc(h_wnd: *mut c_void, u_msg: u32, w_param: usize, l_param: isize) -> isize;
    }

    fn px_to_dip(px: i32, dpi: u32) -> i32 {
        let d = if dpi == 0 { 96 } else { dpi as i32 };
        (px * 96 + if px >= 0 { d / 2 } else { -d / 2 }) / d
    }

    fn sizewe_cursor() -> *mut c_void {
        // SAFETY: passing integer resource ID via MAKEINTRESOURCEW(IDC_SIZEWE).
        unsafe { LoadCursorW(std::ptr::null_mut(), IDC_SIZEWE as *const u16) }
    }

    fn read_window_geom(window_id: i32) -> Option<(bool, i32, bool, i32)> {
        WINDOWS.with(|map| {
            map.try_borrow().ok().and_then(|m| {
                let fw = m.get(&window_id)?;
                if fw.closing {
                    return None;
                }
                Some((
                    fw.sidebar_collapsed,
                    fw.sidebar_width,
                    !fw.is_private && fw.sidepanel_open,
                    fw.sidepanel_width,
                ))
            })
        })
    }

    fn hit_test_at_client_dip(window_id: i32, x_dip: i32, y_dip: i32, win_w_dip: i32) -> Option<PaneSplitterKind> {
        let (sb_col, sb_w, sp_open, sp_w) = read_window_geom(window_id)?;
        hit_test_pane_splitter(x_dip, y_dip, win_w_dip, sb_col, sb_w, sp_open, sp_w)
    }

    unsafe fn client_metrics(hwnd: *mut c_void) -> (i32, u32) {
        let mut rc = WinRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        GetClientRect(hwnd, &mut rc);
        let dpi = GetDpiForWindow(hwnd);
        (px_to_dip((rc.right - rc.left).max(0), dpi), dpi)
    }

    unsafe extern "system" fn pane_resize_subclass_proc(
        hwnd: *mut c_void,
        msg: u32,
        w_param: usize,
        l_param: isize,
        u_id_subclass: usize,
        dw_ref_data: usize,
    ) -> isize {
        let window_id = dw_ref_data as i32;
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if msg == WM_NCDESTROY {
                PANE_DRAG.with(|d| {
                    if d.get().is_some_and(|a| a.window_id == window_id) {
                        d.set(None);
                    }
                });
                RemoveWindowSubclass(hwnd, pane_resize_subclass_proc, u_id_subclass);
                return DefSubclassProc(hwnd, msg, w_param, l_param);
            }

            if msg == WM_SETCURSOR && (l_param as usize & 0xFFFF) == HTCLIENT {
                let active_here = PANE_DRAG.with(|d| d.get().is_some_and(|a| a.window_id == window_id));
                let mut hit = active_here;
                if !hit {
                    let mut pt = Point { x: 0, y: 0 };
                    if GetCursorPos(&mut pt) != 0 && ScreenToClient(hwnd, &mut pt) != 0 {
                        let (win_w_dip, dpi) = client_metrics(hwnd);
                        hit = hit_test_at_client_dip(
                            window_id,
                            px_to_dip(pt.x, dpi),
                            px_to_dip(pt.y, dpi),
                            win_w_dip,
                        )
                        .is_some();
                    }
                }
                if hit {
                    let cur = sizewe_cursor();
                    if !cur.is_null() {
                        SetCursor(cur);
                        return 1;
                    }
                }
            }

            if msg == WM_LBUTTONDOWN {
                let (win_w_dip, dpi) = client_metrics(hwnd);
                let x_px = ((l_param as usize & 0xFFFF) as u16) as i16 as i32;
                let y_px = (((l_param as usize >> 16) & 0xFFFF) as u16) as i16 as i32;
                let x_dip = px_to_dip(x_px, dpi);
                let y_dip = px_to_dip(y_px, dpi);
                if let Some((sb_col, sb_w, sp_open, sp_w)) = read_window_geom(window_id) {
                    if let Some(kind) =
                        hit_test_pane_splitter(x_dip, y_dip, win_w_dip, sb_col, sb_w, sp_open, sp_w)
                    {
                        let grab_offset_dip =
                            splitter_grab_offset_dip(kind, x_dip, win_w_dip, sb_w, sp_w);
                        PANE_DRAG.with(|d| {
                            d.set(Some(ActivePaneDrag {
                                window_id,
                                kind,
                                grab_offset_dip,
                            }))
                        });
                        SetCapture(hwnd);
                        let cur = sizewe_cursor();
                        if !cur.is_null() {
                            SetCursor(cur);
                        }
                        return 0;
                    }
                }
            }

            if msg == WM_LBUTTONDBLCLK {
                let (win_w_dip, dpi) = client_metrics(hwnd);
                let x_px = ((l_param as usize & 0xFFFF) as u16) as i16 as i32;
                let y_px = (((l_param as usize >> 16) & 0xFFFF) as u16) as i16 as i32;
                if let Some(kind) = hit_test_at_client_dip(
                    window_id,
                    px_to_dip(x_px, dpi),
                    px_to_dip(y_px, dpi),
                    win_w_dip,
                ) {
                    let def_w = match kind {
                        PaneSplitterKind::LeftSidebar => SIDEBAR_WIDTH_DIP,
                        PaneSplitterKind::RightSidePanel => SIDEPANEL_WIDTH_DIP,
                    };
                    apply_live_pane_resize(window_id, kind, def_w, true);
                    return 0;
                }
            }

            if msg == WM_MOUSEMOVE {
                if let Some(active) = PANE_DRAG.with(|d| d.get()).filter(|a| a.window_id == window_id) {
                    let (win_w_dip, dpi) = client_metrics(hwnd);
                    let x_px = ((l_param as usize & 0xFFFF) as u16) as i16 as i32;
                    let x_dip = px_to_dip(x_px, dpi);
                    if let Some((sb_col, sb_w, sp_open, sp_w)) = read_window_geom(window_id) {
                        let next_w = compute_resized_pane_width(
                            active.kind,
                            x_dip.saturating_sub(active.grab_offset_dip),
                            win_w_dip,
                            sb_col,
                            sb_w,
                            sp_open,
                            sp_w,
                        );
                        apply_live_pane_resize(window_id, active.kind, next_w, false);
                    }
                    let cur = sizewe_cursor();
                    if !cur.is_null() {
                        SetCursor(cur);
                    }
                    return 0;
                }
            }

            if msg == WM_LBUTTONUP {
                let ended = PANE_DRAG.with(|d| {
                    if d.get().is_some_and(|a| a.window_id == window_id) {
                        d.set(None);
                        true
                    } else {
                        false
                    }
                });
                if ended {
                    ReleaseCapture();
                    finish_pane_resize(window_id);
                    return 0;
                }
            }

            if msg == WM_CAPTURECHANGED || msg == WM_CANCELMODE {
                let ended = PANE_DRAG.with(|d| {
                    if d.get().is_some_and(|a| a.window_id == window_id) {
                        d.set(None);
                        true
                    } else {
                        false
                    }
                });
                if ended {
                    finish_pane_resize(window_id);
                }
            }

            DefSubclassProc(hwnd, msg, w_param, l_param)
        }));
        match res {
            Ok(val) => val,
            Err(_) => unsafe { DefSubclassProc(hwnd, msg, w_param, l_param) },
        }
    }

    pub(super) fn install_pane_resize_subclass(window_id: i32, window: &Window) {
        let hwnd = window.window_handle().0 as *mut c_void;
        if hwnd.is_null() {
            return;
        }
        // SAFETY: runs on UI thread owning the Win32 HWND; removed on WM_NCDESTROY.
        let ok = unsafe {
            SetWindowSubclass(
                hwnd,
                pane_resize_subclass_proc,
                PANE_RESIZE_SUBCLASS_ID,
                window_id as usize,
            )
        };
        if ok == 0 {
            config::host_log(&format!(
                "frame: SetWindowSubclass failed for window_id={window_id}"
            ));
        }
    }
}

#[cfg(windows)]
use win_pane_resize::install_pane_resize_subclass;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_newtab_navigation_returns_host_tab_id() {
        let caller_browser_id = 29;
        let caller_tab_id = 7;
        let url = "https://example.test/";
        let mut loaded = None;
        let result = navigate_newtab_for_owner((42, 2, caller_tab_id), url.into(), false, |url| {
            loaded = Some((caller_browser_id, url.to_owned()));
            Ok(())
        })
        .unwrap();

        assert_eq!(loaded, Some((caller_browser_id, url.into())));
        assert_eq!(result.window_id, 42);
        assert_eq!(result.tab_id, caller_tab_id);
        assert_ne!(result.tab_id, caller_browser_id);
        assert_eq!(result.url, url);
    }

    #[test]
    fn only_foreground_ordinary_windows_record_profile_activation() {
        for (private, app) in [(true, false), (false, true)] {
            let window = Cell::new(ProfileActivation::for_window(private, app, false));
            for active in [true, false, true] {
                assert!(!ProfileActivation::should_record(&window, active));
            }
        }
        let window = Cell::new(ProfileActivation::for_window(false, false, false));
        assert!(ProfileActivation::should_record(&window, true));
        assert!(!ProfileActivation::should_record(&window, false));

        for focused_at_startup in [true, false] {
            let wake = Cell::new(ProfileActivation::for_window(false, false, true));
            assert!(!ProfileActivation::should_record(&wake, true));
            wake.set(ProfileActivation::after_cli_show(focused_at_startup));
            if focused_at_startup {
                assert!(!ProfileActivation::should_record(&wake, true));
                assert!(!ProfileActivation::should_record(&wake, false));
            }
            assert!(ProfileActivation::should_record(&wake, true));
        }
    }

    #[test]
    fn omnibox_normalizes_urls_hosts_and_queries_and_blocks_dangerous_schemes() {
        assert_eq!(
            normalize_omnibox_input("https://example.com/path").unwrap(),
            "https://example.com/path"
        );
        assert_eq!(
            normalize_omnibox_input("github.com/naru-browser").unwrap(),
            "https://github.com/naru-browser"
        );
        assert_eq!(
            normalize_omnibox_input("localhost:3000/app").unwrap(),
            "http://localhost:3000/app"
        );
        assert_eq!(
            normalize_omnibox_input("chrome://newtab/").unwrap(),
            config::shell_new_tab_url()
        );
        assert_eq!(
            normalize_omnibox_input("rust cef views").unwrap(),
            "https://duckduckgo.com/?q=rust%20cef%20views"
        );
        assert_eq!(
            normalize_omnibox_input_with_engine("rust cef views", "google").unwrap(),
            "https://www.google.com/search?q=rust%20cef%20views"
        );
        assert_eq!(
            normalize_omnibox_input_with_engine("naru browser", "naver").unwrap(),
            "https://search.naver.com/search.naver?query=naru%20browser"
        );
        assert_eq!(
            normalize_omnibox_input_with_engine("naru browser", "duckduckgo").unwrap(),
            "https://duckduckgo.com/?q=naru%20browser"
        );
        assert!(normalize_omnibox_input("javascript:alert(1)").is_err());
        assert!(normalize_omnibox_input("JAVASCRIPT:void(0)").is_err());
        assert!(normalize_omnibox_input("data:text/html,<h1>x</h1>").is_err());
        assert!(normalize_omnibox_input("vbscript:msgbox(1)").is_err());
        assert!(normalize_omnibox_input("blob:https://example.com/1").is_err());
        assert!(normalize_omnibox_input("file:///C:/Windows/win.ini").is_err());
        assert!(normalize_omnibox_input("https://a.test/\x07bad").is_err());
        assert!(normalize_omnibox_input("   ").is_err());
    }

    #[test]
    fn sanitize_drag_regions_filters_invalid_and_caps_count() {
        let mut raw = vec![(-10, 0, 200, 40), (50, 0, 0, 40), (50, 0, 100, -5)];
        for i in 0..30 {
            raw.push((i * 10, 0, 100, 40));
        }
        let clean = sanitize_drag_regions(&raw);
        assert_eq!(clean.len(), MAX_DRAG_REGIONS);
        assert_eq!(clean[0].bounds.x, 0);
        assert_eq!(clean[0].bounds.width, 200);
        assert_eq!(clean[0].draggable, 1);
    }

    #[test]
    fn popup_guard_blocks_external_file_and_internal_chrome_panes() {
        let origin = config::shell_origin();
        assert!(is_allowed_user_popup_url("https://example.com/", "https://other.example/page"));
        assert!(!is_allowed_user_popup_url("https://example.com/", "file:///C:/Windows/win.ini"));
        assert!(!is_allowed_user_popup_url("https://example.com/", "chrome://settings"));
        assert!(!is_allowed_user_popup_url(
            "https://example.com/",
            &format!("{origin}/frame-shell.html?pane=topbar")
        ));
        assert!(!is_allowed_user_popup_url(
            &format!("{origin}/newtab.html"),
            &format!("{origin}/frame-shell.html?pane=sidebar")
        ));
        assert!(is_allowed_user_popup_url(
            &format!("{origin}/newtab.html"),
            &format!("{origin}/vault.html#passkeys")
        ));
    }

    #[test]
    fn parse_frame_action_validates_naru_pages_and_extended_controls() {
        let (_, act) = parse_frame_action(br#"{"action":"toggle_sidebar"}"#).unwrap();
        assert_eq!(act, FrameAction::ToggleSidebar);

        let (_, act) = parse_frame_action(br#"{"action":"new_private_window"}"#).unwrap();
        assert_eq!(act, FrameAction::NewPrivateWindow);

        let (_, act) = parse_frame_action(br#"{"action":"toggle_split"}"#).unwrap();
        assert_eq!(act, FrameAction::ToggleSplit);

        let (_, act) = parse_frame_action(
            br#"{"action":"find","query":"hello","forward":true,"match_case":false,"find_next":true}"#,
        )
        .unwrap();
        assert!(matches!(act, FrameAction::Find { ref query, .. } if query == "hello"));

        let (_, act) = parse_frame_action(
            br#"{"action":"add_bookmark","label":"Rust","url":"rust-lang.org"}"#,
        )
        .unwrap();
        assert_eq!(
            act,
            FrameAction::AddBookmark {
                label: "Rust".to_string(),
                url: "https://rust-lang.org".to_string()
            }
        );

        let (_, act) =
            parse_frame_action(br#"{"action":"open_naru_page","page":"vault.html#passkeys"}"#)
                .unwrap();
        assert_eq!(
            act,
            FrameAction::OpenNaruPage {
                page: "vault.html#passkeys".to_string()
            }
        );

        for tool_page in [
            "browser-import.html",
            "privacy-filter.html",
            "password-generator.html",
        ] {
            let payload = format!(r#"{{"action":"open_naru_page","page":"{tool_page}"}}"#);
            let (_, parsed) = parse_frame_action(payload.as_bytes()).unwrap();
            assert_eq!(
                parsed,
                FrameAction::OpenNaruPage {
                    page: tool_page.to_string()
                }
            );
        }

        assert!(
            parse_frame_action(br#"{"action":"open_naru_page","page":"vault.html#\u0007bad"}"#)
                .is_err()
        );
        let too_long_page = format!("vault.html#{}", "x".repeat(300));
        assert!(
            parse_frame_action(format!(r#"{{"action":"open_naru_page","page":"{too_long_page}"}}"#).as_bytes())
                .is_err()
        );

        assert!(
            parse_frame_action(br#"{"action":"open_naru_page","page":"../secret.txt"}"#).is_err()
        );
        assert!(
            parse_frame_action(br#"{"action":"add_bookmark","label":"XSS","url":"javascript:alert(1)"}"#)
                .is_err()
        );
        assert!(
            parse_frame_action(br#"{"action":"find","query":"bad\u0007"}"#).is_err()
        );
        assert!(parse_frame_action(br#"{"action":"unknown_op"}"#).is_err());
    }

    #[test]
    fn key_chord_to_cef_vk_maps_letters_digits_fkeys_escape_and_nav() {
        assert_eq!(key_chord_to_cef_vk("KeyT"), Some('T' as i32));
        assert_eq!(key_chord_to_cef_vk("Digit0"), Some('0' as i32));
        assert_eq!(key_chord_to_cef_vk("F3"), Some(VK_F3));
        assert_eq!(key_chord_to_cef_vk("F12"), Some(VK_F12));
        assert_eq!(key_chord_to_cef_vk("Escape"), Some(VK_ESCAPE));
        assert_eq!(key_chord_to_cef_vk("ArrowLeft"), Some(VK_LEFT));
        assert_eq!(key_chord_to_cef_vk("Backslash"), Some(VK_OEM_5));
        assert_eq!(key_chord_to_cef_vk("UnknownKey"), None);
    }

    #[test]
    fn zoom_display_rounds_only_after_converting_levels() {
        for (factor, expected) in [(1.25_f64,125), (1.5,150), (2.0 / 3.0,67), (1.0/3.0,33)] {
            assert_eq!(display_zoom(factor.ln() / 1.2_f64.ln()), expected);
        }
    }

    #[test]
    fn tab_order_and_mru_cycle_in_both_directions() {
        use naru_browser::settings_controls::TabSwitchOrder::*;
        let ids = [1, 2, 3, 4];
        let mru = [2, 4, 3, 1];
        assert_eq!(cycle_target(TabOrder, &ids, &mru, 2, 1), Some(3));
        assert_eq!(cycle_target(Mru, &ids, &mru, 2, 1), Some(4));
        assert_eq!(cycle_target(Mru, &ids, &mru, 2, -1), Some(1));
        assert_eq!(cycle_target(TabOrder, &ids, &mru, 1, -1), Some(4));
    }

    #[test]
    fn chrome_pane_url_matches_private_marker_but_rejects_plain_about_blank() {
        assert!(is_chrome_pane_url("about:blank#naru-private-hidden-pane"));
        assert!(is_chrome_pane_url(&format!("{}/reader.html?win=1", config::shell_origin())));
        assert!(!is_chrome_pane_url("about:blank"));
        assert!(!is_chrome_pane_url("https://example.com"));
    }

    #[test]
    fn parse_frame_action_validates_permission_dialog_and_site_perm_controls() {
        let (_, act) = parse_frame_action(
            br#"{"action":"resolve_permission","prompt_id":12,"allow":true,"persist":true}"#,
        )
        .unwrap();
        assert_eq!(
            act,
            FrameAction::ResolvePermission {
                prompt_id: 12,
                allow: true,
                persist: true,
            }
        );

        let (_, act) = parse_frame_action(
            br#"{"action":"resolve_dialog","dialog_id":99,"accept":true,"prompt_text":"hello"}"#,
        )
        .unwrap();
        assert_eq!(
            act,
            FrameAction::ResolveDialog {
                dialog_id: 99,
                accept: true,
                prompt_text: Some("hello".to_string()),
            }
        );

        let (_, act) = parse_frame_action(
            br#"{"action":"set_site_permission","origin":"https://Example.COM/foo","permission":"camera","decision":"allow"}"#,
        )
        .unwrap();
        assert_eq!(
            act,
            FrameAction::SetSitePermission {
                origin: "https://example.com".to_string(),
                permission: naru_browser::browser_site_perms::BrowserPermissionKind::Camera,
                decision: naru_browser::browser_site_perms::SitePermissionDecision::Allow,
            }
        );

        assert!(
            parse_frame_action(
                br#"{"action":"set_site_permission","origin":"https://naru-api.localhost/","permission":"camera","decision":"allow"}"#
            )
            .is_err()
        );
        assert!(
            parse_frame_action(
                br#"{"action":"set_site_permission","origin":"https://example.com","permission":"unknown","decision":"allow"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn sanitize_favicon_url_and_search_engine_action_enforce_boundaries() {
        assert_eq!(
            sanitize_favicon_url("https://example.com/favicon.ico").as_deref(),
            Some("https://example.com/favicon.ico")
        );
        assert_eq!(
            sanitize_favicon_url(&format!("{}/icon.png", config::shell_origin())).as_deref(),
            Some(format!("{}/icon.png", config::shell_origin()).as_str())
        );
        assert_eq!(
            sanitize_favicon_url_for_tab("https://example.com/icon.png", "https://example.com/page")
                .as_deref(),
            Some("https://example.com/icon.png")
        );
        assert_eq!(
            sanitize_favicon_url_for_tab("https://other.example/icon.png", "https://example.com/page"),
            None
        );
        for bad in [
            "",
            "data:image/png;base64,AAAA",
            "javascript:alert(1)",
            "file:///C:/x.ico",
            "https://user:pass@example.com/a.ico",
            "http://127.0.0.1:8080/favicon.ico",
            "http://192.168.1.1/favicon.ico",
            "http://169.254.169.254/latest/meta-data",
            "https://naru-api.localhost/v1/vault",
            &format!("https://example.com/{}", "a".repeat(2100)),
        ] {
            assert_eq!(sanitize_favicon_url(bad), None, "should reject {bad}");
        }
        assert!(encode_downloaded_favicon_png(b"<svg></svg>").is_none());
        let encoded = encode_downloaded_favicon_png(b"\x89PNG\r\n\x1a\nABCD").unwrap();
        assert!(encoded.starts_with("data:image/png;base64,"));

        let (_, act) =
            parse_frame_action(br#"{"action":"set_search_engine","engine_id":"naver"}"#).unwrap();
        assert_eq!(
            act,
            FrameAction::SetSearchEngine {
                engine_id: "naver".to_string()
            }
        );
        assert!(
            parse_frame_action(br#"{"action":"set_search_engine","engine_id":"invalid"}"#).is_err()
        );

        let (_, grp_act) = parse_frame_action(
            "{\"action\":\"create_tab_group\",\"title\":\"업무\",\"color\":\"teal\",\"tab_ids\":[1,2]}".as_bytes(),
        )
        .unwrap();
        assert_eq!(
            grp_act,
            FrameAction::CreateTabGroup {
                title: "업무".to_string(),
                color: "teal".to_string(),
                tab_ids: vec![1, 2],
            }
        );
        assert!(
            parse_frame_action(
                br#"{"action":"create_tab_group","title":"bad","color":"neon","tab_ids":[]}"#
            )
            .is_err()
        );

        let (_, width_act) = parse_frame_action(
            br#"{"action":"set_pane_widths","sidebar_width":999,"sidepanel_width":100,"split_ratio":80}"#,
        )
        .unwrap();
        assert_eq!(
            width_act,
            FrameAction::SetPaneWidths {
                sidebar_width: Some(frame_session::MAX_SIDEBAR_WIDTH),
                sidepanel_width: Some(frame_session::MIN_SIDEPANEL_WIDTH),
                split_ratio: Some(frame_session::MAX_SPLIT_RATIO),
            }
        );
        assert!(parse_frame_action(br#"{"action":"set_pane_widths"}"#).is_err());

        let (_, dl_act) =
            parse_frame_action(br#"{"action":"download_control","id":5,"op":"open_folder"}"#)
                .unwrap();
        assert_eq!(
            dl_act,
            FrameAction::DownloadControl {
                id: 5,
                op: "open_folder".to_string(),
            }
        );
        assert!(
            parse_frame_action(br#"{"action":"download_control","id":5,"op":"exec"}"#).is_err()
        );

        let (_, new_below) = parse_frame_action(
            br#"{"action":"create_tab","url":"","activate":true,"after_tab_id":42}"#,
        )
        .unwrap();
        assert_eq!(
            new_below,
            FrameAction::CreateTab {
                url: config::shell_new_tab_url(),
                activate: true,
                after_tab_id: Some(42),
            }
        );
        assert!(
            parse_frame_action(br#"{"action":"create_tab","url":"","after_tab_id":0}"#).is_err()
        );

        let (_, rel_act) = parse_frame_action(br#"{"action":"reload_tab","tab_id":9}"#).unwrap();
        assert_eq!(rel_act, FrameAction::ReloadTab { tab_id: 9 });

        let (_, below_act) =
            parse_frame_action(br#"{"action":"close_tabs_below","tab_id":9}"#).unwrap();
        assert_eq!(below_act, FrameAction::CloseTabsBelow { tab_id: 9 });

        let (_, ren_act) =
            parse_frame_action("{\"action\":\"rename_tab\",\"tab_id\":9,\"title\":\"  내 고정 탭  \"}".as_bytes())
                .unwrap();
        assert_eq!(
            ren_act,
            FrameAction::RenameTab {
                tab_id: 9,
                custom_title: Some("내 고정 탭".to_string()),
            }
        );
        let (_, ren_clear) =
            parse_frame_action(br#"{"action":"rename_tab","tab_id":9,"title":"   "}"#).unwrap();
        assert_eq!(
            ren_clear,
            FrameAction::RenameTab {
                tab_id: 9,
                custom_title: None,
            }
        );
        assert!(parse_frame_action(br#"{"action":"rename_tab","tab_id":9,"title":"bad\u0007"}"#).is_err());
    }

    #[test]
    fn suggest_for_caller_isolates_private_windows_from_bookmarks_and_closed_tabs() {
        let _guard = shared_lock();
        drop(_guard);

        let mut tab_base = TabSnapshot {
            id: 1,
            browser_id: Some(7101),
            url: "https://normal.example/notes".to_string(),
            title: "Normal Notes".to_string(),
            custom_title: None,
            favicon_url: None,
            loading: false,
            can_go_back: false,
            can_go_forward: false,
            pinned: false,
            muted: false,
            audible: false,
            zoom_percent: Some(100),
            is_naru: false,
            group_id: None,
            sleeping: false,
        };
        let private_tab = TabSnapshot {
            id: 2,
            browser_id: Some(7201),
            url: "https://secret.example/notes".to_string(),
            title: "Private Secret".to_string(),
            ..tab_base.clone()
        };
        tab_base.browser_id = Some(7101);

        let normal_win = WindowSnapshot {
            window_id: 910,
            is_private: false,
            is_app_window: false,
            maximized: false,
            fullscreen: false,
            sidebar_collapsed: false,
            sidepanel_open: false,
            dark_theme: false,
            bookmarks_bar_visible: false,
            sidebar_width: SIDEBAR_WIDTH_DIP,
            sidepanel_width: SIDEPANEL_WIDTH_DIP,
            split_ratio: frame_session::DEFAULT_SPLIT_RATIO,
            active_tab_id: Some(1),
            split_tab_id: None,
            tabs: vec![tab_base],
            mru_tab_ids: vec![1],
            tab_groups: Vec::new(),
            closed_count: 1,
            closed_tabs: vec![("Secret Bookmark Closed".to_string(), "https://closed-normal.example/vault".to_string())],
            omnibox_focus_seq: 0,
            command_palette_seq: 0,
            overlay_close_seq: 0,
            reader_active: false,
            reader_eligible: false,
            inline_media_active: false,
            find: FindSnapshot::default(),
            login_save_hint: None,
            pending_selection_prompt: None,
        };
        let priv_win = WindowSnapshot {
            window_id: 920,
            is_private: true,
            tabs: vec![private_tab],
            active_tab_id: Some(2),
            mru_tab_ids: vec![2],
            closed_count: 0,
            closed_tabs: Vec::new(),
            ..normal_win.clone()
        };

        {
            let mut lock = shared_lock();
            lock.bookmarks_initialized = true;
            lock.bookmarks = vec![frame_session::SavedBookmarkTile {
                id: "bm-1".to_string(),
                label: "GitHub Secret Notes".to_string(),
                url: "https://github.com/secret-notes".to_string(),
            }];
            lock.windows.insert(910, normal_win);
            lock.windows.insert(920, priv_win);
            lock.browser_to_window.insert(7101, 910);
            lock.browser_to_window.insert(7201, 920);
        }

        let normal_reply = suggest_for_caller(7101, "secret");
        let normal_urls: Vec<&str> = normal_reply["suggestions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.get("url").and_then(|u| u.as_str()))
            .collect();
        assert!(normal_urls.contains(&"https://github.com/secret-notes"));
        assert!(normal_urls.contains(&"https://closed-normal.example/vault"));

        let private_reply = suggest_for_caller(7201, "secret");
        let private_urls: Vec<&str> = private_reply["suggestions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.get("url").and_then(|u| u.as_str()))
            .collect();
        assert!(private_urls.contains(&"https://secret.example/notes"));
        assert!(!private_urls.contains(&"https://github.com/secret-notes"));
        assert!(!private_urls.contains(&"https://closed-normal.example/vault"));
        assert!(!private_urls.contains(&"https://normal.example/notes"));

        // CRIT-1: WindowSnapshot::to_json must strip favicon_url whenever is_private is true.
        let mut priv_with_icon = WindowSnapshot {
            tabs: vec![TabSnapshot {
                id: 2,
                browser_id: Some(7201),
                url: "https://secret.example/notes".to_string(),
                title: "Private Secret".to_string(),
                custom_title: None,
                favicon_url: Some("data:image/png;base64,iVBORw0KGgo=".to_string()),
                loading: false,
                can_go_back: false,
                can_go_forward: false,
                pinned: false,
                muted: false,
                audible: false,
                zoom_percent: Some(100),
                is_naru: false,
                group_id: None,
                sleeping: false,
            }],
            ..WindowSnapshot {
                window_id: 920,
                is_private: true,
                is_app_window: false,
                maximized: false,
                fullscreen: false,
                sidebar_collapsed: false,
                sidepanel_open: false,
                dark_theme: false,
                bookmarks_bar_visible: false,
                sidebar_width: SIDEBAR_WIDTH_DIP,
                sidepanel_width: SIDEPANEL_WIDTH_DIP,
                split_ratio: frame_session::DEFAULT_SPLIT_RATIO,
                active_tab_id: Some(2),
                split_tab_id: None,
                tabs: Vec::new(),
                mru_tab_ids: Vec::new(),
                tab_groups: Vec::new(),
                closed_count: 0,
                closed_tabs: Vec::new(),
                omnibox_focus_seq: 0,
                command_palette_seq: 0,
                overlay_close_seq: 0,
                reader_active: false,
                reader_eligible: false,
                inline_media_active: false,
                find: FindSnapshot::default(),
                login_save_hint: None,
                pending_selection_prompt: None,
            }
        };
        let priv_json = priv_with_icon.to_json(&[], &[]);
        assert!(priv_json["tabs"][0]["favicon_url"].is_null());
        priv_with_icon.is_private = false;
        let norm_json = priv_with_icon.to_json(&[], &[]);
        assert_eq!(
            norm_json["tabs"][0]["favicon_url"].as_str(),
            Some("data:image/png;base64,iVBORw0KGgo=")
        );

        {
            let mut lock = shared_lock();
            lock.windows.remove(&910);
            lock.windows.remove(&920);
            lock.browser_to_window.remove(&7101);
            lock.browser_to_window.remove(&7201);
        }

        // NEW-MED-1: Dispatching SetSitePermission for a missing/closed window on UI thread fails closed and writes nothing.
        let _dlg_guard = crate::frame_dialogs::tests::test_lock();
        let temp_profile = std::env::temp_dir().join(format!(
            "naru-frame-med1-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_profile);
        std::fs::create_dir_all(&temp_profile).unwrap();
        crate::frame_dialogs::set_profile_dir_for_tests(Some(temp_profile.clone()));
        let wid_none_action = FrameAction::SetSitePermission {
            origin: "https://otr-leak.example".to_string(),
            permission: naru_browser::browser_site_perms::BrowserPermissionKind::Camera,
            decision: naru_browser::browser_site_perms::SitePermissionDecision::Allow,
        };
        apply_action_on_ui(Some(999_999), wid_none_action);
        apply_action_on_ui(None, FrameAction::SetSitePermission {
            origin: "https://otr-leak.example".to_string(),
            permission: naru_browser::browser_site_perms::BrowserPermissionKind::Camera,
            decision: naru_browser::browser_site_perms::SitePermissionDecision::Allow,
        });
        assert!(
            !temp_profile
                .join("naru")
                .join("site-permissions.json")
                .exists(),
            "missing/closing window must never persist site permission"
        );
        crate::frame_dialogs::set_profile_dir_for_tests(None);
        let _ = std::fs::remove_dir_all(&temp_profile);
    }

    #[test]
    fn media_window_action_rejects_extra_targets_and_invalid_ids() {
        assert_eq!(
            parse_frame_action(br#"{"action":"use_tab_media","window_id":3,"tab_id":8}"#).unwrap(),
            (Some(3), FrameAction::UseTabMedia { tab_id: 8 }),
        );
        assert_eq!(
            parse_frame_action(br#"{"action":"open_media_window","window_id":3,"tab_id":8}"#).unwrap(),
            (Some(3), FrameAction::OpenMediaWindow { tab_id: 8 }),
        );
        for raw in [
            r#"{"action":"open_media_window"}"#,
            r#"{"action":"open_media_window","tab_id":-1}"#,
            r#"{"action":"open_media_window","tab_id":0}"#,
            r#"{"action":"open_media_window","tab_id":8,"url":"https://example.org/"}"#,
            r#"{"action":"open_media_window","tab_id":8,"window_id":"3"}"#,
        ] {
            assert!(parse_frame_action(raw.as_bytes()).is_err());
            assert!(parse_frame_action(raw.replace("open_media_window", "use_tab_media").as_bytes()).is_err());
        }
    }

    #[test]
    fn phase2_phase3_frame_actions_parse_and_validate() {
        assert_eq!(
            parse_frame_action(br#"{"action":"toggle_devtools"}"#)
                .unwrap()
                .1,
            FrameAction::ToggleDevTools
        );
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert_eq!(
            parse_frame_action(format!(r#"{{"action":"open_extension_popup","extension_id":"{ext_id}"}}"#).as_bytes())
                .unwrap()
                .1,
            FrameAction::OpenExtensionPopup {
                extension_id: ext_id.to_string(),
            }
        );
        assert!(parse_frame_action(br#"{"action":"open_extension_popup","extension_id":"bad-id"}"#).is_err());

        assert_eq!(
            parse_frame_action(br#"{"action":"detach_tab","tab_id":4}"#).unwrap().1,
            FrameAction::DetachTab { tab_id: 4 }
        );
        assert!(parse_frame_action(br#"{"action":"detach_tab","tab_id":0}"#).is_err());

        assert_eq!(
            parse_frame_action(br#"{"action":"merge_tab","tab_id":5,"target_window_id":2}"#)
                .unwrap()
                .1,
            FrameAction::MergeTab {
                tab_id: 5,
                target_window_id: Some(2),
            }
        );
        assert_eq!(
            parse_frame_action(br#"{"action":"sleep_tab","tab_id":6}"#).unwrap().1,
            FrameAction::SleepTab { tab_id: 6 }
        );
        assert_eq!(
            parse_frame_action(br#"{"action":"wake_tab","tab_id":6}"#).unwrap().1,
            FrameAction::WakeTab { tab_id: 6 }
        );
        assert!(matches!(
            parse_frame_action(br#"{"action":"resolve_auth","auth_id":7,"submit":true,"username":"alice","password":"pw"}"#)
                .unwrap()
                .1,
            FrameAction::ResolveAuth { auth_id: 7, submit: true, .. }
        ));
        assert!(parse_frame_action(br#"{"action":"resolve_auth","auth_id":7,"submit":true,"username":"bad\nuser","password":"pw"}"#).is_err());

        // Internal chrome:// and chrome-extension:// (including view-source:) DevTools must be disallowed in release builds.
        if !cfg!(debug_assertions) {
            assert!(!allow_devtools_for_url("chrome://settings"));
            assert!(!allow_devtools_for_url("chrome-extension://id/settings.html"));
            assert!(!allow_devtools_for_url("view-source:chrome-extension://id/vault.html"));
        }
        assert!(allow_devtools_for_url("https://example.com"));

        // Negative secondary monitor / 4K bounds clamping
        let left_mon = clamp_bounds_against_work_area(
            -1920,
            -900,
            1280,
            800,
            Rect { x: -1920, y: -1080, width: 1920, height: 1080 },
        );
        assert_eq!(left_mon.x, -1920);
        assert_eq!(left_mon.y, -900);
        let overflow_bottom = clamp_bounds_against_work_area(
            -1920,
            -400,
            1280,
            800,
            Rect { x: -1920, y: -1080, width: 1920, height: 1080 },
        );
        assert_eq!(overflow_bottom.y, -800);
        let disconnected = clamp_bounds_against_work_area(
            4200,
            50,
            1280,
            800,
            Rect { x: 0, y: 0, width: 1920, height: 1040 },
        );
        assert_eq!(disconnected.x, 640);
    }

    #[test]
    fn phase6_bang_omnibox_custom_engines_and_tab_sleep_timer_safety() {
        let builtin = normalize_omnibox_input_with_settings("!yt rust async", "duckduckgo", &[])
            .expect("builtin bang should resolve");
        assert_eq!(
            builtin,
            "https://www.youtube.com/results?search_query=rust%20async"
        );
        assert!(normalize_omnibox_input_with_settings("javascript:alert(1)", "google", &[]).is_err());

        let custom = vec![naru_browser::browser_settings::CustomSearchEngine {
            keyword: "g".to_string(),
            name: "Docs".to_string(),
            url_template: "https://docs.example.org/search?q={query}".to_string(),
        }];
        let overridden = normalize_omnibox_input_with_settings("!g tokio", "duckduckgo", &custom)
            .expect("custom bang override should resolve");
        assert_eq!(overridden, "https://docs.example.org/search?q=tokio");

        let (_, upsert_act) = parse_frame_action(
            br#"{"action":"upsert_custom_search_engine","keyword":"crates","name":"Crates","url_template":"https://crates.io/search?q={query}"}"#,
        )
        .expect("valid custom engine upsert");
        assert_eq!(
            upsert_act,
            FrameAction::UpsertCustomSearchEngine {
                keyword: "crates".to_string(),
                name: "Crates".to_string(),
                url_template: "https://crates.io/search?q={query}".to_string(),
            }
        );
        assert!(parse_frame_action(
            br#"{"action":"upsert_custom_search_engine","keyword":"bad","name":"Bad","url_template":"http://127.0.0.1/q={query}"}"#,
        )
        .is_err());
        assert!(parse_frame_action(
            br#"{"action":"upsert_custom_search_engine","keyword":"host","name":"Host","url_template":"https://{query}.example.org/search"}"#,
        )
        .is_err());
        let (_, del_act) =
            parse_frame_action(br#"{"action":"delete_custom_search_engine","keyword":"!Crates"}"#)
                .expect("valid delete custom engine");
        assert_eq!(
            del_act,
            FrameAction::DeleteCustomSearchEngine {
                keyword: "crates".to_string(),
            }
        );
        let (_, focus_content_act) =
            parse_frame_action(br#"{"action":"focus_content"}"#).expect("valid focus_content");
        assert_eq!(focus_content_act, FrameAction::FocusContent);

        let now_ms = 2_000_000_u64;
        let sleep_cfg = naru_browser::tab_sleep::TabSleepConfig {
            enabled: true,
            sleep_after_secs: 600,
            exempt_hosts: vec!["meet.google.com".to_string()],
            ..Default::default()
        };
        let candidates = vec![
            naru_browser::tab_sleep::TabSleepCandidate {
                tab_id: 1,
                url: "https://example.org/active".to_string(),
                title: "Active".to_string(),
                is_active: true,
                is_split_secondary: false,
                pinned: false,
                audible: false,
                capturing_media: false,
                form_dirty: false,
                already_sleeping: false,
                last_active_ms: now_ms - 900_000,
            },
            naru_browser::tab_sleep::TabSleepCandidate {
                tab_id: 2,
                url: "https://example.org/idle".to_string(),
                title: "Idle".to_string(),
                is_active: false,
                is_split_secondary: false,
                pinned: false,
                audible: false,
                capturing_media: false,
                form_dirty: false,
                already_sleeping: false,
                last_active_ms: now_ms - 900_000,
            },
            naru_browser::tab_sleep::TabSleepCandidate {
                tab_id: 3,
                url: "https://meet.google.com/abc".to_string(),
                title: "Meet".to_string(),
                is_active: false,
                is_split_secondary: false,
                pinned: false,
                audible: false,
                capturing_media: false,
                form_dirty: false,
                already_sleeping: false,
                last_active_ms: now_ms - 900_000,
            },
        ];
        assert_eq!(
            naru_browser::tab_sleep::select_tabs_to_sleep(&sleep_cfg, &candidates, now_ms),
            vec![2]
        );
        stop_auto_tab_sleep_timer();

        // H-3 / Low-2: Background redirect before sleep about:blank commits updates sleeping_url
        // while keeping sleeping=true until delayed about:blank commits; waking before about:blank
        // still ignores delayed about:blank cleanly.
        let mut sleeping = true;
        let mut sleeping_url = Some("https://example.org/work".to_string());
        let mut pending_blanks = 1u32;
        assert!(apply_address_change_sleep_guard(
            &mut sleeping,
            &mut sleeping_url,
            &mut pending_blanks,
            "https://example.org/redirected"
        ));
        assert!(sleeping);
        assert_eq!(
            sleeping_url.as_deref(),
            Some("https://example.org/redirected")
        );
        // Simulate wake clearing sleeping=false before delayed about:blank commits:
        sleeping = false;
        sleeping_url = None;
        assert!(apply_address_change_sleep_guard(
            &mut sleeping,
            &mut sleeping_url,
            &mut pending_blanks,
            "about:blank"
        ));
        assert_eq!(pending_blanks, 0);

        // L-4: Recognized !keyword failure (BiDi/control) must NOT fall through to default engine.
        assert!(normalize_omnibox_input_with_settings(
            "!yt hello\u{202E}world",
            "duckduckgo",
            &[],
        )
        .is_err());

        // M-01: Timed-out UI jobs refuse to start late; already-started jobs block late cancellation.
        let st_timed = std::sync::atomic::AtomicU8::new(UI_JOB_PENDING);
        assert!(mark_ui_job_timed_out(&st_timed));
        assert!(!claim_ui_job_start(&st_timed));

        let st_running = std::sync::atomic::AtomicU8::new(UI_JOB_PENDING);
        assert!(claim_ui_job_start(&st_running));
        assert!(!mark_ui_job_timed_out(&st_running));

        // M-17: Bounded UTF-16 decoder stops strictly at UTF-8 byte cap without allocating full source.
        let units: Vec<u16> = "가나다라마".encode_utf16().collect();
        let bounded = decode_bounded_utf16(&units, 6);
        assert_eq!(bounded, "가나");

        // H-02: Workspace replace queue closes active -> split -> remaining live tabs and skips sleeping/uncreated.
        let queue = collect_replace_closing_browser_ids(
            &[
                (1, false, Some(101)),
                (2, true, Some(102)),
                (3, false, Some(103)),
                (4, false, None),
                (5, false, Some(105)),
            ],
            Some(5),
            Some(3),
        );
        assert_eq!(queue.into_iter().collect::<Vec<_>>(), vec![105, 103, 101]);
    }

    #[test]
    fn frame_revision_wait_wakes_on_bump_or_cancel_and_parses_bookmarks_bar() {
        let (_, act) =
            parse_frame_action(br#"{"action":"set_bookmarks_bar_visible","visible":true}"#)
                .unwrap();
        assert_eq!(act, FrameAction::SetBookmarksBarVisible(true));
        assert!(parse_frame_action(br#"{"action":"set_bookmarks_bar_visible"}"#).is_err());

        let base = current_revision();
        let cancel = AtomicBool::new(false);
        let handle = std::thread::spawn(move || {
            wait_for_revision_change(base, std::time::Duration::from_secs(5), &cancel)
        });
        std::thread::sleep(std::time::Duration::from_millis(25));
        let bumped = bump_revision();
        let observed = handle.join().unwrap();
        assert!(observed > base && bumped >= observed);

        let rev2 = current_revision();
        let cancel2 = std::sync::Arc::new(AtomicBool::new(false));
        let cancel2_bg = std::sync::Arc::clone(&cancel2);
        let handle2 = std::thread::spawn(move || {
            wait_for_revision_change(rev2, std::time::Duration::from_secs(5), &cancel2_bg)
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
        cancel2.store(true, Ordering::Release);
        wake_revision_waiters();
        assert!(handle2.join().unwrap() >= rev2);
    }

    #[test]
    fn audible_urls_sync_and_login_save_hint_fragment_respect_privacy_and_bounds() {
        let mut tabs = [
            TabSnapshot {
                id: 1,
                browser_id: Some(11),
                url: "https://music.example/track#t=10".to_string(),
                title: "Music".to_string(),
                custom_title: None,
                favicon_url: None,
                loading: false,
                can_go_back: false,
                can_go_forward: false,
                pinned: false,
                muted: false,
                audible: false,
                zoom_percent: Some(100),
                is_naru: false,
                group_id: None,
                sleeping: false,
            },
            TabSnapshot {
                id: 2,
                browser_id: Some(12),
                url: "https://docs.example/read".to_string(),
                title: "Docs".to_string(),
                custom_title: None,
                favicon_url: None,
                loading: false,
                can_go_back: false,
                can_go_forward: false,
                pinned: false,
                muted: false,
                audible: true,
                zoom_percent: Some(100),
                is_naru: false,
                group_id: None,
                sleeping: false,
            },
            TabSnapshot {
                id: 3,
                browser_id: None,
                url: "https://sleeping.example/video".to_string(),
                title: "Sleeping".to_string(),
                custom_title: None,
                favicon_url: None,
                loading: false,
                can_go_back: false,
                can_go_forward: false,
                pinned: false,
                muted: false,
                audible: true,
                zoom_percent: Some(100),
                is_naru: false,
                group_id: None,
                sleeping: true,
            },
        ];
        assert!(update_audible_flags(
            tabs.iter_mut()
                .map(|t| (t.sleeping, t.url.as_str(), &mut t.audible)),
            &[
                "https://music.example/track".to_string(),
                "https://sleeping.example/video".to_string(),
            ]
        ));
        assert!(tabs[0].audible);
        assert!(!tabs[1].audible);
        assert!(!tabs[2].audible);

        let hint = LoginSaveHint {
            tab_id: 1,
            origin: "https://accounts.example.com".to_string(),
            mode: "replace".to_string(),
            entry_name: "accounts.example.com".to_string(),
            username_label: Some("alice@example.com".to_string()),
        };
        let frag = build_vault_save_prompt_fragment(&hint);
        assert!(frag.starts_with("save-prompt="));
        assert!(frag.contains("mode=replace"));
        assert!(frag.contains("origin=https"));
        assert!(frag.contains("entry=accounts.example.com"));
        assert!(frag.contains("username=alice"));
        assert!(!frag.contains("password"));

        let (_, act1) = parse_frame_action(br#"{"action":"suggest_login_save"}"#).unwrap();
        assert_eq!(
            act1,
            FrameAction::SuggestLoginSave {
                tab_id: None,
                username_label: None,
            }
        );
        let (_, act2) = parse_frame_action(br#"{"action":"dismiss_login_prompt"}"#).unwrap();
        assert_eq!(act2, FrameAction::DismissLoginPrompt);
        let (_, act3) = parse_frame_action(br#"{"action":"open_vault_save_prompt"}"#).unwrap();
        assert_eq!(act3, FrameAction::OpenVaultSavePrompt);

        let priv_snap = WindowSnapshot {
            window_id: 950,
            is_private: true,
            is_app_window: false,
            maximized: false,
            fullscreen: false,
            sidebar_collapsed: false,
            sidepanel_open: false,
            dark_theme: false,
            bookmarks_bar_visible: false,
            sidebar_width: SIDEBAR_WIDTH_DIP,
            sidepanel_width: SIDEPANEL_WIDTH_DIP,
            split_ratio: frame_session::DEFAULT_SPLIT_RATIO,
            active_tab_id: None,
            split_tab_id: None,
            tabs: Vec::new(),
            mru_tab_ids: Vec::new(),
            tab_groups: Vec::new(),
            closed_count: 0,
            closed_tabs: Vec::new(),
            omnibox_focus_seq: 0,
            command_palette_seq: 0,
            overlay_close_seq: 0,
            reader_active: false,
            reader_eligible: false,
            inline_media_active: false,
            find: FindSnapshot::default(),
            login_save_hint: Some(hint),
            pending_selection_prompt: None,
        };
        let priv_json = priv_snap.to_json(&[], &[]);
        assert!(priv_json["login_save_hint"].is_null());
    }

    #[test]
    fn track_ab2_mru_tab_snapshot_cycle_parse_and_download_toast_url_sanitization() {
        assert_eq!(
            parse_frame_action(br#"{"action":"cycle_mru_tab"}"#)
                .unwrap()
                .1,
            FrameAction::CycleMruTab { offset: 1 }
        );
        assert_eq!(
            parse_frame_action(br#"{"action":"cycle_mru_tab","offset":3}"#)
                .unwrap()
                .1,
            FrameAction::CycleMruTab { offset: 3 }
        );
        assert!(parse_frame_action(br#"{"action":"cycle_mru_tab","offset":"bad"}"#).is_err());

        assert_eq!(
            sanitize_http_download_url("https://user:secret@cdn.example.com/pkg.zip?v=1"),
            Some("https://cdn.example.com/pkg.zip?v=1".to_string())
        );
        assert_eq!(
            sanitize_http_download_url("http://localhost:8080/archive.tar.gz"),
            Some("http://localhost:8080/archive.tar.gz".to_string())
        );
        assert!(sanitize_http_download_url("file:///C:/Windows/win.ini").is_none());
        assert!(sanitize_http_download_url("javascript:alert(1)").is_none());
        assert!(sanitize_http_download_url("data:text/plain,hi").is_none());
        assert!(sanitize_http_download_url("https://cdn.example.com/\u{202E}bad.zip").is_none());

        let dl_good = DownloadToastSnapshot {
            id: 10,
            file_name: "pkg.zip".to_string(),
            received_bytes: 128,
            total_bytes: 1024,
            state: "interrupted",
            paused: false,
            can_open_folder: false,
            url: Some("https://alice:pw@cdn.example.com/pkg.zip".to_string()),
        };
        let dl_bad = DownloadToastSnapshot {
            id: 11,
            file_name: "local.bin".to_string(),
            received_bytes: 0,
            total_bytes: 10,
            state: "canceled",
            paused: false,
            can_open_folder: false,
            url: Some("file:///C:/secret.bin".to_string()),
        };

        let mut snap = WindowSnapshot {
            window_id: 960,
            is_private: false,
            is_app_window: false,
            maximized: false,
            fullscreen: false,
            sidebar_collapsed: false,
            sidepanel_open: false,
            dark_theme: false,
            bookmarks_bar_visible: false,
            sidebar_width: SIDEBAR_WIDTH_DIP,
            sidepanel_width: SIDEPANEL_WIDTH_DIP,
            split_ratio: frame_session::DEFAULT_SPLIT_RATIO,
            active_tab_id: Some(30),
            split_tab_id: None,
            tabs: Vec::new(),
            mru_tab_ids: vec![30, 10, 20],
            tab_groups: Vec::new(),
            closed_count: 0,
            closed_tabs: Vec::new(),
            omnibox_focus_seq: 0,
            command_palette_seq: 0,
            overlay_close_seq: 0,
            reader_active: false,
            reader_eligible: false,
            inline_media_active: false,
            find: FindSnapshot::default(),
            login_save_hint: None,
            pending_selection_prompt: None,
        };
        let norm_json = snap.to_json(&[], &[dl_good.clone(), dl_bad.clone()]);
        assert_eq!(norm_json["mru_tab_ids"], serde_json::json!([30, 10, 20]));
        assert_eq!(
            norm_json["downloads"][0]["url"].as_str(),
            Some("https://cdn.example.com/pkg.zip")
        );
        assert!(norm_json["downloads"][1]["url"].is_null());

        snap.is_private = true;
        let priv_json = snap.to_json(&[], &[dl_good]);
        assert_eq!(priv_json["downloads"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn closing_browser_registry_tracks_and_clears_positive_ids() {
        let bid = 987_654;
        clear_browser_closing(bid);
        assert!(!is_browser_closing(bid));
        assert!(!is_browser_closing(0));
        assert!(!is_browser_closing(-1));
        mark_browser_closing(0);
        mark_browser_closing(-1);
        assert!(!is_browser_closing(0));
        mark_browser_closing(bid);
        assert!(is_browser_closing(bid));
        clear_browser_closing(bid);
        assert!(!is_browser_closing(bid));
    }

    #[test]
    fn pane_preferred_sizes_are_strictly_non_empty_for_cef_views() {
        for role in [
            PaneRole::Sidebar,
            PaneRole::Topbar,
            PaneRole::SidePanel,
            PaneRole::Reader,
            PaneRole::Tab(1),
        ] {
            for bm_open in [false, true] {
                let sz = pane_preferred_size(role, 272, 420, bm_open);
                assert!(
                    sz.width > 0 && sz.height > 0,
                    "role {:?} bm_open={} returned empty size: {}x{}",
                    role,
                    bm_open,
                    sz.width,
                    sz.height
                );
            }
        }

        let sb = pane_preferred_size(PaneRole::Sidebar, 272, 420, false);
        assert_eq!((sb.width, sb.height), (272, 1));

        let sp = pane_preferred_size(PaneRole::SidePanel, 272, 420, false);
        assert_eq!((sp.width, sp.height), (420, 1));

        let tb_closed = pane_preferred_size(PaneRole::Topbar, 272, 420, false);
        assert_eq!((tb_closed.width, tb_closed.height), (1, TOPBAR_HEIGHT_DIP));
        assert_eq!(pane_height_for_width(PaneRole::Topbar, false), TOPBAR_HEIGHT_DIP);

        let tb_open = pane_preferred_size(PaneRole::Topbar, 272, 420, true);
        assert_eq!(
            (tb_open.width, tb_open.height),
            (1, TOPBAR_HEIGHT_DIP + BOOKMARKS_BAR_HEIGHT_DIP)
        );
        assert_eq!(
            pane_height_for_width(PaneRole::Topbar, true),
            TOPBAR_HEIGHT_DIP + BOOKMARKS_BAR_HEIGHT_DIP
        );
    }

    #[test]
    fn dpi_to_scale_milli_maps_standard_windows_dpis() {
        assert_eq!(dpi_to_scale_milli(0), None);
        assert_eq!(dpi_to_scale_milli(96), Some(1000));
        assert_eq!(dpi_to_scale_milli(120), Some(1250));
        assert_eq!(dpi_to_scale_milli(144), Some(1500));
        assert_eq!(dpi_to_scale_milli(168), Some(1750));
        assert_eq!(dpi_to_scale_milli(192), Some(2000));
        assert_eq!(dpi_to_scale_milli(240), Some(2500));
    }

    #[test]
    fn drag_regions_eq_detects_identical_and_changed_regions() {
        let mk = |x: i32, y: i32, width: i32, height: i32, draggable: i32| DraggableRegion {
            bounds: Rect { x, y, width, height },
            draggable,
        };
        let a = vec![mk(10, 0, 200, 40, 1), mk(400, 0, 100, 40, 1)];
        let b = vec![mk(10, 0, 200, 40, 1), mk(400, 0, 100, 40, 1)];
        assert!(drag_regions_eq(&a, &b));

        let c = vec![mk(12, 0, 200, 40, 1), mk(400, 0, 100, 40, 1)];
        assert!(!drag_regions_eq(&a, &c));

        let d = vec![mk(10, 0, 200, 40, 1)];
        assert!(!drag_regions_eq(&a, &d));
    }

    #[test]
    fn evaluate_bounds_persist_coalesces_active_drag_and_skips_when_already_saved() {
        let t0 = Instant::now();
        let debounce = Duration::from_millis(600);
        assert_eq!(
            evaluate_bounds_persist(None, None, t0, debounce),
            BoundsPersistDecision::Skip
        );
        assert_eq!(
            evaluate_bounds_persist(Some(t0), Some(t0 + Duration::from_millis(5)), t0 + Duration::from_millis(700), debounce),
            BoundsPersistDecision::Skip
        );
        assert_eq!(
            evaluate_bounds_persist(Some(t0), None, t0 + Duration::from_millis(150), debounce),
            BoundsPersistDecision::RescheduleMs(450)
        );
        assert_eq!(
            evaluate_bounds_persist(Some(t0), None, t0 + Duration::from_millis(590), debounce),
            BoundsPersistDecision::RescheduleMs(50)
        );
        assert_eq!(
            evaluate_bounds_persist(Some(t0), None, t0 + Duration::from_millis(600), debounce),
            BoundsPersistDecision::FlushNow
        );
    }

    #[test]
    fn do_close_intercept_only_detaches_non_last_or_replacing_attached_tabs() {
        assert!(!should_intercept_do_close_for_tab(true, 3, false, true));
        assert!(!should_intercept_do_close_for_tab(false, 2, false, false));
        assert!(!should_intercept_do_close_for_tab(false, 1, false, true));
        assert!(should_intercept_do_close_for_tab(false, 2, false, true));
        assert!(should_intercept_do_close_for_tab(false, 1, true, true));
    }

    #[test]
    fn restore_and_last_settings_tab_close_guards_behave_safely() {
        assert!(should_restore_session_tabs(None));
        assert!(should_restore_session_tabs(Some(1)));
        assert!(!should_restore_session_tabs(Some(4)));
        assert!(!should_restore_session_tabs(Some(5)));

        let origin = config::shell_origin();
        let settings_url = format!("{origin}/settings.html#devices");
        let newtab_url = config::shell_new_tab_url();
        assert!(should_replace_last_settings_tab_with_newtab(
            false,
            false,
            1,
            &settings_url
        ));
        assert!(!should_replace_last_settings_tab_with_newtab(
            false,
            false,
            2,
            &settings_url
        ));
        assert!(!should_replace_last_settings_tab_with_newtab(
            true,
            false,
            1,
            &settings_url
        ));
        assert!(!should_replace_last_settings_tab_with_newtab(
            false,
            true,
            1,
            &settings_url
        ));
        assert!(!should_replace_last_settings_tab_with_newtab(
            false,
            false,
            1,
            &newtab_url
        ));
    }

    #[test]
    fn upsert_bookmark_adds_new_and_updates_existing_label() {
        let mut bookmarks = Vec::new();
        assert!(upsert_bookmark(
            &mut bookmarks,
            "Rust".to_string(),
            "https://www.rust-lang.org/".to_string()
        ));
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].label, "Rust");

        // Saving the same URL with unchanged label makes no change.
        assert!(!upsert_bookmark(
            &mut bookmarks,
            "Rust".to_string(),
            "https://www.rust-lang.org/".to_string()
        ));
        assert_eq!(bookmarks.len(), 1);

        // Saving the same URL with a new label updates it in place instead of duplicating.
        assert!(upsert_bookmark(
            &mut bookmarks,
            "Rust Programming".to_string(),
            "https://www.rust-lang.org/".to_string()
        ));
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].label, "Rust Programming");
    }

    #[test]
    fn parse_sleep_inactive_tabs_and_reclaim_predicate_behave_as_expected() {
        let parsed = super::actions::parse_frame_action(br#"{"action":"sleep_inactive_tabs"}"#)
            .expect("sleep_inactive_tabs should parse");
        assert!(matches!(parsed, (None, FrameAction::SleepInactiveTabs)));

        assert!(!should_unload_idle_pane(false, true, Some(0), 30_000, true));
        assert!(!should_unload_idle_pane(true, false, Some(0), 30_000, true));
        assert!(!should_unload_idle_pane(true, true, Some(25_000), 30_000, false));
        assert!(should_unload_idle_pane(true, true, Some(5_000), 30_000, false));
        assert!(should_unload_idle_pane(true, true, Some(29_500), 30_000, true));

        let stats = memory_stats_snapshot(0);
        assert_eq!(stats.get("ok").and_then(|v| v.as_bool()), Some(true));
        #[cfg(windows)]
        {
            assert!(stats.get("process_count").and_then(|v| v.as_u64()).unwrap_or(0) >= 1);
            assert!(stats.get("private_mb").and_then(|v| v.as_f64()).unwrap_or(0.0) > 0.0);
            if let Some(ram) = stats["private_working_set_mb"].as_f64() {
                assert!(ram > 0.0 && ram <= stats["working_set_mb"].as_f64().unwrap());
            }
        }
    }

    #[test]
    fn start_tab_predicate_works() {
        let start_tab = FrameTab {
            id: 1,
            browser_id: None,
            view: None,
            url: config::shell_new_tab_url(),
            title: "새 탭".to_string(),
            custom_title: None,
            favicon_url: None,
            pending_favicon_url: None,
            loading: false,
            can_go_back: false,
            can_go_forward: false,
            pinned: false,
            muted: false,
            audible: false,
            zoom_levels: None,
            in_split_deck: false,
            group_id: None,
            sleeping: false,
            sleeping_url: None,
            deferred_extension_url: None,
            agent_marker: None,
            agent_popup_opener: None,
            last_active_ms: 0,
            pending_sleep_blank_navs: 0,
        };
        assert!(is_start_tab(&start_tab));

        let sleeping_tab = FrameTab {
            sleeping: true,
            url: "https://example.com/".to_string(),
            ..start_tab
        };
        assert!(!is_start_tab(&sleeping_tab));
    }

    #[test]
    fn agent_background_tab_sleep_protection_requires_marker_or_working() {
        let tab_sleep_candidate = naru_browser::tab_sleep::TabSleepCandidate {
            tab_id: 1,
            url: "https://example.com".to_string(),
            title: "에이전트".to_string(),
            is_active: false,
            is_split_secondary: false,
            pinned: true,
            audible: false,
            capturing_media: false,
            form_dirty: false,
            already_sleeping: false,
            last_active_ms: 0,
        };
        let cfg = naru_browser::tab_sleep::TabSleepConfig::default();
        let chosen = naru_browser::tab_sleep::select_tabs_to_sleep(&cfg, &[tab_sleep_candidate], 999_999);
        assert!(chosen.is_empty());
    }

    #[test]
    fn shell_extension_gate_defers_extension_urls_until_ready() {
        let ext_url = format!("{}/settings.html", config::shell_origin());
        assert_eq!(
            resolve_browser_view_load_url(&ext_url, false),
            ("about:blank", true)
        );
        assert_eq!(
            resolve_browser_view_load_url(&ext_url, true),
            (ext_url.as_str(), false)
        );
        assert_eq!(
            resolve_browser_view_load_url("https://example.com/", false),
            ("https://example.com/", false)
        );
    }

    #[test]
    fn pane_splitter_hit_test_and_resize_bounds_work() {
        assert_eq!(
            hit_test_pane_splitter(258, 120, 1380, false, 256, true, 420),
            Some(PaneSplitterKind::LeftSidebar)
        );
        assert_eq!(
            hit_test_pane_splitter(258, 120, 1380, true, 256, true, 420),
            None
        );
        // Right sidepanel at 1380 - 8 - 420 = 952; full 14 DIP gap [938..=954] hits right splitter
        assert_eq!(
            hit_test_pane_splitter(938, 200, 1380, false, 256, true, 420),
            Some(PaneSplitterKind::RightSidePanel)
        );
        assert_eq!(
            hit_test_pane_splitter(945, 200, 1380, false, 256, true, 420),
            Some(PaneSplitterKind::RightSidePanel)
        );
        assert_eq!(
            hit_test_pane_splitter(946, 15, 1380, false, 256, true, 420),
            None
        );
        assert_eq!(
            hit_test_pane_splitter(946, 200, 1380, false, 256, false, 420),
            None
        );

        let left_w = compute_resized_pane_width(
            PaneSplitterKind::LeftSidebar,
            350,
            1380,
            false,
            256,
            true,
            420,
        );
        assert_eq!(left_w, 348);
        assert_eq!(
            compute_resized_pane_width(
                PaneSplitterKind::LeftSidebar,
                1000,
                1380,
                false,
                256,
                true,
                420,
            ),
            480
        );
        // Zero-jump center click at x=945 keeps width at 420
        assert_eq!(
            compute_resized_pane_width(
                PaneSplitterKind::RightSidePanel,
                945,
                1380,
                false,
                256,
                true,
                420,
            ),
            420
        );
        assert_eq!(
            compute_resized_pane_width(
                PaneSplitterKind::RightSidePanel,
                815,
                1380,
                false,
                256,
                true,
                420,
            ),
            550
        );
        // Narrow window protects MIN_CONTENT_WIDTH_DIP (320)
        assert_eq!(
            compute_resized_pane_width(
                PaneSplitterKind::LeftSidebar,
                400,
                720,
                false,
                256,
                true,
                360,
            ),
            160
        );
    }

    #[test]
    fn splitter_grab_offset_preserves_zero_jump_1to1_tracking() {
        // Left edge of the right splitter (938 in [938..=954], where center anchor is 945 -> offset -7).
        let right_off = splitter_grab_offset_dip(PaneSplitterKind::RightSidePanel, 938, 1380, 256, 420);
        assert_eq!(right_off, -7);
        assert_eq!(
            compute_resized_pane_width(
                PaneSplitterKind::RightSidePanel,
                938 - right_off,
                1380,
                false,
                256,
                true,
                420,
            ),
            420
        );
        // Dragging 40 DIP left from the grab point expands sidepanel by exact +40 DIP.
        assert_eq!(
            compute_resized_pane_width(
                PaneSplitterKind::RightSidePanel,
                (938 - 40) - right_off,
                1380,
                false,
                256,
                true,
                420,
            ),
            460
        );

        let left_off = splitter_grab_offset_dip(PaneSplitterKind::LeftSidebar, 261, 1380, 256, 420);
        assert_eq!(left_off, 3);
        assert_eq!(
            compute_resized_pane_width(
                PaneSplitterKind::LeftSidebar,
                261 - left_off,
                1380,
                false,
                256,
                true,
                420,
            ),
            256
        );
        assert_eq!(
            compute_resized_pane_width(
                PaneSplitterKind::LeftSidebar,
                (261 + 50) - left_off,
                1380,
                false,
                256,
                true,
                420,
            ),
            306
        );
    }
}
