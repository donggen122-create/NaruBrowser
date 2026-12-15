//! Reading a PDF in a process of its own: what the browser process does
//! ([`read`]) and what the helper program `naru-pdf-text.exe` does
//! ([`helper_main`]), and what the two say to each other.
//!
//! The browser starts the helper for one file and ends it with that file:
//!
//! ~~~text
//! naru-pdf-text.exe <path> <max file bytes> <max pages> <max text bytes> <budget ms>
//! ~~~
//!
//! The path is the one the caller resolved and was allowed to read. The
//! helper opens that file for reading and no other file, writes one JSON
//! document to its standard output and ends with the exit code 0:
//!
//! ~~~text
//! {"v":1,"ok":{"text":"...","pages":2,"pagesRead":2,"pagesFailed":0,"noText":false,"cut":false}}
//! {"v":1,"err":{"unreadable":{"reason":"..."}}}
//! ~~~
//!
//! Everything else is a helper that failed: another exit code, an answer
//! that is not this document, more output than the limits of the text
//! allow. The browser trusts none of it further than that: the file is
//! whatever a user attached, and the helper is the process that parsed it.
//!
//! Inside the helper the file is read as it was read inside the browser
//! before (a thread with a large stack, `catch_unwind`, the checks before
//! the parser, the limits): that is what gives a broken file an error that
//! says what is wrong with it. What the process adds is that the three
//! things no thread can contain end the helper and nothing else: memory
//! without measure (the job of the helper limits it, [`MEMORY_BYTES`]), a
//! stack that runs out, and a parser that never returns (the job is ended
//! at the time budget or when the run is stopped).

use super::{extract, guarded, PdfError, PdfLimits, PdfText, Workers};
#[cfg(windows)]
use super::Place;
use crate::agent_rt::clock::CancelToken;
use crate::agent_rt::tools::format_size;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

/// The helper program, in the folder of the running program.
pub const HELPER_EXE: &str = "naru-pdf-text.exe";

/// The memory one helper may commit: 1 GiB, thirty-two times the largest
/// file that is read (32 MiB).
///
/// Why this much: the file is in memory once as it is and once more as
/// the objects of the document, and a stream is unpacked whole when its
/// page is read. What a helper of a release build had committed at most
/// (the test `what_reading_costs_a_helper`, 2026-11-18):
///
/// - a file at the size limit, a thousand pages of text: 85 MiB;
/// - a scanned page that unpacks to 104 MiB (A4, 600 dpi, colour): 244 MiB;
/// - a page of nothing but drawing commands, 8 MiB of them: 509 MiB. The
///   parser keeps every command as objects, about sixty times its size in
///   the file. That is what the limit cuts off first among real files: one
///   page of more than about 16 MiB of drawing commands is not read, and
///   the document with it.
///
/// Why not more: at most four helpers run at a time, so PDF files can
/// commit 4 GiB together, for thirty seconds at most. A stream that
/// unpacks without measure (about 1000 to 1 is what the format allows:
/// 32 GiB from a file of 32 MiB) runs into any limit; with this one a
/// stream of 4 GiB ended its helper after a quarter of a second.
pub const MEMORY_BYTES: usize = 1024 * 1024 * 1024;

/// The exit code of a helper that got no more memory.
pub const OUT_OF_MEMORY_EXIT: u32 = 0x4E50_4F4D;
/// The exit code of a helper that was started with arguments it does not
/// know.
const USAGE_EXIT: u8 = 2;
/// The exit code of a helper that could not write its answer.
const WRITE_EXIT: u8 = 3;
/// The version of the answer.
const VERSION: u32 = 1;
/// What an answer may be longer than the text it carries, and a text
/// longer than its limit (the notes below the text).
const ROOM_BYTES: usize = 64 * 1024;

pub const HELPER_MISSING: &str = "the part of Naru that reads PDF files (naru-pdf-text.exe) is \
    missing or could not be started";

/// What is said of a file whose reading needed more than `limit` bytes of
/// memory.
pub fn too_much_memory(limit: usize) -> String {
    format!(
        "reading it takes more memory than a PDF may use (the limit is {})",
        format_size(limit as u64)
    )
}

/// Ends this process the way a helper ends that got no more memory. The
/// allocator of the helper calls this, so it allocates nothing.
pub fn out_of_memory() -> ! {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        // SAFETY: ends this process, at once and without running anything
        // of it any more.
        let _ = unsafe { TerminateProcess(GetCurrentProcess(), OUT_OF_MEMORY_EXIT) };
    }
    std::process::abort()
}

// ---------------------------------------------------------------- the answer

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    v: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ok: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    err: Option<Refusal>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Text {
    text: String,
    pages: usize,
    pages_read: usize,
    pages_failed: usize,
    no_text: bool,
    cut: bool,
}

/// The errors a helper can have of its own.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
enum Refusal {
    TooLarge { size: u64, limit: u64 },
    Encrypted,
    Unreadable { reason: String },
    Damaged,
    TimedOut,
}

fn answer_of(outcome: Result<PdfText, PdfError>) -> Answer {
    let (ok, err) = match outcome {
        Ok(read) => (
            Some(Text {
                text: read.text,
                pages: read.pages,
                pages_read: read.pages_read,
                pages_failed: read.pages_failed,
                no_text: read.no_text,
                cut: read.cut,
            }),
            None,
        ),
        Err(error) => (
            None,
            Some(match error {
                PdfError::TooLarge { size, limit } => Refusal::TooLarge { size, limit },
                PdfError::Encrypted => Refusal::Encrypted,
                PdfError::Unreadable(reason) => Refusal::Unreadable { reason },
                PdfError::TimedOut(_) => Refusal::TimedOut,
                // A helper reads one file and has no run to be stopped with.
                PdfError::Damaged | PdfError::Busy | PdfError::Stopped => Refusal::Damaged,
            }),
        ),
    };
    Answer {
        v: VERSION,
        ok,
        err,
    }
}

