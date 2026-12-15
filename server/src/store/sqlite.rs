//! Only fixed SQL is prepared. Bound byte slices live until the statement is finalized.
use crate::state::{
    persistence::{restore_row, Change},
    State, MAX_STATE_BYTES,
};
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    io,
    marker::PhantomData,
    path::Path,
    ptr, slice,
};

#[cfg_attr(windows, link(name = "winsqlite3"))]
#[cfg_attr(not(windows), link(name = "sqlite3"))]
extern "system" {
    fn sqlite3_open_v2(
        name: *const c_char,
        db: *mut *mut c_void,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close(db: *mut c_void) -> c_int;
    fn sqlite3_limit(db: *mut c_void, id: c_int, value: c_int) -> c_int;
    fn sqlite3_prepare_v2(
        db: *mut c_void,
        sql: *const c_char,
        len: c_int,
        stmt: *mut *mut c_void,
        tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_step(stmt: *mut c_void) -> c_int;
    fn sqlite3_finalize(stmt: *mut c_void) -> c_int;
    fn sqlite3_bind_blob(
        stmt: *mut c_void,
        pos: c_int,
        buf: *const c_void,
        len: c_int,
        destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> c_int;
    fn sqlite3_column_blob(stmt: *mut c_void, col: c_int) -> *const u8;
    fn sqlite3_column_bytes(stmt: *mut c_void, col: c_int) -> c_int;
    fn sqlite3_column_type(stmt: *mut c_void, col: c_int) -> c_int;
}
const TABLE: &CStr =
    c"CREATE TABLE records(k BLOB PRIMARY KEY NOT NULL, v BLOB NOT NULL) WITHOUT ROWID";

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid or unsupported server database",
    )
}
fn check(rc: i32) -> io::Result<()> {
    match rc {
        0 => Ok(()),
        11 | 26 => Err(invalid()),
        _ => Err(io::Error::other(format!("SQLite error {rc}"))),
    }
}
pub struct Database(*mut c_void);
// Migrates between blocking pool threads under exclusive writer ownership. No shared reader
// borrows this connection; HTTP readers only access immutable published State snapshots.
unsafe impl Send for Database {}
impl Drop for Database {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                sqlite3_close(self.0);
            }
        }
    }
}
struct Statement<'a>(*mut c_void, PhantomData<&'a Database>);
impl Drop for Statement<'_> {
    fn drop(&mut self) {
        unsafe {
            sqlite3_finalize(self.0);
        }
    }
}
impl Statement<'_> {
    fn step(&mut self) -> io::Result<bool> {
        match unsafe { sqlite3_step(self.0) } {
            100 => Ok(true),
            101 => Ok(false),
            code => {
                check(code)?;
                Err(invalid())
            }
        }
    }
    fn bytes(&self, col: i32) -> io::Result<&[u8]> {
        unsafe {
            let ty = sqlite3_column_type(self.0, col);
            if !matches!(ty, 3 | 4) {
                return Err(invalid());
            }
            let data = sqlite3_column_blob(self.0, col);
            let len = sqlite3_column_bytes(self.0, col) as usize;
            if len == 0 {
                return Ok(&[]);
            }
            if data.is_null() {
                return Err(invalid());
            }
            Ok(slice::from_raw_parts(data, len))
        }
    }
}
impl Database {
    pub fn open(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        let bytes = {
            use std::os::unix::ffi::OsStrExt;
            path.as_os_str().as_bytes()
        };
        #[cfg(not(unix))]
        let bytes = path.to_str().ok_or_else(invalid)?.as_bytes();
        let name = CString::new(bytes).map_err(|_| invalid())?;
        let mut raw = ptr::null_mut();
        // The main file was opened/created privately by the caller. Never implicitly create it.
        let rc = unsafe { sqlite3_open_v2(name.as_ptr(), &mut raw, 2, ptr::null()) };
        let db = Self(raw);
        check(rc)?;
        unsafe {
            sqlite3_limit(raw, 0, (MAX_STATE_BYTES + 1024) as i32);
            sqlite3_limit(raw, 7, 0);
        }
        db.run(c"PRAGMA trusted_schema=OFF")?;
        db.run(c"PRAGMA temp_store=MEMORY")?;
        db.run(c"PRAGMA secure_delete=ON")?;
        db.run(c"PRAGMA synchronous=FULL")?;
        Ok(db)
    }
    fn prepare(&self, sql: &CStr) -> io::Result<Statement<'_>> {
        let mut stmt = ptr::null_mut();
        check(unsafe { sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut stmt, ptr::null_mut()) })?;
        Ok(Statement(stmt, PhantomData))
    }
    pub(super) fn run(&self, sql: &CStr) -> io::Result<()> {
        let mut stmt = self.prepare(sql)?;
        while stmt.step()? {}
        Ok(())
    }
    pub fn enable_wal(&mut self) -> io::Result<()> {
        let mut stmt = self.prepare(c"PRAGMA journal_mode=WAL")?;
        if !stmt.step()? || stmt.bytes(0)? != b"wal" {
            return Err(io::Error::other("SQLite WAL unavailable"));
        }
        Ok(())
    }
    fn mutate(&self, change: &Change) -> io::Result<()> {
        let (sql, values): (&CStr, Vec<&[u8]>) = match &change.value {
            Some(value) => (
                c"INSERT OR REPLACE INTO records(k,v) VALUES(?1,?2)",
                vec![change.key.as_bytes(), value],
            ),
            None => (
                c"DELETE FROM records WHERE k=?1",
                vec![change.key.as_bytes()],
            ),
        };
        let mut stmt = self.prepare(sql)?;
        for (i, bytes) in values.iter().enumerate() {
            // SQLITE_STATIC. Input belongs to change and outlives stmt, including error paths.
            check(unsafe {
                sqlite3_bind_blob(
                    stmt.0,
                    i as i32 + 1,
                    bytes.as_ptr().cast(),
                    bytes.len() as i32,
                    None,
                )
            })?;
        }
        if stmt.step()? {
            return Err(invalid());
        }
        Ok(())
    }
    pub fn commit(&mut self, changes: &[Change], initializing: bool) -> io::Result<()> {
        self.run(c"BEGIN IMMEDIATE")?;
        let result = (|| {
            if initializing {
                self.run(TABLE)?;
            }
            for change in changes {
                self.mutate(change)?;
            }
            self.run(c"COMMIT")
        })();
        if result.is_err() {
            let _ = self.run(c"ROLLBACK");
        }
        result
    }
    pub fn load(&self) -> io::Result<State> {
        let mut schema = self.prepare(c"SELECT sql FROM main.sqlite_master ORDER BY name")?;
        if !schema.step()? || schema.bytes(0)? != TABLE.to_bytes() || schema.step()? {
            return Err(invalid());
        }
        let mut stmt = self.prepare(c"SELECT k,v FROM records ORDER BY k")?;
        let mut root = serde_json::Value::Null;
        let mut state_total = 0usize;
        let mut vs_total = 0usize;
        let mut vs_rows: Vec<(String, String, crate::state::vault_sync::VaultSyncRecord)> =
            Vec::new();
        while stmt.step()? {
            let key = stmt.bytes(0)?;
            let value = stmt.bytes(1)?;
            if key.len() > 160 {
                return Err(invalid());
            }
            let key_str = std::str::from_utf8(key).map_err(|_| invalid())?;
            if let Some(rest) = key_str.strip_prefix("vs:") {
                vs_total = vs_total.saturating_add(key.len() + value.len());
                if value.len() > crate::state::vault_sync::MAX_VAULT_RECORD_STORAGE_BYTES
                    || vs_total > crate::state::vault_sync::MAX_TOTAL_VAULT_SYNC_DB_BYTES
                {
                    return Err(invalid());
                }
                let (account_id, object_id) = rest.split_once('/').ok_or_else(invalid)?;
                if !crate::state::valid_id(account_id)
                    || !crate::state::vault_sync::valid_sync_object_id(object_id)
                {
                    return Err(invalid());
                }
                let record: crate::state::vault_sync::VaultSyncRecord =
                    serde_json::from_slice(value).map_err(|_| invalid())?;
                vs_rows.push((account_id.to_owned(), object_id.to_owned(), record));
            } else {
                state_total = state_total.saturating_add(key.len() + value.len());
                // The relational keys repeat account/collection names. Bound this before decoding.
                if state_total > MAX_STATE_BYTES * 4 {
                    return Err(invalid());
                }
                restore_row(&mut root, key_str, value)?;
            }
        }
        let mut state: State = serde_json::from_value(root).map_err(|_| invalid())?;
        for (account_id, object_id, record) in vs_rows {
            let account = state.accounts.get_mut(&account_id).ok_or_else(invalid)?;
            account
                .insert_restored_vault_sync(&account_id, object_id, record)
                .map_err(|_| invalid())?;
        }
        if !state.valid() {
            return Err(invalid());
        }
        Ok(state)
    }
}
