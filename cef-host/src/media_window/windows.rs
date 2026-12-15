//! One lazily-created STA, window and controller. All COM objects stay on the
//! window thread. Only the latest explicit request is retained during startup.
use super::allows;
use naru_browser::windows_security::{prepare_private_directory, AclPolicy, HeldDirectory};
use std::{
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    thread::{self, JoinHandle},
};
use webview2_com::{take_pwstr, Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    core::{w, Interface, BOOL, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{COLOR_WINDOW, HBRUSH},
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::WindowsAndMessaging::*,
    },
};

type MediaResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const NAVIGATE: u32 = WM_APP + 1;
const LAYOUT: u32 = WM_APP + 2;
const FOCUS: u32 = WM_APP + 3;
const CLASS: PCWSTR = w!("NaruMediaWindow");
static WORKER: Mutex<Option<Worker>> = Mutex::new(None);

struct Worker {
    thread: JoinHandle<()>,
    mailbox: Arc<Mutex<Mailbox>>,
}

#[derive(Default)]
struct Mailbox {
    window: Option<isize>,
    next: Option<String>,
    stopping: bool,
}

fn signal(hwnd: HWND, message: u32) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0));
    }
}

pub(super) fn open(raw: &str, profile: &Path) {
    let mut slot = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(worker) = slot.as_ref() {
        let mut mail = worker.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        if !worker.thread.is_finished() && !mail.stopping {
            mail.next = Some(raw.to_owned());
            if let Some(hwnd) = mail.window {
                signal(HWND(hwnd as _), NAVIGATE);
            }
            return;
        }
    }
    if let Some(old) = slot.take() {
        let _ = old.thread.join();
    }
    let mailbox = Arc::new(Mutex::new(Mailbox {
        next: Some(raw.to_owned()),
        ..Mailbox::default()
    }));
    let state = mailbox.clone();
    let folder = profile.join("naru").join("media-webview2");
    let started = thread::Builder::new()
        .name("naru-media".into())
        .spawn(move || {
            if run(folder, &state).is_err() {
                crate::config::host_log("media: window creation failed");
            }
        });
    match started {
        Ok(thread) => *slot = Some(Worker { thread, mailbox }),
        Err(_) => crate::config::host_log("media: unable to start window thread"),
    }
}

pub(super) fn shutdown() {
    let Some(worker) = WORKER.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    {
        let mut mail = worker.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        mail.stopping = true;
        if let Some(hwnd) = mail.window {
            signal(HWND(hwnd as _), WM_CLOSE);
        }
    }
    // The bootstrap can unload this DLL as soon as RunWinMain returns.
    let _ = worker.thread.join();
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_SIZE | WM_MOVE => signal(hwnd, LAYOUT),
        WM_SETFOCUS => signal(hwnd, FOCUS),
        WM_CLOSE => {
            // Close the controller before its parent HWND is destroyed.
            PostQuitMessage(0);
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, w, l)
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

fn create_window() -> MediaResult<Window> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 as usize + 1) as _),
            ..Default::default()
        };
        // The class remains registered when the user closes and reopens the player.
        if RegisterClassW(&class) == 0
            && windows::Win32::Foundation::GetLastError()
                != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS
        {
            return Err("window class unavailable".into());
        }
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!("나루 영상 창 · 여는 중…"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1080,
            680,
            None,
            None,
            Some(instance),
            None,
        )?;
        Ok(Window(hwnd))
    }
}

