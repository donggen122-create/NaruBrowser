//! "PDF 본문 미리보기" of a file card: the text of one generated PDF below
//! `artifacts/` of the conversation open on the screen, for the user to read.
//! It is not a PDF viewer: only the extracted text is answered, and the page
//! shows it as plain text.
//!
//! - Which file: the same walk as "파일 복사"
//!   ([`crate::session_artifacts::live_file`]): a plain file below the real
//!   `artifacts` folder, no link, junction, staging file or `tab-previews`.
//!   The name has to end in `.pdf`.
//! - The bytes: the file is opened without following a reparse point and the
//!   handle is checked (a plain file, one link, and on Windows the final path
//!   of the handle is the path the walk found), so a file swapped for a link
//!   or moved out of the session after the walk is refused. At most
//!   [`super::MAX_SESSION_FILE_BYTES`] are read, as for `/v1/session-file`.
//! - The parser never gets a path of the session: the verified bytes are
//!   written to a temporary file this module creates new (and nobody else
//!   writes while it is read), the existing helper process
//!   (`agent_rt::pdf::read_pdf`) reads that one, and the file is removed
//!   however the reading ended ([`OwnedTemp`]).
//! - The answer has at most [`PDF_PREVIEW_TEXT_BYTES`] of text from at most
//!   [`PDF_PREVIEW_PAGES`] pages, within [`PDF_PREVIEW_BUDGET`].
//!
//! Nothing goes to a model or the network, and nothing here depends on what
//! the assistant may do: it is a read the user asked for with a click.

use crate::agent_rt::{
    pdf::{self, PdfError, PdfLimits, PdfText},
    tools::prefix_at_boundary,
};
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

/// The most text one preview answers: what the text preview of a file shows.
pub const PDF_PREVIEW_TEXT_BYTES: usize = 64 * 1024;
/// Pages beyond this many are not read for a preview.
pub const PDF_PREVIEW_PAGES: usize = 30;
/// How long one preview may take.
pub const PDF_PREVIEW_BUDGET: Duration = Duration::from_secs(10);
/// PDF and office previews that may run at the same time (the helper
/// processes of `read_file` have their own count).
const MAX_RUNNING: usize = 2;
/// The folder below `<profile>\naru` where the temporary copies live.
pub(super) const TEMP_DIR: &str = "pdf-preview";
/// A PDF says so in its first bytes (`%PDF-`); readers allow some junk before.
const HEADER_WINDOW: usize = 1024;

/// The text of a PDF for the preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfPreview {
    /// Plain text, page after page below a line `--- N쪽 ---`; empty when
    /// `no_text`.
    pub text: String,
    /// The pages of the document.
    pub pages: usize,
    /// The pages that were read.
    pub pages_read: usize,
    /// Of those, the pages the parser could not read.
    pub pages_failed: usize,
    /// No page gave any text (scanned pages, most likely).
    pub no_text: bool,
    /// The text was cut at [`PDF_PREVIEW_TEXT_BYTES`].
    pub cut: bool,
}

impl PdfPreview {
    pub fn to_json(&self) -> String {
        serde_json::json!({
            "ok": true,
            "text": self.text,
            "pages": self.pages,
            "pagesRead": self.pages_read,
            "pagesFailed": self.pages_failed,
            "noText": self.no_text,
            "cut": self.cut,
        })
        .to_string()
    }
}

/// Why there is no preview. The page shows a Korean sentence for each code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdfPreviewError {
    /// Not a PDF below `artifacts` of the conversation on the screen, or the
    /// file changed while it was looked at.
    NotFound,
    TooLarge,
    /// The content is not a PDF.
    NotPdf,
    Encrypted,
    /// Damaged, or a structure the parser does not support.
    Corrupt,
    TimedOut,
    /// Too many PDF files are being read.
    Busy,
    /// The helper program is missing, or the temporary copy failed.
    Unavailable,
}

