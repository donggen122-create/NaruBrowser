//! The hidden REPL contexts of the new agent runtime (docs/CEF_R3_REPL.md
//! 2.2, docs/CEF_R3_SPIKE.md 3, 8 and 12.1).
//!
//! A context is an Alloy style browser that is a child of a message-only
//! window: it is not on the screen, not on the taskbar, not in the tab list
//! and not in a restored session. The model's code runs in it, so it is shut
//! in several ways at once, because no single one holds:
//!
//! 1. a request context of its own that lives in memory (no cookie or
//!    storage of the profile),
//! 2. a proxy that does not exist for that request context, and WebRTC
//!    bound to the proxy (this also stops WebSocket, which no request
//!    handler sees),
//! 3. every request and every navigation cancelled by the request handler,
//! 4. a document the host answers itself, with a CSP that has `sandbox` and
//!    `default-src 'none'`,
//! 5. the navigation guard of the REPL prelude.
//!
//! `OnSetFocus` is cancelled (without that the focus of the UI thread moves
//! to the hidden window), and `DoClose` refuses every close the host did not
//! ask for (`window.close()` of the model's code would end the context).
//!
//! UI thread only; the functions here are called by `rt_engine.rs`.

use crate::{config, rt_engine, ui_thread};
use cef::*;
use naru_browser::agent_rt::browser::engine::{EngineError, EngineEvent, RequestId};
use serde_json::json;
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
};

/// The one document a context ever shows. The host answers it; nothing of it
/// reaches the network.
const DOCUMENT_URL: &str = "https://naru-repl.localhost/";
const DOCUMENT_BODY: &str = "<!doctype html><meta charset=\"utf-8\"><title>naru repl</title>";
/// `script-src` lets `eval` and `new Function` of the model's code work after
/// an `await`; there is no place a script could be fetched from.
const DOCUMENT_CSP: &str = "sandbox allow-scripts allow-same-origin; default-src 'none'; \
    script-src 'unsafe-eval' 'wasm-unsafe-eval'; connect-src 'none'; img-src 'none'; media-src 'none'; \
    frame-src 'none'; child-src 'none'; worker-src 'none'; object-src 'none'; form-action 'none'; \
    base-uri 'none'";
/// Longest wait for the document of a new context.
const CREATE_TIMEOUT_MS: i64 = 15_000;
/// Longest wait for the contexts to close when the application quits.
const QUIT_TIMEOUT_MS: i64 = 5_000;
const CLOSED_BEFORE_READY: &str = "the REPL context closed before it was ready";
pub const ISOLATION_INVARIANT_FAILED: &str = "REPL isolation invariant failed";

// ---------------------------------------------------------------- Win32

mod win {
    use std::ffi::c_void;

    pub const WS_CHILD: u32 = 0x4000_0000;
    pub const WS_VISIBLE: u32 = 0x1000_0000;
    pub const WS_CLIPCHILDREN: u32 = 0x0200_0000;
    pub const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
    pub const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const HWND_MESSAGE: isize = -3;

