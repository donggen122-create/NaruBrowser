//! A workspace catalog commits projects, conversation order and the versions
//! of individual conversation files. A save never overwrites a referenced
//! file. The stable lock protects publication and reclamation across processes.

use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const CATALOG_VERSION: u32 = 3;
const CATALOG_FILE: &str = "workspace.json";
const LOCK_FILE: &str = "workspace.lock";
const LOCK_WAIT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Default)]
pub(crate) struct Origin(Arc<Mutex<Option<Stamp>>>);

#[derive(Debug)]
struct Stamp {
    path: PathBuf,
    digest: Option<[u8; 32]>,
    swept: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u32,
    projects: Vec<Project>,
    entries: Vec<RecordRef>,
    active_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordRef {
    id: String,
    revision: String,
    bytes: usize,
    sha256: String,
}

impl RecordRef {
    fn name(&self) -> String {
        format!("{}-{}.json", self.id, self.revision)
    }
}

#[derive(Serialize)]
struct EmptyWorkspace<'a> {
    version: u32,
    projects: &'a [Project],
    conversations: [(); 0],
    active_id: Option<&'a str>,
}

fn encoded(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut buffer = BoundedBuffer(Vec::new());
    serde_json::to_writer(&mut buffer, value)
        .map_err(|error| format!("AI 작업 공간을 직렬화하지 못했습니다: {error}"))?;
    Ok(buffer.0)
}

fn check_size<'a>(
    projects: &[Project],
    active_id: Option<&str>,
    entries: impl ExactSizeIterator<Item = &'a RecordRef>,
) -> Result<(), String> {
    let metadata = encoded(&EmptyWorkspace {
        version: VERSION,
        projects,
        conversations: [],
        active_id,
    })?;
    let mut bytes = metadata.len() + entries.len().saturating_sub(1);
    for entry in entries {
        bytes = bytes.saturating_add(entry.bytes);
    }
    if bytes > MAX_FILE_BYTES {
        return Err("AI 작업 공간 파일의 32 MiB 상한을 넘었습니다. 원본을 보존합니다.".into());
    }
    Ok(())
}

fn invalid(path: &Path, error: impl std::fmt::Display) -> String {
    format!(
        "AI 작업 공간 파일이 손상되었습니다. 원본을 보존합니다 ({}): {error}",
        path.display()
    )
}

fn save_error(error: impl std::fmt::Display) -> String {
    format!("AI 작업 공간을 저장하지 못했습니다. 이전 파일을 보존합니다: {error}")
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

fn checked_metadata(path: &Path, directory: bool) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if !is_link(&metadata)
                && if directory {
                    metadata.is_dir()
                } else {
                    metadata.is_file()
                } =>
        {
            Ok(Some(metadata))
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("파일 형식이 올바르지 않습니다 ({})", path.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn open_checked(path: &Path, write: bool) -> io::Result<Option<File>> {
    if checked_metadata(path, false)?.is_none() && !write {
        return Ok(None);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    if write {
        options.write(true).create(true).truncate(false);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
        if write {
            // All writers must reach this same lock file.
            options.share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0);
        }
    }
    match options.open(path) {
        Ok(file) => {
            let metadata = file.metadata()?;
            if metadata.is_file() && !is_link(&metadata) {
                Ok(Some(file))
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "일반 파일이 아닙니다.",
                ))
            }
        }
        Err(error) if !write && error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn open_profile(
    directory: &Path,
    folders: &[&str],
    name: &str,
) -> Result<Option<(File, PathBuf)>, String> {
    let mut path = directory.to_path_buf();
    for part in std::iter::once(None).chain(folders.iter().map(Some)) {
        if let Some(part) = part {
            path.push(part);
        }
        if checked_metadata(&path, true)
            .map_err(|error| invalid(&path, error))?
            .is_none()
        {
            return Ok(None);
        }
    }
    path.push(name);
    Ok(open_checked(&path, false)
        .map_err(|error| invalid(&path, error))?
        .map(|file| (file, path)))
}

fn take_lock(file: &File, exclusive: bool) -> Result<(), String> {
    let start = Instant::now();
    loop {
        let result = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match result {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) if start.elapsed() < LOCK_WAIT => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(format!("AI 작업 공간 저장 잠금을 얻지 못했습니다: {error}")),
        }
    }
}

type OpenFileResult = Result<Option<(File, PathBuf)>, String>;

fn catalog_of(bytes: &[u8], path: &Path) -> Result<Option<Catalog>, String> {
    let WorkspaceVersion { version } =
        serde_json::from_slice(bytes).map_err(|e| invalid(path, e))?;
    if version != CATALOG_VERSION {
        return Ok(None);
    }
    let catalog: Catalog = serde_json::from_slice(bytes).map_err(|e| invalid(path, e))?;
    check_count(catalog.projects.len(), MAX_PROJECTS, "프로젝트")?;
    check_count(
        catalog.entries.len(),
        MAX_STORED_CONVERSATIONS,
        "저장된 대화",
    )?;
    let mut ids = HashSet::new();
    for entry in &catalog.entries {
        check_id(&entry.id, &mut ids).map_err(|e| invalid(path, e))?;
        canonical_random_uuid(&entry.revision).map_err(|e| invalid(path, e))?;
        if entry.bytes == 0
            || entry.sha256.len() != 64
            || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid(path, "대화 파일 정보가 올바르지 않습니다."));
        }
    }
    check_size(
        &catalog.projects,
        catalog.active_id.as_deref(),
        catalog.entries.iter(),
    )?;
    Ok(Some(catalog))
}

