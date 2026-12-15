//! "오프라인 웹페이지로 저장…" in the context menu of an ordinary web page:
//! one MHTML file of the page as Chromium itself serialises it.
//!
//! Only a user click starts it; there is no agent, IPC or extension path. It
//! is offered on the background of non-private http(s) main documents only.
//! The destination comes from CEF's own save dialog (`.mhtml` filter) and is
//! checked and staged by `page_pdf`'s helpers: a new file next to the
//! destination, moved onto it only when complete, never replacing a file that
//! did not exist when it was chosen or that changed since. Cancelling the
//! dialog writes nothing. Then one `Page.captureSnapshot` (`format: "mhtml"`)
//! goes over the tab's own DevTools session (no debugging port, no network
//! fetch of our own: the archive holds what the engine put into it, Unicode
//! and embedded subresources included). One archive is in flight at a time.
//! The page must be the same one (browser, main frame, URL, committed entry)
//! when the dialog closes, when the snapshot is requested, when it arrives and
//! when the file is committed. The answer size is checked on the UI thread; a
//! worker parses and checks the MHTML envelope and only then creates the
//! staging file and writes it; a last UI task commits it. Paths, URLs and page
//! contents are never logged and never part of a failure message.

use crate::page_pdf::{self, Page, Staged};
use cef::*;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

pub(crate) const LABEL: &str = "오프라인 웹페이지로 저장…";
const DIALOG_TITLE: &str = "오프라인 웹페이지로 저장";
const FAILURE_TITLE: &str = "오프라인 웹페이지 저장 실패";
const DEFAULT_NAME: &str = "page.mhtml";
const FILTER: &str = "MHTML 웹페이지|.mhtml";

const UNAVAILABLE: &str = "이 페이지는 지금 오프라인 웹페이지로 저장할 수 없습니다.";
const BUSY: &str = "다른 오프라인 웹페이지를 저장하는 중입니다. 끝난 뒤 다시 시도하세요.";
const PAGE_CHANGED: &str = "저장 위치를 고르는 동안 페이지가 바뀌어 저장하지 않았습니다.";
const PAGE_CHANGED_WHILE_CAPTURING: &str = "페이지를 보관하는 동안 페이지가 바뀌어 저장하지 않았습니다.";
const CAPTURE_FAILED: &str = "Chromium이 이 페이지를 MHTML로 만들지 못했습니다. 기존 파일은 그대로입니다.";
const CAPTURE_TIMEOUT: &str = "페이지 보관이 끝나지 않아 저장하지 않았습니다. 기존 파일은 그대로입니다.";
const BAD_ARCHIVE: &str = "보관 결과가 올바른 MHTML이 아니거나 너무 커서 저장하지 않았습니다.";
const SAVE_NOT_STARTED: &str = "MHTML 저장 작업을 시작하지 못했습니다. 기존 파일은 그대로입니다.";
const NOT_MHTML: &str = "MHTML 파일(.mhtml)로만 저장할 수 있습니다.";

/// Archive and DevTools answer limits (bytes). Chromium's MHTML is ASCII
/// apart from rare raw UTF-8 headers; JSON escaping of CR/LF and quotes stays
/// well below doubling it.
const MAX_MHTML_BYTES: usize = 96 * 1024 * 1024;
const MAX_ANSWER_BYTES: usize = MAX_MHTML_BYTES * 2 + 4096;
const TIMEOUT_MS: i64 = 60_000;
/// DevTools message ids of this module: above `page_png` (2_000_000_000 up to
/// 2_099_999_999) and below `i32::MAX`.
const MESSAGE_BASE: u32 = 2_100_000_000;
const MESSAGE_SPAN: u32 = 40_000_000;

/// Set while one archive is between its snapshot request and its end.
static IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Ownership of [`IN_FLIGHT`]; released when the last holder is dropped,
/// whichever way the archive ends (commit, failure, timeout, CEF dropping a task).
struct Busy;

