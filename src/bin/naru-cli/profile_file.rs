//! Opens existing profile files through checked directories without blocking atomic writes.

use std::{
    fs::{self, File, Metadata, OpenOptions},
    io,
    path::{Path, PathBuf},
};

/// The caller has already chosen the family (MSI, or an explicit profile path).
pub(super) fn select_member(
    family: &naru_browser::profile_family::Family,
    member: Option<&str>,
    use_family_default: bool,
) -> Result<(String, PathBuf), String> {
    if member.is_none() && use_family_default {
        if let Some(target) = family.default_cli_member()? {
            return Ok(target);
        }
    }
    family.member_for_read(member)
}

fn unsafe_path(subject: &str, path: &Path) -> String {
    format!(
        "{subject} 경로에 링크가 있거나 형식이 올바르지 않습니다 ({}).",
        path.display()
    )
}

pub(super) fn read_error(subject: &str, path: &Path, error: io::Error) -> String {
    format!("{subject}을 읽지 못했습니다 ({}). {error}", path.display())
}

fn is_link(metadata: &Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return true;
        }
    }
    false
}

fn plain_metadata(subject: &str, path: &Path) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !is_link(&metadata) => Ok(Some(metadata)),
        Ok(_) => Err(unsafe_path(subject, path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(read_error(subject, path, error)),
    }
}

pub(super) fn open(
    profile: &Path,
    folders: &[&str],
    name: &str,
    subject: &str,
) -> Result<Option<(File, PathBuf)>, String> {
    let Some(metadata) = plain_metadata(subject, profile)? else {
        return Ok(None);
    };
    if !metadata.is_dir() {
        return Err(unsafe_path(subject, profile));
    }
    let mut path = profile
        .canonicalize()
        .map_err(|error| read_error(subject, profile, error))?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
        };
        let initial_dir = hold_directory(subject, profile)?;
        let canon_dir = hold_directory(subject, &path)?;
        let mut init_info = BY_HANDLE_FILE_INFORMATION::default();
        let mut canon_info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe {
            GetFileInformationByHandle(HANDLE(initial_dir.as_raw_handle()), &mut init_info)
                .map_err(|err| read_error(subject, profile, io::Error::from_raw_os_error(err.code().0)))?;
            GetFileInformationByHandle(HANDLE(canon_dir.as_raw_handle()), &mut canon_info)
                .map_err(|err| read_error(subject, &path, io::Error::from_raw_os_error(err.code().0)))?;
        }
        if init_info.dwVolumeSerialNumber != canon_info.dwVolumeSerialNumber
            || init_info.nFileIndexHigh != canon_info.nFileIndexHigh
            || init_info.nFileIndexLow != canon_info.nFileIndexLow
        {
            return Err(unsafe_path(subject, profile));
        }
    }
    #[cfg(windows)]
    let mut held = Vec::new();
    for folder in std::iter::once(None).chain(folders.iter().copied().map(Some)) {
        if let Some(folder) = folder {
            path.push(folder);
        }
        let Some(metadata) = plain_metadata(subject, &path)? else {
            return Ok(None);
        };
        if !metadata.is_dir() {
            return Err(unsafe_path(subject, &path));
        }
        #[cfg(windows)]
        held.push(hold_directory(subject, &path)?);
    }
    path.push(name);
    let Some(metadata) = plain_metadata(subject, &path)? else {
        return Ok(None);
    };
    if !metadata.is_file() {
        return Err(unsafe_path(subject, &path));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        // Keep the default delete sharing so atomic writers can replace this file.
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    let file = match options.open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(read_error(subject, &path, error)),
    };
    let opened = file
        .metadata()
        .map_err(|error| read_error(subject, &path, error))?;
    if !opened.is_file() || is_link(&opened) {
        return Err(unsafe_path(subject, &path));
    }
    #[cfg(not(windows))]
    if path
        .canonicalize()
        .map_err(|error| read_error(subject, &path, error))?
        != path
    {
        return Err(unsafe_path(subject, &path));
    }
    Ok(Some((file, path)))
}

#[cfg(windows)]
fn hold_directory(subject: &str, path: &Path) -> Result<File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    // Hold each parent only while resolving and opening its child; do not
    // prevent the browser from replacing an already opened data file.
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(path)
        .map_err(|error| read_error(subject, path, error))?;
    let metadata = directory
        .metadata()
        .map_err(|error| read_error(subject, path, error))?;
    if !metadata.is_dir() || is_link(&metadata) {
        return Err(unsafe_path(subject, path));
    }
    Ok(directory)
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use naru_browser::profile_family::{handle_cli_request, Family, Request, DEFAULT_ID};

    #[test]
    fn recent_named_profile_yields_to_explicit_path_or_member_even_when_stale() {
        let root = std::env::temp_dir().join(format!("naru-cli-priority-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let base = root.join("profile");
        let family = Family::of(&base).unwrap();
        assert_eq!(select_member(&family, None, true).unwrap().1, base);
        assert!(!base.exists());
        fs::create_dir(&base).unwrap();
        let created = handle_cli_request(
            Some(&base),
            Request::Create {
                name: "업무".into(),
            },
            |_| unreachable!(),
        )
        .unwrap();
        let id = created["created"].as_str().unwrap();
        let (_, named) = family.member_for_read(Some(id)).unwrap();
        Family::of(&named)
            .unwrap()
            .record_browser_activation(std::time::SystemTime::now())
            .unwrap();
        assert_eq!(select_member(&family, None, true).unwrap().1, named);
        assert_eq!(select_member(&family, None, false).unwrap().1, base);
        fs::remove_dir(&named).unwrap();
        assert!(select_member(&family, None, true).is_err());
        assert_eq!(
            select_member(&family, Some(DEFAULT_ID), true).unwrap().1,
            base
        );
        assert!(!named.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
