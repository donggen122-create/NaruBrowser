//! How a file tool turns the path a model wrote into a file
//! (docs/CEF_R2_AGENT_RUNTIME.md, 4.3):
//!
//! 1. a relative path whose first part is `artifacts`, `attachments` or
//!    `tmp` belongs to the session folder and must stay inside it;
//! 2. a relative path `memory` or `memory\…` belongs to the memory folder,
//!    which does not exist before R8;
//! 3. any other relative path is taken from the working directory, an
//!    absolute path as it is. `~` is the home folder of the Windows user,
//!    and `~\Desktop`, `~\Documents` and `~\Downloads` are the known
//!    folders of those names wherever they are (docs/CEF_REALUSE_CHECK.md,
//!    2.1): a model has no other way to name them. What `~` turns into is
//!    an absolute path like any other;
//! 4. the permission check looks at the real path: links resolved, and for a
//!    path that does not exist yet the nearest existing parent resolved. On
//!    Windows letter case is ignored and `/` equals `\`.

use super::permission::KnownFolders;
use super::session::SESSION_SUBDIRS;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};

pub const MEMORY_UNAVAILABLE: &str = "Memory is not available yet.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsSecurityError {
    PathEscapesJail(String),
    ReparsePointBlocked { component: PathBuf },
    ProtectedPathBlocked { reason: &'static str },
    ExecutableExtensionBlocked { ext: String },
    SystemDirectoryBlocked,
    HandleIdentityMismatch, // TOCTOU 감지: 오픈 전 정규 경로와 GetFinalPathNameByHandleW 불일치
    PayloadTooLarge { actual: u64, limit: u64 },
}

impl fmt::Display for FsSecurityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PathEscapesJail(path) => {
                write!(formatter, "Path \"{path}\" escapes the session directory")
            }
            Self::ReparsePointBlocked { component } => write!(
                formatter,
                "Reparse point blocked in path: {}",
                without_verbatim(component).display()
            ),
            Self::ProtectedPathBlocked { reason } => write!(formatter, "{reason}"),
            Self::ExecutableExtensionBlocked { ext } => write!(
                formatter,
                "Executable or script extension '.{ext}' is blocked by security policy."
            ),
            Self::SystemDirectoryBlocked => write!(
                formatter,
                "Access to OS system directories is blocked by security policy."
            ),
            Self::HandleIdentityMismatch => write!(
                formatter,
                "File handle identity mismatch or reparse swap detected."
            ),
            Self::PayloadTooLarge { actual, limit } => write!(
                formatter,
                "Payload is too large ({actual} bytes; the limit is {limit} bytes)."
            ),
        }
    }
}

impl std::error::Error for FsSecurityError {}

/// Internal/tool outcome distinguishing a security boundary violation from
/// an ordinary I/O error (`NotFound`, `AlreadyExists`, `IsADirectory`).
#[derive(Debug)]
pub enum OpenVerifiedError {
    Security(FsSecurityError),
    Io(io::Error),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathError {
    Empty,
    /// A session path that climbs out of the session folder.
    EscapesSession(String),
    MemoryUnavailable,
    /// A path this runtime does not follow: a device path, a drive-relative
    /// path, a name with a stream, or one with a NUL.
    Unsupported(String),
    /// A path from `~` where the home folder of the user is not known.
    HomeUnknown,
}

impl fmt::Display for PathError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(formatter, "The path must not be empty."),
            Self::EscapesSession(path) => {
                write!(formatter, "Path \"{path}\" escapes the session directory")
            }
            Self::MemoryUnavailable => write!(formatter, "{MEMORY_UNAVAILABLE}"),
            Self::Unsupported(path) => write!(formatter, "Path \"{path}\" is not supported."),
            Self::HomeUnknown => write!(
                formatter,
                "The home folder of the user is not known here. Give the absolute path."
            ),
        }
    }
}

/// A path a tool works on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPath {
    /// The absolute path without `.` and `..`, as it is shown to the model.
    pub display: PathBuf,
    /// The real path: what the permission check compares and what the tool
    /// opens.
    pub real: PathBuf,
}

fn separators() -> &'static [char] {
    if cfg!(windows) {
        &['/', '\\']
    } else {
        &['/']
    }
}

fn same_name(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

/// Removes `.` and resolves `..` without looking at the disk. `..` never
/// climbs above the root.
pub fn normalize(path: &Path) -> PathBuf {
    let mut parts: Vec<Component<'_>> = Vec::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(parts.last(), Some(Component::Normal(_))) {
                    parts.pop();
                } else if parts.is_empty() {
                    parts.push(part);
                }
            }
            other => parts.push(other),
        }
    }
    parts.iter().map(|part| part.as_os_str()).collect()
}

/// A name as Windows opens it: without the dots and spaces at its end.
fn opened_name(name: &std::ffi::OsStr) -> OsString {
    if !cfg!(windows) {
        return name.to_owned();
    }
    match name.to_str() {
        Some(text) => OsString::from(text.trim_end_matches(['.', ' '])),
        None => name.to_owned(),
    }
}

/// The real location of an absolute, normalized path. The longest part of
/// it that exists is resolved by the file system (links, junctions, short
/// names, letter case); what does not exist yet is added as it is written.
pub fn real_path(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut missing: Vec<OsString> = Vec::new();
    loop {
        if let Ok(real) = fs::canonicalize(&existing) {
            let mut real = real;
            for name in missing.iter().rev() {
                real.push(name);
            }
            return real;
        }
        match existing.file_name() {
            Some(name) => {
                let name = opened_name(name);
                if !name.is_empty() {
                    missing.push(name);
                }
                existing.pop();
            }
            // Nothing of the path exists, not even its root.
            None => return path.to_path_buf(),
        }
    }
}

/// The form two paths are compared in: no verbatim prefix, one separator,
/// and on Windows lower case.
pub fn compare_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    if !cfg!(windows) {
        let trimmed = text.trim_end_matches('/');
        return if trimmed.is_empty() {
            "/".into()
        } else {
            trimmed.to_owned()
        };
    }
    let text = text.replace('/', "\\");
    let text = if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{rest}")
    } else if let Some(rest) = text.strip_prefix("\\\\?\\") {
        rest.to_owned()
    } else {
        text
    };
    text.trim_end_matches('\\').to_lowercase()
}

