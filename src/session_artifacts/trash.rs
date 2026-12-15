//! The trash of the "대화 파일" panel (docs/CEF_R5B_OUTPUTS.md):
//! a person can move one plain file of `artifacts/` into the trash, put it
//! back, or permanently delete a selected item from the trash.
//!
//! The trash is private to the session: `<session>/.internal/trash`, which
//! the file route does not serve (it serves `artifacts`, `tmp` and
//! `attachments` only), a branch does not copy and no tool of the model is
//! given. Each file is one folder named by a fresh id (32 hex digits):
//!
//! ```text
//! .internal/trash/<id>/item.json   {"version":1,"path":"artifacts/…/a.txt","name":"a.txt","trashed_at":<ms>}
//! .internal/trash/<id>/content     the file itself, moved (never copied)
//! ```
//!
//! Order of the steps, so that failures leave the file in a consistent place:
//! * to the trash: the folder and `item.json` are written first, then the
//!   file is moved in with one system call that never replaces. A folder
//!   without `content` is not an item (it is not listed), and the file is
//!   still where it was.
//! * back: the file is moved to its old path with one system call that never
//!   replaces; only then `item.json` and the empty folder go. A folder whose
//!   `content` is gone is not an item either.
//! * purge: delete the verified `content` first, without using its old path.
//!   Remove the record and empty entry folder once the content is gone.
//!
//! Two clicks racing for the same file or item: one move wins, the other
//! finds nothing to move and is refused. Every folder is made and used while
//! its parents are held open (Windows), and nothing that is a link, a
//! junction or another reparse point is followed.
#![cfg_attr(not(windows), allow(dead_code))]
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    folder_for_write, is_link, parts, safe_file_name, session_root, walk, AddRefused, Refused,
    Walked, MAX_ENTRIES, MAX_SCANNED,
};
use crate::agent_rt::{browser::hold_session_directories as hold, paths};

/// The private folder of the session (`agent_rt::edit::INTERNAL_DIR`).
const PRIVATE_DIR: &str = ".internal";
const TRASH_DIR: &str = "trash";
const ITEM_FILE: &str = "item.json";
const CONTENT_FILE: &str = "content";
/// `item.json` is a few hundred bytes; anything larger is not one.
const MAX_ITEM_BYTES: u64 = 16 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    version: u32,
    /// Where the file was: `artifacts/.../name`, as the panel names it.
    path: String,
    name: String,
    trashed_at: u64,
}

/// Why a file was not moved to the trash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrashRefused {
    /// Not a plain file the panel lists (or gone).
    File,
    /// The system refused; the file is where it was.
    Failed,
}

/// Why an item was not put back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreRefused {
    /// No such item in the trash of this session.
    Item,
    /// The folder it came from is not there any more.
    Folder,
    /// A file or folder has its old name now; both stay as they are.
    Exists,
    /// The new name is not a plain file name; nothing was touched.
    Name,
    /// The system refused; the item stays in the trash.
    Failed,
}

/// Why an item could not be permanently deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PurgeRefused {
    Item,
    Failed,
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A real folder, not a link to one (on Windows the hold checks it again).
fn plain_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && !is_link(&meta))
}

/// Finds (and with `make`, makes) the folder `name` in `parent`. It is made
/// while `parent` and every folder above it are held, and must be a real,
/// unlinked folder.
fn private_folder(
    sessions: &Path,
    parent: &Path,
    name: &str,
    make: bool,
) -> Result<Option<std::path::PathBuf>, Refused> {
    let child = parent.join(name);
    let _held = hold(sessions, parent).map_err(|_| Refused)?;
    if make {
        match fs::create_dir(&child) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(Refused),
        }
    }
    match fs::symlink_metadata(&child) {
        Ok(meta) if meta.is_dir() && !is_link(&meta) => Ok(Some(child)),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !make => Ok(None),
        _ => Err(Refused),
    }
}

/// `(sessions, <session>/.internal/trash)`, or `None` when there is no trash
/// yet (and `make` is false).
fn trash_dir(
    session_dir: &Path,
    make: bool,
) -> Result<Option<(std::path::PathBuf, std::path::PathBuf)>, Refused> {
    let (sessions, session) = session_root(session_dir)?;
    let Some(private) = private_folder(&sessions, &session, PRIVATE_DIR, make)? else {
        return Ok(None);
    };
    let Some(trash) = private_folder(&sessions, &private, TRASH_DIR, make)? else {
        return Ok(None);
    };
    Ok(Some((sessions, trash)))
}

