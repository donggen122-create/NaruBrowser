//! "현재 화면을 PNG로 저장…" in the context menu of an ordinary web page
//! (docs/PARITY_MATRIX.md, browser.general).
//!
//! Only a user click starts it. The destination comes from CEF's own save
//! dialog (`.png` filter) and is checked and staged by `page_pdf`'s helpers:
//! a new file next to the destination, moved onto it only when complete, never
//! replacing a file that did not exist when it was chosen. Nothing is captured
//! before a destination was chosen. Then one `Page.captureScreenshot`
//! (`format: "png"`, `captureBeyondViewport: false`, no clip: the visible web
//! contents of this tab only) goes over the tab's own DevTools session; no
//! debugging port is opened. The page must be the same one (browser, main
//! frame, URL, committed entry) when the dialog closes, when the image
//! arrives and when the file is committed. The answer size is checked on the
//! UI thread; a worker thread decodes and checks the PNG (signature, header,
//! size limits, end chunk) and only then creates the staging file and writes
//! it; a last UI task commits it. A destination that was replaced-by-choice
//! and changed meanwhile is kept. Paths, URLs and image data are never logged
//! and never part of a failure message.

use crate::page_pdf::{self, Page, Staged};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use cef::*;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

pub(crate) const LABEL: &str = "현재 화면을 PNG로 저장…";
const DIALOG_TITLE: &str = "PNG로 저장";
const FAILURE_TITLE: &str = "PNG 저장 실패";
const DEFAULT_NAME: &str = "screenshot.png";
const FILTER: &str = "PNG 이미지|.png";

const UNAVAILABLE: &str = "이 페이지는 지금 PNG로 저장할 수 없습니다.";
const PAGE_CHANGED: &str = "저장 위치를 고르는 동안 페이지가 바뀌어 저장하지 않았습니다.";
const PAGE_CHANGED_WHILE_CAPTURING: &str = "화면을 캡처하는 동안 페이지가 바뀌어 저장하지 않았습니다.";
const CAPTURE_FAILED: &str = "Chromium이 현재 화면을 캡처하지 못했습니다. 기존 파일은 그대로입니다.";
const CAPTURE_TIMEOUT: &str = "화면 캡처가 끝나지 않아 저장하지 않았습니다. 기존 파일은 그대로입니다.";
const BAD_IMAGE: &str = "캡처 결과가 올바른 PNG가 아니거나 너무 커서 저장하지 않았습니다.";
const SAVE_NOT_STARTED: &str = "PNG 저장 작업을 시작하지 못했습니다. 기존 파일은 그대로입니다.";
const NOT_PNG: &str = "PNG 파일(.png)로만 저장할 수 있습니다.";

/// Decoded image and DevTools answer limits (bytes), and image bounds (pixels).
const MAX_PNG_BYTES: usize = 32 * 1024 * 1024;
const MAX_ANSWER_BYTES: usize = MAX_PNG_BYTES / 3 * 4 + 4096;
const MAX_SIDE: u32 = 16_384;
const MAX_PIXELS: u64 = 80_000_000;
const TIMEOUT_MS: i64 = 20_000;
/// DevTools message ids of this module; other modules use ids far below
/// (`agent`) or from 1_000_000_000 up to 1_999_999_999 (`rt_engine`).
const MESSAGE_BASE: u32 = 2_000_000_000;
const MESSAGE_SPAN: u32 = 100_000_000;

pub(crate) fn available(browser: &Browser) -> bool {
    Page::of(browser).is_some() && browser.host().is_some()
}

