//! CEF side of the browser engine of the new agent runtime
//! (`naru_browser::agent_rt::browser::engine`, docs/CEF_R3_REPL.md 2,
//! docs/CEF_R3_SPIKE.md 10 and 12).
//!
//! Threads. The runtime calls [`BrowserEngine`] from its run threads; every
//! method posts a job to the CEF UI thread. All state lives in a UI-thread
//! `thread_local`, and every event is sent from that thread in the order CEF
//! reported things. The state is never borrowed while a CEF function or the
//! sink is called.
//!
//! DevTools. Tabs and hidden REPL contexts are both CEF browsers. Each gets a
//! raw message observer of this module: messages that carry a `sessionId`
//! (cross-site iframes) cannot be read through CEF's typed callbacks. A
//! browser has one DevTools session that all its observers share, so the
//! message ids of this module start at [`MESSAGE_BASE`], far above the ids of
//! the old engine adapter (`agent.rs`).
//!
//! The host's tab registry is maintained in `tabs.rs`. This module adds
//! the CDP target id by which the runtime names each tab.

use crate::{config, repl, tabs, ui_thread};
use cef::*;
use naru_browser::{
    agent_rt::browser::engine::{
        AttachedTabRead, BrowserEngine, Endpoint, EngineError, EngineEvent, EngineSink,
        RequestId, Watch, ERROR_ATTACHED_TAB_LOADING, ERROR_NO_ENDPOINT,
        ERROR_STALE_ATTACHED_TAB, ERROR_UNAVAILABLE,
    },
    agent_rt::clock::CancelToken,
    agent_url_policy as policy,
};
use serde_json::{json, Value as Json};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    sync::{Arc, OnceLock, RwLock},
};

/// First message id of this module on a DevTools session.
const MESSAGE_BASE: i32 = 1_000_000_000;
/// Largest CDP message read (a full-page screenshot is several MiB).
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
/// Longest wait for a new tab to report in, and for the probes of a tab list.
const OPEN_TIMEOUT_MS: i64 = 30_000;
const LIST_TIMEOUT_MS: i64 = 3_000;
/// The address a tab of the agent is opened with: the built-in extension
/// recognizes it and puts the tab into the tab group of the agent.
const MARKER_PREFIX: &str = "about:blank#naru-agent-";
pub const ERROR_NOT_SENT: &str = "DevTools message was not accepted";

/// The events of a tab the runtime follows. Everything else a tab reports
/// (execution contexts, network) stays here.
const TAB_EVENTS: [&str; 8] = [
    "Page.javascriptDialogOpening",
    // Only while the runtime intercepts the picker of the tab (a REPL
    // `filechooser` listener); Chromium then shows no native dialog.
    "Page.fileChooserOpened",
    "Page.frameNavigated",
    "Page.navigatedWithinDocument",
    "Runtime.consoleAPICalled",
    "Log.entryAdded",
    "Target.attachedToTarget",
    "Target.detachedFromTarget",
];
const CONTEXT_EVENTS: [&str; 2] = ["Runtime.bindingCalled", "Runtime.executionContextsCleared"];

// ---------------------------------------------------------------- sink

static SINK: RwLock<Option<Arc<dyn EngineSink>>> = RwLock::new(None);

pub(crate) fn emit(event: EngineEvent) {
    let sink = SINK.read().unwrap_or_else(|error| error.into_inner()).clone();
    if let Some(sink) = sink {
        sink.send(event);
    }
}

fn reply(id: RequestId, result: Result<Json, String>) {
    emit(EngineEvent::Reply { id, result: result.map_err(EngineError::new) });
}

// ---------------------------------------------------------------- state

/// Why a message was sent: who gets its answer.
pub(crate) enum Purpose {
    /// A command of the runtime.
    Host(RequestId),
    /// `Page.getFrameTree` of a tab whose target id is not known yet.
    Identify,
    CreateTarget { opening: u64 },
    /// `document.visibilityState` for a tab list.
    Visibility { listing: u64 },
}

pub(crate) struct Pending {
    browser: i32,
    purpose: Purpose,
}

#[derive(Default)]
struct RtTab {
    target_id: Option<String>,
    registration: Option<Registration>,
    /// `Page.getFrameTree` for the target id is on its way.
    identifying: bool,
    watch: Watch,
    /// Focus emulation is on: the tab says "visible" whatever the user sees.
    emulated: bool,
    /// The marker number of a tab `open_tab` made.
    marker: Option<u64>,
    /// The browser that opened this one, and the address it asked for.
    opener: Option<i32>,
    popup_url: Option<String>,
    popup_reported: bool,
    /// The address the first document of the tab reported.
    first_url: String,
    /// Changes on browser-level load and main-frame address notifications.
    read_epoch: u64,
}

struct Opening {
    serial: u64,
    request: RequestId,
    /// Known once `Target.createTarget` answered.
    target_id: Option<String>,
    marker: u64,
}

struct Listing {
    request: RequestId,
    outstanding: usize,
    visible: Vec<i32>,
}