/// Opens a plain file for reading without following a reparse point.
fn open_plain(path: &Path) -> Option<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let before = fs::symlink_metadata(path).ok()?;
    if !before.is_file() || is_link(&before) {
        return None;
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && !is_link(&meta)).then_some(file)
}

/// The item of the folder `entry` (held by the caller) and the size of its
/// file: `None` unless `item.json` is whole and valid and `content` is a
/// plain file.
fn read_item(entry: &Path) -> Option<(Item, u64)> {
    let file = open_plain(&entry.join(ITEM_FILE))?;
    let mut text = Vec::new();
    file.take(MAX_ITEM_BYTES + 1).read_to_end(&mut text).ok()?;
    if text.len() as u64 > MAX_ITEM_BYTES {
        return None;
    }
    let item: Item = serde_json::from_slice(&text).ok()?;
    let below = parts(&item.path).ok()?;
    if item.version != 1 || below.last() != Some(&item.name.as_str()) || !safe_file_name(&item.name)
    {
        return None;
    }
    let content = fs::symlink_metadata(entry.join(CONTENT_FILE)).ok()?;
    (content.is_file() && !is_link(&content)).then_some((item, content.len()))
}

/// Moves the file `path` (`artifacts/.../name`) of the session whose folder
/// is `session_dir` into its trash. Only a plain file the panel lists goes.
/// Answers `{id, path, name, size}`.
pub fn put(session_dir: &Path, path: &str) -> Result<Value, TrashRefused> {
    let below = parts(path).map_err(|_| TrashRefused::File)?;
    let (name, folders) = below.split_last().ok_or(TrashRefused::File)?;
    if !safe_file_name(name) {
        return Err(TrashRefused::File);
    }
    let (sessions, folder) = match walk(session_dir, folders).map_err(|_| TrashRefused::File)? {
        Walked::MissingRoot { .. } => return Err(TrashRefused::File),
        Walked::Folder { sessions, folder } => (sessions, folder),
    };
    let source = folder.join(name);
    // A first look before anything is made: a refused click leaves no trace.
    match fs::symlink_metadata(&source) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => {}
        _ => return Err(TrashRefused::File),
    }
    let (_, trash) = trash_dir(session_dir, true)
        .ok()
        .flatten()
        .ok_or(TrashRefused::Failed)?;
    let _trash_held = hold(&sessions, &trash).map_err(|_| TrashRefused::Failed)?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let entry = trash.join(&id);
    fs::create_dir(&entry).map_err(|_| TrashRefused::Failed)?;
    let outcome = fill(&sessions, &folder, &source, &entry, path, name);
    if outcome.is_err() {
        // Only the empty folder made above; `fill` took its own file out.
        let _ = fs::remove_dir(&entry);
    }
    let size = outcome?;
    Ok(json!({"id": id, "path": path, "name": name, "size": size}))
}

/// Writes `item.json` into `entry` and moves the file in after it, with the
/// chains of both folders held. On a failure the file is where it was and
/// `item.json` is gone again.
fn fill(
    sessions: &Path,
    folder: &Path,
    source: &Path,
    entry: &Path,
    path: &str,
    name: &str,
) -> Result<u64, TrashRefused> {
    let _entry_held = hold(sessions, entry).map_err(|_| TrashRefused::Failed)?;
    let _source_held = hold(sessions, folder).map_err(|_| TrashRefused::File)?;
    let meta = fs::symlink_metadata(source).map_err(|_| TrashRefused::File)?;
    if !meta.is_file() || is_link(&meta) {
        return Err(TrashRefused::File);
    }
    let real = fs::canonicalize(source).map_err(|_| TrashRefused::File)?;
    if paths::compare_key(&real) != paths::compare_key(source) {
        return Err(TrashRefused::File);
    }
    let trashed_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
    let item = Item {
        version: 1,
        path: path.to_owned(),
        name: name.to_owned(),
        trashed_at,
    };
    let text = serde_json::to_vec(&item).map_err(|_| TrashRefused::Failed)?;
    let item_path = entry.join(ITEM_FILE);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&item_path)
        .map_err(|_| TrashRefused::Failed)?;
    let written = file.write_all(&text).and_then(|()| file.sync_all());
    drop(file);
    let moved = written.and_then(|()| {
        crate::ai_workspace::move_new(source, &entry.join(CONTENT_FILE))
    });
    if let Err(error) = moved {
        let _ = fs::remove_file(&item_path);
        return Err(if error.kind() == io::ErrorKind::NotFound {
            TrashRefused::File
        } else {
            TrashRefused::Failed
        });
    }
    Ok(meta.len())
}

