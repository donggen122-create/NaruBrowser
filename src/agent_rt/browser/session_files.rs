//! Bounded read and write of ordinary files in `attachments/`, `artifacts/`
//! and `tmp/` of one session, for the REPL `fs.readFile` / `fs.writeFile`.
//!
//! `resolve` names the target for the permission prompt. `read` and `write`
//! resolve it again after the approval and refuse when it is no longer the
//! approved path. On Windows the session folder and every folder down to the
//! target are held open without delete sharing while the file is read or
//! replaced, and each handle is checked against the path it should be, so a
//! folder cannot be swapped for a link in between. Errors never carry a path.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use uuid::Uuid;

use super::upload::{self, INVALID};
use crate::{
    agent_rt::paths,
    ai_workspace::{move_new, replace_file},
};

/// Largest file that is read or written.
pub(super) const MAX_BYTES: usize = 1024 * 1024;
const TOO_LARGE: &str = "The file is larger than 1 MiB.";
const CHANGED: &str = "The file or its folder changed after it was approved.";
const FAILED: &str = "The file could not be read or written.";
/// Start of the name of the file a write is staged in.
const SCRATCH_PREFIX: &str = ".naru-fs-";

/// Whether `path` is the staging file of a write in progress. The folder
/// listing should leave it out.
pub(super) fn is_scratch(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().starts_with(SCRATCH_PREFIX))
}

/// The real path of the file to read, or, with `write`, of the file to
/// replace or create (its folder must exist).
pub(super) fn resolve(session: &Path, raw: &str, write: bool) -> Result<PathBuf, &'static str> {
    if raw.len() > 4096 {
        return Err(INVALID);
    }
    match upload::path(session, raw) {
        Ok(path) => {
            if is_scratch(&path) {
                return Err(INVALID);
            }
            upload::open(&path)?;
            Ok(path)
        }
        Err(_) if write => new_target(session, raw),
        Err(error) => Err(error),
    }
}

/// A name nothing has yet in an existing session folder.
pub(super) fn new_target(session: &Path, raw: &str) -> Result<PathBuf, &'static str> {
    let (folder, name) = raw.rsplit_once(['/', '\\']).ok_or(INVALID)?;
    if !plain_new_name(name)
        || (folder.eq_ignore_ascii_case("tmp") && upload::download_staging(name))
    {
        return Err(INVALID);
    }
    let target = upload::folder(session, folder)?.join(name);
    match fs::symlink_metadata(&target) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(target),
        _ => Err(INVALID),
    }
}

/// A name that is valid on Windows and is not a reserved device name.
pub(super) fn plain_new_name(name: &str) -> bool {
    let units = name.encode_utf16().count();
    if units == 0
        || units > 255
        || matches!(name, "." | "..")
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|char| char.is_control() || "<>:\"/\\|?*".contains(char))
        || name.to_ascii_lowercase().starts_with(SCRATCH_PREFIX)
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let upper = stem.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    let numbered = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|digit| {
            let mut chars = digit.chars();
            matches!(
                (chars.next(), chars.next()),
                (Some('0'..='9' | '¹' | '²' | '³'), None)
            )
        });
    !numbered
}

/// `resolve` once more, and the result must be the path that was approved.
pub(super) fn approved_target(
    session: &Path,
    raw: &str,
    approved: &Path,
    write: bool,
) -> Result<PathBuf, &'static str> {
    let path = resolve(session, raw, write)?;
    if paths::compare_key(&path) != paths::compare_key(approved) {
        return Err(CHANGED);
    }
    Ok(path)
}

