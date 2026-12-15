use crate::{
    api, branding, config, frame, rt_engine, tabs,
    defaults::{self, PrefValue},
};
use cef::*;
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

/// How long the first window waits for the built-in extension to report in.
const SHELL_READY_TIMEOUT_MS: i64 = 5000;
/// How long after start a restored tab may replace the host's start tab.
const RESTORE_WINDOW: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------- App

wrap_app! {
    pub struct NaruApp;

    impl App {
        fn on_before_command_line_processing(
            &self,
            process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            // Empty process type = browser process.
            let is_browser = process_type.map(|t| t.to_string().is_empty()).unwrap_or(true);
            let Some(command_line) = command_line else {
                return;
            };
            if !is_browser {
                return;
            }
            let config = config::get();
            let switch_value = |name: &str| {
                CefString::from(&command_line.switch_value(Some(&CefString::from(name)))).to_string()
            };
            let set_switch = |name: &str, value: Option<&str>| {
                let name = CefString::from(name);
                command_line.remove_switch(Some(&name));
                match value {
                    Some(value) => command_line
                        .append_switch_with_value(Some(&name), Some(&CefString::from(value))),
                    None => command_line.append_switch(Some(&name)),
                }
            };

            // Never taken from the outside: sandbox opt-out and DevTools listeners.
            for name in defaults::REMOVED_SWITCHES {
                let name_string = CefString::from(*name);
                if command_line.has_switch(Some(&name_string)) == 1 {
                    command_line.remove_switch(Some(&name_string));
                    config::host_log(&format!("removed switch --{name}"));
                }
            }
            if let Some(port) = config.debug_port {
                set_switch("remote-debugging-port", Some(&port.to_string()));
                config::host_log(&format!("debug: DevTools on 127.0.0.1:{port}"));
            }

            // Built-in extension first, then user-registered MV3 extensions, then extra unpacked extensions (debug).
            let mut dirs = Vec::new();
            let shell_dir = config.shell_extension_dir.to_string_lossy().into_owned();
            if !shell_dir.contains(',') {
                dirs.push(shell_dir);
            } else {
                config::host_log("extension: shell_extension_dir contains comma and was rejected from --load-extension");
            }
            for dir in naru_browser::browser_extensions::enabled_extension_dirs(&config.profile_dir) {
                let s = dir.to_string_lossy().into_owned();
                if !s.contains(',') {
                    dirs.push(s);
                } else {
                    config::host_log("extension: skipped extension dir containing comma");
                }
            }
            for dir in &config.extra_extension_dirs {
                let s = dir.to_string_lossy().into_owned();
                if !s.contains(',') {
                    dirs.push(s);
                } else {
                    config::host_log("extension: skipped extra extension dir containing comma");
                }
            }
            set_switch("load-extension", Some(&dirs.join(",")));

            let mut auto_pip_disabled = false;
            match naru_browser::media_compat::load_prefs(&config.profile_dir) {
                Ok(media_prefs) => {
                    if !media_prefs.hardware_video_decode {
                        set_switch("disable-accelerated-video-decode", None);
                    }
                    if !media_prefs.auto_pip_enabled {
                        auto_pip_disabled = true;
                    }
                    let wv_status = naru_browser::media_compat::prepare_widevine_runtime_dir(
                        &config.profile_dir,
                        &media_prefs,
                    );
                    config::host_log(&format!("media: widevine={wv_status:?}"));
                }
                Err(err) => config::host_log(&format!("media: load_prefs failed: {err}")),
            }

            if config.raw_chromium {
                return;
            }
            for (name, value) in defaults::SWITCHES {
                set_switch(name, *value);
            }
            if let Ok(sleep_cfg) = naru_browser::tab_sleep::load_config(&config.profile_dir) {
                if sleep_cfg.ultra_eco_mode {
                    set_switch("renderer-process-limit", Some("4"));
                    set_switch("js-flags", Some("--optimize-for-size"));
                }
            }
            if !defaults::ENABLED_FEATURES.is_empty() {
                let mut enabled = switch_value("enable-features");
                for feature in defaults::ENABLED_FEATURES {
                    if !enabled.split(',').any(|item| item == *feature) {
                        if !enabled.is_empty() {
                            enabled.push(',');
                        }
                        enabled.push_str(feature);
                    }
                }
                set_switch("enable-features", Some(&enabled));
            }
            if !defaults::DISABLED_FEATURES.is_empty() || auto_pip_disabled {
                let mut features = switch_value("disable-features");
                for feature in defaults::DISABLED_FEATURES {
                    if !features.split(',').any(|item| item == *feature) {
                        if !features.is_empty() {
                            features.push(',');
                        }
                        features.push_str(feature);
                    }
                }
                if auto_pip_disabled {
                    for feature in [
                        "AutoPictureInPictureForVideoPlayback",
                        "AutoPictureInPictureVideoHeuristics",
                    ] {
                        if !features.split(',').any(|item| item == feature) {
                            if !features.is_empty() {
                                features.push(',');
                            }
                            features.push_str(feature);
                        }
                    }
                }
                set_switch("disable-features", Some(&features));
            }
        }

        fn resource_bundle_handler(&self) -> Option<ResourceBundleHandler> {
            // Sub-processes have no config; they always use the Naru strings.
            if config::try_get().is_some_and(|config| config.raw_chromium) {
                return None;
            }
            Some(branding::NaruResourceBundleHandler::new())
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(NaruBrowserProcessHandler::new())
        }

        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(crate::edit_guard::EditObserver::new())
        }
    }
}

fn pref_value(value: &PrefValue) -> Option<Value> {
    let out = value_create()?;
    match value {
        PrefValue::Bool(flag) => out.set_bool(*flag as i32),
        PrefValue::Int(number) => out.set_int(*number),
        PrefValue::Text(text) => out.set_string(Some(&CefString::from(text.as_str()))),
        PrefValue::Strings(items) => {
            let mut list = list_value_create()?;
            if !items.is_empty() && list.set_size(items.len()) == 0 { return None; }
            for (index, item) in items.iter().enumerate() {
                if list.set_string(index, Some(&CefString::from(*item))) == 0 { return None; }
            }
            out.set_list(Some(&mut list))
        }
    };
    Some(out)
}