#[derive(Default)]
struct Rt {
    /// The runtime used the engine: new tabs are identified as they appear.
    active: bool,
    tabs: HashMap<i32, RtTab>,
    pending: HashMap<i32, Pending>,
    next_message: i32,
    next_serial: u64,
    next_read_epoch: u64,
    openings: Vec<Opening>,
    listings: HashMap<u64, Listing>,
    /// Addresses popups of a tab were asked for, oldest first.
    popup_urls: HashMap<i32, VecDeque<String>>,
    /// What the extension said about the tab with a marker.
    groups: HashMap<u64, Result<(), String>>,
    group_waiters: HashMap<u64, RequestId>,
}

thread_local! {
    static RT: RefCell<Rt> = RefCell::new(Rt::default());
}

fn with<T>(job: impl FnOnce(&mut Rt) -> T) -> T {
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    RT.with(|rt| job(&mut rt.borrow_mut()))
}

pub(crate) fn browser_of_target(target_id: &str) -> Option<(i32, Browser)> {
    let id = with(|rt| {
        rt.tabs
            .iter()
            .find(|(_, tab)| tab.target_id.as_deref() == Some(target_id))
            .map(|(id, _)| *id)
    })?;
    tabs::browser(id).map(|browser| (id, browser))
}

fn tab_json(id: i32, browser: &Browser, target_id: &str, title: &str, active: bool) -> Json {
    let url = browser
        .main_frame()
        .map(|frame| CefString::from(&frame.url()).to_string())
        .unwrap_or_default();
    json!({
        "targetId": target_id, "url": url, "title": title, "active": active,
        "windowId": tabs::window_of(browser) as i64, "browserId": id,
    })
}

// ---------------------------------------------------------------- transport

wrap_pdf_print_callback! {
    pub(crate) struct PrintFinished {
        id: RequestId,
        output: Arc<naru_browser::agent_rt::browser::engine::PdfOutput>,
    }

    impl PdfPrintCallback {
        fn on_pdf_print_finished(&self, _path: Option<&CefString>, ok: i32) {
            let result = if ok != 0 && self.output.path().is_file() {
                Ok(json!({}))
            } else {
                Err(String::from("Chromium could not print this tab."))
            };
            reply(self.id, result);
        }
    }
}

wrap_dev_tools_message_observer! {
    pub(crate) struct RawObserver {
        browser: i32,
        // The key of a hidden context; empty for a tab.
        context: String,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_message(&self, _browser: Option<&mut Browser>, message: Option<&[u8]>) -> i32 {
            let bytes = message.unwrap_or_default();
            if bytes.len() > MAX_MESSAGE_BYTES {
                return 1;
            }
            let Ok(raw) = serde_json::from_slice::<Json>(bytes) else {
                return 1;
            };
            if let Some(message_id) = raw["id"].as_i64().and_then(|id| i32::try_from(id).ok()) {
                // An answer; one of another observer of this browser is not ours.
                let Some(pending) = with(|rt| match rt.pending.get(&message_id) {
                    Some(pending) if pending.browser == self.browser => rt.pending.remove(&message_id),
                    _ => None,
                }) else {
                    return 1;
                };
                let outcome = match raw.get("error") {
                    Some(error) => Err(EngineError {
                        code: error["code"].as_i64().unwrap_or(0),
                        message: error["message"].as_str().unwrap_or("DevTools error").to_string(),
                    }),
                    None => Ok(raw.get("result").cloned().unwrap_or_else(|| json!({}))),
                };
                resolve(pending, outcome);
                return 1;
            }
            let Some(method) = raw["method"].as_str() else {
                return 1;
            };
            if self.context.is_empty() {
                let forward = TAB_EVENTS.contains(&method);
                let target = with(|rt| {
                    rt.tabs
                        .get(&self.browser)
                        .filter(|tab| tab.watch.events)
                        .and_then(|tab| tab.target_id.clone())
                });
                if let (true, Some(target_id)) = (forward, target) {
                    emit(EngineEvent::Cdp {
                        endpoint: Endpoint::Tab(target_id),
                        session: raw["sessionId"].as_str().map(str::to_string),
                        method: method.to_string(),
                        params: raw.get("params").cloned().unwrap_or_else(|| json!({})),
                    });
                }
            } else if CONTEXT_EVENTS.contains(&method) {
                emit(EngineEvent::Cdp {
                    endpoint: Endpoint::Context(self.context.clone()),
                    session: None,
                    method: method.to_string(),
                    params: raw.get("params").cloned().unwrap_or_else(|| json!({})),
                });
            }
            1
        }
    }
}