fn load_catalog(
    catalog: &Catalog,
    open: &impl Fn(&[&str], &str) -> OpenFileResult,
) -> Result<Workspace, String> {
    let mut conversations = Vec::with_capacity(catalog.entries.len());
    for entry in &catalog.entries {
        let name = entry.name();
        let (file, path) = open(&[WORKSPACE_RECORD_DIR], &name)?
            .ok_or_else(|| format!("AI 작업 공간의 대화 파일을 찾지 못했습니다 ({name})."))?;
        let bytes = read_workspace_bytes(&file, &path)?;
        if bytes.len() != entry.bytes || entry.sha256 != format!("{:x}", Sha256::digest(&bytes)) {
            return Err(invalid(&path, "저장된 대화의 크기 또는 해시가 다릅니다."));
        }
        let conversation: Conversation =
            serde_json::from_slice(&bytes).map_err(|e| invalid(&path, e))?;
        if conversation.id != entry.id {
            return Err(invalid(&path, "저장된 대화의 ID가 다릅니다."));
        }
        conversation.content.revision.get_or_init(|| {
            // The catalog has already checked the spelling and UUID version.
            Uuid::parse_str(&entry.revision).expect("checked conversation revision")
        });
        conversations.push(conversation);
    }
    let workspace = Workspace {
        version: VERSION,
        projects: catalog.projects.clone(),
        conversations,
        active_id: catalog.active_id.clone(),
        origin: Origin::default(),
    };
    workspace.validate()?;
    Ok(workspace)
}

struct Snapshot {
    workspace: Workspace,
    flat_bytes: Option<Vec<u8>>,
    digest: [u8; 32],
}

fn read_snapshot(
    open: &impl Fn(&[&str], &str) -> OpenFileResult,
) -> Result<Option<Snapshot>, String> {
    let mut lock = open(&[], LOCK_FILE)?;
    if let Some((file, _)) = &lock {
        take_lock(file, false)?;
    }
    let Some((file, mut path)) = open(&[], CATALOG_FILE)? else {
        return Ok(None);
    };
    let mut bytes = read_workspace_bytes(&file, &path)?;
    drop(file);
    let mut catalog = catalog_of(&bytes, &path)?;
    if catalog.is_some() && lock.is_none() {
        // A first writer may have created the lock between our two opens.
        lock = open(&[], LOCK_FILE)?;
        if let Some((lock, _)) = &lock {
            take_lock(lock, false)?;
            let Some((file, current_path)) = open(&[], CATALOG_FILE)? else {
                return Ok(None);
            };
            path = current_path;
            bytes = read_workspace_bytes(&file, &path)?;
            catalog = catalog_of(&bytes, &path)?;
        }
    }
    let digest = Sha256::digest(&bytes).into();
    let (workspace, flat_bytes) = match catalog {
        Some(catalog) => (load_catalog(&catalog, open)?, None),
        None => (decode_workspace(&bytes, &path)?.0, Some(bytes)),
    };
    drop(lock);
    Ok(Some(Snapshot {
        workspace,
        flat_bytes,
        digest,
    }))
}

