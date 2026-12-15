//! A child WebView2 controller owned by the existing Naru window. All COM
//! calls run on the CEF UI thread. Creation is asynchronous; no nested pump.
use super::{Command, Entry, Key};
use crate::config;
use naru_browser::windows_security::{prepare_private_directory, AclPolicy, HeldDirectory};
use std::{cell::Cell, rc::Rc};
use webview2_com::{take_pwstr, Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    core::{w, Interface, BOOL, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{HWND, RECT, RPC_E_CHANGED_MODE, S_FALSE, S_OK},
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetClientRect, GetParent, SetWindowPos, ShowWindow,
            HWND_TOP, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_SHOWWINDOW, SW_HIDE, WS_CHILD,
            WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_NOPARENTNOTIFY,
        },
    },
};

thread_local! { static APARTMENT: Cell<bool> = const { Cell::new(false) }; }

pub(super) fn shutdown() {
    if APARTMENT.with(|v| v.replace(false)) {
        unsafe { CoUninitialize() }
    }
}

// Chromium owns sibling windows in a Views frame. Giving WebView2 the frame
// itself lets their order obscure the page even when WebView2 reports visible.
// Keep a native child per tab so we can raise just the content rectangle.
struct ContentHost {
    parent: HWND,
    child: HWND,
}

impl ContentHost {
    fn create(parent: HWND) -> windows::core::Result<Self> {
        let child = unsafe {
            CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                w!("STATIC"),
                w!(""),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                Some(parent),
                None,
                None,
                None,
            )?
        };
        Ok(Self { parent, child })
    }
}

impl Drop for ContentHost {
    fn drop(&mut self) {
        unsafe {
            if GetParent(self.child).ok() == Some(self.parent) {
                let _ = DestroyWindow(self.child);
            }
        }
    }
}

pub(super) struct Surface {
    host: ContentHost,
    controller: ICoreWebView2Controller,
    _profile: HeldDirectory,
    visible: Cell<bool>,
    muted: Cell<bool>,
    bounds: Cell<RECT>,
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = self.controller.Close();
        }
    }
}

pub(super) struct PageInfo {
    pub address: String,
    pub title: String,
    pub back: bool,
    pub forward: bool,
    pub fullscreen: bool,
    pub audible: bool,
}

pub(super) fn start(
    key: Key,
    parent: isize,
    entry: Entry,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    if !APARTMENT.with(Cell::get) {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == S_OK || hr == S_FALSE {
            APARTMENT.with(|v| v.set(true));
        } else if hr == RPC_E_CHANGED_MODE {
            config::host_log("media: inline COM apartment mismatch (RPC_E_CHANGED_MODE)");
            return Err("COM apartment mode mismatch".into());
        } else {
            config::host_log(&format!("media: inline CoInitializeEx failed: {:?}", hr));
            hr.ok()?;
        }
    }
    let folder = config::get()
        .profile_dir
        .join("naru")
        .join("media-webview2");
    let profile = prepare_private_directory(&folder, AclPolicy::default())?;
    let dir = HSTRING::from(folder.as_os_str());
    let expected = std::fs::canonicalize(&folder)?;
    let parent = HWND(parent as _);
    let ready =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, env| {
            if !super::valid(key) {
                return Ok(());
            }
            let Some(env) = env.filter(|_| result.is_ok()) else {
                config::host_log(&format!(
                    "media: inline environment unavailable ({:?})",
                    result
                ));
                super::fail(key);
                return Ok(());
            };
            let mut actual = PWSTR::null();
            if let Err(err) = unsafe {
                env.cast::<ICoreWebView2Environment7>()
                    .and_then(|e| e.UserDataFolder(&mut actual))
            } {
                config::host_log(&format!(
                    "media: inline data directory query failed ({err:?})"
                ));
                super::fail(key);
                return Ok(());
            }
            if std::fs::canonicalize(take_pwstr(actual)).ok().as_ref() != Some(&expected) {
                config::host_log("media: inline data directory mismatch");
                super::fail(key);
                return Ok(());
            }
            let host = match ContentHost::create(parent) {
                Ok(host) => host,
                Err(err) => {
                    config::host_log(&format!("media: inline content host failed ({err:?})"));
                    super::fail(key);
                    return Ok(());
                }
            };
            let child = host.child;
            let on_controller = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                move |result, controller| {
                    let Some(controller) = controller else {
                        config::host_log(&format!(
                            "media: inline controller missing ({:?})",
                            result
                        ));
                        if super::valid(key) {
                            super::fail(key);
                        }
                        return Ok(());
                    };
                    let surface = Rc::new(Surface {
                        host,
                        controller,
                        _profile: profile,
                        visible: Cell::new(false),
                        muted: Cell::new(false),
                        bounds: Cell::new(RECT::default()),
                    });
                    if !super::valid(key) {
                        return Ok(());
                    }
                    if let Err(err) = result.and_then(|()| unsafe { surface.initialize(key, entry) }) {
                        config::host_log(&format!(
                            "media: inline controller initialization failed ({err:?})"
                        ));
                        super::fail(key);
                    } else {
                        super::ready(key, surface);
                    }
                    Ok(())
                },
            ));
            if let Err(err) = unsafe { env.CreateCoreWebView2Controller(child, &on_controller) } {
                config::host_log(&format!(
                    "media: inline controller creation call failed ({err:?})"
                ));
                super::fail(key);
            }
            Ok(())
        }));
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &dir, None, &ready)?;
    }
    Ok(())
}