/// Sends one command on the DevTools session of a browser. The outcome always
/// reaches [`resolve`]: the answer, a failure to send, or the browser closing.
pub(crate) fn send_message(browser: &Browser, session: Option<&str>, method: &str, params: Json, purpose: Purpose) {
    let id = browser.identifier();
    let message_id = with(|rt| {
        rt.next_message = if rt.next_message >= i32::MAX - 1 || rt.next_message < MESSAGE_BASE {
            MESSAGE_BASE
        } else {
            rt.next_message + 1
        };
        rt.pending.insert(rt.next_message, Pending { browser: id, purpose });
        rt.next_message
    });
    let mut message = json!({ "id": message_id, "method": method, "params": params });
    if let Some(session) = session {
        message["sessionId"] = json!(session);
    }
    let sent = browser
        .host()
        .is_some_and(|host| host.send_dev_tools_message(Some(message.to_string().as_bytes())) == 1);
    if !sent {
        if let Some(pending) = with(|rt| rt.pending.remove(&message_id)) {
            resolve(pending, Err(EngineError::new(ERROR_NOT_SENT)));
        }
    }
}

/// Fails what a browser that is gone still owed.
pub(crate) fn fail_pending(browser: i32) {
    let pending: Vec<Pending> = with(|rt| {
        let mut ids: Vec<i32> =
            rt.pending.iter().filter(|(_, pending)| pending.browser == browser).map(|(id, _)| *id).collect();
        ids.sort_unstable();
        ids.iter().filter_map(|id| rt.pending.remove(id)).collect()
    });
    for pending in pending {
        resolve(pending, Err(EngineError::new(ERROR_NO_ENDPOINT)));
    }
}

fn resolve(pending: Pending, outcome: Result<Json, EngineError>) {
    let Pending { browser: id, purpose } = pending;
    match purpose {
        Purpose::Host(request) => emit(EngineEvent::Reply { id: request, result: outcome }),
        Purpose::Identify => {
            let frame = outcome.ok().map(|value| value["frameTree"]["frame"].clone());
            identified(id, frame);
        }
        Purpose::CreateTarget { opening } => {
            let target = outcome.map_err(|error| error.message).and_then(|value| {
                value["targetId"]
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| String::from("Target.createTarget returned no targetId"))
            });
            match target {
                Ok(target_id) => {
                    with(|rt| {
                        if let Some(item) = rt.openings.iter_mut().find(|item| item.serial == opening) {
                            item.target_id = Some(target_id);
                        }
                    });
                    bind_openings();
                }
                Err(error) => {
                    let failed = with(|rt| {
                        let index = rt.openings.iter().position(|item| item.serial == opening)?;
                        Some(rt.openings.remove(index))
                    });
                    if let Some(failed) = failed {
                        reply(failed.request, Err(error));
                    }
                }
            }
        }
        Purpose::Visibility { listing } => {
            let visible = outcome
                .ok()
                .is_some_and(|value| value.pointer("/result/value").and_then(Json::as_str) == Some("visible"));
            listing_step(listing, visible.then_some(id));
        }
    }
}

// ---------------------------------------------------------------- tabs

/// Makes sure a tab has the observer of this module.
fn observe(id: i32, browser: &Browser) {
    let missing = with(|rt| rt.tabs.entry(id).or_default().registration.is_none());
    if !missing {
        return;
    }
    let Some(host) = browser.host() else {
        return;
    };
    let mut observer = RawObserver::new(id, String::new());
    let registration = host.add_dev_tools_message_observer(Some(&mut observer));
    with(|rt| rt.tabs.entry(id).or_default().registration = registration);
}

/// Asks a tab for its target id (the id of its main frame), once at a time.
fn identify(id: i32, browser: &Browser) {
    observe(id, browser);
    let start = with(|rt| {
        let tab = rt.tabs.entry(id).or_default();
        if tab.target_id.is_some() || tab.identifying {
            false
        } else {
            tab.identifying = true;
            true
        }
    });
    if start {
        send_message(browser, None, "Page.getFrameTree", json!({}), Purpose::Identify);
    }
}

fn identified(id: i32, frame: Option<Json>) {
    let known = with(|rt| {
        let tab = rt.tabs.get_mut(&id)?;
        tab.identifying = false;
        let frame = frame?;
        let target_id = frame["id"].as_str().filter(|text| !text.is_empty())?;
        tab.target_id = Some(target_id.to_string());
        tab.first_url = frame["url"].as_str().unwrap_or_default().to_string();
        Some(())
    });
    if known.is_some() {
        bind_openings();
        report_popup(id);
    }
    // A tab list that waits for this tab goes on either way.
    let listings: Vec<u64> = with(|rt| rt.listings.keys().copied().collect());
    for listing in listings {
        listing_check(listing);
    }
}

