//! Local Windows browser history discovery and read-only preview.

pub(crate) mod sqlite;

use crate::{
    agent_rt::browser::{hold_session_directories as hold, open_session_file as open_file},
    installed_bookmarks::{
        child_dirs, chromium_profile, firefox_profiles_dir, is_link, known_roots, plain_name,
        Roots, BRANDS,
    },
    windows_security::{prepare_private_directory, AclPolicy, HeldDirectory},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Seek},
    path::{Path, PathBuf},
    sync::Mutex,
};
use url::Url;
use uuid::Uuid;

const MAX_REQUEST: usize = 2048;
const MAX_ID: usize = 550;
pub(crate) const MAX_SNAPSHOT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ROWS: usize = 200_000;
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_URL_BYTES: usize = 8192;
const MAX_TITLE_BYTES: usize = 1024;
const MAX_JS_INTEGER: i64 = 9_007_199_254_740_991;
pub(crate) const CHROMIUM_EPOCH_USEC: i64 = 11_644_473_600_000_000;
const SNAPSHOT_DB: &str = "history.sqlite";
const SNAPSHOT_WAL: &str = "history.sqlite-wal";
const SNAPSHOT_SHM: &str = "history.sqlite-shm";
static PREVIEW: Mutex<()> = Mutex::new(());

const BAD_REQUEST: &str = "잘못된 방문 기록 가져오기 요청입니다.";
pub(crate) const BAD_ID: &str = "알 수 없는 방문 기록 위치입니다. 목록을 다시 불러오세요.";
const BUSY: &str = "다른 방문 기록을 읽는 중입니다. 읽기가 끝난 뒤 다시 시도하세요.";
pub(crate) const NOT_FOUND: &str = "선택한 방문 기록을 찾을 수 없습니다. 목록을 다시 불러오세요.";
pub(crate) const CLOSE_BROWSER: &str = "원본 브라우저를 완전히 종료한 뒤 방문 기록을 다시 불러오세요.";
pub(crate) const RECOVER_JOURNAL: &str =
    "원본 브라우저를 한 번 열어 방문 기록을 복구한 뒤 완전히 종료하고 다시 시도하세요.";
pub(crate) const READ_FAILED: &str =
    "브라우저 방문 기록을 읽지 못했습니다. 방문 기록 파일이 손상되었거나 지원하지 않는 형식일 수 있습니다.";
pub(crate) const SNAPSHOT_FAILED: &str =
    "방문 기록을 읽기 위한 임시 파일을 만들지 못했습니다. 임시 폴더의 저장 공간과 접근 권한을 확인하세요.";
pub(crate) const SNAPSHOT_TOO_BIG: &str =
    "방문 기록 임시 복사본이 256MB를 초과합니다. 원본 브라우저를 한 번 열었다가 완전히 종료한 뒤 다시 시도하세요.";

#[derive(Clone, Copy)]
enum Kind {
    Chromium,
    Firefox,
}

impl Kind {
    fn key(self) -> &'static str {
        match self {
            Self::Chromium => "chromium",
            Self::Firefox => "firefox",
        }
    }

    fn db_name(self) -> &'static str {
        match self {
            Self::Chromium => "History",
            Self::Firefox => "places.sqlite",
        }
    }

    fn time_usec(self, source_time: i64) -> Option<i64> {
        let time = match self {
            Self::Chromium => source_time.checked_sub(CHROMIUM_EPOCH_USEC)?,
            Self::Firefox => source_time,
        };
        (1..=MAX_JS_INTEGER).contains(&time).then_some(time)
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    List {},
    Read { id: String },
}

#[derive(Serialize)]
pub(crate) struct Source {
    pub(crate) id: String,
    kind: &'static str,
    pub(crate) label: String,
}

#[derive(Serialize)]
struct Row {
    url: String,
    title: String,
    time_usec: i64,
}

pub fn handle(body: &[u8]) -> Result<Value, String> {
    dispatch(&roots(), body).map_err(str::to_owned)
}