fn run(folder: PathBuf, state: &Mutex<Mailbox>) -> MediaResult<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let _apartment = Apartment;
    let parent = create_window()?;
    let hwnd = parent.0;
    {
        let mut mail = state.lock().unwrap_or_else(|e| e.into_inner());
        if mail.stopping {
            return Ok(());
        }
        mail.window = Some(hwnd.0 as isize);
    }
    let player = Player::start(hwnd, &folder);
    if state.lock().unwrap_or_else(|e| e.into_inner()).stopping {
        return Ok(());
    }
    if let Err(error) = &player {
        // WebView2 pumps native messages while creating the environment. A close
        // during that wait has already consumed WM_QUIT; do not start a second loop.
        if matches!(
            error.downcast_ref::<webview2_com::Error>(),
            Some(webview2_com::Error::TaskCanceled)
        ) {
            return Ok(());
        }
        crate::config::host_log("media: WebView2 startup failed (runtime or profile unavailable)");
        unsafe {
            let _ = SetWindowTextW(hwnd, w!("나루 영상 창 · 열 수 없음"));
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE::default(), w!("STATIC"),
                w!("영상 창을 열지 못했습니다.\r\n\r\nMicrosoft Edge WebView2 런타임 설치 여부와 나루 프로필 폴더의 쓰기 권한을 확인한 뒤 창을 닫고 다시 열어 주세요."),
                WS_CHILD | WS_VISIBLE, 32, 36, 520, 180, Some(hwnd), None, None, None,
            );
        }
    }
    signal(hwnd, NAVIGATE);
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        if msg.hwnd == hwnd {
            match msg.message {
                NAVIGATE => {
                    let next = {
                        let mut mail = state.lock().unwrap_or_else(|e| e.into_inner());
                        if mail.stopping {
                            break;
                        }
                        mail.next.take()
                    };
                    let Some(address) = next else { continue };
                    unsafe {
                        if IsIconic(hwnd).as_bool() {
                            let _ = ShowWindow(hwnd, SW_RESTORE);
                        }
                        let _ = SetForegroundWindow(hwnd);
                    }
                    if let Ok(player) = &player {
                        if player.navigate(&address).is_err() {
                            crate::config::host_log("media: navigation failed");
                        }
                    }
                    continue;
                }
                LAYOUT | FOCUS => {
                    if let Ok(player) = &player {
                        let _ = player.update(hwnd, msg.message == FOCUS);
                    }
                    continue;
                }
                _ => {}
            }
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let mut mail = state.lock().unwrap_or_else(|e| e.into_inner());
    mail.stopping = true;
    mail.window = None;
    drop(mail);
    drop(player);
    crate::config::host_log("media: window closed");
    Ok(())
}

struct Player {
    controller: ICoreWebView2Controller,
    _profile: HeldDirectory,
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe {
            let _ = self.controller.Close();
        }
    }
}

impl Player {
    fn start(hwnd: HWND, folder: &Path) -> MediaResult<Self> {
        let profile = prepare_private_directory(folder, AclPolicy::default())?;
        let dir = HSTRING::from(folder.as_os_str());
        let (tx, rx) = mpsc::channel();
        CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe {
                CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &dir, None, &handler)
                    .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |result, env| {
                result?;
                let _ = tx.send(env);
                Ok(())
            }),
        )?;
        let env = rx.recv()?.ok_or("WebView2 environment unavailable")?;
        // The loader can apply a machine-level data-directory override. Never
        // load a page under a different browser's user-data folder.
        unsafe {
            let mut actual = PWSTR::null();
            env.cast::<ICoreWebView2Environment7>()?
                .UserDataFolder(&mut actual)?;
            if std::fs::canonicalize(take_pwstr(actual))? != std::fs::canonicalize(folder)? {
                return Err("unexpected media profile".into());
            }
        }
        let (tx, rx) = mpsc::channel();
        CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe {
                env.CreateCoreWebView2Controller(hwnd, &handler)
                    .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |result, controller| {
                result?;
                let _ = tx.send(controller);
                Ok(())
            }),
        )?;
        let player = Self {
            controller: rx.recv()?.ok_or("WebView2 controller unavailable")?,
            _profile: profile,
        };
        unsafe {
            let view = player.controller.CoreWebView2()?;
            configure(&view, hwnd)?;
            player.update(hwnd, false)?;
            player.controller.SetIsVisible(true)?;
        }
        crate::config::host_log("media: isolated WebView2 window ready");
        Ok(player)
    }

    fn navigate(&self, address: &str) -> windows::core::Result<()> {
        unsafe {
            self.controller
                .CoreWebView2()?
                .Navigate(&HSTRING::from(address))?;
            self.controller
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
        }
    }

    fn update(&self, hwnd: HWND, focus: bool) -> windows::core::Result<()> {
        unsafe {
            if focus {
                return self
                    .controller
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
            let mut bounds = RECT::default();
            GetClientRect(hwnd, &mut bounds)?;
            self.controller.SetBounds(bounds)?;
            self.controller.NotifyParentWindowPositionChanged()
        }
    }
}