/// Tells the runtime about a tab a watched tab opened, once the new tab has
/// its target id.
fn report_popup(id: i32) {
    let popup = with(|rt| {
        let tab = rt.tabs.get(&id)?;
        if tab.popup_reported || tab.marker.is_some() {
            return None;
        }
        let opener = rt.tabs.get(&tab.opener?)?;
        if !opener.watch.events {
            return None;
        }
        let found = (opener.target_id.clone()?, tab.target_id.clone()?, tab.popup_url.clone(), tab.first_url.clone());
        // A tab `open_tab` is waiting for is not a popup.
        if rt.openings.iter().any(|item| item.target_id.as_deref() == Some(found.1.as_str())) {
            return None;
        }
        rt.tabs.get_mut(&id)?.popup_reported = true;
        Some(found)
    });
    let Some((opener, target_id, asked, first_url)) = popup else {
        return;
    };
    let Some(browser) = tabs::browser(id) else {
        return;
    };
    let mut tab = tab_json(id, &browser, &target_id, &tabs::title(id), false);
    // The first document of a popup is blank until the address it was opened
    // for has committed.
    let shown = tab["url"].as_str().unwrap_or_default();
    if shown.is_empty() || shown.starts_with("about:blank") {
        let better = asked.filter(|url| !url.is_empty()).unwrap_or(first_url);
        if !better.is_empty() {
            tab["url"] = json!(better);
        }
    }
    emit(EngineEvent::Popup { opener, tab });
}

/// The host registered a regular tab.
pub fn created(browser: &Browser, opener: i32) {
    let id = browser.identifier();
    let active = with(|rt| {
        let popup_url =
            if opener != 0 { rt.popup_urls.get_mut(&opener).and_then(VecDeque::pop_front) } else { None };
        let tab = rt.tabs.entry(id).or_default();
        tab.opener = (opener != 0).then_some(opener);
        tab.popup_url = popup_url;
        rt.active
    });
    invalidate_attached_read(id);
    if active {
        identify(id, browser);
    }
}

pub fn invalidate_attached_read(id: i32) {
    with(|rt| {
        if let Some(tab) = rt.tabs.get_mut(&id) {
            rt.next_read_epoch += 1;
            tab.read_epoch = rt.next_read_epoch;
        }
    });
}

/// `TabLoadHandler::on_loading_state_change`: a second chance to learn the
/// target id of a tab that could not answer when it was created.
pub fn loading_changed(id: i32) {
    invalidate_attached_read(id);
    if !with(|rt| rt.active && rt.tabs.get(&id).is_none_or(|tab| tab.target_id.is_none())) {
        return;
    }
    if let Some(browser) = tabs::browser(id) {
        identify(id, &browser);
    }
}

pub(crate) fn download_owner(id: i32) -> Option<(String, u64)> {
    with(|rt| {
        let tab = rt.tabs.get(&id)?;
        Some((tab.target_id.clone()?, tab.watch.download_run?))
    })
}

/// The host removed a regular tab.
pub fn closed(id: i32) {
    crate::rt_download::invalidate(id, None);
    let tab = with(|rt| {
        rt.popup_urls.remove(&id);
        let tab = rt.tabs.remove(&id);
        if let Some(marker) = tab.as_ref().and_then(|tab| tab.marker) {
            rt.groups.remove(&marker);
            rt.group_waiters.remove(&marker);
        }
        tab
    });
    fail_pending(id);
    let Some(tab) = tab else {
        return;
    };
    let target_id = tab.target_id.clone();
    // Releases the observer registration.
    drop(tab);
    if let Some(target_id) = target_id {
        emit(EngineEvent::TabClosed { target_id });
    }
    let listings: Vec<u64> = with(|rt| rt.listings.keys().copied().collect());
    for listing in listings {
        listing_check(listing);
    }
}

/// `TabDisplayHandler::on_title_change`.
pub fn title_changed(id: i32, title: &str) {
    let target = with(|rt| rt.tabs.get(&id).filter(|tab| tab.watch.events).and_then(|tab| tab.target_id.clone()));
    if let Some(target_id) = target {
        emit(EngineEvent::TabTitle { target_id, title: title.to_string() });
    }
}

/// True cancels a main-frame navigation of a
/// guarded tab to an address the agent may not go to.
pub fn guard_navigation(id: i32, url: &str) -> bool {
    // The blank document a tab starts with, and the page Chromium shows for
    // a failed load, are not navigations of the agent.
    if url.starts_with("about:blank") || url.starts_with("chrome-error://") {
        return false;
    }
    let guarded = with(|rt| rt.tabs.get(&id).filter(|tab| tab.watch.guard).map(|tab| tab.target_id.clone()));
    let Some(target) = guarded else {
        return false;
    };
    if policy::allowed_agent_url(url) {
        return false;
    }
    config::host_log(&format!("agent runtime guard: cancelled a navigation of tab {id}"));
    if let Some(target_id) = target {
        emit(EngineEvent::NavigationBlocked { target_id, url: url.to_string() });
    }
    true
}

/// Whether the agent is at work in this tab right now: a tab it opens then
/// is put next to it without being shown (popups.rs, `agent_tab`).
pub fn working(id: i32) -> bool {
    with(|rt| rt.tabs.get(&id).is_some_and(|tab| tab.watch.working))
}

/// An attached or controlled CEF target must never be silently replaced with
/// a different engine that cannot enforce its agent navigation policy.
pub(crate) fn controlled_for_navigation(id: i32) -> bool {
    with(|rt| rt.tabs.get(&id).is_some_and(|tab| tab.watch.guard || tab.watch.working))
}

