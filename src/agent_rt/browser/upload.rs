//! Restrict native file inputs to ordinary, unlinked files of this session.
use std::{
    fs::{self, File, Metadata, OpenOptions},
    path::{Path, PathBuf},
};

use crate::agent_rt::{paths, session::SESSION_SUBDIRS};

pub(super) const MAX_FILES: usize = 32;
pub(super) const INVALID: &str =
    "Choose an ordinary session file under attachments/, artifacts/, or tmp/.";

pub(super) fn link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

pub(super) fn path(session: &Path, raw: &str) -> Result<PathBuf, &'static str> {
    resolve(session, raw, false)
}

/// A session folder (`attachments`, `artifacts`, `tmp`) or a folder below one,
/// under the same containment rules as `path`.
pub(super) fn folder(session: &Path, raw: &str) -> Result<PathBuf, &'static str> {
    resolve(session, raw, true)
}

pub(super) fn download_staging(name: &str) -> bool {
    let Some((prefix, id)) = name.split_once('-') else {
        return false;
    };
    prefix.eq_ignore_ascii_case("download")
        && id.len() == 32
        && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn resolve(session: &Path, raw: &str, want_dir: bool) -> Result<PathBuf, &'static str> {
    if raw.len() > 4096 || raw.chars().any(|char| char.is_control() || char == ':') {
        return Err(INVALID);
    }
    let mut parts = raw.split(['/', '\\']).peekable();
    let first = parts.next().ok_or(INVALID)?;
    if !SESSION_SUBDIRS
        .iter()
        .any(|name| first == *name || (cfg!(windows) && first.eq_ignore_ascii_case(name)))
        || (!want_dir && parts.peek().is_none())
        || (first.eq_ignore_ascii_case("tmp")
            && parts.peek().is_some_and(|name| download_staging(name)))
    {
        return Err(INVALID);
    }
    let root = session.canonicalize().map_err(|_| INVALID)?;
    let mut path = root.join(first);
    let metadata = fs::symlink_metadata(&path).map_err(|_| INVALID)?;
    if !metadata.is_dir() || link(&metadata) {
        return Err(INVALID);
    }
    while let Some(name) = parts.next() {
        if name.is_empty() || matches!(name, "." | "..") || name.ends_with(['.', ' ']) {
            return Err(INVALID);
        }
        path.push(name);
        let metadata = fs::symlink_metadata(&path).map_err(|_| INVALID)?;
        let right_kind = if parts.peek().is_some() || want_dir {
            metadata.is_dir()
        } else {
            metadata.is_file()
        };
        if link(&metadata) || !right_kind {
            return Err(INVALID);
        }
    }
    if super::session_files::is_scratch(&path) {
        return Err(INVALID);
    }
    let real = path.canonicalize().map_err(|_| INVALID)?;
    if paths::compare_key(&real) != paths::compare_key(&path) {
        return Err(INVALID);
    }
    Ok(real)
}

pub(super) const MAX_ENTRIES: usize = 1000;
const TOO_MANY: &str = "The folder has too many entries to list (limit 1000).";

/// Sorted names of the entries of a session folder. Links and reparse points,
/// the private staging folders of native downloads and names that cannot be
/// shown as plain text are left out; no path is returned.
pub(super) fn names(
    dir: &Path,
    tmp_root: bool,
    hidden: impl Fn(&Path) -> bool,
) -> Result<Vec<String>, String> {
    let entries = fs::read_dir(dir).map_err(|_| INVALID.to_owned())?;
    let mut names = Vec::new();
    let mut bytes = 0;
    for (index, entry) in entries.enumerate() {
        if index >= MAX_ENTRIES {
            return Err(TOO_MANY.to_owned());
        }
        let entry = entry.map_err(|_| INVALID.to_owned())?;
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if link(&metadata)
            || !(metadata.is_file() || metadata.is_dir())
            || name.len() > 255
            || name.chars().any(|char| char.is_control())
            || (tmp_root && download_staging(&name))
            || super::session_files::is_scratch(&path)
            || hidden(&path)
        {
            continue;
        }
        bytes += name.len();
        if bytes > 64 * 1024 {
            return Err("The folder listing exceeds 64 KiB. Choose a subfolder.".to_owned());
        }
        names.push(name);
    }
    names.sort();
    Ok(names)
}

/// Keep a read handle open through the CDP command. On Windows it prevents
/// replacement or writes to the selected file while it is being assigned.
pub(super) fn open(path: &Path) -> Result<File, &'static str> {
    open_with_sharing(path, false)
}

pub(super) fn open_shared(path: &Path) -> Result<File, &'static str> {
    open_with_sharing(path, true)
}

fn open_with_sharing(path: &Path, shared: bool) -> Result<File, &'static str> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        let sharing = if shared {
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
        } else {
            FILE_SHARE_READ
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .share_mode(sharing.0);
    }
    #[cfg(not(windows))]
    let _ = shared;
    let file = options.open(path).map_err(|_| INVALID)?;
    let metadata = file.metadata().map_err(|_| INVALID)?;
    if !metadata.is_file() || link(&metadata) || !single_link(&file) {
        return Err(INVALID);
    }
    Ok(file)
}

#[cfg(windows)]
fn single_link(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The file holds this handle throughout the call and the output is writable.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.is_ok()
        && info.nNumberOfLinks == 1
}

#[cfg(unix)]
fn single_link(file: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    file.metadata().is_ok_and(|meta| meta.nlink() == 1)
}

#[cfg(not(any(unix, windows)))]
fn single_link(_file: &File) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;

    #[test]
    fn upload_rejects_paths_outside_the_three_session_folders() {
        let dir = TestDir::new();
        fs::create_dir_all(dir.path().join("attachments/nested")).unwrap();
        fs::write(dir.path().join("attachments/nested/file.txt"), "selection").unwrap();
        fs::write(dir.path().join("session.json"), "session").unwrap();
        let selected = path(dir.path(), "attachments/nested/file.txt").unwrap();
        assert!(open(&selected).is_ok());
        assert_eq!(
            selected,
            path(dir.path(), "attachments\\nested\\file.txt").unwrap()
        );

        for invalid in [
            "",
            "session.json",
            "../session.json",
            "attachments/../session.json",
            "attachments/nested",
            "attachments/nested//file.txt",
            "attachments/nested/file.txt:private",
            "C:/attachments/file.txt",
            "/attachments/nested/file.txt",
            "attachments/nested/file.txt.",
        ] {
            assert!(path(dir.path(), invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn upload_refuses_files_with_hardlinks_when_the_filesystem_supports_them() {
        let dir = TestDir::new();
        fs::create_dir(dir.path().join("tmp")).unwrap();
        let original = dir.path().join("outside.txt");
        fs::write(&original, "").unwrap();
        if fs::hard_link(&original, dir.path().join("tmp/link.txt")).is_ok() {
            assert!(open(&path(dir.path(), "tmp/link.txt").unwrap()).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn upload_refuses_symbolic_links_even_if_they_stay_inside_the_session() {
        let dir = TestDir::new();
        fs::create_dir(dir.path().join("tmp")).unwrap();
        fs::write(dir.path().join("tmp/original.txt"), "").unwrap();
        std::os::unix::fs::symlink("original.txt", dir.path().join("tmp/link.txt")).unwrap();
        assert!(path(dir.path(), "tmp/link.txt").is_err());
    }
}
