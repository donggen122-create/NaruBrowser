//! The read-only listing of `artifacts/` of one session for the "대화 파일"
//! panel of the conversation page (`ai_session_artifacts`). Only a person
//! uses it, from the screen: no tool of the model reaches it, and what it
//! lists is never put into the context of a run. The same panel renames
//! or moves a file or folder ([`rename`], [`move_entry`]) and adds a file the
//! user chose ([`add`]). These changes stay in the session's artifact folder.
//! It also moves a file into the private, reversible trash of the session
//! and back ([`trash`]).
//!
//! A path is `artifacts` or `artifacts/<folder>/...`, written with `/`. Every
//! part of it is walked from the real session folder without following
//! anything: a link, a junction or any other reparse point, a special file,
//! `..`, a drive, a UNC or verbatim prefix, an alternate data stream (`:`) and
//! a name Windows would quietly change (a trailing dot or space) are refused.
//! `artifacts/tab-previews` is neither listed nor opened, and `tmp`,
//! `attachments` and the files of the session state are out of reach.
//!
//! One folder is read at a time (nothing is walked recursively); at most
//! [`MAX_SCANNED`] of its entries are looked at and at most [`MAX_ENTRIES`]
//! are answered, with `more` set when the entries looked at hold more than the
//! answer (the next page is asked with [`After`]) and `scan_capped` set when the
//! folder holds more entries than are looked at. A missing `artifacts`
//! folder is an empty one. Answers carry names, a kind and a file size, never
//! a path of the disk.
#![cfg_attr(not(windows), allow(dead_code))]
use std::{
    collections::BTreeMap,
    fs::{self, Metadata},
    io,
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

use serde_json::{json, Value};

use crate::agent_rt::paths;

pub mod trash;

/// The folder of the session the panel shows.
pub const ROOT: &str = "artifacts";
/// The pictures of tabs the runtime keeps for itself (docs/CEF_R5B_OUTPUTS.md, 1).
const HIDDEN: &str = "tab-previews";
/// The staging file of a write in progress (`browser::session_files`).
const SCRATCH_PREFIX: &str = ".naru-fs-";
/// The most entries one answer lists.
pub const MAX_ENTRIES: usize = 200;
#[cfg(windows)]
const MAX_SESSION_FILE_BYTES: u64 = crate::shell_core::MAX_SESSION_FILE_BYTES;
#[cfg(not(windows))]
const MAX_SESSION_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// The most entries of one folder that are looked at.
pub const MAX_SCANNED: usize = 2000;
const MAX_PATH_CHARS: usize = 1024;
const MAX_NAME_BYTES: usize = 255;

/// Why a folder is not listed. The screen shows one sentence for all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused;

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT: junctions, mount points, cloud placeholders, links.
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn same_name(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// A name of a folder below `artifacts` that may be opened.
fn plain_part(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && part.len() <= MAX_NAME_BYTES
        && !part.ends_with(['.', ' '])
        && !part
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
}

/// The folder names below `artifacts` that `path` leads through.
fn parts(path: &str) -> Result<Vec<&str>, Refused> {
    if path.is_empty()
        || path.chars().count() > MAX_PATH_CHARS
        || path.contains(['\\', ':', '\0'])
        || path.starts_with('/')
    {
        return Err(Refused);
    }
    // No prefix, root, `.` or `..` may hide in what the platform makes of it.
    if !Path::new(path)
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(Refused);
    }
    let mut split = path.split('/');
    if split.next() != Some(ROOT) {
        return Err(Refused);
    }
    let rest: Vec<&str> = split.collect();
    if !rest.iter().all(|part| plain_part(part)) {
        return Err(Refused);
    }
    if rest.first().is_some_and(|first| same_name(first, HIDDEN)) {
        return Err(Refused);
    }
    Ok(rest)
}

/// Where the walk down `artifacts/<below>` ended.
enum Walked {
    /// The session has not made `artifacts` yet (and `below` is empty).
    MissingRoot { sessions: PathBuf, session: PathBuf },
    Folder {
        sessions: PathBuf,
        folder: PathBuf,
    },
}

/// The real folder of all sessions and the folder of this session in it,
/// both checked to be real, unlinked folders.
fn session_root(session_dir: &Path) -> Result<(PathBuf, PathBuf), Refused> {
    let sessions = session_dir.parent().ok_or(Refused)?;
    for directory in [sessions, session_dir] {
        let meta = fs::symlink_metadata(directory).map_err(|_| Refused)?;
        if !meta.is_dir() || is_link(&meta) {
            return Err(Refused);
        }
    }
    let sessions = fs::canonicalize(sessions).map_err(|_| Refused)?;
    let root = sessions.join(session_dir.file_name().ok_or(Refused)?);
    Ok((sessions, root))
}

/// The folder `artifacts/<below>` a file is written into: a missing
/// `artifacts` is made first (while the session folder is held), a missing
/// folder below it never is. Answers the real folder of all sessions and it.
fn folder_for_write(session_dir: &Path, below: &[&str]) -> Result<(PathBuf, PathBuf), AddRefused> {
    let walked = match walk(session_dir, below).map_err(|_| AddRefused::Folder)? {
        Walked::MissingRoot { sessions, session } => {
            let _held = crate::agent_rt::browser::hold_session_directories(&sessions, &session)
                .map_err(|_| AddRefused::Folder)?;
            match fs::create_dir(session.join(ROOT)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err(AddRefused::Failed),
            }
            walk(session_dir, below).map_err(|_| AddRefused::Folder)?
        }
        walked => walked,
    };
    match walked {
        Walked::Folder { sessions, folder } => Ok((sessions, folder)),
        Walked::MissingRoot { .. } => Err(AddRefused::Folder),
    }
}

/// Walks the real session folder down to `artifacts/<below>` without
/// following anything; every part must be a real folder.
fn walk(session_dir: &Path, below: &[&str]) -> Result<Walked, Refused> {
    let (sessions, root) = session_root(session_dir)?;
    let mut folder = root.join(ROOT);
    match fs::symlink_metadata(&folder) {
        Ok(meta) if meta.is_dir() && !is_link(&meta) => {}
        // The session has not made the folder yet: there is nothing in it.
        Err(error) if error.kind() == io::ErrorKind::NotFound && below.is_empty() => {
            return Ok(Walked::MissingRoot { sessions, session: root });
        }
        _ => return Err(Refused),
    }
    for part in below {
        folder.push(part);
        let meta = fs::symlink_metadata(&folder).map_err(|_| Refused)?;
        if !meta.is_dir() || is_link(&meta) {
            return Err(Refused);
        }
    }
    // A short name (`LONGNA~1`) or anything else the walk did not see as it is.
    let real = fs::canonicalize(&folder).map_err(|_| Refused)?;
    if paths::compare_key(&real) != paths::compare_key(&folder) {
        return Err(Refused);
    }
    Ok(Walked::Folder { sessions, folder })
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
}

type FileSnapshot = BTreeMap<String, FileStamp>;

fn snapshot_top_level(session_dir: &Path) -> Option<FileSnapshot> {
    let Walked::Folder { sessions, folder } = walk(session_dir, &[]).ok()? else {
        return Some(BTreeMap::new());
    };
    let _held = crate::agent_rt::browser::hold_session_directories(&sessions, &folder).ok()?;
    let mut files = BTreeMap::new();
    for (index, entry) in fs::read_dir(&folder).ok()?.enumerate() {
        // An incomplete listing cannot tell whether a file was absent.
        if index >= MAX_SCANNED {
            return None;
        }
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| safe_file_name(name)) else {
            continue;
        };
        // DirEntry::metadata does not follow file symlinks.
        let metadata = entry.metadata().ok()?;
        if metadata.is_file() && !is_link(&metadata) {
            files.insert(
                format!("{ROOT}/{name}"),
                FileStamp {
                    len: metadata.len(),
                    modified: metadata.modified().ok()?,
                    created: metadata.created().ok(),
                },
            );
        }
    }
    Some(files)
}