// Chromium reads extension pins from its profile preference service after registration.
fn pin_new_profile_toolbar(context: &RequestContext) {
    let key = CefString::from("extensions.pinned_extensions");
    let pins = context.preference(Some(&key)).and_then(|value| value.list());
    if !pins.is_some_and(|list| list.size() == 0) { return; }
    let Some(mut value) = pref_value(&PrefValue::Strings(&[config::SHELL_EXTENSION_ID])) else { return; };
    let mut error = error_slot();
    if context.set_preference(Some(&key), Some(&mut value), Some(&mut error)) == 0 {
        config::host_log(&format!("toolbar: {}", error_text(&error)));
    }
}

/// A writable, non-null `CefString` for `error` out-parameters. With
/// `CefString::default()` the binding passes a null pointer, and libcef's C API
/// layer then returns false without calling SetPreference / SetDefaultPreference
/// at all. That was the "set_preference reports failure" problem of the PoC.
fn error_slot() -> CefString {
    CefString::from("-")
}

fn error_text(error: &CefString) -> String {
    let text = error.to_string();
    if text == "-" {
        String::new()
    } else {
        text
    }
}

struct StartState {
    restore_recheck_pending: bool,
    client: Option<Client>,
    request_context: Option<RequestContext>,
}

thread_local! {
    /// UI thread only: what the first window needs, until it has been created.
    static START: RefCell<Option<StartState>> = const { RefCell::new(None) };
    /// UI thread only: the client of every browser. It cannot live in the
    /// BrowserProcessHandler: CEF asks the app for that handler again and again
    /// and each answer is a new object, so a client stored in the one that saw
    /// OnContextInitialized is missing when a later one is asked for the default
    /// client. The tabs of a window Chromium opens itself (Ctrl+N,
    /// chrome.windows.create) then had no client and never reached the host.
    static CLIENT: RefCell<Option<Client>> = const { RefCell::new(None) };
    /// UI thread only: the request context that carries the API handler, when
    /// no window of the host holds it (Chromium restored the tabs itself and
    /// the first window was skipped). Requests that belong to no browser (the
    /// service worker of the built-in extension, its side panel) reach the
    /// API only while this object is alive; without it they were refused as
    /// requests of an unknown origin.
    static API_CONTEXT: RefCell<Option<RequestContext>> = const { RefCell::new(None) };
}

/// Drops the client reference and the kept request context before CEF shuts
/// down. UI thread.
pub fn release_client() {
    crate::startup::release();
    frame::release_all();
    CLIENT.with(|client| client.borrow_mut().take());
    API_CONTEXT.with(|context| context.borrow_mut().take());
}

static SHELL_READY: AtomicBool = AtomicBool::new(false);
static SHELL_GATE_OPEN: AtomicBool = AtomicBool::new(false);
/// The last tab has closed and the application is on its way out. Hidden
/// REPL contexts take a moment to close before the message loop is left; a
/// first-window task that fires in that moment must not open a window again.
static QUITTING: AtomicBool = AtomicBool::new(false);

pub(crate) fn is_shell_extension_ready() -> bool {
    SHELL_GATE_OPEN.load(Ordering::SeqCst)
}

fn open_shell_extension_gate() {
    if !SHELL_GATE_OPEN.swap(true, Ordering::SeqCst) {
        let _ = crate::ui_thread::post(crate::frame::on_shell_extension_ready);
    }
}

/// Called (any thread) when the built-in extension made a request to the host
/// API: the extension is installed, enabled and its service worker runs.
pub fn notify_shell_ready() {
    open_shell_extension_gate();
    if SHELL_READY.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut task = OpenFirstWindow::new("shell ready");
    post_task(ThreadId::UI, Some(&mut task));
}

/// Reason of the second look at the windows after a crash restore.
const RESTORE_RECHECK: &str = "recheck after crash restore";
const RESTORE_RECHECK_MS: i64 = 3000;

thread_local! {
    /// The tab list of the client, for the first-window decision (UI thread).
    static TABS: RefCell<Option<SharedTabs>> = const { RefCell::new(None) };
}

