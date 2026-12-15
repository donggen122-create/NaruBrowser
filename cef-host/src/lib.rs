//! Naru CEF host (Chrome runtime style, Chromium native browser windows).
//!
//! This crate is a DLL. CEF's `bootstrap.exe`, shipped renamed as `naru-cef.exe`,
//! creates the Windows sandbox information, loads `naru-cef.dll` from its own
//! folder and calls [`RunWinMain`] for the browser process and for every
//! sub-process (renderer, GPU, utility).
//!
//! naru-cef.exe --profile=<dir> [--url=<url>] [--naru-extension=<dir>]
//!              [--naru-import-from=<Naru 0.8 profile dir>]
//!
//! `--url` opens that page in a tab, also next to a restored session. Started
//! again while it runs on the same profile, the running process opens the
//! `--url` page as a new tab of the last used window, or a new window when no
//! URL is given (app.rs, `on_already_running_app_relaunch`).
//!
//! Debug builds only (ignored and logged by release builds):
//!   --naru-debug-port=<port>          DevTools listener on 127.0.0.1
//!   --naru-debug-raw-chromium         skip Naru switches, prefs and branding
//!   --naru-debug-dump-prefs           write <profile>/naru-prefs-dump.json
//!   --naru-debug-pref=<name>=<value>  set one profile preference at startup
//!   --naru-debug-no-wait              do not wait for the built-in extension
//!   --naru-extra-extensions=<dir>[,<dir>]

mod api;
mod app;
mod autofill_frame;
mod autofill_inject;
mod branding;
mod config;
mod crash_dump;
mod default_apps;
mod defaults;
mod edit_guard;
mod frame;
mod frame_dialogs;
mod frame_session;
mod media_window;
mod os_session;
mod popups;
mod repl;
mod rt_download;
mod rt_engine;
mod page_archive;
mod page_pdf;
mod page_png;
mod page_translate_cdp;
mod payment_guard;
mod shortcuts;
mod startup;
mod split_menu;
mod tabs;
mod ui_thread;
mod webauthn_relay;

use cef::*;
use std::sync::atomic::{AtomicBool, Ordering};

static SANDBOX_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(crate) fn sandbox_active() -> bool {
    SANDBOX_ACTIVE.load(Ordering::Acquire)
}

/// Entry point called by `bootstrap.exe` (see include/cef_sandbox_win.h).
/// The fifth argument (`cef_version_info_t*`) is not used.
///
/// # Safety
/// Called once per process by the CEF bootstrap with a valid module handle
/// and the sandbox information object it created.
#[no_mangle]
pub unsafe extern "C" fn RunWinMain(
    instance: sys::HINSTANCE,
    _command_line: *const u16,
    _command_show: i32,
    sandbox_info: *mut u8,
    _version_info: *mut std::ffi::c_void,
) -> i32 {
    let main_args = MainArgs { instance };
    run(args::Args::from(main_args), sandbox_info)
}

fn fail(message: &str, code: i32) -> i32 {
    // bootstrap.exe is a GUI-subsystem program: stderr is usually not visible.
    eprintln!("naru-cef: {message}");
    if config::try_get().is_some() {
        config::host_log(&format!("fatal({code}): {message}"));
    }
    let profile_dir = config::try_get().map(|cfg| cfg.profile_dir.as_path());
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    if let Some(base_dir) = error_log_dir(profile_dir, local_app_data.as_deref()) {
        let stamp_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let _ = write_startup_error(&base_dir, std::process::id(), stamp_ms, message);
    }
    code
}

fn error_log_dir(
    profile_dir: Option<&std::path::Path>,
    local_app_data: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    if let Some(profile) = profile_dir {
        return Some(profile.join("cef-errors"));
    }
    local_app_data.map(|root| root.join("NaruBrowser").join("cef-errors"))
}

fn ensure_real_dir(dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let meta = std::fs::symlink_metadata(dir)?;
    let is_reparse = {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            meta.file_attributes() & 0x0400 != 0
        }
        #[cfg(not(windows))]
        {
            false
        }
    };
    if !meta.is_dir() || meta.file_type().is_symlink() || is_reparse {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing non-directory or reparse startup error directory",
        ));
    }
    Ok(())
}