/// Metadata observed in the active parts of one conversation turn.
#[derive(Default)]
pub(crate) struct TurnInventory {
    before: Option<FileSnapshot>,
    changes: BTreeMap<String, bool>,
}

impl TurnInventory {
    pub(crate) fn start(session_dir: &Path) -> Self {
        Self {
            before: snapshot_top_level(session_dir),
            ..Self::default()
        }
    }

    pub(crate) fn pause(&mut self, session_dir: &Path) {
        self.advance(snapshot_top_level(session_dir));
    }

    pub(crate) fn resume(&mut self, session_dir: &Path) {
        let after = snapshot_top_level(session_dir);
        self.changes.retain(|path, _| {
            self.before
                .as_ref()
                .zip(after.as_ref())
                .is_some_and(|(before, after)| before.get(path) == after.get(path))
        });
        self.before = after;
    }

    /// Closes the current turn and uses the same snapshot to start the next.
    pub(crate) fn close(&mut self, session_dir: &Path) -> BTreeMap<String, bool> {
        self.advance(snapshot_top_level(session_dir));
        std::mem::take(&mut self.changes)
    }

    fn advance(&mut self, after: Option<FileSnapshot>) {
        if let Some((before, after)) = self.before.as_ref().zip(after.as_ref()) {
            self.changes.retain(|path, _| after.contains_key(path));
            for (path, stamp) in after {
                match before.get(path) {
                    None => {
                        self.changes.insert(path.clone(), true);
                    }
                    Some(old) if old != stamp => {
                        self.changes.entry(path.clone()).or_insert(false);
                    }
                    Some(_) => {}
                }
            }
        } else {
            self.changes.clear();
        }
        self.before = after;
    }
}

/// Lists one folder of `artifacts` of the session whose folder is
/// `session_dir`: `{path, entries: [{name, kind: "folder"|"file", size?}], more, scan_capped}`.
/// Folders come first, then files, each by name.
pub fn list(session_dir: &Path, path: &str) -> Result<Value, Refused> {
    list_after(session_dir, path, None)
}

/// The last entry of a page the screen already has: the next page holds the
/// entries that come after it in the listing order (folders first, then
/// files, each by name, byte for byte). The entry need not exist any more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct After {
    folder: bool,
    name: String,
}

impl After {
    /// `kind` is `folder` or `file`; `name` a plain name the panel could list.
    pub fn parse(kind: &str, name: &str) -> Option<Self> {
        let folder = match kind {
            "folder" => true,
            "file" => false,
            _ => return None,
        };
        (plain_part(name) && !name.contains(['/', '\\', ':'])).then(|| Self {
            folder,
            name: name.to_owned(),
        })
    }

    /// The place in the listing order: folders (0) before files (1).
    fn key(&self) -> (u8, &str) {
        (u8::from(!self.folder), &self.name)
    }
}

/// [`list`], or with `after` the next page: `{path, entries, more, scan_capped}`.
/// `more` is true only when the entries looked at hold more than the answer;
/// `scan_capped` is true when the folder has more than [`MAX_SCANNED`] entries,
/// so the ones never looked at cannot be reached from the panel (the listing
/// is then not complete, whatever `more` says).
pub fn list_after(session_dir: &Path, path: &str, after: Option<&After>) -> Result<Value, Refused> {
    let below = parts(path)?;
    let (sessions, folder) = match walk(session_dir, &below)? {
        Walked::MissingRoot { .. } => {
            return Ok(json!({"path": ROOT, "entries": [], "more": false, "scan_capped": false}))
        }
        Walked::Folder { sessions, folder } => (sessions, folder),
    };
    // Keep the directory chain open throughout enumeration on Windows.
    let _held = crate::agent_rt::browser::hold_session_directories(&sessions, &folder)
        .map_err(|_| Refused)?;
    let at_root = below.is_empty();
    let mut folders = Vec::new();
    let mut files = Vec::new();
    let mut scan_capped = false;
    let after_key = after.map(After::key);
    for (index, entry) in fs::read_dir(&folder).map_err(|_| Refused)?.enumerate() {
        if index >= MAX_SCANNED {
            scan_capped = true;
            break;
        }
        let Ok(entry) = entry else { continue };
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if is_link(&meta)
            || !plain_part(&name)
            || name.to_ascii_lowercase().starts_with(SCRATCH_PREFIX)
            || (at_root && same_name(&name, HIDDEN))
        {
            continue;
        }
        let rank = if meta.is_dir() {
            0u8
        } else if meta.is_file() {
            1u8
        } else {
            continue;
        };
        // Only what comes after the last entry the screen has is kept.
        if after_key.is_some_and(|key| (rank, name.as_str()) <= key) {
            continue;
        }
        if rank == 0 {
            folders.push(name);
        } else {
            files.push((name, meta.len()));
        }
    }
    // Names of one folder are unique, so this order is total and the same
    // for every request, whatever order the system lists them in.
    folders.sort();
    files.sort();
    let mut entries: Vec<Value> = folders
        .into_iter()
        .map(|name| json!({"name": name, "kind": "folder"}))
        .chain(
            files
                .into_iter()
                .map(|(name, size)| json!({"name": name, "kind": "file", "size": size})),
        )
        .collect();
    let more = entries.len() > MAX_ENTRIES;
    entries.truncate(MAX_ENTRIES);
    let shown = std::iter::once(ROOT)
        .chain(below.iter().copied())
        .collect::<Vec<_>>()
        .join("/");
    Ok(json!({"path": shown, "entries": entries, "more": more, "scan_capped": scan_capped}))
}

/// The kind shown in the panel. Legacy rename requests target files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EntryKind {
    #[default]
    File,
    Folder,
}

/// Why an artifact was not renamed. The screen shows one sentence for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenameRefused {
    /// The entry is missing, unsafe or of a different kind.
    Entry,
    /// The new name is not a plain, safe name.
    Name,
    /// The rename would put a reachable path beyond the file panel's limit.
    TooLong,
    /// The new name is the old one.
    Unchanged,
    /// A file or folder of that name is in the folder already.
    Exists,
    /// The system refused the move.
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MoveRefused {
    Entry,
    Destination,
    SameFolder,
    InsideSource,
    TooLong,
    Exists,
    Failed,
}

/// Windows device names, which name no file even with an extension.
fn reserved_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"].iter().any(|prefix| {
            upper.strip_prefix(prefix).is_some_and(|rest| {
                let mut one = rest.chars();
                matches!(
                    (one.next(), one.next()),
                    (Some('1'..='9' | '¹' | '²' | '³'), None)
                )
            })
        })
}

/// A name a file of `artifacts` may have, as the panel lists it.
pub(crate) fn safe_file_name(name: &str) -> bool {
    plain_part(name)
        && !name.contains(['/', '\\', ':'])
        && name.trim() == name
        && !name.to_ascii_lowercase().starts_with(SCRATCH_PREFIX)
        && !same_name(name, HIDDEN)
        && !reserved_device(name)
}

/// Resolves an artifact using the same session root and directory walk as the file panel.
pub(crate) fn live_file(session_dir: &Path, path: &str) -> Option<PathBuf> {
    live_file_and_directories(session_dir, path).map(|(file, _held)| file)
}

fn live_file_and_directories(
    session_dir: &Path,
    path: &str,
) -> Option<(PathBuf, crate::agent_rt::browser::HeldSessionDirectories)> {
    let below = parts(path).ok()?;
    let (name, folders) = below.split_last()?;
    if !safe_file_name(name) || !safe_parent_parts(folders) {
        return None;
    }
    let Walked::Folder { sessions, folder } = walk(session_dir, folders).ok()? else {
        return None;
    };
    let held = crate::agent_rt::browser::hold_session_directories(&sessions, &folder).ok()?;
    let file = folder.join(name);
    let meta = fs::symlink_metadata(&file).ok()?;
    if !meta.is_file() || is_link(&meta) {
        return None;
    }
    let real = fs::canonicalize(&file).ok()?;
    (paths::compare_key(&real) == paths::compare_key(&file)).then_some((real, held))
}

