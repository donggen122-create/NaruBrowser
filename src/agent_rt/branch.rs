//! The files of branching a session from one of its answers
//! (docs/CEF_R9_SESSIONS.md, 2).
//!
//! The id of a row is its byte offset in `messages.jsonl`, so the new
//! transcript begins with the bytes of the old one up to the end of the
//! chosen row, unchanged, and every id stays what it was. This module works
//! on bytes, rows and folders and knows nothing of runs:
//! [`super::runtime::Runtime::branch_session`] calls these steps in order.

use super::edit::push_row;
use super::session::{
    self, SessionRecord, SessionStatus, TabOwnership, TabSource, ARTIFACTS_DIR, ATTACHMENTS_DIR,
};
use super::transcript::{
    self, LifecycleEvent, ParentSession, Row, SessionBranchRow, TurnArtifactsRow, TurnLifecycleRow,
};
use std::fs::{self, Metadata, OpenOptions};
use std::io;
use std::path::Path;

/// Files and bytes of `attachments\` and `artifacts\` that a branch copies
/// at the most.
pub const MAX_FILES: u64 = 2_000;
pub const MAX_BYTES: u64 = 512 * 1024 * 1024;
/// Folders deep that the copy goes into the two folders.
const MAX_DEPTH: usize = 16;

/// The places of a branch where a test makes it fail. Each is looked at
/// right before the step of its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchStep {
    /// Making the folder under its temporary name.
    Folder,
    /// Copying `attachments\` and `artifacts\`.
    Files,
    /// Writing `messages.jsonl`.
    Transcript,
    /// Writing `session.json`.
    Record,
    /// Giving the folder its name.
    Rename,
    /// Taking the session into the memory of the runtime.
    Register,
}

/// Why a row cannot be branched from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CutError {
    /// There is no row with this id.
    RowGone,
    /// The row is not an answer of the assistant.
    NotAssistant,
}

/// What the transcript of a branch begins with.
#[derive(Debug)]
pub(super) struct Cut {
    /// The bytes of the old transcript up to the end of the chosen row,
    /// the line feed of that row included.
    pub prefix: Vec<u8>,
    /// The time of the chosen row.
    pub chosen_timestamp: i64,
    /// The finished turn's file list, when it belongs to the chosen answer.
    pub artifacts: Option<TurnArtifactsRow>,
    /// The turn that is open at the cut: its id and the id of its run.
    pub open_turn: Option<(String, String)>,
    /// The turns that start in the prefix.
    pub turns: u64,
    /// The latest time of a row of the prefix.
    pub last_stamp: i64,
}

fn row_time(row: &Row) -> i64 {
    match row {
        Row::System(row) => row.timestamp,
        Row::User(row) => row.timestamp,
        Row::UserMessageMetadata(row) => row.timestamp,
        Row::Assistant(row) => row.timestamp,
        Row::ToolResult(row) => row.timestamp,
        Row::SystemMessage(row) => row.timestamp,
        Row::TurnLifecycle(row) => row.timestamp,
        Row::TurnArtifacts(row) => row.timestamp,
        Row::Steering(row) => row.timestamp,
        Row::SessionBranch(row) => row.timestamp,
    }
}