/// The last item the screen has, to ask for the page after it. The order is
/// newest first (`trashed_at` descending), ties by `id` ascending, so it is
/// total and the same for every request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashAfter {
    trashed_at: u64,
    id: String,
}

impl TrashAfter {
    /// `None` unless `id` is a well-formed trash id.
    pub fn parse(trashed_at: u64, id: &str) -> Option<Self> {
        valid_id(id).then(|| Self {
            trashed_at,
            id: id.to_owned(),
        })
    }

    /// True when an item comes after this one in the listing order.
    fn precedes(&self, trashed_at: u64, id: &str) -> bool {
        trashed_at < self.trashed_at || (trashed_at == self.trashed_at && id > self.id.as_str())
    }
}

/// The first page of [`list_after`].
pub fn list(session_dir: &Path) -> Result<Value, Refused> {
    list_after(session_dir, None)
}

/// The items in the trash of the session, newest first, at most
/// [`MAX_ENTRIES`] of them, or with `after` the page after that item:
/// `{items: [{id, path, name, size, trashed_at}], more, scan_capped}`. `more`
/// is true only when the entries looked at hold more than the answer;
/// `scan_capped` is true when the trash has more entries than the
/// [`MAX_SCANNED`] that are looked at (the listing is then not complete,
/// whatever `more` says). A session without a trash has none.
pub fn list_after(session_dir: &Path, after: Option<&TrashAfter>) -> Result<Value, Refused> {
    let Some((sessions, trash)) = trash_dir(session_dir, false)? else {
        return Ok(json!({"items": [], "more": false, "scan_capped": false}));
    };
    let _held = hold(&sessions, &trash).map_err(|_| Refused)?;
    let mut items = Vec::new();
    let mut more = false;
    let mut scan_capped = false;
    for (index, entry) in fs::read_dir(&trash).map_err(|_| Refused)?.enumerate() {
        if index >= MAX_SCANNED {
            scan_capped = true;
            break;
        }
        let Ok(entry) = entry else { continue };
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let folder = trash.join(&id);
        if !valid_id(&id) || !plain_dir(&folder) {
            continue;
        }
        let Ok(_entry_held) = hold(&sessions, &folder) else {
            continue;
        };
        if let Some((item, size)) = read_item(&folder) {
            // Only what comes after the last item the screen has is kept.
            if after.is_some_and(|after| !after.precedes(item.trashed_at, &id)) {
                continue;
            }
            items.push((item, size, id));
        }
    }
    items.sort_by(|a, b| b.0.trashed_at.cmp(&a.0.trashed_at).then_with(|| a.2.cmp(&b.2)));
    if items.len() > MAX_ENTRIES {
        items.truncate(MAX_ENTRIES);
        more = true;
    }
    let items: Vec<Value> = items
        .into_iter()
        .map(|(item, size, id)| {
            json!({"id": id, "path": item.path, "name": item.name, "size": size, "trashed_at": item.trashed_at})
        })
        .collect();
    Ok(json!({"items": items, "more": more, "scan_capped": scan_capped}))
}

/// Puts the item `id` of the trash of the session back at its old path,
/// never over a file or folder that has the name now. Answers `{path, name}`.
#[cfg(test)]
fn restore(session_dir: &Path, id: &str) -> Result<Value, RestoreRefused> {
    restore_as(session_dir, id, None)
}