pub(crate) fn roots() -> Roots {
    #[cfg(debug_assertions)]
    {
        let local = std::env::var_os("NARU_HISTORY_TEST_LOCAL_APP_DATA");
        let roaming = std::env::var_os("NARU_HISTORY_TEST_ROAMING_APP_DATA");
        if local.is_some() || roaming.is_some() {
            let path = |value: Option<std::ffi::OsString>| {
                value.filter(|value| !value.is_empty()).map(PathBuf::from)
            };
            return Roots {
                local: path(local),
                roaming: path(roaming),
            };
        }
    }
    known_roots()
}

fn dispatch(roots: &Roots, body: &[u8]) -> Result<Value, &'static str> {
    if body.len() > MAX_REQUEST {
        return Err(BAD_REQUEST);
    }
    match serde_json::from_slice(body).map_err(|_| BAD_REQUEST)? {
        Request::List {} => Ok(list(roots)),
        Request::Read { id } => read_preview(roots, &id),
    }
}

fn list(roots: &Roots) -> Value {
    let (sources, truncated) = discover(roots);
    json!({ "sources": sources, "truncated": truncated })
}

pub(crate) fn discover(roots: &Roots) -> (Vec<Source>, bool) {
    let mut sources = Vec::new();
    let mut truncated = false;
    if let Ok(local) = canonical(roots.local.as_deref()) {
        for brand in &BRANDS {
            let profiles = brand.profiles_dir(&local);
            let mut names = profile_names(&local, &profiles, chromium_profile, &mut truncated);
            names.sort_by(|a, b| {
                (a != "Default", a.len(), a.as_str()).cmp(&(b != "Default", b.len(), b.as_str()))
            });
            for profile in names {
                if has_history(&local, &profiles.join(&profile), Kind::Chromium) {
                    sources.push(Source {
                        id: format!("chromium/{}/{profile}", brand.key),
                        kind: Kind::Chromium.key(),
                        label: format!("{} · {profile}", brand.title),
                    });
                }
            }
        }
    }
    if let Ok(roaming) = canonical(roots.roaming.as_deref()) {
        let profiles = firefox_profiles_dir(&roaming);
        let mut names = profile_names(&roaming, &profiles, plain_name, &mut truncated);
        names.sort_unstable();
        for profile in names {
            if has_history(&roaming, &profiles.join(&profile), Kind::Firefox) {
                sources.push(Source {
                    id: format!("firefox/{profile}"),
                    kind: Kind::Firefox.key(),
                    label: format!("Firefox · {profile}"),
                });
            }
        }
    }
    (sources, truncated)
}

pub(crate) fn canonical(root: Option<&Path>) -> Result<PathBuf, &'static str> {
    root.and_then(|path| path.canonicalize().ok())
        .ok_or(NOT_FOUND)
}

fn profile_names(
    base: &Path,
    profiles: &Path,
    accept: fn(&str) -> bool,
    truncated: &mut bool,
) -> Vec<String> {
    let Ok(_held) = hold(base, profiles) else {
        return Vec::new();
    };
    child_dirs(profiles, accept, truncated)
}

fn has_history(base: &Path, dir: &Path, kind: Kind) -> bool {
    let Ok(_held) = hold(base, dir) else {
        return false;
    };
    // Metadata is available even when a browser is running and holds its database open.
    fs::symlink_metadata(dir.join(kind.db_name()))
        .is_ok_and(|meta| meta.is_file() && !is_link(&meta))
}

pub(crate) fn read_preview(roots: &Roots, id: &str) -> Result<Value, &'static str> {
    let _preview = PREVIEW.try_lock().map_err(|_| BUSY)?;
    read(roots, id)
}

fn read(roots: &Roots, id: &str) -> Result<Value, &'static str> {
    if id.len() > MAX_ID {
        return Err(BAD_ID);
    }
    let mut parts = id.split('/');
    let (base, dir, kind) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("chromium"), Some(key), Some(profile), None) if chromium_profile(profile) => {
            let brand = BRANDS.iter().find(|brand| brand.key == key).ok_or(BAD_ID)?;
            let base = canonical(roots.local.as_deref())?;
            let dir = brand.profiles_dir(&base).join(profile);
            (base, dir, Kind::Chromium)
        }
        (Some("firefox"), Some(profile), None, None) if plain_name(profile) => {
            let base = canonical(roots.roaming.as_deref())?;
            let dir = firefox_profiles_dir(&base).join(profile);
            (base, dir, Kind::Firefox)
        }
        _ => return Err(BAD_ID),
    };
    read_database(&base, &dir, kind)
}