/// What an answer says, when it is one that a helper within `limits` can
/// have given.
fn outcome_of(output: &[u8], limits: &PdfLimits) -> Result<PdfText, PdfError> {
    let answer: Answer = serde_json::from_slice(output).map_err(|_| PdfError::Damaged)?;
    if answer.v != VERSION {
        return Err(PdfError::Damaged);
    }
    match (answer.ok, answer.err) {
        (Some(read), None) => {
            let within = read.text.len() <= limits.max_text_bytes.saturating_add(ROOM_BYTES)
                && read.pages_read <= read.pages
                && read.pages_read <= limits.max_pages
                && read.pages_failed <= read.pages_read;
            if !within {
                return Err(PdfError::Damaged);
            }
            Ok(PdfText {
                text: read.text,
                pages: read.pages,
                pages_read: read.pages_read,
                pages_failed: read.pages_failed,
                no_text: read.no_text,
                cut: read.cut,
            })
        }
        (None, Some(refusal)) => Err(match refusal {
            Refusal::TooLarge { size, limit } => PdfError::TooLarge { size, limit },
            Refusal::Encrypted => PdfError::Encrypted,
            Refusal::Unreadable { reason } => PdfError::Unreadable(reason),
            Refusal::Damaged => PdfError::Damaged,
            Refusal::TimedOut => PdfError::TimedOut(limits.budget),
        }),
        _ => Err(PdfError::Damaged),
    }
}

/// The most a helper within `limits` writes: in JSON a character of the
/// text takes two bytes at most (control characters, which take six, are
/// not in the text of a page).
fn max_output(limits: &PdfLimits) -> usize {
    limits
        .max_text_bytes
        .saturating_mul(2)
        .saturating_add(ROOM_BYTES)
}

// ---------------------------------------------------------------- the arguments

struct Request {
    path: PathBuf,
    limits: PdfLimits,
    /// What a test asks the helper to do instead; debug builds only.
    test: Option<String>,
}

fn arguments(path: &Path, limits: &PdfLimits, test: Option<&str>) -> Vec<OsString> {
    let mut arguments = vec![path.as_os_str().to_owned()];
    arguments.extend(
        [
            limits.max_file_bytes,
            limits.max_pages as u64,
            limits.max_text_bytes as u64,
            limits.budget.as_millis().min(u128::from(u64::MAX)) as u64,
        ]
        .map(|number| OsString::from(number.to_string())),
    );
    arguments.extend(test.map(|test| OsString::from(format!("--test={test}"))));
    arguments
}

fn request(arguments: &[OsString]) -> Option<Request> {
    let (path, rest) = arguments.split_first()?;
    if path.is_empty() || !(4..=5).contains(&rest.len()) {
        return None;
    }
    let number = |index: usize| rest[index].to_str()?.parse::<u64>().ok();
    let test = match rest.get(4) {
        Some(test) => Some(test.to_str()?.strip_prefix("--test=")?.to_owned()),
        None => None,
    };
    Some(Request {
        path: PathBuf::from(path),
        limits: PdfLimits {
            max_file_bytes: number(0)?,
            max_pages: usize::try_from(number(1)?).ok()?,
            max_text_bytes: usize::try_from(number(2)?).ok()?,
            budget: Duration::from_millis(number(3)?),
        },
        test,
    })
}

// ---------------------------------------------------------------- the helper