/// A resolved path in the form a user reads and writes: without the
/// verbatim prefix Windows puts before it (`\\?\C:\x` is `C:\x`,
/// `\\?\UNC\server\share` is `\\server\share`). Letter case stays.
pub fn without_verbatim(path: &Path) -> PathBuf {
    if !cfg!(windows) {
        return path.to_path_buf();
    }
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
        PathBuf::from(format!("\\\\{rest}"))
    } else if let Some(rest) = text.strip_prefix("\\\\?\\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// Whether the path with key `path` is `root` or lies below it.
pub fn key_within(path: &str, root: &str) -> bool {
    let separator = if cfg!(windows) { '\\' } else { '/' };
    match path.strip_prefix(root) {
        Some("") => true,
        Some(rest) => rest.starts_with(separator) || root.ends_with(separator),
        None => false,
    }
}

/// Whether `path` is `root` or lies below it, both as they are written.
pub fn is_within(path: &Path, root: &Path) -> bool {
    key_within(&compare_key(path), &compare_key(root))
}

/// Whether a single path component names a Windows reserved device (`CON`,
/// `PRN`, `AUX`, `NUL`, `COM1`..`COM9`, `COM¹`..`COM³`, `LPT1`..`LPT9`,
/// `LPT¹`..`LPT³`, `CONIN$`, `CONOUT$`, `CLOCK$`), including with an
/// extension (`NUL.txt`), trailing dots/spaces (`CON. `) or ADS (`AUX:ads`).
pub fn is_reserved_device_name(name: &str) -> bool {
    let before_ads = name.split(':').next().unwrap_or(name);
    let trimmed = before_ads.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return false;
    }
    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches(' ');
    let upper = stem.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return true;
    }
    upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|rest| {
            let mut chars = rest.chars();
            matches!(
                (chars.next(), chars.next()),
                (Some('1'..='9' | '\u{00b9}' | '\u{00b2}' | '\u{00b3}'), None)
            )
        })
}

