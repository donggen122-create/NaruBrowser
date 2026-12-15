//! The files of the one place where a transcript is rewritten: editing a
//! user message in place (docs/CEF_R9_SESSIONS.md, 1.3).
//!
//! `messages.jsonl` is append-only. This module is the only code that
//! produces another file for it. It works on bytes and rows and knows
//! nothing of sessions or runs: [`super::runtime::Runtime::edit_user_message`]
//! stops the run, holds the session lock and calls these steps in order.

use super::session::SessionRecord;
use super::transcript::{
    ContentPart, LifecycleEvent, Row, StoredRow, UserMessageMetadataRow, UserRow,
};
use crate::ai_workspace::replace_file;
use serde::Serialize;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The folder of a session where what an edit removed is kept, below the
/// session folder.
pub const INTERNAL_DIR: &str = ".internal";
pub const EDITS_DIR: &str = "edits";
/// The newest files of that folder that are kept.
pub const KEEP_EDITS: usize = 20;

/// The places of the rewrite where a test makes it fail. Each is looked at
/// right before the step of its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditStep {
    /// Writing the removed rows to `.internal\edits`.
    Backup,
    /// Writing the new transcript beside the old one.
    NewFile,
    /// Putting the new transcript in the place of the old one.
    Swap,
    /// Writing `session.json`.
    Record,
    /// Reading the session back into memory.
    Rebuild,
    /// Starting the run.
    Start,
}

/// Why a row cannot be edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlanError {
    /// There is no row with this id.
    RowGone,
    /// The row is not a message of the user (a steering message is not one).
    NotUserMessage,
}

/// What an edit of one user row removes and keeps.
#[derive(Debug)]
pub(super) struct Plan {
    /// The id (offset) of the first row of the turn of the message: the
    /// transcript is kept up to here.
    pub cut: u64,
    /// The turns that start at `cut` or later, the one of the message
    /// included.
    pub removed_turns: usize,
    /// The turns before `cut`.
    pub kept_turns: usize,
    /// The row being edited.
    pub user: UserRow,
    /// What was attached to it, from the row right before it.
    pub metadata: Option<UserMessageMetadataRow>,
}

impl Plan {
    /// Whether the message carries something besides its text: a file, a
    /// folder or a selection (a tab alone is not enough to send a message).
    pub fn carries_attachment(&self) -> bool {
        self.metadata.as_ref().is_some_and(|metadata| {
            metadata.attachments.iter().any(|stored| {
                !matches!(stored.known(), Some(super::attachments::Attachment::Tab(_)))
            })
        })
    }
}

/// Step 2: where to cut: the first row of the turn of the message. A
/// transcript that has no turn start or end before the message is cut at
/// its beginning.
pub(super) fn plan(rows: &[StoredRow], target: u64) -> Result<Plan, PlanError> {
    let index = rows
        .binary_search_by_key(&target, |stored| stored.id)
        .map_err(|_| PlanError::RowGone)?;
    let Row::User(user) = &rows[index].row else {
        return Err(PlanError::NotUserMessage);
    };
    if user.is_steer() {
        return Err(PlanError::NotUserMessage);
    }
    let is_start = |stored: &StoredRow| matches!(&stored.row, Row::TurnLifecycle(row) if row.event == LifecycleEvent::Start);
    // The turn of the message begins at the last turn start before it. A
    // turn end comes first when the message was written by an edit: it
    // stands right after the end of the turn before it and its own turn
    // starts after it, so the cut is the row after that end.
    let mut cut = 0;
    for position in (0..index).rev() {
        match &rows[position].row {
            Row::TurnLifecycle(row) if row.event == LifecycleEvent::Start => {
                cut = rows[position].id;
                break;
            }
            Row::TurnLifecycle(row) if row.event == LifecycleEvent::End => {
                cut = rows[position + 1].id;
                break;
            }
            _ => {}
        }
    }
    let first_removed = rows.partition_point(|stored| stored.id < cut);
    let removed_turns = rows[first_removed..]
        .iter()
        .filter(|stored| is_start(stored))
        .count();
    let kept_turns = rows[..first_removed]
        .iter()
        .filter(|stored| is_start(stored))
        .count();
    let metadata = match index.checked_sub(1).map(|before| &rows[before].row) {
        Some(Row::UserMessageMetadata(row)) => Some(row.clone()),
        _ => None,
    };
    Ok(Plan {
        cut,
        removed_turns,
        kept_turns,
        user: user.clone(),
        metadata,
    })
}

/// The row of the message after the edit: the other parts of the content
/// (images) stay, the text is the new one; the id and the time are new.
pub(super) fn edited_row(original: &UserRow, text: &str, timestamp: i64) -> UserRow {
    let mut content = vec![ContentPart::text(text)];
    content.extend(
        original
            .content
            .iter()
            .filter(|part| !matches!(part, ContentPart::Text { .. }))
            .cloned(),
    );
    UserRow {
        timestamp,
        content,
        metadata: None,
    }
}

pub(super) fn push_row(bytes: &mut Vec<u8>, row: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *bytes, row).map_err(io::Error::other)?;
    bytes.push(b'\n');
    Ok(())
}

/// Step 4, the content: what is kept (byte for byte), the attachment row
/// of the message when it had one, and the edited message. Returns the
/// bytes and the id the edited user row gets.
pub(super) fn new_transcript(
    old: &[u8],
    plan: &Plan,
    user: &UserRow,
    metadata_timestamp: i64,
) -> io::Result<(Vec<u8>, u64)> {
    let cut = usize::try_from(plan.cut)
        .ok()
        .filter(|cut| *cut <= old.len())
        .ok_or_else(|| io::Error::other("the cut lies outside the transcript"))?;
    let mut bytes = old[..cut].to_vec();
    if let Some(metadata) = &plan.metadata {
        let again = UserMessageMetadataRow {
            timestamp: metadata_timestamp,
            attachments: metadata.attachments.clone(),
        };
        push_row(&mut bytes, &Row::UserMessageMetadata(again))?;
    }
    let user_id = bytes.len() as u64;
    push_row(&mut bytes, &Row::User(user.clone()))?;
    Ok((bytes, user_id))
}

