//! The text of a PDF for `read_file` (docs/CEF_R5_CONTEXT.md, 2.4): page
//! after page, each below a line `--- Page N ---`.
//!
//! The file is whatever a user attached or a folder holds, so nothing about
//! it is trusted, and the parser (`pdf-extract` over `lopdf`) answers a
//! broken file with a panic as readily as with an error. What keeps that
//! away from the caller:
//!
//! - The file is not parsed in this process. [`read_pdf`] starts a helper
//!   program for it (`naru-pdf-text.exe`, [`child`]) inside a Windows job
//!   object ([`job`]) and waits for its answer no longer than the time
//!   budget and no longer than its own stop signal allows; then the job is
//!   ended, and the helper with it. The job limits the memory of the
//!   helper. So a compressed stream that unpacks to more memory than the
//!   computer has (`lopdf` unpacks a stream whole), a stack that runs out
//!   and a parser that never returns end the helper, and the caller gets
//!   an error. The helpers that run are counted ([`Workers`]): no more
//!   than four at a time.
//!
//! Inside the helper:
//!
//! - The file is parsed on a thread of its own ([`guarded`]), with a stack
//!   large enough for the nesting the parser allows.
//! - Everything on that thread runs inside `catch_unwind`, and every page
//!   once more by itself: a page the parser cannot read costs that page.
//! - The file, the number of pages and the text have limits.
//! - What makes the parser call itself without an end is looked for before
//!   it is handed over, because no `catch_unwind` stops that: the stack
//!   runs out first, and that ends the process. Three such shapes are
//!   known: a page tree that leads back to itself and a drawing (form
//!   XObject) that draws itself ([`Nesting`]), and a font table whose
//!   brackets are nested without measure ([`table_depth`]; the parsers of
//!   the tables follow every bracket with a call). Without these checks
//!   such a file would still only end the helper; with them it gets an
//!   error that says what is wrong with it.
//!
//! What this does not stop: the helper runs as the user, with the rights
//! of the browser process. A parser that a file brings to run code of the
//! file's choosing could read and write what the user can. The job keeps
//! it from starting other programs and from outliving the browser, not
//! from the file system or the network.

mod child;
#[cfg(windows)]
mod job;

pub use child::{
    helper_main, out_of_memory, too_much_memory, HELPER_EXE, HELPER_MISSING, MEMORY_BYTES,
    OUT_OF_MEMORY_EXIT,
};

use super::clock::CancelToken;
use super::tools::{format_size, prefix_at_boundary};
use pdf_extract::content::Content;
use pdf_extract::{ConvertToFmt, Dictionary, Document, Object, ObjectId, PlainTextOutput, Stream};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// What one PDF may cost. The values are Naru's own: our runtime resource limits
/// names none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PdfLimits {
    /// A larger file is not opened.
    pub max_file_bytes: u64,
    /// Pages beyond this many are not read.
    pub max_pages: usize,
    /// The text is cut here.
    pub max_text_bytes: usize,
    /// How long the caller waits.
    pub budget: Duration,
}

impl Default for PdfLimits {
    fn default() -> Self {
        Self {
            // What a message may attach (`file_attach::MAX_STAGED_BYTES`).
            max_file_bytes: 32 * 1024 * 1024,
            max_pages: 1_000,
            max_text_bytes: 4 * 1024 * 1024,
            budget: Duration::from_secs(30),
        }
    }
}

/// The text of a PDF.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfText {
    /// Every page that was read below its `--- Page N ---` line, then the
    /// notes about what is missing.
    pub text: String,
    /// The pages of the document.
    pub pages: usize,
    /// The pages that were handed to the parser.
    pub pages_read: usize,
    /// Of those, the pages the parser could not read.
    pub pages_failed: usize,
    /// No page gave any text: scanned pages, most likely.
    pub no_text: bool,
    /// The text was cut at the limit.
    pub cut: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PdfError {
    TooLarge {
        size: u64,
        limit: u64,
    },
    /// It opens only with a password.
    Encrypted,
    /// Not a PDF the parser can open; with what it said.
    Unreadable(String),
    /// The parser gave up in a way that is no error of its own.
    Damaged,
    TimedOut(Duration),
    /// Too many files are being read.
    Busy,
    /// The run was stopped.
    Stopped,
}

impl fmt::Display for PdfError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { size, limit } => write!(
                formatter,
                "The PDF is too large to read ({}; the limit is {}).",
                format_size(*size),
                format_size(*limit)
            ),
            Self::Encrypted => {
                formatter.write_str("The PDF is protected with a password and cannot be read here.")
            }
            Self::Unreadable(reason) => write!(formatter, "The PDF could not be read: {reason}"),
            Self::Damaged => formatter
                .write_str("The PDF could not be read: its structure is damaged or not supported."),
            Self::TimedOut(budget) => write!(
                formatter,
                "The PDF could not be read within {} seconds.",
                budget.as_secs().max(1)
            ),
            Self::Busy => formatter.write_str(
                "Too many PDF files are being read at the moment. Try again in a moment.",
            ),
            Self::Stopped => formatter.write_str("Operation aborted"),
        }
    }
}

// ---------------------------------------------------------------- the guard

/// What reads a PDF at the moment. In the browser process these are the
/// helper processes; inside a helper, the threads of [`guarded`], those
/// that were given up included.
pub struct Workers {
    live: AtomicUsize,
    max: usize,
}

impl Workers {
    pub fn new(max: usize) -> Arc<Self> {
        Arc::new(Self {
            live: AtomicUsize::new(0),
            max,
        })
    }

    /// How many are at work or, of the threads, were left to themselves.
    pub fn live(&self) -> usize {
        self.live.load(Ordering::Acquire)
    }
}

/// One place among the workers; free again when the helper process is gone
/// or the thread is done, however they end.
pub(crate) struct Place(Arc<Workers>);

