//! Minimal read-only bindings to the SQLite engine shipped with Windows.

use super::{
    web_url, Kind, Row, MAX_RESPONSE_BYTES, MAX_ROWS, MAX_TITLE_BYTES, MAX_URL_BYTES, READ_FAILED,
};
use serde_json::{json, Value};
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString, OsStr},
    ptr, slice, str,
    time::{Duration, Instant},
};

const SQLITE_OK: c_int = 0;
const SQLITE_DENY: c_int = 1;
const SQLITE_INTERRUPT: c_int = 9;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_INTEGER: c_int = 1;
const SQLITE_TEXT: c_int = 3;
const SQLITE_BLOB: c_int = 4;
const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;
const SQLITE_OPEN_URI: c_int = 0x0000_0040;
const SQLITE_DBCONFIG_TRUSTED_SCHEMA: c_int = 1017;
const SQLITE_LIMIT_LENGTH: c_int = 0;
const SQLITE_LIMIT_ATTACHED: c_int = 7;
const SQLITE_LIMIT_WORKER_THREADS: c_int = 11;
const SQLITE_READ: c_int = 20;
const SQLITE_SELECT: c_int = 21;
const PROGRESS_INTERVAL: c_int = 1_000;
const MAX_ENCRYPTED_SCAN_ROWS: usize = 50_000;

const QUERY_LIMIT: &str =
    "방문 기록 읽기 한도에 도달했습니다. 원본 브라우저에서 방문 기록 파일의 상태를 확인하세요.";
const OLD_SQLITE: &str = "이 Windows의 SQLite 버전은 안전한 방문 기록 가져오기를 지원하지 않습니다. Windows를 업데이트한 뒤 다시 시도하세요.";

// The limit applies before URLs and titles are loaded, so sorting an
// unindexed visit table can keep only the visit IDs and timestamps in memory.
const CHROMIUM_SQL: &CStr = c"
    SELECT u.url, u.title, recent.visit_time
    FROM (SELECT url, visit_time FROM main.visits ORDER BY visit_time DESC LIMIT ?1) AS recent
    LEFT JOIN main.urls AS u ON u.id = recent.url";
const FIREFOX_SQL: &CStr = c"
    SELECT p.url, p.title, recent.visit_date
    FROM (SELECT place_id, visit_date FROM main.moz_historyvisits ORDER BY visit_date DESC LIMIT ?1) AS recent
    LEFT JOIN main.moz_places AS p ON p.id = recent.place_id";
const CHROMIUM_SCHEMA: &CStr = c"
    SELECT sql FROM main.sqlite_master
    WHERE type = 'table' AND rootpage > 0 AND name IN ('visits', 'urls')";
const FIREFOX_SCHEMA: &CStr = c"
    SELECT sql FROM main.sqlite_master
    WHERE type = 'table' AND rootpage > 0 AND name IN ('moz_historyvisits', 'moz_places')";

#[derive(Clone, Copy)]
pub(crate) enum EncryptedStoreKind {
    Logins,
    Cookies,
    CreditCards,
}

const LOGIN_SCHEMA_SQL: &CStr =
    c"SELECT type, sql FROM main.sqlite_master WHERE name = 'logins'";
const COOKIE_SCHEMA_SQL: &CStr =
    c"SELECT type, sql FROM main.sqlite_master WHERE name = 'cookies'";
const CARD_SCHEMA_SQL: &CStr =
    c"SELECT type, sql FROM main.sqlite_master WHERE name = 'credit_cards'";

const LOGIN_SCAN_SQL: &CStr = c"SELECT password_value FROM main.logins LIMIT 50000";
const COOKIE_SCAN_SQL: &CStr = c"SELECT encrypted_value FROM main.cookies LIMIT 50000";
const CARD_SCAN_SQL: &CStr = c"SELECT card_number_encrypted FROM main.credit_cards LIMIT 50000";

struct ReadRules(&'static [(&'static [u8], &'static [&'static [u8]])]);

static SCHEMA_READS: ReadRules =
    ReadRules(&[(b"sqlite_master", &[b"sql", b"type", b"rootpage", b"name"])]);