/// Contents of the approved file, at most `MAX_BYTES`.
pub(super) fn read(session: &Path, raw: &str, approved: &Path) -> Result<Vec<u8>, &'static str> {
    let path = approved_target(session, raw, approved, false)?;
    let _held = hold(session, &path)?;
    let file = open_for_read(&path)?;
    let length = file.metadata().map_err(|_| FAILED)?.len();
    if length > MAX_BYTES as u64 {
        return Err(TOO_LARGE);
    }
    let mut bytes = Vec::with_capacity(length as usize);
    (&file)
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| FAILED)?;
    if bytes.len() > MAX_BYTES {
        return Err(TOO_LARGE);
    }
    // A file that grew or shrank while it was read is not returned half.
    if file.metadata().map_err(|_| FAILED)?.len() != bytes.len() as u64 {
        return Err(CHANGED);
    }
    Ok(bytes)
}

/// Creates the approved file or replaces it atomically. When anything fails
/// the old file stays as it was and the staging file is removed.
pub(super) fn write(
    session: &Path,
    raw: &str,
    approved: &Path,
    bytes: &[u8],
) -> Result<(), &'static str> {
    write_limited(session, raw, approved, bytes, MAX_BYTES)
}

pub(super) fn write_limited(
    session: &Path,
    raw: &str,
    approved: &Path,
    bytes: &[u8],
    limit: usize,
) -> Result<(), &'static str> {
    if bytes.len() > limit {
        return Err(TOO_LARGE);
    }
    publish(session, raw, approved, false, |file| file.write_all(bytes))
}

/// Largest file `copy` copies.
pub(super) const MAX_COPY_BYTES: u64 = 256 * 1024 * 1024;
pub(super) const EXISTS: &str = "EEXIST: the destination exists already.";

/// Copies the approved source file to the approved destination, which is
/// created or, unless `exclusive`, replaced atomically. The source is held
/// against writes while it is copied; on any failure the destination stays
/// as it was.
pub(super) fn copy(
    session: &Path,
    (source_raw, source): (&str, &Path),
    (dest_raw, dest): (&str, &Path),
    exclusive: bool,
) -> Result<(), &'static str> {
    let source = approved_target(session, source_raw, source, false)?;
    let _held = hold(session, &source)?;
    let file = open_for_read(&source)?;
    let length = file.metadata().map_err(|_| FAILED)?.len();
    if length > MAX_COPY_BYTES {
        return Err("The file is larger than 256 MiB.");
    }
    publish(session, dest_raw, dest, exclusive, |out| {
        let copied = io::copy(&mut (&file).take(MAX_COPY_BYTES + 1), out)?;
        if copied != length {
            return Err(io::Error::other("the source changed while it was copied"));
        }
        Ok(())
    })
}

/// Stages the content `fill` writes beside the approved file and moves it
/// into place: a new name, or the old file replaced unless `exclusive`.
/// When anything fails the old file stays and the staging file is removed.
fn publish(
    session: &Path,
    raw: &str,
    approved: &Path,
    exclusive: bool,
    fill: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<(), &'static str> {
    let path = approved_target(session, raw, approved, true)?;
    let parent = path.parent().ok_or(INVALID)?;
    let _held = hold(session, &path)?;
    let exists = match fs::symlink_metadata(&path) {
        Ok(_) if exclusive => return Err(EXISTS),
        Ok(_) => {
            drop(open_for_read(&path)?);
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(_) => return Err(FAILED),
    };
    let scratch = parent.join(format!("{SCRATCH_PREFIX}{}.tmp", Uuid::new_v4().simple()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let mut file = options.open(&scratch).map_err(|_| FAILED)?;
    let written = fill(&mut file).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| {
        if exists {
            replace_file(&scratch, &path)
        } else {
            move_new(&scratch, &path)
        }
    });
    if let Err(error) = result {
        let _ = fs::remove_file(&scratch);
        return Err(
            if exclusive && error.kind() == io::ErrorKind::AlreadyExists {
                EXISTS
            } else {
                FAILED
            },
        );
    }
    Ok(())
}

/// Folders held open so that none of them can be renamed, removed or
/// replaced by a link while they are held (Windows only).
#[cfg(windows)]
pub(crate) type Held = Vec<File>;
#[cfg(not(windows))]
pub(crate) type Held = Vec<()>;

/// Holds the session folder and every folder down to `folder`, which must be
/// a real, unlinked folder below it.
pub(crate) fn hold_chain(session: &Path, folder: &Path) -> Result<Held, &'static str> {
    #[cfg(windows)]
    return win::hold(session, folder);
    #[cfg(not(windows))]
    {
        let _ = (session, folder);
        Ok(Vec::new())
    }
}

/// Holds one more folder, a child of the last one held. Release it with
/// `held.pop()`.
pub(super) fn hold_more(held: &mut Held, folder: &Path) -> Result<(), &'static str> {
    #[cfg(windows)]
    held.push(win::open_folder(folder)?);
    #[cfg(not(windows))]
    let _ = (held, folder);
    Ok(())
}