#[cfg(windows)]
pub(crate) fn verify_regular_single_link_handle(file: &File) -> Result<(), &'static str> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT,
        },
    };

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| READ_FAILED)?;
    if (info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0)) != 0 {
        return Err(READ_FAILED);
    }
    if info.nNumberOfLinks != 1 {
        return Err(READ_FAILED);
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn verify_regular_single_link_handle(file: &File) -> Result<(), &'static str> {
    let meta = file.metadata().map_err(|_| READ_FAILED)?;
    if !meta.is_file() {
        return Err(READ_FAILED);
    }
    Ok(())
}

/// Open a regular source file with no write or delete sharing and verify the
/// opened handle is neither a reparse point nor multi-hardlinked.
pub(crate) fn source_file(path: &Path) -> Result<Option<File>, &'static str> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => {
            let file = open_file(path).map_err(|_| CLOSE_BROWSER)?;
            verify_regular_single_link_handle(&file)?;
            Ok(Some(file))
        }
        Ok(_) => Err(READ_FAILED),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(READ_FAILED),
    }
}

fn read_database(base: &Path, dir: &Path, kind: Kind) -> Result<Value, &'static str> {
    let _directories = hold(base, dir).map_err(|_| NOT_FOUND)?;
    let name = kind.db_name();
    let path = dir.join(name);
    let mut db = source_file(&path)?.ok_or(NOT_FOUND)?;
    let mut header = [0; 100];
    db.read_exact(&mut header).map_err(|_| READ_FAILED)?;
    if !header.starts_with(b"SQLite format 3\0") {
        return Err(READ_FAILED);
    }
    db.rewind().map_err(|_| READ_FAILED)?;

    let mut journal = source_file(&dir.join(format!("{name}-journal")))?;
    if let Some(journal) = &mut journal {
        // Empty or zeroed PERSIST journals are cold. An active rollback may
        // name a super-journal with an arbitrary path, so leave recovery to
        // the browser that owns the database.
        let mut header = [0; 28];
        let len = journal.metadata().map_err(|_| READ_FAILED)?.len().min(28) as usize;
        journal
            .read_exact(&mut header[..len])
            .map_err(|_| READ_FAILED)?;
        if header.iter().any(|&byte| byte != 0) {
            return Err(RECOVER_JOURNAL);
        }
    }

    let wal = source_file(&dir.join(format!("{name}-wal")))?;
    let wal_len = wal
        .as_ref()
        .map_or(Ok(0), |file| file.metadata().map(|meta| meta.len()))
        .map_err(|_| READ_FAILED)?;
    if matches!(header[18..20], [1, 1] | [2, 2]) && wal_len == 0 {
        // A closed or checkpointed database needs no WAL replay. Immutable
        // mode keeps the source untouched while the read handle blocks writers.
        let mut uri = Url::from_file_path(&path).map_err(|_| READ_FAILED)?;
        uri.set_query(Some("immutable=1"));
        return sqlite::read(OsStr::new(uri.as_str()), true, kind);
    }

    // Rebuild the SHM index in an NTFS PROTECTED_DACL private folder.
    let db_len = db.metadata().map_err(|_| READ_FAILED)?.len();
    if db_len.saturating_add(wal_len) > MAX_SNAPSHOT_BYTES {
        return Err(SNAPSHOT_TOO_BIG);
    }
    let snapshot = PrivateSnapshot::new("naru-history", &[SNAPSHOT_SHM, SNAPSHOT_WAL, SNAPSHOT_DB])?;
    snapshot.copy(db, db_len, SNAPSHOT_DB)?;
    if let Some(wal) = wal.filter(|_| wal_len != 0) {
        snapshot.copy(wal, wal_len, SNAPSHOT_WAL)?;
    }
    sqlite::read(snapshot.file_path(SNAPSHOT_DB).as_os_str(), false, kind)
}

pub(crate) fn canonical_ntfs_temp_dir() -> Result<PathBuf, &'static str> {
    let canonical = std::env::temp_dir()
        .canonicalize()
        .map_err(|_| SNAPSHOT_FAILED)?;
    Ok(strip_short_verbatim(canonical))
}