static CHROMIUM_READS: ReadRules = ReadRules(&[
    (b"visits", &[b"url", b"visit_time"]),
    (b"urls", &[b"id", b"url", b"title"]),
]);
static FIREFOX_READS: ReadRules = ReadRules(&[
    (b"moz_historyvisits", &[b"place_id", b"visit_date"]),
    (b"moz_places", &[b"id", b"url", b"title"]),
]);
static LOGIN_READS: ReadRules = ReadRules(&[(b"logins", &[b"password_value"])]);
static COOKIE_READS: ReadRules = ReadRules(&[(b"cookies", &[b"encrypted_value"])]);
static CARD_READS: ReadRules = ReadRules(&[(b"credit_cards", &[b"card_number_encrypted"])]);

#[repr(C)]
struct Sqlite {
    _opaque: [u8; 0],
}

#[repr(C)]
struct SqliteStmt {
    _opaque: [u8; 0],
}

type Authorizer = unsafe extern "system" fn(
    *mut c_void,
    c_int,
    *const c_char,
    *const c_char,
    *const c_char,
    *const c_char,
) -> c_int;
type Progress = unsafe extern "system" fn(*mut c_void) -> c_int;

#[link(name = "winsqlite3")]
extern "system" {
    fn sqlite3_open_v2(
        filename: *const c_char,
        db: *mut *mut Sqlite,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close(db: *mut Sqlite) -> c_int;
    fn sqlite3_set_authorizer(db: *mut Sqlite, callback: Authorizer, data: *mut c_void) -> c_int;
    fn sqlite3_progress_handler(
        db: *mut Sqlite,
        steps: c_int,
        callback: Progress,
        data: *mut c_void,
    );
    fn sqlite3_limit(db: *mut Sqlite, id: c_int, limit: c_int) -> c_int;
    fn sqlite3_prepare_v2(
        db: *mut Sqlite,
        sql: *const c_char,
        length: c_int,
        stmt: *mut *mut SqliteStmt,
        tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_bind_int(stmt: *mut SqliteStmt, index: c_int, value: c_int) -> c_int;
    fn sqlite3_step(stmt: *mut SqliteStmt) -> c_int;
    fn sqlite3_finalize(stmt: *mut SqliteStmt) -> c_int;
    fn sqlite3_column_type(stmt: *mut SqliteStmt, col: c_int) -> c_int;
    fn sqlite3_column_bytes(stmt: *mut SqliteStmt, col: c_int) -> c_int;
    fn sqlite3_column_blob(stmt: *mut SqliteStmt, col: c_int) -> *const c_void;
    fn sqlite3_column_text(stmt: *mut SqliteStmt, col: c_int) -> *const u8;
    fn sqlite3_column_int64(stmt: *mut SqliteStmt, col: c_int) -> i64;
}

#[link(name = "winsqlite3")]
extern "C" {
    fn sqlite3_db_config(db: *mut Sqlite, operation: c_int, ...) -> c_int;
}

struct Budget {
    deadline: Instant,
    remaining: u32,
}

unsafe extern "system" fn check_progress(context: *mut c_void) -> c_int {
    // SQLite calls this synchronously with the Budget passed by Database::limit.
    let budget = unsafe { &mut *context.cast::<Budget>() };
    budget.remaining = budget.remaining.saturating_sub(1);
    c_int::from(budget.remaining == 0 || Instant::now() >= budget.deadline)
}

unsafe extern "system" fn authorize(
    context: *mut c_void,
    action: c_int,
    table: *const c_char,
    column: *const c_char,
    database: *const c_char,
    source: *const c_char,
) -> c_int {
    if !source.is_null() {
        return SQLITE_DENY;
    }
    if action == SQLITE_SELECT {
        return SQLITE_OK;
    }
    if action != SQLITE_READ || table.is_null() || column.is_null() || database.is_null() {
        return SQLITE_DENY;
    }
    // The static rules outlive the connection. The name pointers are valid C
    // strings provided by SQLite for this callback.
    let rules = unsafe { &*context.cast::<ReadRules>() };
    let (table, column, database) = unsafe {
        (
            CStr::from_ptr(table),
            CStr::from_ptr(column),
            CStr::from_ptr(database),
        )
    };
    if database == c"main"
        && rules.0.iter().any(|(name, columns)| {
            *name == table.to_bytes() && columns.contains(&column.to_bytes())
        })
    {
        SQLITE_OK
    } else {
        SQLITE_DENY
    }
}

struct Database {
    raw: *mut Sqlite,
    // SQLite can use the registered address until the connection is closed.
    budget: Box<Budget>,
}

impl Database {
    fn open(path: &OsStr, uri: bool) -> Result<Self, &'static str> {
        Self::open_with_timeout(path, uri, 6)
    }

    fn open_with_timeout(path: &OsStr, uri: bool, timeout_secs: u64) -> Result<Self, &'static str> {
        let path = CString::new(path.to_str().ok_or(READ_FAILED)?).map_err(|_| READ_FAILED)?;
        let flags = SQLITE_OPEN_READONLY | if uri { SQLITE_OPEN_URI } else { 0 };
        let mut raw = ptr::null_mut();
        // The path and output argument are valid through the call, and any
        // connection returned is owned by Database even on an open error.
        let code = unsafe { sqlite3_open_v2(path.as_ptr(), &mut raw, flags, ptr::null()) };
        let mut db = Self {
            raw,
            budget: Box::new(Budget {
                deadline: Instant::now() + Duration::from_secs(timeout_secs),
                remaining: 12_000,
            }),
        };
        check(code)?;

        // Refuse engines unable to disable schema-defined functions. SQLite
        // may parse the untrusted schema before the first SELECT is prepared.
        unsafe {
            if sqlite3_db_config(
                db.raw,
                SQLITE_DBCONFIG_TRUSTED_SCHEMA,
                0,
                ptr::null_mut::<c_int>(),
            ) != SQLITE_OK
            {
                return Err(OLD_SQLITE);
            }
            sqlite3_limit(db.raw, SQLITE_LIMIT_ATTACHED, 0);
            sqlite3_limit(db.raw, SQLITE_LIMIT_WORKER_THREADS, 0);
            sqlite3_limit(db.raw, SQLITE_LIMIT_LENGTH, 1024 * 1024);
        }
        let mut temp_store = db.prepare(c"PRAGMA temp_store=MEMORY")?;
        if temp_store.step()? {
            return Err(READ_FAILED);
        }
        drop(temp_store);
        unsafe {
            sqlite3_progress_handler(
                db.raw,
                PROGRESS_INTERVAL,
                check_progress,
                ptr::from_mut(db.budget.as_mut()).cast(),
            );
        }
        Ok(db)
    }

    fn authorize(&self, rules: &'static ReadRules) -> Result<(), &'static str> {
        // The read-only static rules outlive every callback invocation.
        check(unsafe {
            sqlite3_set_authorizer(self.raw, authorize, ptr::from_ref(rules).cast_mut().cast())
        })
    }

    fn prepare(&self, sql: &CStr) -> Result<Statement<'_>, &'static str> {
        let mut stmt = ptr::null_mut();
        // The SQL is fixed and NUL-terminated. SQLite owns its parsed copy.
        check(unsafe {
            sqlite3_prepare_v2(self.raw, sql.as_ptr(), -1, &mut stmt, ptr::null_mut())
        })?;
        Ok(Statement {
            raw: stmt,
            _db: self,
        })
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // Statements borrow the connection and have all been finalized.
            unsafe { sqlite3_close(self.raw) };
        }
    }
}