impl Surface {
    unsafe fn initialize(&self, key: Key, entry: Entry) -> windows::core::Result<()> {
        self.controller.SetIsVisible(false)?;
        let view = self.controller.CoreWebView2()?;
        let address = HSTRING::from(entry.address.as_str());
        crate::media_window::windows::configure_page(&view, move |url| entry.permits(url))?;
        let mut token = 0;
        macro_rules! changed {
            ($object:expr, $add:ident, $handler:ident, $loading:expr) => {
                $object.$add(
                    &$handler::create(Box::new(move |_, _| {
                        super::page_event(key, $loading);
                        Ok(())
                    })),
                    &mut token,
                )?;
            };
        }
        changed!(view, add_SourceChanged, SourceChangedEventHandler, None);
        changed!(view, add_HistoryChanged, HistoryChangedEventHandler, None);
        changed!(
            view,
            add_DocumentTitleChanged,
            DocumentTitleChangedEventHandler,
            None
        );
        changed!(
            view,
            add_NavigationStarting,
            NavigationStartingEventHandler,
            Some(true)
        );
        changed!(
            view,
            add_NavigationCompleted,
            NavigationCompletedEventHandler,
            Some(false)
        );
        changed!(
            view,
            add_ContainsFullScreenElementChanged,
            ContainsFullScreenElementChangedEventHandler,
            None
        );
        let audio = view.cast::<ICoreWebView2_8>()?;
        changed!(
            audio,
            add_IsDocumentPlayingAudioChanged,
            IsDocumentPlayingAudioChangedEventHandler,
            None
        );
        self.controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                    let mut vk = 0;
                    args.KeyEventKind(&mut kind)?;
                    args.VirtualKey(&mut vk)?;
                    if matches!(
                        kind,
                        COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                            | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                    ) {
                        if let Some(accel) = shortcut(vk) {
                            args.SetHandled(true)?;
                            super::queue_key(key, accel);
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.Navigate(&address)
    }

    fn hide(&self) {
        if self.visible.replace(false) {
            unsafe {
                let _ = ShowWindow(self.host.child, SW_HIDE);
                let _ = self.controller.SetIsVisible(false);
            }
        }
    }

    pub fn position(&self, area: Option<(i32, i32, i32, i32, u32, bool)>, muted: bool) {
        unsafe {
            if self.muted.get() != muted
                && self
                    .controller
                    .CoreWebView2()
                    .and_then(|v| v.cast::<ICoreWebView2_8>())
                    .and_then(|a| a.SetIsMuted(muted))
                    .is_ok()
            {
                self.muted.set(muted);
            }
            let Some((left, top, width, height, scale, fullscreen)) = area else {
                self.hide();
                return;
            };
            let mut client = RECT::default();
            if GetClientRect(self.host.parent, &mut client).is_err() {
                return;
            }
            let px = |v: i32| ((v as i64 * scale as i64 + 500) / 1000) as i32;
            let bounds = if fullscreen {
                client
            } else {
                RECT {
                    left: px(left).max(0),
                    top: px(top).max(0),
                    right: px(left + width).min(client.right),
                    bottom: px(top + height).min(client.bottom),
                }
            };
            if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
                self.hide();
                return;
            }
            let w = bounds.right - bounds.left;
            let h = bounds.bottom - bounds.top;
            if SetWindowPos(
                self.host.child,
                Some(HWND_TOP),
                bounds.left,
                bounds.top,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            )
            .is_err()
            {
                return;
            }
            let was_visible = self.visible.get();
            if bounds != self.bounds.get() || !was_visible {
                if self
                    .controller
                    .SetBounds(RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    })
                    .is_err()
                {
                    return;
                }
                self.bounds.set(bounds);
            }
            let _ = self.controller.NotifyParentWindowPositionChanged();
            if !was_visible && self.controller.SetIsVisible(true).is_ok() {
                self.visible.set(true);
            }
        }
    }