    #[link(name = "user32")]
    extern "system" {
        fn CreateWindowExW(
            ex_style: u32, class: *const u16, name: *const u16, style: u32, x: i32, y: i32, width: i32, height: i32,
            parent: *mut c_void, menu: *mut c_void, instance: *mut c_void, param: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(window: *mut c_void) -> i32;
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// A message-only window: nobody sees it and `EnumWindows` does not list it.
    pub fn create_parent() -> isize {
        let (class, name) = (wide("Static"), wide("naru-repl"));
        // SAFETY: valid NUL-terminated strings; the system class "Static" always exists.
        unsafe {
            CreateWindowExW(
                0, class.as_ptr(), name.as_ptr(), 0, 0, 0, 800, 600, HWND_MESSAGE as *mut c_void,
                std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(),
            ) as isize
        }
    }

    pub fn destroy(window: isize) {
        if window != 0 {
            // SAFETY: a handle this thread created; a stale one only fails.
            unsafe { DestroyWindow(window as *mut c_void) };
        }
    }
}

// ---------------------------------------------------------------- state

struct Context {
    request: RequestId,
    /// Retain the isolated context through creation so the browser's actual
    /// request context can be checked against it.
    request_context: Option<RequestContext>,
    /// `None` until `OnAfterCreated`.
    browser: Option<Browser>,
    registration: Option<Registration>,
    /// No parent window is needed until the request context is initialized.
    parent: isize,
    /// The request that waits for the document; answered once.
    waiting: Option<RequestId>,
    loaded: bool,
    /// Closed before its browser existed: closed as soon as it does.
    doomed: bool,
    #[cfg(test)]
    drop_token: Option<Arc<()>>,
}

#[derive(Default)]
struct State {
    /// The context of a key that is in use or being made.
    contexts: HashMap<String, Context>,
    by_browser: HashMap<i32, String>,
    /// Contexts that are being closed, by browser: no key leads to them.
    dying: HashMap<i32, Context>,
    /// Browsers the host asked to close: `DoClose` lets these through.
    closing: HashSet<i32>,
    /// The application is closing: the message loop is left when the last
    /// context is gone.
    quitting: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<T>(job: impl FnOnce(&mut State) -> T) -> T {
    #[cfg(not(test))]
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    STATE.with(|state| job(&mut state.borrow_mut()))
}

fn reply(id: RequestId, result: Result<(), String>) {
    rt_engine::emit(EngineEvent::Reply {
        id,
        result: result.map(|()| json!({})).map_err(EngineError::new),
    });
}

/// The browser of a context whose document has loaded.
pub fn browser(context: &str) -> Option<Browser> {
    with(|state| state.contexts.get(context).filter(|context| context.loaded).and_then(|context| context.browser.clone()))
}

// ---------------------------------------------------------------- the document

wrap_resource_handler! {
    struct InternalPage {
        offset: Arc<AtomicUsize>,
    }

    impl ResourceHandler {
        fn open(&self, _request: Option<&mut Request>, handle_request: Option<&mut i32>, _callback: Option<&mut Callback>) -> i32 {
            if let Some(handle_request) = handle_request {
                *handle_request = 1;
            }
            1
        }

        fn response_headers(&self, response: Option<&mut Response>, response_length: Option<&mut i64>, _redirect_url: Option<&mut CefString>) {
            let Some(response) = response else {
                return;
            };
            response.set_status(200);
            response.set_status_text(Some(&CefString::from("OK")));
            response.set_mime_type(Some(&CefString::from("text/html")));
            response.set_charset(Some(&CefString::from("utf-8")));
            for (name, value) in [
                ("Content-Security-Policy", repl_document_csp()),
                ("Cache-Control", "no-store"),
                ("X-Content-Type-Options", "nosniff"),
            ] {
                response.set_header_by_name(Some(&CefString::from(name)), Some(&CefString::from(value)), 1);
            }
            if let Some(response_length) = response_length {
                *response_length = DOCUMENT_BODY.len() as i64;
            }
        }

        #[allow(clippy::not_unsafe_ptr_arg_deref)]
        fn read(&self, data_out: *mut u8, bytes_to_read: i32, bytes_read: Option<&mut i32>, _callback: Option<&mut ResourceReadCallback>) -> i32 {
            let Some(bytes_read) = bytes_read else {
                return 0;
            };
            let body = DOCUMENT_BODY.as_bytes();
            let offset = self.offset.load(Ordering::SeqCst);
            let count = body.len().saturating_sub(offset).min(bytes_to_read.max(0) as usize);
            if count == 0 || data_out.is_null() {
                *bytes_read = 0;
                return 0;
            }
            // SAFETY: CEF gives a buffer of at least `bytes_to_read` bytes.
            unsafe { std::ptr::copy_nonoverlapping(body.as_ptr().add(offset), data_out, count) };
            self.offset.store(offset + count, Ordering::SeqCst);
            *bytes_read = count as i32;
            1
        }
    }
}

pub(crate) fn repl_document_csp() -> &'static str {
    DOCUMENT_CSP
}

pub(crate) fn allow_repl_browse(
    ready: bool,
    is_main_frame: bool,
    url: &str,
    started: &AtomicBool,
) -> bool {
    ready && is_main_frame && url == DOCUMENT_URL && !started.swap(true, Ordering::SeqCst)
}

pub(crate) fn allow_repl_document_resource(ready: bool, is_navigation: bool, url: &str) -> bool {
    ready && is_navigation && url == DOCUMENT_URL
}

wrap_resource_request_handler! {
    struct ReplResources {
        // The request is the navigation to the document of the context.
        document: bool,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            if self.document {
                ReturnValue::CONTINUE
            } else {
                ReturnValue::CANCEL
            }
        }

        fn resource_handler(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _request: Option<&mut Request>) -> Option<ResourceHandler> {
            self.document.then(|| InternalPage::new(Arc::new(AtomicUsize::new(0))))
        }
    }
}

wrap_request_handler! {
    struct ReplRequests {
        context: String,
        ready: Arc<AtomicBool>,
        // The one navigation the host started has been let through.
        started: Arc<AtomicBool>,
    }

    impl RequestHandler {
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _user_gesture: i32,
            _is_redirect: i32,
        ) -> i32 {
            let url = request.map(|request| CefString::from(&request.url()).to_string()).unwrap_or_default();
            let main = frame.is_none_or(|frame| frame.is_main() != 0);
            let first = allow_repl_browse(self.ready.load(Ordering::SeqCst), main, &url, &self.started);
            (!first) as i32
        }

        fn on_open_urlfrom_tab(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _target_url: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: i32,
        ) -> i32 {
            1
        }

        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            is_navigation: i32,
            _is_download: i32,
            _request_initiator: Option<&CefString>,
            disable_default_handling: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            let url = request.map(|request| CefString::from(&request.url()).to_string()).unwrap_or_default();
            if let Some(disable_default_handling) = disable_default_handling {
                *disable_default_handling = 1;
            }
            Some(ReplResources::new(allow_repl_document_resource(
                self.ready.load(Ordering::SeqCst),
                is_navigation != 0,
                &url,
            )))
        }

        fn on_render_process_terminated(
            &self,
            browser: Option<&mut Browser>,
            _status: TerminationStatus,
            _error_code: i32,
            _error_string: Option<&CefString>,
        ) {
            // The renderer died (out of memory, a crash): every variable is
            // gone. The runtime is told and the browser is closed; the next
            // run makes a new context.
            config::host_log(&format!("repl context {}: renderer terminated", self.context));
            let id = browser.map(|browser| browser.identifier()).unwrap_or(0);
            lost(id);
        }
    }
}

wrap_life_span_handler! {
    struct ReplLifeSpan {
        context: String,
        request: RequestId,
        ready: Arc<AtomicBool>,
    }

    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: i32,
            _target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: i32,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut i32>,
        ) -> i32 {
            1
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            let Some(browser) = browser.cloned() else {
                return;
            };
            let id = browser.identifier();
            let expected = with(|state| {
                let context = state.contexts.get_mut(&self.context)?;
                if context.request != self.request || context.browser.is_some() || context.doomed {
                    return None;
                }
                context.request_context.take()
            });
            let Some(mut expected) = expected else {
                reject_browser(&self.context, self.request, &browser, CLOSED_BEFORE_READY.into());
                return;
            };
            let host = browser.host();
            // Check the context the browser is actually using before loading
            // the REPL document or attaching its DevTools observer.
            let isolation = host.as_ref().and_then(|host| host.request_context())
                .filter(|context| context.is_same(Some(&mut expected)) == 1)
                .ok_or_else(|| format!("{ISOLATION_INVARIANT_FAILED}: the hidden browser has no REPL request context"))
                .and_then(|context| set_dead_proxy(&context, "browser"));
            if let Err(error) = isolation {
                reject_browser(&self.context, self.request, &browser, error);
                return;
            }
            let Some(frame) = browser.main_frame() else {
                reject_browser(&self.context, self.request, &browser, "the hidden browser has no main frame".into());
                return;
            };
            let mut observer = rt_engine::RawObserver::new(id, self.context.clone());
            let Some(registration) = host.and_then(|host| host.add_dev_tools_message_observer(Some(&mut observer))) else {
                reject_browser(&self.context, self.request, &browser, "the hidden browser has no DevTools observer".into());
                return;
            };
            let registered = with(|state| {
                let Some(context) = state.contexts.get_mut(&self.context).filter(|context| {
                    context.request == self.request && context.browser.is_none() && !context.doomed
                }) else {
                    return false;
                };
                context.browser = Some(browser.clone());
                context.registration = Some(registration);
                state.by_browser.insert(id, self.context.clone());
                true
            });
            if !registered {
                reject_browser(&self.context, self.request, &browser, CLOSED_BEFORE_READY.into());
                return;
            }
            config::host_log(&format!("repl context {} created id={id}", self.context));
            self.ready.store(true, Ordering::SeqCst);
            frame.load_url(Some(&CefString::from(DOCUMENT_URL)));
        }

        fn do_close(&self, browser: Option<&mut Browser>) -> i32 {
            let id = browser.map(|browser| browser.identifier()).unwrap_or(0);
            // A close the host did not ask for is `window.close()` of the
            // model's code.
            (!with(|state| state.closing.contains(&id))) as i32
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            let Some(id) = browser.map(|browser| browser.identifier()) else {
                return;
            };
            let (context, asked, quit) = with(|state| {
                let asked = state.closing.remove(&id);
                state.by_browser.remove(&id);
                // A new context of the same key may exist already: only the
                // one this browser belongs to is taken.
                let current = state.contexts.get(&self.context).is_some_and(|context| {
                    context.browser.as_ref().is_some_and(|browser| browser.identifier() == id)
                });
                let context = if current { state.contexts.remove(&self.context) } else { state.dying.remove(&id) };
                (context, asked, state.quitting && state.closing.is_empty() && state.contexts.is_empty())
            });
            rt_engine::fail_pending(id);
            if let Some(context) = context {
                let parent = context.parent;
                let waiting = context.waiting;
                // Releases the observer registration and the browser.
                drop(context);
                win::destroy(parent);
                if let Some(request) = waiting {
                    reply(request, Err(CLOSED_BEFORE_READY.into()));
                }
                if !asked {
                    rt_engine::emit(EngineEvent::ContextGone { context: self.context.clone() });
                }
            }
            config::host_log(&format!("repl context {} closed id={id}", self.context));
            if quit {
                quit_message_loop();
            }
        }
    }
}