/// True cancels a popup of a guarded tab. An
/// allowed popup is remembered with the address it was asked for.
pub fn guard_popup(id: i32, url: &str) -> bool {
    let state = with(|rt| rt.tabs.get(&id).map(|tab| (tab.watch, tab.target_id.clone())));
    let Some((watch, target)) = state else {
        return false;
    };
    let blank = url.is_empty() || url.starts_with("about:blank");
    if watch.guard && !blank && !policy::allowed_agent_url(url) {
        config::host_log(&format!("agent runtime guard: cancelled a popup of tab {id}"));
        if let Some(target_id) = target {
            emit(EngineEvent::NavigationBlocked { target_id, url: url.to_string() });
        }
        return true;
    }
    if watch.events {
        with(|rt| {
            let queue = rt.popup_urls.entry(id).or_default();
            if queue.len() == 16 {
                queue.pop_front();
            }
            queue.push_back(url.to_string());
        });
    }
    false
}

// ---------------------------------------------------------------- tab list

fn start_listing(request: RequestId) {
    let tabs = tabs::snapshot();
    let serial = with(|rt| {
        rt.active = true;
        rt.next_serial += 1;
        rt.next_serial
    });
    // Whether a tab is the one its window shows is asked of the tab; a tab
    // with focus emulation would say yes whatever the user sees.
    let ask: Vec<(i32, Browser)> = tabs
        .iter()
        .filter(|(id, _, _)| !with(|rt| rt.tabs.get(id).is_some_and(|tab| tab.emulated)))
        .map(|(id, browser, _)| (*id, browser.clone()))
        .collect();
    with(|rt| {
        rt.listings.insert(serial, Listing { request, outstanding: ask.len(), visible: Vec::new() });
    });
    for (id, browser, _) in &tabs {
        identify(*id, browser);
    }
    for (_, browser) in &ask {
        send_message(
            browser,
            None,
            "Runtime.evaluate",
            json!({ "expression": "document.visibilityState", "returnByValue": true }),
            Purpose::Visibility { listing: serial },
        );
    }
    ui_thread::post_delayed(LIST_TIMEOUT_MS, move || finish_listing(serial));
    listing_check(serial);
}

fn listing_step(serial: u64, visible: Option<i32>) {
    with(|rt| {
        if let Some(listing) = rt.listings.get_mut(&serial) {
            listing.outstanding = listing.outstanding.saturating_sub(1);
            listing.visible.extend(visible);
        }
    });
    listing_check(serial);
}

/// Ends a tab list once every tab answered what it was asked.
fn listing_check(serial: u64) {
    let open: Vec<i32> = tabs::snapshot().iter().map(|(id, _, _)| *id).collect();
    let done = with(|rt| {
        rt.listings.get(&serial).is_some_and(|listing| {
            listing.outstanding == 0
                && open.iter().all(|id| rt.tabs.get(id).is_some_and(|tab| !tab.identifying))
        })
    });
    if done {
        finish_listing(serial);
    }
}

fn finish_listing(serial: u64) {
    let Some(listing) = with(|rt| rt.listings.remove(&serial)) else {
        return;
    };
    let tabs = tabs::snapshot();
    let focus = tabs::focus();
    let window_of = |id: i32| {
        tabs.iter().find(|(tab, _, _)| *tab == id).map(|(_, browser, _)| tabs::window_of(browser)).unwrap_or(0)
    };
    // The window the user is at: the one that had the focus last, or the
    // only one.
    let mut windows: Vec<isize> = tabs.iter().map(|(_, browser, _)| tabs::window_of(browser)).collect();
    windows.sort_unstable();
    windows.dedup();
    windows.retain(|window| *window != 0);
    let window = if windows.contains(&focus.window) {
        focus.window
    } else if windows.len() == 1 {
        windows[0]
    } else {
        0
    };
    // The tab that window shows: the one tab of it that says so, else the
    // tab that last had the focus there.
    let visible: Vec<i32> = listing.visible.iter().copied().filter(|id| window != 0 && window_of(*id) == window).collect();
    let shown = match visible.as_slice() {
        [id] => Some(*id),
        _ => focus.selected.get(&window).copied().filter(|id| tabs.iter().any(|(tab, _, _)| tab == id)),
    };
    // A Naru page in front stands for the web page the user came from.
    let url_of = |id: i32| {
        tabs.iter()
            .find(|(tab, _, _)| *tab == id)
            .and_then(|(_, browser, _)| browser.main_frame())
            .map(|frame| CefString::from(&frame.url()).to_string())
            .unwrap_or_default()
    };
    let active = match shown {
        Some(id) if tabs::is_naru_page(&url_of(id)) => {
            focus.last_page.get(&window).copied().filter(|page| !tabs::is_naru_page(&url_of(*page)))
        }
        other => other,
    };
    let list: Vec<Json> = tabs
        .iter()
        .filter_map(|(id, browser, title)| {
            let target_id = with(|rt| rt.tabs.get(id).and_then(|tab| tab.target_id.clone()))?;
            Some(tab_json(*id, browser, &target_id, title, active == Some(*id)))
        })
        .collect();
    reply(listing.request, Ok(json!({ "tabs": list })));
}