fn write_startup_error(
    base_dir: &std::path::Path,
    pid: u32,
    stamp_ms: u128,
    message: &str,
) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write;
    ensure_real_dir(base_dir)?;
    let path = base_dir.join(format!("naru-cef-error-{pid}-{stamp_ms}.txt"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    file.write_all(message.as_bytes())?;
    Ok(path)
}

fn run(args: args::Args, sandbox_info: *mut u8) -> i32 {
    // Initialize the CEF API version before any other CEF call.
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    let Some(cmd_line) = args.as_cmd_line() else {
        return fail("failed to parse the command line", 2);
    };
    let is_browser_process = cmd_line.has_switch(Some(&CefString::from("type"))) != 1;

    if is_browser_process {
        match config::Config::from_env_args() {
            Ok(config) => {
                config::set(config);
                crash_dump::install(&config::get().profile_dir);
            }
            Err(message) => return fail(&message, 2),
        }
    }

    let mut app = app::NaruApp::new();

    // Sub-processes (renderer, GPU, utility) run here and return their exit code.
    let ret = execute_process(Some(args.as_main_args()), Some(&mut app), sandbox_info);
    if !is_browser_process {
        return ret.max(0);
    }
    if ret != -1 {
        return fail("browser process was executed as a sub-process", 3);
    }

    let config = config::get();
    config::host_log(&format!(
        "start pid={} version={} build={} sandbox_info={} raw_chromium={} profile={}",
        std::process::id(),
        env!("CARGO_PKG_VERSION"),
        if cfg!(debug_assertions) { "debug" } else { "release" },
        !sandbox_info.is_null(),
        config.raw_chromium,
        config.profile_dir.display()
    ));
    for note in &config.notes {
        config::host_log(note);
    }

    let path = |path: std::path::PathBuf| CefString::from(path.to_string_lossy().as_ref());
    let mut settings = Settings {
        // The sandbox is always on. bootstrap.exe supplies `sandbox_info`.
        no_sandbox: 0,
        root_cache_path: path(config.profile_dir.clone()),
        cache_path: path(config.profile_dir.join("Default")),
        log_file: path(config.profile_dir.join("naru-cef.log")),
        persist_session_cookies: 1,
        // Never from settings: the debug port is a command-line switch the host
        // adds itself (debug builds, --naru-debug-port).
        remote_debugging_port: 0,
        ..Default::default()
    };
    if !config.raw_chromium {
        settings.user_agent = CefString::from(branding::user_agent().as_str());
        // Korean browser UI (locales\ko.pak). The "Chromium" -> "나루" string
        // replacement in branding.rs works on the Korean strings as well.
        settings.locale = CefString::from(defaults::UI_LOCALE);
    }

    let is_sandboxed = !sandbox_info.is_null() && settings.no_sandbox == 0 && !config.raw_chromium;
    SANDBOX_ACTIVE.store(is_sandboxed, Ordering::Release);

    if initialize(Some(args.as_main_args()), Some(&settings), Some(&mut app), sandbox_info) != 1 {
        // E.g. another instance already owns this profile (process singleton).
        let code = get_exit_code();
        return fail(&format!("CEF did not initialize (exit code {code})"), code);
    }

    run_message_loop();
    #[cfg(windows)]
    frame::inline_media::shutdown();
    media_window::shutdown();
    // Before CEF goes away: held API requests are answered, the running AI
    // request is cancelled and the workspace is saved.
    api::shutdown();
    app::release_client();
    shutdown();
    config::host_log("clean shutdown");
    0
}

#[cfg(test)]
mod startup_error_tests {
    use super::{error_log_dir, write_startup_error};
    use std::path::Path;

    #[test]
    fn error_log_dir_prefers_profile_then_local_app_data() {
        let profile = Path::new("C:\\Users\\test\\profile");
        let local = Path::new("C:\\Users\\test\\AppData\\Local");
        assert_eq!(
            error_log_dir(Some(profile), Some(local)).as_deref(),
            Some(Path::new("C:\\Users\\test\\profile\\cef-errors"))
        );
        assert_eq!(
            error_log_dir(None, Some(local)).as_deref(),
            Some(Path::new("C:\\Users\\test\\AppData\\Local\\NaruBrowser\\cef-errors"))
        );
        assert_eq!(error_log_dir(None, None), None);
    }

    #[test]
    fn write_startup_error_uses_unique_create_new_file_and_refuses_clobber() {
        let dir = std::env::temp_dir().join(format!(
            "naru-cef-startup-error-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let path = write_startup_error(&dir, 4242, 123456, "first failure").expect("first write");
        assert!(path.ends_with("naru-cef-error-4242-123456.txt"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first failure");

        let duplicate = write_startup_error(&dir, 4242, 123456, "overwrite attempt");
        assert_eq!(
            duplicate.expect_err("duplicate must fail").kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first failure");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