impl Place {
    pub(crate) fn take(workers: &Arc<Workers>) -> Option<Self> {
        let mut live = workers.live.load(Ordering::Acquire);
        loop {
            if live >= workers.max {
                return None;
            }
            match workers
                .live
                .compare_exchange(live, live + 1, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return Some(Self(Arc::clone(workers))),
                Err(now) => live = now,
            }
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The most PDF files read at once, in the whole process: the most helper
/// processes there are at a time.
const MAX_WORKERS: usize = 4;
/// The parser walks nested objects by calling itself; `lopdf` stops at a
/// depth of 100, which needs more than the stack of a small thread.
const STACK_BYTES: usize = 16 * 1024 * 1024;

fn workers() -> &'static Arc<Workers> {
    static WORKERS: OnceLock<Arc<Workers>> = OnceLock::new();
    WORKERS.get_or_init(|| Workers::new(MAX_WORKERS))
}

/// Runs `job` on a thread of its own and waits for it, at most `budget`
/// and no longer than `cancel` allows. A panic of the job is an error like
/// any other. When the wait ends first, the flag the job was handed is
/// set, and nobody waits for the thread any more.
pub fn guarded<T: Send + 'static>(
    workers: &Arc<Workers>,
    budget: Duration,
    cancel: Option<&CancelToken>,
    job: impl FnOnce(&AtomicBool) -> Result<T, PdfError> + Send + 'static,
) -> Result<T, PdfError> {
    let place = Place::take(workers).ok_or(PdfError::Busy)?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let (sender, receiver) = sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("naru-pdf".into())
        .stack_size(STACK_BYTES)
        .spawn(move || {
            let outcome =
                catch_unwind(AssertUnwindSafe(|| job(&flag))).unwrap_or(Err(PdfError::Damaged));
            // Free before the answer is there: whoever gets the answer may
            // take the place at once. (Freed after it, the place was now
            // and then still taken when the caller looked.)
            drop(place);
            // Nobody may be waiting any more.
            let _ = sender.try_send(outcome);
        });
    if spawned.is_err() {
        return Err(PdfError::Busy);
    }
    let deadline = Instant::now() + budget;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        // Short slices, so a stop of the run is noticed.
        match receiver.recv_timeout(left.min(Duration::from_millis(50))) {
            Ok(outcome) => return outcome,
            // The thread ended without an answer: it could not even panic
            // in an orderly way.
            Err(RecvTimeoutError::Disconnected) => return Err(PdfError::Damaged),
            Err(RecvTimeoutError::Timeout) => {}
        }
        if cancel.is_some_and(CancelToken::is_cancelled) {
            stop.store(true, Ordering::Release);
            return Err(PdfError::Stopped);
        }
        if left.is_zero() {
            stop.store(true, Ordering::Release);
            return Err(PdfError::TimedOut(budget));
        }
    }
}

/// Reads the text of the PDF at `path` within `limits`. The file is read
/// and parsed by a helper process ([`child`]); `path` is handed to it as
/// it is, so it is the path the caller resolved and may read.
pub fn read_pdf(
    path: &Path,
    limits: &PdfLimits,
    cancel: Option<&CancelToken>,
) -> Result<PdfText, PdfError> {
    let unreadable = |error: std::io::Error| PdfError::Unreadable(error.to_string());
    // What is refused for its size needs no process to say so.
    let size = std::fs::metadata(path).map_err(unreadable)?.len();
    if size > limits.max_file_bytes {
        return Err(PdfError::TooLarge {
            size,
            limit: limits.max_file_bytes,
        });
    }
    child::read(path, limits, cancel)
}

// ---------------------------------------------------------------- the text

/// Why the writer takes no more text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ended {
    Full,
    Stopped,
}

/// Where `pdf-extract` writes the text of a page: it keeps the limit of the
/// whole text and looks at the stop flag with every piece.
struct Sink<'a> {
    text: String,
    limit: usize,
    stop: &'a AtomicBool,
    ended: Option<Ended>,
}

impl fmt::Write for Sink<'_> {
    fn write_str(&mut self, piece: &str) -> fmt::Result {
        if self.ended.is_some() {
            return Err(fmt::Error);
        }
        if self.stop.load(Ordering::Acquire) {
            self.ended = Some(Ended::Stopped);
            return Err(fmt::Error);
        }
        let room = self.limit.saturating_sub(self.text.len());
        if piece.len() > room {
            self.text.push_str(prefix_at_boundary(piece, room));
            self.ended = Some(Ended::Full);
            return Err(fmt::Error);
        }
        self.text.push_str(piece);
        Ok(())
    }
}

impl<'a, 'b> ConvertToFmt for &'a mut Sink<'b> {
    type Writer = &'a mut Sink<'b>;

    fn convert(self) -> Self::Writer {
        self
    }
}

/// The text of a page as it is kept: without control characters, which a
/// font table that is off produces and which no text file may carry, and
/// without the empty space around it.
fn clean_page(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect();
    kept.lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim_matches(|c: char| c.is_whitespace())
        .to_owned()
}

/// What a panic said, as one short line.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    let said = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    let line: String = said
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect();
    if line.is_empty() {
        "it uses something that is not supported".into()
    } else {
        line
    }
}

pub const NO_TEXT_NOTE: &str = "No text could be extracted from this PDF. Its pages are most \
    likely scanned images; this tool does not recognize text in images.";

/// The text of the PDF in `bytes`. Runs on the thread of [`guarded`], in
/// the helper process.
fn extract(bytes: &[u8], limits: &PdfLimits, stop: &AtomicBool) -> Result<PdfText, PdfError> {
    let stopped = || stop.load(Ordering::Acquire);
    let mut document =
        Document::load_mem(bytes).map_err(|error| PdfError::Unreadable(error.to_string()))?;
    // A file that only restricts printing or copying opens with the empty
    // password, which `lopdf` tries by itself. What is still encrypted here
    // needs a password nobody has.
    if document.is_encrypted() && document.decrypt("").is_err() {
        return Err(PdfError::Encrypted);
    }
    if deep_font_table(&document) {
        return Err(PdfError::Unreadable(TABLE_TOO_DEEP.into()));
    }
    let pages = document.get_pages();
    if pages.is_empty() {
        return Err(PdfError::Unreadable("it has no pages".into()));
    }
    let mut sink = Sink {
        text: String::new(),
        limit: limits.max_text_bytes,
        stop,
        ended: None,
    };
    let mut nesting = Nesting {
        document: &document,
        known: HashMap::new(),
        stop,
    };
    let (mut read, mut failed, mut with_text) = (0usize, 0usize, 0usize);
    for (number, id) in pages.iter().take(limits.max_pages) {
        if stopped() {
            return Err(PdfError::Stopped);
        }
        read += 1;
        let heading = format!("--- Page {number} ---\n");
        if sink.text.len() + heading.len() > sink.limit {
            sink.ended = Some(Ended::Full);
            break;
        }
        sink.text.push_str(&heading);
        let start = sink.text.len();
        let outcome = match nesting.check_page(*id) {
            Err(reason) => Err(reason.to_owned()),
            Ok(()) => match catch_unwind(AssertUnwindSafe(|| {
                let mut output = PlainTextOutput::new(&mut sink);
                pdf_extract::output_doc_page(&document, &mut output, *number)
            })) {
                Ok(Ok(())) => Ok(()),
                // The writer ended the page: the text is full, or the
                // caller is gone.
                Ok(Err(_)) if sink.ended.is_some() => Ok(()),
                Ok(Err(error)) => Err(error.to_string()),
                Err(payload) => Err(panic_text(payload.as_ref())),
            },
        };
        if sink.ended == Some(Ended::Stopped) || stopped() {
            return Err(PdfError::Stopped);
        }
        let mut page = clean_page(&sink.text[start..]);
        if !page.is_empty() {
            with_text += 1;
        }
        if let Err(reason) = outcome {
            failed += 1;
            if !page.is_empty() {
                page.push('\n');
            }
            page.push_str(&format!("[This page could not be read: {reason}]"));
        }
        sink.text.truncate(start);
        sink.text.push_str(&page);
        sink.text.push_str("\n\n");
        if sink.ended.is_some() {
            break;
        }
    }
    let cut = sink.ended == Some(Ended::Full);
    let no_text = with_text == 0 && failed == 0 && !cut;
    let mut text = if no_text {
        // Page headings with nothing below them say nothing.
        format!(
            "[{NO_TEXT_NOTE} ({} page{})]",
            pages.len(),
            if pages.len() == 1 { "" } else { "s" }
        )
    } else {
        sink.text.trim_end().to_owned()
    };
    if cut {
        text.push_str(&format!(
            "\n\n[The text of the PDF was cut after {}: page {read} of {} is where it ends.]",
            format_size(limits.max_text_bytes as u64),
            pages.len()
        ));
    } else if pages.len() > read {
        text.push_str(&format!(
            "\n\n[The PDF has {} pages; only the first {read} were read.]",
            pages.len()
        ));
    }
    Ok(PdfText {
        text,
        pages: pages.len(),
        pages_read: read,
        pages_failed: failed,
        no_text,
        cut,
    })
}