// ---------------------------------------------------------------- new tabs

fn start_open(request: RequestId, anchor: Option<String>) {
    let tabs = tabs::snapshot();
    with(|rt| rt.active = true);
    for (id, browser, _) in &tabs {
        identify(*id, browser);
    }
    let anchor_browser_id = anchor
        .as_deref()
        .and_then(browser_of_target)
        .map(|(id, _)| id);
    let (serial, marker) = with(|rt| {
        rt.next_serial += 1;
        let serial = rt.next_serial;
        rt.openings.push(Opening { serial, request, target_id: None, marker: serial });
        (serial, serial)
    });

    if crate::frame::enabled() {
        let marker_url = format!("{MARKER_PREFIX}{marker}");
        if !crate::frame::open_agent_background_tab(anchor_browser_id, marker, &marker_url) {
            let removed = with(|rt| {
                let idx = rt.openings.iter().position(|item| item.serial == serial)?;
                Some(rt.openings.remove(idx))
            });
            if let Some(opening) = removed {
                reply(opening.request, Err(String::from("failed to open native background agent tab")));
            }
            return;
        }
        ui_thread::post_delayed(OPEN_TIMEOUT_MS, move || {
            let late = with(|rt| {
                let index = rt.openings.iter().position(|item| item.serial == serial)?;
                Some(rt.openings.remove(index))
            });
            if let Some(opening) = late {
                reply(opening.request, Err(String::from("the new tab did not report in")));
            }
        });
        return;
    }

    // Next to the tab the runtime names, else the tab the user was on last.
    let focus = tabs::focus();
    let opener = anchor_browser_id
        .and_then(|id| tabs.iter().find(|(tid, _, _)| *tid == id).map(|(_, b, _)| b.clone()))
        .or_else(|| tabs.iter().find(|(id, _, _)| *id == focus.tab).map(|(_, browser, _)| browser.clone()))
        .or_else(|| tabs.first().map(|(_, browser, _)| browser.clone()));
    let Some(opener) = opener else {
        let _ = with(|rt| {
            rt.openings
                .iter()
                .position(|item| item.serial == serial)
                .map(|idx| rt.openings.remove(idx))
        });
        reply(request, Err(String::from("no tab to open from")));
        return;
    };
    observe(opener.identifier(), &opener);
    // Only this form leaves the active tab and the focus alone (C2 spike):
    // `Target.createTarget {background: true}` in the page session of a tab.
    send_message(
        &opener,
        None,
        "Target.createTarget",
        json!({ "url": format!("{MARKER_PREFIX}{marker}"), "background": true }),
        Purpose::CreateTarget { opening: serial },
    );
    ui_thread::post_delayed(OPEN_TIMEOUT_MS, move || {
        let late = with(|rt| {
            let index = rt.openings.iter().position(|item| item.serial == serial)?;
            Some(rt.openings.remove(index))
        });
        if let Some(opening) = late {
            reply(opening.request, Err(String::from("the new tab did not report in")));
        }
    });
}

pub(crate) fn register_native_agent_tab(browser_id: i32, marker: u64) {
    let waiter = with(|rt| {
        rt.active = true;
        let tab = rt.tabs.entry(browser_id).or_default();
        tab.marker = Some(marker);
        tab.popup_reported = true;
        rt.groups.insert(marker, Ok(()));
        rt.group_waiters.remove(&marker)
    });
    if let Some(request) = waiter {
        reply(request, Ok(json!({})));
    }
    if let Some(browser) = tabs::browser(browser_id) {
        identify(browser_id, &browser);
    }
    bind_openings();
}

pub(crate) fn register_native_agent_popup(
    browser_id: i32,
    opener_browser_id: i32,
    popup_url: String,
) {
    with(|rt| {
        let tab = rt.tabs.entry(browser_id).or_default();
        tab.opener = Some(opener_browser_id);
        tab.popup_url = Some(popup_url);
    });
    if let Some(browser) = tabs::browser(browser_id) {
        identify(browser_id, &browser);
    }
    report_popup(browser_id);
}