/// Keeps an artifact and its directories from being replaced on Windows while
/// the app chooser holds their path. The file handle allows ordinary reads and writes.
pub(crate) fn with_live_file<T>(
    session_dir: &Path,
    path: &str,
    use_file: impl FnOnce(&Path) -> T,
) -> Option<T> {
    let (file, _directories) = live_file_and_directories(session_dir, path)?;
    #[cfg(windows)]
    let _file = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        let handle = fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .open(&file)
            .ok()?;
        let meta = handle.metadata().ok()?;
        if !meta.is_file() || is_link(&meta) {
            return None;
        }
        handle
    };
    Some(use_file(&file))
}

/// Renames one plain artifact of the expected kind in its own parent.
/// Answers its new session-relative `{path, name}`.
pub(crate) fn rename(
    session_dir: &Path,
    path: &str,
    new_name: &str,
    kind: EntryKind,
) -> Result<Value, RenameRefused> {
    let below = parts(path).map_err(|_| RenameRefused::Entry)?;
    let (old_name, folders) = below.split_last().ok_or(RenameRefused::Entry)?;
    if !safe_file_name(old_name) {
        return Err(RenameRefused::Entry);
    }
    if !safe_file_name(new_name) {
        return Err(RenameRefused::Name);
    }
    let old_path_chars = path.chars().count();
    let extra_chars = new_name.chars().count().saturating_sub(old_name.chars().count());
    if kind == EntryKind::Folder && old_path_chars + extra_chars > MAX_PATH_CHARS {
        return Err(RenameRefused::TooLong);
    }
    if *old_name == new_name {
        return Err(RenameRefused::Unchanged);
    }
    let Walked::Folder { sessions, folder } =
        walk(session_dir, folders).map_err(|_| RenameRefused::Entry)?
    else {
        return Err(RenameRefused::Entry);
    };
    // The parent chain stays open on Windows from validation to the move.
    let _held = crate::agent_rt::browser::hold_session_directories(&sessions, &folder)
        .map_err(|_| RenameRefused::Entry)?;
    let source = folder.join(old_name);
    if !matches_entry(&source, kind) {
        return Err(RenameRefused::Entry);
    }
    let target = folder.join(new_name);
    if !same_name(old_name, new_name) && fs::symlink_metadata(&target).is_ok() {
        return Err(RenameRefused::Exists);
    }
    if kind == EntryKind::Folder && extra_chars > 0
        && !descendants_fit(&sessions, &source, old_path_chars, extra_chars)
            .map_err(|_| RenameRefused::Failed)?
    {
        return Err(RenameRefused::TooLong);
    }
    let moved = match kind {
        EntryKind::File => crate::ai_workspace::move_new(&source, &target),
        EntryKind::Folder => move_without_replacement(&source, &target),
    };
    moved.map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists
            || (!same_name(old_name, new_name) && fs::symlink_metadata(&target).is_ok())
        {
            RenameRefused::Exists
        } else {
            RenameRefused::Failed
        }
    })?;
    let shown = std::iter::once(ROOT)
        .chain(folders.iter().copied())
        .chain(std::iter::once(new_name))
        .collect::<Vec<_>>()
        .join("/");
    Ok(json!({"path": shown, "name": new_name}))
}

/// Moves one artifact with its name intact to an existing artifacts folder.
pub(crate) fn move_entry(
    session_dir: &Path,
    path: &str,
    destination: &str,
    kind: EntryKind,
) -> Result<Value, MoveRefused> {
    let source_parts = parts(path).map_err(|_| MoveRefused::Entry)?;
    let (name, parents) = source_parts.split_last().ok_or(MoveRefused::Entry)?;
    if !safe_file_name(name) || !safe_parent_parts(parents) {
        return Err(MoveRefused::Entry);
    }
    let destination_parts = parts(destination).map_err(|_| MoveRefused::Destination)?;
    if !safe_parent_parts(&destination_parts) {
        return Err(MoveRefused::Destination);
    }
    let Walked::Folder { sessions, folder: source_parent } =
        walk(session_dir, parents).map_err(|_| MoveRefused::Entry)?
    else {
        return Err(MoveRefused::Entry);
    };
    let _source_chain = crate::agent_rt::browser::hold_session_directories(&sessions, &source_parent)
        .map_err(|_| MoveRefused::Entry)?;
    let source = source_parent.join(name);
    let Walked::Folder { folder: target_parent, .. } =
        walk(session_dir, &destination_parts).map_err(|_| MoveRefused::Destination)?
    else {
        return Err(MoveRefused::Destination);
    };
    let destination_key = PathBuf::from(paths::compare_key(&target_parent));
    if destination_key.as_path() == Path::new(&paths::compare_key(&source_parent)) {
        return Err(MoveRefused::SameFolder);
    }
    if kind == EntryKind::Folder && destination_key.starts_with(paths::compare_key(&source)) {
        return Err(MoveRefused::InsideSource);
    }
    let _target_chain = crate::agent_rt::browser::hold_session_directories(&sessions, &target_parent)
        .map_err(|_| MoveRefused::Destination)?;
    if !matches_entry(&source, kind) {
        return Err(MoveRefused::Entry);
    }
    let target = target_parent.join(name);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(MoveRefused::Exists);
    }
    let shown = format!("{destination}/{name}");
    let old_path_chars = path.chars().count();
    let new_path_chars = shown.chars().count();
    if new_path_chars > MAX_PATH_CHARS {
        return Err(MoveRefused::TooLong);
    }
    if kind == EntryKind::Folder && new_path_chars > old_path_chars {
        if !descendants_fit(&sessions, &source, old_path_chars, new_path_chars - old_path_chars)
            .map_err(|_| MoveRefused::Failed)?
        {
            return Err(MoveRefused::TooLong);
        }
        if !matches_entry(&source, kind) {
            return Err(MoveRefused::Entry);
        }
    }
    move_without_replacement(&source, &target).map_err(|error| {
        if is_move_collision(&error, &target) {
            MoveRefused::Exists
        } else {
            MoveRefused::Failed
        }
    })?;
    Ok(json!({"path": shown, "name": name}))
}

fn safe_parent_parts(parts: &[&str]) -> bool {
    parts.iter().all(|name| {
        name.trim() == *name
            && !reserved_device(name)
            && !name.to_ascii_lowercase().starts_with(SCRATCH_PREFIX)
    })
}

fn matches_entry(path: &Path, kind: EntryKind) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else { return false };
    let kind_matches = match kind {
        EntryKind::File => meta.is_file(),
        EntryKind::Folder => meta.is_dir(),
    };
    kind_matches
        && !is_link(&meta)
        && fs::canonicalize(path).is_ok_and(|real| paths::compare_key(&real) == paths::compare_key(path))
}

fn is_move_collision(error: &io::Error, target: &Path) -> bool {
    error.kind() == io::ErrorKind::AlreadyExists || fs::symlink_metadata(target).is_ok()
}

/// A longer path must leave each currently reachable descendant
/// within the panel's path limit. Links and entries the panel does not list
/// do not need to be traversed.
fn descendants_fit(
    sessions: &Path,
    folder: &Path,
    path_chars: usize,
    extra_chars: usize,
) -> Result<bool, io::Error> {
    let mut pending = vec![(folder.to_path_buf(), path_chars)];
    while let Some((folder, path_chars)) = pending.pop() {
        let _held = crate::agent_rt::browser::hold_session_directories(sessions, &folder)
            .map_err(io::Error::other)?;
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !plain_part(name)
                || name.contains(['\\', ':'])
                || name.to_ascii_lowercase().starts_with(SCRATCH_PREFIX)
            {
                continue;
            }
            let child_chars = path_chars + 1 + name.chars().count();
            if child_chars > MAX_PATH_CHARS {
                continue;
            }
            let meta = entry.metadata()?;
            if is_link(&meta) || !(meta.is_dir() || meta.is_file()) {
                continue;
            }
            if child_chars + extra_chars > MAX_PATH_CHARS {
                return Ok(false);
            }
            if meta.is_dir() {
                pending.push((entry.path(), child_chars));
            }
        }
    }
    Ok(true)
}