impl PdfPreviewError {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::TooLarge => "file_too_large",
            Self::NotPdf => "pdf_not_pdf",
            Self::Encrypted => "pdf_encrypted",
            Self::Corrupt => "pdf_corrupt",
            Self::TimedOut => "pdf_timeout",
            Self::Busy => "pdf_busy",
            Self::Unavailable => "pdf_unavailable",
        }
    }
}

/// One of the [`MAX_RUNNING`] places; free again when dropped.
pub(super) fn reserve_slot() -> Option<impl Drop> {
    static POOL: LazyLock<Arc<pdf::Workers>> = LazyLock::new(|| pdf::Workers::new(MAX_RUNNING));
    pdf::Place::take(&POOL)
}

pub(super) fn previewable(path: &str) -> bool {
    path.starts_with("artifacts/")
        && !path.contains(['\\', ':', '\0'])
        && path.len() > "artifacts/.pdf".len()
        && path
            .get(path.len() - 4..)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".pdf"))
}

/// The bytes of the plain file `path` (`artifacts/.../name.pdf`) of the
/// session in `session_dir`, at most `limit` of them.
pub(super) fn read_verified(
    session_dir: &Path,
    path: &str,
    limit: u64,
) -> Result<Vec<u8>, PdfPreviewError> {
    if !previewable(path) {
        return Err(PdfPreviewError::NotFound);
    }
    let real = crate::session_artifacts::live_file(session_dir, path)
        .ok_or(PdfPreviewError::NotFound)?;
    if !real
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
    {
        return Err(PdfPreviewError::NotFound);
    }
    super::read_artifact_preview_bytes(&real, limit).map_err(|error| match error {
        super::SessionFileError::NotFound => PdfPreviewError::NotFound,
        super::SessionFileError::TooLarge => PdfPreviewError::TooLarge,
    })
}

/// A temporary file this module created; removed when dropped, also when
/// the reading failed or panicked. While it lives its handle is held with
/// read sharing only, so nobody else writes or removes it.
pub(super) struct OwnedTemp {
    path: PathBuf,
    file: Option<File>,
    _directories: crate::agent_rt::browser::HeldSessionDirectories,
}

impl OwnedTemp {
    /// A new file with `bytes` in `dir` (made when missing). Never opens a
    /// file that exists already.
    pub(super) fn create(dir: &Path, bytes: &[u8]) -> io::Result<Self> {
        let parent = dir.parent().ok_or(io::ErrorKind::InvalidInput)?.canonicalize()?;
        let dir = parent.join(dir.file_name().ok_or(io::ErrorKind::InvalidInput)?);
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        if !std::fs::symlink_metadata(&dir)?.is_dir() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let directories = crate::agent_rt::browser::hold_session_directories(&parent, &dir)
            .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))?;
        let path = dir.join(format!("preview-{}.pdf", uuid::Uuid::new_v4().simple()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::{FILE_FLAG_DELETE_ON_CLOSE, FILE_SHARE_READ};
            options.share_mode(FILE_SHARE_READ.0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0);
        }
        let file = options.open(&path)?;
        // From here on the file is ours to remove.
        let mut temp = Self {
            path,
            file: Some(file),
            _directories: directories,
        };
        let written = temp
            .file
            .as_mut()
            .map_or(Ok(()), |file| file.write_all(bytes).and_then(|()| file.flush()));
        written.map(|()| temp)
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for OwnedTemp {
    fn drop(&mut self) {
        drop(self.file.take());
        #[cfg(not(windows))]
        let _ = std::fs::remove_file(&self.path);
    }
}

/// What a preview may cost.
pub(super) fn limits(max_file_bytes: u64) -> PdfLimits {
    PdfLimits {
        max_file_bytes,
        max_pages: PDF_PREVIEW_PAGES,
        max_text_bytes: PDF_PREVIEW_TEXT_BYTES,
        budget: PDF_PREVIEW_BUDGET,
    }
}

/// Whether `bytes` start like a PDF.
pub(super) fn looks_like_pdf(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(HEADER_WINDOW)];
    head.windows(5).any(|window| window == b"%PDF-")
}