fn open_first_window(reason: &str) {
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    if QUITTING.load(Ordering::SeqCst) {
        config::host_log(&format!("first window skipped ({reason}): the application is closing"));
        return;
    }
    let Some(mut state) = START.with(|start| start.borrow_mut().take()) else {
        return;
    };
    if state.restore_recheck_pending && reason != RESTORE_RECHECK {
        START.with(|start| *start.borrow_mut() = Some(state));
        return;
    }
    // After a crash Chromium restores the previous session into windows of its
    // own before the host gets here; a further window would only add a stray
    // start tab next to the user's pages.
    let existing = TABS.with(|tabs| {
        tabs.borrow().as_ref().map_or(0, |tabs| {
            let mut tabs = tabs.lock().unwrap_or_else(|e| e.into_inner());
            if tabs.browsers.is_empty() {
                tabs.host_window_requested = true;
            }
            tabs.browsers.len()
        })
    });
    let config = config::get();
    if existing > 0 && reason != RESTORE_RECHECK {
        // Crash recovery can also open a tab and close it again; look once
        // more and open the window if nothing is left by then.
        config::host_log(&format!(
            "first window deferred ({reason}): Chromium already opened {existing} tab(s)"
        ));
        TABS.with(|tabs| {
            if let Some(tabs) = tabs.borrow().as_ref() {
                tabs.lock().unwrap_or_else(|e| e.into_inner()).host_window_requested = false;
            }
        });
        state.restore_recheck_pending = true;
        START.with(|start| *start.borrow_mut() = Some(state));
        let mut task = OpenFirstWindow::new(RESTORE_RECHECK);
        post_delayed_task(ThreadId::UI, Some(&mut task), RESTORE_RECHECK_MS);
        return;
    }
    if existing > 0 {
        // A page asked for with --url or --app is never swallowed by the restored
        // windows: it opens in a window of its own next to them (never in a
        // restored private window), unless a restored normal tab already
        // shows exactly that address (for non-app --url).
        if config.app_url.is_none()
            && (!config.url_given || requested_page_already_open(&config.start_url))
        {
            config::host_log(&format!(
                "first window skipped: Chromium kept {existing} restored tab(s)"
            ));
            // No browser of the host will hold the context now: keep it.
            API_CONTEXT.with(|context| *context.borrow_mut() = state.request_context.take());
            return;
        }
        config::host_log(&format!(
            "first window: Chromium kept {existing} restored tab(s), the --url/--app page opens next to them"
        ));
    }
    config::host_log(&format!(
        "first window ({reason}) explicit_url={} is_app={}",
        config.url_given,
        config.app_url.is_some()
    ));
    let start_url = if let Some(ref app_url) = config.app_url {
        app_url.clone()
    } else if !config.url_given && existing == 0 && !config.raw_chromium {
        crate::startup::first_url(state.request_context.as_ref(), SHELL_READY.load(Ordering::SeqCst))
            .unwrap_or_else(|| config.start_url.clone())
    } else {
        config.start_url.clone()
    };
    if frame::enabled() {
        let client = state.client.take();
        let req_ctx = state.request_context.take();
        let created = if let Some(ref app_url) = config.app_url {
            frame::create_app_window(app_url, client, req_ctx)
        } else {
            frame::create_window(&start_url, client, req_ctx)
        };
        if created {
            return;
        }
        config::host_log("frame: custom CEF Views window failed, falling back to Chrome window");
    }
    let window_info = WindowInfo {
        runtime_style: RuntimeStyle::CHROME,
        ..Default::default()
    }
    .set_as_popup(Default::default(), branding::PRODUCT_NAME);
    browser_host_create_browser(
        Some(&window_info),
        state.client.as_mut(),
        Some(&CefString::from(start_url.as_str())),
        Some(&BrowserSettings::default()),
        None,
        state.request_context.as_mut(),
    );
}

/// True when a normal (not private) tab of the client already shows `url`,
/// e.g. Chromium restored it after a crash. UI thread.
fn requested_page_already_open(url: &str) -> bool {
    let browsers = TABS.with(|tabs| {
        tabs.borrow()
            .as_ref()
            .map(|tabs| tabs.lock().unwrap_or_else(|e| e.into_inner()).browsers.clone())
            .unwrap_or_default()
    });
    browsers
        .iter()
        .any(|browser| !tabs::is_off_the_record(browser) && browser_url(browser) == url)
}

wrap_task! {
    struct OpenFirstWindow {
        reason: &'static str,
    }

    impl Task {
        fn execute(&self) {
            open_shell_extension_gate();
            open_first_window(self.reason);
        }
    }
}

fn dump_prefs(context: &RequestContext) {
    let config = config::get();
    let write = |name: &str, dictionary: Option<DictionaryValue>| {
        let (Some(mut dictionary), Some(mut value)) = (dictionary, value_create()) else {
            return;
        };
        value.set_dictionary(Some(&mut dictionary));
        let json = CefString::from(&write_json(Some(&mut value), JsonWriterOptions::PRETTY_PRINT)).to_string();
        let path = config.profile_dir.join(name);
        let _ = std::fs::write(&path, json);
        config::host_log(&format!("debug: wrote {}", path.display()));
    };
    write("naru-prefs-dump.json", context.all_preferences(1));
    write(
        "naru-prefs-dump-global.json",
        preference_manager_get_global().and_then(|manager| manager.all_preferences(1)),
    );
}

