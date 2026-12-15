//! Fail-closed foreground window OCR capture for Windows (`WinRT OcrEngine`).
//!
//! Enforces a 5-stage pre-gate before calling `PrintWindow`, verifies `GetWindowDisplayAffinity`
//! both before and after `PrintWindow` (TOCTOU defense), isolates WinRT COM calls on a dedicated
//! MTA worker thread (`naru-win-ocr-mta`) over a bounded `sync_channel(1)`, scrubs extracted text
//! immediately with `ocr_summary::scrub_ocr_snippet`, and volatile-zeroizes pixel/text buffers.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::atomic::{compiler_fence, Ordering};
use std::time::{Duration, Instant};

use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use super::ocr_summary;

pub const MAX_OCR_CAPTURE_WIDTH: u32 = 1_600;
pub const MAX_OCR_CAPTURE_HEIGHT: u32 = 1_000;
pub const MAX_OCR_CAPTURE_BYTES: usize = 16 * 1024 * 1024; // 16 MiB hard ceiling
pub const MIN_OCR_COOLDOWN: Duration = Duration::from_secs(30);
pub const MAX_WINDOW_TITLE_UNITS: usize = 512;

const WDA_NONE: u32 = 0;

/// Case-insensitive sensitive window title tokens matched after control/BiDi stripping
/// and inline whitespace normalization.
const SENSITIVE_TITLE_TOKENS: &[&str] = &[
    "vault",
    "password",
    "passkey",
    "login",
    "log in",
    "sign in",
    "signin",
    "checkout",
    "payment",
    "billing",
    "credit card",
    "bank",
    "banking",
    "otp",
    "totp",
    "2fa",
    "mfa",
    "incognito",
    "inprivate",
    "private browsing",
    "keepass",
    "1password",
    "bitwarden",
    "금고",
    "비밀번호",
    "로그인",
    "결제",
    "카드",
    "은행",
    "뱅킹",
    "인증번호",
    "시크릿",
    "비공개",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcrSkipReason {
    Disabled,
    CooldownActive,
    OwnProcess,
    ProtectedDisplayAffinity,
    MinimizedOrHidden,
    SensitiveWindowTitle,
    BlockedOrUnlistedApp,
    OversizedOrEmptySurface,
    EngineUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrubbedOcrCapture {
    pub app_name: String,
    pub window_title: String,
    pub snippet: String,
    pub captured_at_unix: u64,
}

/// Zeroizing 32bpp BGRA pixel buffer whose used and spare capacity are wiped via
/// volatile writes followed by a `SeqCst` compiler fence on `Drop`.
pub struct ZeroizingPixels(Vec<u8>);

impl ZeroizingPixels {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for ZeroizingPixels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ZeroizingPixels([REDACTED; {} bytes])", self.0.len())
    }
}

impl Drop for ZeroizingPixels {
    fn drop(&mut self) {
        volatile_zeroize_vec(&mut self.0);
    }
}

/// Volatile-zeroizes an initialized byte slice and issues a `SeqCst` compiler fence.
pub(crate) fn volatile_zeroize_slice(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        // SAFETY: `byte` is a valid aligned mutable reference within `buf`.
        unsafe {
            std::ptr::write_volatile(byte, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// Volatile-zeroizes both initialized bytes and spare capacity of a `Vec<u8>`.
pub(crate) fn volatile_zeroize_vec(buf: &mut Vec<u8>) {
    volatile_zeroize_slice(buf.as_mut_slice());
    for uninit in buf.spare_capacity_mut() {
        // SAFETY: writing zero to spare capacity before deallocation is valid.
        unsafe {
            std::ptr::write_volatile(uninit.as_mut_ptr(), 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// Volatile-zeroizes both initialized bytes and spare capacity of a `String`.
pub(crate) fn volatile_zeroize_string(s: &mut String) {
    let mut bytes = std::mem::take(s).into_bytes();
    volatile_zeroize_vec(&mut bytes);
}

#[cfg(windows)]
pub(crate) fn volatile_zeroize_u16_slice(buf: &mut [u16]) {
    for unit in buf.iter_mut() {
        // SAFETY: `unit` is a valid aligned mutable reference within `buf`.
        unsafe {
            std::ptr::write_volatile(unit, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// Metadata snapshot of the foreground window inspected by the 5-stage pre-gate.
#[derive(Clone)]
pub struct WindowSnapshot {
    pub hwnd: usize,
    pub pid: u32,
    pub own_pid: u32,
    pub exe_name: Option<String>,
    pub raw_title: String,
    pub is_visible: bool,
    pub is_iconic: bool,
    pub display_affinity: Option<u32>,
}

impl fmt::Debug for WindowSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowSnapshot")
            .field("hwnd", &self.hwnd)
            .field("pid", &self.pid)
            .field("own_pid", &self.own_pid)
            .field("exe_name", &self.exe_name)
            .field("raw_title", &"[REDACTED]")
            .field("is_visible", &self.is_visible)
            .field("is_iconic", &self.is_iconic)
            .field("display_affinity", &self.display_affinity)
            .finish()
    }
}

impl Drop for WindowSnapshot {
    fn drop(&mut self) {
        volatile_zeroize_string(&mut self.raw_title);
    }
}

pub trait WindowCaptureProvider {
    fn snapshot_foreground(&self) -> Option<WindowSnapshot>;
    fn capture_window(
        &self,
        hwnd: usize,
        expected_pid: u32,
    ) -> Result<(u32, u32, ZeroizingPixels), OcrSkipReason>;
}

pub trait OcrEngineProvider {
    fn is_available(&self) -> bool;
    fn recognize_bgra(
        &self,
        width: u32,
        height: u32,
        pixels: ZeroizingPixels,
    ) -> Result<String, OcrSkipReason>;
}

/// Returns `true` if `raw_title` contains any sensitive authentication, vault,
/// payment, banking, or private-browsing token (case-insensitive).
pub fn is_sensitive_window_title(raw_title: &str) -> bool {
    let mut normalized = String::with_capacity(raw_title.len());
    let mut prev_space = false;
    for ch in raw_title.chars() {
        if matches!(ch.general_category(), GeneralCategory::Format) {
            continue;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space && !normalized.is_empty() {
                normalized.push(' ');
                prev_space = true;
            }
            continue;
        }
        for lower in ch.to_lowercase() {
            normalized.push(lower);
        }
        prev_space = false;
    }
    if normalized.ends_with(' ') {
        normalized.pop();
    }
    let matched = SENSITIVE_TITLE_TOKENS
        .iter()
        .any(|token| normalized.contains(token));
    volatile_zeroize_string(&mut normalized);
    matched
}

/// Executes the fail-closed 5-stage capture pre-gate prior to `PrintWindow`.
pub fn evaluate_pre_gate(
    snapshot: &WindowSnapshot,
    allowed_apps: &BTreeSet<String>,
) -> Result<String, OcrSkipReason> {
    if snapshot.pid == 0 || snapshot.pid == snapshot.own_pid {
        return Err(OcrSkipReason::OwnProcess);
    }
    if snapshot.display_affinity != Some(WDA_NONE) {
        return Err(OcrSkipReason::ProtectedDisplayAffinity);
    }
    if snapshot.hwnd == 0 || !snapshot.is_visible || snapshot.is_iconic {
        return Err(OcrSkipReason::MinimizedOrHidden);
    }
    let Some(canonical_app) = snapshot.exe_name.as_deref().and_then(super::allowed_app) else {
        return Err(OcrSkipReason::BlockedOrUnlistedApp);
    };
    if !allowed_apps.contains(&canonical_app) {
        return Err(OcrSkipReason::BlockedOrUnlistedApp);
    }
    if is_sensitive_window_title(&snapshot.raw_title) {
        return Err(OcrSkipReason::SensitiveWindowTitle);
    }
    Ok(canonical_app)
}

/// Runs the full OCR capture pipeline against abstract window capture and OCR engine providers.
pub fn capture_with_providers<C: WindowCaptureProvider, E: OcrEngineProvider>(
    allowed_apps: &BTreeSet<String>,
    last_ocr_at: Option<Instant>,
    now: Instant,
    now_unix: u64,
    capturer: &C,
    engine: &E,
) -> Result<ScrubbedOcrCapture, OcrSkipReason> {
    if allowed_apps.is_empty() {
        return Err(OcrSkipReason::BlockedOrUnlistedApp);
    }
    if last_ocr_at.is_some_and(|prev| now.duration_since(prev) < MIN_OCR_COOLDOWN) {
        return Err(OcrSkipReason::CooldownActive);
    }

    let snapshot = capturer
        .snapshot_foreground()
        .ok_or(OcrSkipReason::MinimizedOrHidden)?;
    let app_name = evaluate_pre_gate(&snapshot, allowed_apps)?;
    if !engine.is_available() {
        return Err(OcrSkipReason::EngineUnavailable);
    }

    let hwnd = snapshot.hwnd;
    let pid = snapshot.pid;
    let window_title = ocr_summary::scrub_title(&snapshot.raw_title);
    drop(snapshot);

    let (width, height, pixels) = capturer.capture_window(hwnd, pid)?;
    let byte_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(OcrSkipReason::OversizedOrEmptySurface)?;
    if width == 0
        || height == 0
        || width > MAX_OCR_CAPTURE_WIDTH
        || height > MAX_OCR_CAPTURE_HEIGHT
        || byte_len > MAX_OCR_CAPTURE_BYTES
        || pixels.len() != byte_len
    {
        return Err(OcrSkipReason::OversizedOrEmptySurface);
    }

    let mut raw_text = engine.recognize_bgra(width, height, pixels)?;
    let snippet = ocr_summary::scrub_ocr_snippet(&raw_text);
    volatile_zeroize_string(&mut raw_text);

    Ok(ScrubbedOcrCapture {
        app_name,
        window_title,
        snippet,
        captured_at_unix: now_unix,
    })
}

/// Returns whether the local Windows WinRT `OcrEngine` can be created for user profile languages.
pub fn is_ocr_available() -> bool {
    #[cfg(windows)]
    {
        win_backend::is_ocr_available()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Captures and OCR-scans the current foreground window on Windows using fail-closed pre-gates,
/// RAII GDI DIB capture, and the dedicated MTA WinRT worker thread.
#[cfg(windows)]
pub fn capture_foreground_ocr(
    allowed_apps: &BTreeSet<String>,
    last_ocr_at: Option<Instant>,
    now: Instant,
    now_unix: u64,
) -> Result<ScrubbedOcrCapture, OcrSkipReason> {
    capture_with_providers(
        allowed_apps,
        last_ocr_at,
        now,
        now_unix,
        &win_backend::WinWindowCapturer,
        &win_backend::WinOcrEngine,
    )
}

#[cfg(not(windows))]
pub fn capture_foreground_ocr(
    _allowed_apps: &BTreeSet<String>,
    _last_ocr_at: Option<Instant>,
    _now: Instant,
    _now_unix: u64,
) -> Result<ScrubbedOcrCapture, OcrSkipReason> {
    Err(OcrSkipReason::EngineUnavailable)
}

#[cfg(windows)]
mod win_backend {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::mpsc::{self, SyncSender, TrySendError};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use windows::core::Interface;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::{OcrEngine, OcrResult};
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    };
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::WinRT::IBufferByteAccess;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, PW_RENDERFULLCONTENT};

    use super::{
        volatile_zeroize_slice, volatile_zeroize_string, OcrEngineProvider, OcrSkipReason,
        WindowCaptureProvider, WindowSnapshot, ZeroizingPixels, MAX_OCR_CAPTURE_BYTES,
        MAX_OCR_CAPTURE_HEIGHT, MAX_OCR_CAPTURE_WIDTH,
    };
    use crate::context_activity::{ocr_summary, windows as win_ctx};

    const OCR_WORKER_TIMEOUT: Duration = Duration::from_secs(5);

    struct OwnedWindowDc {
        hwnd: HWND,
        hdc: HDC,
    }

    impl OwnedWindowDc {
        fn acquire(hwnd: HWND) -> Option<Self> {
            let hdc = unsafe { GetDC(Some(hwnd)) };
            (!hdc.is_invalid()).then_some(Self { hwnd, hdc })
        }
    }

    impl Drop for OwnedWindowDc {
        fn drop(&mut self) {
            unsafe {
                let _ = ReleaseDC(Some(self.hwnd), self.hdc);
            }
        }
    }

    struct OwnedMemDc {
        hdc: HDC,
    }

    impl OwnedMemDc {
        fn create(window_dc: &OwnedWindowDc) -> Option<Self> {
            let hdc = unsafe { CreateCompatibleDC(Some(window_dc.hdc)) };
            (!hdc.is_invalid()).then_some(Self { hdc })
        }
    }

    impl Drop for OwnedMemDc {
        fn drop(&mut self) {
            unsafe {
                let _ = DeleteDC(self.hdc);
            }
        }
    }

    struct OwnedBitmap {
        hbm: HBITMAP,
    }

    impl Drop for OwnedBitmap {
        fn drop(&mut self) {
            unsafe {
                let _ = DeleteObject(self.hbm.into());
            }
        }
    }

    struct SelectedBitmap {
        hdc: HDC,
        prev: HGDIOBJ,
    }

    impl SelectedBitmap {
        fn select(mem_dc: &OwnedMemDc, bitmap: &OwnedBitmap) -> Option<Self> {
            let prev = unsafe { SelectObject(mem_dc.hdc, bitmap.hbm.into()) };
            (!prev.is_invalid()).then_some(Self {
                hdc: mem_dc.hdc,
                prev,
            })
        }
    }

    impl Drop for SelectedBitmap {
        fn drop(&mut self) {
            unsafe {
                let _ = SelectObject(self.hdc, self.prev);
            }
        }
    }

    struct ComApartmentGuard {
        should_uninit: bool,
    }

    impl ComApartmentGuard {
        fn init_mta() -> Result<Self, ()> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr.is_ok() {
                Ok(Self {
                    should_uninit: true,
                })
            } else {
                Err(())
            }
        }
    }

    impl Drop for ComApartmentGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe { CoUninitialize() };
            }
        }
    }

    enum OcrWorkerMsg {
        Probe {
            reply: SyncSender<bool>,
        },
        Recognize {
            width: u32,
            height: u32,
            pixels: ZeroizingPixels,
            reply: SyncSender<Result<String, OcrSkipReason>>,
        },
    }

    static OCR_WORKER: OnceLock<Mutex<Option<SyncSender<OcrWorkerMsg>>>> = OnceLock::new();
    // 0 = unknown, 1 = available, 2 = unavailable
    static OCR_AVAILABILITY_CACHE: std::sync::atomic::AtomicU8 =
        std::sync::atomic::AtomicU8::new(0);

    fn update_ocr_availability_cache(available: bool) {
        OCR_AVAILABILITY_CACHE.store(
            if available { 1 } else { 2 },
            std::sync::atomic::Ordering::Release,
        );
    }

    fn worker_sender() -> Option<SyncSender<OcrWorkerMsg>> {
        let cell = OCR_WORKER.get_or_init(|| Mutex::new(None));
        let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = guard.as_ref() {
            return Some(tx.clone());
        }
        let (tx, rx) = mpsc::sync_channel::<OcrWorkerMsg>(1);
        let spawned = std::thread::Builder::new()
            .name("naru-win-ocr-mta".into())
            .spawn(move || mta_worker_loop(rx));
        if spawned.is_ok() {
            *guard = Some(tx.clone());
            Some(tx)
        } else {
            None
        }
    }

    fn mta_worker_loop(rx: mpsc::Receiver<OcrWorkerMsg>) {
        let Ok(_com_guard) = ComApartmentGuard::init_mta() else {
            update_ocr_availability_cache(false);
            while let Ok(msg) = rx.recv() {
                match msg {
                    OcrWorkerMsg::Probe { reply } => {
                        let _ = reply.send(false);
                    }
                    OcrWorkerMsg::Recognize { pixels, reply, .. } => {
                        drop(pixels);
                        let _ = reply.send(Err(OcrSkipReason::EngineUnavailable));
                    }
                }
            }
            return;
        };

        let mut cached_engine: Option<OcrEngine> = OcrEngine::TryCreateFromUserProfileLanguages().ok();
        update_ocr_availability_cache(cached_engine.is_some());

        while let Ok(msg) = rx.recv() {
            match msg {
                OcrWorkerMsg::Probe { reply } => {
                    if cached_engine.is_none() {
                        cached_engine = OcrEngine::TryCreateFromUserProfileLanguages().ok();
                    }
                    let available = cached_engine.is_some();
                    update_ocr_availability_cache(available);
                    let _ = reply.send(available);
                }
                OcrWorkerMsg::Recognize {
                    width,
                    height,
                    pixels,
                    reply,
                } => {
                    if cached_engine.is_none() {
                        cached_engine = OcrEngine::TryCreateFromUserProfileLanguages().ok();
                    }
                    update_ocr_availability_cache(cached_engine.is_some());
                    let res = match cached_engine.as_ref() {
                        Some(engine) => recognize_with_engine(engine, width, height, pixels),
                        None => {
                            drop(pixels);
                            Err(OcrSkipReason::EngineUnavailable)
                        }
                    };
                    let _ = reply.send(res);
                }
            }
        }
    }

    fn extract_ocr_result_text(result: &OcrResult) -> Result<String, OcrSkipReason> {
        if let Ok(lines) = result.Lines() {
            if let Ok(count) = lines.Size() {
                let mut combined = String::new();
                for idx in 0..count {
                    if let Ok(line) = lines.GetAt(idx) {
                        if let Ok(hstr) = line.Text() {
                            let mut line_text = hstr.to_string_lossy();
                            if !line_text.is_empty() {
                                if !combined.is_empty() {
                                    combined.push('\n');
                                }
                                combined.push_str(&line_text);
                            }
                            volatile_zeroize_string(&mut line_text);
                        }
                    }
                }
                return Ok(combined);
            }
        }
        result
            .Text()
            .map(|h| h.to_string_lossy())
            .map_err(|_| OcrSkipReason::EngineUnavailable)
    }

    fn recognize_with_engine(
        engine: &OcrEngine,
        width: u32,
        height: u32,
        pixels: ZeroizingPixels,
    ) -> Result<String, OcrSkipReason> {
        let writer = DataWriter::new().map_err(|_| OcrSkipReason::EngineUnavailable)?;
        if writer.WriteBytes(pixels.as_slice()).is_err() {
            drop(pixels);
            return Err(OcrSkipReason::EngineUnavailable);
        }
        let buffer = match writer.DetachBuffer() {
            Ok(buf) => buf,
            Err(_) => {
                drop(pixels);
                return Err(OcrSkipReason::EngineUnavailable);
            }
        };
        drop(writer);
        // Zeroize Rust pixel buffer immediately once copied into the WinRT IBuffer.
        drop(pixels);

        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            width as i32,
            height as i32,
            BitmapAlphaMode::Premultiplied,
        );

        // Zeroize intermediate WinRT IBuffer bytes via IBufferByteAccess before running OCR.
        if let Ok(byte_access) = buffer.cast::<IBufferByteAccess>() {
            if let Ok(len) = buffer.Length() {
                if let Ok(ptr) = unsafe { byte_access.Buffer() } {
                    if !ptr.is_null() && (len as usize) <= MAX_OCR_CAPTURE_BYTES {
                        // SAFETY: `IBufferByteAccess::Buffer` returns a valid pointer to `len` bytes
                        // owned by `buffer` for the lifetime of `buffer`.
                        let slice = unsafe { std::slice::from_raw_parts_mut(ptr, len as usize) };
                        volatile_zeroize_slice(slice);
                    }
                }
            }
        }
        drop(buffer);

        let bitmap = bitmap.map_err(|_| OcrSkipReason::EngineUnavailable)?;
        let op = match engine.RecognizeAsync(&bitmap) {
            Ok(op) => op,
            Err(_) => {
                let _ = bitmap.Close();
                return Err(OcrSkipReason::EngineUnavailable);
            }
        };
        let result = op.join();
        let _ = bitmap.Close();
        drop(bitmap);

        let ocr_result = result.map_err(|_| OcrSkipReason::EngineUnavailable)?;
        let mut raw_text = extract_ocr_result_text(&ocr_result)?;
        let scrubbed = ocr_summary::scrub_ocr_snippet(&raw_text);
        volatile_zeroize_string(&mut raw_text);
        Ok(scrubbed)
    }

    pub(super) fn is_ocr_available() -> bool {
        match OCR_AVAILABILITY_CACHE.load(std::sync::atomic::Ordering::Acquire) {
            1 => return true,
            2 => return false,
            _ => {}
        }
        let Some(tx) = worker_sender() else {
            return false;
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        match tx.try_send(OcrWorkerMsg::Probe { reply: reply_tx }) {
            Ok(()) => reply_rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or(false),
            Err(TrySendError::Full(_)) => {
                // Worker is currently busy running OCR (or initializing), avoid transient false on contention.
                OCR_AVAILABILITY_CACHE.load(std::sync::atomic::Ordering::Acquire) == 1
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    pub(super) struct WinWindowCapturer;

    impl WindowCaptureProvider for WinWindowCapturer {
        fn snapshot_foreground(&self) -> Option<WindowSnapshot> {
            win_ctx::foreground_window_snapshot()
        }

        fn capture_window(
            &self,
            hwnd_raw: usize,
            expected_pid: u32,
        ) -> Result<(u32, u32, ZeroizingPixels), OcrSkipReason> {
            if hwnd_raw == 0 {
                return Err(OcrSkipReason::MinimizedOrHidden);
            }
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
                return Err(OcrSkipReason::OversizedOrEmptySurface);
            }
            let raw_w = rect
                .right
                .checked_sub(rect.left)
                .ok_or(OcrSkipReason::OversizedOrEmptySurface)?;
            let raw_h = rect
                .bottom
                .checked_sub(rect.top)
                .ok_or(OcrSkipReason::OversizedOrEmptySurface)?;
            if raw_w <= 0 || raw_h <= 0 {
                return Err(OcrSkipReason::OversizedOrEmptySurface);
            }
            let width = (raw_w as u32).min(MAX_OCR_CAPTURE_WIDTH);
            let height = (raw_h as u32).min(MAX_OCR_CAPTURE_HEIGHT);
            let byte_len = (width as usize)
                .checked_mul(height as usize)
                .and_then(|n| n.checked_mul(4))
                .ok_or(OcrSkipReason::OversizedOrEmptySurface)?;
            if byte_len == 0 || byte_len > MAX_OCR_CAPTURE_BYTES {
                return Err(OcrSkipReason::OversizedOrEmptySurface);
            }

            let window_dc =
                OwnedWindowDc::acquire(hwnd).ok_or(OcrSkipReason::OversizedOrEmptySurface)?;
            let mem_dc =
                OwnedMemDc::create(&window_dc).ok_or(OcrSkipReason::OversizedOrEmptySurface)?;

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // Top-down 32bpp DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: byte_len as u32,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits_ptr: *mut c_void = std::ptr::null_mut();
            let hbm = unsafe {
                CreateDIBSection(Some(mem_dc.hdc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            }
            .map_err(|_| OcrSkipReason::OversizedOrEmptySurface)?;
            let bitmap = OwnedBitmap { hbm };
            if bits_ptr.is_null() {
                return Err(OcrSkipReason::OversizedOrEmptySurface);
            }
            let _selected = SelectedBitmap::select(&mem_dc, &bitmap)
                .ok_or(OcrSkipReason::OversizedOrEmptySurface)?;

            // TOCTOU check #1 immediately prior to PrintWindow.
            win_ctx::verify_foreground_not_sensitive(hwnd_raw, expected_pid)?;

            let printed = unsafe {
                PrintWindow(hwnd, mem_dc.hdc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT))
            };
            // SAFETY: `CreateDIBSection` allocated `byte_len` bytes at `bits_ptr` matching `bmi`.
            let dib_slice =
                unsafe { std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), byte_len) };

            if !printed.as_bool() {
                volatile_zeroize_slice(dib_slice);
                return Err(OcrSkipReason::OversizedOrEmptySurface);
            }

            // TOCTOU check #2 immediately after PrintWindow: reject frames if foreground focus,
            // visibility, display affinity, owning PID, or window title sensitivity changed.
            if let Err(reason) = win_ctx::verify_foreground_not_sensitive(hwnd_raw, expected_pid) {
                volatile_zeroize_slice(dib_slice);
                return Err(reason);
            }

            let mut out = vec![0u8; byte_len];
            out.copy_from_slice(dib_slice);
            volatile_zeroize_slice(dib_slice);

            Ok((width, height, ZeroizingPixels::new(out)))
        }
    }

    pub(super) struct WinOcrEngine;

    impl OcrEngineProvider for WinOcrEngine {
        fn is_available(&self) -> bool {
            is_ocr_available()
        }

        fn recognize_bgra(
            &self,
            width: u32,
            height: u32,
            pixels: ZeroizingPixels,
        ) -> Result<String, OcrSkipReason> {
            let Some(tx) = worker_sender() else {
                drop(pixels);
                return Err(OcrSkipReason::EngineUnavailable);
            };
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            match tx.try_send(OcrWorkerMsg::Recognize {
                width,
                height,
                pixels,
                reply: reply_tx,
            }) {
                Ok(()) => reply_rx
                    .recv_timeout(OCR_WORKER_TIMEOUT)
                    .unwrap_or(Err(OcrSkipReason::EngineUnavailable)),
                Err(TrySendError::Full(msg)) | Err(TrySendError::Disconnected(msg)) => {
                    // Dropping `msg` immediately triggers `ZeroizingPixels::drop`.
                    drop(msg);
                    Err(OcrSkipReason::CooldownActive)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct MockCapturer {
        snapshot: Option<WindowSnapshot>,
        capture_result: Result<(u32, u32, Vec<u8>), OcrSkipReason>,
        capture_calls: Cell<usize>,
    }

    impl MockCapturer {
        fn new(snapshot: Option<WindowSnapshot>, width: u32, height: u32) -> Self {
            let byte_len = (width as usize) * (height as usize) * 4;
            Self {
                snapshot,
                capture_result: Ok((width, height, vec![0xAA; byte_len])),
                capture_calls: Cell::new(0),
            }
        }
    }

    impl WindowCaptureProvider for MockCapturer {
        fn snapshot_foreground(&self) -> Option<WindowSnapshot> {
            self.snapshot.clone()
        }

        fn capture_window(
            &self,
            _hwnd: usize,
            _expected_pid: u32,
        ) -> Result<(u32, u32, ZeroizingPixels), OcrSkipReason> {
            self.capture_calls.set(self.capture_calls.get() + 1);
            match &self.capture_result {
                Ok((w, h, bytes)) => Ok((*w, *h, ZeroizingPixels::new(bytes.clone()))),
                Err(reason) => Err(reason.clone()),
            }
        }
    }

    struct MockEngine {
        available: bool,
        output: Result<String, OcrSkipReason>,
        recognize_calls: Cell<usize>,
    }

    impl MockEngine {
        fn ok(text: &str) -> Self {
            Self {
                available: true,
                output: Ok(text.to_string()),
                recognize_calls: Cell::new(0),
            }
        }
    }

    impl OcrEngineProvider for MockEngine {
        fn is_available(&self) -> bool {
            self.available
        }

        fn recognize_bgra(
            &self,
            _width: u32,
            _height: u32,
            pixels: ZeroizingPixels,
        ) -> Result<String, OcrSkipReason> {
            self.recognize_calls.set(self.recognize_calls.get() + 1);
            drop(pixels);
            self.output.clone()
        }
    }

    fn base_snapshot() -> WindowSnapshot {
        WindowSnapshot {
            hwnd: 0x1234,
            pid: 4242,
            own_pid: 1000,
            exe_name: Some("notepad.exe".into()),
            raw_title: "notes.txt - Notepad".into(),
            is_visible: true,
            is_iconic: false,
            display_affinity: Some(WDA_NONE),
        }
    }

    fn allowed_set() -> BTreeSet<String> {
        BTreeSet::from(["notepad.exe".to_string(), "code.exe".to_string()])
    }

    #[test]
    fn pre_gate_blocks_own_process_protected_affinity_minimized_and_browsers_before_capture() {
        let apps = allowed_set();
        let now = Instant::now();
        let engine = MockEngine::ok("safe text");

        // 1. Own PID and PID 0
        for pid in [1000, 0] {
            let mut snap = base_snapshot();
            snap.pid = pid;
            let capturer = MockCapturer::new(Some(snap), 100, 100);
            let res = capture_with_providers(&apps, None, now, 1_730_000_000, &capturer, &engine);
            assert_eq!(res, Err(OcrSkipReason::OwnProcess));
            assert_eq!(capturer.capture_calls.get(), 0);
        }

        // 2. WDA_EXCLUDEFROMCAPTURE (0x11), WDA_MONITOR (1), and failed query (None)
        for affinity in [Some(0x11), Some(1), None] {
            let mut snap = base_snapshot();
            snap.display_affinity = affinity;
            let capturer = MockCapturer::new(Some(snap), 100, 100);
            let res = capture_with_providers(&apps, None, now, 1_730_000_000, &capturer, &engine);
            assert_eq!(res, Err(OcrSkipReason::ProtectedDisplayAffinity));
            assert_eq!(capturer.capture_calls.get(), 0);
        }

        // 3. Minimized or hidden window
        for (visible, iconic) in [(false, false), (true, true)] {
            let mut snap = base_snapshot();
            snap.is_visible = visible;
            snap.is_iconic = iconic;
            let capturer = MockCapturer::new(Some(snap), 100, 100);
            let res = capture_with_providers(&apps, None, now, 1_730_000_000, &capturer, &engine);
            assert_eq!(res, Err(OcrSkipReason::MinimizedOrHidden));
            assert_eq!(capturer.capture_calls.get(), 0);
        }

        // 4. Blocked browser executables & unlisted apps
        for exe in ["chrome.exe", "msedge.exe", "naru-cef.exe", "calc.exe"] {
            let mut snap = base_snapshot();
            snap.exe_name = Some(exe.into());
            let capturer = MockCapturer::new(Some(snap), 100, 100);
            let res = capture_with_providers(&apps, None, now, 1_730_000_000, &capturer, &engine);
            assert_eq!(res, Err(OcrSkipReason::BlockedOrUnlistedApp));
            assert_eq!(capturer.capture_calls.get(), 0);
        }
        assert_eq!(engine.recognize_calls.get(), 0);
    }

    #[test]
    fn pre_gate_blocks_sensitive_window_titles_before_capture() {
        let apps = allowed_set();
        let now = Instant::now();
        let engine = MockEngine::ok("never captured");

        for title in [
            "Naru Vault",
            "로그인 - 포털",
            "Checkout - Store",
            "InPrivate",
            "1Password",
            "Bitwarden Desktop",
            "KeePassXC",
            "Pa\u{200B}ssword Manager",
            "Credit   Card Entry",
            "비밀번호 변경",
            "결제 확인",
            "인증번호 입력",
        ] {
            let mut snap = base_snapshot();
            snap.raw_title = title.into();
            let capturer = MockCapturer::new(Some(snap), 100, 100);
            let res = capture_with_providers(&apps, None, now, 1_730_000_000, &capturer, &engine);
            assert_eq!(
                res,
                Err(OcrSkipReason::SensitiveWindowTitle),
                "title not blocked: {title}"
            );
            assert_eq!(capturer.capture_calls.get(), 0);
        }
        assert_eq!(engine.recognize_calls.get(), 0);
    }

    #[test]
    fn cooldown_enforces_30_seconds_and_unavailable_engine_skips_capture() {
        let apps = allowed_set();
        let t0 = Instant::now();
        let capturer = MockCapturer::new(Some(base_snapshot()), 64, 64);
        let engine = MockEngine::ok("hello");

        let under_cooldown = capture_with_providers(
            &apps,
            Some(t0),
            t0 + Duration::from_secs(29),
            1_730_000_029,
            &capturer,
            &engine,
        );
        assert_eq!(under_cooldown, Err(OcrSkipReason::CooldownActive));
        assert_eq!(capturer.capture_calls.get(), 0);

        let unavail_engine = MockEngine {
            available: false,
            output: Err(OcrSkipReason::EngineUnavailable),
            recognize_calls: Cell::new(0),
        };
        let unavailable = capture_with_providers(
            &apps,
            Some(t0),
            t0 + Duration::from_secs(30),
            1_730_000_030,
            &capturer,
            &unavail_engine,
        );
        assert_eq!(unavailable, Err(OcrSkipReason::EngineUnavailable));
        assert_eq!(capturer.capture_calls.get(), 0);
    }

    #[test]
    fn scrubs_secrets_and_bidi_from_ocr_and_zeroizes_buffers() {
        let apps = allowed_set();
        let now = Instant::now();
        let mut snap = base_snapshot();
        snap.exe_name = Some("Notepad.EXE".into());
        snap.raw_title = "Doc \u{202E}Bearer secret12345".into();
        let capturer = MockCapturer::new(Some(snap), 64, 32);
        let engine = MockEngine::ok(
            "PAN 4532-0151-1283-0366\nToken Bearer eyJhbGciOiJIUzI1NiJ9.abc\nsk-proj-1234567890abcdef\n-----BEGIN PRIVATE KEY-----\nSECRET\n-----END PRIVATE KEY-----\n정상\u{202E}코드",
        );

        let res = capture_with_providers(&apps, None, now, 1_730_000_500, &capturer, &engine)
            .expect("safe window should capture and scrub");
        assert_eq!(capturer.capture_calls.get(), 1);
        assert_eq!(engine.recognize_calls.get(), 1);
        assert_eq!(res.app_name, "notepad.exe");
        assert!(!res.window_title.contains('\u{202E}'));
        assert!(!res.window_title.contains("secret12345"));
        assert!(res.window_title.contains("Bearer [REDACTED]"));

        assert!(!res.snippet.contains("4532-0151-1283-0366"));
        assert!(!res.snippet.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!res.snippet.contains("sk-proj-1234567890abcdef"));
        assert!(!res.snippet.contains("SECRET"));
        assert!(!res.snippet.contains('\u{202E}'));
        assert!(res.snippet.contains("[REDACTED]"));
        assert!(res.snippet.contains("정상코드"));

        // Verify volatile zeroization of pixel buffer and raw string bytes including spare capacity.
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(&[0x5A; 32]);
        let ptr = buf.as_ptr();
        volatile_zeroize_vec(&mut buf);
        // SAFETY: `buf` is still alive and owns the allocation of capacity 64.
        let raw_alloc = unsafe { std::slice::from_raw_parts(ptr, 64) };
        assert!(raw_alloc.iter().all(|&b| b == 0));

        let mut s = String::with_capacity(64);
        s.push_str("sensitive-ocr-text");
        volatile_zeroize_string(&mut s);
        assert!(s.is_empty());
    }
}