// ---------------------------------------------------------------- font tables

/// How deep the brackets of a font table may be nested. The tables of real
/// fonts stay below ten.
const MAX_TABLE_DEPTH: usize = 64;
pub const TABLE_TOO_DEEP: &str = "a font table of the PDF is nested too deep";

/// The deepest nesting the parsers of font tables would follow in `bytes`,
/// or more; never less. `pdf-extract` hands the `ToUnicode` and `Encoding`
/// streams of a font to `adobe-cmap-parser` and the font program of a
/// Type 1 font to `type1-encoding-parser`. Both read arrays (`[`),
/// procedures (`{`), dictionaries (`<<`) and the brackets inside a string
/// (`(`) by calling themselves, as deep as the file says.
///
/// The walk follows their grammar: a string keeps everything but its own
/// brackets, a comment stands only between two values of the outermost
/// level, a name ends at a delimiter, and what can begin no value ends the
/// parsing, here as there. Where the grammar is not followed exactly the
/// walk goes on where a parser would have stopped, which only counts more.
pub fn table_depth(bytes: &[u8]) -> usize {
    let (mut depth, mut deepest) = (0usize, 0usize);
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        at += 1;
        match byte {
            b'(' => {
                // A string: its brackets nest, a backslash takes the next
                // byte with it, everything else is text.
                let mut inner = 1usize;
                deepest = deepest.max(depth + inner);
                while at < bytes.len() && inner > 0 {
                    match bytes[at] {
                        b'\\' => at += 1,
                        b'(' => {
                            inner += 1;
                            deepest = deepest.max(depth + inner);
                        }
                        b')' => inner -= 1,
                        _ => {}
                    }
                    at += 1;
                }
            }
            b'[' | b'{' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b'<' if bytes.get(at) == Some(&b'<') => {
                at += 1;
                depth += 1;
                deepest = deepest.max(depth);
            }
            // A string of hexadecimal digits: nothing nests in it.
            b'<' => {
                while at < bytes.len() && bytes[at] != b'>' {
                    at += 1;
                }
                at += 1;
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            b'>' => {
                if bytes.get(at) == Some(&b'>') {
                    at += 1;
                    depth = depth.saturating_sub(1);
                }
            }
            // A comment, between two values of the outermost level only;
            // anywhere else the parsers give up at it.
            b'%' => {
                if depth > 0 {
                    break;
                }
                while at < bytes.len() && !matches!(bytes[at], b'\n' | b'\r') {
                    at += 1;
                }
            }
            // A name runs up to the next delimiter, whatever bytes it has.
            b'/' => {
                while at < bytes.len()
                    && !matches!(
                        bytes[at],
                        b' ' | b'\t'
                            | b'\n'
                            | b'\r'
                            | 0x0c
                            | 0
                            | b'('
                            | b')'
                            | b'<'
                            | b'>'
                            | b'['
                            | b']'
                            | b'{'
                            | b'}'
                            | b'/'
                            | b'%'
                    )
                {
                    at += 1;
                }
            }
            b' ' | b'\t' | b'\n' | b'\r' | 0x0c | 0 | b'+' | b'-' | b'.' | b'*' | b'\'' | b'"' => {}
            other if other.is_ascii_alphanumeric() => {}
            // What begins no value: the parsers stop here (the sealed half
            // of a font program begins with such bytes).
            _ => break,
        }
    }
    deepest
}

/// Whether a font of the document has a table that is nested deeper than
/// any real one: every stream a dictionary of the document names as
/// `ToUnicode`, `Encoding` or `FontFile` is looked at, wherever the
/// dictionary stands.
fn deep_font_table(document: &Document) -> bool {
    let mut looked_at = std::collections::HashSet::new();
    let mut pending: Vec<&Object> = document.objects.values().collect();
    while let Some(object) = pending.pop() {
        let dictionary = match object {
            Object::Dictionary(dictionary) => dictionary,
            Object::Stream(stream) => &stream.dict,
            Object::Array(items) => {
                pending.extend(items);
                continue;
            }
            _ => continue,
        };
        for (key, value) in dictionary.iter() {
            if matches!(key.as_slice(), b"ToUnicode" | b"Encoding" | b"FontFile") {
                let table = match value {
                    Object::Reference(id) => document.get_object(*id).ok(),
                    other => Some(other),
                };
                if let Some(Object::Stream(stream)) = table {
                    if looked_at.insert(stream as *const Stream as usize)
                        && table_depth(&Nesting::content(stream)) > MAX_TABLE_DEPTH
                    {
                        return true;
                    }
                }
            }
            // What is written inside the dictionary itself.
            if matches!(value, Object::Dictionary(_) | Object::Array(_)) {
                pending.push(value);
            }
        }
    }
    false
}

// ---------------------------------------------------------------- nesting

/// The steps from a page up to the root of the page tree; `lopdf` itself
/// follows a page tree no deeper than 256.
const MAX_TREE_DEPTH: usize = 300;
/// How deep drawings may be nested in each other.
const MAX_DRAW_DEPTH: usize = 32;
/// The drawings one page may set off, nested ones included.
const MAX_DRAWINGS: usize = 20_000;

pub const TREE_LOOPS: &str = "the page tree of the PDF leads back to itself";
pub const DRAWS_ITSELF: &str = "a drawing on the page contains itself";
pub const DRAWN_TOO_DEEP: &str = "the drawings on the page are nested too deep";
pub const TOO_MANY_DRAWINGS: &str = "the page repeats its drawings too often";
const WALK_STOPPED: &str = "the reading was stopped";