/// Where to cut: right after the chosen row, which must be an answer of the
/// assistant.
pub(super) fn cut(old: &[u8], row_id: u64) -> Result<Cut, CutError> {
    let scanned = transcript::scan(old);
    let index = scanned
        .rows
        .binary_search_by_key(&row_id, |stored| stored.id)
        .map_err(|_| CutError::RowGone)?;
    let Row::Assistant(chosen) = &scanned.rows[index].row else {
        return Err(CutError::NotAssistant);
    };
    let chosen_timestamp = chosen.timestamp;
    let artifacts = scanned.rows[index + 1..]
        .iter()
        .map(|stored| &stored.row)
        .take_while(|row| match row {
            Row::Assistant(_) => false,
            Row::User(row) => row.is_steer(),
            Row::SystemMessage(row) => row.routine_notification.is_none(),
            Row::TurnLifecycle(row) => {
                !matches!(row.event, LifecycleEvent::Start | LifecycleEvent::End)
            }
            _ => true,
        })
        .find_map(|row| match row {
            Row::TurnArtifacts(row)
                if row.answer_row_id == row_id && row.answer_at == chosen_timestamp =>
            {
                Some(row.clone())
            }
            _ => None,
        });
    let start = usize::try_from(row_id).map_err(|_| CutError::RowGone)?;
    let end = old[start..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(old.len(), |offset| start + offset + 1);
    let mut prefix = old[..end].to_vec();
    if prefix.last().is_some_and(|byte| *byte != b'\n') {
        prefix.push(b'\n');
    }
    let mut rows = scanned.rows;
    rows.truncate(index + 1);
    // A turn that did not end before the cut is open at it, whichever of
    // its marks came last.
    let open_turn = rows.iter().rev().find_map(|stored| match &stored.row {
        Row::TurnLifecycle(row) => Some(match row.event {
            LifecycleEvent::End => None,
            _ => Some((row.turn_id.clone(), row.run_id.clone())),
        }),
        _ => None,
    });
    let turns = rows
        .iter()
        .filter(|stored| {
            matches!(&stored.row, Row::TurnLifecycle(row) if row.event == LifecycleEvent::Start)
        })
        .count() as u64;
    let last_stamp = rows
        .iter()
        .map(|stored| row_time(&stored.row))
        .max()
        .unwrap_or(0);
    Ok(Cut {
        prefix,
        chosen_timestamp,
        artifacts,
        open_turn: open_turn.flatten(),
        turns,
        last_stamp,
    })
}

/// The transcript of the new session: the prefix, the end of the turn that
/// was open at the cut, and the row of the branch.
pub(super) fn new_transcript(
    cut: &Cut,
    parent: &ParentSession,
    now_ms: i64,
) -> io::Result<Vec<u8>> {
    let mut bytes = cut.prefix.clone();
    let mut last = cut.last_stamp;
    if let Some(artifacts) = &cut.artifacts {
        last = last.max(artifacts.timestamp);
        push_row(&mut bytes, &Row::TurnArtifacts(artifacts.clone()))?;
    }
    if let Some((turn_id, run_id)) = &cut.open_turn {
        last = last.max(cut.chosen_timestamp);
        push_row(
            &mut bytes,
            &Row::TurnLifecycle(TurnLifecycleRow {
                timestamp: last,
                event: LifecycleEvent::End,
                turn_id: turn_id.clone(),
                run_id: run_id.clone(),
                status: Some(SessionStatus::Idle),
            }),
        )?;
    }
    push_row(
        &mut bytes,
        &Row::SessionBranch(SessionBranchRow {
            timestamp: now_ms.max(last + 1),
            parent_session: parent.clone(),
        }),
    )?;
    Ok(bytes)
}

/// What the new session starts from: the settings of the source that
/// belong to the conversation, and none of what belongs to its run (status,
/// suspension, queue, steering messages, todo list, resume counter).
/// `cwd` is the working folder the new session gets: that of its own
/// project, never the one of the source.
pub(super) fn new_record(
    source: &SessionRecord,
    id: &str,
    cwd: &Path,
    parent: ParentSession,
    cut: &Cut,
    now_ms: i64,
) -> SessionRecord {
    let mut record = source.clone();
    record.id = id.to_owned();
    record.status = SessionStatus::Idle;
    record.cwd = cwd.to_string_lossy().into_owned();
    record.parent_id = None;
    record.fork = None;
    record.side_chat_parent_id = None;
    record.side_chat_system_shared = None;
    record.routine_id = None;
    record.todos = Vec::new();
    record.queued_messages = Vec::new();
    record.steering_messages = Vec::new();
    record.pending_subagent_events.clear();
    record.suspension = None;
    record.pending_execution = None;
    record.resume_attempts = 0;
    record.transcript_revision = 0;
    record.branched_from = Some(parent);
    record.created_at_ms = now_ms;
    record.updated_at_ms = now_ms;
    // The tabs are the user's: the new session borrows them, and its last
    // snapshots are not the ones of the pages as they are now.
    for tab in &mut record.tabs {
        tab.ownership = TabOwnership::Borrowed;
        tab.source = TabSource::Attachment;
        tab.last_snapshot = None;
    }
    // The rows that were moved here from the old structure are the ones
    // before the cut.
    let end = cut.prefix.len() as u64;
    if let Some(imported) = record.imported.as_mut() {
        if end < imported.bytes {
            imported.bytes = end;
            imported.turns = imported.turns.min(cut.turns);
        }
    }
    if record
        .imported
        .as_ref()
        .is_some_and(|imported| imported.bytes == 0)
    {
        record.imported = None;
    }
    record
}

/// What a walk over the files of a session counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub files: u64,
    pub bytes: u64,
}