/// With `new_name` (a single file name, no path), the
/// item comes back into its old folder under that name. The same refusals
/// apply to it: a name that is taken, or a folder that is gone, changes nothing.
/// Answers `{path, name}` of the file as it now is.
pub fn restore_as(
    session_dir: &Path,
    id: &str,
    new_name: Option<&str>,
) -> Result<Value, RestoreRefused> {
    if new_name.is_some_and(|name| !safe_file_name(name)) {
        return Err(RestoreRefused::Name);
    }
    if !valid_id(id) {
        return Err(RestoreRefused::Item);
    }
    let (sessions, trash) = trash_dir(session_dir, false)
        .map_err(|_| RestoreRefused::Item)?
        .ok_or(RestoreRefused::Item)?;
    let _trash_held = hold(&sessions, &trash).map_err(|_| RestoreRefused::Item)?;
    let entry = trash.join(id);
    if !plain_dir(&entry) {
        return Err(RestoreRefused::Item);
    }
    let restored = put_back(session_dir, &sessions, &entry, new_name)?;
    // `item.json` went with the entry still held; the folder is empty now and
    // is removed only if it is (never recursively).
    let _ = fs::remove_dir(&entry);
    Ok(restored)
}

fn put_back(
    session_dir: &Path,
    sessions: &Path,
    entry: &Path,
    new_name: Option<&str>,
) -> Result<Value, RestoreRefused> {
    let _entry_held = hold(sessions, entry).map_err(|_| RestoreRefused::Item)?;
    let (item, _) = read_item(entry).ok_or(RestoreRefused::Item)?;
    let below = parts(&item.path).map_err(|_| RestoreRefused::Item)?;
    let (_, folders) = below.split_last().ok_or(RestoreRefused::Item)?;
    let (sessions, folder) = folder_for_write(session_dir, folders).map_err(|refused| match refused {
        AddRefused::Folder => RestoreRefused::Folder,
        _ => RestoreRefused::Failed,
    })?;
    let _held = hold(&sessions, &folder).map_err(|_| RestoreRefused::Folder)?;
    let name = new_name.unwrap_or(&item.name);
    let (parent_path, _) = item.path.rsplit_once('/').ok_or(RestoreRefused::Item)?;
    let path = format!("{parent_path}/{name}");
    parts(&path).map_err(|_| RestoreRefused::Name)?;
    let target = folder.join(name);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(RestoreRefused::Exists);
    }
    crate::ai_workspace::move_new(&entry.join(CONTENT_FILE), &target).map_err(|error| {
        match error.kind() {
            io::ErrorKind::AlreadyExists => RestoreRefused::Exists,
            io::ErrorKind::NotFound => RestoreRefused::Item,
            _ if fs::symlink_metadata(&target).is_ok() => RestoreRefused::Exists,
            _ => RestoreRefused::Failed,
        }
    })?;
    let _ = fs::remove_file(entry.join(ITEM_FILE));
    Ok(json!({"path": path, "name": name}))
}

/// Permanently deletes one verified item of this session's private trash.
/// Answers `{id, path, name}` from the selected item's record.
pub fn purge(session_dir: &Path, id: &str) -> Result<Value, PurgeRefused> {
    if !valid_id(id) {
        return Err(PurgeRefused::Item);
    }
    let (sessions, trash) = trash_dir(session_dir, false)
        .map_err(|_| PurgeRefused::Item)?
        .ok_or(PurgeRefused::Item)?;
    let _trash_held = hold(&sessions, &trash).map_err(|_| PurgeRefused::Item)?;
    let entry = trash.join(id);
    if !plain_dir(&entry) {
        return Err(PurgeRefused::Item);
    }
    let held = hold(&sessions, &entry).map_err(|_| PurgeRefused::Item)?;
    let (item, _) = read_item(&entry).ok_or(PurgeRefused::Item)?;
    purge_content(&entry.join(CONTENT_FILE))?;
    // If cleanup fails, the record without content is ignored by list and restore.
    let _ = fs::remove_file(entry.join(ITEM_FILE));
    drop(held);
    let _ = fs::remove_dir(&entry);
    Ok(json!({"id": id, "path": item.path, "name": item.name}))
}

fn purge_io_error(error: io::Error) -> PurgeRefused {
    if error.kind() == io::ErrorKind::NotFound {
        PurgeRefused::Item
    } else {
        PurgeRefused::Failed
    }
}