fn strip_short_verbatim(path: PathBuf) -> PathBuf {
    match path.to_str() {
        Some(text) => {
            if let Some(rest) = text.strip_prefix("\\\\?\\") {
                let bytes = rest.as_bytes();
                if rest.encode_utf16().count() < 240
                    && bytes.len() >= 2
                    && bytes[0].is_ascii_alphabetic()
                    && bytes[1] == b':'
                {
                    return PathBuf::from(rest);
                }
            }
            path
        }
        None => path,
    }
}

pub(crate) struct PrivateSnapshot {
    dir: PathBuf,
    held: Option<HeldDirectory>,
    known_files: &'static [&'static str],
}

impl PrivateSnapshot {
    pub(crate) fn new(prefix: &str, known_files: &'static [&'static str]) -> Result<Self, &'static str> {
        let base_temp = canonical_ntfs_temp_dir()?;
        let dir = base_temp.join(format!("{prefix}-{}", Uuid::new_v4().simple()));
        let held = prepare_private_directory(&dir, AclPolicy::default()).map_err(|_| SNAPSHOT_FAILED)?;
        Ok(Self {
            dir,
            held: Some(held),
            known_files,
        })
    }

    pub(crate) fn file_path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub(crate) fn copy(&self, file: File, len: u64, name: &str) -> Result<(), &'static str> {
        let held = self.held.as_ref().ok_or(SNAPSHOT_FAILED)?;
        let mut output = held
            .open_private_file(name, false)
            .map_err(|_| SNAPSHOT_FAILED)?;
        let copied = io::copy(&mut file.take(len + 1), &mut output).map_err(|_| SNAPSHOT_FAILED)?;
        if copied != len {
            return Err(READ_FAILED);
        }
        output.sync_all().map_err(|_| SNAPSHOT_FAILED)?;
        drop(output);
        Ok(())
    }
}

impl Drop for PrivateSnapshot {
    fn drop(&mut self) {
        if self.held.is_some() {
            for name in self.known_files {
                let _ = fs::remove_file(self.dir.join(name));
            }
            if let Ok(entries) = fs::read_dir(&self.dir) {
                for entry in entries.flatten() {
                    if let Ok(meta) = fs::symlink_metadata(entry.path()) {
                        if meta.is_file() && !is_link(&meta) {
                            let _ = fs::remove_file(entry.path());
                        }
                    }
                }
            }
            // Drop the non-FILE_SHARE_DELETE HeldDirectory handle BEFORE remove_dir
            // to avoid ERROR_SHARING_VIOLATION (os error 32).
            drop(self.held.take());
        }
        let _ = fs::remove_dir(&self.dir);
    }
}

fn web_url(bytes: &[u8]) -> Option<String> {
    let input = std::str::from_utf8(bytes).ok()?;
    if input.len() > MAX_URL_BYTES || input.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(input).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.as_str().len() > MAX_URL_BYTES
    {
        return None;
    }
    Some(url.into())
}

#[cfg(test)]
mod tests {
    use super::{sqlite::fixture::FixtureDb, *};
    use crate::agent_rt::test_support::TestDir;