/// The bytes of the file, which is opened for reading only; never more
/// than `limit` of them, however the file grows while it is read.
fn file_bytes(path: &Path, limit: u64) -> Result<Vec<u8>, PdfError> {
    let unreadable = |error: std::io::Error| PdfError::Unreadable(error.to_string());
    let file = std::fs::File::open(path).map_err(unreadable)?;
    let size = file.metadata().map_err(unreadable)?.len();
    let mut bytes = Vec::new();
    if size <= limit {
        file.take(limit.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(unreadable)?;
    }
    let size = size.max(bytes.len() as u64);
    if size > limit {
        return Err(PdfError::TooLarge { size, limit });
    }
    Ok(bytes)
}

/// Reads the file in this process: what the helper is for. `workers` are
/// the places of this process.
fn read_here(
    workers: &Arc<Workers>,
    path: &Path,
    limits: &PdfLimits,
    cancel: Option<&CancelToken>,
) -> Result<PdfText, PdfError> {
    let (path, limits) = (path.to_owned(), *limits);
    guarded(workers, limits.budget, cancel, move |stop| {
        // Read here: a slow disk is inside the time budget too.
        let bytes = file_bytes(&path, limits.max_file_bytes)?;
        extract(&bytes, &limits, stop)
    })
}

/// The `main` of `naru-pdf-text.exe`.
pub fn helper_main() -> ExitCode {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let Some(request) = request(&arguments) else {
        return ExitCode::from(USAGE_EXIT);
    };
    let staged = match request.test.as_deref() {
        None => None,
        #[cfg(debug_assertions)]
        Some(test) => testing::run(test, &request.path),
        // What is shipped has no other way to run.
        #[cfg(not(debug_assertions))]
        Some(_) => return ExitCode::from(USAGE_EXIT),
    };
    let outcome = staged.unwrap_or_else(|| {
        // The browser ends this process at the same budget; the wait here
        // is for a helper that somebody started by hand.
        read_here(&Workers::new(1), &request.path, &request.limits, None)
    });
    let Ok(answer) = serde_json::to_vec(&answer_of(outcome)) else {
        return ExitCode::from(WRITE_EXIT);
    };
    let mut output = std::io::stdout().lock();
    match output.write_all(&answer).and_then(|()| output.flush()) {
        // Returning ends the process, with a thread that was given up too.
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(WRITE_EXIT),
    }
}

/// What a helper of a debug build does when a test asks for it: the ways
/// a helper can go wrong that no file is known to cause.
#[cfg(debug_assertions)]
mod testing {
    use super::*;

    /// `None` goes on to read the file. Most of these never return.
    pub(super) fn run(test: &str, path: &Path) -> Option<Result<PdfText, PdfError>> {
        let said = |text: String| Some(Err(PdfError::Unreadable(text)));
        match test {
            // A parser that never returns. It keeps the file to itself for
            // as long as it lives, so a test can see that it is alive. The
            // file is asked for until it is had: whoever looks at it at
            // the same moment (the test does, a virus scanner may) has it
            // open for that moment.
            "hang" => {
                let _held = loop {
                    if let Some(file) = exclusive(path) {
                        break file;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                };
                loop {
                    std::thread::sleep(Duration::from_secs(3600));
                }
            }
            "garbage" => write_and_exit(b"%PDF-1.7 this is not an answer"),
            // An answer, and more after it.
            "tail" => {
                let mut answer = serde_json::to_vec(&answer_of(Err(PdfError::Encrypted))).unwrap();
                answer.extend_from_slice(b"\n{\"v\":1}");
                write_and_exit(&answer)
            }
            "flood" => {
                let block = [b'x'; 64 * 1024];
                let mut output = std::io::stdout().lock();
                loop {
                    if output.write_all(&block).is_err() {
                        std::process::exit(i32::from(WRITE_EXIT));
                    }
                }
            }
            "overflow" => {
                let depth = overflow(1);
                said(format!("returned from a depth of {depth}"))
            }
            "abort" => std::process::abort(),
            "panic" => panic!("the helper gave up"),
            "environment" => {
                let mut names: Vec<String> = std::env::vars_os()
                    .map(|(name, _)| name.to_string_lossy().into_owned())
                    .filter(|name| !name.starts_with('='))
                    .collect();
                names.sort();
                said(format!("environment: {}", names.join(",")))
            }
            "spawn" => said(spawn()),
            _ => {
                // `allocate:<MiB>`: holds that much memory, then reads the
                // file like any other.
                let mib: usize = test.strip_prefix("allocate:")?.parse().ok()?;
                let mut block = vec![0u8; mib * 1024 * 1024];
                for page in block.chunks_mut(4096) {
                    page[0] = 1;
                }
                std::mem::forget(block);
                None
            }
        }
    }

    fn write_and_exit(bytes: &[u8]) -> ! {
        let mut output = std::io::stdout().lock();
        let written = output.write_all(bytes).and_then(|()| output.flush());
        std::process::exit(if written.is_ok() {
            0
        } else {
            i32::from(WRITE_EXIT)
        })
    }

    #[cfg(windows)]
    fn exclusive(path: &Path) -> Option<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .ok()
    }

    #[cfg(not(windows))]
    fn exclusive(path: &Path) -> Option<std::fs::File> {
        std::fs::File::open(path).ok()
    }

    /// Calls itself until the stack is used up.
    #[allow(unconditional_recursion)]
    fn overflow(depth: u64) -> u64 {
        let block = std::hint::black_box([depth; 64]);
        overflow(depth + 1) + block[0]
    }

    /// Tries to start this program once more, as a process of the same job
    /// and as one outside of it, and says what came of it.
    fn spawn() -> String {
        use std::process::{Command, Stdio};
        let attempt = |leave: bool| {
            let Ok(exe) = std::env::current_exe() else {
                return "unknown".to_owned();
            };
            let mut command = Command::new(exe);
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            if leave {
                use std::os::windows::process::CommandExt;
                // CREATE_BREAKAWAY_FROM_JOB
                command.creation_flags(0x0100_0000);
            }
            #[cfg(not(windows))]
            let _ = leave;
            match command.status() {
                Ok(status) => format!("ran ({:?})", status.code()),
                Err(error) => format!("refused ({:?})", error.raw_os_error()),
            }
        };
        format!("inside: {}; outside: {}", attempt(false), attempt(true))
    }
}

// ---------------------------------------------------------------- the browser

/// Where the helper is: beside the running program, as the other helper of
/// Naru is (`ai::browser_mcp_helper_path`).
#[cfg(windows)]
fn helper_exe() -> Option<PathBuf> {
    let running = std::env::current_exe().ok()?;
    let beside = running.with_file_name(HELPER_EXE);
    if beside.is_file() {
        return Some(beside);
    }
    // The tests of this library run from `deps`, one folder below where
    // cargo puts the programs it builds.
    #[cfg(test)]
    {
        static HELPER: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
        let helper = HELPER.get_or_init(|| {
            let profile = crate::cargo_test_support::profile_dir(&running);
            let path = profile.join(HELPER_EXE);
            if !path.is_file() {
                crate::cargo_test_support::build_fixture(profile, "--bin", "naru-pdf-text", &path)?;
            }
            Ok(path)
        });
        Some(
            helper
                .as_ref()
                .cloned()
                .unwrap_or_else(|error| panic!("{error}")),
        )
    }
    #[cfg(not(test))]
    None
}

/// How a helper is started.
#[cfg(windows)]
struct Launch<'a> {
    exe: &'a Path,
    memory: usize,
    test: Option<&'a str>,
}

/// Reads the PDF at `path` in a helper process. `workers` counts the
/// helpers that run: the place is taken before one is started and is free
/// again when its process is gone.
#[cfg(windows)]
fn read_with(
    launch: &Launch<'_>,
    workers: &Arc<Workers>,
    path: &Path,
    limits: &PdfLimits,
    cancel: Option<&CancelToken>,
) -> Result<PdfText, PdfError> {
    use super::job::{run, Caps, End};
    let _place = Place::take(workers).ok_or(PdfError::Busy)?;
    // No process for a run that is stopped already.
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(PdfError::Stopped);
    }
    let caps = Caps {
        memory: launch.memory,
        budget: limits.budget,
        max_output: max_output(limits),
    };
    let arguments = arguments(path, limits, launch.test);
    let end = run(launch.exe, &arguments, &caps, cancel)
        .map_err(|_| PdfError::Unreadable(HELPER_MISSING.into()))?;
    match end {
        End::Stopped => Err(PdfError::Stopped),
        End::TimedOut => Err(PdfError::TimedOut(limits.budget)),
        End::Exited {
            code: 0, output, ..
        } => outcome_of(&output, limits),
        End::Exited {
            code: OUT_OF_MEMORY_EXIT,
            ..
        } => Err(PdfError::Unreadable(too_much_memory(launch.memory))),
        // It crashed, or it is not the helper it should be.
        End::Exited { .. } | End::TooMuchOutput => Err(PdfError::Damaged),
    }
}

