use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::model::{BrowserState, MAX_SESSION_BOOKMARKS, MAX_SESSION_TABS};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const MAX_SESSION_BYTES: usize = 8 * 1024 * 1024;

/// A missing state file is a first launch. Other errors must be shown to the user;
/// the caller must not enable automatic saving after a failed load.
pub fn load(path: &Path) -> Result<BrowserState, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BrowserState::default())
        }
        Err(error) => {
            return Err(format!(
                "세션 파일을 읽지 못했습니다 ({}): {error}",
                path.display()
            ))
        }
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("세션 파일 정보를 읽지 못했습니다: {error}"))?;
    if metadata.len() > MAX_SESSION_BYTES as u64 {
        return Err("세션 파일이 8 MiB 상한을 넘습니다. 원본을 보존합니다.".into());
    }
    // Bound the read itself too: a concurrent writer can grow the file after metadata().
    let mut bytes = Vec::new();
    file.take(MAX_SESSION_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("세션 파일을 읽지 못했습니다 ({}): {error}", path.display()))?;
    if bytes.len() > MAX_SESSION_BYTES {
        return Err("세션 파일이 8 MiB 상한을 넘습니다. 원본을 보존합니다.".into());
    }
    let mut state: BrowserState = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "세션 파일이 손상되었습니다. 원본을 보존합니다 ({}): {error}",
            path.display()
        )
    })?;
    state.normalize();
    Ok(state)
}

/// Write and flush a uniquely named sibling, then atomically replace the target.
/// No remove-then-rename fallback is used: replacement failures preserve the old file.
pub fn save(path: &Path, state: &BrowserState) -> Result<(), String> {
    if state.tabs.len() > MAX_SESSION_TABS || state.bookmarks.len() > MAX_SESSION_BOOKMARKS {
        return Err(format!("저장 상한은 탭 {MAX_SESSION_TABS}개, 북마크 {MAX_SESSION_BOOKMARKS}개입니다. 이전 파일을 보존합니다."));
    }
    // Stream into a bounded buffer, so even oversized in-memory strings cannot
    // cause an unbounded allocation or replace a file that load() would reject.
    let mut buffer = BoundedBuffer(Vec::new());
    serde_json::to_writer_pretty(&mut buffer, state).map_err(|error| {
        format!("세션 직렬화 또는 8 MiB 크기 검증에 실패했습니다. 이전 파일을 보존합니다: {error}")
    })?;
    let bytes = buffer.0;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "저장 폴더를 만들지 못했습니다 ({}): {error}",
                parent.display()
            )
        })?;
    }
    let (temporary_path, mut file) = create_temporary(path)
        .map_err(|error| format!("임시 세션 파일을 만들지 못했습니다: {error}"))?;
    let write_result = file.write_all(&bytes).and_then(|_| file.sync_all());
    drop(file); // Windows replacement requires closing our temporary-file handle.
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary_path);
        return Err(format!("세션 파일을 기록하지 못했습니다: {error}"));
    }
    if let Err(error) = replace_file(&temporary_path, path) {
        let _ = fs::remove_file(&temporary_path);
        return Err(format!(
            "세션 파일을 교체하지 못했습니다. 이전 파일을 보존합니다: {error}"
        ));
    }
    Ok(())
}

struct BoundedBuffer(Vec<u8>);