wrap_focus_handler! {
    struct ReplFocus;

    impl FocusHandler {
        // Without this the focus of the UI thread goes to the hidden window.
        fn on_set_focus(&self, _browser: Option<&mut Browser>, _source: FocusSource) -> i32 {
            1
        }
    }
}

wrap_jsdialog_handler! {
    struct ReplDialogs;

    impl JsdialogHandler {
        // alert / confirm / prompt of the model's code never become a window.
        fn on_jsdialog(
            &self,
            _browser: Option<&mut Browser>,
            _origin_url: Option<&CefString>,
            _dialog_type: JsdialogType,
            _message_text: Option<&CefString>,
            _default_prompt_text: Option<&CefString>,
            _callback: Option<&mut JsdialogCallback>,
            suppress_message: Option<&mut i32>,
        ) -> i32 {
            if let Some(suppress_message) = suppress_message {
                *suppress_message = 1;
            }
            0
        }

        // The document never leaves: "stay" without asking anybody.
        fn on_before_unload_dialog(
            &self,
            _browser: Option<&mut Browser>,
            _message_text: Option<&CefString>,
            _is_reload: i32,
            callback: Option<&mut JsdialogCallback>,
        ) -> i32 {
            if let Some(callback) = callback {
                callback.cont(0, None);
            }
            1
        }
    }
}

wrap_load_handler! {
    struct ReplLoad {
        context: String,
    }

    impl LoadHandler {
        fn on_load_end(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, _http_status_code: i32) {
            let Some(frame) = frame else {
                return;
            };
            if frame.is_main() == 0 || CefString::from(&frame.url()).to_string() != DOCUMENT_URL {
                return;
            }
            let id = browser.map(|browser| browser.identifier()).unwrap_or(0);
            let waiting = with(|state| {
                let context = state.contexts.get_mut(&self.context)?;
                if context.browser.as_ref().map(|browser| browser.identifier()) != Some(id) {
                    return None;
                }
                context.loaded = true;
                context.waiting.take()
            });
            if let Some(request) = waiting {
                reply(request, Ok(()));
            }
        }

        fn on_load_error(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _error_code: Errorcode,
            _error_text: Option<&CefString>,
            failed_url: Option<&CefString>,
        ) {
            // Only the document of the context matters; everything else is
            // cancelled on purpose.
            let main = frame.is_none_or(|frame| frame.is_main() != 0);
            if !main || failed_url.map(CefString::to_string).as_deref() != Some(DOCUMENT_URL) {
                return;
            }
            let id = browser.map(|browser| browser.identifier()).unwrap_or(0);
            let unloaded = with(|state| {
                state.contexts.get(&self.context).is_some_and(|context| {
                    !context.loaded && context.browser.as_ref().map(|browser| browser.identifier()) == Some(id)
                })
            });
            if unloaded {
                config::host_log(&format!("repl context {}: the document did not load", self.context));
                close(&self.context);
            }
        }
    }
}

wrap_client! {
    struct ReplClient {
        context: String,
        request: RequestId,
        ready: Arc<AtomicBool>,
        started: Arc<AtomicBool>,
    }

    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(ReplLifeSpan::new(self.context.clone(), self.request, self.ready.clone()))
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(ReplRequests::new(self.context.clone(), self.ready.clone(), self.started.clone()))
        }

        fn focus_handler(&self) -> Option<FocusHandler> {
            Some(ReplFocus::new())
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(ReplLoad::new(self.context.clone()))
        }

        fn jsdialog_handler(&self) -> Option<JsdialogHandler> {
            Some(ReplDialogs::new())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum IsolationPrefValue {
    Bool(bool),
    Str(String),
    Dict(BTreeMap<String, String>),
}

struct IsolationPrefSpec {
    name: &'static str,
    /// Mandatory on every CEF version (`true`), or enforced whenever the
    /// underlying Chromium build registers the legacy preference (`false`).
    required: bool,
    expected: IsolationPrefValue,
}

fn isolation_pref_specs() -> [IsolationPrefSpec; 4] {
    let proxy = BTreeMap::from([
        (String::from("mode"), String::from("fixed_servers")),
        (String::from("server"), String::from("127.0.0.1:1")),
        (String::from("bypass_list"), String::from("<-loopback>")),
    ]);
    [
        IsolationPrefSpec {
            name: "proxy",
            required: true,
            expected: IsolationPrefValue::Dict(proxy),
        },
        IsolationPrefSpec {
            name: "webrtc.ip_handling_policy",
            required: true,
            expected: IsolationPrefValue::Str(String::from("disable_non_proxied_udp")),
        },
        IsolationPrefSpec {
            name: "webrtc.multiple_routes_enabled",
            required: false,
            expected: IsolationPrefValue::Bool(false),
        },
        IsolationPrefSpec {
            name: "webrtc.nonproxied_udp_enabled",
            required: false,
            expected: IsolationPrefValue::Bool(false),
        },
    ]
}

struct SetPrefOutcome {
    ok: bool,
    error: String,
}

trait PreferenceBackend {
    fn has_preference(&self, name: &str) -> bool;
    fn set_preference(&mut self, name: &str, value: &IsolationPrefValue) -> Result<SetPrefOutcome, String>;
    fn get_preference(&self, name: &str) -> Option<IsolationPrefValue>;
}

struct CefPreferenceBackend<'a>(&'a RequestContext);