struct Statement<'a> {
    raw: *mut SqliteStmt,
    _db: &'a Database,
}

impl Statement<'_> {
    fn step(&mut self) -> Result<bool, &'static str> {
        match unsafe { sqlite3_step(self.raw) } {
            SQLITE_ROW => Ok(true),
            SQLITE_DONE => Ok(false),
            code => Err(error(code)),
        }
    }

    fn integer(&self, col: c_int) -> Option<i64> {
        // Only integer SQLite cells are accepted as timestamps.
        unsafe {
            (sqlite3_column_type(self.raw, col) == SQLITE_INTEGER)
                .then(|| sqlite3_column_int64(self.raw, col))
        }
    }

    fn text(&self, col: c_int, max_bytes: usize) -> Option<&[u8]> {
        unsafe {
            if sqlite3_column_type(self.raw, col) != SQLITE_TEXT {
                return None;
            }
            let data = sqlite3_column_text(self.raw, col);
            let len = usize::try_from(sqlite3_column_bytes(self.raw, col)).ok()?;
            if data.is_null() {
                return None;
            }
            // SQLite owns the data until the next step or finalization.
            Some(slice::from_raw_parts(data, len.min(max_bytes)))
        }
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        unsafe { sqlite3_finalize(self.raw) };
    }
}

