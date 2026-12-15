//! "PDF로 저장…" in the context menu of an ordinary web page
//! (docs/PARITY_MATRIX.md, browser.page_controls).
//!
//! Only a user click starts it. The destination comes from CEF's own save
//! dialog (`run_file_dialog`, SAVE mode, `.pdf` filter); on Windows Chromium's
//! save dialog appends the filter extension and asks before replacing an
//! existing file, so an existing destination counts as confirmed. Nothing on
//! disk changes until a path was chosen. Chromium then prints the main frame
//! (`print_to_pdf`) into a new file created exclusively next to the
//! destination; only a complete print is moved onto the destination, and the
//! staging file is removed in every other case. A destination that did not
//! exist when it was chosen is never replaced. The page must be the same one
//! (browser, main frame, URL, committed entry) when the dialog closes and when
//! the print finishes, and printing must still be allowed (`IDC_PRINT`).

use cef::*;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

pub(crate) const LABEL: &str = "PDF로 저장…";
const DIALOG_TITLE: &str = "PDF로 저장";
const DEFAULT_NAME: &str = "page.pdf";
const FILTER: &str = "PDF 문서|.pdf";

const UNAVAILABLE: &str = "이 페이지는 지금 PDF로 저장할 수 없습니다.";
const PAGE_CHANGED: &str = "저장 위치를 고르는 동안 페이지가 바뀌어 저장하지 않았습니다.";
const PAGE_CHANGED_WHILE_PRINTING: &str = "인쇄하는 동안 페이지가 바뀌어 저장하지 않았습니다.";
const PRINT_FAILED: &str = "Chromium이 이 페이지를 PDF로 인쇄하지 못했습니다. 기존 파일은 그대로입니다.";
const NOT_PDF: &str = "PDF 파일(.pdf)로만 저장할 수 있습니다.";
const NO_FOLDER: &str = "저장할 폴더를 찾을 수 없습니다.";
const NOT_A_FILE: &str = "선택한 이름은 일반 파일이 아니어서 덮어쓸 수 없습니다.";
const APPEARED: &str = "같은 이름의 파일이 새로 생겨 덮어쓰지 않았습니다.";
const CHANGED: &str = "선택한 파일이 저장하는 동안 바뀌어 덮어쓰지 않았습니다.";

/// The page the item was chosen on.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Page {
    browser: i32,
    frame: String,
    url: String,
    committed: i64,
}

impl Page {
    /// The ordinary http(s) main frame `browser` shows now.
    pub(crate) fn of(browser: &Browser) -> Option<Self> {
        if browser.is_valid() == 0 {
            return None;
        }
        let frame = browser.main_frame().filter(|frame| frame.is_valid() == 1 && frame.is_main() == 1)?;
        let url = CefString::from(&frame.url()).to_string();
        if !crate::split_menu::is_web_url(&url) {
            return None;
        }
        let committed = browser
            .host()?
            .visible_navigation_entry()
            .filter(|entry| entry.is_valid() != 0)
            .map_or(0, |entry| entry.completion_time().val);
        Some(Self {
            browser: browser.identifier(),
            frame: CefString::from(&frame.identifier()).to_string(),
            url,
            committed,
        })
    }
}

/// The host of `browser` while Chromium allows printing (policy, page state).
fn print_host(browser: &Browser) -> Option<BrowserHost> {
    browser.host().filter(|host| host.can_execute_chrome_command(sys::IDC_PRINT) == 1)
}

pub(crate) fn available(browser: &Browser) -> bool {
    Page::of(browser).is_some() && print_host(browser).is_some()
}