/// Answers every `open_tab` whose tab is known by now.
fn bind_openings() {
    let bound: Vec<(RequestId, i32, String)> = with(|rt| {
        let mut bound = Vec::new();
        let mut index = 0;
        while index < rt.openings.len() {
            let marker = rt.openings[index].marker;
            let expected_tid = rt.openings[index].target_id.clone();
            let found = expected_tid
                .and_then(|target_id| {
                    rt.tabs
                        .iter()
                        .find(|(_, tab)| tab.target_id.as_deref() == Some(target_id.as_str()))
                        .map(|(id, _)| (*id, target_id))
                })
                .or_else(|| {
                    rt.tabs
                        .iter()
                        .find(|(_, tab)| tab.marker == Some(marker) && tab.target_id.is_some())
                        .and_then(|(id, tab)| Some((*id, tab.target_id.clone()?)))
                });
            match found {
                Some((id, target_id)) => {
                    let opening = rt.openings.remove(index);
                    if let Some(tab) = rt.tabs.get_mut(&id) {
                        tab.marker = Some(opening.marker);
                        tab.popup_reported = true;
                    }
                    bound.push((opening.request, id, target_id));
                }
                None => index += 1,
            }
        }
        bound
    });
    for (request, id, target_id) in bound {
        match tabs::browser(id) {
            Some(browser) => {
                let mut tab = tab_json(id, &browser, &target_id, "", false);
                tab["url"] = json!("about:blank");
                reply(request, Ok(json!({ "tab": tab })));
            }
            None => reply(request, Err(String::from(ERROR_NO_ENDPOINT))),
        }
    }
}

// ---------------------------------------------------------------- tab group

fn start_group(request: RequestId, target_id: &str) {
    let marker = browser_of_target(target_id)
        .and_then(|(id, _)| with(|rt| rt.tabs.get(&id).and_then(|tab| tab.marker)));
    let Some(marker) = marker else {
        reply(request, Err(String::from("the tab was not opened by the agent")));
        return;
    };
    let known = with(|rt| match rt.groups.get(&marker) {
        Some(result) => Some(result.clone()),
        None => {
            rt.group_waiters.insert(marker, request);
            None
        }
    });
    if let Some(result) = known {
        reply(request, result.map(|()| json!({})));
    }
}