#[cfg(windows)]
fn purge_content(path: &Path) -> Result<(), PurgeRefused> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            FileDispositionInfo, FileDispositionInfoEx, SetFileInformationByHandle, DELETE,
            FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
            FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_DISPOSITION_INFO_EX_FLAGS,
            FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES,
        },
    };

    // Hold the exact file through deletion. Restore cannot move it while it is open here.
    let file = OpenOptions::new()
        .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .share_mode(0)
        .open(path)
        .map_err(purge_io_error)?;
    let meta = file.metadata().map_err(purge_io_error)?;
    if !meta.is_file() || is_link(&meta) {
        return Err(PurgeRefused::Item);
    }
    let handle = HANDLE(file.as_raw_handle());
    // Both calls use a live handle and a descriptor that remains valid for the call.
    let removed = if meta.permissions().readonly() {
        let disposition = FILE_DISPOSITION_INFO_EX {
            Flags: FILE_DISPOSITION_INFO_EX_FLAGS(
                FILE_DISPOSITION_FLAG_DELETE.0 | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0,
            ),
        };
        unsafe {
            SetFileInformationByHandle(
                handle,
                FileDispositionInfoEx,
                (&raw const disposition).cast(),
                std::mem::size_of_val(&disposition) as u32,
            )
        }
    } else {
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        unsafe {
            SetFileInformationByHandle(
                handle,
                FileDispositionInfo,
                (&raw const disposition).cast(),
                std::mem::size_of_val(&disposition) as u32,
            )
        }
    };
    removed.map_err(|_| PurgeRefused::Failed)
}