    pub fn focus(&self) {
        if self.visible.get() {
            unsafe {
                let _ = self
                    .controller
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
        }
    }

    pub fn command(&self, command: Command) -> bool {
        unsafe {
            let Ok(view) = self.controller.CoreWebView2() else {
                return false;
            };
            let mut allowed = BOOL::default();
            match command {
                Command::Back => {
                    view.CanGoBack(&mut allowed).is_ok()
                        && allowed.as_bool()
                        && view.GoBack().is_ok()
                }
                Command::Forward => {
                    view.CanGoForward(&mut allowed).is_ok()
                        && allowed.as_bool()
                        && view.GoForward().is_ok()
                }
                Command::Reload => view.Reload().is_ok(),
            }
        }
    }

    pub fn read(&self) -> Option<PageInfo> {
        unsafe {
            let view = self.controller.CoreWebView2().ok()?;
            let mut raw = PWSTR::null();
            view.Source(&mut raw).ok()?;
            let address = take_pwstr(raw);
            let mut raw = PWSTR::null();
            view.DocumentTitle(&mut raw).ok()?;
            let title = take_pwstr(raw);
            let mut value = BOOL::default();
            let back = view.CanGoBack(&mut value).is_ok() && value.as_bool();
            let forward = view.CanGoForward(&mut value).is_ok() && value.as_bool();
            let fullscreen = view.ContainsFullScreenElement(&mut value).is_ok() && value.as_bool();
            let audible = view
                .cast::<ICoreWebView2_8>()
                .and_then(|a| a.IsDocumentPlayingAudio(&mut value))
                .is_ok()
                && value.as_bool();
            Some(PageInfo {
                address,
                title,
                back,
                forward,
                fullscreen,
                audible,
            })
        }
    }
}

fn shortcut(key: u32) -> Option<i32> {
    use super::super::*;
    #[link(name = "user32")]
    extern "system" {
        fn GetKeyState(key: i32) -> i16;
    }
    let down = |vk| unsafe { GetKeyState(vk) < 0 };
    Some(match (down(0x11), down(0x10), down(0x12), key) {
        (true, false, false, 0x4c) => ACCEL_FOCUS_OMNIBOX,
        (true, false, false, 0x54) => ACCEL_NEW_TAB,
        (true, true, false, 0x54) => ACCEL_REOPEN_TAB,
        (true, false, false, 0x57) => ACCEL_CLOSE_TAB,
        (true, false, false, 0x09) => ACCEL_NEXT_TAB,
        (true, true, false, 0x09) => ACCEL_PREV_TAB,
        (true, false, false, 0x52) | (false, false, false, 0x74) => ACCEL_RELOAD,
        (false, false, true, 0x25) => ACCEL_BACK,
        (false, false, true, 0x27) => ACCEL_FORWARD,
        (false, false, false, 0x7a) => ACCEL_FULLSCREEN,
        (true, false, false, n @ 0x31..=0x39) => ACCEL_TAB_1 + (n - 0x31) as i32,
        _ => return None,
    })
}
