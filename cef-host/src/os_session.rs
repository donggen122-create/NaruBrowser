//! Windows OS 세션 잠금·로그오프·연결 해제·절전 감지기.
//!
//! 전용 백그라운드 스레드(`naru-os-session`)에 숨겨진 최상위(top-level) 도구 창
//! (`WS_EX_TOOLWINDOW`, `dwStyle = 0`, `hWndParent = NULL`, `ShowWindow` 미호출)을 생성하여
//! CEF UI 스레드와 완전히 격리된 상태에서 `WM_WTSSESSION_CHANGE`와 `WM_POWERBROADCAST`를
//! 모두 수신하고, 잠금 트리거 발생 시 즉시 콜백(예: `vault::lock_now`)을 호출한다.
//!
//! 주의: `HWND_MESSAGE`(메시지 전용 창)는 Windows가 `WM_POWERBROADCAST`를 전달하지 않으므로
//! 사용하지 않는다.

#[allow(dead_code)]
pub const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
#[allow(dead_code)]
pub const WM_POWERBROADCAST: u32 = 0x0218;

#[allow(dead_code)]
pub const WTS_CONSOLE_DISCONNECT: usize = 0x2;
#[allow(dead_code)]
pub const WTS_REMOTE_DISCONNECT: usize = 0x4;
#[allow(dead_code)]
pub const WTS_SESSION_LOGOFF: usize = 0x6;
#[allow(dead_code)]
pub const WTS_SESSION_LOCK: usize = 0x7;
#[allow(dead_code)]
pub const PBT_APMSUSPEND: usize = 0x0004;

/// Vault 즉시 잠금을 유발하는 OS 이벤트 사유.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsLockReason {
    SessionLock,
    SessionLogoff,
    ConsoleDisconnect,
    RemoteDisconnect,
    SystemSuspend,
}

impl OsLockReason {
    #[allow(dead_code)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SessionLock => "session_lock",
            Self::SessionLogoff => "session_logoff",
            Self::ConsoleDisconnect => "console_disconnect",
            Self::RemoteDisconnect => "remote_disconnect",
            Self::SystemSuspend => "system_suspend",
        }
    }
}

/// 주어진 Win32 메시지가 Vault 즉시 잠금 트리거이면 사유를 반환한다 (순수 함수).
#[allow(dead_code)]
pub fn lock_reason_for_message(msg: u32, wparam: usize) -> Option<OsLockReason> {
    match msg {
        WM_WTSSESSION_CHANGE => match wparam {
            WTS_SESSION_LOCK => Some(OsLockReason::SessionLock),
            WTS_SESSION_LOGOFF => Some(OsLockReason::SessionLogoff),
            WTS_CONSOLE_DISCONNECT => Some(OsLockReason::ConsoleDisconnect),
            WTS_REMOTE_DISCONNECT => Some(OsLockReason::RemoteDisconnect),
            _ => None,
        },
        WM_POWERBROADCAST if wparam == PBT_APMSUSPEND => Some(OsLockReason::SystemSuspend),
        _ => None,
    }
}

/// 주어진 Win32 메시지가 Vault 즉시 잠금 트리거인지 판정한다 (순수 함수).
#[allow(dead_code)]
pub fn should_lock_on_message(msg: u32, wparam: usize) -> bool {
    lock_reason_for_message(msg, wparam).is_some()
}

#[cfg(windows)]
mod imp {
    use super::{lock_reason_for_message, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE};
    use crate::config;
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
    use std::sync::{mpsc, Arc};

    const NOTIFY_FOR_THIS_SESSION: u32 = 0;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const GWLP_USERDATA: i32 = -21;
    const WM_DESTROY: u32 = 0x0002;
    const WM_CLOSE: u32 = 0x0010;
    const WM_NCCREATE: u32 = 0x0081;
    const WM_NCDESTROY: u32 = 0x0082;

    static NEXT_CLASS_SEQ: AtomicU64 = AtomicU64::new(1);