fn has_reserved_component(raw: &str, path: &Path) -> bool {
    let in_path = path.components().any(|part| match part {
        Component::Normal(name) => {
            let lossy = name.to_string_lossy();
            lossy.trim_end_matches(['.', ' ']).is_empty() || is_reserved_device_name(&lossy)
        }
        _ => false,
    });
    if in_path {
        return true;
    }
    raw.trim_start()
        .split(['/', '\\'])
        .filter(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .enumerate()
        .any(|(idx, seg)| {
            if idx == 0
                && seg.len() == 2
                && seg.as_bytes()[0].is_ascii_alphabetic()
                && seg.as_bytes()[1] == b':'
            {
                return false;
            }
            seg.trim_end_matches(['.', ' ']).is_empty() || is_reserved_device_name(seg)
        })
}

fn has_ads_component(raw: &str, path: &Path) -> bool {
    let in_path = path.components().any(|part| match part {
        Component::Normal(name) => name.to_string_lossy().contains(':'),
        _ => false,
    });
    if in_path {
        return true;
    }
    let trimmed = raw.trim_start();
    // Drive-relative paths like `C:relative.txt` have `:` at byte index 1 without a slash.
    if trimmed.len() > 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
        && !matches!(trimmed.as_bytes()[2], b'/' | b'\\')
    {
        return false;
    }
    trimmed
        .split(['/', '\\'])
        .filter(|seg| !seg.is_empty())
        .enumerate()
        .any(|(idx, seg)| {
            if idx == 0
                && seg.len() == 2
                && seg.as_bytes()[0].is_ascii_alphabetic()
                && seg.as_bytes()[1] == b':'
            {
                return false;
            }
            seg.contains(':')
        })
}

fn unsupported(raw: &str, path: &Path) -> bool {
    if raw.contains('\0') || !path.is_absolute() {
        return true;
    }
    if !cfg!(windows) {
        return false;
    }
    // Device and verbatim paths skip the name rules of Windows; a colon
    // after the drive names an alternate data stream; reserved device names
    // open kernel character devices instead of files.
    let text = raw.replace('/', "\\");
    text.starts_with("\\\\?\\")
        || text.starts_with("\\\\.\\")
        || has_ads_component(raw, path)
        || has_reserved_component(raw, path)
}

/// Whether `meta` carries `FILE_ATTRIBUTE_REPARSE_POINT` (symlinks, NTFS
/// junctions, mount points, AppExecLinks, etc.).
pub fn is_reparse_point(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Inspects every existing ancestor component from the root down to `path`
/// via `symlink_metadata` and blocks any symlink, junction, or reparse point.
pub fn verify_no_reparse_chain(path: &Path) -> Result<(), FsSecurityError> {
    let clean = without_verbatim(path);
    let mut acc = PathBuf::new();
    for part in clean.components() {
        acc.push(part.as_os_str());
        if matches!(part, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        match fs::symlink_metadata(&acc) {
            Ok(meta) if is_reparse_point(&meta) => {
                return Err(FsSecurityError::ReparsePointBlocked { component: acc });
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(_) => {
                return Err(FsSecurityError::ProtectedPathBlocked {
                    reason: "Ancestor directory metadata could not be verified.",
                });
            }
        }
    }
    Ok(())
}

/// The path `~`, `~\…` or `~/…` stands for; `None` for any other path
/// (`~name` is a file name).
fn from_home(raw: &str, home: &KnownFolders) -> Option<Result<PathBuf, PathError>> {
    let rest = raw.trim_start().strip_prefix('~')?;
    if !rest.is_empty() && !rest.starts_with(separators()) {
        return None;
    }
    let Some(base) = home.home.as_deref() else {
        return Some(Err(PathError::HomeUnknown));
    };
    let mut parts = rest
        .split(separators())
        .filter(|part| !part.is_empty() && *part != ".");
    let mut path = match parts.next() {
        None => return Some(Ok(base.to_owned())),
        Some(first) => {
            let known = [
                ("Desktop", &home.desktop),
                ("Documents", &home.documents),
                ("Downloads", &home.downloads),
            ]
            .into_iter()
            .find(|(name, _)| same_name(first, name))
            .and_then(|(_, folder)| folder.clone());
            known.unwrap_or_else(|| base.join(first))
        }
    };
    path.extend(parts);
    Some(Ok(path))
}

/// Rules 1 to 3: the absolute path a tool path stands for.
pub fn resolve_display(
    raw: &str,
    session_dir: &Path,
    cwd: &Path,
    home: &KnownFolders,
) -> Result<PathBuf, PathError> {
    if raw.trim().is_empty() {
        return Err(PathError::Empty);
    }
    let from_home = from_home(raw, home).transpose()?;
    let expanded = from_home.map(|path| path.to_string_lossy().into_owned());
    let raw = expanded.as_deref().unwrap_or(raw);
    let given = Path::new(raw);
    let first = if given.is_absolute() || given.has_root() {
        None
    } else {
        raw.split(separators())
            .find(|part| !part.is_empty() && *part != ".")
    };
    let display = match first {
        Some(first) if SESSION_SUBDIRS.iter().any(|name| same_name(first, name)) => {
            let joined = normalize(&session_dir.join(given));
            if !is_within(&joined, session_dir) {
                return Err(PathError::EscapesSession(raw.to_owned()));
            }
            joined
        }
        Some(first) if same_name(first, "memory") => return Err(PathError::MemoryUnavailable),
        _ => normalize(&cwd.join(given)),
    };
    if unsupported(raw, &display) {
        return Err(PathError::Unsupported(raw.to_owned()));
    }
    Ok(display)
}

/// Rules 1 to 4.
pub fn resolve(
    raw: &str,
    session_dir: &Path,
    cwd: &Path,
    home: &KnownFolders,
) -> Result<ResolvedPath, PathError> {
    let display = resolve_display(raw, session_dir, cwd, home)?;
    let real = real_path(&display);
    Ok(ResolvedPath { display, real })
}

/// The path of a file inside the session folder relative to it, written
/// with `/`. `None` for a file anywhere else.
pub fn session_relative(real: &Path, session_dir: &Path) -> Option<String> {
    let real_plain = without_verbatim(real);
    let session_plain = without_verbatim(&real_path(session_dir));
    let tail = real_plain.strip_prefix(&session_plain).ok()?;
    let names: Vec<String> = tail
        .components()
        .map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Option<_>>()?;
    (!names.is_empty()).then(|| names.join("/"))
}

/// Resolves a tool path with full KnownFolders support, verifies that every
/// existing ancestor component from the root to the leaf has no
/// `FILE_ATTRIBUTE_REPARSE_POINT`, and returns normalized `display` and
/// verbatim-stripped `real` paths.
pub fn resolve_checked(
    raw: &str,
    session_dir: &Path,
    cwd: &Path,
    home: &KnownFolders,
) -> Result<ResolvedPath, FsSecurityError> {
    let display = match resolve_display(raw, session_dir, cwd, home) {
        Ok(display) => display,
        Err(PathError::Empty) => {
            return Err(FsSecurityError::ProtectedPathBlocked {
                reason: "The path must not be empty.",
            });
        }
        Err(PathError::EscapesSession(escaped)) => {
            return Err(FsSecurityError::PathEscapesJail(escaped));
        }
        Err(PathError::MemoryUnavailable) => {
            return Err(FsSecurityError::ProtectedPathBlocked {
                reason: MEMORY_UNAVAILABLE,
            });
        }
        Err(PathError::HomeUnknown) => {
            return Err(FsSecurityError::ProtectedPathBlocked {
                reason: "The home folder of the user is not known here. Give the absolute path.",
            });
        }
        Err(PathError::Unsupported(unsupported_raw)) => {
            let probe = Path::new(&unsupported_raw);
            if has_reserved_component(&unsupported_raw, probe) {
                return Err(FsSecurityError::ProtectedPathBlocked {
                    reason: "Windows reserved device names are not allowed.",
                });
            }
            if has_ads_component(&unsupported_raw, probe) {
                return Err(FsSecurityError::ProtectedPathBlocked {
                    reason: "NTFS alternate data streams are not allowed.",
                });
            }
            return Err(FsSecurityError::PathEscapesJail(unsupported_raw));
        }
    };
    verify_no_reparse_chain(&display)?;
    let real = without_verbatim(&real_path(&display));
    verify_no_reparse_chain(&real)?;
    Ok(ResolvedPath { display, real })
}

/// 경로의 루트부터 리프까지 모든 현존 컴포넌트에 `FILE_ATTRIBUTE_REPARSE_POINT`가 없음을 검증하고
/// `\\?\` 접두사가 정규화된 실제 경로와 사용자 표시용 경로를 반환한다.
pub fn resolve_jail_checked(
    raw: &str,
    session_dir: &Path,
    cwd: &Path,
    home: Option<&Path>,
) -> Result<ResolvedPath, FsSecurityError> {
    let known = KnownFolders {
        home: home.map(Path::to_path_buf),
        ..KnownFolders::default()
    };
    resolve_checked(raw, session_dir, cwd, &known)
}

/// Kernel-level identity of an opened file or directory handle (volume + index).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileHandleIdentity {
    pub volume: u64,
    pub index_high: u64,
    pub index_low: u64,
}

#[cfg(windows)]
mod win_verified {
    use super::{
        compare_key, has_reserved_component, is_reparse_point, without_verbatim,
        FileHandleIdentity, FsSecurityError, OpenVerifiedError,
    };
    use std::ffi::OsString;
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GETFINALPATHNAMEBYHANDLE_FLAGS, VOLUME_NAME_DOS,
    };

    fn handle_info(file: &File) -> Result<BY_HANDLE_FILE_INFORMATION, FsSecurityError> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `file` remains open for the duration of the call and `info`
        // points to valid writable stack memory.
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(|_| FsSecurityError::HandleIdentityMismatch)?;
        Ok(info)
    }

    pub(super) fn file_handle_identity(file: &File) -> Result<FileHandleIdentity, FsSecurityError> {
        let info = handle_info(file)?;
        Ok(FileHandleIdentity {
            volume: u64::from(info.dwVolumeSerialNumber),
            index_high: u64::from(info.nFileIndexHigh),
            index_low: u64::from(info.nFileIndexLow),
        })
    }

    fn final_path_of_handle(file: &File) -> Result<PathBuf, FsSecurityError> {
        let handle = HANDLE(file.as_raw_handle());
        let mut buffer = vec![0u16; 512];
        loop {
            // SAFETY: `file` remains open and `buffer` is writable for `buffer.len()` u16s.
            let count = unsafe {
                GetFinalPathNameByHandleW(
                    handle,
                    &mut buffer,
                    GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0),
                )
            } as usize;
            if count == 0 || count > 32_768 {
                return Err(FsSecurityError::HandleIdentityMismatch);
            }
            if count < buffer.len() {
                let raw = PathBuf::from(OsString::from_wide(&buffer[..count]));
                return Ok(without_verbatim(&raw));
            }
            buffer.resize(count + 1, 0);
        }
    }

    pub(super) fn open_dir_verified_io(expected_real: &Path) -> Result<File, OpenVerifiedError> {
        let expected_str = expected_real.to_string_lossy();
        if has_reserved_component(&expected_str, expected_real) {
            return Err(OpenVerifiedError::Security(
                FsSecurityError::ProtectedPathBlocked {
                    reason: "Windows reserved device names are not allowed.",
                },
            ));
        }
        // Do NOT include `FILE_SHARE_DELETE`: holding this handle blocks directory
        // rename/deletion (junction swap) while verified file operations proceed.
        let dir = match OpenOptions::new()
            .read(true)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
            .open(expected_real)
        {
            Ok(dir) => dir,
            Err(err) => {
                if let Ok(meta) = fs::symlink_metadata(expected_real) {
                    if is_reparse_point(&meta) {
                        return Err(OpenVerifiedError::Security(
                            FsSecurityError::HandleIdentityMismatch,
                        ));
                    }
                }
                return Err(OpenVerifiedError::Io(err));
            }
        };
        let info = handle_info(&dir).map_err(OpenVerifiedError::Security)?;
        let attrs = info.dwFileAttributes;
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(OpenVerifiedError::Security(
                FsSecurityError::HandleIdentityMismatch,
            ));
        }
        if attrs & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
            return Err(OpenVerifiedError::Io(io::Error::new(
                io::ErrorKind::NotADirectory,
                "not a directory",
            )));
        }
        let final_path = final_path_of_handle(&dir).map_err(OpenVerifiedError::Security)?;
        if compare_key(&final_path) != compare_key(expected_real) {
            return Err(OpenVerifiedError::Security(
                FsSecurityError::HandleIdentityMismatch,
            ));
        }
        Ok(dir)
    }

    fn verify_opened_regular_file(
        file: &File,
        expected_real: &Path,
    ) -> Result<(), OpenVerifiedError> {
        let info = handle_info(file).map_err(OpenVerifiedError::Security)?;
        let attrs = info.dwFileAttributes;
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(OpenVerifiedError::Security(
                FsSecurityError::HandleIdentityMismatch,
            ));
        }
        if attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
            return Err(OpenVerifiedError::Io(io::Error::new(
                io::ErrorKind::IsADirectory,
                "is a directory",
            )));
        }
        if info.nNumberOfLinks > 1 {
            return Err(OpenVerifiedError::Security(
                FsSecurityError::ProtectedPathBlocked {
                    reason: "Hardlinks are blocked by security policy.",
                },
            ));
        }
        let final_path = final_path_of_handle(file).map_err(OpenVerifiedError::Security)?;
        if compare_key(&final_path) != compare_key(expected_real) {
            return Err(OpenVerifiedError::Security(
                FsSecurityError::HandleIdentityMismatch,
            ));
        }
        Ok(())
    }

    pub(super) fn open_verified_io_with_share(
        expected_real: &Path,
        write: bool,
        create_new: bool,
        truncate: bool,
        custom_share: Option<u32>,
    ) -> Result<File, OpenVerifiedError> {
        let expected_str = expected_real.to_string_lossy();
        if has_reserved_component(&expected_str, expected_real) {
            return Err(OpenVerifiedError::Security(
                FsSecurityError::ProtectedPathBlocked {
                    reason: "Windows reserved device names are not allowed.",
                },
            ));
        }
        // Hold and verify the immediate parent directory before touching the leaf so a
        // swapped ancestor junction never allows even an empty file creation.
        let _parent_guard = match expected_real
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            Some(parent) => Some(open_dir_verified_io(parent)?),
            None => None,
        };

        let mut opts = OpenOptions::new();
        if write {
            opts.write(true);
            if create_new {
                opts.create_new(true);
            } else if truncate {
                opts.truncate(true);
            } else {
                opts.read(true);
            }
        } else {
            opts.read(true);
        }
        if let Some(share) = custom_share {
            opts.share_mode(share);
        }
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);

        let file = match opts.open(expected_real) {
            Ok(file) => file,
            Err(err) => {
                if let Ok(meta) = fs::symlink_metadata(expected_real) {
                    if is_reparse_point(&meta) {
                        return Err(OpenVerifiedError::Security(
                            FsSecurityError::HandleIdentityMismatch,
                        ));
                    }
                    if meta.is_dir() {
                        let kind = if create_new {
                            io::ErrorKind::AlreadyExists
                        } else {
                            io::ErrorKind::IsADirectory
                        };
                        return Err(OpenVerifiedError::Io(io::Error::new(kind, "is a directory")));
                    }
                }
                return Err(OpenVerifiedError::Io(err));
            }
        };

        if let Err(err) = verify_opened_regular_file(&file, expected_real) {
            drop(file);
            if create_new {
                let _ = fs::remove_file(expected_real);
            }
            return Err(err);
        }
        Ok(file)
    }

    pub(super) fn open_verified_io(
        expected_real: &Path,
        write: bool,
        create_new: bool,
        truncate: bool,
    ) -> Result<File, OpenVerifiedError> {
        open_verified_io_with_share(expected_real, write, create_new, truncate, None)
    }

    pub(super) fn open_verified_read_pinned_io(
        expected_real: &Path,
    ) -> Result<File, OpenVerifiedError> {
        open_verified_io_with_share(expected_real, false, false, false, Some(FILE_SHARE_READ.0))
    }
}