wrap_browser_process_handler! {
    struct NaruBrowserProcessHandler;

    impl BrowserProcessHandler {
        fn on_register_custom_preferences(
            &self,
            type_: PreferencesType,
            registrar: Option<&mut PreferenceRegistrar>,
        ) {
            let config = config::get();
            let Some(registrar) = registrar else {
                return;
            };
            if config.raw_chromium {
                return;
            }
            let scope = if type_.get_raw() == PreferencesType::GLOBAL.get_raw() {
                "global"
            } else {
                "profile"
            };
            if scope == "profile" { crate::startup::register(registrar); }
            let mut applied = 0;
            let mut failed = 0;
            let mut details = Vec::new();
            for (name, value) in defaults::default_prefs() {
                let name_string = CefString::from(name);
                // Each preference belongs to one registry (browser-wide or profile).
                if registrar.default_preference(Some(&name_string)).is_none() {
                    continue;
                }
                let Some(mut value) = pref_value(&value) else {
                    continue;
                };
                let mut error = error_slot();
                let ok = registrar.set_default_preference(Some(&name_string), Some(&mut value), Some(&mut error));
                if ok == 1 { applied += 1; } else { failed += 1; }
                if ok == 0 || config.dump_prefs {
                    details.push(format!("default pref [{scope}] {name} set={ok} error={:?}", error_text(&error)));
                }
            }
            // host_log opens the profile log synchronously. Write this registry's results once.
            if applied + failed > 0 {
                let mut line = format!("default prefs [{scope}] applied={applied} failed={failed}");
                for detail in details { line.push('\n'); line.push_str(&detail); }
                config::host_log(&line);
            }
        }

        fn on_context_initialized(&self) {
            debug_assert_ne!(currently_on(ThreadId::UI), 0);
            let config = config::get();

            // Before the shell core opens <profile>/naru and before any window:
            // the one-time import of a 0.8 profile (--naru-import-from).
            api::stage_import();
            {
                let adblock_profile = config.profile_dir.clone();
                let auto_refresh = adblock_auto_refresh_allowed();
                naru_browser::adblock::mark_init_pending();
                if std::thread::Builder::new()
                    .name("naru-adblock-init".to_string())
                    .spawn(move || {
                        naru_browser::adblock::init_global_from_profile(&adblock_profile);
                        if auto_refresh {
                            naru_browser::adblock::maybe_refresh_stale_subscriptions_async(
                                adblock_profile,
                            );
                        }
                    })
                    .is_err()
                {
                    naru_browser::adblock::init_global_from_profile(&config.profile_dir);
                }
            }
            api::register();
            crate::frame::start_auto_tab_sleep_timer_once();

            let global = request_context_get_global_context();
            if !config.raw_chromium {
                if let Some(context) = global.as_ref() {
                    if config.fresh_profile { pin_new_profile_toolbar(context); }
                    if let Err(reason) = crate::shortcuts::restore_mini_binding(context, &config.profile_dir) {
                        config::host_log(&format!("mini popup shortcut: {reason}"));
                    }
                    crate::startup::restore_and_watch(context);
                    frame::watch_zoom(context);
                }
            }
            let pref_int = |name: &str| {
                global
                    .as_ref()
                    .and_then(|context| context.preference(Some(&CefString::from(name))))
                    .map(|value| value.int())
            };

            // Debug: user-level preference writes through CefPreferenceManager.
            if let Some(context) = global.as_ref() {
                for (name, text) in &config.debug_prefs {
                    let value = match text.as_str() {
                        "true" => PrefValue::Bool(true),
                        "false" => PrefValue::Bool(false),
                        other => match other.parse::<i32>() {
                            Ok(number) => PrefValue::Int(number),
                            Err(_) => PrefValue::Text(other.to_string()),
                        },
                    };
                    let Some(mut value) = pref_value(&value) else {
                        continue;
                    };
                    let name_string = CefString::from(name.as_str());
                    let can_set = context.can_set_preference(Some(&name_string));
                    let mut null_error = CefString::default();
                    let with_null = context.set_preference(Some(&name_string), Some(&mut value), Some(&mut null_error));
                    let mut error = error_slot();
                    let ok = context.set_preference(Some(&name_string), Some(&mut value), Some(&mut error));
                    config::host_log(&format!(
                        "debug pref {name}={text} can_set={can_set} set(null error slot)={with_null} set={ok} error={:?}",
                        error_text(&error)
                    ));
                }
                if config.dump_prefs {
                    dump_prefs(context);
                }
            }

            // Chromium restores the last session into the first window when this
            // preference is 1 and a session exists; the start tab is then surplus.
            // Custom CEF Views frame mode manages its own tabs (`frame-session.json`)
            // and internal chrome panes, so Chromium session-restore suppression must stay off.
            let restore_on_startup = pref_int("session.restore_on_startup");
            let expect_restore = should_expect_chromium_session_restore(
                frame::enabled(),
                config.had_previous_session,
                restore_on_startup,
            );
            config::host_log(&format!(
                "session: previous={} restore_on_startup={restore_on_startup:?} expect_restore={expect_restore}",
                config.had_previous_session
            ));

            let tabs = Arc::new(Mutex::new(Tabs {
                browsers: Vec::new(),
                start_tab: None,
                host_window_requested: false,
                expect_restore,
                started: Instant::now(),
            }));
            TABS.with(|slot| *slot.borrow_mut() = Some(tabs.clone()));
            let client = NaruClient::new(tabs);
            CLIENT.with(|slot| *slot.borrow_mut() = Some(client));

            // The global context cannot carry a handler. A second context object on
            // the same profile directory can; it is how browserless requests
            // (extension service workers) reach the API gate.
            let mut context_handler = api::ApiRequestContextHandler::new();
            let request_context = request_context_create_context(
                Some(&RequestContextSettings {
                    cache_path: CefString::from(
                        config.profile_dir.join("Default").to_string_lossy().as_ref(),
                    ),
                    persist_session_cookies: 1,
                    ..Default::default()
                }),
                Some(&mut context_handler),
            );

            START.with(|start| {
                *start.borrow_mut() = Some(StartState {
                    restore_recheck_pending: false,
                    client: self.default_client(),
                    request_context,
                })
            });

            // The first window waits until the built-in extension has called the
            // host API once (see extension/background.js), so chrome://newtab/
            // and the custom CEF Views frame panes (frame-shell.html) can resolve
            // once the extension is registered. The timeout keeps the browser
            // usable if the extension is broken.
            // A plain raw Chromium web page or local file without custom frame chrome
            // can render without waiting for the built-in shell. A profile with a
            // saved session still waits for Chromium to surface restored tabs.
            let direct_page = !frame::enabled()
                && config.url_given
                && !config.had_previous_session
                && url::Url::parse(&config.start_url).is_ok_and(|u| matches!(u.scheme(), "http" | "https" | "file"));
            if direct_page {
                open_first_window("external page");
            } else if crate::frame::native_chrome_enabled()
                && !crate::startup::has_multiple_startup_pages(global.as_ref())
            {
                if !SHELL_READY.load(Ordering::SeqCst) {
                    crate::ui_thread::post_delayed(SHELL_READY_TIMEOUT_MS, || {
                        if !QUITTING.load(Ordering::SeqCst) {
                            open_shell_extension_gate();
                        }
                    });
                } else {
                    open_shell_extension_gate();
                }
                open_first_window("native chrome");
            } else if config.no_wait || SHELL_READY.load(Ordering::SeqCst) {
                open_shell_extension_gate();
                open_first_window(if config.no_wait { "no wait (debug)" } else { "shell ready" });
            } else {
                let mut task = OpenFirstWindow::new("timeout: built-in extension did not report");
                post_delayed_task(ThreadId::UI, Some(&mut task), SHELL_READY_TIMEOUT_MS);
            }
        }

        // naru-cef.exe started again on the same profile: the process singleton
        // hands its command line to this process, which then exits.
        fn on_already_running_app_relaunch(
            &self,
            command_line: Option<&mut CommandLine>,
            _current_directory: Option<&CefString>,
        ) -> i32 {
            // Two CLI requests may both notice a starting profile before its listener is ready.
            // The second launch only needs the existing host; it should not add a window or tab.
            if command_line.as_ref().is_some_and(|line| line.has_switch(Some(&CefString::from("naru-cli-wake"))) == 1) {
                return 1;
            }
            let app_url = command_line
                .as_ref()
                .map(|line| CefString::from(&line.switch_value(Some(&CefString::from("app")))).to_string())
                .unwrap_or_default();
            let url = command_line
                .map(|line| CefString::from(&line.switch_value(Some(&CefString::from("url")))).to_string())
                .unwrap_or_default();
            relaunch(&url, &app_url);
            // Always handled here: Chromium's own relaunch path opens a window
            // of its own and adds the "Google API keys are missing" infobar.
            1
        }

        // Used for browsers Chromium creates on its own (new tabs, new windows).
        fn default_client(&self) -> Option<Client> {
            CLIENT.with(|client| client.borrow().clone())
        }

        // Requests without a browser (extension service workers) arrive here.
        fn default_request_context_handler(&self) -> Option<RequestContextHandler> {
            Some(api::ApiRequestContextHandler::new())
        }
    }
}