fn hold(session: &Path, path: &Path) -> Result<Held, &'static str> {
    hold_chain(session, path.parent().ok_or(INVALID)?)
}

pub(crate) fn open_for_read(path: &Path) -> Result<File, &'static str> {
    let file = upload::open(path)?;
    #[cfg(windows)]
    win::verify_path(&file, path)?;
    Ok(file)
}

/// Opens a record with shared read, write and delete access on Windows.
/// The reader uses this same verified handle for all bytes it consumes.
pub(crate) fn open_for_shared_read(path: &Path) -> Result<File, &'static str> {
    #[cfg(unix)]
    if path.canonicalize().map_err(|_| INVALID)? != path
        || !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
    {
        return Err(INVALID);
    }
    let file = upload::open_shared(path)?;
    #[cfg(windows)]
    win::verify_path(&file, path)?;
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let actual =
            fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(|_| INVALID)?;
        if actual != path {
            return Err(INVALID);
        }
    }
    Ok(file)
}

#[cfg(windows)]
mod win {
    use super::{paths, INVALID};
    use std::{
        ffi::OsString,
        fs::{File, OpenOptions},
        os::windows::{
            ffi::OsStringExt,
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        },
        path::{Path, PathBuf},
    };
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            GetFinalPathNameByHandleW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_SHARE_READ, FILE_SHARE_WRITE,
        },
    };

    pub(super) fn verify_path(file: &File, expected: &Path) -> Result<(), &'static str> {
        let handle = HANDLE(file.as_raw_handle());
        let mut buffer = vec![0u16; 512];
        loop {
            // The file remains open and the slice is writable for the duration of the call.
            let count =
                unsafe { GetFinalPathNameByHandleW(handle, &mut buffer, FILE_NAME_NORMALIZED) }
                    as usize;
            if count == 0 || count > 32768 {
                return Err(INVALID);
            }
            if count < buffer.len() {
                let path = PathBuf::from(OsString::from_wide(&buffer[..count]));
                return (paths::compare_key(&path) == paths::compare_key(expected))
                    .then_some(())
                    .ok_or(INVALID);
            }
            buffer.resize(count + 1, 0);
        }
    }

    /// Opens the session folder and every folder down to `parent`, one after
    /// the other, each only once its parent is held. Without delete sharing
    /// none of them can be renamed, removed or replaced until they are dropped.
    pub(super) fn hold(session: &Path, parent: &Path) -> Result<Vec<File>, &'static str> {
        let root = session.canonicalize().map_err(|_| INVALID)?;
        let relative = parent.strip_prefix(&root).map_err(|_| INVALID)?;
        let mut path = root.clone();
        let mut held = vec![open_folder(&path)?];
        for part in relative.components() {
            path.push(part);
            held.push(open_folder(&path)?);
        }
        Ok(held)
    }

    /// Opens a real folder (not a link) at exactly `path`, without delete
    /// sharing.
    pub(super) fn open_folder(path: &Path) -> Result<File, &'static str> {
        let folder = OpenOptions::new()
            .read(true)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .open(path)
            .map_err(|_| INVALID)?;
        let meta = folder.metadata().map_err(|_| INVALID)?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(INVALID);
        }
        verify_path(&folder, path)?;
        Ok(folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;

    fn session() -> TestDir {
        let dir = TestDir::new();
        fs::create_dir(dir.path().join("tmp")).unwrap();
        dir
    }

    #[test]
    fn shared_session_read_keeps_its_handle_when_the_writer_replaces_the_path() {
        let dir = session();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("record.jsonl");
        let retired = root.join("retired.jsonl");
        fs::write(&path, b"original").unwrap();
        let _held = hold_chain(&root, &root).unwrap();
        let mut writer = OpenOptions::new().append(true).open(&path).unwrap();
        let mut input = open_for_shared_read(&path).unwrap();
        writer.write_all(b" bytes").unwrap();
        drop(writer);
        fs::rename(&path, retired).unwrap();
        fs::write(&path, b"replacement").unwrap();

        let mut read = Vec::new();
        input.read_to_end(&mut read).unwrap();
        assert_eq!(read, b"original bytes");
        assert_eq!(fs::read(path).unwrap(), b"replacement");
    }

    #[test]
    fn write_creates_replaces_and_reads_back_without_leftovers() {
        let dir = session();
        let approved = resolve(dir.path(), "tmp/note.txt", true).unwrap();
        write(dir.path(), "tmp/note.txt", &approved, b"first").unwrap();
        let approved = resolve(dir.path(), "tmp\\note.txt", false).unwrap();
        assert_eq!(
            read(dir.path(), "tmp/note.txt", &approved).unwrap(),
            b"first"
        );
        write(dir.path(), "tmp/note.txt", &approved, "둘째".as_bytes()).unwrap();
        assert_eq!(
            read(dir.path(), "tmp/note.txt", &approved).unwrap(),
            "둘째".as_bytes()
        );
        let names = upload::names(&dir.path().join("tmp"), true, |_| false).unwrap();
        assert_eq!(names, ["note.txt"]);
    }

    #[test]
    fn scope_names_and_approval_are_enforced() {
        let dir = session();
        fs::write(dir.path().join("session.json"), "x").unwrap();
        let staging = format!("tmp/download-{}", "a".repeat(32));
        for bad in [
            "session.json",
            "tmp",
            "tmp/",
            "tmp/../x.txt",
            "tmp/a.txt:ads",
            "tmp/CON",
            "tmp/nul.txt",
            "tmp/com1",
            "tmp/x.",
            "tmp/a?.txt",
            "tmp/missing/x.txt",
            "tmp/.naru-fs-1.tmp",
            staging.as_str(),
        ] {
            assert!(resolve(dir.path(), bad, true).is_err(), "{bad}");
        }
        let approved = resolve(dir.path(), "tmp/a.txt", true).unwrap();
        let other = dir.path().join("tmp").join("b.txt");
        assert_eq!(write(dir.path(), "tmp/a.txt", &other, b"x"), Err(CHANGED));
        assert!(write(dir.path(), "tmp/a.txt", &approved, b"x").is_ok());
        assert!(resolve(dir.path(), "tmp/missing.txt", false).is_err());
    }

    #[test]
    fn oversized_content_is_refused_and_leaves_nothing() {
        let dir = session();
        let approved = resolve(dir.path(), "tmp/big.bin", true).unwrap();
        let big = vec![0u8; MAX_BYTES + 1];
        assert_eq!(
            write(dir.path(), "tmp/big.bin", &approved, &big),
            Err(TOO_LARGE)
        );
        assert!(upload::names(&dir.path().join("tmp"), true, |_| false)
            .unwrap()
            .is_empty());
        fs::write(dir.path().join("tmp/big.bin"), &big).unwrap();
        let approved = resolve(dir.path(), "tmp/big.bin", false).unwrap();
        assert_eq!(read(dir.path(), "tmp/big.bin", &approved), Err(TOO_LARGE));
    }
}