#[cfg(not(windows))]
fn purge_content(path: &Path) -> Result<(), PurgeRefused> {
    fs::remove_file(path).map_err(purge_io_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;

    fn session() -> TestDir {
        let dir = TestDir::new();
        for name in ["artifacts/pics", "tmp", "attachments"] {
            fs::create_dir_all(dir.path().join(name)).unwrap();
        }
        dir
    }

    fn listed(dir: &Path, path: &str) -> Vec<String> {
        super::super::list(dir, path).unwrap()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn a_file_goes_to_the_private_trash_whole_and_comes_back_once() {
        let dir = session();
        let art = dir.path().join("artifacts");
        let name = "보고서 #1 (최종).bin";
        let bytes: Vec<u8> = (0..=255u8).collect();
        fs::write(art.join("pics").join(name), &bytes).unwrap();
        fs::write(art.join("pics/keep.txt"), "k").unwrap();
        let path = format!("artifacts/pics/{name}");
        let done = put(dir.path(), &path).unwrap();
        assert_eq!(done["path"], path.as_str());
        assert_eq!(done["name"], name);
        assert_eq!(done["size"], 256);
        let id = done["id"].as_str().unwrap().to_owned();
        // Out of the panel and out of the file route; kept whole, privately.
        assert_eq!(listed(dir.path(), "artifacts/pics"), ["keep.txt"]);
        assert!(crate::agent_rt::resolve_session_file(dir.path(), &path).is_err());
        let entry = dir.path().join(".internal/trash").join(&id);
        assert_eq!(fs::read(entry.join(CONTENT_FILE)).unwrap(), bytes);
        // A retry of the same click finds nothing to move.
        assert_eq!(put(dir.path(), &path), Err(TrashRefused::File));
        // Read again later (a new panel, a new start): the item is there.
        let trash = list(dir.path()).unwrap();
        assert_eq!(trash["more"], false);
        let items = trash["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], id.as_str());
        assert_eq!(items[0]["path"], path.as_str());
        assert_eq!(items[0]["size"], 256);
        // An unfinished entry (no content) is not an item.
        fs::create_dir(dir.path().join(".internal/trash").join("0".repeat(32))).unwrap();
        assert_eq!(list(dir.path()).unwrap()["items"].as_array().unwrap().len(), 1);
        // Back where it was, byte for byte; the entry is gone and a second restore finds nothing.
        assert_eq!(restore(dir.path(), &id).unwrap(), json!({"path": path, "name": name}));
        assert_eq!(fs::read(art.join("pics").join(name)).unwrap(), bytes);
        assert!(!entry.exists());
        assert_eq!(restore(dir.path(), &id), Err(RestoreRefused::Item));
        assert!(list(dir.path()).unwrap()["items"].as_array().unwrap().is_empty());
    }

    #[test]
    fn restore_never_replaces_and_only_plain_listed_files_are_trashed() {
        let dir = session();
        let art = dir.path().join("artifacts");
        fs::create_dir_all(art.join("tab-previews")).unwrap();
        fs::write(art.join("tab-previews/t.png"), "t").unwrap();
        fs::write(art.join(".naru-fs-1"), "half").unwrap();
        fs::write(dir.path().join("tmp/x.txt"), "x").unwrap();
        for path in [
            "artifacts/pics",
            "artifacts/missing.txt",
            "artifacts/tab-previews/t.png",
            "artifacts/.naru-fs-1",
            "tmp/x.txt",
            "artifacts/../tmp/x.txt",
            "artifacts",
        ] {
            assert_eq!(put(dir.path(), path), Err(TrashRefused::File), "{path}");
        }
        // A refused click makes nothing.
        assert!(!dir.path().join(".internal").exists());
        let zeros = "0".repeat(32);
        for id in ["", "../x", "ABCDEF0123456789ABCDEF0123456789", zeros.as_str()] {
            assert_eq!(restore(dir.path(), id), Err(RestoreRefused::Item), "{id}");
        }
        fs::write(art.join("a.txt"), "old").unwrap();
        let id = put(dir.path(), "artifacts/a.txt").unwrap()["id"].as_str().unwrap().to_owned();
        // Another file took the name: nothing is replaced, both stay.
        fs::write(art.join("a.txt"), "new").unwrap();
        assert_eq!(restore(dir.path(), &id), Err(RestoreRefused::Exists));
        assert_eq!(fs::read_to_string(art.join("a.txt")).unwrap(), "new");
        assert_eq!(list(dir.path()).unwrap()["items"][0]["id"], id.as_str());
        fs::rename(art.join("a.txt"), art.join("b.txt")).unwrap();
        restore(dir.path(), &id).unwrap();
        assert_eq!(fs::read_to_string(art.join("a.txt")).unwrap(), "old");
        assert_eq!(fs::read_to_string(art.join("b.txt")).unwrap(), "new");
        // The folder it came from is gone: it waits in the trash, no folder is made.
        fs::write(art.join("pics/p.txt"), "p").unwrap();
        let id = put(dir.path(), "artifacts/pics/p.txt").unwrap()["id"].as_str().unwrap().to_owned();
        fs::remove_dir(art.join("pics")).unwrap();
        assert_eq!(restore(dir.path(), &id), Err(RestoreRefused::Folder));
        assert!(!art.join("pics").exists());
        assert_eq!(list(dir.path()).unwrap()["items"].as_array().unwrap().len(), 1);
    }

    /// One trash entry written directly (as `put` leaves it), with a chosen time.
    fn plant(dir: &Path, n: usize, trashed_at: u64) -> String {
        let id = format!("{n:032x}");
        let entry = dir.join(".internal/trash").join(&id);
        fs::create_dir_all(&entry).unwrap();
        let name = format!("f{n:03}.txt");
        let item = Item {
            version: 1,
            path: format!("artifacts/pics/{name}"),
            name,
            trashed_at,
        };
        fs::write(entry.join(ITEM_FILE), serde_json::to_vec(&item).unwrap()).unwrap();
        fs::write(entry.join(CONTENT_FILE), "x").unwrap();
        id
    }

    #[test]
    fn artifact_purge_only_removes_the_selected_private_entry() {
        let dir = session();
        let other = session();
        let id = plant(dir.path(), 1, 1);
        let sibling = plant(dir.path(), 2, 1);
        let other_id = plant(other.path(), 1, 1);
        assert_eq!(other_id, id);
        let entry = dir.path().join(".internal/trash").join(&id);
        let replacement = dir.path().join("artifacts/pics/f001.txt");
        fs::write(&replacement, "replacement").unwrap();

        assert_eq!(
            purge(dir.path(), &id).unwrap(),
            json!({"id": id, "path": "artifacts/pics/f001.txt", "name": "f001.txt"})
        );
        assert!(!entry.exists());
        assert_eq!(ids(&list(dir.path()).unwrap()), [sibling]);
        assert_eq!(ids(&list(other.path()).unwrap()), [other_id]);
        assert_eq!(fs::read_to_string(replacement).unwrap(), "replacement");
        assert_eq!(purge(dir.path(), &id), Err(PurgeRefused::Item));
        assert_eq!(restore(dir.path(), &id), Err(RestoreRefused::Item));
    }

    #[test]
    fn artifact_purge_refuses_invalid_and_damaged_entries() {
        let dir = session();
        let id = plant(dir.path(), 1, 1);
        let entry = dir.path().join(".internal/trash").join(&id);
        for bad in ["", "../x", "A", "00000000000000000000000000000002"] {
            assert_eq!(purge(dir.path(), bad), Err(PurgeRefused::Item));
        }
        fs::write(
            entry.join(ITEM_FILE),
            br#"{"version":1,"path":"artifacts/../escape.txt","name":"escape.txt","trashed_at":1}"#,
        )
        .unwrap();
        assert_eq!(purge(dir.path(), &id), Err(PurgeRefused::Item));
        assert_eq!(fs::read(entry.join(CONTENT_FILE)).unwrap(), b"x");

        plant(dir.path(), 1, 1);
        fs::remove_file(entry.join(CONTENT_FILE)).unwrap();
        fs::create_dir(entry.join(CONTENT_FILE)).unwrap();
        let child = entry.join(CONTENT_FILE).join("child.txt");
        fs::write(&child, "keep").unwrap();
        assert_eq!(purge(dir.path(), &id), Err(PurgeRefused::Item));
        assert_eq!(fs::read(child).unwrap(), b"keep");
        assert!(entry.join(ITEM_FILE).is_file());
    }

    #[cfg(windows)]
    #[test]
    fn artifact_purge_refuses_a_junction_to_another_sessions_entry() {
        let dir = session();
        let other = session();
        let id = plant(other.path(), 1, 1);
        let target = other.path().join(".internal/trash").join(&id);
        let trash = dir.path().join(".internal/trash");
        fs::create_dir_all(&trash).unwrap();
        let link = trash.join(&id);
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .is_ok_and(|output| output.status.success());
        if !made {
            return; // Junctions are unavailable on some test volumes.
        }
        assert_eq!(purge(dir.path(), &id), Err(PurgeRefused::Item));
        assert_eq!(fs::read(target.join(CONTENT_FILE)).unwrap(), b"x");
        fs::remove_dir(&link).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn artifact_purge_can_retry_after_a_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = session();
        let id = plant(dir.path(), 1, 1);
        let entry = dir.path().join(".internal/trash").join(&id);
        let content = entry.join(CONTENT_FILE);
        let reader = OpenOptions::new().read(true).share_mode(1).open(&content).unwrap();
        assert_eq!(purge(dir.path(), &id), Err(PurgeRefused::Failed));
        assert!(entry.join(ITEM_FILE).is_file());
        drop(reader);
        assert_eq!(ids(&list(dir.path()).unwrap()), std::slice::from_ref(&id));
        purge(dir.path(), &id).unwrap();
        assert!(!entry.exists());
    }

    fn ids(page: &Value) -> Vec<String> {
        page["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect()
    }

    fn cursor(page: &Value) -> TrashAfter {
        let last = page["items"].as_array().unwrap().last().unwrap();
        TrashAfter::parse(last["trashed_at"].as_u64().unwrap(), last["id"].as_str().unwrap()).unwrap()
    }

    #[test]
    fn the_trash_pages_newest_first_across_the_page_boundary_and_page_two_restores() {
        let dir = session();
        // MAX_ENTRIES + 1 entries; three share each time, so ids break the ties.
        for n in 1..=MAX_ENTRIES + 1 {
            plant(dir.path(), n, 1000 + (n as u64) / 3);
        }
        let first = list(dir.path()).unwrap();
        assert_eq!(first, list_after(dir.path(), None).unwrap());
        assert_eq!((first["more"].clone(), first["scan_capped"].clone()), (json!(true), json!(false)));
        let page1 = ids(&first);
        assert_eq!(page1.len(), MAX_ENTRIES);
        let times: Vec<u64> = first["items"].as_array().unwrap().iter().map(|i| i["trashed_at"].as_u64().unwrap()).collect();
        assert!(times.windows(2).all(|w| w[0] >= w[1]));
        // Equal times: smaller id first.
        let tied: Vec<&String> = page1.iter().zip(&times).filter(|(_, t)| **t == times[0]).map(|(i, _)| i).collect();
        assert!(tied.windows(2).all(|w| w[0] < w[1]));
        // Page 2 holds exactly the rest: no duplicate, nothing missing.
        let second = list_after(dir.path(), Some(&cursor(&first))).unwrap();
        assert_eq!(second["more"], false);
        let page2 = ids(&second);
        assert_eq!(page2.len(), 1);
        assert!(!page1.contains(&page2[0]));
        // A cursor in the middle of a tie skips exactly what the screen has.
        let mid = TrashAfter::parse(times[0], &page1[0]).unwrap();
        let rest = ids(&list_after(dir.path(), Some(&mid)).unwrap());
        assert_eq!(rest.len(), MAX_ENTRIES);
        assert_eq!(rest[..MAX_ENTRIES - 1], page1[1..]);
        // Restore from page 2; the first page is then exactly full and has no more.
        let restored = restore(dir.path(), &page2[0]).unwrap();
        assert!(dir.path().join(restored["path"].as_str().unwrap()).is_file());
        let again = list(dir.path()).unwrap();
        assert_eq!((ids(&again), again["more"].clone()), (page1, json!(false)));
        assert!(TrashAfter::parse(1, "../x").is_none());
    }

    #[test]
    fn an_exceeded_scan_cap_is_told_apart_from_more_pages() {
        let dir = session();
        let trash = dir.path().join(".internal/trash");
        fs::create_dir_all(&trash).unwrap();
        // Empty folders cost nothing to read; only the count matters here.
        for n in 0..MAX_SCANNED + 1 {
            fs::create_dir(trash.join(format!("{n:032x}"))).unwrap();
        }
        let page = list(dir.path()).unwrap();
        assert_eq!((page["more"].clone(), page["scan_capped"].clone()), (json!(false), json!(true)));
        assert!(page["items"].as_array().unwrap().is_empty());
    }

    #[test]
    fn restore_as_puts_it_back_under_a_new_name_and_refuses_without_changing_anything() {
        let dir = session();
        let art = dir.path().join("artifacts");
        let old = "보고서 #1 초안.txt";
        let alt = "보고서 #1 (복원본).txt";
        fs::write(art.join("pics").join(old), "old").unwrap();
        let path = format!("artifacts/pics/{old}");
        let id = put(dir.path(), &path).unwrap()["id"].as_str().unwrap().to_owned();
        // The old name is taken by another file, and a sibling sits there too.
        fs::write(art.join("pics").join(old), "new").unwrap();
        fs::write(art.join("pics/sibling.txt"), "s").unwrap();
        assert_eq!(restore(dir.path(), &id), Err(RestoreRefused::Exists));
        // Refused: a bad leaf, a taken name; the entry and every file stay as they were.
        for bad in ["", ".", "..", "a/b", "a\\b", "x:y", "con ", "../escape.txt"] {
            assert_eq!(restore_as(dir.path(), &id, Some(bad)), Err(RestoreRefused::Name), "{bad:?}");
        }
        assert_eq!(restore_as(dir.path(), &id, Some(old)), Err(RestoreRefused::Exists));
        assert_eq!(restore_as(dir.path(), &id, Some("sibling.txt")), Err(RestoreRefused::Exists));
        assert_eq!(fs::read_to_string(art.join("pics").join(old)).unwrap(), "new");
        assert_eq!(fs::read_to_string(art.join("pics/sibling.txt")).unwrap(), "s");
        assert_eq!(list(dir.path()).unwrap()["items"].as_array().unwrap().len(), 1);
        // Once, to the new name in the old folder; the answer names the real path.
        assert_eq!(
            restore_as(dir.path(), &id, Some(alt)).unwrap(),
            json!({"path": format!("artifacts/pics/{alt}"), "name": alt})
        );
        assert_eq!(fs::read_to_string(art.join("pics").join(alt)).unwrap(), "old");
        assert_eq!(fs::read_to_string(art.join("pics").join(old)).unwrap(), "new");
        assert_eq!(fs::read_to_string(art.join("pics/sibling.txt")).unwrap(), "s");
        assert!(list(dir.path()).unwrap()["items"].as_array().unwrap().is_empty());
        assert_eq!(restore_as(dir.path(), &id, Some("again.txt")), Err(RestoreRefused::Item));
        // A missing parent folder is still refused and no folder is made.
        fs::write(art.join("pics/p.txt"), "p").unwrap();
        let id = put(dir.path(), "artifacts/pics/p.txt").unwrap()["id"].as_str().unwrap().to_owned();
        fs::remove_file(art.join("pics/sibling.txt")).unwrap();
        fs::remove_file(art.join("pics").join(old)).unwrap();
        fs::remove_file(art.join("pics").join(alt)).unwrap();
        fs::remove_dir(art.join("pics")).unwrap();
        assert_eq!(restore_as(dir.path(), &id, Some("q.txt")), Err(RestoreRefused::Folder));
        assert!(!art.join("pics").exists());
    }
}
