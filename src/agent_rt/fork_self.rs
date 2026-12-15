//! What "fork_self" carries into a subagent (docs/CEF_R13_SUBAGENTS.md, 2.9).
//! Side chats use the same transcript and attachment snapshot helpers.

use super::attachments::Attachment;
use super::branch::{self, Totals};
use super::edit;
use super::paths::{compare_key, is_within};
use super::permission::is_protected_name;
use super::provider::{ProviderRequest, ToolSpec};
use super::session::{self, ModelRef, SessionRecord, SESSION_SUBDIRS};
use super::tools::{self, routine_update, subagent};
use super::transcript::{self, ContentPart, Loaded, Row, StoredRow, SystemMessageRow, Transcript};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

pub(super) const INSTRUCTIONS_KIND: &str = "subagent_instructions";
pub(super) const INSTRUCTIONS: &str = concat!(
    "An agent in another conversation delegated this piece of work to you. ",
    "That agent reads your final answer, so say what you found, what you did, and what you ",
    "could not finish. You cannot ask or notify the user, or start or wait for subagents. ",
    "Finish within about ten minutes and close the browser tabs you opened before you finish. ",
    "Your tools use your own session folder. Use relative paths such as ./attachments and ./artifacts.",
);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ForkPrompt {
    pub model: ModelRef,
    pub system_shared: String,
    pub system_session: String,
    pub tools: Vec<ToolSpec>,
}

impl ForkPrompt {
    pub fn capture(request: &ProviderRequest) -> Self {
        Self {
            model: request.model.clone(),
            system_shared: request.system_shared.clone(),
            system_session: request.system_session.clone(),
            tools: request.tools.clone(),
        }
    }