// ---------------------------------------------------------------- Relaunch

/// How long a tab opened for a relaunch may take to appear.
const RELAUNCH_TAB_WAIT: Duration = Duration::from_secs(10);

thread_local! {
    /// UI thread only: the address a relaunch asked for, waiting for the new
    /// tab Chromium opens for it (`IDC_NEW_TAB`).
    static RELAUNCH_URLS: RefCell<VecDeque<(String, Instant)>> = const { RefCell::new(VecDeque::new()) };
}

/// The tab the user is at, else any tab of a window of the host. For a page
/// asked for from outside (`for_page`) only normal tabs count: as in Chrome,
/// such a page never opens in a private window.
fn relaunch_target(for_page: bool) -> Option<Browser> {
    let usable = |browser: &Browser| !for_page || !tabs::is_off_the_record(browser);
    if frame::enabled() {
        if let Some(browser) = frame::active_content_browser().filter(usable) {
            return Some(browser);
        }
    }
    let focus = tabs::focus().tab;
    if focus != 0 {
        if let Some(browser) = tabs::browser(focus).filter(usable) {
            return Some(browser);
        }
    }
    tabs::browsers()
        .into_iter()
        .map(|(_, browser)| browser)
        .find(usable)
}

/// Like Chrome: `--app=<url>` opens a standalone PWA app window, `--url=<url>`
/// opens a new tab in the active window, no URL opens a new window. UI thread.
fn relaunch(url: &str, app_url: &str) {
    if let Some(valid_app) = config::usable_app_url(app_url) {
        if frame::enabled() {
            let client = CLIENT.with(|c| c.borrow().clone());
            let ctx = API_CONTEXT.with(|c| c.borrow().clone());
            if frame::create_app_window(&valid_app, client, ctx) {
                config::host_log("relaunch: opened --app standalone PWA frame window");
                return;
            }
        }
        let mut client = CLIENT.with(|c| c.borrow().clone());
        let mut ctx = API_CONTEXT.with(|c| c.borrow().clone());
        let window_info = WindowInfo {
            runtime_style: RuntimeStyle::CHROME,
            ..Default::default()
        }
        .set_as_popup(Default::default(), branding::PRODUCT_NAME);
        browser_host_create_browser(
            Some(&window_info),
            client.as_mut(),
            Some(&CefString::from(valid_app.as_str())),
            Some(&BrowserSettings::default()),
            None,
            ctx.as_mut(),
        );
        config::host_log("relaunch: opened --app standalone popup fallback window");
        return;
    }
    let url = config::usable_start_url(url).filter(|url| !config::is_new_tab_url(url));
    if frame::enabled() {
        match url {
            Some(page_url) => {
                if frame::open_tab_in_active_window(page_url, true) {
                    config::host_log("relaunch: opened --url page in CEF Views frame tab");
                    return;
                }
            }
            None => {
                let client = CLIENT.with(|c| c.borrow().clone());
                let ctx = API_CONTEXT.with(|c| c.borrow().clone());
                if frame::create_window(&config::shell_new_tab_url(), client, ctx) {
                    config::host_log("relaunch: opened new CEF Views frame window");
                    return;
                }
            }
        }
    }
    let host = relaunch_target(url.is_some()).and_then(|browser| browser.host());
    let Some(host) = host else {
        // No window of the host (all tabs closing): a window of its own.
        config::host_log("relaunch: no window to use, opening one");
        let mut client = CLIENT.with(|client| client.borrow().clone());
        let window_info = WindowInfo {
            runtime_style: RuntimeStyle::CHROME,
            ..Default::default()
        };
        browser_host_create_browser(
            Some(&window_info),
            client.as_mut(),
            Some(&CefString::from(url.unwrap_or("chrome://newtab/"))),
            Some(&BrowserSettings::default()),
            None,
            None,
        );
        return;
    };
    let (command, what) = match url {
        Some(_) => (sys::IDC_NEW_TAB, "new tab with the --url page"),
        None => (sys::IDC_NEW_WINDOW, "new window"),
    };
    if host.can_execute_chrome_command(command) == 1 {
        if let Some(url) = url {
            RELAUNCH_URLS.with(|pending| {
                let mut pending = pending.borrow_mut();
                pending.retain(|(_, at)| at.elapsed() <= RELAUNCH_TAB_WAIT);
                pending.push_back((url.to_owned(), Instant::now()));
            });
        }
        // As a keyboard shortcut would run it (Ctrl+T / Ctrl+N).
        host.execute_chrome_command(command, WindowOpenDisposition::CURRENT_TAB);
        config::host_log(&format!("relaunch: {what}"));
    } else {
        config::host_log(&format!("relaunch: cannot open a {what}"));
    }
}