#[cfg(windows)]
use crate::ai_workspace::move_new as move_without_replacement;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn move_without_replacement(source: &Path, target: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    let source = CString::new(source.as_os_str().as_bytes())?;
    let target = CString::new(target.as_os_str().as_bytes())?;
    // Keep the collision check and move in one filesystem operation.
    #[cfg(target_os = "linux")]
    let result = {
        unsafe extern "C" {
            fn renameat2(
                old_dir: i32, old_path: *const std::ffi::c_char,
                new_dir: i32, new_path: *const std::ffi::c_char, flags: u32,
            ) -> i32;
        }
        const AT_FDCWD: i32 = -100;
        const RENAME_NOREPLACE: u32 = 1;
        // Both paths are NUL-terminated and live through the call.
        unsafe { renameat2(AT_FDCWD, source.as_ptr(), AT_FDCWD, target.as_ptr(), RENAME_NOREPLACE) }
    };
    #[cfg(target_os = "macos")]
    let result = {
        unsafe extern "C" {
            fn renamex_np(
                old_path: *const std::ffi::c_char, new_path: *const std::ffi::c_char, flags: u32,
            ) -> i32;
        }
        const RENAME_EXCL: u32 = 4;
        // Both paths are NUL-terminated and live through the call.
        unsafe { renamex_np(source.as_ptr(), target.as_ptr(), RENAME_EXCL) }
    };
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn move_without_replacement(_source: &Path, _target: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// The largest file the legacy shell command adds. It travels base64-encoded
/// inside one command (at most `shell_core::MAX_COMMAND_BYTES`, 2 MiB).
/// The encoded form ([`MAX_ADD_ENCODED`]) and the rest of the command must fit.
pub const MAX_ADD_BYTES: usize = 1024 * 1024;
/// The longest base64 text of a file of [`MAX_ADD_BYTES`].
pub const MAX_ADD_ENCODED: usize = MAX_ADD_BYTES.div_ceil(3) * 4;
/// The staging file of an add in progress: a scratch name, so neither the
/// panel nor a tool of the model sees it.
const ADD_SCRATCH_PREFIX: &str = ".naru-fs-add-";

/// Why a file was not added. The screen shows one sentence for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddRefused {
    /// The folder is not one the panel lists (outside, hidden, a file, gone).
    Folder,
    /// The name is not a plain, safe file name.
    Name,
    /// The path of the new file is too long for the panel to open.
    TooLong,
    /// The file exceeds the upload's size limit.
    TooLarge,
    /// The content is not base64.
    Data,
    /// A file or folder of that name is in the folder already.
    Exists,
    /// The system refused the write or the move; nothing was left behind.
    Failed,
}

/// Puts a file the user chose, `data_base64`, as `name` into the folder
/// `path` (`artifacts` or a folder below it) of the session whose folder is
/// `session_dir`. A missing `artifacts` is made first. The content is
/// written to a scratch file of the same folder, flushed, and then given the
/// name only when nothing has it (one system call, which fails rather than
/// replace): there is never a half file under the name and never a file
/// replaced, even when another writer races. Answers `{path, name, size}`.
pub fn add(
    session_dir: &Path,
    path: &str,
    name: &str,
    data_base64: &str,
) -> Result<Value, AddRefused> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    let below = add_destination(path, name)?;
    if data_base64.len() > MAX_ADD_ENCODED {
        return Err(AddRefused::TooLarge);
    }
    let bytes = STANDARD.decode(data_base64).map_err(|_| AddRefused::Data)?;
    if bytes.len() > MAX_ADD_BYTES {
        return Err(AddRefused::TooLarge);
    }
    write_added_file(session_dir, path, &below, name, &bytes)
}

/// Adds a file received as bytes, using the same size limit as a download.
pub(crate) fn add_bytes(
    session_dir: &Path,
    path: &str,
    name: &str,
    bytes: &[u8],
) -> Result<Value, AddRefused> {
    let below = add_destination(path, name)?;
    if bytes.len() as u64 > MAX_SESSION_FILE_BYTES {
        return Err(AddRefused::TooLarge);
    }
    write_added_file(session_dir, path, &below, name, bytes)
}

fn add_destination<'a>(path: &'a str, name: &str) -> Result<Vec<&'a str>, AddRefused> {
    let below = parts(path).map_err(|_| AddRefused::Folder)?;
    if !safe_file_name(name) {
        return Err(AddRefused::Name);
    }
    Ok(below)
}

fn write_added_file(
    session_dir: &Path,
    path: &str,
    below: &[&str],
    name: &str,
    bytes: &[u8],
) -> Result<Value, AddRefused> {
    use std::io::Write;

    if path.chars().count() + 1 + name.chars().count() > MAX_PATH_CHARS {
        return Err(AddRefused::TooLong);
    }
    let (sessions, folder) = folder_for_write(session_dir, below)?;
    // The chain stays open (Windows) from the look at the name to the move.
    let _held = crate::agent_rt::browser::hold_session_directories(&sessions, &folder)
        .map_err(|_| AddRefused::Folder)?;
    let target = folder.join(name);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(AddRefused::Exists);
    }
    let staged = folder.join(format!(
        "{ADD_SCRATCH_PREFIX}{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staged)
        .map_err(|_| AddRefused::Failed)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if written.is_err() {
        let _ = fs::remove_file(&staged);
        return Err(AddRefused::Failed);
    }
    #[cfg(windows)]
    let published = crate::ai_workspace::move_new(&staged, &target);
    #[cfg(not(windows))]
    let published = fs::hard_link(&staged, &target);
    // A successful Windows move consumes the staging name.
    if !cfg!(windows) || published.is_err() {
        let _ = fs::remove_file(&staged);
    }
    if let Err(error) = published {
        return Err(
            if error.kind() == io::ErrorKind::AlreadyExists || fs::symlink_metadata(&target).is_ok()
            {
                AddRefused::Exists
            } else {
                AddRefused::Failed
            },
        );
    }
    Ok(json!({"path": format!("{path}/{name}"), "name": name, "size": bytes.len()}))
}

/// Why a folder was not made. The screen shows one sentence for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderRefused {
    /// The parent is not a folder the panel lists (outside, hidden, a file, gone).
    Folder,
    /// The name is not a plain, safe file name (one folder, no path in it).
    Name,
    /// The path of the new folder would be longer than a path the panel opens.
    TooLong,
    /// A file or folder of that name is in the folder already.
    Exists,
    /// The system refused; nothing was left behind.
    Failed,
}

