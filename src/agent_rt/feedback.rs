//! The private note a user leaves on a finished answer: "도움 됨" or
//! "개선 필요". It is kept for this screen alone.
//!
//! The marks of one session are one small file, `<session>\.internal\feedback.json`
//! (`{"version":1,"rows":{"<row id>":{"mark":"helpful"|"improve","at":<ms>}}}`).
//! `at` is the timestamp of the answer the mark was left on. Nothing here
//! reaches the transcript, the model, a provider, the network or a tool of
//! the agent (`.internal` is outside the folders a tool may name). A branch
//! copies only `attachments\` and `artifacts\`, so it starts without marks,
//! and deleting the session deletes its folder and the file with it.
//!
//! A row id is a byte offset, so after an edit (or a crash, or a prune that
//! failed) new rows may reuse the ids behind the cut. [`prune_from`] drops
//! the marks there, and a mark only counts for a row whose timestamp is the
//! `at` it was stored with, so it can never be taken for the mark of
//! another answer.
//!
//! A file that cannot be read, is damaged, has a version this build does not
//! know or is too big is shown as no marks, but it is never written over: a
//! change reports why it was refused and leaves the file as it is.

use super::edit::{short_unique, swap_in, write_new, INTERNAL_DIR};
use super::transcript::{AssistantContent, Row, StopReason};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const FILE_NAME: &str = "feedback.json";
const TEMP_PREFIX: &str = "feedback.tmp-";
const VERSION: u64 = 1;
/// The file is read and written only up to this size.
const MAX_FILE_BYTES: u64 = 256 * 1024;
/// How many answers of one session may carry a mark.
pub(super) const MAX_MARKS: usize = 2_000;

/// One mark: the word and the timestamp of the answer it was left on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Mark {
    pub word: &'static str,
    pub at: i64,
}

/// The marks by row id.
pub(super) type Marks = BTreeMap<u64, Mark>;

/// Why the marks could not be read or written.
#[derive(Debug)]
pub(super) enum Error {
    Unreadable(io::Error),
    TooLarge,
    Corrupt,
    Unsupported,
    Full,
    Write(io::Error),
}

impl Error {
    pub(super) fn message(&self) -> String {
        match self {
            Self::Unreadable(error) => format!("저장된 평가를 읽지 못했습니다: {error}"),
            Self::TooLarge => "저장된 평가 파일이 너무 커서 평가를 바꿀 수 없습니다.".into(),
            Self::Corrupt => {
                "저장된 평가 파일이 손상되어 평가를 바꿀 수 없습니다. 파일은 그대로 두었습니다.".into()
            }
            Self::Unsupported => {
                "저장된 평가 파일의 버전을 알 수 없어 평가를 바꿀 수 없습니다. 파일은 그대로 두었습니다."
                    .into()
            }
            Self::Full => "이 대화에는 평가를 더 남길 수 없습니다.".into(),
            Self::Write(error) => format!("평가를 저장하지 못했습니다: {error}"),
        }
    }
}

/// What a change did: the mark the answer has now, and whether the change
/// asked for was made (`false`: what the screen had seen was out of date and
/// nothing was changed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Change {
    pub mark: Option<&'static str>,
    pub applied: bool,
}

/// A number that is never the same twice in this process; a session keeps the
/// one of its last change, and a screen reads the marks again when it moves.
pub(super) fn next_revision() -> u64 {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.fetch_add(1, Ordering::Relaxed) + 1
}

/// The one of the two words a screen may send, or `None`.
pub(super) fn parse(word: &str) -> Option<&'static str> {
    match word {
        "helpful" => Some("helpful"),
        "improve" => Some("improve"),
        _ => None,
    }
}

/// A row that can be marked: an answer of the assistant that ended by itself
/// (not a failure, a stop or a cut-off) and holds text and no tool call.
pub(super) fn is_final_answer(row: &Row) -> bool {
    let Row::Assistant(answer) = row else {
        return false;
    };
    answer.stop_reason == StopReason::Stop
        && answer.error_message.is_none()
        && !answer
            .content
            .iter()
            .any(|part| matches!(part, AssistantContent::ToolCall { .. }))
        && answer.content.iter().any(
            |part| matches!(part, AssistantContent::Text { text, .. } if !text.trim().is_empty()),
        )
}

fn file(session_dir: &Path) -> PathBuf {
    session_dir.join(INTERNAL_DIR).join(FILE_NAME)
}