/// The new tab a relaunch asked for: load its address. UI thread.
fn relaunch_tab_created(browser: &Browser) {
    // A private tab created meanwhile is never navigated to the page; the
    // address stays for the normal tab the relaunch asked for.
    if RELAUNCH_URLS.with(|pending| pending.borrow().is_empty()) || tabs::is_off_the_record(browser) {
        return;
    }
    let Some(frame) = browser.main_frame() else { return; };
    let pending = RELAUNCH_URLS.with(|pending| {
        let mut pending = pending.borrow_mut();
        pending.retain(|(_, at)| at.elapsed() <= RELAUNCH_TAB_WAIT);
        pending.pop_front()
    });
    if let Some((url, _)) = pending {
        frame.load_url(Some(&CefString::from(url.as_str())));
        config::host_log(&format!("relaunch: --url page loaded in tab id={}", browser.identifier()));
    }
}

// ---------------------------------------------------------------- Client

/// Every tab is one CEF browser in Chrome style.
struct Tabs {
    browsers: Vec<Browser>,
    /// Identifier of the tab the host created for the first window.
    start_tab: Option<i32>,
    /// The host asked for its first window; the next new browser is its
    /// start tab. Browsers Chromium creates before that (crash restore) are
    /// the user's pages and never a start tab.
    host_window_requested: bool,
    /// Session restore is expected to add the previous tabs to the first window.
    expect_restore: bool,
    started: Instant,
}

type SharedTabs = Arc<Mutex<Tabs>>;

wrap_client! {
    struct NaruClient {
        tabs: SharedTabs,
    }

    impl Client {
        fn on_process_message_received(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> i32 {
            crate::edit_guard::receive(browser, frame, source_process, message)
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(NaruLifeSpanHandler::new(self.tabs.clone()))
        }

        // "분할 보기 열기" on ordinary page backgrounds (split_menu.rs).
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(crate::split_menu::SplitViewMenuHandler::new())
        }

        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(crate::rt_download::NativeDownloadHandler::new())
        }

        // Also carries the agent navigation guard (OnBeforeBrowse).
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(api::ApiRequestHandler::new())
        }

        // Title, load state and focus of every tab, for the agent tab registry.
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(TabDisplayHandler::new())
        }

        fn permission_handler(&self) -> Option<PermissionHandler> {
            crate::frame::enabled().then(crate::frame_dialogs::NaruPermissionHandler::new)
        }

        fn jsdialog_handler(&self) -> Option<JsdialogHandler> {
            crate::frame::enabled().then(crate::frame_dialogs::NaruJsDialogHandler::new)
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(TabLoadHandler::new())
        }

        fn focus_handler(&self) -> Option<FocusHandler> {
            Some(TabFocusHandler::new())
        }

        fn find_handler(&self) -> Option<FindHandler> {
            Some(TabFindHandler::new())
        }
    }
}

wrap_display_handler! {
    struct TabDisplayHandler;

    impl DisplayHandler {
        fn on_address_change(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: Option<&CefString>) {
            if let (Some(browser), Some(frame)) = (browser, frame) {
                let addr = url.map(CefString::to_string).unwrap_or_default();
                if frame.is_main() != 0 {
                    let id = browser.identifier();
                    rt_engine::invalidate_attached_read(id);
                    if addr.trim().to_ascii_lowercase().starts_with("devtools://") {
                        rt_engine::closed(id);
                        tabs::remove(id);
                        return;
                    }
                    frame::on_browser_address_change(id, &addr);
                    inject_cosmetic_css_for_frame(browser, frame, Some(&addr));
                }
            }
        }

        fn on_title_change(&self, browser: Option<&mut Browser>, title: Option<&CefString>) {
            let Some(id) = browser.map(|browser| browser.identifier()) else {
                return;
            };
            let title = title.map(CefString::to_string).unwrap_or_default();
            frame::on_browser_title_change(id, &title);
            rt_engine::title_changed(id, &title);
            tabs::set_title(id, title);
        }

        fn on_favicon_urlchange(
            &self,
            browser: Option<&mut Browser>,
            icon_urls: Option<&mut CefStringList>,
        ) {
            let Some(id) = browser.map(|browser| browser.identifier()) else {
                return;
            };
            let urls = collect_cef_string_list(icon_urls);
            frame::on_browser_favicon_change(id, &urls);
        }
    }
}

fn collect_cef_string_list(list: Option<&mut CefStringList>) -> Vec<String> {
    let Some(list) = list else {
        return Vec::new();
    };
    let raw: *mut cef::sys::_cef_string_list_t = list.into();
    if raw.is_null() {
        return Vec::new();
    }
    unsafe {
        let count = cef::sys::cef_string_list_size(raw);
        let cap = count.min(32);
        let mut out = Vec::with_capacity(cap);
        for i in 0..cap {
            let mut value: cef::sys::cef_string_t = std::mem::zeroed();
            if cef::sys::cef_string_list_value(raw, i, &mut value) != 0 {
                let s = CefString::from(std::ptr::from_ref(&value)).to_string();
                cef::sys::cef_string_utf16_clear(&mut value);
                if !s.is_empty() {
                    out.push(s);
                }
            }
        }
        out
    }
}

wrap_load_handler! {
    struct TabLoadHandler;

    impl LoadHandler {
        fn on_loading_state_change(&self, browser: Option<&mut Browser>, is_loading: i32, can_go_back: i32, can_go_forward: i32) {
            if let Some(browser) = browser {
                let id = browser.identifier();
                rt_engine::loading_changed(id);
                frame::on_browser_loading_state_change(
                    id,
                    is_loading != 0,
                    can_go_back != 0,
                    can_go_forward != 0,
                );
            }
        }

        fn on_load_start(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, _transition_type: TransitionType) {
            if let (Some(browser), Some(frame)) = (browser, frame) {
                if frame.is_main() != 0 {
                    let id = browser.identifier();
                    // A committed main document replaces the old form. Keep protection
                    // across hash changes, SPA routes, subframe loads and cancelled loads.
                    crate::edit_guard::clear(id);
                    let addr = CefString::from(&frame.url()).to_string();
                    if addr.trim().to_ascii_lowercase().starts_with("devtools://") {
                        rt_engine::closed(id);
                        tabs::remove(id);
                        return;
                    }
                    rt_engine::invalidate_attached_read(id);
                }
                inject_cosmetic_css_for_frame(browser, frame, None);
            }
        }

        fn on_load_end(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, http_status_code: i32) {
            let (Some(browser), Some(frame)) = (browser, frame) else {
                return;
            };
            if frame.is_valid() == 0 || http_status_code >= 400 {
                return;
            }
            inject_cosmetic_css_for_frame(browser, frame, None);
        }
    }
}