impl Busy {
    fn take() -> Option<Self> {
        IN_FLIGHT.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).ok().map(|_| Self)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// The host of an ordinary, non-private web page `browser` shows now.
fn archive_host(browser: &Browser) -> Option<(Page, BrowserHost)> {
    let page = Page::of(browser)?;
    if crate::tabs::is_off_the_record(browser) {
        return None;
    }
    Some((page, browser.host()?))
}

pub(crate) fn available(browser: &Browser) -> bool {
    archive_host(browser).is_some()
}

/// The menu item was clicked: ask where to save.
pub(crate) fn start(browser: &Browser) {
    let Some((page, host)) = archive_host(browser) else {
        page_pdf::notify_failure(browser, FAILURE_TITLE, UNAVAILABLE);
        return;
    };
    let mut filters = CefStringList::new();
    filters.append(FILTER);
    let mut callback = Chosen::new(browser.clone(), page);
    let default_name = CefString::from(DEFAULT_NAME);
    #[cfg(debug_assertions)]
    let default_name = std::env::var("NARU_TEST_MHTML_TARGET")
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
            if let Some(expected) = std::env::var_os("NARU_TEST_MHTML_TARGET") {
                match chosen.as_deref().filter(|path| !path.is_empty()) {
                    None => crate::config::host_log("MHTML fixture: save dialog cancelled"),
                    Some(path) if page_pdf::same_fixture_path(std::path::Path::new(path), std::path::Path::new(&expected)) => {
                        crate::config::host_log("MHTML fixture: destination confirmed")
                    }
                    Some(_) => {
                        crate::config::host_log("MHTML fixture: destination mismatch");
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

/// What a snapshot in flight owns. The registration lives until the answer
/// (or the timeout) and is released from a UI task, never inside its own
/// callback. `pending` (destination and the in-flight token) and `browser`
/// are held only while the answer is awaited; the timeout task, which
/// outlives the snapshot, then finds nothing to keep alive.
struct Shot {
    registration: Option<Registration>,
    pending: Option<(page_pdf::Target, Busy)>,
    browser: Option<Browser>,
}

fn capture_to(browser: &Browser, page: &Page, chosen: &std::path::Path) -> Result<(), String> {
    let (now, host) = archive_host(browser).ok_or(UNAVAILABLE)?;
    if &now != page {
        return Err(PAGE_CHANGED.to_string());
    }
    // Only checked here: no file is created before the archive has arrived.
    let target = page_pdf::target_with(chosen, "mhtml", NOT_MHTML)?;
    let busy = Busy::take().ok_or(BUSY)?;
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let message_id = (MESSAGE_BASE + NEXT.fetch_add(1, Ordering::Relaxed) % MESSAGE_SPAN) as i32;
    let shot = Arc::new(Mutex::new(Shot { registration: None, pending: Some((target, busy)), browser: Some(browser.clone()) }));
    let mut observer = Observer::new(browser.clone(), page.clone(), message_id, shot.clone());
    // No registration, no answer: nothing to wait for (`shot` drops the token).
    let registration = host.add_dev_tools_message_observer(Some(&mut observer)).ok_or(CAPTURE_FAILED)?;
    let message = json!({
        "id": message_id,
        "method": "Page.captureSnapshot",
        "params": { "format": "mhtml" },
    })
    .to_string();
    if host.send_dev_tools_message(Some(message.as_bytes())) != 1 {
        // Not inside the observer's own callback: released right here.
        drop(registration);
        lock(&shot).pending = None;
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
            let pending = {
                let mut shot = lock(&self.shot);
                shot.browser = None;
                shot.pending.take()
            };
            release(&self.shot, 0, false);
            // Already timed out: the answer is not wanted any more.
            let Some((target, busy)) = pending else {
                return;
            };
            if let Err(message) = begin_save(&self.browser, &self.page, target, busy, success, result) {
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
                // Dropping the pending pair also ends the in-flight token.
                let waiting = self.timeout && shot.pending.take().is_some();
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
fn release(shot: &Arc<Mutex<Shot>>, delay_ms: i64, timeout: bool) {
    let mut task = Release::new(shot.clone(), timeout);
    post_delayed_task(ThreadId::UI, Some(&mut task), delay_ms);
}

// ---------------------------------------------------------------- saving

/// The answer arrived (UI thread): after the cheap checks, the archive is
/// parsed and written by a worker; its result is committed by a UI task.
fn begin_save(
    browser: &Browser,
    page: &Page,
    target: page_pdf::Target,
    busy: Busy,
    success: i32,
    result: Option<&[u8]>,
) -> Result<(), String> {
    let answer = result.unwrap_or_default();
    if success == 0 {
        return Err(CAPTURE_FAILED.to_string());
    }
    if answer.is_empty() || answer.len() > MAX_ANSWER_BYTES {
        return Err(BAD_ARCHIVE.to_string());
    }
    if archive_host(browser).map(|(now, _)| now).as_ref() != Some(page) {
        return Err(PAGE_CHANGED_WHILE_CAPTURING.to_string());
    }
    let answer = answer.to_vec();
    let slot = Arc::new(Mutex::new(None));
    let mut task = Commit::new(browser.clone(), page.clone(), slot.clone(), Arc::new(Mutex::new(Some(busy))));
    std::thread::Builder::new()
        .name("naru-mhtml-save".into())
        .spawn(move || {
            *slot.lock().unwrap_or_else(|error| error.into_inner()) = Some(write_mhtml(target, &answer));
            drop(answer);
            // Not posted (CEF shutting down): the task, the staging file and the token are dropped.
            post_task(ThreadId::UI, Some(&mut task));
        })
        .map(drop)
        .map_err(|_| SAVE_NOT_STARTED.to_string())
}

type Written = Arc<Mutex<Option<Result<Staged, String>>>>;

/// Worker: checks the answer, writes the archive through the handle the
/// staging file was created with. A failure removes the staging file.
fn write_mhtml(target: page_pdf::Target, answer: &[u8]) -> Result<Staged, String> {
    use std::io::Write;
    let mhtml = mhtml_from_answer(answer).ok_or(BAD_ARCHIVE)?;
    let (staged, mut file) = Staged::create_file(target).map_err(|error| format!("임시 MHTML 파일을 만들 수 없습니다: {error}"))?;
    let written = file.write_all(mhtml.as_bytes()).and_then(|()| file.sync_all());
    // Closed before the file is moved or removed.
    drop(file);
    written.map_err(|error| format!("MHTML 파일을 쓸 수 없습니다: {error}"))?;
    Ok(staged)
}

wrap_task! {
    struct Commit {
        browser: Browser,
        page: Page,
        written: Written,
        busy: Arc<Mutex<Option<Busy>>>,
    }

    impl Task {
        fn execute(&self) {
            let Some(result) = self.written.lock().unwrap_or_else(|error| error.into_inner()).take() else {
                return;
            };
            // The page must still be the one that was archived; else `staged` is dropped.
            let outcome = result.and_then(|staged| {
                if archive_host(&self.browser).map(|(now, _)| now).as_ref() != Some(&self.page) {
                    return Err(PAGE_CHANGED_WHILE_CAPTURING.to_string());
                }
                page_pdf::commit(staged, "MHTML")
            });
            // The archive has ended either way.
            drop(self.busy.lock().unwrap_or_else(|error| error.into_inner()).take());
            match outcome {
                #[cfg(debug_assertions)]
                Ok(()) if std::env::var_os("NARU_TEST_MHTML_TARGET").is_some() => {
                    crate::config::host_log("MHTML fixture: archive saved");
                }
                Ok(()) => {}
                Err(message) => page_pdf::notify_failure(&self.browser, FAILURE_TITLE, &message),
            }
        }
    }
}

// ---------------------------------------------------------------- archive

/// The MHTML inside a `Page.captureSnapshot` answer, checked, unchanged.
fn mhtml_from_answer(answer: &[u8]) -> Option<String> {
    if answer.is_empty() || answer.len() > MAX_ANSWER_BYTES {
        return None;
    }
    let mut value: Value = serde_json::from_slice(answer).ok()?;
    let Value::String(mhtml) = value.get_mut("data")?.take() else {
        return None;
    };
    is_acceptable_mhtml(&mhtml).then_some(mhtml)
}

/// A MIME envelope whose top-level type is `multipart/related` with a
/// boundary, a first part opened by it and a closing delimiter.
fn is_acceptable_mhtml(mhtml: &str) -> bool {
    if mhtml.is_empty() || mhtml.len() > MAX_MHTML_BYTES {
        return false;
    }
    let Some((head, body)) = mhtml.split_once("\r\n\r\n").or_else(|| mhtml.split_once("\n\n")) else {
        return false;
    };
    let Some(boundary) = related_boundary(head) else {
        return false;
    };
    let open = format!("--{boundary}");
    let close = format!("--{boundary}--");
    body.trim_start().starts_with(&open) && body.trim_end().ends_with(&close)
}

/// The `boundary` of a `Content-Type: multipart/related` header in `head`
/// (folded continuation lines joined).
fn related_boundary(head: &str) -> Option<String> {
    let mut fields: Vec<String> = Vec::new();
    for line in head.lines() {
        let line = line.trim_end_matches('\r');
        match fields.last_mut() {
            Some(last) if line.starts_with([' ', '\t']) => {
                last.push(' ');
                last.push_str(line.trim());
            }
            _ => fields.push(line.to_string()),
        }
    }
    let value = fields.iter().find_map(|field| {
        let (name, value) = field.split_once(':')?;
        name.trim().eq_ignore_ascii_case("content-type").then(|| value.trim())
    })?;
    let mut params = value.split(';').map(str::trim);
    if !params.next()?.eq_ignore_ascii_case("multipart/related") {
        return None;
    }
    let boundary = params.find_map(|param| {
        let (key, value) = param.split_once('=')?;
        key.trim().eq_ignore_ascii_case("boundary").then(|| value.trim().trim_matches('"').to_string())
    })?;
    // RFC 2046 asks for 1..=70 characters; the engine's own output is not
    // second-guessed beyond a sane bound and no line breaks.
    (!boundary.is_empty() && boundary.len() <= 200 && !boundary.contains(['\r', '\n'])).then_some(boundary)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shaped like Blink's output: folded Content-Type, two parts, UTF-8 text.
    fn archive(boundary: &str) -> String {
        format!(
            "From: <Saved by Blink>\r\nSnapshot-Content-Location: https://example.test/\r\nSubject: =?utf-8?Q?=ED=95=9C?=\r\n\
             MIME-Version: 1.0\r\nContent-Type: multipart/related;\r\n\ttype=\"text/html\";\r\n\tboundary=\"{boundary}\"\r\n\r\n\
             \r\n--{boundary}\r\nContent-Type: text/html\r\nContent-Location: https://example.test/\r\n\r\n<p>한글 페이지</p>\r\n\
             --{boundary}\r\nContent-Type: image/png\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n\
             --{boundary}--\r\n"
        )
    }

    #[test]
    fn mhtml_envelope_is_checked_before_any_write() {
        let boundary = "----MultipartBoundary--abc123----";
        assert_eq!(related_boundary("Content-Type: multipart/related;\r\n\tboundary=\"b\"").as_deref(), Some("b"));
        assert!(is_acceptable_mhtml(&archive(boundary)));
        // Not an archive, wrong type, missing or unclosed boundary.
        assert!(!is_acceptable_mhtml("<html>not an archive</html>"));
        assert!(!is_acceptable_mhtml(&archive(boundary).replace("multipart/related", "text/html")));
        assert!(!is_acceptable_mhtml(&archive(boundary).replace(&format!("--{boundary}--"), "")));
        assert!(!is_acceptable_mhtml("MIME-Version: 1.0\r\nContent-Type: multipart/related\r\n\r\n--x\r\n"));
        assert!(!is_acceptable_mhtml(&archive(&"b".repeat(201))));
    }

    #[test]
    fn answer_keeps_the_engine_text_unchanged() {
        let mhtml = archive("----MultipartBoundary--x----");
        let answer = json!({ "data": mhtml }).to_string();
        assert_eq!(mhtml_from_answer(answer.as_bytes()).unwrap(), mhtml);
        assert!(mhtml_from_answer(json!({ "data": "plain text" }).to_string().as_bytes()).is_none());
        assert!(mhtml_from_answer(json!({ "data": 1 }).to_string().as_bytes()).is_none());
        assert!(mhtml_from_answer(b"{}").is_none());
        assert!(mhtml_from_answer(b"").is_none());
    }

    #[test]
    fn one_archive_at_a_time() {
        let first = Busy::take().expect("free at first");
        assert!(Busy::take().is_none());
        drop(first);
        drop(Busy::take().expect("free again after the first ended"));
    }
}