/// The menu item was clicked: ask where to save.
pub(crate) fn start(browser: &Browser) {
    let (Some(page), Some(host)) = (Page::of(browser), browser.host()) else {
        page_pdf::notify_failure(browser, FAILURE_TITLE, UNAVAILABLE);
        return;
    };
    let mut filters = CefStringList::new();
    filters.append(FILTER);
    let mut callback = Chosen::new(browser.clone(), page);
    let default_name = CefString::from(DEFAULT_NAME);
    #[cfg(debug_assertions)]
    let default_name = std::env::var("NARU_TEST_PNG_TARGET")
        .map(|path| CefString::from(path.as_str()))
        .unwrap_or(default_name);
    host.run_file_dialog(
        FileDialogMode::SAVE,
        Some(&CefString::from(DIALOG_TITLE)),
        Some(&default_name),
        Some(&mut filters),
        Some(&mut callback),
    );
}

wrap_run_file_dialog_callback! {
    struct Chosen {
        browser: Browser,
        page: Page,
    }

    impl RunFileDialogCallback {
        fn on_file_dialog_dismissed(&self, file_paths: Option<&mut CefStringList>) {
            let chosen = file_paths.and_then(|list| std::mem::take(list).into_iter().next());
            #[cfg(debug_assertions)]
            if let Some(expected) = std::env::var_os("NARU_TEST_PNG_TARGET") {
                match chosen.as_deref().filter(|path| !path.is_empty()) {
                    None => crate::config::host_log("PNG fixture: save dialog cancelled"),
                    Some(path) if page_pdf::same_fixture_path(std::path::Path::new(path), std::path::Path::new(&expected)) => {
                        crate::config::host_log("PNG fixture: destination confirmed")
                    }
                    Some(_) => {
                        crate::config::host_log("PNG fixture: destination mismatch");
                        return;
                    }
                }
            }
            // Cancelled (or the browser went away): nothing was touched.
            let Some(chosen) = chosen.filter(|path| !path.is_empty()) else {
                return;
            };
            if let Err(message) = capture_to(&self.browser, &self.page, std::path::Path::new(&chosen)) {
                page_pdf::notify_failure(&self.browser, FAILURE_TITLE, &message);
            }
        }
    }
}

/// What a capture in flight owns. The registration lives until the answer (or
/// the timeout) and is released from a UI task, never inside its own callback.
/// `target` and `browser` are held only while the answer is awaited; the
/// timeout task, which outlives the capture, then finds nothing to keep alive.
struct Shot {
    registration: Option<Registration>,
    target: Option<page_pdf::Target>,
    browser: Option<Browser>,
}

fn capture_to(browser: &Browser, page: &Page, chosen: &std::path::Path) -> Result<(), String> {
    if Page::of(browser).as_ref() != Some(page) {
        return Err(PAGE_CHANGED.to_string());
    }
    let host = browser.host().ok_or(UNAVAILABLE)?;
    // Only checked here: no file is created before the image has arrived.
    let target = page_pdf::target_with(chosen, "png", NOT_PNG)?;
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let message_id = (MESSAGE_BASE + NEXT.fetch_add(1, Ordering::Relaxed) % MESSAGE_SPAN) as i32;
    let shot = Arc::new(Mutex::new(Shot { registration: None, target: Some(target), browser: Some(browser.clone()) }));
    let mut observer = Observer::new(browser.clone(), page.clone(), message_id, shot.clone());
    // No registration, no answer: nothing to wait for.
    let registration = host.add_dev_tools_message_observer(Some(&mut observer)).ok_or(CAPTURE_FAILED)?;
    let message = json!({
        "id": message_id,
        "method": "Page.captureScreenshot",
        "params": { "format": "png", "captureBeyondViewport": false },
    })
    .to_string();
    if host.send_dev_tools_message(Some(message.as_bytes())) != 1 {
        // Not inside the observer's own callback: released right here.
        drop(registration);
        return Err(CAPTURE_FAILED.to_string());
    }
    lock(&shot).registration = Some(registration);
    release(&shot, TIMEOUT_MS, true);
    Ok(())
}

fn lock(shot: &Arc<Mutex<Shot>>) -> std::sync::MutexGuard<'_, Shot> {
    shot.lock().unwrap_or_else(|error| error.into_inner())
}