/// Makes the one empty folder `name` directly in `path` (`artifacts` or a
/// folder below it) of the session whose folder is `session_dir`. The name
/// follows the rules of a file name; a missing `artifacts` is made first, a
/// missing parent never is, and nothing is replaced (`create_dir` fails when
/// the name is taken). Answers `{path, name}` of the new folder.
pub fn create_folder(session_dir: &Path, path: &str, name: &str) -> Result<Value, FolderRefused> {
    let below = parts(path).map_err(|_| FolderRefused::Folder)?;
    if !safe_file_name(name) {
        return Err(FolderRefused::Name);
    }
    // The new folder must itself be a path `parts` accepts.
    if path.chars().count() + 1 + name.chars().count() > MAX_PATH_CHARS {
        return Err(FolderRefused::TooLong);
    }
    let (sessions, folder) = folder_for_write(session_dir, &below).map_err(|refused| {
        if refused == AddRefused::Folder {
            FolderRefused::Folder
        } else {
            FolderRefused::Failed
        }
    })?;
    let _held = crate::agent_rt::browser::hold_session_directories(&sessions, &folder)
        .map_err(|_| FolderRefused::Folder)?;
    let target = folder.join(name);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(FolderRefused::Exists);
    }
    fs::create_dir(&target).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            FolderRefused::Exists
        } else {
            FolderRefused::Failed
        }
    })?;
    let shown = std::iter::once(ROOT)
        .chain(below.iter().copied())
        .chain(std::iter::once(name))
        .collect::<Vec<_>>()
        .join("/");
    Ok(json!({"path": shown, "name": name}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;

    fn session() -> TestDir {
        let dir = TestDir::new();
        for name in ["artifacts", "tmp", "attachments"] {
            fs::create_dir(dir.path().join(name)).unwrap();
        }
        fs::write(dir.path().join("session.json"), "{}").unwrap();
        dir
    }

    /// `kind:name` of every entry, in the order of the answer.
    fn names(listing: &Value) -> Vec<String> {
        listing["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                format!(
                    "{}:{}",
                    entry["kind"].as_str().unwrap(),
                    entry["name"].as_str().unwrap()
                )
            })
            .collect()
    }

    #[test]
    fn a_folder_lists_its_own_entries_folders_first_without_tab_previews_or_scratch() {
        let dir = session();
        let art = dir.path().join("artifacts");
        fs::create_dir_all(art.join("tab-previews")).unwrap();
        fs::create_dir_all(art.join("pics/deep")).unwrap();
        fs::write(art.join("pics/deep/far.txt"), "x").unwrap();
        fs::write(art.join("b.txt"), "hello").unwrap();
        fs::write(art.join(".naru-fs-123"), "half").unwrap();
        let root = list(dir.path(), "artifacts").unwrap();
        assert_eq!(root["path"], "artifacts");
        assert_eq!(root["more"], false);
        assert_eq!(names(&root), ["folder:pics", "file:b.txt"]);
        assert_eq!(root["entries"][1]["size"], 5);
        assert!(root["entries"][0].get("size").is_none());
        // One level only: the file two folders down is not in the answer.
        let pics = list(dir.path(), "artifacts/pics").unwrap();
        assert_eq!(pics["path"], "artifacts/pics");
        assert_eq!(names(&pics), ["folder:deep"]);
        // No absolute path leaks into the answer.
        let text = root.to_string() + &pics.to_string();
        assert!(!text.contains(&*dir.path().to_string_lossy()));
    }

    #[test]
    fn paths_outside_of_artifacts_or_in_a_disguise_are_refused() {
        let dir = session();
        let art = dir.path().join("artifacts");
        fs::create_dir_all(art.join("tab-previews")).unwrap();
        fs::create_dir_all(art.join("pics")).unwrap();
        fs::write(art.join("a.txt"), "a").unwrap();
        for path in [
            "",
            "tmp",
            "attachments",
            "session.json",
            "artifacts/",
            "/artifacts",
            "./artifacts",
            "artifacts/../tmp",
            "artifacts/./pics",
            "artifacts//pics",
            "artifacts\\pics",
            "artifacts/pics.",
            "artifacts/pics ",
            "artifacts/tab-previews",
            "artifacts/TAB-PREVIEWS",
            "artifacts/a.txt",
            "artifacts/missing",
            "artifacts/pics:stream",
            "C:/Windows",
            "C:artifacts",
            "//server/share/artifacts",
            "\\\\?\\C:\\artifacts",
        ] {
            assert_eq!(list(dir.path(), path), Err(Refused), "{path:?}");
        }
    }

    #[test]
    fn a_missing_root_is_empty_and_a_large_folder_is_capped() {
        let dir = TestDir::new();
        assert_eq!(
            list(dir.path(), "artifacts").unwrap(),
            json!({"path": "artifacts", "entries": [], "more": false, "scan_capped": false})
        );
        assert_eq!(list(dir.path(), "artifacts/pics"), Err(Refused));
        let art = dir.path().join("artifacts");
        fs::create_dir(&art).unwrap();
        for index in 0..MAX_ENTRIES + 5 {
            fs::write(art.join(format!("f{index:04}.txt")), "").unwrap();
        }
        let listing = list(dir.path(), "artifacts").unwrap();
        assert_eq!(listing["entries"].as_array().unwrap().len(), MAX_ENTRIES);
        assert_eq!(listing["more"], true);
        assert_eq!(listing["entries"][0]["name"], "f0000.txt");
    }

    #[test]
    fn more_pages_continue_after_the_last_entry_without_gaps_or_repeats() {
        let dir = session();
        let art = dir.path().join("artifacts");
        fs::create_dir_all(art.join("tab-previews")).unwrap();
        for index in 0..3 {
            fs::create_dir(art.join(format!("d{index}"))).unwrap();
        }
        for index in 0..MAX_ENTRIES + 7 {
            fs::write(art.join(format!("f{index:04}.txt")), "").unwrap();
        }
        let first = list(dir.path(), "artifacts").unwrap();
        assert_eq!(first["more"], true);
        assert_eq!(first["scan_capped"], false);
        let mut seen = names(&first);
        assert_eq!(seen.len(), MAX_ENTRIES);
        let last = first["entries"].as_array().unwrap().last().unwrap().clone();
        let after = After::parse(last["kind"].as_str().unwrap(), last["name"].as_str().unwrap()).unwrap();
        let second = list_after(dir.path(), "artifacts", Some(&after)).unwrap();
        assert_eq!(second["more"], false);
        seen.extend(names(&second));
        let expected: Vec<String> = (0..3)
            .map(|index| format!("folder:d{index}"))
            .chain((0..MAX_ENTRIES + 7).map(|index| format!("file:f{index:04}.txt")))
            .collect();
        assert_eq!(seen, expected);
        // A cursor that is gone, or past everything, still answers in order and ends.
        let gone = After::parse("file", "f0000a.txt").unwrap();
        assert_eq!(names(&list_after(dir.path(), "artifacts", Some(&gone)).unwrap())[0], "file:f0001.txt");
        let end = After::parse("file", "zzz").unwrap();
        let none = list_after(dir.path(), "artifacts", Some(&end)).unwrap();
        assert!(names(&none).is_empty() && none["more"] == false);
        // A folder cursor never skips the files; a bad cursor is no cursor.
        let folder_cursor = After::parse("folder", "d1").unwrap();
        assert_eq!(names(&list_after(dir.path(), "artifacts", Some(&folder_cursor)).unwrap())[0], "folder:d2");
        assert!(After::parse("dir", "a").is_none());
        for bad in ["", "..", "a/b", "a\\b", "a:b", "a."] {
            assert!(After::parse("file", bad).is_none(), "{bad:?}");
        }
        // Hidden and unsafe folders stay refused with a cursor.
        assert_eq!(list_after(dir.path(), "artifacts/tab-previews", Some(&after)), Err(Refused));
        assert_eq!(list_after(dir.path(), "tmp", Some(&after)), Err(Refused));
    }

    #[test]
    fn a_folder_beyond_the_scan_cap_says_so_instead_of_claiming_all() {
        let dir = session();
        let art = dir.path().join("artifacts");
        for index in 0..MAX_SCANNED + 3 {
            fs::write(art.join(format!("g{index:05}.txt")), "").unwrap();
        }
        let first = list(dir.path(), "artifacts").unwrap();
        assert_eq!(first["scan_capped"], true);
        assert_eq!(first["more"], true);
        // Paging through what was looked at ends with `more` false but the cap still told.
        let mut after = {
            let last = first["entries"].as_array().unwrap().last().unwrap();
            After::parse("file", last["name"].as_str().unwrap()).unwrap()
        };
        let mut total = MAX_ENTRIES;
        loop {
            let page = list_after(dir.path(), "artifacts", Some(&after)).unwrap();
            assert_eq!(page["scan_capped"], true);
            total += page["entries"].as_array().unwrap().len();
            if page["more"] == false {
                break;
            }
            let last = page["entries"].as_array().unwrap().last().unwrap();
            after = After::parse("file", last["name"].as_str().unwrap()).unwrap();
        }
        assert!(total <= MAX_SCANNED, "{total}");
    }

    #[test]
    fn a_file_is_renamed_in_its_folder_and_never_over_another() {
        let dir = session();
        let art = dir.path().join("artifacts");
        fs::create_dir_all(art.join("pics/inner")).unwrap();
        fs::write(art.join("pics/a.txt"), "a").unwrap();
        fs::write(art.join("pics/b.txt"), "b").unwrap();
        let done = rename(dir.path(), "artifacts/pics/a.txt", "보고서 2.txt", EntryKind::File).unwrap();
        assert_eq!(done, json!({"path": "artifacts/pics/보고서 2.txt", "name": "보고서 2.txt"}));
        assert_eq!(fs::read_to_string(art.join("pics/보고서 2.txt")).unwrap(), "a");
        assert!(!art.join("pics/a.txt").exists());
        // A file or a folder with the name stops it; both stay as they are.
        for taken in ["b.txt", "inner"] {
            assert_eq!(
                rename(dir.path(), "artifacts/pics/보고서 2.txt", taken, EntryKind::File),
                Err(RenameRefused::Exists),
                "{taken}"
            );
        }
        assert_eq!(fs::read_to_string(art.join("pics/b.txt")).unwrap(), "b");
        assert_eq!(fs::read_to_string(art.join("pics/보고서 2.txt")).unwrap(), "a");
        assert_eq!(
            rename(dir.path(), "artifacts/pics/b.txt", "b.txt", EntryKind::File),
            Err(RenameRefused::Unchanged)
        );
        assert_eq!(
            rename(dir.path(), "artifacts/pics/gone.txt", "x.txt", EntryKind::File),
            Err(RenameRefused::Entry)
        );
    }

    #[test]
    fn only_a_plain_listed_file_gets_a_plain_name() {
        let dir = session();
        let art = dir.path().join("artifacts");
        fs::create_dir_all(art.join("tab-previews")).unwrap();
        fs::create_dir_all(art.join("pics")).unwrap();
        fs::write(art.join("a.txt"), "a").unwrap();
        fs::write(art.join("tab-previews/t.png"), "t").unwrap();
        fs::write(art.join(".naru-fs-1"), "half").unwrap();
        for bad in [
            "", ".", "..", "x/y.txt", "x\\y.txt", "../y.txt", "C:y.txt", "s:ads", "y.", "y ", " y",
            "con", "NUL.txt", "com1.log", "Lpt9", "y?.txt", "y*", ".naru-fs-9", "tab-previews",
        ] {
            assert_eq!(rename(dir.path(), "artifacts/a.txt", bad, EntryKind::File), Err(RenameRefused::Name), "{bad:?}");
        }
        // A folder, a hidden or staging file, a path out of reach: not the file of the panel.
        for source in [
            "artifacts/pics",
            "artifacts/tab-previews/t.png",
            "artifacts/.naru-fs-1",
            "artifacts",
            "artifacts/../session.json",
            "tmp/a.txt",
            "artifacts/pics/../a.txt",
        ] {
            assert_eq!(rename(dir.path(), source, "ok.txt", EntryKind::File), Err(RenameRefused::Entry), "{source:?}");
        }
        assert!(art.join("a.txt").exists() && art.join("pics").is_dir());
    }

    #[test]
    fn folder_rename_moves_the_subtree_and_refuses_other_kinds_and_paths() {
        let dir = session();
        let parent = dir.path().join("artifacts/project");
        fs::create_dir_all(parent.join("old/nested")).unwrap();
        fs::write(parent.join("old/nested/keep.txt"), "keep").unwrap();
        fs::create_dir(parent.join("taken")).unwrap();
        fs::write(parent.join("file"), "file").unwrap();
        fs::create_dir(dir.path().join("artifacts/tab-previews")).unwrap();
        fs::create_dir(dir.path().join("artifacts/.naru-fs-staged")).unwrap();
        let old = "artifacts/project/old";
        let rename_folder = |path, name| rename(dir.path(), path, name, EntryKind::Folder);
        for path in [
            "artifacts", "artifacts/project/file", "artifacts/tab-previews",
            "artifacts/.naru-fs-staged", "artifacts/../tmp", "tmp",
        ] {
            assert_eq!(rename_folder(path, "new"), Err(RenameRefused::Entry), "{path}");
        }
        assert_eq!(rename_folder(old, "old"), Err(RenameRefused::Unchanged));
        assert_eq!(rename_folder(old, "../new"), Err(RenameRefused::Name));
        for name in ["taken", "file"] {
            assert_eq!(rename_folder(old, name), Err(RenameRefused::Exists));
        }
        // Exercise the actual filesystem collision guard without the preliminary lookup.
        assert!(move_without_replacement(&parent.join("old"), &parent.join("taken")).is_err());
        assert_eq!(fs::read_to_string(parent.join("file")).unwrap(), "file");
        assert!(on_disk(&parent.join("taken")).is_empty());
        assert_eq!(rename_folder(old, "새 이름").unwrap(), json!({"path": "artifacts/project/새 이름", "name": "새 이름"}));
        assert!(!parent.join("old").exists());
        assert_eq!(fs::read_to_string(parent.join("새 이름/nested/keep.txt")).unwrap(), "keep");
        assert_eq!(names(&list(dir.path(), "artifacts/project/새 이름/nested").unwrap()), ["file:keep.txt"]);
    }

    #[test]
    fn folder_rename_keeps_deep_children_reachable() {
        let dir = session();
        let suffix = vec!["x".repeat(240); 4].join("/");
        let deepest = format!("artifacts/old/{suffix}");
        let leaf = "x".repeat(MAX_PATH_CHARS - deepest.len() - 1);
        fs::create_dir_all(dir.path().join(&deepest)).unwrap();
        fs::write(dir.path().join(&deepest).join(&leaf), "keep").unwrap();

        assert_eq!(
            rename(dir.path(), "artifacts/old", "longer", EntryKind::Folder),
            Err(RenameRefused::TooLong)
        );
        assert!(dir.path().join(&deepest).join(&leaf).is_file());
        assert!(!dir.path().join("artifacts/longer").exists());
        rename(dir.path(), "artifacts/old", "new", EntryKind::Folder).unwrap();
        assert!(dir.path().join(format!("artifacts/new/{suffix}/{leaf}")).is_file());
    }

    #[test]
    fn artifact_move_keeps_names_and_contents_across_existing_folders() {
        let dir = session();
        let root = dir.path().join(ROOT);
        fs::create_dir_all(root.join("source/자료/nested")).unwrap();
        fs::create_dir_all(root.join("target/deep")).unwrap();
        fs::write(root.join("source/read.txt"), "file").unwrap();
        fs::write(root.join("source/자료/nested/keep.txt"), "folder").unwrap();

        let moved = move_entry(dir.path(), "artifacts/source/read.txt", "artifacts/target/deep", EntryKind::File).unwrap();
        assert_eq!(moved, json!({"path": "artifacts/target/deep/read.txt", "name": "read.txt"}));
        assert!(!root.join("source/read.txt").exists());
        assert_eq!(fs::read_to_string(root.join("target/deep/read.txt")).unwrap(), "file");

        let moved = move_entry(dir.path(), "artifacts/source/자료", "artifacts", EntryKind::Folder).unwrap();
        assert_eq!(moved, json!({"path": "artifacts/자료", "name": "자료"}));
        assert!(!root.join("source/자료").exists());
        assert_eq!(fs::read_to_string(root.join("자료/nested/keep.txt")).unwrap(), "folder");
    }

    #[test]
    fn artifact_move_refuses_invalid_sources_destinations_and_collisions() {
        let dir = session();
        let root = dir.path().join(ROOT);
        fs::create_dir_all(root.join("source/photos/child")).unwrap();
        fs::create_dir_all(root.join("target/a.txt")).unwrap();
        fs::create_dir_all(root.join("tab-previews")).unwrap();
        fs::create_dir_all(root.join(".naru-fs-staging/child")).unwrap();
        fs::write(root.join("source/a.txt"), "original").unwrap();
        fs::write(root.join("target/photos"), "destination").unwrap();
        let attempt = |path, destination, kind| move_entry(dir.path(), path, destination, kind);

        for source in ["artifacts", "tmp", "artifacts/../tmp", "artifacts/.naru-fs-staging/child"] {
            assert_eq!(attempt(source, "artifacts/target", EntryKind::Folder), Err(MoveRefused::Entry));
        }
        for destination in ["artifacts/missing", "artifacts/target/photos", "artifacts/tab-previews", "artifacts/.naru-fs-staging", "tmp", "artifacts/../tmp"] {
            assert_eq!(
                attempt("artifacts/source/a.txt", destination, EntryKind::File),
                Err(MoveRefused::Destination),
                "{destination}"
            );
        }
        assert_eq!(attempt("artifacts/source/a.txt", "artifacts/target", EntryKind::Folder), Err(MoveRefused::Entry));
        assert_eq!(attempt("artifacts/source/photos", "artifacts/target", EntryKind::File), Err(MoveRefused::Entry));
        assert_eq!(attempt("artifacts/source/a.txt", "artifacts/source", EntryKind::File), Err(MoveRefused::SameFolder));
        for destination in ["artifacts/source/photos", "artifacts/source/photos/child"] {
            assert_eq!(attempt("artifacts/source/photos", destination, EntryKind::Folder), Err(MoveRefused::InsideSource));
        }
        #[cfg(windows)]
        assert_eq!(attempt("artifacts/source/photos", "artifacts/SOURCE/Photos/child", EntryKind::Folder), Err(MoveRefused::InsideSource));

        assert_eq!(attempt("artifacts/source/a.txt", "artifacts/target", EntryKind::File), Err(MoveRefused::Exists));
        assert_eq!(attempt("artifacts/source/photos", "artifacts/target", EntryKind::Folder), Err(MoveRefused::Exists));
        assert_eq!(fs::read_to_string(root.join("source/a.txt")).unwrap(), "original");
        assert_eq!(fs::read_to_string(root.join("target/photos")).unwrap(), "destination");
        assert!(root.join("source/photos/child").is_dir());
        assert!(root.join("target/a.txt").is_dir());
        assert!(!root.join("missing").exists());
    }

    #[test]
    fn artifact_move_refuses_to_make_reachable_paths_too_long() {
        let dir = session();
        let root = dir.path();
        let suffix = vec!["x".repeat(240); 4].join("/");
        let folder = format!("artifacts/tree/{suffix}");
        let leaf = "x".repeat(MAX_PATH_CHARS - folder.len() - 1);
        fs::create_dir_all(root.join(&folder)).unwrap();
        fs::write(root.join(&folder).join(&leaf), "keep").unwrap();
        fs::create_dir(root.join("artifacts/target")).unwrap();
        assert_eq!(
            move_entry(root, "artifacts/tree", "artifacts/target", EntryKind::Folder),
            Err(MoveRefused::TooLong)
        );
        fs::write(root.join("artifacts/long-name.txt"), "file").unwrap();
        assert_eq!(
            move_entry(root, "artifacts/long-name.txt", &format!("{folder}/{}", "y".repeat(48)), EntryKind::File),
            Err(MoveRefused::Destination)
        );
        let near_limit = format!("{folder}/{}", "y".repeat(MAX_PATH_CHARS - folder.len() - 1));
        fs::create_dir(root.join(&near_limit)).unwrap();
        assert_eq!(
            move_entry(root, "artifacts/long-name.txt", &near_limit, EntryKind::File),
            Err(MoveRefused::TooLong)
        );
        assert!(root.join(&folder).join(&leaf).is_file());
        assert!(root.join("artifacts/long-name.txt").is_file());
        assert!(!root.join("artifacts/target/tree").exists());
    }

    #[cfg(unix)]
    #[test]
    fn folder_rename_refuses_a_symbolic_link_and_a_linked_parent() {
        use std::os::unix::fs::symlink;

        let dir = session();
        let outside = TestDir::new();
        fs::create_dir(outside.path().join("child")).unwrap();
        let link = dir.path().join("artifacts/out");
        symlink(outside.path(), &link).unwrap();
        for path in ["artifacts/out", "artifacts/out/child"] {
            assert_eq!(rename(dir.path(), path, "new", EntryKind::Folder), Err(RenameRefused::Entry));
        }
        fs::create_dir(dir.path().join("artifacts/local")).unwrap();
        assert_eq!(move_entry(dir.path(), "artifacts/local", "artifacts/out", EntryKind::Folder), Err(MoveRefused::Destination));
        assert_eq!(move_entry(dir.path(), "artifacts/out", "artifacts/local", EntryKind::Folder), Err(MoveRefused::Entry));
        assert!(fs::symlink_metadata(link).unwrap().is_symlink());
        assert_eq!(on_disk(outside.path()), ["child"]);
    }

    fn b64(bytes: &[u8]) -> String {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        STANDARD.encode(bytes)
    }

    /// Every name in `folder`, scratch files included.
    fn on_disk(folder: &Path) -> Vec<String> {
        let mut all: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        all.sort();
        all
    }

    #[test]
    fn add_writes_binary_empty_and_korean_names_into_the_shown_folder() {
        let dir = session();
        let art = dir.path().join("artifacts");
        fs::create_dir_all(art.join("pics")).unwrap();
        let binary: Vec<u8> = (0..=255u8).chain([0, 0xff, 0x0d, 0x0a]).collect();
        let done = add(dir.path(), "artifacts/pics", "보고서 #1.bin", &b64(&binary)).unwrap();
        assert_eq!(
            done,
            json!({"path": "artifacts/pics/보고서 #1.bin", "name": "보고서 #1.bin", "size": binary.len()})
        );
        assert_eq!(fs::read(art.join("pics/보고서 #1.bin")).unwrap(), binary);
        let empty = add(dir.path(), "artifacts", "빈 파일.txt", "").unwrap();
        assert_eq!(empty["size"], 0);
        assert_eq!(fs::read(art.join("빈 파일.txt")).unwrap(), b"");
        // No scratch file is left, and the panel lists the new files.
        assert_eq!(on_disk(&art.join("pics")), ["보고서 #1.bin"]);
        assert_eq!(names(&list(dir.path(), "artifacts").unwrap()), ["folder:pics", "file:빈 파일.txt"]);
    }

    #[test]
    fn add_makes_a_missing_root_but_never_a_missing_folder_below_it() {
        let dir = TestDir::new();
        fs::write(dir.path().join("session.json"), "{}").unwrap();
        assert_eq!(add(dir.path(), "artifacts/new", "a.txt", "YQ=="), Err(AddRefused::Folder));
        assert!(!dir.path().join("artifacts").exists());
        add(dir.path(), "artifacts", "a.txt", "YQ==").unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("artifacts/a.txt")).unwrap(), "a");
        assert_eq!(add(dir.path(), "artifacts/missing", "b.txt", "YQ=="), Err(AddRefused::Folder));
        assert!(!dir.path().join("artifacts/missing").exists());
    }

    #[test]
    fn add_never_replaces_and_leaves_nothing_after_a_refusal() {
        let dir = session();
        let art = dir.path().join("artifacts");
        fs::create_dir_all(art.join("inner")).unwrap();
        fs::write(art.join("a.txt"), "old").unwrap();
        // A file or folder of the name, in any case of the letters on Windows.
        let taken: &[&str] = if cfg!(windows) { &["a.txt", "A.TXT", "inner"] } else { &["a.txt", "inner"] };
        for name in taken {
            assert_eq!(add(dir.path(), "artifacts", name, "bmV3"), Err(AddRefused::Exists), "{name}");
        }
        assert_eq!(fs::read_to_string(art.join("a.txt")).unwrap(), "old");
        assert!(art.join("inner").is_dir());
        // Too large, before and after decoding; not base64.
        let over = b64(&vec![7u8; MAX_ADD_BYTES + 1]);
        assert_eq!(add(dir.path(), "artifacts", "big.bin", &over), Err(AddRefused::TooLarge));
        assert_eq!(
            add(dir.path(), "artifacts", "big.bin", &"A".repeat(MAX_ADD_ENCODED + 4)),
            Err(AddRefused::TooLarge)
        );
        assert_eq!(add(dir.path(), "artifacts", "bad.bin", "%%%"), Err(AddRefused::Data));
        // The largest file goes in whole.
        let most = vec![9u8; MAX_ADD_BYTES];
        assert_eq!(b64(&most).len(), MAX_ADD_ENCODED);
        add(dir.path(), "artifacts", "most.bin", &b64(&most)).unwrap();
        assert_eq!(fs::read(art.join("most.bin")).unwrap().len(), MAX_ADD_BYTES);
        assert_eq!(on_disk(&art), ["a.txt", "inner", "most.bin"]);
    }

    #[test]
    fn add_keeps_combined_paths_within_the_file_panel_limit() {
        let dir = session();
        let folder = format!("artifacts/{}", vec!["a".repeat(240); 4].join("/"));
        let on_disk_folder = dir.path().join(&folder);
        fs::create_dir_all(&on_disk_folder).unwrap();
        let name = "b".repeat(MAX_PATH_CHARS - folder.len() - 1);
        let long_name = format!("{name}b");
        assert_eq!(add_bytes(dir.path(), &folder, &long_name, b"data"), Err(AddRefused::TooLong));
        assert_eq!(add(dir.path(), &folder, &long_name, "YQ=="), Err(AddRefused::TooLong));
        assert!(on_disk(&on_disk_folder).is_empty());

        let added = add_bytes(dir.path(), &folder, &name, b"data").unwrap();
        let path = added["path"].as_str().unwrap();
        assert_eq!(path.len(), MAX_PATH_CHARS);
        let file = live_file(dir.path(), path).expect("the saved path opens in the file panel");
        assert_eq!(fs::read(file).unwrap(), b"data");
    }

    #[test]
    fn add_refuses_internal_names_and_folders_out_of_reach() {
        let dir = session();
        let art = dir.path().join("artifacts");
        fs::create_dir_all(art.join("tab-previews")).unwrap();
        fs::write(art.join("a.txt"), "a").unwrap();
        for bad in [
            "", ".", "..", "x/y.txt", "x\\y.txt", "C:y.txt", "s:ads", "y.", "y ", " y", "con",
            "NUL.txt", "y?.txt", ".naru-fs-9", ".naru-fs-add-1.tmp", "tab-previews",
        ] {
            assert_eq!(add(dir.path(), "artifacts", bad, "YQ=="), Err(AddRefused::Name), "{bad:?}");
        }
        for folder in [
            "",
            "tmp",
            "attachments",
            "artifacts/",
            "artifacts/tab-previews",
            "artifacts/a.txt",
            "artifacts/../tmp",
            "artifacts\\x",
            "C:/Windows",
        ] {
            assert_eq!(add(dir.path(), folder, "ok.txt", "YQ=="), Err(AddRefused::Folder), "{folder:?}");
        }
        assert!(!dir.path().join("tmp/ok.txt").exists());
        assert_eq!(on_disk(&art), ["a.txt", "tab-previews"]);
    }

    #[test]
    fn create_folder_makes_one_folder_and_never_replaces_or_nests() {
        let dir = session();
        let art = dir.path().join("artifacts");
        fs::create_dir_all(art.join("pics")).unwrap();
        fs::create_dir_all(art.join("tab-previews")).unwrap();
        fs::write(art.join("a.txt"), "old").unwrap();
        let made = create_folder(dir.path(), "artifacts/pics", "새 폴더 #1").unwrap();
        assert_eq!(made, json!({"path": "artifacts/pics/새 폴더 #1", "name": "새 폴더 #1"}));
        assert!(art.join("pics/새 폴더 #1").is_dir());
        // The public listing shows it, empty, after a reload.
        assert_eq!(names(&list(dir.path(), "artifacts/pics").unwrap()), ["folder:새 폴더 #1"]);
        assert!(names(&list(dir.path(), "artifacts/pics/새 폴더 #1").unwrap()).is_empty());
        // A taken name (file, folder, other case on Windows) is refused and left alone.
        let taken: &[&str] = if cfg!(windows) { &["a.txt", "A.TXT", "pics", "PICS"] } else { &["a.txt", "pics"] };
        for name in taken {
            assert_eq!(create_folder(dir.path(), "artifacts", name), Err(FolderRefused::Exists), "{name}");
        }
        assert_eq!(fs::read_to_string(art.join("a.txt")).unwrap(), "old");
        // No path, hidden, scratch or odd name; no nested parents are made.
        for bad in ["", ".", "..", "x/y", "x\\y", "C:y", "y.", "y ", " y", "con", "y?", ".naru-fs-1", "tab-previews"] {
            assert_eq!(create_folder(dir.path(), "artifacts", bad), Err(FolderRefused::Name), "{bad:?}");
        }
        for parent in ["", "tmp", "artifacts/tab-previews", "artifacts/a.txt", "artifacts/missing", "artifacts/../tmp", "C:/x"] {
            assert_eq!(create_folder(dir.path(), parent, "ok"), Err(FolderRefused::Folder), "{parent:?}");
        }
        assert!(!dir.path().join("tmp/ok").exists() && !art.join("missing").exists());
        // The path of the new folder stays inside the grammar the panel opens.
        let name = "가".repeat(80);
        let mut path = String::from("artifacts");
        let mut at = art.clone();
        while path.chars().count() + 1 + name.chars().count() <= MAX_PATH_CHARS {
            create_folder(dir.path(), &path, &name).unwrap();
            path = format!("{path}/{name}");
            at.push(&name);
        }
        assert!(at.is_dir());
        assert_eq!(create_folder(dir.path(), &path, &name), Err(FolderRefused::TooLong));
        assert!(list(dir.path(), &path).is_ok());
        // A missing `artifacts` is made, a missing folder below it never.
        let fresh = TestDir::new();
        fs::write(fresh.path().join("session.json"), "{}").unwrap();
        assert_eq!(create_folder(fresh.path(), "artifacts/x", "y"), Err(FolderRefused::Folder));
        assert!(!fresh.path().join("artifacts").exists());
        create_folder(fresh.path(), "artifacts", "y").unwrap();
        assert!(fresh.path().join("artifacts/y").is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_is_neither_listed_nor_followed() {
        let dir = session();
        let outside = TestDir::new();
        fs::write(outside.path().join("secret.txt"), "s").unwrap();
        let link = dir.path().join("artifacts").join("out");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(outside.path())
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false);
        if !made {
            return; // no junction on this volume (exFAT): nothing to test
        }
        assert!(names(&list(dir.path(), "artifacts").unwrap()).is_empty());
        assert_eq!(list(dir.path(), "artifacts/out"), Err(Refused));
        // Nothing is added through it, and its name is taken.
        assert_eq!(add(dir.path(), "artifacts/out", "x.txt", "YQ=="), Err(AddRefused::Folder));
        assert_eq!(add(dir.path(), "artifacts", "out", "YQ=="), Err(AddRefused::Exists));
        assert_eq!(add_bytes(dir.path(), "artifacts/out", "x.txt", b"data"), Err(AddRefused::Folder));
        fs::create_dir(outside.path().join("child")).unwrap();
        for path in ["artifacts/out", "artifacts/out/child"] {
            assert_eq!(rename(dir.path(), path, "new", EntryKind::Folder), Err(RenameRefused::Entry));
        }
        fs::create_dir(dir.path().join("artifacts/local")).unwrap();
        assert_eq!(move_entry(dir.path(), "artifacts/local", "artifacts/out", EntryKind::Folder), Err(MoveRefused::Destination));
        assert_eq!(move_entry(dir.path(), "artifacts/out/child", "artifacts/local", EntryKind::Folder), Err(MoveRefused::Entry));
        assert_eq!(on_disk(outside.path()), ["child", "secret.txt"]);
    }
}