pub(super) fn short_unique() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_owned()
}

/// Writes a file that is not there yet, whole, and flushes it to the disk.
pub(super) fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all()));
    if written.is_err() {
        let _ = fs::remove_file(path);
    }
    written
}

/// Step 3: the removed rows go to `<session>\.internal\edits\<ms>.jsonl`.
/// The file appears under its name only when it is whole. Returns its path.
pub(super) fn write_backup(session_dir: &Path, removed: &[u8], now_ms: i64) -> io::Result<PathBuf> {
    let folder = session_dir.join(INTERNAL_DIR).join(EDITS_DIR);
    fs::create_dir_all(&folder)?;
    // The name is the time, and later than every name there: the newest
    // file is the one with the greatest name, whatever the clock did.
    let newest = backups(&folder).into_iter().map(|(stamp, _)| stamp).max();
    let stamp = newest.map_or(now_ms.max(0), |newest| now_ms.max(newest + 1));
    let target = folder.join(format!("{stamp}.jsonl"));
    let temporary = folder.join(format!("{stamp}.tmp-{}", short_unique()));
    let mut bytes = removed.to_vec();
    if bytes.last().is_some_and(|byte| *byte != b'\n') {
        bytes.push(b'\n');
    }
    write_new(&temporary, &bytes)?;
    if let Err(error) = fs::rename(&temporary, &target) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(target)
}

/// The files of the folder that hold removed rows, by their name.
fn backups(folder: &Path) -> Vec<(i64, PathBuf)> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let stamp = name.to_str()?.strip_suffix(".jsonl")?.parse::<i64>().ok()?;
            Some((stamp, entry.path()))
        })
        .collect()
}

/// Keeps the newest [`KEEP_EDITS`] files of the folder; a failure is
/// ignored, a file too many does no harm.
pub(super) fn prune_backups(session_dir: &Path) {
    let mut files = backups(&session_dir.join(INTERNAL_DIR).join(EDITS_DIR));
    files.sort_by_key(|file| std::cmp::Reverse(file.0));
    for (_, path) in files.into_iter().skip(KEEP_EDITS) {
        let _ = fs::remove_file(path);
    }
}

/// Step 4, the file: the new transcript is written beside the old one.
/// Returns the path of the new file.
pub(super) fn write_new_transcript(transcript: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let name = transcript
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = transcript.with_file_name(format!("{name}.tmp-{}", short_unique()));
    write_new(&temporary, bytes)?;
    Ok(temporary)
}

/// Step 4, the swap: the new transcript takes the place of the old one in
/// one step, so a reader sees the old file or the new one.
pub(super) fn swap_in(temporary: &Path, transcript: &Path) -> io::Result<()> {
    let swapped = replace_file(temporary, transcript);
    if swapped.is_err() {
        let _ = fs::remove_file(temporary);
    }
    swapped
}

/// Step 5: what `session.json` caches of the transcript, brought in line
/// with the new file. Fields it leaves alone are named in the report of
/// the stage: the prompt, `tool_state`, both queues and the tabs.
pub(super) fn update_record(record: &mut SessionRecord, plan: &Plan) {
    use super::session::SessionStatus;
    // Nothing waits any more, the answer of an old question included, and
    // there is no todo list: the turn it belonged to is gone. The status is
    // the one a stop leaves, so a retry works if the run is not started.
    record.suspension = None;
    record.todos.clear();
    record.resume_attempts = 0;
    record.status = SessionStatus::Interrupted;
    // The rows that were moved here from the old structure are the ones
    // before the cut.
    if let Some(imported) = record.imported.as_mut() {
        if plan.cut < imported.bytes {
            imported.bytes = plan.cut;
            imported.turns = imported.turns.min(plan.kept_turns as u64);
        }
    }
    if record
        .imported
        .as_ref()
        .is_some_and(|imported| imported.bytes == 0)
    {
        record.imported = None;
    }
    record.transcript_revision += 1;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::transcript::UserMetadata;

    #[test]
    fn the_edited_row_keeps_the_images_and_takes_the_new_text_a_new_time_and_no_steering_mark() {
        let image = ContentPart::Image {
            path: "attachments/a.png".into(),
            mime_type: "image/png".into(),
        };
        let original = UserRow {
            timestamp: 5,
            content: vec![ContentPart::text("옛 글"), image.clone()],
            metadata: Some(UserMetadata::default()),
        };
        let edited = edited_row(&original, "새 글", 9);
        assert_eq!(edited.timestamp, 9);
        assert_eq!(edited.content, [ContentPart::text("새 글"), image.clone()]);
        assert_eq!(edited.metadata, None);
        // Without text the row still has its text part, as a message sent
        // for its attachments has.
        let empty = edited_row(&original, "", 9);
        assert_eq!(empty.content, [ContentPart::text(""), image]);
    }

    #[test]
    fn a_transcript_without_a_turn_start_is_cut_at_its_beginning() {
        let rows = vec![StoredRow {
            id: 0,
            row: Row::User(UserRow {
                timestamp: 1,
                content: vec![ContentPart::text("글")],
                metadata: None,
            }),
        }];
        let plan = plan(&rows, 0).unwrap();
        assert_eq!((plan.cut, plan.removed_turns, plan.kept_turns), (0, 0, 0));
        assert_eq!(super::plan(&rows, 1).unwrap_err(), PlanError::RowGone);
    }
}