#[cfg(not(windows))]
mod unix_verified {
    use super::{
        compare_key, is_reparse_point, verify_no_reparse_chain, FileHandleIdentity,
        FsSecurityError, OpenVerifiedError,
    };
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::path::Path;

    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "powerpc",
            target_arch = "powerpc64"
        )
    ))]
    const O_NOFOLLOW_FLAG: i32 = 0o100000;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "sparc",
            target_arch = "sparc64"
        )
    ))]
    const O_NOFOLLOW_FLAG: i32 = 0x20000;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        not(any(
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "sparc",
            target_arch = "sparc64"
        ))
    ))]
    const O_NOFOLLOW_FLAG: i32 = 0o400000;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    const O_NOFOLLOW_FLAG: i32 = 0x0100;
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    )))]
    const O_NOFOLLOW_FLAG: i32 = 0;

    pub(super) fn file_handle_identity(file: &File) -> Result<FileHandleIdentity, FsSecurityError> {
        use std::os::unix::fs::MetadataExt;
        let meta = file
            .metadata()
            .map_err(|_| FsSecurityError::HandleIdentityMismatch)?;
        Ok(FileHandleIdentity {
            volume: meta.dev(),
            index_high: 0,
            index_low: meta.ino(),
        })
    }

    pub(super) fn open_dir_verified_io(expected_real: &Path) -> Result<File, OpenVerifiedError> {
        use std::os::unix::fs::OpenOptionsExt;
        verify_no_reparse_chain(expected_real)
            .map_err(|_| OpenVerifiedError::Security(FsSecurityError::HandleIdentityMismatch))?;
        let meta = fs::symlink_metadata(expected_real).map_err(OpenVerifiedError::Io)?;
        if is_reparse_point(&meta) {
            return Err(OpenVerifiedError::Security(
                FsSecurityError::HandleIdentityMismatch,
            ));
        }
        if !meta.is_dir() {
            return Err(OpenVerifiedError::Io(io::Error::new(
                io::ErrorKind::NotADirectory,
                "not a directory",
            )));
        }
        let mut opts = OpenOptions::new();
        opts.read(true);
        if O_NOFOLLOW_FLAG != 0 {
            opts.custom_flags(O_NOFOLLOW_FLAG);
        }
        opts.open(expected_real).map_err(OpenVerifiedError::Io)
    }

    pub(super) fn open_verified_io(
        expected_real: &Path,
        write: bool,
        create_new: bool,
        truncate: bool,
    ) -> Result<File, OpenVerifiedError> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        if let Some(parent) = expected_real.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = open_dir_verified_io(parent)?;
        }
        if let Ok(meta) = fs::symlink_metadata(expected_real) {
            if is_reparse_point(&meta) {
                return Err(OpenVerifiedError::Security(
                    FsSecurityError::HandleIdentityMismatch,
                ));
            }
            if meta.is_dir() {
                let kind = if create_new {
                    io::ErrorKind::AlreadyExists
                } else {
                    io::ErrorKind::IsADirectory
                };
                return Err(OpenVerifiedError::Io(io::Error::new(kind, "is a directory")));
            }
        }
        let mut opts = OpenOptions::new();
        if write {
            opts.write(true);
            if create_new {
                opts.create_new(true);
            } else if truncate {
                opts.truncate(true);
            } else {
                opts.read(true);
            }
        } else {
            opts.read(true);
        }
        if O_NOFOLLOW_FLAG != 0 {
            opts.custom_flags(O_NOFOLLOW_FLAG);
        }
        let file = opts.open(expected_real).map_err(OpenVerifiedError::Io)?;
        let cleanup = || {
            if create_new {
                let _ = fs::remove_file(expected_real);
            }
        };
        let meta = match file.metadata() {
            Ok(meta) => meta,
            Err(err) => {
                drop(file);
                cleanup();
                return Err(OpenVerifiedError::Io(err));
            }
        };
        if meta.is_dir() {
            drop(file);
            cleanup();
            return Err(OpenVerifiedError::Io(io::Error::new(
                io::ErrorKind::IsADirectory,
                "is a directory",
            )));
        }
        if meta.nlink() > 1 {
            drop(file);
            cleanup();
            return Err(OpenVerifiedError::Security(
                FsSecurityError::ProtectedPathBlocked {
                    reason: "Hardlinks are blocked by security policy.",
                },
            ));
        }
        let real = match fs::canonicalize(expected_real) {
            Ok(real) => real,
            Err(_) => {
                drop(file);
                cleanup();
                return Err(OpenVerifiedError::Security(
                    FsSecurityError::HandleIdentityMismatch,
                ));
            }
        };
        if compare_key(&real) != compare_key(expected_real) {
            drop(file);
            cleanup();
            return Err(OpenVerifiedError::Security(
                FsSecurityError::HandleIdentityMismatch,
            ));
        }
        Ok(file)
    }

    pub(super) fn open_verified_read_pinned_io(
        expected_real: &Path,
    ) -> Result<File, OpenVerifiedError> {
        open_verified_io(expected_real, false, false, false)
    }
}