    type WndProc = unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize;

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    struct POINT {
        x: i32,
        y: i32,
    }

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    struct MSG {
        hwnd: *mut c_void,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt: POINT,
    }

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    struct WNDCLASSEXW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: Option<WndProc>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: *mut c_void,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        h_br_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: *mut c_void,
    }

    /// Win32 SDK `CREATESTRUCTW` 전체 레이아웃 (`lp_create_params`가 첫 필드).
    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    struct CREATESTRUCTW {
        lp_create_params: *mut c_void,
        h_instance: *mut c_void,
        h_menu: *mut c_void,
        hwnd_parent: *mut c_void,
        cy: i32,
        cx: i32,
        y: i32,
        x: i32,
        style: i32,
        lpsz_name: *const u16,
        lpsz_class: *const u16,
        dw_ex_style: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
        fn GetCurrentProcessId() -> u32;
        fn GetLastError() -> u32;
        fn SetLastError(err_code: u32);
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassExW(wnd_class: *const WNDCLASSEXW) -> u16;
        fn UnregisterClassW(class_name: *const u16, h_instance: *mut c_void) -> i32;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            hwnd_parent: *mut c_void,
            h_menu: *mut c_void,
            h_instance: *mut c_void,
            lp_param: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(hwnd: *mut c_void) -> i32;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> isize;
        fn GetMessageW(
            lp_msg: *mut MSG,
            hwnd: *mut c_void,
            msg_filter_min: u32,
            msg_filter_max: u32,
        ) -> i32;
        fn TranslateMessage(lp_msg: *const MSG) -> i32;
        fn DispatchMessageW(lp_msg: *const MSG) -> isize;
        fn PostMessageW(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> i32;
        fn PostQuitMessage(exit_code: i32);
        #[cfg(target_pointer_width = "64")]
        fn GetWindowLongPtrW(hwnd: *mut c_void, index: i32) -> isize;
        #[cfg(target_pointer_width = "64")]
        fn SetWindowLongPtrW(hwnd: *mut c_void, index: i32, new_long: isize) -> isize;
        #[cfg(target_pointer_width = "32")]
        #[link_name = "GetWindowLongW"]
        fn GetWindowLongPtrW(hwnd: *mut c_void, index: i32) -> isize;
        #[cfg(target_pointer_width = "32")]
        #[link_name = "SetWindowLongW"]
        fn SetWindowLongPtrW(hwnd: *mut c_void, index: i32, new_long: isize) -> isize;
    }

    #[link(name = "wtsapi32")]
    extern "system" {
        fn WTSRegisterSessionNotification(hwnd: *mut c_void, flags: u32) -> i32;
        fn WTSUnRegisterSessionNotification(hwnd: *mut c_void) -> i32;
    }

    struct CallbackState {
        on_lock: Box<dyn Fn() + Send + Sync + 'static>,
        wts_registered: Arc<AtomicBool>,
        hwnd_shared: Arc<AtomicIsize>,
    }

    struct CreateTransfer {
        state: Option<Box<CallbackState>>,
    }

    fn to_wide_nul(text: &str) -> Vec<u16> {
        OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    unsafe fn unregister_wts_if_needed(hwnd: *mut c_void, wts_registered: &AtomicBool) {
        if wts_registered.swap(false, Ordering::AcqRel) {
            let _ = WTSUnRegisterSessionNotification(hwnd);
        }
    }

    /// `wnd_proc` 내부 로직. 호출자가 전체 본문을 `catch_unwind`로 감싼다.
    unsafe fn wnd_proc_inner(
        hwnd: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        match msg {
            WM_NCCREATE => {
                if lparam == 0 {
                    return 0;
                }
                let cs = &*(lparam as *const CREATESTRUCTW);
                if cs.lp_create_params.is_null() {
                    return 0;
                }
                let transfer = &mut *(cs.lp_create_params as *mut CreateTransfer);
                let Some(boxed) = transfer.state.take() else {
                    return 0;
                };
                let raw = Box::into_raw(boxed);
                SetLastError(0);
                let prev = SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
                if prev == 0 && GetLastError() != 0 {
                    // 소유권을 즉시 회수하여 누수를 방지한다.
                    drop(Box::from_raw(raw));
                    return 0;
                }
                1
            }
            WM_WTSSESSION_CHANGE | WM_POWERBROADCAST => {
                if let Some(reason) = lock_reason_for_message(msg, wparam) {
                    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
                    if raw != 0 {
                        let state = &*(raw as *const CallbackState);
                        if catch_unwind(AssertUnwindSafe(|| (state.on_lock)())).is_err() {
                            config::host_log(&format!(
                                "os_session: lock callback panicked (reason={})",
                                reason.as_str()
                            ));
                        }
                    }
                }
                if msg == WM_POWERBROADCAST {
                    // Win32 규약: WM_POWERBROADCAST 처리 완료 시 TRUE(1) 반환.
                    1
                } else {
                    0
                }
            }
            WM_CLOSE => {
                let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
                if raw != 0 {
                    let state = &*(raw as *const CallbackState);
                    unregister_wts_if_needed(hwnd, &state.wts_registered);
                }
                let _ = DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            WM_NCDESTROY => {
                let prev = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                if prev != 0 {
                    let state = Box::from_raw(prev as *mut CallbackState);
                    unregister_wts_if_needed(hwnd, &state.wts_registered);
                    state.hwnd_shared.store(0, Ordering::Release);
                    drop(state);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        match catch_unwind(AssertUnwindSafe(|| wnd_proc_inner(hwnd, msg, wparam, lparam))) {
            Ok(result) => result,
            Err(_) => {
                config::host_log(&format!("os_session: wnd_proc panicked (msg=0x{msg:04x})"));
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
    }

    /// OS 세션 잠금·절전 감지 스레드 가드.
    /// Drop 시 창을 닫고 워커 스레드를 안전하게 조인한다.
    #[allow(dead_code)]
    pub struct OsSessionGuard {
        hwnd: Arc<AtomicIsize>,
        wts_registered: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl OsSessionGuard {
        /// 전용 스레드(`naru-os-session`)를 기동하고 숨겨진 최상위 창 생성 및
        /// `WTSRegisterSessionNotification` 완료까지 동기 대기 후 가드를 반환한다.
        #[allow(dead_code)]
        pub fn start<F>(on_lock: F) -> Result<Self, String>
        where
            F: Fn() + Send + Sync + 'static,
        {
            let hwnd_shared = Arc::new(AtomicIsize::new(0));
            let wts_registered = Arc::new(AtomicBool::new(false));
            let (tx, rx) = mpsc::sync_channel::<Result<isize, String>>(1);

            let worker_hwnd = Arc::clone(&hwnd_shared);
            let worker_wts = Arc::clone(&wts_registered);

            let handle = std::thread::Builder::new()
                .name(String::from("naru-os-session"))
                .spawn(move || {
                    run_worker(Box::new(on_lock), worker_hwnd, worker_wts, tx);
                })
                .map_err(|err| format!("failed to spawn naru-os-session thread: {err}"))?;

            match rx.recv() {
                Ok(Ok(_)) => Ok(Self {
                    hwnd: hwnd_shared,
                    wts_registered,
                    thread: Some(handle),
                }),
                Ok(Err(err)) => {
                    let _ = handle.join();
                    Err(err)
                }
                Err(_) => {
                    let _ = handle.join();
                    Err(String::from(
                        "naru-os-session worker exited before completing initialization",
                    ))
                }
            }
        }

        /// `WTSRegisterSessionNotification` 등록 성공 여부 (비대화형 세션 진단용).
        #[allow(dead_code)]
        pub fn wts_registered(&self) -> bool {
            self.wts_registered.load(Ordering::Acquire)
        }

        /// 감시 창을 종료하고 워커 스레드가 정리될 때까지 대기한다 (멱등).
        #[allow(dead_code)]
        pub fn stop(&mut self) {
            let raw = self.hwnd.swap(0, Ordering::AcqRel);
            if raw != 0 {
                // SAFETY: `raw`는 아직 파괴되지 않았거나 파괴 직전인 본 스레드 소속 HWND이며,
                // 이미 파괴된 경우에도 PostMessageW는 안전하게 실패를 반환한다.
                unsafe {
                    let _ = PostMessageW(raw as *mut c_void, WM_CLOSE, 0, 0);
                }
            }
            if let Some(handle) = self.thread.take() {
                if handle.thread().id() != std::thread::current().id() {
                    let _ = handle.join();
                }
            }
        }

        /// 실제 Win32 메시지 송신 테스트용 HWND 접근자.
        #[cfg(test)]
        pub(crate) fn hwnd_raw(&self) -> isize {
            self.hwnd.load(Ordering::Acquire)
        }
    }

    impl Drop for OsSessionGuard {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn run_worker(
        on_lock: Box<dyn Fn() + Send + Sync + 'static>,
        hwnd_shared: Arc<AtomicIsize>,
        wts_registered: Arc<AtomicBool>,
        ready_tx: mpsc::SyncSender<Result<isize, String>>,
    ) {
        // SAFETY: 아래 블록은 Win32 창 클래스 등록, 생성, 메시지 루프 및 해제를
        // 단일 소유 스레드에서 순서대로 수행한다.
        unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
            let pid = GetCurrentProcessId();
            let seq = NEXT_CLASS_SEQ.fetch_add(1, Ordering::Relaxed);
            let class_name = format!("NaruOsSessionTopHidden_{pid}_{seq}");
            let class_wide = to_wide_nul(&class_name);
            let empty_title = to_wide_nul("");

            let wc = WNDCLASSEXW {
                cb_size: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfn_wnd_proc: Some(wnd_proc),
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: hinstance,
                h_icon: std::ptr::null_mut(),
                h_cursor: std::ptr::null_mut(),
                h_br_background: std::ptr::null_mut(),
                lpsz_menu_name: std::ptr::null(),
                lpsz_class_name: class_wide.as_ptr(),
                h_icon_sm: std::ptr::null_mut(),
            };

            if RegisterClassExW(&wc) == 0 {
                let err = GetLastError();
                let _ = ready_tx.send(Err(format!("RegisterClassExW failed (err={err})")));
                return;
            }

            let mut transfer = CreateTransfer {
                state: Some(Box::new(CallbackState {
                    on_lock,
                    wts_registered: Arc::clone(&wts_registered),
                    hwnd_shared: Arc::clone(&hwnd_shared),
                })),
            };

            // [CRITICAL-1] 숨겨진 최상위(top-level) 도구 창:
            // - hWndParent = NULL (HWND_MESSAGE 금지: WM_POWERBROADCAST 미수신)
            // - dwStyle = 0 (WS_VISIBLE 미포함)
            // - dwExStyle = WS_EX_TOOLWINDOW (작업 표시줄·Alt+Tab 미노출)
            // - ShowWindow 절대 호출 금지
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class_wide.as_ptr(),
                empty_title.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinstance,
                &mut transfer as *mut CreateTransfer as *mut c_void,
            );

            if hwnd.is_null() {
                let err = GetLastError();
                // transfer.state가 WM_NCCREATE 이전에 실패했다면 여기서 자동 드롭(누수 0),
                // WM_NCCREATE 이후 실패했다면 WM_NCDESTROY에서 이미 1회 해제됨(이중 해제 0).
                drop(transfer);
                let _ = UnregisterClassW(class_wide.as_ptr(), hinstance);
                let _ = ready_tx.send(Err(format!("CreateWindowExW failed (err={err})")));
                return;
            }

            if WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) != 0 {
                wts_registered.store(true, Ordering::Release);
            } else {
                wts_registered.store(false, Ordering::Release);
                let err = GetLastError();
                config::host_log(&format!(
                    "os_session: WTSRegisterSessionNotification failed (err={err}); continuing with WM_POWERBROADCAST"
                ));
            }

            hwnd_shared.store(hwnd as isize, Ordering::Release);
            let _ = ready_tx.send(Ok(hwnd as isize));

            let mut msg = MSG {
                hwnd: std::ptr::null_mut(),
                message: 0,
                w_param: 0,
                l_param: 0,
                time: 0,
                pt: POINT { x: 0, y: 0 },
            };

            let mut msg_ret: i32;
            loop {
                msg_ret = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
                if msg_ret <= 0 {
                    break;
                }
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }

            if msg_ret < 0 && !hwnd.is_null() {
                let _ = DestroyWindow(hwnd);
            }
            hwnd_shared.store(0, Ordering::Release);
            let _ = UnregisterClassW(class_wide.as_ptr(), hinstance);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    /// 비-Windows 환경용 no-op 스텁 가드.
    #[allow(dead_code)]
    pub struct OsSessionGuard;

    impl OsSessionGuard {
        #[allow(dead_code)]
        pub fn start<F>(_on_lock: F) -> Result<Self, String>
        where
            F: Fn() + Send + Sync + 'static,
        {
            Ok(Self)
        }

        #[allow(dead_code)]
        pub fn wts_registered(&self) -> bool {
            false
        }

        #[allow(dead_code)]
        pub fn stop(&mut self) {}

        #[cfg(test)]
        pub(crate) fn hwnd_raw(&self) -> isize {
            0
        }
    }

    impl Drop for OsSessionGuard {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

#[allow(unused_imports)]
pub use imp::OsSessionGuard;

#[cfg(test)]
mod tests {
    use super::*;

    const WTS_CONSOLE_CONNECT: usize = 0x1;
    const WTS_SESSION_UNLOCK: usize = 0x8;
    const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
    const WM_USER: u32 = 0x0400;

    #[test]
    fn should_lock_on_message_matches_exact_lock_and_suspend_events() {
        assert!(should_lock_on_message(WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK));
        assert!(should_lock_on_message(WM_WTSSESSION_CHANGE, WTS_SESSION_LOGOFF));
        assert!(should_lock_on_message(
            WM_WTSSESSION_CHANGE,
            WTS_CONSOLE_DISCONNECT
        ));
        assert!(should_lock_on_message(
            WM_WTSSESSION_CHANGE,
            WTS_REMOTE_DISCONNECT
        ));
        assert!(should_lock_on_message(WM_POWERBROADCAST, PBT_APMSUSPEND));

        assert_eq!(
            lock_reason_for_message(WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK),
            Some(OsLockReason::SessionLock)
        );
        assert_eq!(
            lock_reason_for_message(WM_WTSSESSION_CHANGE, WTS_SESSION_LOGOFF),
            Some(OsLockReason::SessionLogoff)
        );
        assert_eq!(
            lock_reason_for_message(WM_WTSSESSION_CHANGE, WTS_CONSOLE_DISCONNECT),
            Some(OsLockReason::ConsoleDisconnect)
        );
        assert_eq!(
            lock_reason_for_message(WM_WTSSESSION_CHANGE, WTS_REMOTE_DISCONNECT),
            Some(OsLockReason::RemoteDisconnect)
        );
        assert_eq!(
            lock_reason_for_message(WM_POWERBROADCAST, PBT_APMSUSPEND),
            Some(OsLockReason::SystemSuspend)
        );

        assert!(!should_lock_on_message(
            WM_WTSSESSION_CHANGE,
            WTS_SESSION_UNLOCK
        ));
        assert!(!should_lock_on_message(
            WM_WTSSESSION_CHANGE,
            WTS_CONSOLE_CONNECT
        ));
        assert!(!should_lock_on_message(
            WM_POWERBROADCAST,
            PBT_APMRESUMEAUTOMATIC
        ));
        assert!(!should_lock_on_message(WM_USER, WTS_SESSION_LOCK));
        assert!(!should_lock_on_message(WM_USER, PBT_APMSUSPEND));
    }

    #[cfg(windows)]
    #[test]
    fn win32_hidden_top_level_window_triggers_callback_contains_panic_and_cleans_up() {
        use std::ffi::c_void;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        const GWL_EXSTYLE: i32 = -20;
        const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
        const GA_ROOT: u32 = 2;

        #[link(name = "user32")]
        extern "system" {
            fn SendMessageW(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> isize;
            fn PostMessageW(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> i32;
            fn IsWindow(hwnd: *mut c_void) -> i32;
            fn IsWindowVisible(hwnd: *mut c_void) -> i32;
            fn GetParent(hwnd: *mut c_void) -> *mut c_void;
            fn GetAncestor(hwnd: *mut c_void, flags: u32) -> *mut c_void;
            #[cfg(target_pointer_width = "64")]
            fn GetWindowLongPtrW(hwnd: *mut c_void, index: i32) -> isize;
            #[cfg(target_pointer_width = "32")]
            #[link_name = "GetWindowLongW"]
            fn GetWindowLongPtrW(hwnd: *mut c_void, index: i32) -> isize;
        }

        let count = Arc::new(AtomicUsize::new(0));
        let count_cb = Arc::clone(&count);
        let mut guard = OsSessionGuard::start(move || {
            count_cb.fetch_add(1, Ordering::SeqCst);
        })
        .expect("OsSessionGuard::start must succeed");

        let raw_hwnd = guard.hwnd_raw();
        assert_ne!(raw_hwnd, 0);
        let hwnd = raw_hwnd as *mut c_void;

        // 숨겨진 최상위(top-level) WS_EX_TOOLWINDOW 속성 검증 (HWND_MESSAGE가 아님)
        unsafe {
            assert_ne!(IsWindow(hwnd), 0);
            assert_eq!(IsWindowVisible(hwnd), 0);
            assert!(GetParent(hwnd).is_null());
            assert_eq!(GetAncestor(hwnd, GA_ROOT), hwnd);
            assert_ne!(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW, 0);
        }

        // 5종 잠금 이벤트 송신 (SendMessageW + PostMessageW 혼합)
        unsafe {
            assert_eq!(
                SendMessageW(hwnd, WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, 0),
                0
            );
            assert_eq!(
                SendMessageW(hwnd, WM_WTSSESSION_CHANGE, WTS_SESSION_LOGOFF, 0),
                0
            );
            assert_eq!(
                SendMessageW(hwnd, WM_WTSSESSION_CHANGE, WTS_CONSOLE_DISCONNECT, 0),
                0
            );
            assert_eq!(
                SendMessageW(hwnd, WM_WTSSESSION_CHANGE, WTS_REMOTE_DISCONNECT, 0),
                0
            );
            assert_ne!(PostMessageW(hwnd, WM_POWERBROADCAST, PBT_APMSUSPEND, 0), 0);
        }

        let deadline = Instant::now() + Duration::from_secs(3);
        while count.load(Ordering::SeqCst) < 5 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(count.load(Ordering::SeqCst), 5);

        // 비잠금 이벤트는 콜백을 호출하지 않아야 한다.
        unsafe {
            let _ = SendMessageW(hwnd, WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK, 0);
            let _ = SendMessageW(hwnd, WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT, 0);
            let _ = SendMessageW(hwnd, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC, 0);
            let _ = SendMessageW(hwnd, WM_USER, WTS_SESSION_LOCK, 0);
        }
        assert_eq!(count.load(Ordering::SeqCst), 5);

        // 명시적 stop() 후 재호출 멱등성 및 HWND 소멸 확인
        guard.stop();
        guard.stop();
        assert_eq!(guard.hwnd_raw(), 0);
        unsafe {
            assert_eq!(IsWindow(hwnd), 0);
        }
        drop(guard);

        // 콜백 패닉 격리: 패닉 후에도 프로세스 생존 및 후속 메시지 정상 수신
        let should_panic = Arc::new(AtomicBool::new(true));
        let panic_count = Arc::new(AtomicUsize::new(0));
        let sp = Arc::clone(&should_panic);
        let pc = Arc::clone(&panic_count);
        let panic_guard = OsSessionGuard::start(move || {
            if sp.swap(false, Ordering::SeqCst) {
                panic!("simulated lock callback panic");
            }
            pc.fetch_add(1, Ordering::SeqCst);
        })
        .expect("panic test OsSessionGuard::start must succeed");

        let panic_hwnd = panic_guard.hwnd_raw() as *mut c_void;
        unsafe {
            let _ = SendMessageW(panic_hwnd, WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, 0);
            let _ = SendMessageW(panic_hwnd, WM_POWERBROADCAST, PBT_APMSUSPEND, 0);
        }
        assert_eq!(panic_count.load(Ordering::SeqCst), 1);
        drop(panic_guard);
        unsafe {
            assert_eq!(IsWindow(panic_hwnd), 0);
        }

        // 동시 다중 인스턴스(3개 병렬 생성/수신/해제) 시 클래스 충돌·UAF 없음
        let mut multi_guards = Vec::new();
        let mut multi_counts = Vec::new();
        let mut multi_hwnds = Vec::new();
        for _ in 0..3 {
            let c = Arc::new(AtomicUsize::new(0));
            let c_cb = Arc::clone(&c);
            let g = OsSessionGuard::start(move || {
                c_cb.fetch_add(1, Ordering::SeqCst);
            })
            .expect("concurrent OsSessionGuard::start must succeed");
            multi_hwnds.push(g.hwnd_raw());
            multi_counts.push(c);
            multi_guards.push(g);
        }

        for (idx, &h) in multi_hwnds.iter().enumerate() {
            assert_ne!(h, 0);
            unsafe {
                let _ = SendMessageW(h as *mut c_void, WM_POWERBROADCAST, PBT_APMSUSPEND, 0);
            }
            assert_eq!(multi_counts[idx].load(Ordering::SeqCst), 1);
        }

        drop(multi_guards);
        for h in multi_hwnds {
            unsafe {
                assert_eq!(IsWindow(h as *mut c_void), 0);
            }
        }
    }
}