impl Write for BoundedBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_SESSION_BYTES.saturating_sub(self.0.len()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "세션 파일의 8 MiB 상한을 넘습니다.",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn create_temporary(target: &Path) -> std::io::Result<(PathBuf, File)> {
    let name = target.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "저장 파일 이름이 없습니다.",
        )
    })?;
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for _ in 0..16 {
        let mut temporary_name = name.to_os_string();
        temporary_name.push(format!(
            ".tmp-{}-{time}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let temporary_path = target.with_file_name(temporary_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary_path)
        {
            Ok(file) => return Ok((temporary_path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "고유한 임시 파일 이름을 만들지 못했습니다.",
    ))
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if source[..source.len() - 1].contains(&0) || target[..target.len() - 1].contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "파일 경로에 NUL 문자가 있습니다.",
        ));
    }
    // MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH; both files are siblings.
    let result = unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 0x1 | 0x8) };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(source, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "naru-storage-test-{}-{time}-{sequence}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn first_launch_and_repeated_saves_preserve_data() {
        let directory = TestDirectory::new();
        let path = directory.0.join("session.json");
        let mut state = load(&path).unwrap();
        let id = state.open_tab("https://example.com/".into());
        state.update_navigation(id, "https://example.com/".into(), Some("한글 제목".into()));
        state.toggle_bookmark();
        save(&path, &state).unwrap();
        state.open_tab("https://example.org/".into());
        save(&path, &state).unwrap();
        let restored = load(&path).unwrap();
        assert_eq!(restored.tabs.len(), 3);
        assert_eq!(restored.active_id, state.active_id);
        assert_eq!(restored.bookmarks[0].title, "한글 제목");
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
    }

    #[test]
    fn corrupted_input_is_reported_without_writing() {
        let directory = TestDirectory::new();
        let path = directory.0.join("session.json");
        let original = b"{ definitely broken json";
        fs::write(&path, original).unwrap();
        assert!(load(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::write(&path, b"{}").unwrap();
        assert!(load(&path).is_err());
    }

    #[test]
    fn failed_replacement_preserves_destination_and_cleans_temporary_file() {
        let directory = TestDirectory::new();
        let destination = directory.0.join("session.json");
        fs::create_dir(&destination).unwrap();
        let marker = destination.join("keep.txt");
        fs::write(&marker, "keep").unwrap();
        assert!(save(&destination, &BrowserState::default()).is_err());
        assert_eq!(fs::read_to_string(marker).unwrap(), "keep");
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
    }

    #[test]
    #[cfg(windows)]
    fn a_read_only_existing_file_is_preserved_on_failure() {
        let directory = TestDirectory::new();
        let path = directory.0.join("session.json");
        let original = b"previous session bytes";
        fs::write(&path, original).unwrap();
        let original_permissions = fs::metadata(&path).unwrap().permissions();
        let mut permissions = original_permissions.clone();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let result = save(&path, &BrowserState::default());
        let preserved = fs::read(&path).unwrap();
        // Restore the attribute before asserting so cleanup also works after failures.
        fs::set_permissions(&path, original_permissions).unwrap();
        assert!(result.is_err());
        assert_eq!(preserved, original);
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
    }

    #[test]
    fn oversized_files_are_rejected_without_rewriting() {
        let directory = TestDirectory::new();
        let path = directory.0.join("session.json");
        let file = File::create(&path).unwrap();
        file.set_len(MAX_SESSION_BYTES as u64 + 1).unwrap();
        drop(file);
        assert!(load(&path).is_err());
        assert_eq!(
            fs::metadata(&path).unwrap().len(),
            MAX_SESSION_BYTES as u64 + 1
        );
    }

    #[test]
    fn oversized_serialization_preserves_the_last_readable_session() {
        let directory = TestDirectory::new();
        let path = directory.0.join("session.json");
        let mut state = BrowserState::default();
        save(&path, &state).unwrap();
        let original = fs::read(&path).unwrap();
        state.tabs[0].title = "x".repeat(MAX_SESSION_BYTES);
        assert!(save(&path, &state).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(load(&path).is_ok());
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
    }

    #[test]
    fn excessive_array_counts_cannot_replace_a_valid_session() {
        let directory = TestDirectory::new();
        let path = directory.0.join("session.json");
        let mut state = BrowserState::default();
        save(&path, &state).unwrap();
        let original = fs::read(&path).unwrap();
        state.tabs = vec![state.tabs[0].clone(); MAX_SESSION_TABS + 1];
        assert!(save(&path, &state).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        state.tabs.truncate(1);
        state.bookmarks = vec![
            crate::model::Bookmark {
                title: "x".into(),
                url: "about:blank".into()
            };
            MAX_SESSION_BOOKMARKS + 1
        ];
        assert!(save(&path, &state).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
    }
}