fn map_open_io_error(error: OpenVerifiedError) -> FsSecurityError {
    match error {
        OpenVerifiedError::Security(sec) => sec,
        OpenVerifiedError::Io(err) => match err.kind() {
            io::ErrorKind::NotFound => FsSecurityError::ProtectedPathBlocked {
                reason: "Target file or parent directory does not exist.",
            },
            io::ErrorKind::AlreadyExists => FsSecurityError::ProtectedPathBlocked {
                reason: "Target file already exists.",
            },
            io::ErrorKind::PermissionDenied => FsSecurityError::ProtectedPathBlocked {
                reason: "Permission denied while opening target file.",
            },
            _ => FsSecurityError::ProtectedPathBlocked {
                reason: "Target file could not be opened safely.",
            },
        },
    }
}

/// Returns the kernel volume + file index identity of an open handle.
pub fn file_handle_identity(file: &File) -> Result<FileHandleIdentity, FsSecurityError> {
    #[cfg(windows)]
    {
        win_verified::file_handle_identity(file)
    }
    #[cfg(not(windows))]
    {
        unix_verified::file_handle_identity(file)
    }
}

/// Opens a regular file for reading while pinning it against concurrent writes,
/// deletes, or renames (`FILE_SHARE_READ` only on Windows).
pub fn open_verified_read_pinned_io(expected_real: &Path) -> Result<File, OpenVerifiedError> {
    #[cfg(windows)]
    {
        win_verified::open_verified_read_pinned_io(expected_real)
    }
    #[cfg(not(windows))]
    {
        unix_verified::open_verified_read_pinned_io(expected_real)
    }
}