impl Totals {
    fn over(self) -> bool {
        self.files > MAX_FILES || self.bytes > MAX_BYTES
    }
}

/// Why the files cannot be copied.
#[derive(Debug)]
pub(super) enum FilesError {
    /// More files or bytes than a branch copies; what the walk had counted
    /// when it stopped.
    TooLarge(Totals),
    Io(io::Error),
}

impl From<io::Error> for FilesError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// A link of any kind: a symbolic link, a junction or another reparse
/// point.
pub(super) fn is_link(meta: &Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Opens a regular file without following a link: on Windows the link
/// itself is opened and then refused, so there is no gap to slip through.
pub(super) fn open_regular(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if is_link(&meta) || !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Counts what is below `from`, or copies it into the existing folder `to`.
/// A link, and anything that is not a plain file or folder, is left out and
/// never entered.
fn walk(
    from: &Path,
    to: Option<&Path>,
    depth: usize,
    totals: &mut Totals,
) -> Result<(), FilesError> {
    if depth > MAX_DEPTH {
        return Err(FilesError::TooLarge(*totals));
    }
    let entries = match fs::read_dir(from) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut entries = entries.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let source = entry.path();
        let meta = fs::symlink_metadata(&source)?;
        if is_link(&meta) {
            continue;
        }
        let target = to.map(|to| to.join(entry.file_name()));
        if meta.is_dir() {
            if let Some(target) = &target {
                fs::create_dir(target)?;
            }
            walk(&source, target.as_deref(), depth + 1, totals)?;
        } else if meta.is_file() {
            totals.files += 1;
            totals.bytes = totals.bytes.saturating_add(meta.len());
            if totals.over() {
                return Err(FilesError::TooLarge(*totals));
            }
            if let Some(target) = target {
                let mut file = open_regular(&source)?;
                let mut out = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(target)?;
                // Bounded by what was measured, in case the file grows
                // meanwhile.
                io::copy(&mut io::Read::take(&mut file, meta.len()), &mut out)?;
            }
        }
    }
    Ok(())
}

/// Counts the files a branch of the session would copy; over the limits the
/// error carries what was counted.
pub(super) fn measure(session_dir: &Path) -> Result<Totals, FilesError> {
    let mut totals = Totals::default();
    for name in [ATTACHMENTS_DIR, ARTIFACTS_DIR] {
        walk(&session_dir.join(name), None, 0, &mut totals)?;
    }
    Ok(totals)
}

/// Makes the three folders of a session in `dir`, which exists.
pub(super) fn make_subfolders(dir: &Path) -> io::Result<()> {
    for name in session::SESSION_SUBDIRS {
        fs::create_dir(dir.join(name))?;
    }
    Ok(())
}

/// Copies `attachments\` and `artifacts\` of the source into the folders of
/// the new session, which exist and are empty. `tmp\` and `.internal\` are
/// not copied.
pub(super) fn copy_files(from: &Path, to: &Path) -> Result<Totals, FilesError> {
    let mut totals = Totals::default();
    for name in [ATTACHMENTS_DIR, ARTIFACTS_DIR] {
        walk(&from.join(name), Some(&to.join(name)), 0, &mut totals)?;
    }
    Ok(totals)
}