    pub fn tool(&self, name: &str) -> Option<&ToolSpec> {
        self.tools.iter().find(|spec| spec.name == name)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ForkState {
    pub prompt: ForkPrompt,
    /// The parent's folder name, relative to the sessions root.
    pub parent_folder: String,
}

impl ForkState {
    pub fn parent_dir(&self, account_root: &Path, parent_id: &str) -> Option<PathBuf> {
        (session::id_of_folder(&self.parent_folder) == Some(parent_id))
            .then(|| session::sessions_root(account_root).join(&self.parent_folder))
    }
}

pub(super) fn tool_refusal(name: &str) -> Option<String> {
    (matches!(
        name,
        tools::ASK_USER_QUESTION
            | tools::REQUEST_ACTION_CONFIRMATION
            | tools::NOTIFICATION
            | tools::NOTIFY_PARENT
            | routine_update::ROUTINE_UPDATE
            | subagent::NAME
            | subagent::WAIT_NAME
            | "workflow"
    ) || name.starts_with("automation_"))
    .then(|| format!("Subagents cannot use {name}."))
}

pub(super) struct HistorySnapshot {
    pub bytes: Vec<u8>,
    pub files: BTreeSet<PathBuf>,
}

impl HistorySnapshot {
    /// Installs the snapshot into an empty child session and rebuilds its
    /// transcript. A failed installation rolls back the copied files.
    pub fn install(
        self,
        source: &Path,
        target: &Path,
        before: &SessionRecord,
        record: &SessionRecord,
    ) -> io::Result<Loaded> {
        let copied = CopiedFiles::from_history(source, target, &self.files)?;
        let path = target.join(transcript::FILE_NAME);
        let loaded = Transcript::from_bytes(&path, &self.bytes);
        let temporary = edit::write_new_transcript(&path, &self.bytes)?;
        if let Err(error) = session::save(target, record) {
            let _ = fs::remove_file(temporary);
            return Err(error);
        }
        if let Err(error) = edit::swap_in(&temporary, &path) {
            session::save(target, before)?;
            return Err(error);
        }
        copied.commit();
        Ok(loaded)
    }
}

/// Build a prefix of model history. The child's runs and steering queue
/// begin with its own first turn.
pub(super) fn history(
    rows: &[StoredRow],
    stamp: i64,
    kind: &str,
    instructions: &str,
) -> io::Result<HistorySnapshot> {
    let mut bytes = Vec::new();
    let mut files = BTreeSet::new();
    for stored in rows {
        let mut row = match &stored.row {
            Row::User(_)
            | Row::UserMessageMetadata(_)
            | Row::Assistant(_)
            | Row::ToolResult(_)
            | Row::SystemMessage(_) => stored.row.clone(),
            _ => continue,
        };
        match &mut row {
            Row::User(row) => record_images(&row.content, &mut files),
            Row::ToolResult(row) => record_images(&row.content, &mut files),
            Row::UserMessageMetadata(row) => row.attachments.retain(|attachment| {
                let Some(Attachment::File(file)) = attachment.known() else {
                    return true;
                };
                let Some(path) = session_relative(&file.path) else {
                    return false;
                };
                files.insert(path);
                true
            }),
            _ => {}
        }
        edit::push_row(&mut bytes, &row)?;
    }
    edit::push_row(
        &mut bytes,
        &Row::SystemMessage(SystemMessageRow {
            timestamp: stamp,
            kind: kind.into(),
            content: instructions.into(),
            routine_notification: None,
            subagent_done: None,
        }),
    )?;
    Ok(HistorySnapshot { bytes, files })
}

fn record_images(parts: &[ContentPart], files: &mut BTreeSet<PathBuf>) {
    files.extend(parts.iter().filter_map(|part| match part {
        ContentPart::Image { path, .. } => session_relative(path),
        ContentPart::Text { .. } => None,
    }));
}

fn session_relative(path: &str) -> Option<PathBuf> {
    if path.contains([':', '\0']) {
        return None;
    }
    let mut names = Vec::new();
    for part in Path::new(path).components() {
        match part {
            Component::Normal(name)
                if name.to_str().is_some_and(|name| {
                    !is_protected_name(name) && (!cfg!(windows) || !name.ends_with(['.', ' ']))
                }) =>
            {
                names.push(name);
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    let root = names.first()?.to_str()?;
    let known = SESSION_SUBDIRS.iter().any(|name| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(root)
        } else {
            *name == root
        }
    });
    (known && names.len() >= 2).then(|| names.into_iter().collect())
}

/// A failed seed removes only the files and directories it created.
#[derive(Default)]
pub(super) struct CopiedFiles {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    committed: bool,
}

impl CopiedFiles {
    pub fn from_history(
        source: &Path,
        target: &Path,
        files: &BTreeSet<PathBuf>,
    ) -> io::Result<Self> {
        let mut copied = Self::default();
        let mut totals = Totals::default();
        let mut targets = BTreeSet::new();
        let source = fs::canonicalize(source)?;
        let target = fs::canonicalize(target)?;
        for relative in files {
            if !targets.insert(compare_key(relative)) {
                continue;
            }
            let Some(path) = regular_path(&source, relative)? else {
                continue;
            };
            let mut input = branch::open_regular(&path)?;
            let size = input.metadata()?.len();
            totals.files += 1;
            totals.bytes = totals.bytes.saturating_add(size);
            if totals.files > branch::MAX_FILES || totals.bytes > branch::MAX_BYTES {
                return Err(io::Error::other(
                    "The history attachments exceed the copy limits.",
                ));
            }
            let mut output_path = target.clone();
            let mut names = relative.components().peekable();
            while let Some(name) = names.next() {
                output_path.push(name.as_os_str());
                if names.peek().is_none() {
                    break;
                }
                match fs::symlink_metadata(&output_path) {
                    Ok(meta) if meta.is_dir() && !branch::is_link(&meta) => {}
                    Ok(_) => {
                        return Err(io::Error::other(
                            "The history attachment folder is invalid.",
                        ))
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        fs::create_dir(&output_path)?;
                        copied.dirs.push(output_path.clone());
                    }
                    Err(error) => return Err(error),
                }
            }
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&output_path)?;
            copied.files.push(output_path);
            if io::copy(&mut (&mut input).take(size), &mut output)? != size {
                return Err(io::Error::other(
                    "A history attachment changed while it was copied.",
                ));
            }
            output.sync_all()?;
        }
        Ok(copied)
    }

    pub fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for CopiedFiles {
    fn drop(&mut self) {
        if !self.committed {
            for file in self.files.iter().rev() {
                let _ = fs::remove_file(file);
            }
            for dir in self.dirs.iter().rev() {
                let _ = fs::remove_dir(dir);
            }
        }
    }
}

/// Do not follow links in any component or copy a protected file under
/// another spelling. A missing image remains missing in the new history.
fn regular_path(root: &Path, relative: &Path) -> io::Result<Option<PathBuf>> {
    let mut path = root.to_owned();
    let mut names = relative.components().peekable();
    while let Some(name) = names.next() {
        path.push(name.as_os_str());
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let correct_type = if names.peek().is_some() {
            metadata.is_dir()
        } else {
            metadata.is_file()
        };
        if !correct_type || branch::is_link(&metadata) {
            return Ok(None);
        }
    }
    let real = fs::canonicalize(path)?;
    let allowed = is_within(&real, root)
        && real.strip_prefix(root).is_ok_and(|rest| {
            rest.components()
                .all(|name| !is_protected_name(&name.as_os_str().to_string_lossy()))
        });
    Ok(allowed.then_some(real))
}

#[cfg(all(test, windows))]
#[path = "tests_fork_self.rs"]
mod tests;