wrap_dev_tools_message_observer! {
    struct Observer {
        browser: Browser,
        page: Page,
        message_id: i32,
        shot: Arc<Mutex<Shot>>,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_message(&self, _browser: Option<&mut Browser>, _message: Option<&[u8]>) -> i32 {
            // Not handled here: CEF then calls the typed callbacks below.
            0
        }

        fn on_dev_tools_method_result(
            &self,
            _browser: Option<&mut Browser>,
            message_id: i32,
            success: i32,
            result: Option<&[u8]>,
        ) {
            // Answers to the commands of other modules are not ours.
            if message_id != self.message_id {
                return;
            }
            let target = {
                let mut shot = lock(&self.shot);
                shot.browser = None;
                shot.target.take()
            };
            release(&self.shot, 0, false);
            // Already timed out: the answer is not wanted any more.
            let Some(target) = target else {
                return;
            };
            if let Err(message) = begin_save(&self.browser, &self.page, target, success, result) {
                page_pdf::notify_failure(&self.browser, FAILURE_TITLE, &message);
            }
        }
    }
}

wrap_task! {
    struct Release {
        shot: Arc<Mutex<Shot>>,
        timeout: bool,
    }

    impl Task {
        fn execute(&self) {
            let (registration, unfinished) = {
                let mut shot = lock(&self.shot);
                let waiting = self.timeout && shot.target.take().is_some();
                (shot.registration.take(), if waiting { shot.browser.take() } else { None })
            };
            drop(registration);
            // Still waiting after the timeout: nothing was created yet.
            if let Some(browser) = unfinished {
                page_pdf::notify_failure(&browser, FAILURE_TITLE, CAPTURE_TIMEOUT);
            }
        }
    }
}

/// Lets go of the DevTools registration from a UI task, now or at `timeout`.
/// The task keeps only `shot`, which no longer holds the tab by then.
fn release(shot: &Arc<Mutex<Shot>>, delay_ms: i64, timeout: bool) {
    let mut task = Release::new(shot.clone(), timeout);
    post_delayed_task(ThreadId::UI, Some(&mut task), delay_ms);
}

// ---------------------------------------------------------------- saving

/// The answer arrived (UI thread): after the cheap checks, the image is
/// decoded and written by a worker; its result is committed by a UI task.
fn begin_save(browser: &Browser, page: &Page, target: page_pdf::Target, success: i32, result: Option<&[u8]>) -> Result<(), String> {
    let answer = result.unwrap_or_default();
    if success == 0 {
        return Err(CAPTURE_FAILED.to_string());
    }
    if answer.is_empty() || answer.len() > MAX_ANSWER_BYTES {
        return Err(BAD_IMAGE.to_string());
    }
    if Page::of(browser).as_ref() != Some(page) {
        return Err(PAGE_CHANGED_WHILE_CAPTURING.to_string());
    }
    let answer = answer.to_vec();
    let slot = Arc::new(Mutex::new(None));
    let mut task = Commit::new(browser.clone(), page.clone(), slot.clone());
    std::thread::Builder::new()
        .name("naru-png-save".into())
        .spawn(move || {
            *slot.lock().unwrap_or_else(|error| error.into_inner()) = Some(write_png(target, &answer));
            drop(answer);
            // Not posted (CEF shutting down): the task and with it the staging file are dropped.
            post_task(ThreadId::UI, Some(&mut task));
        })
        .map(drop)
        .map_err(|_| SAVE_NOT_STARTED.to_string())
}

type Written = Arc<Mutex<Option<Result<Staged, String>>>>;

