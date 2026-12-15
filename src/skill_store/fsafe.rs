//! File system helpers of the skill store. Everything on disk is untrusted:
//! a skill folder may hold links, huge files and odd names, so nothing here
//! follows a link and every walk has a limit.

use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    path::{Component, Path},
};

/// Largest `SKILL.md` that is read (the limit of `read_file`).
pub const MAX_SKILL_FILE_BYTES: u64 = 256 * 1024;
/// Folders below a skills root that the scan goes into.
pub const MAX_SCAN_DEPTH: usize = 6;
/// Directory entries looked at by one walk (a scan of a root, the changed
/// time of a skill, a copy).
pub const MAX_WALK_ENTRIES: usize = 5_000;
/// Skills taken from one root.
pub const MAX_SKILLS_PER_ROOT: usize = 500;
/// Folders deep that a copy, a removal or a bundle walk goes.
pub const MAX_TREE_DEPTH: usize = 8;
/// Bytes of one copy of a skill folder.
pub const MAX_COPY_BYTES: u64 = 64 * 1024 * 1024;

/// A link of any kind: a symbolic link, a junction or another reparse point.
pub fn is_link(meta: &Metadata) -> bool {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Missing,
    Dir,
    File,
    Link,
    Other,
}

/// What the path itself is; a link is reported as a link, never followed.
pub fn kind(path: &Path) -> io::Result<Kind> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_link(&meta) => Ok(Kind::Link),
        Ok(meta) if meta.is_dir() => Ok(Kind::Dir),
        Ok(meta) if meta.is_file() => Ok(Kind::File),
        Ok(_) => Ok(Kind::Other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Kind::Missing),
        Err(error) => Err(error),
    }
}

/// One path component that cannot leave the folder it is joined to.
pub fn plain_component(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with('.')
        || name.ends_with(' ')
        || name.contains(['/', '\\', ':', '\0'])
    {
        return false;
    }
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(_)), None)
    )
}

/// Opens a regular file without following a link: on Windows the link
/// itself is opened and then refused, so there is no gap to slip through.
pub fn open_regular(path: &Path) -> io::Result<File> {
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

/// The bytes of a regular file, or `None` when it is larger than `max`.
pub fn read_limited(path: &Path, max: u64) -> io::Result<Option<Vec<u8>>> {
    let file = open_regular(path)?;
    if file.metadata()?.len() > max {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= max).then_some(bytes))
}

/// How many names the file has (hard links).
#[cfg(windows)]
pub fn link_count(file: &File) -> io::Result<u32> {
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct ByHandleInfo {
        attributes: u32,
        created: [u32; 2],
        accessed: [u32; 2],
        written: [u32; 2],
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: *mut std::ffi::c_void, info: *mut ByHandleInfo) -> i32;
    }
    // SAFETY: the handle is open for the whole call and the structure has the
    // layout of BY_HANDLE_FILE_INFORMATION.
    let mut info: ByHandleInfo = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(info.links)
    }
}

#[cfg(not(windows))]
pub fn link_count(file: &File) -> io::Result<u32> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink() as u32)
}

/// Modification time of a file in Unix milliseconds.
pub fn mtime_ms(meta: &Metadata) -> Option<u64> {
    let since = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(since.as_millis() as u64)
}

/// Removes a tree. A link met on the way is removed itself and never entered,
/// so nothing outside the tree is touched.
pub fn remove_tree(path: &Path, depth: usize) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if is_link(&meta) {
        return fs::remove_dir(path).or_else(|_| fs::remove_file(path));
    }
    if !meta.is_dir() {
        return fs::remove_file(path);
    }
    if depth > MAX_TREE_DEPTH * 4 {
        return Err(io::Error::other("the folder is nested too deep"));
    }
    let mut children = Vec::new();
    for entry in fs::read_dir(path)? {
        children.push(entry?.path());
        if children.len() > MAX_WALK_ENTRIES {
            return Err(io::Error::other("the folder has too many entries"));
        }
    }
    for child in children {
        remove_tree(&child, depth + 1)?;
    }
    fs::remove_dir(path)
}

/// What a copy has used so far.
#[derive(Default)]
pub struct CopyBudget {
    entries: usize,
    bytes: u64,
    /// Links and other things that are not copied.
    pub skipped: usize,
}

/// Copies the files and folders of `from` into the existing folder `to`.
/// Links and anything that is not a plain file or folder are skipped.
pub fn copy_contents(
    from: &Path,
    to: &Path,
    depth: usize,
    budget: &mut CopyBudget,
) -> io::Result<()> {
    if depth > MAX_TREE_DEPTH {
        return Err(io::Error::other("the folder is nested too deep"));
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(from)? {
        entries.push(entry?);
    }
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        budget.entries += 1;
        if budget.entries > MAX_WALK_ENTRIES {
            return Err(io::Error::other("the folder has too many entries"));
        }
        let source = entry.path();
        let target = to.join(entry.file_name());
        match kind(&source)? {
            Kind::Dir => {
                fs::create_dir(&target)?;
                copy_contents(&source, &target, depth + 1, budget)?;
            }
            Kind::File => {
                let mut file = open_regular(&source)?;
                let size = file.metadata()?.len();
                budget.bytes = budget.bytes.saturating_add(size);
                if budget.bytes > MAX_COPY_BYTES {
                    return Err(io::Error::other("the folder is too large"));
                }
                let mut out = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)?;
                // Bounded by what was measured, in case the file grows meanwhile.
                io::copy(&mut (&mut file).take(size), &mut out)?;
            }
            Kind::Link | Kind::Other | Kind::Missing => budget.skipped += 1,
        }
    }
    Ok(())
}

/// The latest modification time of the files below `dir`, links not followed.
pub fn latest_mtime(dir: &Path) -> Option<u64> {
    fn walk(dir: &Path, depth: usize, seen: &mut usize, latest: &mut Option<u64>) {
        if depth > MAX_TREE_DEPTH {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            *seen += 1;
            if *seen > MAX_WALK_ENTRIES {
                return;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if is_link(&meta) {
                continue;
            }
            if meta.is_dir() {
                walk(&entry.path(), depth + 1, seen, latest);
            } else if meta.is_file() {
                let time = mtime_ms(&meta);
                if time > *latest {
                    *latest = time;
                }
            }
        }
    }
    let mut latest = None;
    walk(dir, 0, &mut 0, &mut latest);
    latest
}
