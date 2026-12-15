use std::ffi::c_void;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowDisplayAffinity, GetWindowTextW, IsIconic, IsWindowVisible,
};

use super::allowed_app;
use super::win_ocr::{
    volatile_zeroize_string, volatile_zeroize_u16_slice, WindowSnapshot, MAX_WINDOW_TITLE_UNITS,
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(attributes: *const c_void, initial_owner: i32, name: *const u16)
        -> *mut c_void;
    fn GetLastError() -> u32;
    fn SetLastError(code: u32);
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn QueryFullProcessImageNameW(
        process: *mut c_void,
        flags: u32,
        name: *mut u16,
        length: *mut u32,
    ) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetForegroundWindow() -> *mut c_void;
    fn GetWindowThreadProcessId(window: *mut c_void, pid: *mut u32) -> u32;
}

const ERROR_ALREADY_EXISTS: u32 = 183;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

// Kernel handles can be used and closed from other threads of this process.
struct Handle(usize);

impl Handle {
    fn new(raw: *mut c_void) -> Option<Self> {
        (!raw.is_null()).then(|| Self(raw as usize))
    }

    fn raw(&self) -> *mut c_void {
        self.0 as *mut c_void
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.raw()) };
    }
}

pub(super) struct Lease {
    _handle: Handle,
}

impl Lease {
    pub(super) fn acquire(name: &str) -> Result<Option<Self>, &'static str> {
        let name: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
        let (handle, result) = unsafe {
            SetLastError(0);
            let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            (handle, GetLastError())
        };
        let handle = Handle::new(handle).ok_or("Windows 활동 수집 권한을 확보할 수 없습니다.")?;
        // The object lives as long as its handle. No thread owns the mutex itself.
        Ok((result != ERROR_ALREADY_EXISTS).then_some(Self { _handle: handle }))
    }
}

fn query_process_basename(pid: u32) -> Option<String> {
    let process = Handle::new(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
    // The OS exposes the executable through a path. Convert only the basename.
    let mut image = vec![0u16; 32_768];
    let mut length = image.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process.raw(), 0, image.as_mut_ptr(), &mut length) } == 0
    {
        return None;
    }
    let basename = image
        .get(..length as usize)?
        .rsplit(|&unit| matches!(unit, 47 | 92))
        .next()?;
    let basename = String::from_utf16(basename).ok()?;
    (basename.trim() == basename).then_some(basename)
}

fn is_own_executable(basename: &str) -> Option<bool> {
    let own = std::env::current_exe().ok()?;
    let own = own.file_name()?.to_str()?;
    Some(own.eq_ignore_ascii_case(basename))
}

pub(super) fn window_pid(hwnd_raw: usize) -> Option<u32> {
    if hwnd_raw == 0 {
        return None;
    }
    let mut pid = 0u32;
    if unsafe { GetWindowThreadProcessId(hwnd_raw as *mut c_void, &mut pid) } == 0 || pid == 0 {
        return None;
    }
    Some(pid)
}

pub(super) fn window_display_affinity(hwnd_raw: usize) -> Option<u32> {
    if hwnd_raw == 0 {
        return None;
    }
    let mut affinity = 0u32;
    unsafe { GetWindowDisplayAffinity(HWND(hwnd_raw as *mut c_void), &mut affinity) }.ok()?;
    Some(affinity)
}

pub(super) fn foreground_app() -> Option<String> {
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return None;
    }
    let mut pid = 0;
    if unsafe { GetWindowThreadProcessId(window, &mut pid) } == 0
        || pid == 0
        || pid == std::process::id()
    {
        return None;
    }
    let basename = query_process_basename(pid)?;
    let mut current_pid = 0;
    if unsafe { GetForegroundWindow() } != window
        || unsafe { GetWindowThreadProcessId(window, &mut current_pid) } == 0
        || current_pid != pid
    {
        return None;
    }
    let app = allowed_app(&basename)?;
    if is_own_executable(&app)? {
        return None;
    }
    Some(app)
}

pub(super) fn foreground_window_snapshot() -> Option<WindowSnapshot> {
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return None;
    }
    let hwnd_raw = window as usize;
    let own_pid = std::process::id();
    let mut pid = 0u32;
    if unsafe { GetWindowThreadProcessId(window, &mut pid) } == 0 || pid == 0 || pid == own_pid {
        return Some(WindowSnapshot {
            hwnd: hwnd_raw,
            pid: 0,
            own_pid,
            exe_name: None,
            raw_title: String::new(),
            is_visible: false,
            is_iconic: false,
            display_affinity: None,
        });
    }

    let hwnd = HWND(window);
    let is_visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    let is_iconic = unsafe { IsIconic(hwnd) }.as_bool();
    let display_affinity = window_display_affinity(hwnd_raw);

    let mut title_buf = [0u16; MAX_WINDOW_TITLE_UNITS + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
    let mut raw_title = if copied > 0 {
        let n = (copied as usize).min(MAX_WINDOW_TITLE_UNITS);
        String::from_utf16_lossy(&title_buf[..n])
    } else {
        String::new()
    };
    volatile_zeroize_u16_slice(&mut title_buf);

    let exe_name = query_process_basename(pid);

    let mut current_pid = 0u32;
    if unsafe { GetForegroundWindow() } != window
        || unsafe { GetWindowThreadProcessId(window, &mut current_pid) } == 0
        || current_pid != pid
    {
        volatile_zeroize_string(&mut raw_title);
        return None;
    }

    if exe_name
        .as_deref()
        .and_then(is_own_executable)
        .unwrap_or(false)
    {
        volatile_zeroize_string(&mut raw_title);
        return Some(WindowSnapshot {
            hwnd: hwnd_raw,
            pid: own_pid,
            own_pid,
            exe_name,
            raw_title: String::new(),
            is_visible,
            is_iconic,
            display_affinity,
        });
    }

    Some(WindowSnapshot {
        hwnd: hwnd_raw,
        pid,
        own_pid,
        exe_name,
        raw_title,
        is_visible,
        is_iconic,
        display_affinity,
    })
}

pub(super) fn verify_foreground_not_sensitive(
    hwnd_raw: usize,
    expected_pid: u32,
) -> Result<(), super::win_ocr::OcrSkipReason> {
    use super::win_ocr::OcrSkipReason;

    if hwnd_raw == 0 || expected_pid == 0 {
        return Err(OcrSkipReason::BlockedOrUnlistedApp);
    }
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_null() || (fg as usize) != hwnd_raw {
        return Err(OcrSkipReason::MinimizedOrHidden);
    }
    if window_pid(hwnd_raw) != Some(expected_pid) {
        return Err(OcrSkipReason::BlockedOrUnlistedApp);
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool() {
        return Err(OcrSkipReason::MinimizedOrHidden);
    }
    if window_display_affinity(hwnd_raw) != Some(0) {
        return Err(OcrSkipReason::ProtectedDisplayAffinity);
    }
    let mut title_buf = [0u16; MAX_WINDOW_TITLE_UNITS + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
    let mut raw_title = if copied > 0 {
        let n = (copied as usize).min(MAX_WINDOW_TITLE_UNITS);
        String::from_utf16_lossy(&title_buf[..n])
    } else {
        String::new()
    };
    volatile_zeroize_u16_slice(&mut title_buf);
    let sensitive = super::win_ocr::is_sensitive_window_title(&raw_title);
    volatile_zeroize_string(&mut raw_title);
    if sensitive {
        return Err(OcrSkipReason::SensitiveWindowTitle);
    }
    Ok(())
}