/// How many drawings a drawing sets off below itself, and how deep.
#[derive(Clone, Copy)]
struct Below {
    drawings: usize,
    depth: usize,
}

/// Looks at a page for the two shapes `pdf-extract` follows without an end:
/// it looks up what a page inherits by calling itself for the parent, and
/// it runs a drawing (the `Do` operator) by calling itself with the content
/// of the drawing. Both are followed here the way `pdf-extract` follows
/// them, with the same parser, but with a memory of where the walk has
/// been.
struct Nesting<'a> {
    document: &'a Document,
    /// The drawings that were walked, by the stream and the resources its
    /// names are looked up in.
    known: HashMap<(usize, usize), Below>,
    stop: &'a AtomicBool,
}

impl<'a> Nesting<'a> {
    fn deref(&self, object: &'a Object) -> Option<&'a Object> {
        match object {
            Object::Reference(id) => self.document.get_object(*id).ok(),
            other => Some(other),
        }
    }

    fn dictionary(&self, owner: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
        self.deref(owner.get(key).ok()?)?.as_dict().ok()
    }

    /// The content of a stream as `pdf-extract` takes it: unpacked when it
    /// can be, as it is otherwise.
    fn content(stream: &Stream) -> Cow<'_, [u8]> {
        match stream.filters().and_then(|_| stream.decompressed_content()) {
            Ok(unpacked) => Cow::Owned(unpacked),
            Err(_) => Cow::Borrowed(&stream.content),
        }
    }

    fn check_page(&mut self, page: ObjectId) -> Result<(), &'static str> {
        // What a page does not say itself it takes from its parents.
        let mut resources = None;
        let mut seen: Vec<ObjectId> = Vec::new();
        let mut node = page;
        loop {
            if seen.contains(&node) || seen.len() >= MAX_TREE_DEPTH {
                return Err(TREE_LOOPS);
            }
            seen.push(node);
            let Ok(dictionary) = self.document.get_dictionary(node) else {
                break;
            };
            if resources.is_none() {
                resources = self.dictionary(dictionary, b"Resources");
            }
            match dictionary.get(b"Parent").and_then(Object::as_reference) {
                Ok(parent) => node = parent,
                Err(_) => break,
            }
        }
        // Without drawings to name, nothing can draw itself.
        let Some(resources) = resources else {
            return Ok(());
        };
        if self.dictionary(resources, b"XObject").is_none() {
            return Ok(());
        }
        let Ok(content) = self.document.get_page_content(page) else {
            return Ok(());
        };
        self.walk(&content, resources, &mut Vec::new()).map(|_| ())
    }

    /// The drawings the operators of `content` set off. `path` are the
    /// drawings the walk is inside of.
    fn walk(
        &mut self,
        content: &[u8],
        resources: &'a Dictionary,
        path: &mut Vec<usize>,
    ) -> Result<Below, &'static str> {
        let mut below = Below {
            drawings: 0,
            depth: 0,
        };
        // What does not parse draws nothing.
        let Ok(content) = Content::decode(content) else {
            return Ok(below);
        };
        for operation in &content.operations {
            if operation.operator != "Do" {
                continue;
            }
            if self.stop.load(Ordering::Acquire) {
                return Err(WALK_STOPPED);
            }
            let drawn = (|| {
                let name = operation.operands.first()?.as_name().ok()?;
                let named = self.dictionary(resources, b"XObject")?;
                self.deref(named.get(name).ok()?)?.as_stream().ok()
            })();
            let Some(stream) = drawn else {
                continue;
            };
            // A drawing brings its own names or goes on with those it was
            // drawn with.
            let inner = self
                .dictionary(&stream.dict, b"Resources")
                .unwrap_or(resources);
            let key = (
                stream as *const Stream as usize,
                inner as *const Dictionary as usize,
            );
            if path.contains(&key.0) {
                return Err(DRAWS_ITSELF);
            }
            let under = match self.known.get(&key) {
                Some(under) => *under,
                None => {
                    if path.len() >= MAX_DRAW_DEPTH {
                        return Err(DRAWN_TOO_DEEP);
                    }
                    path.push(key.0);
                    let under = self.walk(&Self::content(stream), inner, path)?;
                    path.pop();
                    self.known.insert(key, under);
                    under
                }
            };
            if path.len() + 1 + under.depth > MAX_DRAW_DEPTH {
                return Err(DRAWN_TOO_DEEP);
            }
            below.depth = below.depth.max(under.depth + 1);
            below.drawings = below
                .drawings
                .saturating_add(1)
                .saturating_add(under.drawings);
            if below.drawings > MAX_DRAWINGS {
                return Err(TOO_MANY_DRAWINGS);
            }
        }
        Ok(below)
    }
}

#[cfg(test)]
pub(crate) mod samples {
    //! PDF files put together by hand for the tests: every object and the
    //! table of their offsets are written here, not by a PDF library.

    /// A PDF of these objects (object 1 is the catalog). Each is the text
    /// between `N 0 obj` and `endobj`.
    pub(crate) fn pdf(objects: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(bytes.len());
            bytes.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            bytes.extend_from_slice(object);
            bytes.extend_from_slice(b"\nendobj\n");
        }
        let table = bytes.len();
        bytes.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        bytes.extend_from_slice(b"0000000000 65535 f \n");
        for offset in offsets {
            bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        bytes.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        bytes
    }

    pub(crate) fn stream(dictionary: &str, content: &[u8]) -> Vec<u8> {
        let mut object =
            format!("<< {dictionary} /Length {} >>\nstream\n", content.len()).into_bytes();
        object.extend_from_slice(content);
        object.extend_from_slice(b"\nendstream");
        object
    }

    fn text(object: &str) -> Vec<u8> {
        object.as_bytes().to_vec()
    }

    /// The catalog, the page tree and `pages` pages that all use the font
    /// object 3 + `pages` and have the content streams given.
    fn document(contents: &[Vec<u8>], font: Vec<Vec<u8>>, resources: &str) -> Vec<u8> {
        let count = contents.len();
        // 1 catalog, 2 pages, 3.. page objects, then content streams, then
        // the font objects.
        let first_content = 3 + count;
        let first_font = first_content + count;
        let kids: String = (0..count)
            .map(|page| format!("{} 0 R ", 3 + page))
            .collect();
        let mut objects = vec![
            text("<< /Type /Catalog /Pages 2 0 R >>"),
            text(&format!(
                "<< /Type /Pages /Kids [{kids}] /Count {count} /MediaBox [0 0 595 842] \
                 /Resources << /Font << /F1 {first_font} 0 R >> {resources} >> >>"
            )),
        ];
        for page in 0..count {
            objects.push(text(&format!(
                "<< /Type /Page /Parent 2 0 R /Contents {} 0 R >>",
                first_content + page
            )));
        }
        for content in contents {
            objects.push(stream("", content));
        }
        objects.extend(font);
        pdf(&objects)
    }