/// The marks of the session. A missing file is no marks; a file that cannot
/// be used says why.
pub(super) fn load(session_dir: &Path) -> Result<Marks, Error> {
    let path = file(session_dir);
    let length = match fs::metadata(&path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Marks::new()),
        Err(error) => return Err(Error::Unreadable(error)),
    };
    if length > MAX_FILE_BYTES {
        return Err(Error::TooLarge);
    }
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Marks::new()),
        Err(error) => return Err(Error::Unreadable(error)),
    };
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(Error::TooLarge);
    }
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&bytes) else {
        return Err(Error::Corrupt);
    };
    match root.get("version").and_then(Value::as_u64) {
        Some(VERSION) => {}
        Some(_) => return Err(Error::Unsupported),
        None => return Err(Error::Corrupt),
    }
    let Some(Value::Object(rows)) = root.get("rows") else {
        return Err(Error::Corrupt);
    };
    if rows.len() > MAX_MARKS {
        return Err(Error::TooLarge);
    }
    let mut marks = Marks::new();
    for (id, entry) in rows {
        let id = id.parse::<u64>().map_err(|_| Error::Corrupt)?;
        let word = entry
            .get("mark")
            .and_then(Value::as_str)
            .and_then(parse)
            .ok_or(Error::Corrupt)?;
        let at = entry
            .get("at")
            .and_then(Value::as_i64)
            .ok_or(Error::Corrupt)?;
        marks.insert(id, Mark { word, at });
    }
    Ok(marks)
}

/// The marks a page of rows shows: whatever [`load`] cannot use is no marks.
pub(super) fn shown(session_dir: &Path) -> Marks {
    load(session_dir).unwrap_or_default()
}

/// Removes what an earlier write left behind when it was cut short.
fn remove_leftovers(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(TEMP_PREFIX) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Writes the marks whole, beside the file and then in its place. No marks
/// remove the file.
fn save(session_dir: &Path, marks: &Marks) -> io::Result<()> {
    let target = file(session_dir);
    if marks.is_empty() {
        return match fs::remove_file(&target) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    let folder = session_dir.join(INTERNAL_DIR);
    fs::create_dir_all(&folder)?;
    remove_leftovers(&folder);
    let rows: Map<String, Value> = marks
        .iter()
        .map(|(id, mark)| (id.to_string(), json!({ "mark": mark.word, "at": mark.at })))
        .collect();
    let bytes = serde_json::to_vec(&json!({ "version": VERSION, "rows": rows }))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "too many marks"));
    }
    let temporary = folder.join(format!("{TEMP_PREFIX}{}", short_unique()));
    write_new(&temporary, &bytes)?;
    swap_in(&temporary, &target)
}

/// Sets, or with `None` takes away, the mark of the answer `row_id` whose
/// timestamp is `at`, if the answer has the mark `seen` now (`None`: none).
/// A mark stored for another timestamp is the mark of an answer that is
/// gone and counts as none. When `seen` is not what the answer has, nothing
/// is changed and the mark it has is answered. A file that cannot be used is
/// never written over.
pub(super) fn change(
    session_dir: &Path,
    row_id: u64,
    at: i64,
    seen: Option<&'static str>,
    mark: Option<&'static str>,
) -> Result<Change, Error> {
    let mut marks = load(session_dir)?;
    let current = marks
        .get(&row_id)
        .filter(|stored| stored.at == at)
        .map(|stored| stored.word);
    if current != seen {
        return Ok(Change {
            mark: current,
            applied: false,
        });
    }
    if current == mark {
        return Ok(Change {
            mark,
            applied: true,
        });
    }
    match mark {
        Some(word) => {
            if !marks.contains_key(&row_id) && marks.len() >= MAX_MARKS {
                return Err(Error::Full);
            }
            marks.insert(row_id, Mark { word, at });
        }
        None => {
            marks.remove(&row_id);
        }
    }
    save(session_dir, &marks).map_err(Error::Write)?;
    Ok(Change {
        mark,
        applied: true,
    })
}