/// Reads a live, consistent disk snapshot. The opener is responsible for safe
/// path resolution under the profile's AI folder. Saved stream statuses are
/// retained so a read-only observer can tell that an answer is still in flight.
pub fn load_disk_snapshot(
    open: impl Fn(&[&str], &str) -> OpenFileResult,
) -> Result<Option<Workspace>, String> {
    Ok(read_snapshot(&open)?.map(|snapshot| snapshot.workspace))
}

/// A missing file is a first run. Callers disable saving after a load error.
pub fn load(profile: &Path) -> Result<Workspace, String> {
    let directory = profile.join("ai");
    let snapshot = read_snapshot(&|folders, name| open_profile(&directory, folders, name))?;
    let (mut workspace, digest) = match snapshot {
        Some(snapshot) => (snapshot.workspace, Some(snapshot.digest)),
        None => (Workspace::default(), None),
    };
    workspace.cancel_interrupted();
    let path = canonical_name(&directory);
    *workspace.origin.0.lock().map_err(save_error)? = Some(Stamp {
        path,
        digest,
        swept: false,
    });
    Ok(workspace)
}

/// Portable pre-commit backup for the v08 and R2 migrations. A flat source is
/// returned byte for byte, and a split source is exported as one v2 document.
pub(crate) fn read_stored(profile: &Path) -> Result<Option<Vec<u8>>, String> {
    let directory = profile.join("ai");
    read_snapshot(&|folders, name| open_profile(&directory, folders, name))?
        .map(|snapshot| match snapshot.flat_bytes {
            Some(bytes) => Ok(bytes),
            None => encoded(&snapshot.workspace),
        })
        .transpose()
}

fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return File::open(path)?.sync_all();
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn canonical_name(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| {
        if let Some((parent, name)) = path.parent().zip(path.file_name()) {
            canonical_name(parent).join(name)
        } else if path.as_os_str().is_empty() {
            std::env::current_dir().unwrap_or_default()
        } else {
            path.to_path_buf()
        }
    })
}

#[cfg(windows)]
fn hold_directory(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_dir() || is_link(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "일반 폴더가 아닙니다.",
        ));
    }
    Ok(file)
}

/// Keep the intended final name absent until it contains a synced file.
fn write_atomic(path: &Path, bytes: &[u8], replace: bool) -> io::Result<()> {
    let temporary = path.with_file_name(format!("workspace.tmp-{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| {
        if replace {
            replace_file(&temporary, path)
        } else {
            move_new(&temporary, path)
        }
    });
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn stored_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    open_checked(path, false)
        .map_err(|error| invalid(path, error))?
        .map(|file| read_workspace_bytes(&file, path))
        .transpose()
}

fn back_up(directory: &Path, version: u32, original: &[u8]) -> Result<(), String> {
    let mut path = directory.join(format!("workspace.v{version}-backup.json"));
    let mut stored = stored_bytes(&path)?;
    if version == VERSION && stored.as_ref().is_some_and(|bytes| bytes != original) {
        // A portable R2 backup can be restored over a previously converted
        // profile. Keep the first backup, and give this different source its own.
        path = directory.join(format!(
            "workspace.v{version}-backup-{:x}.json",
            Sha256::digest(original)
        ));
        stored = stored_bytes(&path)?;
    }
    match stored {
        None => write_atomic(&path, original, false).map_err(save_error)?,
        Some(bytes) if bytes == original => {}
        Some(_) => {
            return Err(save_error(format!(
                "기존 AI 작업 공간 백업이 원본과 다릅니다 ({})",
                path.display()
            )))
        }
    }
    sync_directory(directory).map_err(save_error)
}