/// The menu item was clicked: ask where to save.
pub(crate) fn start(browser: &Browser) {
    let (Some(page), Some(host)) = (Page::of(browser), print_host(browser)) else {
        notify_error(browser, UNAVAILABLE);
        return;
    };
    let mut filters = CefStringList::new();
    filters.append(FILTER);
    let mut callback = Chosen::new(browser.clone(), page);
    let default_name = CefString::from(DEFAULT_NAME);
    #[cfg(debug_assertions)]
    let default_name = std::env::var("NARU_TEST_PDF_TARGET")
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
            // `take` owns CEF's list without copying the opaque handle.
            let chosen = file_paths.and_then(|list| std::mem::take(list).into_iter().next());
            #[cfg(debug_assertions)]
            if let Some(expected) = std::env::var_os("NARU_TEST_PDF_TARGET") {
                match chosen.as_deref().filter(|path| !path.is_empty()) {
                    None => crate::config::host_log("PDF fixture: save dialog cancelled"),
                    Some(path) if same_fixture_path(Path::new(path), Path::new(&expected)) => crate::config::host_log("PDF fixture: destination confirmed"),
                    Some(_) => {
                        crate::config::host_log("PDF fixture: destination mismatch");
                        return;
                    }
                }
            }
            // Cancelled (or the browser went away): nothing was touched.
            let Some(chosen) = chosen.filter(|path| !path.is_empty()) else {
                return;
            };
            if let Err(message) = print_to(&self.browser, &self.page, Path::new(&chosen)) {
                notify_error(&self.browser, &message);
            }
        }
    }
}

#[cfg(debug_assertions)]
pub(crate) fn same_fixture_path(chosen: &Path, expected: &Path) -> bool {
    chosen.file_name().zip(expected.file_name()).is_some_and(|(a,b)| a.eq_ignore_ascii_case(b))
        && chosen.parent().and_then(|dir| fs::canonicalize(dir).ok())
            .zip(expected.parent().and_then(|dir| fs::canonicalize(dir).ok()))
            .is_some_and(|(a,b)| a == b)
}

fn print_to(browser: &Browser, page: &Page, chosen: &Path) -> Result<(), String> {
    if Page::of(browser).as_ref() != Some(page) {
        return Err(PAGE_CHANGED.to_string());
    }
    let host = print_host(browser).ok_or(UNAVAILABLE)?;
    let staged = Staged::create(target(chosen)?).map_err(|error| format!("임시 PDF 파일을 만들 수 없습니다: {error}"))?;
    // Chosen paths and staging names are UTF-8, so this never loses a char.
    let path = CefString::from(staged.temp.to_str().ok_or(NO_FOLDER)?);
    let mut callback = Printed::new(browser.clone(), page.clone(), Arc::new(Mutex::new(Some(staged))));
    host.print_to_pdf(Some(&path), Some(&PdfPrintSettings::default()), Some(&mut callback));
    Ok(())
}

wrap_pdf_print_callback! {
    struct Printed {
        browser: Browser,
        page: Page,
        // Dropped with the last reference: an unfinished staging file is
        // removed even when Chromium never answers (browser closed).
        staged: Arc<Mutex<Option<Staged>>>,
    }

    impl PdfPrintCallback {
        fn on_pdf_print_finished(&self, _path: Option<&CefString>, ok: i32) {
            let Some(staged) = self.staged.lock().ok().and_then(|mut slot| slot.take()) else {
                return;
            };
            let outcome = if ok == 0 {
                Err(PRINT_FAILED.to_string())
            } else if Page::of(&self.browser).as_ref() != Some(&self.page) {
                Err(PAGE_CHANGED_WHILE_PRINTING.to_string())
            } else {
                commit(staged, "PDF")
            };
            if let Err(message) = outcome {
                notify_error(&self.browser, &message);
            }
        }
    }
}

// ---------------------------------------------------------------- files

/// A destination the user chose; `replace` when it already existed then,
/// which the native save dialog had the user confirm.
#[derive(Debug)]
pub(crate) struct Target {
    path: PathBuf,
    replace: bool,
    /// The existing file as it was when chosen; a replacement is refused when
    /// it no longer looks like this at the end.
    seen: Option<Fingerprint>,
}

fn target(chosen: &Path) -> Result<Target, String> {
    target_with(chosen, "pdf", NOT_PDF)
}

/// Like [`target`] for files of another type: `extension` without the dot,
/// `wrong_type` is the message when the chosen name has another one.
pub(crate) fn target_with(chosen: &Path, extension: &str, wrong_type: &str) -> Result<Target, String> {
    let matches = chosen
        .extension()
        .and_then(|found| found.to_str())
        .is_some_and(|found| found.eq_ignore_ascii_case(extension));
    if !matches {
        return Err(wrong_type.to_string());
    }
    if !chosen.is_absolute() || !chosen.parent().is_some_and(Path::is_dir) {
        return Err(NO_FOLDER.to_string());
    }
    let seen = match fs::symlink_metadata(chosen) {
        Ok(metadata) if metadata.is_file() => Some(fingerprint(&metadata)),
        Ok(_) => return Err(NOT_A_FILE.to_string()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("저장 위치를 확인할 수 없습니다: {error}")),
    };
    Ok(Target { path: chosen.to_path_buf(), replace: seen.is_some(), seen })
}