    const CHROMIUM_SCHEMA: &std::ffi::CStr = c"
        CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT NOT NULL, title TEXT);
        CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER NOT NULL, visit_time INTEGER NOT NULL);
        CREATE INDEX visits_time_index ON visits(visit_time);";

    fn fixture() -> (TestDir, Roots) {
        let dir = TestDir::new();
        let roots = Roots {
            local: Some(dir.path().join("Local")),
            roaming: Some(dir.path().join("Roaming")),
        };
        (dir, roots)
    }

    fn database(roots: &Roots, relative: &str, kind: Kind) -> PathBuf {
        let root = match kind {
            Kind::Chromium => roots.local.as_deref(),
            Kind::Firefox => roots.roaming.as_deref(),
        };
        let profile = root.unwrap().join(relative);
        fs::create_dir_all(&profile).unwrap();
        profile.join(kind.db_name())
    }

    #[test]
    fn chromium_discovery_works_with_a_live_writer_and_preview_waits_for_it() {
        let (_dir, roots) = fixture();
        let db_path = database(&roots, "Google/Chrome/User Data/Default", Kind::Chromium);
        let db = FixtureDb::create(&db_path);
        db.exec(CHROMIUM_SCHEMA);
        db.exec(
            c"
            INSERT INTO urls VALUES
                (1, 'https://example.test/one', '첫 번째'),
                (2, 'chrome://history', 'Internal'),
                (3, 'https://who:secret@example.test/', 'Credentials'),
                (4, 'file:///C:/private', 'Local'),
                (5, 'http://example.test/', NULL);
            INSERT INTO visits VALUES
                (1, 1, 11644473600000010), (2, 1, 11644473600000020),
                (3, 2, 11644473600000030), (4, 3, 11644473600000040),
                (5, 4, 11644473600000050), (6, 5, 11644473600000007),
                (7, 1, 0), (8, 1, 9223372036854775807);",
        );
        let id = "chromium/chrome/Default";
        assert_eq!(
            list(&roots),
            json!({"sources": [
            {"id": id, "label": "Chrome · Default", "kind": "chromium"},
        ], "truncated": false})
        );
        assert_eq!(read(&roots, id), Err(CLOSE_BROWSER));
        drop(db);
        let before = fs::read(&db_path).unwrap();
        assert_eq!(
            read(&roots, id).unwrap(),
            json!({"rows": [
            {"url": "https://example.test/one", "title": "첫 번째", "time_usec": 20},
            {"url": "https://example.test/one", "title": "첫 번째", "time_usec": 10},
            {"url": "http://example.test/", "title": "", "time_usec": 7},
        ], "truncated": false})
        );
        assert_eq!(fs::read(&db_path).unwrap(), before);
    }

    #[test]
    fn firefox_clean_wal_database_reads_from_a_unicode_profile() {
        let (_dir, roots) = fixture();
        let prefix = "Mozilla/Firefox/Profiles";
        let db_path = database(
            &roots,
            &format!("{prefix}/가.default-release"),
            Kind::Firefox,
        );
        let db = FixtureDb::create(&db_path);
        db.exec(c"
            PRAGMA journal_mode=WAL;
            CREATE TABLE moz_places(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
            CREATE TABLE moz_historyvisits(id INTEGER PRIMARY KEY, place_id INTEGER, visit_date INTEGER);
            INSERT INTO moz_places VALUES (1, 'https://example.test/firefox', '탭 제목');
            INSERT INTO moz_historyvisits VALUES (1, 1, 1234567);",
        );
        drop(db);
        let saved = fs::read(&db_path).unwrap();
        assert_eq!(&saved[18..20], &[2, 2]);
        assert!(!db_path.with_file_name("places.sqlite-wal").exists());
        let request = br#"{"op":"read","id":"firefox/\uac00.default-release"}"#;
        assert_eq!(
            dispatch(&roots, request).unwrap(),
            json!({"rows": [
            {"url": "https://example.test/firefox", "title": "탭 제목", "time_usec": 1234567},
        ], "truncated": false})
        );
        assert_eq!(fs::read(&db_path).unwrap(), saved);
        assert!(!db_path.with_file_name("places.sqlite-wal").exists());
        assert!(!db_path.with_file_name("places.sqlite-shm").exists());
    }

    #[test]
    fn pending_committed_wal_is_visible_without_touching_source_files() {
        let (dir, roots) = fixture();
        let writer = dir.path().join("writer.sqlite");
        let db = FixtureDb::create(&writer);
        db.exec(CHROMIUM_SCHEMA);
        db.exec(
            c"
            PRAGMA journal_mode=WAL;
            PRAGMA wal_autocheckpoint=0;
            INSERT INTO urls VALUES (1, 'https://wal.test/', 'Pending checkpoint');
            INSERT INTO visits VALUES (1, 1, 11644473600000987);",
        );
        let profile_db = database(&roots, "Microsoft/Edge/User Data/Default", Kind::Chromium);
        let main_bytes = fs::read(&writer).unwrap();
        let wal_bytes = fs::read(writer.with_file_name("writer.sqlite-wal")).unwrap();
        let profile_wal = profile_db.with_file_name("History-wal");
        fs::write(&profile_db, &main_bytes).unwrap();
        fs::write(&profile_wal, &wal_bytes).unwrap();
        drop(db);
        let read = read(&roots, "chromium/edge/Default").unwrap();
        assert_eq!(
            read,
            json!({"rows": [
            {"url": "https://wal.test/", "title": "Pending checkpoint", "time_usec": 987},
        ], "truncated": false})
        );
        assert_eq!(fs::read(&profile_db).unwrap(), main_bytes);
        assert_eq!(fs::read(&profile_wal).unwrap(), wal_bytes);
        assert!(!profile_db.with_file_name("History-shm").exists());
    }

    #[test]
    fn pending_rollback_journal_is_left_for_its_browser_to_recover() {
        let (_dir, roots) = fixture();
        let profile_db = database(
            &roots,
            "Google/Chrome Beta/User Data/Profile 2",
            Kind::Chromium,
        );
        let db = FixtureDb::create(&profile_db);
        db.exec(CHROMIUM_SCHEMA);
        drop(db);
        let journal = profile_db.with_file_name("History-journal");
        fs::write(&journal, [1; 512]).unwrap();
        assert_eq!(
            read(&roots, "chromium/chrome-beta/Profile 2"),
            Err(RECOVER_JOURNAL)
        );
        assert_eq!(fs::read(&journal).unwrap(), [1; 512]);
    }

    #[test]
    fn rejects_non_table_sources_and_caller_supplied_paths() {
        let (_dir, roots) = fixture();
        let db_path = database(&roots, "Google/Chrome/User Data/Default", Kind::Chromium);
        let db = FixtureDb::create(&db_path);
        db.exec(
            c"
            CREATE TABLE visits(url INTEGER, visit_time INTEGER);
            CREATE TABLE disguised(id INTEGER, url TEXT, title TEXT);
            CREATE VIEW urls AS SELECT * FROM disguised;",
        );
        drop(db);
        assert_eq!(read(&roots, "chromium/chrome/Default"), Err(READ_FAILED));
        for id in [
            "chromium/chrome/../Default",
            "firefox/../places.sqlite",
            "firefox/p:1",
            "C:/x",
        ] {
            assert_eq!(read(&roots, id), Err(BAD_ID));
        }
        assert_eq!(
            dispatch(&roots, br#"{"op":"list","path":"C:/x"}"#),
            Err(BAD_REQUEST)
        );
        assert_eq!(
            dispatch(&roots, br#"{"op":"read","id":"a","path":"C:/x"}"#),
            Err(BAD_REQUEST)
        );
    }

    #[cfg(windows)]
    #[test]
    fn private_snapshot_enforces_protected_dacl_and_leaves_zero_residue() {
        let dir = TestDir::new();
        let src = dir.path().join("sample.db");
        fs::write(&src, b"SQLite format 3\0test-payload").unwrap();
        let len = fs::metadata(&src).unwrap().len();
        let snapshot_dir = {
            let snapshot =
                PrivateSnapshot::new("naru-hist-test", &["sample.sqlite-shm", "sample.sqlite-wal", "sample.sqlite"])
                    .expect("prepare NTFS PROTECTED_DACL snapshot");
            let file = source_file(&src).unwrap().unwrap();
            snapshot.copy(file, len, "sample.sqlite").unwrap();
            let report = crate::windows_security::audit_path(&snapshot.dir)
                .expect("audit snapshot dir");
            assert!(report.dacl_protected);
            assert_eq!(report.unexpected_aces, 0);
            assert!(!report.is_reparse_point);
            let copied = snapshot.file_path("sample.sqlite");
            assert_eq!(fs::read(&copied).unwrap(), b"SQLite format 3\0test-payload");
            snapshot.dir.clone()
        };
        assert!(
            !snapshot_dir.exists(),
            "PrivateSnapshot Drop must delete files first and remove temp dir cleanly"
        );
    }

    #[cfg(windows)]
    #[test]
    fn verify_regular_single_link_handle_rejects_hardlinks() {
        let base = canonical_ntfs_temp_dir().unwrap();
        let dir = base.join(format!("naru-hl-{}", Uuid::new_v4().simple()));
        fs::create_dir(&dir).unwrap();
        let original = dir.join("orig.db");
        let hardlink = dir.join("link.db");
        fs::write(&original, b"SQLite format 3\0").unwrap();
        if fs::hard_link(&original, &hardlink).is_ok() {
            let file = fs::File::open(&original).unwrap();
            assert_eq!(verify_regular_single_link_handle(&file), Err(READ_FAILED));
            drop(file);
            assert!(source_file(&original).is_err());
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