    /// Pages of Latin text in Helvetica, one line of text for each line of
    /// a page.
    pub(crate) fn latin(pages: &[&[&str]]) -> Vec<u8> {
        let contents: Vec<Vec<u8>> = pages
            .iter()
            .map(|lines| {
                let mut content = String::from("BT /F1 12 Tf 72 770 Td 14 TL\n");
                for line in *lines {
                    content.push_str(&format!("({line}) Tj T*\n"));
                }
                content.push_str("ET");
                content.into_bytes()
            })
            .collect();
        let font = vec![text(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        )];
        document(&contents, font, "")
    }

    /// One page whose lines are written with a font of two-byte codes, as
    /// a browser or a word processor writes Korean: the code of a character
    /// is its number in the font, and a `ToUnicode` table says which
    /// character that is. Every character of `lines` gets a code of its
    /// own, counted from 1; a space is a move of the pen, not a character.
    pub(crate) fn korean(lines: &[&str]) -> Vec<u8> {
        korean_with_table(lines, None)
    }

    /// The same page; with `table` the font names that as its `ToUnicode`
    /// table instead of the one that fits the text.
    pub(crate) fn korean_with_table(lines: &[&str], table: Option<&[u8]>) -> Vec<u8> {
        let mut codes: Vec<char> = Vec::new();
        let mut content = String::from("BT /F1 12 Tf 72 770 Td 16 TL\n");
        for line in lines {
            content.push('[');
            for (index, word) in line.split(' ').enumerate() {
                if index > 0 {
                    // Move the pen as far as a space is wide.
                    content.push_str(" -300 ");
                }
                content.push('<');
                for character in word.chars() {
                    let code = match codes.iter().position(|known| *known == character) {
                        Some(at) => at + 1,
                        None => {
                            codes.push(character);
                            codes.len()
                        }
                    };
                    content.push_str(&format!("{code:04X}"));
                }
                content.push('>');
            }
            content.push_str("] TJ T*\n");
        }
        content.push_str("ET");
        let mut map = String::from(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
             /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
             1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
        );
        map.push_str(&format!("{} beginbfchar\n", codes.len()));
        for (index, character) in codes.iter().enumerate() {
            let mut units = [0u16; 2];
            let utf16: String = character
                .encode_utf16(&mut units)
                .iter()
                .map(|unit| format!("{unit:04X}"))
                .collect();
            map.push_str(&format!("<{:04X}> <{utf16}>\n", index + 1));
        }
        map.push_str("endbfchar\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend");
        // Objects 5 (font), 6 (descendant), 7 (descriptor), 8 (ToUnicode).
        let font = vec![
            text(
                "<< /Type /Font /Subtype /Type0 /BaseFont /NaruTest /Encoding /Identity-H \
                 /DescendantFonts [6 0 R] /ToUnicode 8 0 R >>",
            ),
            text(
                "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /NaruTest \
                 /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
                 /FontDescriptor 7 0 R /DW 1000 >>",
            ),
            text(
                "<< /Type /FontDescriptor /FontName /NaruTest /Flags 4 \
                 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 \
                 /CapHeight 700 /StemV 80 >>",
            ),
            stream("", table.unwrap_or(map.as_bytes())),
        ];
        document(&[content.into_bytes()], font, "")
    }

    /// One page written the way older Korean software wrote it: its font
    /// names one of Adobe's own code tables (`UniKS-UCS2-H`: the codes are
    /// the characters in UTF-16) and has no `ToUnicode` table. The page says
    /// "한글".
    pub(crate) fn korean_with_named_codes() -> Vec<u8> {
        let content = b"BT /F1 12 Tf 72 770 Td <D55CAE00> Tj ET".to_vec();
        let font = vec![
            text(
                "<< /Type /Font /Subtype /Type0 /BaseFont /Batang /Encoding /UniKS-UCS2-H \
                 /DescendantFonts [6 0 R] >>",
            ),
            text(
                "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Batang \
                 /CIDSystemInfo << /Registry (Adobe) /Ordering (Korea1) /Supplement 2 >> \
                 /FontDescriptor 7 0 R /DW 1000 >>",
            ),
            text(
                "<< /Type /FontDescriptor /FontName /Batang /Flags 4 \
                 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 \
                 /CapHeight 700 /StemV 80 >>",
            ),
        ];
        document(&[content], font, "")
    }