wrap_focus_handler! {
    struct TabFocusHandler;

    impl FocusHandler {
        fn on_got_focus(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                tabs::got_focus(browser);
            }
        }
    }
}

wrap_find_handler! {
    struct TabFindHandler;

    impl FindHandler {
        fn on_find_result(
            &self,
            browser: Option<&mut Browser>,
            _identifier: i32,
            count: i32,
            _selection_rect: Option<&Rect>,
            active_match_ordinal: i32,
            final_update: i32,
        ) {
            if let Some(browser) = browser {
                frame::on_find_result(
                    browser.identifier(),
                    count,
                    active_match_ordinal,
                    final_update != 0,
                );
            }
        }
    }
}

pub(crate) fn adblock_auto_refresh_allowed() -> bool {
    std::env::var_os("NARU_TEST_RT_FIXTURE").is_none()
        && std::env::var_os("NARU_ADBLOCK_NO_AUTO_REFRESH").is_none()
}

fn inject_cosmetic_css_for_frame(browser: &Browser, frame: &Frame, override_url: Option<&str>) {
    if frame.is_valid() == 0 {
        return;
    }
    let id = browser.identifier();
    if frame::is_chrome_browser(id) {
        return;
    }
    let is_main = frame.is_main() != 0;
    let frame_url = override_url
        .map(ToString::to_string)
        .unwrap_or_else(|| CefString::from(&frame.url()).to_string());
    if !naru_browser::adblock::is_http_or_https_web_url(&frame_url) {
        return;
    }
    let main_url = if is_main {
        Some(frame_url.clone())
    } else {
        let Some(mf_url) = browser
            .main_frame()
            .filter(|mf| mf.is_valid() != 0)
            .map(|mf| CefString::from(&mf.url()).to_string())
        else {
            // Fail closed if subframe's parent main frame URL cannot be inspected.
            return;
        };
        if !naru_browser::adblock::is_http_or_https_web_url(&mf_url) {
            return;
        }
        Some(mf_url)
    };
    let css = naru_browser::adblock::global_engine()
        .cosmetic_hide_css_for_frame(&frame_url, main_url.as_deref());
    if let Some(js) = naru_browser::adblock::build_cosmetic_inject_js(&css) {
        frame.execute_java_script(
            Some(&CefString::from(js.as_str())),
            Some(&CefString::from("naru://adblock-cosmetic")),
            0,
        );
    }
    if let Some(yt_guard_js) = naru_browser::adblock::global_engine()
        .youtube_ad_guard_js_for_frame(&frame_url, main_url.as_deref())
    {
        frame.execute_java_script(
            Some(&CefString::from(yt_guard_js)),
            Some(&CefString::from("naru://adblock-yt-guard")),
            0,
        );
    }
}

pub(crate) fn block_tab_popup(id: i32, url: &str) -> bool {
    rt_engine::guard_popup(id, url)
}

fn browser_url(browser: &Browser) -> String {
    browser
        .main_frame()
        .map(|frame| CefString::from(&frame.url()).to_string())
        .unwrap_or_default()
}

/// True while a tab still shows what the host opened it with.
fn is_untouched_start_tab(browser: &Browser) -> bool {
    config::is_new_tab_url(&browser_url(browser))
}