/// Creates missing directories along `target_dir` one component at a time
/// without `fs::create_dir_all`, verifying at every step that the component is
/// a genuine directory and not a symlink, junction, or reparse point. Returns
/// the verified handle to `target_dir`.
pub fn ensure_verified_dir_chain(target_dir: &Path) -> Result<File, OpenVerifiedError> {
    let clean = without_verbatim(target_dir);
    let clean_str = clean.to_string_lossy();
    if has_reserved_component(&clean_str, &clean) {
        return Err(OpenVerifiedError::Security(
            FsSecurityError::ProtectedPathBlocked {
                reason: "Windows reserved device names are not allowed.",
            },
        ));
    }
    if has_ads_component(&clean_str, &clean) {
        return Err(OpenVerifiedError::Security(
            FsSecurityError::ProtectedPathBlocked {
                reason: "NTFS alternate data streams are not allowed.",
            },
        ));
    }
    let mut acc = PathBuf::new();
    let mut last_guard: Option<File> = None;
    for part in clean.components() {
        acc.push(part.as_os_str());
        if matches!(part, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        match fs::symlink_metadata(&acc) {
            Ok(meta) => {
                if is_reparse_point(&meta) {
                    return Err(OpenVerifiedError::Security(
                        FsSecurityError::ReparsePointBlocked { component: acc },
                    ));
                }
                if !meta.is_dir() {
                    return Err(OpenVerifiedError::Io(io::Error::new(
                        io::ErrorKind::NotADirectory,
                        "ancestor component is not a directory",
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => match fs::create_dir(&acc) {
                Ok(()) => {}
                Err(create_err) if create_err.kind() == io::ErrorKind::AlreadyExists => {
                    let meta = fs::symlink_metadata(&acc).map_err(OpenVerifiedError::Io)?;
                    if is_reparse_point(&meta) {
                        return Err(OpenVerifiedError::Security(
                            FsSecurityError::ReparsePointBlocked { component: acc },
                        ));
                    }
                    if !meta.is_dir() {
                        return Err(OpenVerifiedError::Io(io::Error::new(
                            io::ErrorKind::NotADirectory,
                            "ancestor component is not a directory",
                        )));
                    }
                }
                Err(create_err) => return Err(OpenVerifiedError::Io(create_err)),
            },
            Err(err) => return Err(OpenVerifiedError::Io(err)),
        }
        // Keep the previous parent guard alive until the child directory handle is verified.
        let next_guard = open_dir_verified_no_reparse_io(&acc)?;
        last_guard = Some(next_guard);
    }
    match last_guard {
        Some(dir) => Ok(dir),
        None => open_dir_verified_no_reparse_io(&clean),
    }
}

/// Internal/tool entry point returning rich I/O errors alongside `FsSecurityError`.
pub fn open_verified_no_reparse_io(
    expected_real: &Path,
    write: bool,
    create_new: bool,
) -> Result<File, OpenVerifiedError> {
    #[cfg(windows)]
    {
        win_verified::open_verified_io(expected_real, write, create_new, false)
    }
    #[cfg(not(windows))]
    {
        unix_verified::open_verified_io(expected_real, write, create_new, false)
    }
}

/// Opens a directory handle without following reparse points and verifies its
/// final kernel path matches `expected_real`.
pub fn open_dir_verified_no_reparse_io(expected_real: &Path) -> Result<File, OpenVerifiedError> {
    #[cfg(windows)]
    {
        win_verified::open_dir_verified_io(expected_real)
    }
    #[cfg(not(windows))]
    {
        unix_verified::open_dir_verified_io(expected_real)
    }
}

/// Opens a directory handle without following reparse points and verifies its
/// final kernel path matches `expected_real`.
pub fn open_dir_verified_no_reparse(expected_real: &Path) -> Result<File, FsSecurityError> {
    open_dir_verified_no_reparse_io(expected_real).map_err(map_open_io_error)
}

/// Windows에서 `FILE_FLAG_OPEN_REPARSE_POINT`로 파일을 열고,
/// 열린 핸들의 `GetFinalPathNameByHandleW` 결과 및 `BY_HANDLE_FILE_INFORMATION`에
/// Reparse 속성이 없으며 `expected_real`과 정확히 일치하는지 검증한다 (TOCTOU 원천 차단).
pub fn open_verified_no_reparse(
    expected_real: &Path,
    write: bool,
    create_new: bool,
) -> Result<File, FsSecurityError> {
    open_verified_no_reparse_io(expected_real, write, create_new).map_err(map_open_io_error)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::agent_rt::permission::NO_KNOWN_FOLDERS;
    use crate::agent_rt::test_support::TestDir;

    struct Folders {
        _root: TestDir,
        session: PathBuf,
        cwd: PathBuf,
    }

    fn folders() -> Folders {
        let root = TestDir::new();
        let session = root.path().join("sessions").join("2026-11-13_s");
        let cwd = root.path().join("projects").join("p");
        for dir in [
            session.join("artifacts"),
            session.join("attachments"),
            session.join("tmp"),
            cwd.clone(),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        Folders {
            _root: root,
            session,
            cwd,
        }
    }

    /// `~` (docs/CEF_REALUSE_CHECK.md, 2.1).
    #[test]
    fn a_path_from_the_home_folder_is_the_folder_of_the_user() {
        let folders = folders();
        let base = folders.cwd.parent().unwrap().join("user");
        let home = KnownFolders {
            home: Some(base.clone()),
            desktop: Some(base.join("OneDrive").join("Desktop")),
            documents: Some(base.join("Docs")),
            downloads: None,
        };
        let resolve = |raw: &str| resolve_display(raw, &folders.session, &folders.cwd, &home);
        assert_eq!(resolve("~").unwrap(), base);
        assert_eq!(resolve("~/").unwrap(), base);
        assert_eq!(
            resolve("~/notes/a.txt").unwrap(),
            base.join("notes").join("a.txt")
        );
        // The known folders wherever they are, whatever the letter case on
        // Windows; one that is not known is the folder of that name at home.
        assert_eq!(
            resolve("~/Desktop/a.txt").unwrap(),
            base.join("OneDrive").join("Desktop").join("a.txt")
        );
        assert_eq!(resolve("~/Documents").unwrap(), base.join("Docs"));
        assert_eq!(
            resolve("~/Downloads/x.zip").unwrap(),
            base.join("Downloads").join("x.zip")
        );
        if cfg!(windows) {
            assert_eq!(
                resolve("~\\desktop\\a.txt").unwrap(),
                base.join("OneDrive").join("Desktop").join("a.txt")
            );
        }
        // `..` is resolved like in any path, and a session name after `~`
        // is not the session folder.
        assert_eq!(resolve("~/a/../b").unwrap(), base.join("b"));
        assert_eq!(resolve("~/tmp/x").unwrap(), base.join("tmp").join("x"));
        // `~name` and a `~` further in are file names.
        assert_eq!(
            resolve("~notes.txt").unwrap(),
            folders.cwd.join("~notes.txt")
        );
        assert_eq!(
            resolve("a/~/b").unwrap(),
            folders.cwd.join("a").join("~").join("b")
        );
        // Without a home folder the path is refused, not taken from the
        // working directory.
        for raw in ["~", "~/a.txt"] {
            assert_eq!(
                resolve_display(raw, &folders.session, &folders.cwd, &NO_KNOWN_FOLDERS),
                Err(PathError::HomeUnknown)
            );
        }
    }

    #[test]
    fn rule_1_session_folders_resolve_inside_the_session_and_cannot_escape() {
        let folders = folders();
        let resolve =
            |raw: &str| resolve_display(raw, &folders.session, &folders.cwd, &NO_KNOWN_FOLDERS);
        assert_eq!(
            resolve("artifacts/note.txt").unwrap(),
            folders.session.join("artifacts").join("note.txt")
        );
        assert_eq!(
            resolve("./tmp/a/../b.txt").unwrap(),
            folders.session.join("tmp").join("b.txt")
        );
        assert_eq!(
            resolve("attachments").unwrap(),
            folders.session.join("attachments")
        );
        // Moving between the three folders stays inside the session.
        assert_eq!(
            resolve("tmp/../artifacts/x").unwrap(),
            folders.session.join("artifacts").join("x")
        );
        for raw in [
            "artifacts/../../other/x.txt",
            "tmp/../..",
            "attachments/../../../../x",
        ] {
            assert_eq!(
                resolve(raw).unwrap_err().to_string(),
                format!("Path \"{raw}\" escapes the session directory")
            );
        }
        // The session folder itself is not outside of it.
        assert_eq!(resolve("tmp/..").unwrap(), folders.session);
        // A name that only starts like a session folder is an ordinary one.
        assert_eq!(
            resolve("artifacts2/x").unwrap(),
            folders.cwd.join("artifacts2").join("x")
        );
        if cfg!(windows) {
            assert_eq!(
                resolve("Artifacts\\Note.txt").unwrap(),
                folders.session.join("Artifacts").join("Note.txt")
            );
            assert!(resolve("TMP\\..\\..\\x").is_err());
        }
    }

    #[test]
    fn rule_2_memory_paths_are_not_available_yet() {
        let folders = folders();
        for raw in ["memory", "memory/USER.md", "./memory/a/b"] {
            assert_eq!(
                resolve_display(raw, &folders.session, &folders.cwd, &NO_KNOWN_FOLDERS)
                    .unwrap_err()
                    .to_string(),
                "Memory is not available yet."
            );
        }
        assert!(resolve_display(
            "memory.txt",
            &folders.session,
            &folders.cwd,
            &NO_KNOWN_FOLDERS
        )
        .is_ok());
        assert!(resolve_display(
            "notes/memory",
            &folders.session,
            &folders.cwd,
            &NO_KNOWN_FOLDERS
        )
        .is_ok());
    }

    #[test]
    fn rule_3_other_relative_paths_use_the_working_directory_and_absolute_ones_stay() {
        let folders = folders();
        let resolve =
            |raw: &str| resolve_display(raw, &folders.session, &folders.cwd, &NO_KNOWN_FOLDERS);
        assert_eq!(resolve("a.txt").unwrap(), folders.cwd.join("a.txt"));
        assert_eq!(
            resolve("src/../docs/./a.md").unwrap(),
            folders.cwd.join("docs").join("a.md")
        );
        // Leaving the working directory is a matter for the permission check.
        assert_eq!(
            resolve("../q/a.txt").unwrap(),
            folders.cwd.parent().unwrap().join("q").join("a.txt")
        );
        let absolute = folders.session.join("artifacts").join("abs.txt");
        assert_eq!(resolve(absolute.to_str().unwrap()).unwrap(), absolute);
        // An absolute path into the session may not be reached with `..`
        // tricks either: it is normalized like any other.
        let through = folders.cwd.join("..").join("p").join("z.txt");
        assert_eq!(
            resolve(through.to_str().unwrap()).unwrap(),
            folders.cwd.join("z.txt")
        );
        assert_eq!(resolve("  ").unwrap_err(), PathError::Empty);
        assert!(matches!(
            resolve("a\0b").unwrap_err(),
            PathError::Unsupported(_)
        ));
        if cfg!(windows) {
            let forward = folders.cwd.to_str().unwrap().replace('\\', "/") + "/f.txt";
            assert_eq!(resolve(&forward).unwrap(), folders.cwd.join("f.txt"));
            for raw in [
                "\\\\?\\C:\\Windows\\win.ini",
                "\\\\.\\C:\\Windows\\win.ini",
                "secret.txt:stream",
                "C:relative.txt",
            ] {
                assert!(
                    matches!(resolve(raw), Err(PathError::Unsupported(_))),
                    "{raw}"
                );
            }
        }
    }

    #[test]
    fn rule_4_the_real_path_resolves_what_exists_and_keeps_what_does_not() {
        let folders = folders();
        let file = folders.cwd.join("Real.txt");
        fs::write(&file, b"x").unwrap();
        let canonical = fs::canonicalize(&file).unwrap();
        assert_eq!(real_path(&file), canonical);

        // A path that does not exist yet hangs below its nearest real parent.
        let missing = folders.cwd.join("new").join("deep").join("file.txt");
        let real = real_path(&missing);
        assert_eq!(
            real,
            fs::canonicalize(&folders.cwd)
                .unwrap()
                .join("new")
                .join("deep")
                .join("file.txt")
        );
        assert!(is_within(&real, &fs::canonicalize(&folders.cwd).unwrap()));

        let resolved = resolve(
            "Real.txt",
            &folders.session,
            &folders.cwd,
            &NO_KNOWN_FOLDERS,
        )
        .unwrap();
        assert_eq!(resolved.display, file);
        assert_eq!(resolved.real, canonical);

        if cfg!(windows) {
            // Letter case and the kind of separator do not make another file.
            let shouted = file.to_str().unwrap().to_uppercase().replace('\\', "/");
            assert_eq!(real_path(Path::new(&shouted)), canonical);
            assert_eq!(compare_key(Path::new(&shouted)), compare_key(&file),);
            assert_eq!(compare_key(&canonical), compare_key(&file));
            // Windows opens `name.` and `name ` as `name`.
            let dotted = folders.cwd.join("new").join("secret.dpapi. .");
            assert_eq!(
                real_path(&dotted).file_name().unwrap().to_str().unwrap(),
                "secret.dpapi"
            );
        }
    }

    #[test]
    fn within_compares_whole_names() {
        let root = Path::new(if cfg!(windows) {
            "C:\\data\\ai"
        } else {
            "/data/ai"
        });
        let join = |tail: &str| root.join(tail);
        assert!(is_within(root, root));
        assert!(is_within(&join("a"), root));
        assert!(is_within(&join("a").join("b.txt"), root));
        assert!(!is_within(root.parent().unwrap(), root));
        let sibling = PathBuf::from(format!("{}-other", root.display()));
        assert!(!is_within(&sibling, root));
        if cfg!(windows) {
            assert!(is_within(Path::new("c:/DATA/AI/x"), root));
            assert!(is_within(Path::new("\\\\?\\C:\\data\\ai\\x"), root));
            assert!(is_within(Path::new("C:\\x"), Path::new("C:\\")));
            for (resolved, plain) in [
                ("\\\\?\\C:\\Data\\Out", "C:\\Data\\Out"),
                ("\\\\?\\UNC\\server\\share\\a", "\\\\server\\share\\a"),
                ("C:\\Data\\Out", "C:\\Data\\Out"),
            ] {
                assert_eq!(without_verbatim(Path::new(resolved)), Path::new(plain));
            }
        }
    }

    #[test]
    fn a_session_file_is_named_relative_to_the_session() {
        let folders = folders();
        let file = folders
            .session
            .join("artifacts")
            .join("sub")
            .join("Note.txt");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"x").unwrap();
        assert_eq!(
            session_relative(&real_path(&file), &folders.session).as_deref(),
            Some("artifacts/sub/Note.txt")
        );
        assert_eq!(
            session_relative(&real_path(&folders.cwd.join("a.txt")), &folders.session),
            None
        );
        assert_eq!(
            session_relative(&real_path(&folders.session), &folders.session),
            None
        );
    }

    #[cfg(windows)]
    pub(crate) fn create_ntfs_junction(link: &Path, target: &Path) {
        let output = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("spawn cmd mklink /J");
        assert!(
            output.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn windows_reserved_device_names_are_rejected_in_every_component() {
        for reserved in [
            "CON",
            "prn",
            "Aux",
            "NUL",
            "COM1",
            "COM9",
            "COM\u{00b9}",
            "COM\u{00b2}",
            "COM\u{00b3}",
            "LPT1",
            "lpt9",
            "LPT\u{00b9}",
            "CONIN$",
            "conout$",
            "CLOCK$",
            "NUL.txt",
            "con .json",
            "aux. . ",
            "lpt4:ads",
        ] {
            assert!(is_reserved_device_name(reserved), "{reserved}");
        }
        for ordinary in [
            "console.rs",
            "prn_log.txt",
            "auxiliary.md",
            "nullable.ts",
            "COM10",
            "COM0",
            "LPT10",
            "clock",
            "conin",
        ] {
            assert!(!is_reserved_device_name(ordinary), "{ordinary}");
        }

        if cfg!(windows) {
            let folders = folders();
            for raw in [
                "CON",
                "artifacts/NUL.txt",
                "sub/COM1/note.md",
                "LPT9.log",
                "CONIN$",
                "CONOUT$.txt",
                "CLOCK$",
                "NUL/../escape.txt",
                "...",
            ] {
                assert!(
                    matches!(
                        resolve_display(raw, &folders.session, &folders.cwd, &NO_KNOWN_FOLDERS),
                        Err(PathError::Unsupported(_))
                    ),
                    "{raw}"
                );
                assert_eq!(
                    resolve_jail_checked(raw, &folders.session, &folders.cwd, None),
                    Err(FsSecurityError::ProtectedPathBlocked {
                        reason: "Windows reserved device names are not allowed.",
                    }),
                    "{raw}"
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn resolve_jail_checked_blocks_reparse_ancestors_and_leaf_junctions() {
        let folders = folders();
        let secret = folders._root.path().join("secret_vault");
        fs::create_dir_all(&secret).unwrap();
        fs::write(secret.join("credentials.json"), b"top-secret").unwrap();

        let junction = folders.cwd.join("linked_dir");
        create_ntfs_junction(&junction, &secret);

        // Leaf junction itself is blocked.
        let leaf_err =
            resolve_jail_checked("linked_dir", &folders.session, &folders.cwd, None).unwrap_err();
        assert_eq!(
            leaf_err,
            FsSecurityError::ReparsePointBlocked {
                component: junction.clone(),
            }
        );

        // Traversing through an ancestor junction to an existing or new child is blocked.
        for subpath in ["linked_dir/credentials.json", "linked_dir/new_sub/out.txt"] {
            let err =
                resolve_jail_checked(subpath, &folders.session, &folders.cwd, None).unwrap_err();
            assert_eq!(
                err,
                FsSecurityError::ReparsePointBlocked {
                    component: junction.clone(),
                },
                "{subpath}"
            );
        }

        // Clean remove of the junction itself without deleting `secret`.
        fs::remove_dir(&junction).unwrap();
        assert!(secret.join("credentials.json").is_file());
    }

    #[cfg(windows)]
    #[test]
    fn open_verified_no_reparse_blocks_toctou_junction_swap_without_touching_target() {
        use std::io::Write;

        let folders = folders();
        let secret = folders._root.path().join("claude_secret");
        fs::create_dir_all(&secret).unwrap();
        fs::write(secret.join("credentials.json"), b"plain-token").unwrap();

        let out_dir = folders.cwd.join("out");
        fs::create_dir_all(&out_dir).unwrap();
        fs::write(out_dir.join("credentials.json"), b"harmless").unwrap();

        // Phase 1 (before approval): ordinary folder passes `resolve_jail_checked`.
        let approved_read = resolve_jail_checked(
            "out/credentials.json",
            &folders.session,
            &folders.cwd,
            None,
        )
        .unwrap();
        let approved_write =
            resolve_jail_checked("out/planted.txt", &folders.session, &folders.cwd, None).unwrap();

        // Normal verified open succeeds while `out` is still a real folder.
        let ok_file = open_verified_no_reparse(&approved_read.real, false, false).unwrap();
        drop(ok_file);

        // Attacker swaps `out` with an NTFS junction pointing to `claude_secret` during approval TTL!
        fs::remove_dir_all(&out_dir).unwrap();
        create_ntfs_junction(&out_dir, &secret);

        // Phase 2 (live open): both read and create_new write are blocked with HandleIdentityMismatch!
        assert_eq!(
            open_verified_no_reparse(&approved_read.real, false, false).unwrap_err(),
            FsSecurityError::HandleIdentityMismatch
        );
        assert_eq!(
            open_verified_no_reparse(&approved_write.real, true, true).unwrap_err(),
            FsSecurityError::HandleIdentityMismatch
        );

        // Zero bytes touched or created inside `claude_secret`!
        assert!(!secret.join("planted.txt").exists());
        assert_eq!(
            fs::read_to_string(secret.join("credentials.json")).unwrap(),
            "plain-token"
        );

        // Clean up junction before TestDir Drop.
        fs::remove_dir(&out_dir).unwrap();

        // Verified write on a legitimate new file works and persists.
        let clean_target = folders.session.join("artifacts").join("safe.txt");
        let mut created = open_verified_no_reparse(&clean_target, true, true).unwrap();
        created.write_all(b"verified").unwrap();
        created.sync_all().unwrap();
        drop(created);
        assert_eq!(fs::read_to_string(&clean_target).unwrap(), "verified");
    }

    #[test]
    fn open_verified_no_reparse_blocks_ntfs_hardlinks_for_read_and_write() {
        let folders = folders();
        let secret = folders._root.path().join("outside_secret.txt");
        fs::write(&secret, b"sensitive-payload").unwrap();

        let hardlink = folders.cwd.join("innocent.txt");
        if fs::hard_link(&secret, &hardlink).is_err() {
            // Only possible on non-NTFS volumes; `$env:TMP` in CI/dev is NTFS.
            return;
        }

        for write_flag in [false, true] {
            let err = open_verified_no_reparse(&hardlink, write_flag, false).unwrap_err();
            assert_eq!(
                err,
                FsSecurityError::ProtectedPathBlocked {
                    reason: "Hardlinks are blocked by security policy.",
                },
                "write={write_flag}"
            );
        }
        assert_eq!(fs::read(&secret).unwrap(), b"sensitive-payload");
    }

    #[cfg(windows)]
    #[test]
    fn ensure_verified_dir_chain_blocks_ancestor_junction_and_pins_directory() {
        let folders = folders();
        let outside = folders._root.path().join("outside_vault");
        fs::create_dir_all(&outside).unwrap();

        let junc = folders.cwd.join("sneaky_parent");
        create_ntfs_junction(&junc, &outside);

        let nested = junc.join("sub").join("leaf");
        let err = ensure_verified_dir_chain(&nested).unwrap_err();
        assert!(
            matches!(
                err,
                OpenVerifiedError::Security(FsSecurityError::ReparsePointBlocked { .. })
            ),
            "{err:?}"
        );
        assert!(!outside.join("sub").exists());
        fs::remove_dir(&junc).unwrap();

        // Legitimate nested chain succeeds and its returned handle blocks rename while held.
        let safe_chain = folders.cwd.join("a").join("b");
        let guard = ensure_verified_dir_chain(&safe_chain).unwrap();
        let renamed = folders.cwd.join("a").join("b_swapped");
        assert!(
            fs::rename(&safe_chain, &renamed).is_err(),
            "held verified dir handle must prevent directory rename/swap"
        );
        drop(guard);
    }
}