impl PreferenceBackend for CefPreferenceBackend<'_> {
    fn has_preference(&self, name: &str) -> bool {
        self.0.has_preference(Some(&CefString::from(name))) != 0
    }

    fn set_preference(&mut self, name: &str, value: &IsolationPrefValue) -> Result<SetPrefOutcome, String> {
        let mut cef_value = match value {
            IsolationPrefValue::Bool(flag) => {
                let out = value_create().ok_or_else(|| String::from("value_create returned None"))?;
                if out.set_bool(*flag as i32) != 1 {
                    return Err(String::from("set_bool failed"));
                }
                out
            }
            IsolationPrefValue::Str(text) => {
                let out = value_create().ok_or_else(|| String::from("value_create returned None"))?;
                if out.set_string(Some(&CefString::from(text.as_str()))) != 1 {
                    return Err(String::from("set_string failed"));
                }
                out
            }
            IsolationPrefValue::Dict(entries) => {
                let mut dictionary = dictionary_value_create()
                    .ok_or_else(|| String::from("dictionary_value_create returned None"))?;
                for (key, text) in entries {
                    if dictionary.set_string(
                        Some(&CefString::from(key.as_str())),
                        Some(&CefString::from(text.as_str())),
                    ) != 1
                    {
                        return Err(format!("dictionary.set_string({key}) failed"));
                    }
                }
                let out = value_create().ok_or_else(|| String::from("value_create returned None"))?;
                if out.set_dictionary(Some(&mut dictionary)) != 1 {
                    return Err(String::from("set_dictionary failed"));
                }
                out
            }
        };
        // A non-empty error slot: with an empty one the call is not made at
        // all in libcef's C API wrapper (see `app.rs`).
        let mut error = CefString::from("-");
        let ok = self
            .0
            .set_preference(Some(&CefString::from(name)), Some(&mut cef_value), Some(&mut error))
            == 1;
        let raw_error = error.to_string();
        let error_text = if raw_error == "-" {
            String::new()
        } else {
            raw_error
        };
        Ok(SetPrefOutcome {
            ok,
            error: error_text,
        })
    }

    fn get_preference(&self, name: &str) -> Option<IsolationPrefValue> {
        let value = self.0.preference(Some(&CefString::from(name)))?;
        let kind = value.get_type();
        if kind == ValueType::BOOL {
            return Some(IsolationPrefValue::Bool(value.bool() != 0));
        }
        if kind == ValueType::STRING {
            return Some(IsolationPrefValue::Str(CefString::from(&value.string()).to_string()));
        }
        if kind == ValueType::DICTIONARY {
            let dict = value.dictionary()?;
            let mut entries = BTreeMap::new();
            for key in ["mode", "server", "bypass_list"] {
                let cef_key = CefString::from(key);
                if dict.has_key(Some(&cef_key)) == 1 && dict.get_type(Some(&cef_key)) == ValueType::STRING {
                    entries.insert(
                        String::from(key),
                        CefString::from(&dict.string(Some(&cef_key))).to_string(),
                    );
                }
            }
            if dict.size() != entries.len() {
                entries.insert(String::from("__unexpected_entries__"), dict.size().to_string());
            }
            return Some(IsolationPrefValue::Dict(entries));
        }
        None
    }
}

fn enforce_isolation_preferences(backend: &mut dyn PreferenceBackend, phase: &str) -> Result<(), String> {
    for spec in isolation_pref_specs() {
        #[cfg(debug_assertions)]
        let forced_fault = std::env::var("NARU_TEST_REPL_PREFERENCE_FAILURE").as_deref()
            == Ok(&format!("{phase}.{}", spec.name));
        #[cfg(not(debug_assertions))]
        let forced_fault = false;

        if !spec.required && !forced_fault && !backend.has_preference(spec.name) {
            continue;
        }
        let write_target = if forced_fault {
            "naru.test.unregistered_preference"
        } else {
            spec.name
        };
        let outcome = backend.set_preference(write_target, &spec.expected).map_err(|reason| {
            format!(
                "{ISOLATION_INVARIANT_FAILED}: REPL {phase}: could not construct preference {} ({reason})",
                spec.name
            )
        })?;
        if !outcome.ok || !outcome.error.is_empty() {
            let detail = if outcome.error.is_empty() {
                String::from("SetPreference returned false")
            } else {
                outcome.error
            };
            return Err(format!(
                "{ISOLATION_INVARIANT_FAILED}: REPL {phase}: could not set preference {} ({detail})",
                spec.name
            ));
        }
        let actual = backend.get_preference(spec.name);
        if actual.as_ref() != Some(&spec.expected) {
            return Err(format!(
                "{ISOLATION_INVARIANT_FAILED}: REPL {phase}: preference {} read-back mismatch (expected {:?}, got {:?})",
                spec.name, spec.expected, actual
            ));
        }
    }
    Ok(())
}

/// Preferences of the request context of a hidden browser: every connection
/// goes to a proxy that does not exist (loopback included), WebRTC is bound to
/// that dead proxy, and every written preference is verified via GetPreference
/// read-back before any browser is created or navigated.
fn set_dead_proxy(context: &RequestContext, phase: &str) -> Result<(), String> {
    let mut backend = CefPreferenceBackend(context);
    enforce_isolation_preferences(&mut backend, phase)
}

// ---------------------------------------------------------------- create / close

trait ReplPlatform<C> {
    fn enforce_isolation(&mut self, context: &mut C, phase: &str) -> Result<(), String>;
    fn create_parent(&mut self) -> isize;
    fn destroy_parent(&mut self, window: isize);
    fn store_context(&mut self, pending: &mut Context, context: &C);
    fn create_browser(&mut self, key: &str, request: RequestId, parent: isize, context: &mut C) -> bool;
    fn log(&mut self, message: &str);
    fn emit(&mut self, event: EngineEvent);
}

struct CefPlatform;

impl ReplPlatform<RequestContext> for CefPlatform {
    fn enforce_isolation(&mut self, context: &mut RequestContext, phase: &str) -> Result<(), String> {
        set_dead_proxy(context, phase)
    }

    fn create_parent(&mut self) -> isize {
        win::create_parent()
    }