wrap_life_span_handler! {
    struct NaruLifeSpanHandler {
        tabs: SharedTabs,
    }

    impl LifeSpanHandler {
        // Agent guard: a guarded tab may only open popups the policy allows.
        fn on_before_popup(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: i32,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            user_gesture: i32,
            popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            no_javascript_access: Option<&mut i32>,
        ) -> i32 {
            if cfg!(debug_assertions) {
                config::host_log(&format!(
                    "debug: popup disposition={:?} gesture={user_gesture} is_popup={:?} no_js={:?}",
                    target_disposition.as_ref(),
                    popup_features.map(|features| features.is_popup),
                    no_javascript_access.as_deref().copied(),
                ));
            }
            let url = target_url.map(|url| url.to_string()).unwrap_or_default();
            let opener = browser.as_ref().map(|browser| browser.identifier());
            let opener_url = browser.as_deref().map(browser_url).unwrap_or_default();
            if !url.is_empty() && !frame::is_allowed_user_popup_url(&opener_url, &url) {
                return 1;
            }
            // A private tab's popup address is not kept for the extension,
            // which has no access to off-the-record windows anyway.
            let private = browser.as_deref().is_some_and(tabs::is_off_the_record);
            let cancel = opener.is_some_and(|id| block_tab_popup(id, &url));
            let agent_at_work = opener.is_some_and(crate::rt_engine::working);
            if !cancel && frame::enabled() {
                let is_tab_popup = matches!(
                    target_disposition,
                    WindowOpenDisposition::NEW_FOREGROUND_TAB
                        | WindowOpenDisposition::NEW_BACKGROUND_TAB
                );
                if is_tab_popup && !url.is_empty() {
                    let activate =
                        !agent_at_work && target_disposition == WindowOpenDisposition::NEW_FOREGROUND_TAB;
                    let target = url.clone();
                    let opener_wid = opener.and_then(frame::window_for_browser);
                    if !private && agent_at_work {
                        if let Some(opener_id) = opener {
                            crate::ui_thread::post(move || {
                                let _ = frame::open_agent_popup_tab(opener_id, opener_wid, &target);
                            });
                            return 1;
                        }
                    }
                    if private {
                        if let Some(wid) = opener_wid {
                            crate::ui_thread::post(move || {
                                let _ = frame::open_tab_in_window(Some(wid), &target, activate);
                            });
                        }
                        return 1;
                    }
                    crate::ui_thread::post(move || {
                        if let Some(wid) = opener_wid {
                            let _ = frame::open_tab_in_window(Some(wid), &target, activate);
                        } else {
                            let _ = frame::open_tab_in_active_window(&target, activate);
                        }
                    });
                    return 1;
                }
            }
            if !cancel && !private {
                // CEF opens it as a window; the extension moves tab requests
                // back next to the opener (popups.rs). One the agent caused
                // must not change what the user has in front of them.
                crate::popups::remember(&url, *target_disposition.as_ref() as i32, agent_at_work);
            }
            cancel as i32
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            let Some(browser) = browser.cloned() else {
                return;
            };
            let id = browser.identifier();
            let init_url = browser_url(&browser);
            let is_devtools = init_url.trim().to_ascii_lowercase().starts_with("devtools://");
            let is_chrome_pane =
                is_devtools || frame::is_chrome_browser(id) || frame::is_chrome_pane_url(&init_url);
            if !is_chrome_pane {
                if let Some(opener) = tabs::add(&browser) {
                    rt_engine::created(&browser, opener);
                }
                relaunch_tab_created(&browser);
            }
            let mut tabs = self.tabs.lock().unwrap_or_else(|e| e.into_inner());
            tabs.browsers.push(browser.clone());
            config::host_log(&format!(
                "browser created id={id} popup={} (open: {})",
                browser.is_popup(),
                tabs.browsers.len()
            ));

            if is_chrome_pane || frame::enabled() {
                return;
            }

            let Some(start_id) = tabs.start_tab else {
                if tabs.host_window_requested {
                    tabs.start_tab = Some(id);
                    crate::startup::bind(id);
                }
                return;
            };
            // Session restore appends the previous tabs to the first window, next
            // to the start tab the host had to create to get a window at all.
            // The first restored tab replaces that start tab.
            if !tabs.expect_restore {
                return;
            }
            tabs.expect_restore = false;
            if tabs.started.elapsed() > RESTORE_WINDOW {
                return;
            }
            // A page asked for with --url stays open next to the restored tabs,
            // as in Chrome (the release preview used to close it and leave the
            // user on the restored new tab page).
            if config::get().url_given {
                config::host_log(&format!("session restored: keeping the --url start tab id={start_id}"));
                return;
            }
            let start = tabs.browsers.iter().find(|item| item.identifier() == start_id).cloned();
            drop(tabs);
            if let Some(start) = start {
                if is_untouched_start_tab(&start) {
                    config::host_log(&format!(
                        "session restored: closing surplus start tab id={start_id}"
                    ));
                    if let Some(host) = start.host() {
                        host.close_browser(0);
                    }
                }
            }
        }

        fn do_close(&self, browser: Option<&mut Browser>) -> i32 {
            if let Some(browser) = browser {
                if frame::handle_do_close(browser) {
                    return 1;
                }
            }
            // Allow the close; Chromium destroys the tab / window.
            0
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            let Some(mut browser) = browser.cloned() else {
                return;
            };
            let id = browser.identifier();
            crate::frame_dialogs::clear_auth_for_browser(id);
            frame::on_browser_closed(id);
            crate::api::host_page_translate::clear_tab(id);
            if tabs::remove(id) {
                rt_engine::closed(id);
            }
            drop(crate::startup::take_pages(Some(browser.identifier())));
            let (open_count, became_empty) = {
                let mut tabs = self.tabs.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(index) = tabs
                    .browsers
                    .iter()
                    .position(|item| item.is_same(Some(&mut browser)) != 0)
                {
                    tabs.browsers.remove(index);
                }
                (tabs.browsers.len(), tabs.browsers.is_empty())
            };
            config::host_log(&format!(
                "browser closed id={} (open: {})",
                browser.identifier(),
                open_count
            ));
            if became_empty && crate::frame::open_window_count() == 0 {
                finish_quit_if_idle();
            }
        }
    }
}

fn finish_quit_if_idle() {
    if QUITTING.swap(true, Ordering::SeqCst) {
        return;
    }
    // Hidden REPL contexts are browsers too: they close first, and
    // the last of them leaves the message loop (repl.rs).
    if crate::repl::close_all_then_quit() {
        return;
    }
    // Last window and browser closed: leave the message loop, then cef::shutdown().
    quit_message_loop();
}

pub(crate) fn check_quit_when_idle() {
    if QUITTING.load(Ordering::SeqCst) || crate::frame::open_window_count() > 0 {
        return;
    }
    let no_browsers = TABS.with(|tabs| {
        tabs.borrow()
            .as_ref()
            .is_none_or(|t| t.lock().unwrap_or_else(|e| e.into_inner()).browsers.is_empty())
    });
    if no_browsers {
        finish_quit_if_idle();
    }
}

fn should_expect_chromium_session_restore(
    frame_enabled: bool,
    had_previous_session: bool,
    restore_on_startup: Option<i32>,
) -> bool {
    !frame_enabled && had_previous_session && restore_on_startup == Some(1)
}

#[cfg(test)]
mod tests {
    use super::should_expect_chromium_session_restore;

    #[test]
    fn custom_frame_never_expects_chromium_session_restore() {
        assert!(!should_expect_chromium_session_restore(true, true, Some(1)));
        assert!(!should_expect_chromium_session_restore(true, false, Some(1)));
    }

    #[test]
    fn chrome_mode_expects_session_restore_only_with_prior_session_and_pref_one() {
        assert!(should_expect_chromium_session_restore(false, true, Some(1)));
        assert!(!should_expect_chromium_session_restore(false, false, Some(1)));
        assert!(!should_expect_chromium_session_restore(false, true, None));
        assert!(!should_expect_chromium_session_restore(false, true, Some(4)));
        assert!(!should_expect_chromium_session_restore(false, true, Some(5)));
    }
}
