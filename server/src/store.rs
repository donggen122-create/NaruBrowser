mod sqlite;
#[cfg(windows)]
mod windows;

use crate::state::{Failure, SecretHash, State, MAX_STATE_BYTES};
use sqlite::Database;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};

const DB: &str = "store.sqlite3";
const INIT: &str = "store.initializing";
const MARKER: &[u8] = b"Naru SQLite v1\n";

pub struct Store {
    db: Database,
    state: State,
    logical_size: usize,
    _lock: File,
    _directory: Directory,
}

#[cfg(windows)]
use windows::Directory;
#[cfg(not(windows))]
struct Directory;
#[cfg(not(windows))]
impl Directory {
    fn prepare(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
        if !path.symlink_metadata()?.is_dir() {
            return Err(invalid());
        }
        Ok(Self)
    }
}
enum Open {
    Existing,
    New,
    Lock,
}
fn file(directory: &Directory, path: &Path, open: Open) -> io::Result<File> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{CREATE_NEW, OPEN_ALWAYS, OPEN_EXISTING};
        directory.file(
            path,
            match open {
                Open::Existing => OPEN_EXISTING,
                Open::New => CREATE_NEW,
                Open::Lock => OPEN_ALWAYS,
            },
        )
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let _ = directory;
        if let Ok(meta) = path.symlink_metadata() {
            if !meta.is_file() || meta.nlink() != 1 {
                return Err(invalid());
            }
        }
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(matches!(open, Open::Lock))
            .create_new(matches!(open, Open::New))
            .mode(0o600)
            .open(path)
    }
}
fn optional(directory: &Directory, path: &Path) -> io::Result<Option<File>> {
    match file(directory, path, Open::Existing) {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "server data is incomplete, invalid or unsupported; existing files have been preserved",
    )
}
fn same_bootstrap(state: &State, bootstrap: Option<&str>) -> io::Result<()> {
    if bootstrap
        .is_some_and(|s| !SecretHash::parse(s).is_some_and(|hash| state.bootstrap_matches(hash)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "configured bootstrap secret does not match the server data",
        ));
    }
    Ok(())
}
fn legacy_state(file: File) -> io::Result<State> {
    if file.metadata()?.len() > MAX_STATE_BYTES as u64 {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    file.take(MAX_STATE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let state: State = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if bytes.len() > MAX_STATE_BYTES || !state.valid() {
        return Err(invalid());
    }
    Ok(state)
}
impl Store {
    pub fn open(dir: &Path, bootstrap: Option<&str>) -> io::Result<Self> {
        let directory = Directory::prepare(dir)?;
        let mut lock = file(&directory, &dir.join("state.lock"), Open::Lock)?;
        lock.try_lock().map_err(|error| {
            io::Error::other(format!("cannot lock the server data directory: {error}"))
        })?;
        let mut marker = Vec::new();
        (&mut lock)
            .take(MARKER.len() as u64 + 1)
            .read_to_end(&mut marker)?;
        let primary = dir.join(DB);
        let exists = optional(&directory, &primary)?.is_some();
        if !exists && !marker.is_empty() {
            return Err(invalid());
        }
        let legacy = optional(&directory, &dir.join("state.json"))?;
        let pending = dir.join("state.pending");
        let has_pending = optional(&directory, &pending)?.is_some();
        // Validate even WAL/SHM and hot rollback journals before SQLite can dereference them.
        for suffix in ["-wal", "-shm", "-journal"] {
            if optional(&directory, &dir.join(format!("{DB}{suffix}")))?.is_some() && !exists {
                return Err(invalid());
            }
        }
        if !exists {
            let state = match legacy {
                Some(file) => legacy_state(file)?,
                None if has_pending => return Err(invalid()),
                None => State::new(bootstrap.and_then(SecretHash::parse).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "initial startup requires a 32-byte Base64URL NARU_SERVER_BOOTSTRAP_SECRET",
                    )
                })?),
            };
            same_bootstrap(&state, bootstrap)?;
            // The initialization DB uses SQLite's rollback journal. Never publish a partial import.
            for suffix in ["-wal", "-shm", "-journal", ""] {
                let path = dir.join(format!("{INIT}{suffix}"));
                if optional(&directory, &path)?.is_some() {
                    fs::remove_file(path)?;
                }
            }
            let init = dir.join(INIT);
            drop(file(&directory, &init, Open::New)?);
            let changes = state.changes_since(None)?;
            let mut db = Database::open(&init)?;
            db.commit(&changes.rows, true)?;
            drop(db);
            #[cfg(windows)]
            windows::publish(&init, &primary)?;
            #[cfg(unix)]
            {
                fs::rename(&init, &primary)?;
                File::open(dir)?.sync_all()?;
            }
        }
        let mut db = Database::open(&primary)?;
        let state = db.load()?;
        same_bootstrap(&state, bootstrap)?;
        let logical_size =
            usize::try_from(state.changes_since(None)?.size_delta).map_err(|_| invalid())?;
        if logical_size > MAX_STATE_BYTES {
            return Err(invalid());
        }
        #[cfg(windows)]
        for suffix in ["-wal", "-shm"] {
            let sidecar = dir.join(format!("{DB}{suffix}"));
            match file(&directory, &sidecar, Open::New) {
                Ok(handle) => drop(handle),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
        db.enable_wal()?;
        if marker != MARKER {
            // A crash can interrupt this marker write only after the database has been published.
            use std::io::Seek;
            lock.rewind()?;
            lock.write_all(MARKER)?;
            lock.set_len(MARKER.len() as u64)?;
            lock.sync_all()?;
        }
        if has_pending {
            fs::remove_file(pending)?;
        }
        Ok(Self {
            db,
            state,
            logical_size,
            _lock: lock,
            _directory: directory,
        })
    }
    pub fn state(&self) -> &State {
        &self.state
    }
    pub fn update<T>(
        &mut self,
        apply: impl FnOnce(&mut State) -> Result<(T, bool), Failure>,
    ) -> Result<T, Failure> {
        // State's only collection is a shared index. Derived snapshots share every unchanged row.
        let mut transaction = self.state.snapshot();
        let (result, dirty) = apply(&mut transaction)?;
        if dirty {
            let changes = transaction
                .changes_since(Some(&self.state))
                .map_err(report_storage_failure)?;
            let size = (self.logical_size as i64)
                .checked_add(changes.size_delta)
                .and_then(|s| usize::try_from(s).ok())
                .filter(|s| *s <= MAX_STATE_BYTES)
                .ok_or_else(|| Failure::new(507, "state_capacity"))?;
            #[cfg(test)]
            assert_eq!(
                size,
                serde_json::to_vec(&transaction).unwrap().len(),
                "incremental state quota"
            );
            self.db
                .commit(&changes.rows, false)
                .map_err(report_storage_failure)?;
            self.state = transaction;
            self.logical_size = size;
        }
        Ok(result)
    }
    #[cfg(test)]
    pub fn test_sql(&self, sql: &std::ffi::CStr) {
        self.db.run(sql).unwrap();
    }
}
fn report_storage_failure(error: io::Error) -> Failure {
    eprintln!("naru-server storage write failed ({:?})", error.kind());
    Failure::new(503, "storage_unavailable")
}
#[cfg(test)]
pub fn test_data_dir() -> std::path::PathBuf {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::var_os("NARU_SERVER_TEST_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!(
            "naru-server-test-{}-{time}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
}

#[cfg(test)]
pub fn test_write_private_file(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let directory = Directory::prepare(dir)?;
    let mut handle = file(&directory, &dir.join(name), Open::Lock)?;
    handle.set_len(0)?;
    handle.write_all(bytes)?;
    handle.sync_all()
}

#[cfg(all(test, windows))]
pub fn test_verify_private_file(path: &Path) -> io::Result<()> {
    windows::verify_strict_owner_and_protected_dacl(path)
}