/// Reads the PDF at `path` within `limits`, in a helper process. Without
/// the helper it is not read: this process does not parse a PDF itself.
#[cfg(windows)]
pub(super) fn read(
    path: &Path,
    limits: &PdfLimits,
    cancel: Option<&CancelToken>,
) -> Result<PdfText, PdfError> {
    let exe = helper_exe().ok_or_else(|| PdfError::Unreadable(HELPER_MISSING.into()))?;
    let launch = Launch {
        exe: &exe,
        memory: MEMORY_BYTES,
        test: None,
    };
    read_with(&launch, super::workers(), path, limits, cancel)
}

/// Where there are no job objects the file is read in this process, as it
/// was before there was a helper. Naru is built for Windows only.
#[cfg(not(windows))]
pub(super) fn read(
    path: &Path,
    limits: &PdfLimits,
    cancel: Option<&CancelToken>,
) -> Result<PdfText, PdfError> {
    read_here(super::workers(), path, limits, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> PdfLimits {
        PdfLimits {
            budget: Duration::from_secs(60),
            ..PdfLimits::default()
        }
    }

    fn text(text: &str) -> PdfText {
        PdfText {
            text: text.into(),
            pages: 3,
            pages_read: 2,
            pages_failed: 1,
            no_text: false,
            cut: true,
        }
    }

    fn written(outcome: Result<PdfText, PdfError>) -> String {
        String::from_utf8(serde_json::to_vec(&answer_of(outcome)).unwrap()).unwrap()
    }

    #[test]
    fn an_answer_says_what_the_helper_found() {
        let limits = limits();
        let through =
            |outcome: Result<PdfText, PdfError>| outcome_of(written(outcome).as_bytes(), &limits);
        let read = text("--- Page 1 ---\n한글 \"quoted\" \\ and\ttabs\n\n--- Page 2 ---\n[...]");
        assert_eq!(through(Ok(read.clone())), Ok(read));
        for error in [
            PdfError::TooLarge {
                size: 40,
                limit: 32,
            },
            PdfError::Encrypted,
            PdfError::Unreadable("it has no pages".into()),
            PdfError::Damaged,
            PdfError::TimedOut(limits.budget),
        ] {
            assert_eq!(through(Err(error.clone())), Err(error));
        }
        // A helper is not stopped and is never busy.
        assert_eq!(through(Err(PdfError::Stopped)), Err(PdfError::Damaged));
        assert_eq!(through(Err(PdfError::Busy)), Err(PdfError::Damaged));
        // The document as it is written.
        assert_eq!(
            written(Ok(text("a\nb"))),
            r#"{"v":1,"ok":{"text":"a\nb","pages":3,"pagesRead":2,"pagesFailed":1,"noText":false,"cut":true}}"#
        );
        assert_eq!(
            written(Err(PdfError::Encrypted)),
            r#"{"v":1,"err":"encrypted"}"#
        );
        assert_eq!(
            written(Err(PdfError::Unreadable("why".into()))),
            r#"{"v":1,"err":{"unreadable":{"reason":"why"}}}"#
        );
    }

    #[test]
    fn what_is_not_an_answer_of_a_helper_within_its_limits_is_refused() {
        let limits = PdfLimits {
            max_pages: 5,
            max_text_bytes: 100,
            ..limits()
        };
        let ok = |text: &str, pages: i64, read: i64, failed: i64| {
            format!(
                r#"{{"v":1,"ok":{{"text":"{text}","pages":{pages},"pagesRead":{read},"pagesFailed":{failed},"noText":false,"cut":false}}}}"#
            )
        };
        assert!(outcome_of(ok("fine", 9, 5, 5).as_bytes(), &limits).is_ok());
        // The notes below a text that was cut may follow its limit.
        let long = "x".repeat(100 + ROOM_BYTES);
        assert!(outcome_of(ok(&long, 1, 1, 0).as_bytes(), &limits).is_ok());
        let refused = [
            String::new(),
            "%PDF-1.7 this is not an answer".into(),
            "null".into(),
            "[]".into(),
            r#"{"v":1}"#.into(),
            r#"{"v":1,"ok":null,"err":null}"#.into(),
            // Another version of the format.
            ok("fine", 1, 1, 0).replace(r#""v":1"#, r#""v":2"#),
            // Both a text and an error.
            ok("fine", 1, 1, 0).replace(r#"{"v":1,"#, r#"{"v":1,"err":"encrypted","#),
            // Something after the answer, something unknown inside it.
            format!("{}{}", ok("fine", 1, 1, 0), r#"{"v":1}"#),
            ok("fine", 1, 1, 0).replace(r#""cut":false"#, r#""cut":false,"more":1"#),
            r#"{"v":1,"err":"stopped"}"#.into(),
            r#"{"v":1,"err":{"unreadable":{}}}"#.into(),
            // More text, or more pages, than the limits allow.
            ok(&format!("{long}x"), 1, 1, 0),
            ok("fine", 9, 6, 0),
            ok("fine", 3, 4, 0),
            ok("fine", 3, 2, 3),
            ok("fine", 3, -1, 0),
        ];
        for answer in refused {
            assert_eq!(
                outcome_of(answer.as_bytes(), &limits),
                Err(PdfError::Damaged),
                "{}",
                &answer[..answer.len().min(80)]
            );
        }
        // Twice the text and room for what stands around it.
        assert_eq!(max_output(&limits), 200 + ROOM_BYTES);
        assert_eq!(
            max_output(&PdfLimits::default()),
            8 * 1024 * 1024 + 64 * 1024
        );
    }

    #[test]
    fn the_arguments_carry_the_path_and_the_limits() {
        let path = Path::new(r"D:\한글 폴더\보고서 (1).pdf");
        let limits = PdfLimits {
            max_file_bytes: 1_000,
            max_pages: 7,
            max_text_bytes: 40,
            budget: Duration::from_millis(1_500),
        };
        let plain = arguments(path, &limits, None);
        assert_eq!(
            plain,
            [r"D:\한글 폴더\보고서 (1).pdf", "1000", "7", "40", "1500"].map(OsString::from)
        );
        let asked = request(&plain).unwrap();
        assert_eq!((asked.path.as_path(), asked.limits), (path, limits));
        assert_eq!(asked.test, None);
        let staged = arguments(path, &limits, Some("hang"));
        assert_eq!(staged[5], "--test=hang");
        assert_eq!(request(&staged).unwrap().test.as_deref(), Some("hang"));

        let strings =
            |list: &[&str]| -> Vec<OsString> { list.iter().map(OsString::from).collect() };
        for wrong in [
            &[][..],
            &["a.pdf"],
            &["a.pdf", "1", "2", "3"],
            &["", "1", "2", "3", "4"],
            &["a.pdf", "1", "2", "3", "x"],
            &["a.pdf", "1", "2", "-3", "4"],
            &["a.pdf", "1", "2", "3", "4", "hang"],
            &["a.pdf", "1", "2", "3", "4", "--test=hang", "more"],
        ] {
            assert!(request(&strings(wrong)).is_none(), "{wrong:?}");
        }
    }

    #[test]
    fn a_file_is_never_read_beyond_its_limit() {
        let dir = crate::agent_rt::test_support::TestDir::new();
        let path = dir.path().join("a.bin");
        std::fs::write(&path, b"0123456789").unwrap();
        assert_eq!(file_bytes(&path, 10).unwrap(), b"0123456789");
        assert_eq!(
            file_bytes(&path, 9),
            Err(PdfError::TooLarge { size: 10, limit: 9 })
        );
        assert!(matches!(
            file_bytes(&dir.path().join("missing.bin"), 10),
            Err(PdfError::Unreadable(_))
        ));
    }
}

/// These start the debug helper program, which includes fault injection.
#[cfg(all(test, windows, debug_assertions))]
mod helper_tests {
    use super::super::job::{run, Caps, End};
    use super::super::{samples, NO_TEXT_NOTE, TABLE_TOO_DEEP};
    use super::*;
    use crate::agent_rt::clock::CancelReason;
    use crate::agent_rt::test_support::TestDir;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    const MIB: usize = 1024 * 1024;

    fn limits() -> PdfLimits {
        PdfLimits {
            budget: Duration::from_secs(60),
            ..PdfLimits::default()
        }
    }

    /// A folder for the files of a test, the helper and places of its own:
    /// the places of the process are four, and these tests run side by
    /// side.
    struct Bench {
        dir: TestDir,
        exe: PathBuf,
        workers: Arc<Workers>,
    }

    impl Bench {
        fn new() -> Self {
            let exe = helper_exe().expect("the PDF test helper has a path");
            Self {
                dir: TestDir::new(),
                exe,
                workers: Workers::new(64),
            }
        }

        fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        }

        fn read(&self, path: &Path, limits: &PdfLimits) -> Result<PdfText, PdfError> {
            self.read_as(path, limits, MEMORY_BYTES, None, None)
        }

        fn read_as(
            &self,
            path: &Path,
            limits: &PdfLimits,
            memory: usize,
            test: Option<&str>,
            cancel: Option<&CancelToken>,
        ) -> Result<PdfText, PdfError> {
            let launch = Launch {
                exe: &self.exe,
                memory,
                test,
            };
            read_with(&launch, &self.workers, path, limits, cancel)
        }

        /// What comes of a helper that was asked for `test` instead.
        fn staged(&self, test: &str) -> Result<PdfText, PdfError> {
            let path = self.file(&format!("{test}.pdf"), b"%PDF-1.7");
            self.read_as(&path, &limits(), MEMORY_BYTES, Some(test), None)
        }
    }

    fn here(bytes: &[u8], limits: &PdfLimits) -> Result<PdfText, PdfError> {
        extract(bytes, limits, &AtomicBool::new(false))
    }

    /// Whether another process keeps the file to itself: the helper of the
    /// test `hang` does, for as long as it lives.
    fn held(path: &Path) -> bool {
        // ERROR_SHARING_VIOLATION
        std::fs::File::open(path).is_err_and(|error| error.raw_os_error() == Some(32))
    }

    /// Waits until the file is held, `stop` is set or a minute has passed;
    /// returns whether it was held.
    fn wait_until_held(path: &Path, stop: &AtomicBool) -> bool {
        let limit = Instant::now() + Duration::from_secs(60);
        loop {
            if held(path) {
                return true;
            }
            if stop.load(Ordering::Acquire) || Instant::now() >= limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_helper_gives_the_text_and_the_errors_the_extractor_gives() {
        let bench = Bench::new();
        let four = samples::latin(&[&["one"], &["two"], &["three"], &["four"]]);
        let sealed =
            super::super::tests::encrypted(&samples::latin(&[&["Sealed text."]]), "owner", "user");
        let cases: Vec<(&str, Vec<u8>, PdfLimits)> = vec![
            (
                "latin.pdf",
                samples::latin(&[&["Hello, world.", "Second line."], &["Page two."]]),
                limits(),
            ),
            (
                "한글 보고서 (1).pdf",
                samples::korean(&["나루 브라우저 시험 문서", "값: 1,234원 (세금 포함)"]),
                limits(),
            ),
            // A page the parser gives up on, with a panic.
            (
                "named codes.pdf",
                samples::korean_with_named_codes(),
                limits(),
            ),
            // What the checks before the parser find.
            (
                "draws itself.pdf",
                samples::with_drawings(&["/X1 Do", "/X0 Do"]),
                limits(),
            ),
            ("tree.pdf", samples::looping_tree(), limits()),
            (
                "deep table.pdf",
                samples::korean_with_table(&["한글 한 줄"], Some(&b"[".repeat(50_000))),
                limits(),
            ),
            (
                "pages.pdf",
                four.clone(),
                PdfLimits {
                    max_pages: 2,
                    ..limits()
                },
            ),
            (
                "cut.pdf",
                four,
                PdfLimits {
                    max_text_bytes: 40,
                    ..limits()
                },
            ),
            ("sealed.pdf", sealed, limits()),
            ("no pdf.pdf", b"not a pdf at all".to_vec(), limits()),
            ("empty.pdf", Vec::new(), limits()),
        ];
        let mut outcomes = Vec::new();
        for (name, bytes, limits) in &cases {
            let read = bench.read(&bench.file(name, bytes), limits);
            assert_eq!(read, here(bytes, limits), "{name}");
            outcomes.push(read);
        }
        // What was compared is what these files are known to give.
        assert_eq!(
            outcomes[0].as_ref().unwrap().text,
            "--- Page 1 ---\nHello, world.\nSecond line.\n\n--- Page 2 ---\nPage two."
        );
        assert_eq!(
            outcomes[1].as_ref().unwrap().text,
            "--- Page 1 ---\n나루 브라우저 시험 문서\n값: 1,234원 (세금 포함)"
        );
        assert_eq!(outcomes[2].as_ref().unwrap().pages_failed, 1);
        assert_eq!(
            outcomes[5],
            Err(PdfError::Unreadable(TABLE_TOO_DEEP.into()))
        );
        assert!(outcomes[7].as_ref().unwrap().cut);
        assert_eq!(outcomes[8], Err(PdfError::Encrypted));
        assert!(matches!(outcomes[9], Err(PdfError::Unreadable(_))));
        assert_eq!(bench.workers.live(), 0);
    }

    #[test]
    fn an_answer_longer_than_the_pipe_arrives_whole() {
        let bench = Bench::new();
        // Forty pages of four hundred lines: more than a mebibyte of text.
        let line = "The quick brown fox jumps over the lazy dog, again and again and again.";
        let page = vec![line; 400];
        let pages: Vec<&[&str]> = (0..40).map(|_| page.as_slice()).collect();
        let pdf = samples::latin(&pages);
        let expected = here(&pdf, &limits()).unwrap();
        assert!(expected.text.len() > MIB, "{}", expected.text.len());
        assert_eq!(
            bench.read(&bench.file("long.pdf", &pdf), &limits()),
            Ok(expected)
        );
    }

    #[test]
    fn a_stream_that_unpacks_beyond_the_memory_of_the_helper_ends_the_helper_only() {
        let bench = Bench::new();
        let memory = 96 * MIB;
        // 256 MiB of content from a file of less than two.
        let bomb = samples::unpacking_to(256 * MIB);
        assert!(bomb.len() < 2 * MIB, "{}", bomb.len());
        let path = bench.file("bomb.pdf", &bomb);
        let read = bench.read_as(&path, &limits(), memory, None, None);
        assert_eq!(read, Err(PdfError::Unreadable(too_much_memory(memory))));
        assert_eq!(
            read.unwrap_err().to_string(),
            "The PDF could not be read: reading it takes more memory than a PDF may use \
             (the limit is 96.0 MiB)"
        );
        // The same file with less in it is read within the same memory: it
        // is what the stream unpacks to that ended the helper.
        let small = samples::unpacking_to(8 * MIB);
        let path = bench.file("small.pdf", &small);
        let read = bench.read_as(&path, &limits(), memory, None, None);
        assert_eq!(read, here(&small, &limits()));
        assert_eq!(read.unwrap().text, format!("[{NO_TEXT_NOTE} (1 page)]"));
        // And this process reads on.
        let pdf = samples::latin(&[&["after the bomb"]]);
        let path = bench.file("after.pdf", &pdf);
        assert_eq!(
            bench.read(&path, &limits()).unwrap().text,
            "--- Page 1 ---\nafter the bomb"
        );
        assert_eq!(bench.workers.live(), 0);
    }

    #[test]
    fn the_job_limits_the_memory_of_the_helper() {
        let bench = Bench::new();
        let pdf = bench.file("a.pdf", &samples::latin(&[&["x"]]));
        let limits = limits();
        let holding = |mib: usize, memory: usize| {
            let caps = Caps {
                memory,
                budget: limits.budget,
                max_output: max_output(&limits),
            };
            let test = format!("allocate:{mib}");
            let arguments = arguments(&pdf, &limits, Some(&test));
            run(&bench.exe, &arguments, &caps, None).unwrap()
        };
        // Within the limit the helper holds the memory and reads the file.
        // The job counted that memory.
        match holding(24, 64 * MIB) {
            End::Exited {
                code: 0,
                output,
                peak_memory,
            } => {
                assert_eq!(
                    outcome_of(&output, &limits).unwrap().text,
                    "--- Page 1 ---\nx"
                );
                assert!(
                    (24 * MIB..=64 * MIB).contains(&peak_memory),
                    "{peak_memory}"
                );
            }
            other => panic!("{other:?}"),
        }
        // Beyond it the helper does not get the memory, says so with its
        // exit code and has written nothing. It never had more than the
        // limit.
        match holding(128, 64 * MIB) {
            End::Exited {
                code,
                output,
                peak_memory,
            } => {
                assert_eq!(code, OUT_OF_MEMORY_EXIT, "{code:#x}");
                assert!(output.is_empty());
                assert!(peak_memory <= 64 * MIB, "{peak_memory}");
            }
            other => panic!("{other:?}"),
        }
        // The same request in a job that allows more is granted: it was
        // the limit of the job that refused it, not the computer.
        match holding(128, 256 * MIB) {
            End::Exited {
                code: 0,
                peak_memory,
                ..
            } => assert!(
                (128 * MIB..=256 * MIB).contains(&peak_memory),
                "{peak_memory}"
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_helper_that_never_ends_is_ended_at_the_time_budget() {
        let bench = Bench::new();
        let pdf = bench.file("hang.pdf", b"%PDF-1.7");
        // Long enough for the helper to be seen running on a busy computer.
        let budget = Duration::from_secs(3);
        let short = PdfLimits { budget, ..limits() };
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        let (read, was_held) = std::thread::scope(|scope| {
            let watcher = scope.spawn(|| wait_until_held(&pdf, &stop));
            let read = bench.read_as(&pdf, &short, MEMORY_BYTES, Some("hang"), None);
            stop.store(true, Ordering::Release);
            (read, watcher.join().unwrap())
        });
        assert_eq!(read, Err(PdfError::TimedOut(budget)));
        assert!(started.elapsed() >= budget);
        assert!(started.elapsed() < budget + Duration::from_secs(20));
        // The helper was running and kept the file to itself; a process
        // gives up a file only by ending, so it is gone.
        assert!(was_held, "the helper was not seen running");
        assert!(!held(&pdf));
        std::fs::remove_file(&pdf).unwrap();
        assert_eq!(bench.workers.live(), 0);
    }

    #[test]
    fn stopping_the_run_ends_the_helper() {
        let bench = Bench::new();
        let pdf = bench.file("hang.pdf", b"%PDF-1.7");
        let cancel = CancelToken::new();
        let stop = AtomicBool::new(false);
        let (read, was_held, took) = std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                bench.read_as(&pdf, &limits(), MEMORY_BYTES, Some("hang"), Some(&cancel))
            });
            // Only once the helper is seen running.
            let was_held = wait_until_held(&pdf, &stop);
            let stopped = Instant::now();
            cancel.cancel(CancelReason::Interrupt);
            let read = reader.join().unwrap();
            (read, was_held, stopped.elapsed())
        });
        assert!(was_held, "the helper was not seen running");
        assert_eq!(read, Err(PdfError::Stopped));
        // Far below the budget of a minute: nothing waited for the helper.
        assert!(took < Duration::from_secs(10), "{took:?}");
        assert!(!held(&pdf));
        std::fs::remove_file(&pdf).unwrap();
        assert_eq!(bench.workers.live(), 0);
        // A run that is stopped already reads nothing.
        let pdf = bench.file("later.pdf", &samples::latin(&[&["x"]]));
        assert_eq!(
            bench.read_as(&pdf, &limits(), MEMORY_BYTES, None, Some(&cancel)),
            Err(PdfError::Stopped)
        );
    }

    #[test]
    fn what_a_helper_writes_that_is_no_answer_is_refused() {
        let bench = Bench::new();
        assert_eq!(bench.staged("garbage"), Err(PdfError::Damaged));
        assert_eq!(bench.staged("tail"), Err(PdfError::Damaged));
        // More than the text may be long: the helper is ended when it has
        // written that much, not at the end of its budget of a minute.
        let started = Instant::now();
        assert_eq!(bench.staged("flood"), Err(PdfError::Damaged));
        assert!(started.elapsed() < Duration::from_secs(30));
        assert_eq!(bench.workers.live(), 0);
    }

    #[test]
    fn a_helper_that_crashes_is_an_error_and_this_process_reads_on() {
        let bench = Bench::new();
        // A panic outside of what catches panics, an abort, and a stack
        // that runs out: the ways a parser ends its process.
        for test in ["panic", "abort", "overflow"] {
            assert_eq!(bench.staged(test), Err(PdfError::Damaged), "{test}");
        }
        assert_eq!(
            PdfError::Damaged.to_string(),
            "The PDF could not be read: its structure is damaged or not supported."
        );
        let pdf = samples::latin(&[&["after the crash"]]);
        let path = bench.file("after.pdf", &pdf);
        assert_eq!(
            bench.read(&path, &limits()).unwrap().text,
            "--- Page 1 ---\nafter the crash"
        );
        assert_eq!(bench.workers.live(), 0);
    }

    #[test]
    fn the_helper_starts_nothing_and_gets_nothing_of_the_environment() {
        let bench = Bench::new();
        // Neither inside its job, which allows one process, nor outside of
        // it, which the job does not allow.
        let Err(PdfError::Unreadable(said)) = bench.staged("spawn") else {
            panic!("the helper did not say what it could start");
        };
        let (inside, outside) = said.split_once("; ").unwrap();
        assert!(inside.starts_with("inside: refused ("), "{said}");
        assert!(outside.starts_with("outside: refused ("), "{said}");
        // Of the variables of this process it has the one it is given.
        assert!(std::env::vars_os().count() > 1);
        assert_eq!(
            bench.staged("environment"),
            Err(PdfError::Unreadable("environment: SystemRoot".into()))
        );
    }

    #[test]
    fn the_places_count_the_helpers_that_run() {
        let bench = Bench {
            workers: Workers::new(1),
            ..Bench::new()
        };
        let hung = bench.file("hang.pdf", b"%PDF-1.7");
        let other = bench.file("other.pdf", &samples::latin(&[&["x"]]));
        let cancel = CancelToken::new();
        let stop = AtomicBool::new(false);
        let (was_held, live, refused, took, stopped) = std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                bench.read_as(&hung, &limits(), MEMORY_BYTES, Some("hang"), Some(&cancel))
            });
            let was_held = wait_until_held(&hung, &stop);
            let live = bench.workers.live();
            // The one place is taken: no second helper is started, and
            // nothing waits for the first.
            let started = Instant::now();
            let refused = bench.read(&other, &limits());
            let took = started.elapsed();
            cancel.cancel(CancelReason::Interrupt);
            (was_held, live, refused, took, reader.join().unwrap())
        });
        assert!(was_held, "the helper was not seen running");
        assert_eq!(live, 1);
        assert_eq!(refused, Err(PdfError::Busy));
        assert!(took < Duration::from_secs(5), "{took:?}");
        assert_eq!(stopped, Err(PdfError::Stopped));
        // The helper is gone and its place is free.
        assert_eq!(bench.workers.live(), 0);
        assert_eq!(
            bench.read(&other, &limits()).unwrap().text,
            "--- Page 1 ---\nx"
        );
    }

    #[test]
    fn without_the_helper_a_pdf_is_not_read() {
        let bench = Bench::new();
        let pdf = bench.file("a.pdf", &samples::latin(&[&["x"]]));
        // A folder without the helper, and a file that is no program.
        let missing = bench.dir.path().join(HELPER_EXE);
        let launch = Launch {
            exe: &missing,
            memory: MEMORY_BYTES,
            test: None,
        };
        let read = || read_with(&launch, &bench.workers, &pdf, &limits(), None);
        assert_eq!(read(), Err(PdfError::Unreadable(HELPER_MISSING.into())));
        std::fs::write(&missing, b"not a program").unwrap();
        assert_eq!(read(), Err(PdfError::Unreadable(HELPER_MISSING.into())));
        assert_eq!(
            read().unwrap_err().to_string(),
            "The PDF could not be read: the part of Naru that reads PDF files \
             (naru-pdf-text.exe) is missing or could not be started"
        );
        assert_eq!(bench.workers.live(), 0);
        // A helper that is started with something else than its arguments
        // reads nothing.
        let caps = Caps {
            memory: MEMORY_BYTES,
            budget: Duration::from_secs(60),
            max_output: 1024,
        };
        for arguments in [vec![], vec![OsString::from(&pdf)]] {
            assert!(matches!(
                run(&bench.exe, &arguments, &caps, None),
                Ok(End::Exited { code: 2, output, .. }) if output.is_empty()
            ));
        }
    }

    #[test]
    #[ignore = "counts the handles of the whole process: run it alone"]
    fn reading_leaves_no_handle_of_this_process_open() {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let handles = || {
            let mut count = 0u32;
            // SAFETY: the handle of this process; the count is written.
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) }.unwrap();
            count
        };
        let bench = Bench::new();
        let pdf = bench.file("a.pdf", &samples::latin(&[&["x"]]));
        let hung = bench.file("hang.pdf", b"%PDF-1.7");
        let short = PdfLimits {
            budget: Duration::from_millis(200),
            ..limits()
        };
        let missing = bench.dir.path().join("missing").join(HELPER_EXE);
        let every_way = || {
            assert!(bench.read(&pdf, &limits()).is_ok());
            assert_eq!(
                bench.read_as(&hung, &short, MEMORY_BYTES, Some("hang"), None),
                Err(PdfError::TimedOut(short.budget))
            );
            assert_eq!(bench.staged("flood"), Err(PdfError::Damaged));
            assert_eq!(bench.staged("panic"), Err(PdfError::Damaged));
            let launch = Launch {
                exe: &missing,
                memory: MEMORY_BYTES,
                test: None,
            };
            assert!(read_with(&launch, &bench.workers, &pdf, &limits(), None).is_err());
        };
        // Once before counting: what a first call opens for good.
        every_way();
        let before = handles();
        for _ in 0..10 {
            every_way();
        }
        assert_eq!(handles(), before);
    }

    /// No check: prints what reading costs a helper, the time and the most
    /// memory its job counted. `MEMORY_BYTES` was chosen from these. With
    /// `NARU_PDF_MEASURE_EXE` another build of the helper is measured (a
    /// release build: the debug build takes minutes for the large files).
    #[test]
    #[ignore = "prints measurements, checks nothing"]
    fn what_reading_costs_a_helper() {
        let bench = Bench::new();
        let exe = std::env::var_os("NARU_PDF_MEASURE_EXE").map_or(bench.exe.clone(), PathBuf::from);
        let patient = PdfLimits {
            budget: Duration::from_secs(900),
            ..PdfLimits::default()
        };
        let mib = |bytes: usize| bytes as f64 / MIB as f64;
        let measure = |name: &str, pdf: &[u8]| {
            let path = bench.file("measured.pdf", pdf);
            let caps = Caps {
                memory: MEMORY_BYTES,
                budget: patient.budget,
                max_output: max_output(&patient),
            };
            let started = Instant::now();
            let end = run(&exe, &arguments(&path, &patient, None), &caps, None).unwrap();
            let took = started.elapsed();
            match end {
                End::Exited {
                    code,
                    output,
                    peak_memory,
                } => println!(
                    "{name}: file {:.2} MiB, {took:.2?}, peak {:.1} MiB, exit {code:#x}, \
                     answer {:.2} MiB",
                    mib(pdf.len()),
                    mib(peak_memory),
                    mib(output.len())
                ),
                other => println!("{name}: {other:?} after {took:.2?}"),
            }
        };
        let object = |text: &str| text.as_bytes().to_vec();
        let line = "The quick brown fox jumps over the lazy dog, again and again and again.";

        measure("one line", &samples::latin(&[&["x"]]));
        let page = vec![line; 400];
        let pages: Vec<&[&str]> = (0..40).map(|_| page.as_slice()).collect();
        measure("40 pages, 1.1 MiB of text", &samples::latin(&pages));
        let page = vec![line; 30];
        let pages: Vec<&[&str]> = (0..1_000).map(|_| page.as_slice()).collect();
        measure("1,000 pages of 30 lines", &samples::latin(&pages));
        let page = vec![line; 380];
        let pages: Vec<&[&str]> = (0..1_000).map(|_| page.as_slice()).collect();
        measure(
            "1,000 pages, a file at the size limit",
            &samples::latin(&pages),
        );

        // One page of nothing but lines drawn, as a map or a plan has.
        for size in [8 * MIB, 24 * MIB] {
            let drawn = "100.25 200.5 m 300.75 400 l S\n".repeat(size / 30);
            let pdf = samples::pdf(&[
                object("<< /Type /Catalog /Pages 2 0 R >>"),
                object("<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 595 842] >>"),
                object("<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>"),
                samples::stream("", drawn.as_bytes()),
            ]);
            measure("one page of drawing commands", &pdf);
        }

        // A scanned page: A4 at 600 dpi in colour, 104 MiB unpacked.
        let pixels = 4_960 * 7_016 * 3;
        let pdf = samples::pdf(&[
            object("<< /Type /Catalog /Pages 2 0 R >>"),
            object(
                "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 595 842] \
                 /Resources << /XObject << /Im0 5 0 R >> >> >>",
            ),
            object("<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>"),
            samples::stream("", b"q 595 0 0 842 0 0 cm /Im0 Do Q"),
            samples::stream(
                "/Type /XObject /Subtype /Image /Width 4960 /Height 7016 \
                 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode",
                &samples::deflated_zeros(pixels),
            ),
        ]);
        measure("a scanned page of 104 MiB", &pdf);

        // What the limit is for: 4 GiB from a file below the size limit.
        measure(
            "a stream that unpacks to 4 GiB",
            &samples::unpacking_to(4 * 1024 * MIB),
        );
    }
}