/// Drops the marks of the rows at `cut` and behind it (the rows an edit
/// removed). A failure is ignored, and a file that cannot be used is left as
/// it is: a row only shows a mark of its own timestamp.
pub(super) fn prune_from(session_dir: &Path, cut: u64) {
    let Ok(mut marks) = load(session_dir) else {
        return;
    };
    let before = marks.len();
    marks.retain(|id, _| *id < cut);
    if marks.len() != before {
        let _ = save(session_dir, &marks);
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::TestDir;
    use super::*;

    fn put(dir: &TestDir, text: &[u8]) {
        fs::create_dir_all(dir.path().join(INTERNAL_DIR)).unwrap();
        fs::write(file(dir.path()), text).unwrap();
    }

    fn set(dir: &TestDir, row: u64, at: i64, seen: Option<&'static str>, mark: Option<&'static str>) -> Change {
        change(dir.path(), row, at, seen, mark).unwrap()
    }

    #[test]
    fn marks_are_kept_toggled_and_pruned() {
        let dir = TestDir::new();
        assert!(load(dir.path()).unwrap().is_empty());
        assert!(set(&dir, 10, 1, None, Some("helpful")).applied);
        assert!(set(&dir, 90, 2, None, Some("improve")).applied);
        assert!(set(&dir, 10, 1, Some("helpful"), Some("improve")).applied);
        let marks = load(dir.path()).unwrap();
        assert_eq!(marks.get(&10).map(|m| m.word), Some("improve"));
        assert_eq!(marks.get(&90).map(|m| m.at), Some(2));
        prune_from(dir.path(), 50);
        assert_eq!(load(dir.path()).unwrap().keys().copied().collect::<Vec<_>>(), [10]);
        assert!(set(&dir, 10, 1, Some("improve"), None).applied);
        assert!(!file(dir.path()).exists());
        assert_eq!(set(&dir, 10, 1, None, None).mark, None);
    }

    #[test]
    fn a_change_made_from_an_old_view_changes_nothing() {
        let dir = TestDir::new();
        set(&dir, 10, 1, None, Some("helpful"));
        // Another screen still sees no mark, or the other word.
        let stale = set(&dir, 10, 1, None, Some("improve"));
        assert_eq!(stale, Change { mark: Some("helpful"), applied: false });
        let stale = set(&dir, 10, 1, Some("improve"), None);
        assert_eq!(stale, Change { mark: Some("helpful"), applied: false });
        assert_eq!(load(dir.path()).unwrap().get(&10).map(|m| m.word), Some("helpful"));
        // The row id was reused by another answer: the old mark is none for
        // it, and the screen that saw it is told so.
        let reused = set(&dir, 10, 2, Some("helpful"), None);
        assert_eq!(reused, Change { mark: None, applied: false });
        let fresh = set(&dir, 10, 2, None, Some("improve"));
        assert!(fresh.applied);
        assert_eq!(load(dir.path()).unwrap().get(&10), Some(&Mark { word: "improve", at: 2 }));
    }

    #[test]
    fn a_file_that_cannot_be_used_is_shown_as_no_marks_and_never_written_over() {
        let dir = TestDir::new();
        let cases: [(&str, &str); 5] = [
            ("not json", "corrupt"),
            ("{\"version\":1,\"rows\":{\"7\":{\"mark\":\"great\",\"at\":1}}}", "corrupt"),
            ("{\"version\":1,\"rows\":{\"x\":{\"mark\":\"helpful\",\"at\":1}}}", "corrupt"),
            ("{\"rows\":{}}", "corrupt"),
            ("{\"version\":2,\"rows\":{}}", "unsupported"),
        ];
        for (text, why) in cases {
            put(&dir, text.as_bytes());
            assert!(shown(dir.path()).is_empty(), "{why}");
            let error = change(dir.path(), 7, 1, None, Some("helpful")).unwrap_err();
            assert!(matches!(error, Error::Corrupt | Error::Unsupported), "{why}");
            prune_from(dir.path(), 0);
            assert_eq!(fs::read(file(dir.path())).unwrap(), text.as_bytes(), "{why}");
        }
        // Too big: by size and by count.
        put(&dir, &vec![b' '; MAX_FILE_BYTES as usize + 1]);
        assert!(matches!(load(dir.path()), Err(Error::TooLarge)));
        let rows: Map<String, Value> = (0..=MAX_MARKS as u64)
            .map(|id| (id.to_string(), json!({"mark": "helpful", "at": 1})))
            .collect();
        put(&dir, &serde_json::to_vec(&json!({"version": 1, "rows": rows})).unwrap());
        assert!(matches!(load(dir.path()), Err(Error::TooLarge)));
    }

    #[test]
    fn the_number_of_marks_is_limited_and_leftovers_are_removed() {
        let dir = TestDir::new();
        let rows: Map<String, Value> = (0..MAX_MARKS as u64)
            .map(|id| (id.to_string(), json!({"mark": "helpful", "at": 1})))
            .collect();
        put(&dir, &serde_json::to_vec(&json!({"version": 1, "rows": rows})).unwrap());
        let full = change(dir.path(), 99_999, 1, None, Some("improve"));
        assert!(matches!(full, Err(Error::Full)));
        // An answer that has a mark may still change or lose it.
        assert!(set(&dir, 5, 1, Some("helpful"), Some("improve")).applied);
        let leftover = dir.path().join(INTERNAL_DIR).join(format!("{TEMP_PREFIX}dead"));
        fs::write(&leftover, b"x").unwrap();
        assert!(set(&dir, 5, 1, Some("improve"), None).applied);
        assert!(!leftover.exists());
    }
}