/// The preview of the verified `bytes`: a temporary copy in `temp_dir` is
/// read by `read` (the helper process in the product) and removed again.
pub(super) fn extract_with(
    temp_dir: &Path,
    bytes: &[u8],
    limits: &PdfLimits,
    read: impl FnOnce(&Path, &PdfLimits) -> Result<PdfText, PdfError>,
) -> Result<PdfPreview, PdfPreviewError> {
    if !looks_like_pdf(bytes) {
        return Err(PdfPreviewError::NotPdf);
    }
    let temp = OwnedTemp::create(temp_dir, bytes).map_err(|_| PdfPreviewError::Unavailable)?;
    let outcome = read(temp.path(), limits);
    drop(temp);
    outcome.map(shape).map_err(error_of)
}

/// [`extract_with`] with the helper process of `agent_rt::pdf`.
pub(super) fn extract(temp_dir: &Path, bytes: &[u8], max_file_bytes: u64) -> Result<PdfPreview, PdfPreviewError> {
    extract_with(temp_dir, bytes, &limits(max_file_bytes), |path, limits| {
        pdf::read_pdf(path, limits, None)
    })
}

pub(super) fn error_of(error: PdfError) -> PdfPreviewError {
    match error {
        PdfError::TooLarge { .. } => PdfPreviewError::TooLarge,
        PdfError::Encrypted => PdfPreviewError::Encrypted,
        PdfError::Unreadable(reason) if reason == pdf::HELPER_MISSING => {
            PdfPreviewError::Unavailable
        }
        PdfError::Unreadable(_) | PdfError::Damaged | PdfError::Stopped => {
            PdfPreviewError::Corrupt
        }
        PdfError::TimedOut(_) => PdfPreviewError::TimedOut,
        PdfError::Busy => PdfPreviewError::Busy,
    }
}