/// Size and modification time: what tells that a file was changed meanwhile.
type Fingerprint = (u64, Option<std::time::SystemTime>);

fn fingerprint(metadata: &fs::Metadata) -> Fingerprint {
    (metadata.len(), metadata.modified().ok())
}

/// A new, exclusively created file next to the destination, with its
/// extension. Removed on drop unless [`Staged::finish`] moved it onto the
/// destination.
pub(crate) struct Staged {
    temp: PathBuf,
    target: Target,
    done: bool,
}

/// Moves a finished staging file onto its destination; the message says why not.
pub(crate) fn commit(staged: Staged, what: &str) -> Result<(), String> {
    staged.finish().map(drop).map_err(|error| match error.kind() {
        io::ErrorKind::AlreadyExists => APPEARED.to_string(),
        io::ErrorKind::InvalidData => CHANGED.to_string(),
        _ => format!("{what} 파일을 저장 위치로 옮기지 못했습니다: {error}"),
    })
}

impl Staged {
    pub(crate) fn create(target: Target) -> io::Result<Self> {
        Self::create_file(target).map(|(staged, _file)| staged)
    }

    /// Like [`Staged::create`], and hands out the handle the file was created
    /// with, so the content can be written without reopening the path. Close
    /// it before the staging file is finished.
    pub(crate) fn create_file(target: Target) -> io::Result<(Self, fs::File)> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let folder = target.path.parent().ok_or(io::ErrorKind::NotFound)?;
        let extension = target.path.extension().and_then(|found| found.to_str()).unwrap_or("tmp").to_ascii_lowercase();
        for _ in 0..64 {
            let name = format!("~naru-pdf-{}-{}.{extension}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            if target.path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(std::ffi::OsStr::new(&name))) {
                continue;
            }
            let temp = folder.join(name);
            // A name that exists belongs to someone else: skip it, never touch it.
            match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Ok(file) => return Ok((Self { temp, target, done: false }, file)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    /// Moves a non-empty file onto the destination in one rename. A replaced
    /// file that changed since it was chosen (`InvalidData`) is left alone.
    fn finish(mut self) -> io::Result<PathBuf> {
        if fs::metadata(&self.temp)?.len() == 0 {
            return Err(io::Error::other("빈 파일"));
        }
        if let Some(seen) = self.target.seen {
            let now = fs::symlink_metadata(&self.target.path).ok().filter(fs::Metadata::is_file);
            if now.as_ref().map(fingerprint) != Some(seen) {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        if self.target.replace {
            fs::rename(&self.temp, &self.target.path)?;
        } else {
            move_new(&self.temp, &self.target.path)?;
        }
        self.done = true;
        Ok(std::mem::take(&mut self.target.path))
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.done {
            let _ = fs::remove_file(&self.temp);
        }
    }
}

/// Rename that fails with `AlreadyExists` instead of replacing `to`.
#[cfg(windows)]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    let wide = |path: &Path| path.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both strings are NUL-terminated and outlive the call; without
    // MOVEFILE_REPLACE_EXISTING an existing `to` is left alone.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(windows))]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)?;
    let _ = fs::remove_file(from);
    Ok(())
}

// ---------------------------------------------------------------- feedback

/// Report a failed save to the window that requested it. A successful save needs no modal prompt.
fn notify_error(browser: &Browser, message: &str) {
    notify_failure(browser, "PDF 저장 실패", message);
}

#[cfg(windows)]
pub(crate) fn notify_failure(browser: &Browser, title: &str, message: &str) {
    use std::ffi::c_void;

    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(owner: *mut c_void, text: *const u16, caption: *const u16, flags: u32) -> i32;
    }
    if browser.is_valid() == 0 { return; }
    let Some(host) = browser.host() else { return };
    let owner = host.window_handle().0 as isize;
    if owner == 0 { return; }
    let text: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
    let caption: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    let _ = std::thread::Builder::new().name("naru-pdf-error".into()).spawn(move || {
        // The API borrows the terminated strings for this call.
        unsafe { MessageBoxW(owner as *mut c_void, text.as_ptr(), caption.as_ptr(), 0x30) };
    });
}

#[cfg(not(windows))]
pub(crate) fn notify_failure(_browser: &Browser, _title: &str, _message: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder of this test; the files it made are removed one by one.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("naru-page-pdf-{name}-{}", std::process::id()));
            fs::create_dir(&path).expect("fresh test folder");
            Self(path)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            for name in self.names() {
                let _ = fs::remove_file(self.0.join(name));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn destination_rules() {
        let folder = Folder::new("target");
        let existing = folder.0.join("old.PDF");
        fs::write(&existing, b"old").unwrap();
        fs::create_dir(folder.0.join("dir.pdf")).unwrap();

        assert!(!target(&folder.0.join("new.pdf")).unwrap().replace);
        assert!(target(&existing).unwrap().replace);
        assert_eq!(target(&folder.0.join("page.txt")).unwrap_err(), NOT_PDF);
        assert_eq!(target(&folder.0.join("page")).unwrap_err(), NOT_PDF);
        // A bare ".pdf" is a name without an extension.
        assert_eq!(target(&folder.0.join(".pdf")).unwrap_err(), NOT_PDF);
        assert_eq!(target(Path::new("relative.pdf")).unwrap_err(), NO_FOLDER);
        assert_eq!(target(&folder.0.join("missing").join("a.pdf")).unwrap_err(), NO_FOLDER);
        assert_eq!(target(&folder.0.join("dir.pdf")).unwrap_err(), NOT_A_FILE);
        fs::remove_dir(folder.0.join("dir.pdf")).unwrap();
    }

    #[test]
    fn finalize_edges() {
        let folder = Folder::new("finish");
        let existing = folder.0.join("old.pdf");
        fs::write(&existing, b"old").unwrap();

        // Two stagings never share a file; a failed print leaves the original.
        let first = Staged::create(target(&existing).unwrap()).unwrap();
        let second = Staged::create(target(&existing).unwrap()).unwrap();
        assert_ne!(first.temp, second.temp);
        assert_eq!(first.temp.parent(), existing.parent());
        fs::write(&first.temp, b"partial").unwrap();
        drop((first, second));
        assert_eq!(folder.names(), ["old.pdf"]);
        assert_eq!(fs::read(&existing).unwrap(), b"old");

        // An empty print is not a result.
        let empty = Staged::create(target(&existing).unwrap()).unwrap();
        assert!(empty.finish().is_err());
        assert_eq!(folder.names(), ["old.pdf"]);

        // A confirmed destination is replaced in one step.
        let staged = Staged::create(target(&existing).unwrap()).unwrap();
        fs::write(&staged.temp, b"%PDF-new").unwrap();
        assert_eq!(staged.finish().unwrap(), existing);
        assert_eq!(fs::read(&existing).unwrap(), b"%PDF-new");
        assert_eq!(folder.names(), ["old.pdf"]);

        // A chosen file that changed meanwhile is kept, not replaced.
        let staged = Staged::create(target(&existing).unwrap()).unwrap();
        fs::write(&staged.temp, b"%PDF-mine").unwrap();
        fs::write(&existing, b"changed meanwhile").unwrap();
        assert_eq!(staged.finish().unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&existing).unwrap(), b"changed meanwhile");
        assert_eq!(folder.names(), ["old.pdf"]);
        fs::write(&existing, b"%PDF-new").unwrap();

        // A file that appears after the choice is never replaced.
        let fresh = folder.0.join("fresh.pdf");
        let staged = Staged::create(target(&fresh).unwrap()).unwrap();
        fs::write(&staged.temp, b"%PDF-mine").unwrap();
        fs::write(&fresh, b"theirs").unwrap();
        assert_eq!(staged.finish().unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&fresh).unwrap(), b"theirs");
        assert_eq!(folder.names(), ["fresh.pdf", "old.pdf"]);

        // A new destination receives the print.
        let new = folder.0.join("new.pdf");
        let staged = Staged::create(target(&new).unwrap()).unwrap();
        fs::write(&staged.temp, b"%PDF-new").unwrap();
        staged.finish().unwrap();
        assert_eq!(fs::read(&new).unwrap(), b"%PDF-new");
        assert_eq!(folder.names(), ["fresh.pdf", "new.pdf", "old.pdf"]);
    }
}