fn check(code: c_int) -> Result<(), &'static str> {
    if code == SQLITE_OK {
        Ok(())
    } else {
        Err(error(code))
    }
}

fn error(code: c_int) -> &'static str {
    if code == SQLITE_INTERRUPT {
        QUERY_LIMIT
    } else {
        READ_FAILED
    }
}

pub(super) fn read(path: &OsStr, uri: bool, kind: Kind) -> Result<Value, &'static str> {
    let db = Database::open(path, uri)?;
    let (schema, query, rules) = match kind {
        Kind::Chromium => (CHROMIUM_SCHEMA, CHROMIUM_SQL, &CHROMIUM_READS),
        Kind::Firefox => (FIREFOX_SCHEMA, FIREFOX_SQL, &FIREFOX_READS),
    };
    db.authorize(&SCHEMA_READS)?;
    {
        let mut schema = db.prepare(schema)?;
        for _ in 0..2 {
            if !schema.step()?
                || !schema
                    .text(0, 13)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"CREATE TABLE "))
            {
                return Err(READ_FAILED);
            }
        }
        if schema.step()? {
            return Err(READ_FAILED);
        }
    }
    db.authorize(rules)?;
    let mut stmt = db.prepare(query)?;
    check(unsafe { sqlite3_bind_int(stmt.raw, 1, MAX_ROWS as c_int) })?;

    let mut rows = Vec::new();
    let mut buffer = Vec::new();
    let mut bytes = 64; // Response object, brackets, and truncation flag.
    let mut truncated = true;
    for _ in 0..MAX_ROWS {
        match stmt.step() {
            Ok(true) => {}
            Ok(false) => {
                truncated = false;
                break;
            }
            Err(QUERY_LIMIT) if !rows.is_empty() => break,
            Err(reason) => return Err(reason),
        }
        let Some(time_usec) = stmt.integer(2).and_then(|source| kind.time_usec(source)) else {
            continue;
        };
        let Some(url) = stmt.text(0, MAX_URL_BYTES + 1).and_then(web_url) else {
            continue;
        };
        let title = stmt
            .text(1, MAX_TITLE_BYTES)
            .map(display_title)
            .unwrap_or_default();
        let row = Row {
            url,
            title,
            time_usec,
        };
        buffer.clear();
        serde_json::to_writer(&mut buffer, &row).map_err(|_| READ_FAILED)?;
        bytes += buffer.len() + 1;
        if bytes > MAX_RESPONSE_BYTES {
            break;
        }
        rows.push(row);
    }
    Ok(json!({ "rows": rows, "truncated": truncated }))
}

fn display_title(bytes: &[u8]) -> String {
    let text = match str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or_default(),
    };
    text.trim_matches(|c: char| c.is_whitespace() || c.is_control())
        .to_owned()
}

pub(crate) fn count_encrypted_blobs(
    path: &OsStr,
    uri: bool,
    kind: EncryptedStoreKind,
) -> Result<(usize, usize), &'static str> {
    let db = Database::open_with_timeout(path, uri, 3)?;
    let (schema_sql, scan_sql, reads) = match kind {
        EncryptedStoreKind::Logins => (LOGIN_SCHEMA_SQL, LOGIN_SCAN_SQL, &LOGIN_READS),
        EncryptedStoreKind::Cookies => (COOKIE_SCHEMA_SQL, COOKIE_SCAN_SQL, &COOKIE_READS),
        EncryptedStoreKind::CreditCards => (CARD_SCHEMA_SQL, CARD_SCAN_SQL, &CARD_READS),
    };
    db.authorize(&SCHEMA_READS)?;
    {
        let mut schema = db.prepare(schema_sql)?;
        if !schema.step()? {
            return Ok((0, 0));
        }
        let kind_ok = schema
            .text(0, 16)
            .is_some_and(|kind_bytes| kind_bytes == b"table");
        let sql_ok = schema
            .text(1, 13)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"CREATE TABLE "));
        if !kind_ok || !sql_ok || schema.step()? {
            return Err(READ_FAILED);
        }
    }
    db.authorize(reads)?;
    let mut stmt = db.prepare(scan_sql)?;
    let mut v20_count = 0usize;
    let mut other_encrypted_count = 0usize;
    for _ in 0..MAX_ENCRYPTED_SCAN_ROWS {
        if !stmt.step()? {
            break;
        }
        let col_type = unsafe { sqlite3_column_type(stmt.raw, 0) };
        let (ptr, len_raw): (*const u8, c_int) = match col_type {
            SQLITE_BLOB => unsafe {
                let data = sqlite3_column_blob(stmt.raw, 0).cast::<u8>();
                let len = sqlite3_column_bytes(stmt.raw, 0);
                (data, len)
            },
            SQLITE_TEXT => unsafe {
                let data = sqlite3_column_text(stmt.raw, 0);
                let len = sqlite3_column_bytes(stmt.raw, 0);
                (data, len)
            },
            _ => continue,
        };
        let Ok(len) = usize::try_from(len_raw) else {
            continue;
        };
        if len == 0 || ptr.is_null() {
            continue;
        }
        let prefix = unsafe { slice::from_raw_parts(ptr, len.min(3)) };
        if prefix == b"v20" {
            v20_count += 1;
        } else {
            other_encrypted_count += 1;
        }
    }
    Ok((v20_count, other_encrypted_count))
}