fn record_name(name: &str) -> bool {
    name.strip_suffix(".json")
        .and_then(|stem| Some((stem.get(..36)?, stem.get(36..)?.strip_prefix('-')?)))
        .is_some_and(|(id, revision)| {
            canonical_random_uuid(id).is_ok() && canonical_random_uuid(revision).is_ok()
        })
}

fn temp_name(name: &str) -> bool {
    name.strip_prefix("workspace.tmp-")
        .is_some_and(|revision| canonical_random_uuid(revision).is_ok())
}

fn sweep(directory: &Path, records: &Path, entries: &[RecordRef]) {
    let kept: HashSet<_> = entries.iter().map(RecordRef::name).collect();
    for (path, is_records) in [(directory, false), (records, true)] {
        let Ok(files) = fs::read_dir(path) else {
            continue;
        };
        for file in files.flatten() {
            if let Some(name) = file.file_name().to_str() {
                let unused =
                    temp_name(name) || (is_records && record_name(name) && !kept.contains(name));
                if unused
                    && checked_metadata(&file.path(), false).is_ok_and(|value| value.is_some())
                {
                    let _ = fs::remove_file(file.path());
                }
            }
        }
    }
}

pub fn save(profile: &Path, workspace: &Workspace) -> Result<(), String> {
    workspace.validate()?;
    let directory = profile.join("ai");
    fs::create_dir_all(&directory).map_err(save_error)?;
    checked_metadata(&directory, true).map_err(save_error)?;
    #[cfg(windows)]
    let _held_directory = hold_directory(&directory).map_err(save_error)?;
    let canonical = directory.canonicalize().map_err(save_error)?;
    let lock = open_checked(&directory.join(LOCK_FILE), true)
        .map_err(save_error)?
        .ok_or_else(|| save_error("잠금 파일을 열지 못했습니다."))?;
    take_lock(&lock, true)?;
    let mut origin = workspace.origin.0.lock().map_err(save_error)?;
    let path = directory.join(CATALOG_FILE);
    let previous = stored_bytes(&path)?;
    let previous_digest = previous.as_ref().map(|bytes| Sha256::digest(bytes).into());
    // A draft and its rollback share this stamp. A different load of the same
    // profile keeps its own stamp and may not save over a newer commit.
    let associated = origin.as_ref().filter(|stamp| stamp.path == canonical);
    if associated.is_some_and(|stamp| stamp.digest != previous_digest) {
        return Err(save_error(
            "다른 작업 공간 상태가 먼저 저장되었습니다. 다시 불러와 주세요.",
        ));
    }
    let full_sweep = associated.is_none_or(|stamp| !stamp.swept);
    let previous_catalog = match &previous {
        Some(bytes) => match catalog_of(bytes, &path)? {
            Some(catalog) => {
                if associated.is_none() {
                    load_catalog(&catalog, &|folders, name| {
                        open_profile(&directory, folders, name)
                    })?;
                }
                Some(catalog)
            }
            None => {
                let (_, version) = decode_workspace(bytes, &path)?;
                back_up(&directory, version, bytes)?;
                None
            }
        },
        None => None,
    };
    let records = directory.join(WORKSPACE_RECORD_DIR);
    fs::create_dir_all(&records).map_err(save_error)?;
    checked_metadata(&records, true).map_err(save_error)?;
    #[cfg(windows)]
    let _held_records = hold_directory(&records).map_err(save_error)?;
    let mut old: HashMap<_, _> = previous_catalog
        .map(|catalog| {
            catalog
                .entries
                .into_iter()
                .map(|entry| (entry.id.clone(), entry))
                .collect()
        })
        .unwrap_or_default();
    let mut created = Vec::new();
    let result = (|| {
        let mut entries = Vec::with_capacity(workspace.conversations.len());
        let mut written_bytes = 0usize;
        for conversation in &workspace.conversations {
            let revision = conversation
                .content
                .revision
                .get_or_init(Uuid::new_v4)
                .to_string();
            if let Some(entry) = old
                .get(&conversation.id)
                .filter(|entry| entry.revision == revision)
            {
                written_bytes += entry.bytes;
                entries.push(old.remove(&conversation.id).expect("record in catalog"));
            } else {
                let bytes = encoded(conversation)?;
                written_bytes += bytes.len();
                if written_bytes > MAX_FILE_BYTES {
                    return Err(save_error("AI 작업 공간 파일의 32 MiB 상한을 넘었습니다."));
                }
                let entry = RecordRef {
                    id: conversation.id.clone(),
                    revision,
                    bytes: bytes.len(),
                    sha256: format!("{:x}", Sha256::digest(&bytes)),
                };
                let target = records.join(entry.name());
                match stored_bytes(&target)? {
                    None => {
                        write_atomic(&target, &bytes, false).map_err(save_error)?;
                        created.push(target);
                    }
                    Some(existing) if existing == bytes => {}
                    Some(_) => {
                        return Err(invalid(&target, "대화의 이 버전에 다른 내용이 있습니다."))
                    }
                }
                entries.push(entry);
            }
        }
        check_size(
            &workspace.projects,
            workspace.active_id.as_deref(),
            entries.iter(),
        )?;
        let catalog = Catalog {
            version: CATALOG_VERSION,
            projects: workspace.projects.clone(),
            entries,
            active_id: workspace.active_id.clone(),
        };
        let bytes = encoded(&catalog)?;
        let digest = Some(Sha256::digest(&bytes).into());
        if digest != previous_digest {
            sync_directory(&records).map_err(save_error)?;
            // The only commit point. Readers hold a shared lock while opening
            // every referenced record. Until here the old catalog still works.
            write_atomic(&path, &bytes, true).map_err(save_error)?;
        }
        Ok((catalog, digest))
    })();
    let (catalog, digest) = match result {
        Ok(committed) => committed,
        Err(error) => {
            for file in created {
                let _ = fs::remove_file(file);
            }
            return Err(error);
        }
    };
    let swept = sync_directory(&directory).is_ok();
    if swept {
        if full_sweep {
            sweep(&directory, &records, &catalog.entries);
        } else {
            for entry in old.values() {
                let path = records.join(entry.name());
                if checked_metadata(&path, false).is_ok_and(|value| value.is_some()) {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }
    *origin = Some(Stamp {
        path: canonical,
        digest,
        swept,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;

    fn make_workspace() -> Workspace {
        let mut workspace = Workspace::default();
        for text in ["첫 대화", "다음 대화"] {
            let id = workspace
                .create_conversation(None, "openai-codex", "test")
                .unwrap();
            workspace
                .push_message(
                    &id,
                    StoredMessage::new("user", text.into(), "complete", None),
                )
                .unwrap();
        }
        workspace
    }

    fn catalog(profile: &Path) -> Catalog {
        let path = profile.join("ai").join(CATALOG_FILE);
        catalog_of(&fs::read(&path).unwrap(), &path)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn v2_conversion_preserves_the_original_and_retries_after_a_partial_write() {
        let profile = TestDir::new();
        let directory = profile.path().join("ai");
        let records = directory.join(WORKSPACE_RECORD_DIR);
        fs::create_dir_all(&records).unwrap();
        let path = directory.join(CATALOG_FILE);
        let original = serde_json::to_vec_pretty(&make_workspace()).unwrap();
        fs::write(&path, &original).unwrap();
        let mut workspace = load(profile.path()).unwrap();
        let before = workspace.clone();
        let first = &workspace.conversations[0];
        let first_revision = *first.content.revision.get_or_init(Uuid::new_v4);
        let first_path = records.join(format!("{}-{first_revision}.json", first.id));
        let second = &workspace.conversations[1];
        let second_revision = *second.content.revision.get_or_init(Uuid::new_v4);
        let blocked = records.join(format!("{}-{second_revision}.json", second.id));
        fs::create_dir(&blocked).unwrap();

        assert!(save(profile.path(), &workspace).is_err());
        assert!(!first_path.exists());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(load(profile.path()).unwrap(), before);
        let backup = directory.join("workspace.v2-backup.json");
        assert_eq!(fs::read(&backup).unwrap(), original);

        fs::remove_dir(&blocked).unwrap();
        let orphan = records.join(format!("{}-{}.json", Uuid::new_v4(), Uuid::new_v4()));
        fs::write(&orphan, b"unpublished conversation").unwrap();
        let other_file = records.join("kept.dat");
        fs::write(&other_file, b"unrelated").unwrap();
        save(profile.path(), &workspace).unwrap();
        assert_eq!(catalog(profile.path()).entries.len(), 2);
        assert_eq!(load(profile.path()).unwrap(), before);
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert!(!orphan.exists());
        assert_eq!(fs::read(other_file).unwrap(), b"unrelated");

        let id = workspace.conversations[0].id.clone();
        workspace.rename_conversation(&id, "새 제목").unwrap();
        save(profile.path(), &workspace).unwrap();
        fs::copy(&backup, &path).unwrap();
        let restored = load(profile.path()).unwrap();
        assert_eq!(restored, before);
        save(profile.path(), &restored).unwrap();
        assert_eq!(load(profile.path()).unwrap(), before);
    }

    #[test]
    fn a_draft_reuses_other_conversations_and_can_undo_a_commit() {
        let dir = TestDir::new();
        let profile = dir.path();
        let workspace = make_workspace();
        save(profile, &workspace).unwrap();
        let first = catalog(profile);
        let unrelated = profile
            .join("ai")
            .join(WORKSPACE_RECORD_DIR)
            .join(first.entries[1].name());
        let before = fs::read(&unrelated).unwrap();
        #[cfg(windows)]
        let inaccessible = {
            use std::os::windows::fs::OpenOptionsExt;
            OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&unrelated)
                .unwrap()
        };
        let mut draft = workspace.clone();
        draft
            .rename_conversation(&first.entries[0].id, "이름 변경")
            .unwrap();
        assert!(!Arc::ptr_eq(
            &workspace.conversations[0].content,
            &draft.conversations[0].content
        ));
        assert!(Arc::ptr_eq(
            &workspace.conversations[1].content,
            &draft.conversations[1].content
        ));
        save(profile, &draft).unwrap();
        let second = catalog(profile);
        assert_ne!(first.entries[0].revision, second.entries[0].revision);
        assert_eq!(first.entries[1].revision, second.entries[1].revision);
        #[cfg(windows)]
        drop(inaccessible);
        assert_eq!(fs::read(&unrelated).unwrap(), before);
        assert_eq!(load(profile).unwrap(), draft);

        draft.delete_conversation(&first.entries[0].id).unwrap();
        save(profile, &draft).unwrap();
        assert!(!profile
            .join("ai")
            .join(WORKSPACE_RECORD_DIR)
            .join(second.entries[0].name())
            .exists());
        save(profile, &workspace).unwrap();
        assert_eq!(load(profile).unwrap(), workspace);
    }

    #[test]
    fn an_independent_stale_load_cannot_replace_the_latest_commit() {
        let dir = TestDir::new();
        let profile = dir.path();
        let mut first = load(profile).unwrap();
        let mut stale = load(profile).unwrap();
        first.create_project("먼저", "").unwrap();
        save(profile, &first).unwrap();
        stale.create_project("나중", "").unwrap();
        assert!(save(profile, &stale).is_err());
        assert_eq!(load(profile).unwrap(), first);
    }

    #[test]
    fn damaged_conversation_is_reported_and_left_in_place() {
        let dir = TestDir::new();
        let profile = dir.path();
        let workspace = make_workspace();
        save(profile, &workspace).unwrap();
        let directory = profile.join("ai");
        let catalog_path = directory.join(CATALOG_FILE);
        let before = fs::read(&catalog_path).unwrap();
        let entry = &catalog(profile).entries[0];
        let record = directory.join(WORKSPACE_RECORD_DIR).join(entry.name());
        fs::write(&record, b"damaged").unwrap();
        assert!(load(profile).is_err());
        assert!(save(profile, &Workspace::default()).is_err());
        assert_eq!(fs::read(&record).unwrap(), b"damaged");
        assert_eq!(fs::read(&catalog_path).unwrap(), before);
    }
}