/// The text of `read` for the page: Korean page lines and notes instead of
/// the English ones meant for the model, and never more than
/// [`PDF_PREVIEW_TEXT_BYTES`].
pub(super) fn shape(read: PdfText) -> PdfPreview {
    let mut preview = PdfPreview {
        text: String::new(),
        pages: read.pages,
        pages_read: read.pages_read,
        pages_failed: read.pages_failed,
        no_text: read.no_text,
        cut: read.cut,
    };
    if read.no_text {
        return preview;
    }
    let mut body = read.text.as_str();
    // The note of `extract` after the text: the page shows its own.
    if read.cut || read.pages > read.pages_read {
        if let Some(at) = body.rfind("\n\n[The ") {
            body = &body[..at];
        }
    }
    let mut text = String::with_capacity(body.len().min(PDF_PREVIEW_TEXT_BYTES));
    for (index, line) in body.split('\n').enumerate() {
        if index > 0 {
            text.push('\n');
        }
        let page = line
            .strip_prefix("--- Page ")
            .and_then(|rest| rest.strip_suffix(" ---"))
            .filter(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()));
        match page {
            Some(number) => {
                text.push_str("--- ");
                text.push_str(number);
                text.push_str("쪽 ---");
            }
            None if line.starts_with("[This page could not be read") => {
                text.push_str("[이 쪽은 읽지 못했습니다.]");
            }
            None => text.push_str(line),
        }
        if text.len() > PDF_PREVIEW_TEXT_BYTES {
            break;
        }
    }
    if text.len() > PDF_PREVIEW_TEXT_BYTES {
        let kept = prefix_at_boundary(&text, PDF_PREVIEW_TEXT_BYTES).len();
        text.truncate(kept);
        preview.cut = true;
    }
    preview.text = text;
    preview
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;
    use std::cell::RefCell;

    fn text(text: &str, pages: usize, read: usize) -> PdfText {
        PdfText {
            text: text.into(),
            pages,
            pages_read: read,
            pages_failed: 0,
            no_text: false,
            cut: false,
        }
    }

    fn entries(dir: &Path) -> Vec<String> {
        match std::fs::read_dir(dir) {
            Ok(read) => read
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    #[test]
    fn only_pdf_names_below_artifacts_are_previewable() {
        for good in ["artifacts/a.pdf", "artifacts/sub/B.PDF", "artifacts/보고서.Pdf"] {
            assert!(previewable(good), "{good}");
        }
        for bad in [
            "",
            "artifacts/",
            "artifacts/.pdf",
            "artifacts/a.txt",
            "artifacts/a.pdf.exe",
            "tmp/a.pdf",
            "attachments/a.pdf",
            "artifacts\\a.pdf",
            "C:/artifacts/a.pdf",
            "artifacts/a.pdf:stream",
            "/artifacts/a.pdf",
        ] {
            assert!(!previewable(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_verified_read_takes_plain_pdf_files_of_artifacts_only() {
        let dir = TestDir::new();
        let art = dir.path().join("artifacts");
        std::fs::create_dir_all(art.join("tab-previews")).unwrap();
        std::fs::create_dir_all(dir.path().join("tmp")).unwrap();
        std::fs::write(art.join("a.pdf"), b"%PDF-1.4 a").unwrap();
        std::fs::write(art.join("tab-previews/t.pdf"), b"%PDF-1.4 t").unwrap();
        std::fs::write(art.join("a.txt"), b"%PDF-1.4 x").unwrap();
        std::fs::write(dir.path().join("tmp/b.pdf"), b"%PDF-1.4 b").unwrap();
        std::fs::write(dir.path().join("session.pdf"), b"%PDF-1.4 s").unwrap();
        assert_eq!(read_verified(dir.path(), "artifacts/a.pdf", 1024).unwrap(), b"%PDF-1.4 a");
        for path in [
            "artifacts/tab-previews/t.pdf",
            "artifacts/a.txt",
            "artifacts/missing.pdf",
            "artifacts/../session.pdf",
            "tmp/b.pdf",
            "artifacts",
        ] {
            assert_eq!(read_verified(dir.path(), path, 1024), Err(PdfPreviewError::NotFound), "{path}");
        }
        assert_eq!(read_verified(dir.path(), "artifacts/a.pdf", 4), Err(PdfPreviewError::TooLarge));
    }

    #[cfg(windows)]
    #[test]
    fn a_second_name_of_an_outside_file_is_refused() {
        let dir = TestDir::new();
        let art = dir.path().join("artifacts");
        std::fs::create_dir_all(&art).unwrap();
        let outside = TestDir::new();
        let secret = outside.path().join("secret.pdf");
        std::fs::write(&secret, b"%PDF-1.4 secret").unwrap();
        if std::fs::hard_link(&secret, art.join("linked.pdf")).is_ok() {
            assert_eq!(
                read_verified(dir.path(), "artifacts/linked.pdf", 1024),
                Err(PdfPreviewError::NotFound)
            );
        }
    }

    #[test]
    fn the_parser_gets_only_an_owned_copy_that_is_removed_afterwards() {
        let temp = TestDir::new();
        let temp_dir = temp.path().join(TEMP_DIR);
        let seen = RefCell::new(None);
        let preview = extract_with(&temp_dir, b"%PDF-1.4 body", &limits(1024), |path, given| {
            assert_eq!(given.max_text_bytes, PDF_PREVIEW_TEXT_BYTES);
            assert_eq!(given.max_pages, PDF_PREVIEW_PAGES);
            assert_eq!(path.parent(), Some(temp_dir.canonicalize().unwrap().as_path()));
            assert_eq!(std::fs::read(path).unwrap(), b"%PDF-1.4 body");
            *seen.borrow_mut() = Some(path.to_path_buf());
            Ok(text("--- Page 1 ---\n안녕", 1, 1))
        })
        .unwrap();
        assert_eq!(preview.text, "--- 1쪽 ---\n안녕");
        assert!(!seen.borrow().as_ref().unwrap().exists());
        assert!(entries(&temp_dir).is_empty());
        // A failed parse removes it too.
        let failed = extract_with(&temp_dir, b"%PDF-1.4 bad", &limits(1024), |_, _| {
            Err(PdfError::Damaged)
        });
        assert_eq!(failed, Err(PdfPreviewError::Corrupt));
        assert!(entries(&temp_dir).is_empty());
        // So does a panicking one.
        let panicked = std::panic::catch_unwind(|| {
            let _ = extract_with(&temp_dir, b"%PDF-1.4 boom", &limits(1024), |_, _| {
                panic!("parser")
            });
        });
        assert!(panicked.is_err());
        assert!(entries(&temp_dir).is_empty());
        // What is no PDF never reaches the parser or the disk.
        let not_pdf = extract_with(&temp_dir, b"<html>", &limits(1024), |_, _| {
            panic!("must not be called")
        });
        assert_eq!(not_pdf, Err(PdfPreviewError::NotPdf));
        assert!(entries(&temp_dir).is_empty());
    }

    #[test]
    fn errors_map_to_codes_the_page_knows() {
        assert_eq!(error_of(PdfError::Encrypted), PdfPreviewError::Encrypted);
        assert_eq!(error_of(PdfError::Damaged), PdfPreviewError::Corrupt);
        assert_eq!(error_of(PdfError::Unreadable("x".into())), PdfPreviewError::Corrupt);
        assert_eq!(
            error_of(PdfError::Unreadable(pdf::HELPER_MISSING.into())),
            PdfPreviewError::Unavailable
        );
        assert_eq!(
            error_of(PdfError::TimedOut(Duration::from_secs(1))),
            PdfPreviewError::TimedOut
        );
        assert_eq!(error_of(PdfError::Busy), PdfPreviewError::Busy);
        assert_eq!(
            error_of(PdfError::TooLarge { size: 2, limit: 1 }),
            PdfPreviewError::TooLarge
        );
        assert_eq!(PdfPreviewError::Corrupt.code(), "pdf_corrupt");
    }

    #[test]
    fn the_text_is_korean_bounded_and_without_the_notes_for_the_model() {
        let mut read = text(
            "--- Page 1 ---\n하나\n\n--- Page 2 ---\n[This page could not be read: broken]\n\n\
             [The PDF has 40 pages; only the first 2 were read.]",
            40,
            2,
        );
        read.pages_failed = 1;
        let shaped = shape(read);
        assert_eq!(shaped.text, "--- 1쪽 ---\n하나\n\n--- 2쪽 ---\n[이 쪽은 읽지 못했습니다.]");
        assert_eq!((shaped.pages, shaped.pages_read, shaped.pages_failed), (40, 2, 1));
        assert!(!shaped.cut);
        // No text: nothing but the flag.
        let mut empty = text("[No text could be extracted ...]", 3, 3);
        empty.no_text = true;
        let shaped = shape(empty);
        assert!(shaped.no_text && shaped.text.is_empty());
        // Never more than the limit, cut on a character boundary.
        let long = format!("--- Page 1 ---\n{}", "가".repeat(PDF_PREVIEW_TEXT_BYTES));
        let shaped = shape(text(&long, 1, 1));
        assert!(shaped.cut);
        assert!(shaped.text.len() <= PDF_PREVIEW_TEXT_BYTES);
        assert!(shaped.text.ends_with('가'));
        let json: serde_json::Value = serde_json::from_str(&shaped.to_json()).unwrap();
        assert_eq!(json["ok"], true);
        assert_eq!(json["cut"], true);
    }

    #[test]
    fn at_most_two_previews_run_at_once() {
        // Other tests may hold a place: what counts is that the cap holds.
        let taken: Vec<_> = (0..MAX_RUNNING + 1).map(|_| reserve_slot()).collect();
        assert!(taken.iter().filter(|slot| slot.is_some()).count() <= MAX_RUNNING);
        assert!(taken.last().unwrap().is_none());
    }
}