/// Worker: checks and decodes the answer, writes it through the handle the
/// staging file was created with. A failure removes the staging file.
fn write_png(target: page_pdf::Target, answer: &[u8]) -> Result<Staged, String> {
    use std::io::Write;
    let png = png_from_answer(answer).ok_or(BAD_IMAGE)?;
    let (staged, mut file) = Staged::create_file(target).map_err(|error| format!("임시 PNG 파일을 만들 수 없습니다: {error}"))?;
    let written = file.write_all(&png).and_then(|()| file.sync_all());
    // Closed before the file is moved or removed.
    drop(file);
    written.map_err(|error| format!("PNG 파일을 쓸 수 없습니다: {error}"))?;
    Ok(staged)
}

wrap_task! {
    struct Commit {
        browser: Browser,
        page: Page,
        written: Written,
    }

    impl Task {
        fn execute(&self) {
            let Some(result) = self.written.lock().unwrap_or_else(|error| error.into_inner()).take() else {
                return;
            };
            // The page must still be the one that was captured; else `staged` is dropped.
            let outcome = result.and_then(|staged| {
                if Page::of(&self.browser).as_ref() != Some(&self.page) {
                    return Err(PAGE_CHANGED_WHILE_CAPTURING.to_string());
                }
                page_pdf::commit(staged, "PNG")
            });
            if let Err(message) = outcome {
                page_pdf::notify_failure(&self.browser, FAILURE_TITLE, &message);
            }
        }
    }
}

// ---------------------------------------------------------------- image

/// The PNG inside a `Page.captureScreenshot` answer, checked.
fn png_from_answer(answer: &[u8]) -> Option<Vec<u8>> {
    if answer.is_empty() || answer.len() > MAX_ANSWER_BYTES {
        return None;
    }
    let value: Value = serde_json::from_slice(answer).ok()?;
    let png = STANDARD.decode(value.get("data")?.as_str()?).ok()?;
    is_acceptable_png(&png).then_some(png)
}

/// Signature, a 13-byte IHDR first, sane dimensions, and a closing IEND chunk.
fn is_acceptable_png(png: &[u8]) -> bool {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    const IEND: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];
    if png.len() < 8 + 25 + IEND.len() || png.len() > MAX_PNG_BYTES {
        return false;
    }
    if png[..8] != SIGNATURE || png[8..12] != [0, 0, 0, 13] || &png[12..16] != b"IHDR" {
        return false;
    }
    let side = |at: usize| u32::from_be_bytes([png[at], png[at + 1], png[at + 2], png[at + 3]]);
    let (width, height) = (side(16), side(20));
    (1..=MAX_SIDE).contains(&width)
        && (1..=MAX_SIDE).contains(&height)
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
        && png.ends_with(&IEND)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal well-formed frame: signature, IHDR(width x height), IEND.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        bytes.extend_from_slice(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]);
        bytes
    }

    #[test]
    fn png_checks_run_before_any_write() {
        assert!(is_acceptable_png(&png(1280, 720)));
        assert!(!is_acceptable_png(&png(0, 720)));
        assert!(!is_acceptable_png(&png(MAX_SIDE + 1, 1)));
        assert!(!is_acceptable_png(&png(MAX_SIDE, MAX_SIDE)));
        let mut wrong = png(10, 10);
        wrong[1] = b'X';
        assert!(!is_acceptable_png(&wrong));
        let mut cut = png(10, 10);
        cut.truncate(cut.len() - 1);
        assert!(!is_acceptable_png(&cut));
        assert!(!is_acceptable_png(b"not a png"));
    }

    #[test]
    fn answer_must_carry_a_png() {
        let encoded = |bytes: &[u8]| STANDARD.encode(bytes);
        let good = png(64, 48);
        let answer = json!({ "data": encoded(&good) }).to_string();
        assert_eq!(png_from_answer(answer.as_bytes()).unwrap(), good);
        let text = json!({ "data": encoded(b"hello world, not an image at all") }).to_string();
        assert!(png_from_answer(text.as_bytes()).is_none());
        assert!(png_from_answer(b"{}").is_none());
        assert!(png_from_answer(b"").is_none());
    }
}