#[cfg(test)]
pub(crate) mod fixture {
    use super::*;
    use std::path::Path;

    const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
    const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;

    #[link(name = "winsqlite3")]
    extern "system" {
        fn sqlite3_exec(
            db: *mut Sqlite,
            sql: *const c_char,
            callback: Option<
                unsafe extern "system" fn(
                    *mut c_void,
                    c_int,
                    *mut *mut c_char,
                    *mut *mut c_char,
                ) -> c_int,
            >,
            data: *mut c_void,
            error: *mut *mut c_char,
        ) -> c_int;
    }

    pub(crate) struct FixtureDb(*mut Sqlite);

    impl FixtureDb {
        pub(crate) fn create(path: &Path) -> Self {
            let path = CString::new(path.to_str().unwrap()).unwrap();
            let mut db = ptr::null_mut();
            assert_eq!(
                unsafe {
                    sqlite3_open_v2(
                        path.as_ptr(),
                        &mut db,
                        SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE,
                        ptr::null(),
                    )
                },
                SQLITE_OK,
            );
            Self(db)
        }

        pub(crate) fn exec(&self, sql: &CStr) {
            assert_eq!(
                unsafe {
                    sqlite3_exec(self.0, sql.as_ptr(), None, ptr::null_mut(), ptr::null_mut())
                },
                SQLITE_OK
            );
        }
    }

    impl Drop for FixtureDb {
        fn drop(&mut self) {
            assert_eq!(unsafe { sqlite3_close(self.0) }, SQLITE_OK);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;

    #[test]
    fn count_encrypted_blobs_distinguishes_v20_other_and_absent_tables() {
        let dir = TestDir::new();

        let empty_db_path = dir.path().join("EmptyData");
        drop(fixture::FixtureDb::create(&empty_db_path));
        assert_eq!(
            count_encrypted_blobs(empty_db_path.as_os_str(), false, EncryptedStoreKind::Logins),
            Ok((0, 0))
        );

        let logins_path = dir.path().join("Login Data");
        let db = fixture::FixtureDb::create(&logins_path);
        db.exec(c"
            CREATE TABLE logins(id INTEGER PRIMARY KEY, password_value BLOB);
            INSERT INTO logins VALUES
                (1, X'763230deadbeef'),
                (2, 'v20textprefix'),
                (3, X'763130010203'),
                (4, X''),
                (5, NULL);
        ");
        drop(db);
        assert_eq!(
            count_encrypted_blobs(logins_path.as_os_str(), false, EncryptedStoreKind::Logins),
            Ok((2, 1))
        );

        let view_db_path = dir.path().join("Disguised");
        let vdb = fixture::FixtureDb::create(&view_db_path);
        vdb.exec(c"
            CREATE TABLE raw(encrypted_value BLOB);
            CREATE VIEW cookies AS SELECT encrypted_value FROM raw;
        ");
        drop(vdb);
        assert_eq!(
            count_encrypted_blobs(view_db_path.as_os_str(), false, EncryptedStoreKind::Cookies),
            Err(READ_FAILED)
        );
    }
}