    /// One page that says "before", draws the drawings `/X0` (and through
    /// it what `drawings` say) and says "after". `drawings[n]` is the
    /// content of `/X<n>`.
    pub(crate) fn with_drawings(drawings: &[&str]) -> Vec<u8> {
        // 1 catalog, 2 pages, 3 page, 4 content, 5 font, 6.. drawings.
        let names: String = (0..drawings.len())
            .map(|index| format!("/X{index} {} 0 R ", 6 + index))
            .collect();
        let mut font = vec![text(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        )];
        for drawing in drawings {
            font.push(stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 100 100]",
                drawing.as_bytes(),
            ));
        }
        let content = b"BT /F1 12 Tf 72 770 Td (before) Tj ET\n/X0 Do\n\
            BT /F1 12 Tf 72 700 Td (after) Tj ET"
            .to_vec();
        document(&[content], font, &format!("/XObject << {names} >>"))
    }

    /// A page whose parent is the page itself and that has no size of its
    /// own to end the search with.
    pub(crate) fn looping_tree() -> Vec<u8> {
        pdf(&[
            text("<< /Type /Catalog /Pages 2 0 R >>"),
            text("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            text("<< /Type /Page /Parent 3 0 R /Contents 4 0 R >>"),
            stream("", b"BT ET"),
        ])
    }

    /// `zeros` zero bytes (one at least) as a zlib stream, written bit by
    /// bit: one block of the fixed codes that says "a zero" and then "the
    /// 258 bytes before this, once more" for as long as it takes. Thirteen
    /// bits stand for 258 bytes.
    pub(crate) fn deflated_zeros(zeros: usize) -> Vec<u8> {
        struct Bits {
            bytes: Vec<u8>,
            used: usize,
        }
        impl Bits {
            /// The lowest `count` bits of `value`, the lowest first.
            fn push(&mut self, value: u32, count: u32) {
                for bit in 0..count {
                    if self.used.is_multiple_of(8) {
                        self.bytes.push(0);
                    }
                    let last = self.bytes.len() - 1;
                    self.bytes[last] |= (((value >> bit) & 1) as u8) << (self.used % 8);
                    self.used += 1;
                }
            }

            /// A code of the fixed table: its highest bit first.
            fn code(&mut self, code: u32, length: u32) {
                for bit in (0..length).rev() {
                    self.push(code >> bit, 1);
                }
            }
        }
        // The two bytes every zlib stream begins with.
        let mut bits = Bits {
            bytes: vec![0x78, 0x01],
            used: 16,
        };
        // The last block; of the fixed codes.
        bits.push(1, 1);
        bits.push(1, 2);
        // The byte 0.
        bits.code(0x30, 8);
        for _ in 0..(zeros - 1) / 258 {
            // A length of 258, at a distance of 1.
            bits.code(0xC5, 8);
            bits.code(0, 5);
        }
        for _ in 0..(zeros - 1) % 258 {
            bits.code(0x30, 8);
        }
        // The end of the block.
        bits.code(0, 7);
        let mut bytes = bits.bytes;
        // The checksum (Adler-32) of zeros: the first sum stays 1, the
        // second counts the bytes.
        let checksum = (((zeros % 65_521) as u32) << 16) | 1;
        bytes.extend_from_slice(&checksum.to_be_bytes());
        bytes
    }

    /// One page whose content is a compressed stream that unpacks to
    /// `zeros` zero bytes: the file is about a hundred and sixty times
    /// smaller than what the parser unpacks in one piece.
    pub(crate) fn unpacking_to(zeros: usize) -> Vec<u8> {
        pdf(&[
            text("<< /Type /Catalog /Pages 2 0 R >>"),
            text("<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 595 842] >>"),
            text("<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>"),
            stream("/Filter /FlateDecode", &deflated_zeros(zeros)),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::clock::CancelReason;

    fn limits() -> PdfLimits {
        PdfLimits {
            budget: Duration::from_secs(20),
            ..PdfLimits::default()
        }
    }

    fn text_of(bytes: &[u8], limits: &PdfLimits) -> Result<PdfText, PdfError> {
        extract(bytes, limits, &AtomicBool::new(false))
    }

    #[test]
    fn pages_come_one_after_the_other_below_their_headings() {
        let pdf = samples::latin(&[&["Hello, world.", "Second line."], &["Page two."]]);
        let read = text_of(&pdf, &limits()).unwrap();
        assert_eq!(
            read.text,
            "--- Page 1 ---\nHello, world.\nSecond line.\n\n--- Page 2 ---\nPage two."
        );
        assert_eq!((read.pages, read.pages_read, read.pages_failed), (2, 2, 0));
        assert!(!read.no_text && !read.cut);
    }

    #[test]
    fn korean_text_of_a_font_with_a_unicode_table_is_read() {
        let lines = [
            "나루 브라우저 시험 문서",
            "한글과 English 2026년 11월 섞인 줄",
            "값: 1,234원 (세금 포함)",
        ];
        let read = text_of(&samples::korean(&lines), &limits()).unwrap();
        assert_eq!(
            read.text,
            format!("--- Page 1 ---\n{}", lines.join("\n")),
            "{:?}",
            read.text
        );
        assert_eq!((read.pages, read.pages_failed), (1, 0));
    }

    #[test]
    fn korean_text_of_a_font_with_a_named_code_table_is_not_read() {
        // What `pdf-extract` cannot do: it knows the two identity tables
        // and tables that are in the file, not the ones Adobe named. A
        // page of such a font is lost, and its line says why.
        let read = text_of(&samples::korean_with_named_codes(), &limits()).unwrap();
        assert_eq!(
            read.text,
            "--- Page 1 ---\n[This page could not be read: unsupported encoding UniKS-UCS2-H]"
        );
        assert_eq!((read.pages, read.pages_failed, read.no_text), (1, 1, false));
    }

    #[test]
    fn a_page_the_parser_gives_up_on_costs_that_page_only() {
        // The second page shows text with a font the page does not have:
        // `pdf-extract` panics there.
        let mut pdf = samples::latin(&[&["Good page."], &["Bad page."], &["Last page."]]);
        let needle = b"BT /F1 12 Tf 72 770 Td 14 TL\n(Bad page.)";
        let at = pdf
            .windows(needle.len())
            .position(|window| window == needle)
            .unwrap();
        // The same length, so the offsets of the file stay right.
        pdf[at + 4..at + 6].copy_from_slice(b"F9");
        let read = text_of(&pdf, &limits()).unwrap();
        assert_eq!((read.pages, read.pages_read, read.pages_failed), (3, 3, 1));
        let pages: Vec<&str> = read.text.split("\n\n").collect();
        assert_eq!(pages[0], "--- Page 1 ---\nGood page.");
        assert!(
            pages[1].starts_with("--- Page 2 ---\n[This page could not be read: "),
            "{}",
            pages[1]
        );
        assert_eq!(pages[2], "--- Page 3 ---\nLast page.");
    }

    #[test]
    fn the_pages_and_the_text_have_limits() {
        let pdf = samples::latin(&[&["one"], &["two"], &["three"], &["four"]]);
        let few = PdfLimits {
            max_pages: 2,
            ..limits()
        };
        let read = text_of(&pdf, &few).unwrap();
        assert_eq!(
            read.text,
            "--- Page 1 ---\none\n\n--- Page 2 ---\ntwo\n\n\
             [The PDF has 4 pages; only the first 2 were read.]"
        );
        assert_eq!((read.pages, read.pages_read), (4, 2));

        // 40 bytes hold the first page and part of the second.
        let short = PdfLimits {
            max_text_bytes: 40,
            ..limits()
        };
        let read = text_of(&pdf, &short).unwrap();
        assert!(read.cut);
        assert!(read
            .text
            .starts_with("--- Page 1 ---\none\n\n--- Page 2 ---\ntwo"));
        assert!(
            read.text.ends_with(
                "[The text of the PDF was cut after 40 bytes: page 3 of 4 is where it ends.]"
            ),
            "{}",
            read.text
        );
        assert!(!read.text.contains("four"));
    }

    #[test]
    fn a_pdf_without_text_says_that_it_is_probably_scanned() {
        // A page that only draws a rectangle, as a scanned page only draws
        // its picture.
        let mut pdf = samples::latin(&[&["x"]]);
        let needle = b"BT /F1 12 Tf 72 770 Td 14 TL\n(x) Tj T*\nET";
        let at = pdf
            .windows(needle.len())
            .position(|window| window == needle)
            .unwrap();
        // The same length, so the offsets of the file stay right.
        let mut blank = b"0 0 100 100 re f".to_vec();
        blank.resize(needle.len(), b' ');
        pdf[at..at + needle.len()].copy_from_slice(&blank);
        let read = text_of(&pdf, &limits()).unwrap();
        assert!(read.no_text);
        assert_eq!(read.text, format!("[{NO_TEXT_NOTE} (1 page)]"));
    }

    #[test]
    fn what_is_no_pdf_and_what_needs_a_password_are_errors() {
        for bytes in [
            &b"not a pdf at all"[..],
            b"%PDF-1.7\nbroken",
            b"",
            b"\x89PNG\r\n\x1a\n",
        ] {
            assert!(
                matches!(text_of(bytes, &limits()), Err(PdfError::Unreadable(_))),
                "{bytes:?}"
            );
        }
        assert_eq!(
            PdfError::Encrypted.to_string(),
            "The PDF is protected with a password and cannot be read here."
        );
        assert_eq!(
            PdfError::TooLarge {
                size: 40 * 1024 * 1024,
                limit: 32 * 1024 * 1024
            }
            .to_string(),
            "The PDF is too large to read (40.0 MiB; the limit is 32.0 MiB)."
        );
        assert_eq!(
            PdfError::TimedOut(Duration::from_secs(30)).to_string(),
            "The PDF could not be read within 30 seconds."
        );
    }

    /// The PDF in `bytes`, encrypted (RC4, 128 bits) with these passwords.
    pub(super) fn encrypted(bytes: &[u8], owner: &str, user: &str) -> Vec<u8> {
        use pdf_extract::{EncryptionState, EncryptionVersion, Permissions};
        let mut document = Document::load_mem(bytes).unwrap();
        // The key of a file is made from its passwords and its id.
        let id = Object::string_literal("naru-test-file-1");
        document
            .trailer
            .set("ID", Object::Array(vec![id.clone(), id]));
        let state = EncryptionState::try_from(EncryptionVersion::V2 {
            document: &document,
            owner_password: owner,
            user_password: user,
            key_length: 128,
            permissions: Permissions::all(),
        })
        .unwrap();
        document.encrypt(&state).unwrap();
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn a_pdf_that_opens_with_a_password_only_is_refused_and_one_that_only_restricts_its_use_is_read(
    ) {
        let plain = samples::latin(&[&["Sealed text."]]);
        // The text is not in the file as it is.
        let sealed = encrypted(&plain, "owner", "user");
        assert!(!sealed
            .windows(b"Sealed text.".len())
            .any(|window| window == b"Sealed text."));
        assert_eq!(text_of(&sealed, &limits()), Err(PdfError::Encrypted));
        // Without a password to open it (an owner password only limits
        // printing and copying), it is read like any other.
        let limited = encrypted(&plain, "owner", "");
        assert_eq!(
            text_of(&limited, &limits()).unwrap().text,
            "--- Page 1 ---\nSealed text."
        );
    }

    #[test]
    fn a_stream_of_the_tests_unpacks_to_as_many_zeros_as_it_says() {
        for zeros in [1, 2, 258, 259, 260, 1_000, 70_000, 3 * 1024 * 1024] {
            let mut dictionary = Dictionary::new();
            dictionary.set("Filter", Object::Name(b"FlateDecode".to_vec()));
            let packed = samples::deflated_zeros(zeros);
            let unpacked = Stream::new(dictionary, packed.clone())
                .decompressed_content()
                .unwrap();
            assert_eq!(unpacked.len(), zeros);
            assert!(unpacked.iter().all(|byte| *byte == 0));
            // About 160 to 1.
            assert!(
                packed.len() <= zeros / 150 + 300,
                "{zeros}: {}",
                packed.len()
            );
        }
        // A page of such a stream is a page without text.
        let read = text_of(&samples::unpacking_to(100_000), &limits()).unwrap();
        assert!(read.no_text, "{}", read.text);
    }

    // `read_pdf` starts the helper program: it has to be built before this
    // test runs (`cargo build --bin naru-pdf-text`; see `child`).
    #[test]
    fn a_file_over_the_size_limit_is_not_opened() {
        let dir = crate::agent_rt::test_support::TestDir::new();
        let path = dir.path().join("big.pdf");
        std::fs::write(&path, samples::latin(&[&["x"]])).unwrap();
        let tiny = PdfLimits {
            max_file_bytes: 100,
            ..limits()
        };
        assert!(matches!(
            read_pdf(&path, &tiny, None),
            Err(PdfError::TooLarge { limit: 100, .. })
        ));
        assert_eq!(
            read_pdf(&path, &limits(), None).unwrap().text,
            "--- Page 1 ---\nx"
        );
        assert!(matches!(
            read_pdf(&dir.path().join("missing.pdf"), &limits(), None),
            Err(PdfError::Unreadable(_))
        ));
    }

    #[test]
    fn a_drawing_that_draws_itself_is_found_before_the_parser_follows_it() {
        // `/X0` draws `/X1`, which draws `/X0` again.
        let pdf = samples::with_drawings(&["/X1 Do", "/X0 Do"]);
        let read = text_of(&pdf, &limits()).unwrap();
        assert_eq!(
            read.text,
            format!("--- Page 1 ---\n[This page could not be read: {DRAWS_ITSELF}]")
        );
        assert_eq!(read.pages_failed, 1);
        // One that draws only itself.
        let pdf = samples::with_drawings(&["/X0 Do"]);
        assert!(text_of(&pdf, &limits())
            .unwrap()
            .text
            .contains(DRAWS_ITSELF));

        // Drawings that end are followed: the text inside them is read.
        let pdf = samples::with_drawings(&[
            "BT /F1 12 Tf 72 740 Td (inside) Tj ET /X1 Do",
            "BT /F1 12 Tf 72 720 Td (deeper) Tj ET",
        ]);
        let read = text_of(&pdf, &limits()).unwrap();
        assert_eq!(read.pages_failed, 0, "{}", read.text);
        for word in ["before", "inside", "deeper", "after"] {
            assert!(read.text.contains(word), "{word}: {}", read.text);
        }
    }

    #[test]
    fn drawings_nested_or_repeated_without_measure_are_refused() {
        // A chain of forty drawings, each drawing the next.
        let chain: Vec<String> = (0..40)
            .map(|index| {
                if index == 39 {
                    String::from("BT ET")
                } else {
                    format!("/X{} Do", index + 1)
                }
            })
            .collect();
        let chain: Vec<&str> = chain.iter().map(String::as_str).collect();
        let read = text_of(&samples::with_drawings(&chain), &limits()).unwrap();
        assert!(read.text.contains(DRAWN_TOO_DEEP), "{}", read.text);

        // Six levels that each draw the next one ten times: a million
        // drawings from a file of a few hundred bytes.
        let wide: Vec<String> = (0..6)
            .map(|index| {
                if index == 5 {
                    String::from("BT ET")
                } else {
                    format!("/X{} Do ", index + 1).repeat(10)
                }
            })
            .collect();
        let wide: Vec<&str> = wide.iter().map(String::as_str).collect();
        let started = Instant::now();
        let read = text_of(&samples::with_drawings(&wide), &limits()).unwrap();
        assert!(read.text.contains(TOO_MANY_DRAWINGS), "{}", read.text);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn the_nesting_of_a_font_table_is_counted_as_its_parsers_follow_it() {
        // A table as a browser writes it.
        let real = b"/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
            /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
            1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n\
            2 beginbfrange\n<0003> <0004> [<AC00> <B098>]\n<0005> <0006> <0041>\nendbfrange\n\
            endcmap\nend\nend";
        // The dictionary, and the string in it.
        assert_eq!(table_depth(real), 2);
        assert_eq!(table_depth(b""), 0);
        assert_eq!(table_depth(b"[ [ 1 2 ] << /A [ 3 ] >> ] [ ]"), 3);
        assert_eq!(table_depth(b"{ { { } } }"), 3);
        // A string keeps its own brackets and no others.
        assert_eq!(table_depth(b"(a (b (c)) [[[[ <<<< )"), 3);
        assert_eq!(table_depth(b"(\\( \\( \\() [ ]"), 1);
        // A comment of the outermost level hides what is in it.
        assert_eq!(table_depth(b"% [[[[ ((((\n[ ]"), 1);
        // Inside an array there is no comment: the parsers stop there.
        assert_eq!(table_depth(b"[ % ]\n[[[[[[[["), 1);
        // Hexadecimal strings and names nest nothing.
        assert_eq!(table_depth(b"<5B5B5B5B> /a\xff\xfe#5B [ ]"), 1);
        // What begins no value ends the parsing: the sealed half of a font.
        assert_eq!(table_depth(b"[ ] currentfile eexec\n\x80\x01[[[[[[[[[["), 1);
        // Brackets without measure, of every kind.
        assert_eq!(table_depth(&b"[".repeat(5_000)), 5_000);
        assert_eq!(table_depth(&b"(".repeat(5_000)), 5_000);
        assert_eq!(table_depth(&b"<<".repeat(5_000)), 5_000);
        assert_eq!(table_depth(&b"{ [ << /A ".repeat(1_000)), 3_000);
    }

    #[test]
    fn a_font_table_nested_without_measure_is_refused_before_its_parser_follows_it() {
        let lines = ["한글 한 줄"];
        // Without the check `adobe-cmap-parser` would call itself fifty
        // thousand deep here, and the stack of the thread would run out.
        for table in [
            b"[".repeat(50_000),
            b"(".repeat(50_000),
            b"<</A ".repeat(50_000),
        ] {
            let pdf = samples::korean_with_table(&lines, Some(&table));
            assert_eq!(
                text_of(&pdf, &limits()),
                Err(PdfError::Unreadable(TABLE_TOO_DEEP.into())),
                "{:?}",
                &table[..8]
            );
        }
        // A table that only does not fit the text costs the page its
        // characters and nothing else.
        let pdf = samples::korean_with_table(&lines, Some(b"begincmap endcmap"));
        let read = text_of(&pdf, &limits()).unwrap();
        assert_eq!((read.pages, read.pages_failed), (1, 0), "{}", read.text);
        // Sixty-four levels are still read.
        let within = [b"[".repeat(64), b"]".repeat(64)].concat();
        let pdf = samples::korean_with_table(&lines, Some(&within));
        assert!(text_of(&pdf, &limits()).is_ok());
    }

    #[test]
    fn a_page_tree_that_leads_back_to_itself_is_refused() {
        let read = text_of(&samples::looping_tree(), &limits()).unwrap();
        assert_eq!(
            read.text,
            format!("--- Page 1 ---\n[This page could not be read: {TREE_LOOPS}]")
        );
    }

    #[test]
    fn a_panic_of_the_job_is_an_error_and_frees_its_place() {
        let workers = Workers::new(1);
        let outcome: Result<(), PdfError> =
            guarded(&workers, Duration::from_secs(10), None, |_| {
                panic!("the parser gave up")
            });
        assert_eq!(outcome, Err(PdfError::Damaged));
        // The place of the thread is free again.
        let outcome = guarded(&workers, Duration::from_secs(10), None, |_| Ok(7));
        assert_eq!(outcome, Ok(7));
        assert_eq!(workers.live(), 0);
    }

    #[test]
    fn the_caller_gives_up_after_the_budget_and_the_thread_is_told_to_stop() {
        let workers = Workers::new(1);
        let (ended, at_end) = sync_channel::<()>(1);
        let started = Instant::now();
        let outcome: Result<(), PdfError> =
            guarded(&workers, Duration::from_millis(150), None, move |stop| {
                // A parser that never ends by itself.
                while !stop.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let _ = ended.send(());
                Ok(())
            });
        assert_eq!(outcome, Err(PdfError::TimedOut(Duration::from_millis(150))));
        assert!(started.elapsed() < Duration::from_secs(5));
        // The thread saw the flag and ended; then its place is free.
        at_end.recv_timeout(Duration::from_secs(10)).unwrap();
        let free = Instant::now() + Duration::from_secs(10);
        while workers.live() != 0 && Instant::now() < free {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(workers.live(), 0);
    }

    #[test]
    fn threads_that_do_not_end_take_places_and_then_no_file_is_read() {
        let workers = Workers::new(2);
        let release = Arc::new(AtomicBool::new(false));
        for _ in 0..2 {
            let release = Arc::clone(&release);
            // Deaf to the stop flag, as a parser in a loop of its own is.
            let outcome: Result<(), PdfError> =
                guarded(&workers, Duration::from_millis(50), None, move |_| {
                    while !release.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Ok(())
                });
            assert!(matches!(outcome, Err(PdfError::TimedOut(_))));
        }
        assert_eq!(workers.live(), 2);
        let started = Instant::now();
        let refused: Result<(), PdfError> =
            guarded(&workers, Duration::from_secs(10), None, |_| Ok(()));
        assert_eq!(refused, Err(PdfError::Busy));
        // Refused at once: nothing waited for the stuck threads.
        assert!(started.elapsed() < Duration::from_secs(2));
        release.store(true, Ordering::Release);
        let free = Instant::now() + Duration::from_secs(10);
        while workers.live() != 0 && Instant::now() < free {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(workers.live(), 0);
    }

    #[test]
    fn a_stopped_run_does_not_wait_for_the_file() {
        let workers = Workers::new(1);
        let cancel = CancelToken::new();
        let stopper = cancel.clone();
        let hand = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            stopper.cancel(CancelReason::Interrupt);
        });
        let started = Instant::now();
        let outcome: Result<(), PdfError> =
            guarded(&workers, Duration::from_secs(60), Some(&cancel), |stop| {
                while !stop.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            });
        hand.join().unwrap();
        assert_eq!(outcome, Err(PdfError::Stopped));
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(PdfError::Stopped.to_string(), "Operation aborted");
    }

    #[test]
    fn the_text_of_a_page_is_cleaned() {
        assert_eq!(
            clean_page("\n  첫 줄 \u{0}\u{7}\r\n둘째\t줄  \n\n\n"),
            "첫 줄\n둘째\t줄"
        );
        assert_eq!(clean_page(" \n\u{0} "), "");
        assert_eq!(
            panic_text(&String::from("unsupported   encoding\nKSCms-UHC-H")),
            "unsupported encoding KSCms-UHC-H"
        );
        assert_eq!(panic_text(&()), "it uses something that is not supported");
    }
}