    fn destroy_parent(&mut self, window: isize) {
        win::destroy(window);
    }

    fn store_context(&mut self, pending: &mut Context, context: &RequestContext) {
        pending.request_context = Some(context.clone());
    }

    fn create_browser(&mut self, key: &str, request: RequestId, parent: isize, context: &mut RequestContext) -> bool {
        let window_info = WindowInfo {
            runtime_style: RuntimeStyle::ALLOY,
            style: win::WS_CHILD | win::WS_CLIPCHILDREN | win::WS_CLIPSIBLINGS | win::WS_VISIBLE,
            // CEF shows the widget of the browser without activating it.
            ex_style: win::WS_EX_NOACTIVATE,
            parent_window: sys::HWND(parent as *mut _),
            bounds: Rect { x: 0, y: 0, width: 800, height: 600 },
            ..Default::default()
        };
        let settings = BrowserSettings {
            // `window.close()` is not stopped by this; `DoClose` stops it.
            javascript_close_windows: cef::State::DISABLED,
            javascript_access_clipboard: cef::State::DISABLED,
            javascript_dom_paste: cef::State::DISABLED,
            ..Default::default()
        };
        let mut client = ReplClient::new(
            key.to_string(),
            request,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        browser_host_create_browser(
            Some(&window_info),
            Some(&mut client),
            None, // Load the document only after the browser's preference check.
            Some(&settings),
            None,
            Some(context),
        ) == 1
    }

    fn log(&mut self, message: &str) {
        config::host_log(message);
    }

    fn emit(&mut self, event: EngineEvent) {
        rt_engine::emit(event);
    }
}

wrap_request_context_handler! {
    struct ReplRequestContext {
        key: String,
        request: RequestId,
    }

    impl RequestContextHandler {
        fn on_request_context_initialized(&self, context: Option<&mut RequestContext>) {
            let Some(context) = context else {
                fail_uncreated(&self.key, self.request, "the request context of the REPL could not be initialized".into());
                return;
            };
            start_browser(&self.key, self.request, context);
        }
    }
}

/// Makes the hidden context `key`. The request is answered when the document
/// of the context has loaded, or with an error.
pub fn create(request: RequestId, key: String) {
    if with(|state| state.quitting) {
        reply(request, Err(String::from("the browser is closing")));
        return;
    }
    // A context of this key that is still there is closed first.
    close(&key);
    if with(|state| state.contexts.contains_key(&key)) {
        reply(request, Err(String::from("a REPL context of this session is still being made")));
        return;
    }
    with(|state| {
        state.contexts.insert(key.clone(), Context {
            request, request_context: None, browser: None, registration: None, parent: 0,
            waiting: Some(request), loaded: false, doomed: false,
            #[cfg(test)]
            drop_token: None,
        });
    });
    // CEF can return a request context before its preferences are available.
    // The initialization callback sets both before asking CEF for a browser.
    let mut handler = ReplRequestContext::new(key.clone(), request);
    let context = request_context_create_context(Some(&RequestContextSettings::default()), Some(&mut handler));
    let Some(context) = context else {
        fail_uncreated(&key, request, "the request context of the REPL could not be made".into());
        return;
    };
    with(|state| {
        if let Some(pending) = state.contexts.get_mut(&key).filter(|pending| pending.request == request && pending.parent == 0) {
            pending.request_context = Some(context);
        }
    });
    ui_thread::post_delayed(CREATE_TIMEOUT_MS, move || {
        let late = with(|state| state.contexts.get(&key).is_some_and(|context| context.waiting == Some(request)));
        if late {
            config::host_log(&format!("repl context {key}: not ready in time"));
            close_context(&key, "the REPL context was not ready in time");
        }
    });
}

fn start_browser(key: &str, request: RequestId, context: &mut RequestContext) {
    let mut platform = CefPlatform;
    start_browser_with(&mut platform, key, request, context);
}

fn start_browser_with<C, P: ReplPlatform<C>>(
    platform: &mut P,
    key: &str,
    request: RequestId,
    context: &mut C,
) {
    if !with(|state| {
        state
            .contexts
            .get(key)
            .is_some_and(|pending| pending.request == request && pending.parent == 0 && !pending.doomed)
    }) {
        // The runtime may have closed or replaced this context while it initialized.
        return;
    }
    if let Err(error) = platform.enforce_isolation(context, "context") {
        fail_uncreated_with(platform, key, request, error);
        return;
    }
    let parent = platform.create_parent();
    if parent == 0 {
        fail_uncreated_with(platform, key, request, "the hidden window could not be made".into());
        return;
    }
    with(|state| {
        if let Some(pending) = state.contexts.get_mut(key) {
            pending.parent = parent;
            platform.store_context(pending, context);
        }
    });
    if !platform.create_browser(key, request, parent, context) {
        fail_uncreated_with(platform, key, request, "the hidden browser was not created".into());
    }
}

fn fail_uncreated(key: &str, request: RequestId, error: String) {
    let mut platform = CefPlatform;
    fail_uncreated_with(&mut platform, key, request, error);
}

fn fail_uncreated_with<C, P: ReplPlatform<C>>(
    platform: &mut P,
    key: &str,
    request: RequestId,
    error: String,
) {
    let context = with(|state| {
        let context = state.contexts.get(key)?;
        (context.request == request && context.browser.is_none())
            .then(|| state.contexts.remove(key))
            .flatten()
    });
    if let Some(mut context) = context {
        let parent = context.parent;
        let waiting = context.waiting.take();
        // Dispose the unisolated RequestContext immediately before emitting Reply.
        drop(context.request_context.take());
        #[cfg(test)]
        drop(context.drop_token.take());
        drop(context);
        platform.destroy_parent(parent);
        platform.log(&format!("repl context {key}: {error}"));
        if let Some(request) = waiting {
            platform.emit(EngineEvent::Reply {
                id: request,
                result: Err(EngineError::new(error)),
            });
        }
    }
}

/// Close a browser that was never published in the context or browser lookup.
fn reject_browser(key: &str, request: RequestId, browser: &Browser, error: String) {
    let id = browser.identifier();
    let waiting = with(|state| {
        let context = state.contexts.get(key)?;
        if context.request != request || context.browser.is_some() {
            return None;
        }
        let mut context = state.contexts.remove(key)?;
        let waiting = context.waiting.take();
        state.dying.insert(id, context);
        waiting
    });
    config::host_log(&format!("repl context {key}: {error}"));
    if let Some(request) = waiting {
        reply(request, Err(error));
    }
    close_browser(browser);
}

fn close_browser(browser: &Browser) {
    let id = browser.identifier();
    with(|state| state.closing.insert(id));
    if let Some(host) = browser.host() {
        host.close_browser(1);
    } else {
        // If the host is unavailable, tear down the parenting window directly.
        // Remove its handle first so a synchronous OnBeforeClose cannot destroy it twice.
        let parent = with(|state| state.dying.get_mut(&id).map(|context| std::mem::take(&mut context.parent)).unwrap_or(0));
        win::destroy(parent);
    }
}

/// Closes the context `key`, when there is one. Nothing is reported for it
/// but the failure of a request that still waited for its document.
pub fn close(key: &str) {
    close_context(key, CLOSED_BEFORE_READY);
}

fn close_context(key: &str, error: &str) {
    let closing = with(|state| {
        let context = state.contexts.get_mut(key)?;
        let waiting = context.waiting.take();
        if let Some(browser) = context.browser.clone() {
            let context = state.contexts.remove(key)?;
            state.dying.insert(browser.identifier(), context);
            return Some((waiting, Some(browser), None));
        }
        if context.parent != 0 {
            // Its browser does not exist yet: closed as soon as it does.
            context.doomed = true;
            return Some((waiting, None, None));
        }
        Some((waiting, None, state.contexts.remove(key)))
    });
    if let Some((waiting, browser, uninitialized)) = closing {
        drop(uninitialized);
        if let Some(request) = waiting {
            reply(request, Err(error.into()));
        }
        if let Some(browser) = browser {
            close_browser(&browser);
        }
    }
}

/// The renderer of a context died.
fn lost(id: i32) {
    let key = with(|state| {
        let key = state.by_browser.get(&id)?.clone();
        let current = state.contexts.get(&key)?.browser.as_ref().is_some_and(|browser| browser.identifier() == id);
        current.then_some(key)
    });
    if let Some(key) = key {
        // Told now; the close that follows is the host's own.
        rt_engine::emit(EngineEvent::ContextGone { context: key.clone() });
        close(&key);
    }
}

/// Called when the last tab closed. True: hidden contexts are being closed
/// and the message loop is left once the last of them is gone.
pub fn close_all_then_quit() -> bool {
    let keys: Vec<String> = with(|state| {
        state.quitting = true;
        state.contexts.keys().cloned().collect()
    });
    for key in &keys {
        // A run that still waits for the context ends now.
        rt_engine::emit(EngineEvent::ContextGone { context: key.clone() });
        close(key);
    }
    // Browsers that exist, or are about to, still have to go.
    let open = with(|state| state.closing.len() + state.contexts.len());
    if open == 0 {
        return false;
    }
    config::host_log(&format!("closing {open} repl context(s) before quitting"));
    // A context that does not report its closing must not keep the
    // application alive.
    ui_thread::post_delayed(QUIT_TIMEOUT_MS, || {
        let left = with(|state| state.closing.len() + state.contexts.len());
        if left > 0 {
            config::host_log(&format!("{left} repl context(s) did not close in time; quitting"));
            quit_message_loop();
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug)]
    enum Fault {
        ConstructError(&'static str),
        SetReturnsFalse(&'static str),
        SetReturnsTrueWithNonEmptyError(&'static str),
        ReadBackMissing,
        ReadBackOverride(IsolationPrefValue),
    }

    struct MockPreferenceContext {
        registered: HashSet<String>,
        values: HashMap<String, IsolationPrefValue>,
        faults: HashMap<String, Fault>,
    }

    impl MockPreferenceContext {
        fn all_four_registered() -> Self {
            Self {
                registered: [
                    "proxy",
                    "webrtc.ip_handling_policy",
                    "webrtc.multiple_routes_enabled",
                    "webrtc.nonproxied_udp_enabled",
                ]
                .into_iter()
                .map(String::from)
                .collect(),
                values: HashMap::new(),
                faults: HashMap::new(),
            }
        }

        fn chromium156_registered() -> Self {
            Self {
                registered: ["proxy", "webrtc.ip_handling_policy"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
                values: HashMap::new(),
                faults: HashMap::new(),
            }
        }

        fn with_fault(mut self, pref: &str, fault: Fault) -> Self {
            self.faults.insert(String::from(pref), fault);
            self
        }
    }

    impl PreferenceBackend for MockPreferenceContext {
        fn has_preference(&self, name: &str) -> bool {
            self.registered.contains(name)
        }

        fn set_preference(&mut self, name: &str, value: &IsolationPrefValue) -> Result<SetPrefOutcome, String> {
            if !self.registered.contains(name) {
                return Ok(SetPrefOutcome {
                    ok: false,
                    error: String::from("Trying to modify an unregistered preference"),
                });
            }
            match self.faults.get(name).cloned() {
                Some(Fault::ConstructError(reason)) => Err(String::from(reason)),
                Some(Fault::SetReturnsFalse(err)) => Ok(SetPrefOutcome {
                    ok: false,
                    error: String::from(err),
                }),
                Some(Fault::SetReturnsTrueWithNonEmptyError(err)) => {
                    self.values.insert(String::from(name), value.clone());
                    Ok(SetPrefOutcome {
                        ok: true,
                        error: String::from(err),
                    })
                }
                Some(Fault::ReadBackMissing) => {
                    self.values.remove(name);
                    Ok(SetPrefOutcome {
                        ok: true,
                        error: String::new(),
                    })
                }
                Some(Fault::ReadBackOverride(wrong)) => {
                    self.values.insert(String::from(name), wrong);
                    Ok(SetPrefOutcome {
                        ok: true,
                        error: String::new(),
                    })
                }
                None => {
                    self.values.insert(String::from(name), value.clone());
                    Ok(SetPrefOutcome {
                        ok: true,
                        error: String::new(),
                    })
                }
            }
        }

        fn get_preference(&self, name: &str) -> Option<IsolationPrefValue> {
            self.values.get(name).cloned()
        }
    }

    struct MockPlatform {
        create_parent_calls: usize,
        destroyed_parents: Vec<isize>,
        create_browser_calls: usize,
        logs: Vec<String>,
        events: Vec<EngineEvent>,
    }

    impl MockPlatform {
        fn new() -> Self {
            Self {
                create_parent_calls: 0,
                destroyed_parents: Vec::new(),
                create_browser_calls: 0,
                logs: Vec::new(),
                events: Vec::new(),
            }
        }
    }

    impl ReplPlatform<MockPreferenceContext> for MockPlatform {
        fn enforce_isolation(&mut self, context: &mut MockPreferenceContext, phase: &str) -> Result<(), String> {
            enforce_isolation_preferences(context, phase)
        }

        fn create_parent(&mut self) -> isize {
            self.create_parent_calls += 1;
            0x7777
        }

        fn destroy_parent(&mut self, window: isize) {
            if window != 0 {
                self.destroyed_parents.push(window);
            }
        }

        fn store_context(&mut self, _pending: &mut Context, _context: &MockPreferenceContext) {}

        fn create_browser(
            &mut self,
            _key: &str,
            _request: RequestId,
            _parent: isize,
            _context: &mut MockPreferenceContext,
        ) -> bool {
            self.create_browser_calls += 1;
            true
        }

        fn log(&mut self, message: &str) {
            self.logs.push(String::from(message));
        }

        fn emit(&mut self, event: EngineEvent) {
            self.events.push(event);
        }
    }

    fn run_start_attempt(key: &str, request: RequestId, mut ctx: MockPreferenceContext) -> (MockPlatform, usize, bool) {
        with(|state| *state = State::default());
        let drop_token = Arc::new(());
        with(|state| {
            state.contexts.insert(
                String::from(key),
                Context {
                    request,
                    request_context: None,
                    browser: None,
                    registration: None,
                    parent: 0,
                    waiting: Some(request),
                    loaded: false,
                    doomed: false,
                    drop_token: Some(Arc::clone(&drop_token)),
                },
            );
        });
        let mut platform = MockPlatform::new();
        start_browser_with(&mut platform, key, request, &mut ctx);
        let remaining_strong = Arc::strong_count(&drop_token);
        let in_table = with(|state| state.contexts.contains_key(key));
        with(|state| *state = State::default());
        (platform, remaining_strong, in_table)
    }

    fn assert_fail_closed(
        key: &str,
        request: RequestId,
        ctx: MockPreferenceContext,
        expected_fragment: &str,
    ) {
        let (platform, remaining_strong, in_table) = run_start_attempt(key, request, ctx);
        assert_eq!(platform.create_browser_calls, 0, "CreateBrowser must never be called on isolation failure");
        assert_eq!(platform.create_parent_calls, 0, "hidden HWND must not be created on isolation failure");
        assert!(!in_table, "failed REPL context must be immediately purged from State");
        assert_eq!(remaining_strong, 1, "unisolated context resource must be disposed immediately");
        assert_eq!(platform.events.len(), 1, "must emit exactly one Reply error");
        match &platform.events[0] {
            EngineEvent::Reply {
                id,
                result: Err(EngineError { code: 0, message }),
            } => {
                assert_eq!(*id, request);
                assert!(
                    message.starts_with(ISOLATION_INVARIANT_FAILED),
                    "expected prefix {ISOLATION_INVARIANT_FAILED:?}, got {message:?}"
                );
                assert!(
                    message.contains(expected_fragment),
                    "expected fragment {expected_fragment:?}, got {message:?}"
                );
            }
            other => panic!("expected EngineError reply, got {other:?}"),
        }
    }

    #[test]
    fn happy_path_sets_and_reads_back_all_supported_isolation_preferences() {
        for ctx in [
            MockPreferenceContext::all_four_registered(),
            MockPreferenceContext::chromium156_registered(),
        ] {
            let (platform, remaining_strong, in_table) = run_start_attempt("sess-ok", 42, ctx);
            assert_eq!(platform.create_parent_calls, 1);
            assert_eq!(platform.create_browser_calls, 1);
            assert!(in_table);
            assert_eq!(remaining_strong, 2);
            assert!(platform.events.is_empty());
        }
    }

    #[test]
    fn set_preference_returning_false_fails_closed_with_zero_browser_creations() {
        for pref in [
            "proxy",
            "webrtc.ip_handling_policy",
            "webrtc.multiple_routes_enabled",
            "webrtc.nonproxied_udp_enabled",
        ] {
            let ctx = MockPreferenceContext::all_four_registered()
                .with_fault(pref, Fault::SetReturnsFalse("policy locked"));
            assert_fail_closed(
                "sess-false",
                101,
                ctx,
                &format!("REPL context: could not set preference {pref}"),
            );
        }
    }

    #[test]
    fn set_preference_with_non_empty_error_string_fails_closed_even_if_return_is_true() {
        for pref in [
            "proxy",
            "webrtc.ip_handling_policy",
            "webrtc.multiple_routes_enabled",
            "webrtc.nonproxied_udp_enabled",
        ] {
            let ctx = MockPreferenceContext::all_four_registered()
                .with_fault(pref, Fault::SetReturnsTrueWithNonEmptyError("partial failure"));
            assert_fail_closed(
                "sess-err-str",
                102,
                ctx,
                &format!("REPL context: could not set preference {pref} (partial failure)"),
            );
        }
    }

    #[test]
    fn read_back_mismatch_or_missing_value_fails_closed_with_zero_browser_creations() {
        // Missing read-back for each preference.
        for pref in [
            "proxy",
            "webrtc.ip_handling_policy",
            "webrtc.multiple_routes_enabled",
            "webrtc.nonproxied_udp_enabled",
        ] {
            let ctx = MockPreferenceContext::all_four_registered().with_fault(pref, Fault::ReadBackMissing);
            assert_fail_closed(
                "sess-missing",
                201,
                ctx,
                &format!("REPL context: preference {pref} read-back mismatch"),
            );
        }

        // Wrong proxy mode / wrong server / missing loopback block / extra unexpected key.
        for mutated_proxy in [
            BTreeMap::from([
                (String::from("mode"), String::from("system")),
                (String::from("server"), String::from("127.0.0.1:1")),
                (String::from("bypass_list"), String::from("<-loopback>")),
            ]),
            BTreeMap::from([
                (String::from("mode"), String::from("fixed_servers")),
                (String::from("server"), String::from("127.0.0.1:8080")),
                (String::from("bypass_list"), String::from("<-loopback>")),
            ]),
            BTreeMap::from([
                (String::from("mode"), String::from("fixed_servers")),
                (String::from("server"), String::from("127.0.0.1:1")),
                (String::from("bypass_list"), String::new()),
            ]),
            BTreeMap::from([
                (String::from("mode"), String::from("fixed_servers")),
                (String::from("server"), String::from("127.0.0.1:1")),
                (String::from("bypass_list"), String::from("<-loopback>")),
                (String::from("__unexpected_entries__"), String::from("4")),
            ]),
        ] {
            let ctx = MockPreferenceContext::all_four_registered()
                .with_fault("proxy", Fault::ReadBackOverride(IsolationPrefValue::Dict(mutated_proxy)));
            assert_fail_closed("sess-proxy-mismatch", 202, ctx, "preference proxy read-back mismatch");
        }

        // Wrong WebRTC policy or boolean flags.
        let wrong_policy = MockPreferenceContext::all_four_registered().with_fault(
            "webrtc.ip_handling_policy",
            Fault::ReadBackOverride(IsolationPrefValue::Str(String::from("default"))),
        );
        assert_fail_closed(
            "sess-webrtc-policy",
            203,
            wrong_policy,
            "preference webrtc.ip_handling_policy read-back mismatch",
        );

        for bool_pref in ["webrtc.multiple_routes_enabled", "webrtc.nonproxied_udp_enabled"] {
            let wrong_bool = MockPreferenceContext::all_four_registered()
                .with_fault(bool_pref, Fault::ReadBackOverride(IsolationPrefValue::Bool(true)));
            assert_fail_closed(
                "sess-webrtc-bool",
                204,
                wrong_bool,
                &format!("preference {bool_pref} read-back mismatch"),
            );
        }
    }

    #[test]
    fn mandatory_preferences_cannot_be_skipped_when_unregistered_or_unconstructible() {
        for mandatory in ["proxy", "webrtc.ip_handling_policy"] {
            let mut missing_mandatory = MockPreferenceContext::chromium156_registered();
            missing_mandatory.registered.remove(mandatory);
            assert_fail_closed(
                "sess-unreg-mandatory",
                301,
                missing_mandatory,
                &format!("REPL context: could not set preference {mandatory}"),
            );

            let construct_err = MockPreferenceContext::all_four_registered()
                .with_fault(mandatory, Fault::ConstructError("allocation failure"));
            assert_fail_closed(
                "sess-construct-err",
                302,
                construct_err,
                &format!("REPL context: could not construct preference {mandatory}"),
            );
        }
    }

    #[test]
    fn repl_document_csp_enforces_strict_isolation_and_no_wildcards() {
        let csp = repl_document_csp();

        for directive in [
            "sandbox",
            "default-src 'none'",
            "connect-src 'none'",
            "img-src 'none'",
            "media-src 'none'",
            "frame-src 'none'",
            "child-src 'none'",
            "worker-src 'none'",
            "object-src 'none'",
            "form-action 'none'",
            "base-uri 'none'",
        ] {
            assert!(
                csp.contains(directive),
                "DOCUMENT_CSP must contain required directive: {directive}"
            );
        }

        // Verify absence of network wildcard schemes or open sources in network-bearing directives
        for part in csp.split(';') {
            let trimmed = part.trim();
            if trimmed.starts_with("connect-src")
                || trimmed.starts_with("default-src")
                || trimmed.starts_with("frame-src")
                || trimmed.starts_with("child-src")
                || trimmed.starts_with("worker-src")
                || trimmed.starts_with("object-src")
                || trimmed.starts_with("form-action")
                || trimmed.starts_with("base-uri")
            {
                for forbidden_token in ["http:", "https:", "ws:", "wss:", "ftp:", "*"] {
                    assert!(
                        !trimmed.contains(forbidden_token),
                        "Directive '{trimmed}' must not contain open network token '{forbidden_token}'"
                    );
                }
            }
        }
    }

    #[test]
    fn allow_repl_browse_enforces_single_ready_main_frame_document_navigation() {
        let started = AtomicBool::new(false);

        // 1. Unready (ready = false) with main frame and valid DOCUMENT_URL -> denied
        assert!(!allow_repl_browse(false, true, DOCUMENT_URL, &started));
        assert!(!started.load(Ordering::SeqCst), "Unready must not advance started state");

        // 2. Subframe (is_main_frame = false) with ready = true and DOCUMENT_URL -> denied
        assert!(!allow_repl_browse(true, false, DOCUMENT_URL, &started));
        assert!(!started.load(Ordering::SeqCst), "Subframe must not advance started state");

        // 3. External / loopback / ws / file / javascript URLs -> denied
        for evil_url in [
            "http://127.0.0.1:8080",
            "http://localhost:3000",
            "https://evil.example",
            "ws://127.0.0.1:9222",
            "wss://evil.example/socket",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "data:text/html,evil",
            "about:blank",
            "",
        ] {
            assert!(
                !allow_repl_browse(true, true, evil_url, &started),
                "URL {evil_url} must be denied by allow_repl_browse"
            );
            assert!(!started.load(Ordering::SeqCst), "Denied URL must not advance started state");
        }

        // 4. Initial valid navigation: ready = true, is_main_frame = true, DOCUMENT_URL -> allowed
        assert!(allow_repl_browse(true, true, DOCUMENT_URL, &started));
        assert!(started.load(Ordering::SeqCst), "Valid navigation must set started to true");

        // 5. Second navigation attempt (2nd time) -> denied
        assert!(
            !allow_repl_browse(true, true, DOCUMENT_URL, &started),
            "Second navigation must be rejected"
        );

        // 6. Any other navigation after started -> denied
        assert!(!allow_repl_browse(true, true, "https://evil.example", &started));
    }

    #[test]
    fn allow_repl_document_resource_permits_only_ready_document_navigation() {
        // 1. Ready + is_navigation + DOCUMENT_URL -> allowed
        assert!(allow_repl_document_resource(true, true, DOCUMENT_URL));

        // 2. Not ready (ready = false) -> denied
        assert!(!allow_repl_document_resource(false, true, DOCUMENT_URL));

        // 3. Non-navigation loads (subresources: fetch, XHR, Image, Worker, script, etc.) -> is_navigation = false -> denied
        assert!(!allow_repl_document_resource(true, false, DOCUMENT_URL));
        assert!(!allow_repl_document_resource(false, false, DOCUMENT_URL));

        // 4. External / subresource URLs with is_navigation = true or false -> all denied
        for forbidden_url in [
            "http://127.0.0.1:8080/api",
            "http://localhost:3000/eval",
            "https://evil.example/leak",
            "ws://127.0.0.1:9222/devtools",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "https://naru-repl.localhost/subresource.js",
            "https://naru-repl.localhost/favicon.ico",
            "https://naru-repl.localhost/api",
        ] {
            assert!(
                !allow_repl_document_resource(true, true, forbidden_url),
                "Navigation to {forbidden_url} must be denied"
            );
            assert!(
                !allow_repl_document_resource(true, false, forbidden_url),
                "Subresource load to {forbidden_url} must be denied"
            );
        }
    }
}