// WebView2 owns the handlers until controller.Close(). None of the callbacks
// captures a COM reference or a CEF object.
pub(crate) unsafe fn configure_page(
    view: &ICoreWebView2,
    permit: impl Fn(&str) -> bool + 'static,
) -> windows::core::Result<()> {
    let settings = view.Settings()?;
    settings.SetIsWebMessageEnabled(false)?;
    settings.SetAreHostObjectsAllowed(false)?;
    settings.SetAreDevToolsEnabled(false)?;
    settings.SetAreDefaultContextMenusEnabled(false)?;
    let autofill = settings.cast::<ICoreWebView2Settings4>()?;
    autofill.SetIsPasswordAutosaveEnabled(false)?;
    autofill.SetIsGeneralAutofillEnabled(false)?;

    let mut token = 0;
    view.add_NavigationStarting(
        &NavigationStartingEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut address = PWSTR::null();
                if args.Uri(&mut address).is_err() || !permit(&take_pwstr(address)) {
                    args.SetCancel(true)?;
                }
            }
            Ok(())
        })),
        &mut token,
    )?;
    view.add_NewWindowRequested(
        &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
            if let Some(args) = args {
                args.SetHandled(true)?;
            }
            Ok(())
        })),
        &mut token,
    )?;
    view.cast::<ICoreWebView2_18>()?
        .add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
    view.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
        &DownloadStartingEventHandler::create(Box::new(|_, args| {
            if let Some(args) = args {
                args.SetCancel(true)?;
            }
            Ok(())
        })),
        &mut token,
    )?;
    view.add_PermissionRequested(
        &PermissionRequestedEventHandler::create(Box::new(|_, args| {
            if let Some(args) = args {
                let mut kind = COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION;
                args.PermissionKind(&mut kind)?;
                if let Some(state) = permission_state_for_kind(kind) {
                    args.SetState(state)?;
                }
            }
            Ok(())
        })),
        &mut token,
    )?;
    Ok(())
}

/// Keeps sensitive host permissions denied while letting WebView2 handle
/// autoplay and unmapped/DRM permissions (e.g. `PROTECTED_MEDIA_IDENTIFIER`,
/// storage access) using its default policy.
fn permission_state_for_kind(
    kind: COREWEBVIEW2_PERMISSION_KIND,
) -> Option<COREWEBVIEW2_PERMISSION_STATE> {
    if kind == COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY {
        return Some(COREWEBVIEW2_PERMISSION_STATE_ALLOW);
    }
    if kind == COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION {
        return None;
    }
    if matches!(
        kind,
        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE
            | COREWEBVIEW2_PERMISSION_KIND_CAMERA
            | COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION
            | COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS
            | COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS
            | COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ
            | COREWEBVIEW2_PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS
            | COREWEBVIEW2_PERMISSION_KIND_FILE_READ_WRITE
            | COREWEBVIEW2_PERMISSION_KIND_LOCAL_FONTS
            | COREWEBVIEW2_PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES
            | COREWEBVIEW2_PERMISSION_KIND_WINDOW_MANAGEMENT
    ) {
        return Some(COREWEBVIEW2_PERMISSION_STATE_DENY);
    }
    None
}

unsafe fn configure(view: &ICoreWebView2, hwnd: HWND) -> windows::core::Result<()> {
    configure_page(view, allows)?;
    let mut token = 0;
    view.add_SourceChanged(
        &SourceChangedEventHandler::create(Box::new(move |view, _| {
            if let Some(view) = view {
                let mut source = PWSTR::null();
                view.Source(&mut source)?;
                if let Ok(url) = url::Url::parse(&take_pwstr(source)) {
                    let title = format!("나루 영상 창  ·  {}", url.origin().ascii_serialization());
                    SetWindowTextW(hwnd, &HSTRING::from(title))?;
                }
            }
            Ok(())
        })),
        &mut token,
    )?;
    view.add_WindowCloseRequested(
        &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
            signal(hwnd, WM_CLOSE);
            Ok(())
        })),
        &mut token,
    )?;
    let mut restore = false;
    view.add_ContainsFullScreenElementChanged(
        &ContainsFullScreenElementChangedEventHandler::create(Box::new(move |view, _| {
            if let Some(view) = view {
                let mut full = BOOL::default();
                view.ContainsFullScreenElement(&mut full)?;
                if full.as_bool() {
                    restore = !IsZoomed(hwnd).as_bool();
                    if restore {
                        let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                    }
                } else if restore {
                    restore = false;
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
            }
            Ok(())
        })),
        &mut token,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_policy_allows_autoplay_keeps_unknown_drm_default_and_denies_sensitive() {
        assert_eq!(
            permission_state_for_kind(COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY),
            Some(COREWEBVIEW2_PERMISSION_STATE_ALLOW)
        );
        assert_eq!(
            permission_state_for_kind(COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION),
            None
        );
        for sensitive in [
            COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
            COREWEBVIEW2_PERMISSION_KIND_CAMERA,
            COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION,
            COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS,
            COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS,
            COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ,
            COREWEBVIEW2_PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS,
            COREWEBVIEW2_PERMISSION_KIND_FILE_READ_WRITE,
            COREWEBVIEW2_PERMISSION_KIND_LOCAL_FONTS,
            COREWEBVIEW2_PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES,
            COREWEBVIEW2_PERMISSION_KIND_WINDOW_MANAGEMENT,
        ] {
            assert_eq!(
                permission_state_for_kind(sensitive),
                Some(COREWEBVIEW2_PERMISSION_STATE_DENY)
            );
        }
    }
}