/// `POST /v1/agent-tab-group`: what the built-in extension did with the tab
/// it recognized by its marker address. Any thread. The answer body.
pub fn group_report(body: &[u8]) -> Option<String> {
    let value: Json = serde_json::from_slice(body).ok()?;
    let marker = value["marker"].as_str()?.strip_prefix(MARKER_PREFIX)?.parse::<u64>().ok()?;
    let result = if value["ok"] == true {
        Ok(())
    } else {
        Err(value["error"].as_str().unwrap_or("the extension could not group the tab").chars().take(300).collect())
    };
    ui_thread::post(move || {
        let waiter = with(|rt| {
            // Only a tab that exists has a group.
            if !rt.tabs.values().any(|tab| tab.marker == Some(marker)) && !rt.openings.iter().any(|item| item.marker == marker) {
                return None;
            }
            rt.groups.insert(marker, result.clone());
            rt.group_waiters.remove(&marker)
        });
        if let Some(request) = waiter {
            reply(request, result.map(|()| json!({})));
        }
    });
    Some(String::from(r#"{"ok":true}"#))
}

// ---------------------------------------------------------------- engine

struct CefBrowserEngine;

/// The engine of this process, for `ShellHandle::attach_browser_engine`.
pub fn engine() -> Arc<dyn BrowserEngine> {
    static ENGINE: OnceLock<Arc<CefBrowserEngine>> = OnceLock::new();
    ENGINE.get_or_init(|| Arc::new(CefBrowserEngine)).clone()
}

/// Runs a job on the UI thread; when CEF takes no tasks the request is
/// answered from the calling thread.
fn on_ui_or_fail(id: RequestId, job: impl FnOnce() + Send + 'static) {
    if !ui_thread::post(job) {
        reply(id, Err(String::from(ERROR_UNAVAILABLE)));
    }
}

impl BrowserEngine for CefBrowserEngine {
    fn attach(&self, sink: Arc<dyn EngineSink>) {
        *SINK.write().unwrap_or_else(|error| error.into_inner()) = Some(sink);
    }

    fn create_context(&self, id: RequestId, context: &str) {
        let context = context.to_string();
        on_ui_or_fail(id, move || repl::create(id, context));
    }

    fn close_context(&self, context: &str) {
        let context = context.to_string();
        ui_thread::post(move || repl::close(&context));
    }

    fn send(&self, id: RequestId, endpoint: &Endpoint, session: Option<&str>, method: &str, params: Json) {
        let (endpoint, session, method) = (endpoint.clone(), session.map(str::to_string), method.to_string());
        on_ui_or_fail(id, move || {
            let browser = match &endpoint {
                Endpoint::Context(context) => repl::browser(context),
                Endpoint::Tab(target_id) => browser_of_target(target_id).map(|(tab, browser)| {
                    // What the tab says about being visible is only its own
                    // word while focus emulation is on.
                    if method == "Emulation.setFocusEmulationEnabled" {
                        let enabled = params["enabled"] == true;
                        with(|rt| {
                            if let Some(tab) = rt.tabs.get_mut(&tab) {
                                tab.emulated = enabled;
                            }
                        });
                    }
                    browser
                }),
            };
            match browser {
                Some(browser) => send_message(&browser, session.as_deref(), &method, params, Purpose::Host(id)),
                None => reply(id, Err(String::from(ERROR_NO_ENDPOINT))),
            }
        });
    }

    fn print_pdf(&self, id: RequestId, target: &str, options: Json, output: Arc<naru_browser::agent_rt::browser::engine::PdfOutput>) {
        let target = target.to_owned();
        on_ui_or_fail(id, move || {
            let Some(host) = browser_of_target(&target).and_then(|(_, browser)| browser.host()) else {
                reply(id, Err(String::from(ERROR_NO_ENDPOINT)));
                return;
            };
            let settings = PdfPrintSettings {
                landscape: i32::from(options["landscape"] == true),
                print_background: i32::from(options["printBackground"] == true),
                prefer_css_page_size: i32::from(options["preferCSSPageSize"] == true),
                paper_width: options["paperWidth"].as_f64().unwrap_or(8.5),
                paper_height: options["paperHeight"].as_f64().unwrap_or(11.0),
                scale: options["scale"].as_f64().unwrap_or(1.0),
                margin_type: PdfPrintMarginType::CUSTOM,
                margin_top: options["marginTop"].as_f64().unwrap_or(0.0),
                margin_right: options["marginRight"].as_f64().unwrap_or(0.0),
                margin_bottom: options["marginBottom"].as_f64().unwrap_or(0.0),
                margin_left: options["marginLeft"].as_f64().unwrap_or(0.0),
                page_ranges: CefString::from(options["pageRanges"].as_str().unwrap_or("")),
                ..Default::default()
            };
            let path = CefString::from(output.path().to_string_lossy().as_ref());
            let mut callback = PrintFinished::new(id, output);
            host.print_to_pdf(Some(&path), Some(&settings), Some(&mut callback));
        });
    }

    fn list_tabs(&self, id: RequestId) {
        on_ui_or_fail(id, move || start_listing(id));
    }

    fn read_attached_tab(
        &self,
        id: RequestId,
        target_id: &str,
        url: &str,
        epoch: Option<u64>,
        read: AttachedTabRead,
        cancel: &CancelToken,
    ) {
        let (target_id, url) = (target_id.to_owned(), url.to_owned());
        let cancel = cancel.clone();
        on_ui_or_fail(id, move || {
            if cancel.is_cancelled() {
                reply(id, Err(ERROR_UNAVAILABLE.into()));
                return;
            }
            let Some((tab, browser)) = browser_of_target(&target_id) else {
                reply(id, Err(ERROR_NO_ENDPOINT.into()));
                return;
            };
            let current_url = browser
                .main_frame()
                .and_then(|frame| policy::normalized_url(&CefString::from(&frame.url()).to_string()));
            let current_epoch = with(|rt| rt.tabs.get(&tab).map(|tab| tab.read_epoch));
            if current_url.as_deref() != Some(url.as_str())
                || current_epoch.is_none_or(|current| current == 0 || epoch.is_some_and(|wanted| current != wanted))
            {
                reply(id, Err(ERROR_STALE_ATTACHED_TAB.into()));
                return;
            }
            if browser.is_loading() != 0 {
                reply(id, Err(ERROR_ATTACHED_TAB_LOADING.into()));
                return;
            }
            match read {
                AttachedTabRead::Metadata => {
                    reply(id, Ok(json!({"epoch": current_epoch, "title": tabs::title(tab)})));
                }
                AttachedTabRead::Snapshot(command) => {
                    let (method, params) = command.into_command();
                    send_message(&browser, None, method, params, Purpose::Host(id));
                }
            }
        });
    }

    fn open_tab(&self, id: RequestId, anchor: Option<&str>) {
        let anchor = anchor.map(str::to_string);
        on_ui_or_fail(id, move || start_open(id, anchor));
    }

    fn close_tab(&self, target_id: &str) {
        let target_id = target_id.to_string();
        ui_thread::post(move || {
            if let Some(host) = browser_of_target(&target_id).and_then(|(_, browser)| browser.host()) {
                // A tab of the agent: closed without asking the page.
                host.close_browser(1);
            }
        });
    }

    fn watch_tab(&self, target_id: &str, watch: Watch) {
        let target_id = target_id.to_string();
        ui_thread::post(move || {
            if let Some((id, _)) = browser_of_target(&target_id) {
                with(|rt| {
                    if let Some(tab) = rt.tabs.get_mut(&id) {
                        tab.watch = watch;
                    }
                });
                crate::rt_download::invalidate(id, watch.download_run);
            }
        });
    }

    fn decide_download(
        &self,
        target: &str,
        run: u64,
        id: u32,
        file: Option<naru_browser::agent_rt::browser::download::DownloadFile>,
    ) {
        let target = target.to_owned();
        ui_thread::post(move || crate::rt_download::decide(&target, run, id, file));
    }

    fn group_tab(&self, id: RequestId, target_id: &str) {
        let target_id = target_id.to_string();
        on_ui_or_fail(id, move || start_group(id, &target_id));
    }
}
