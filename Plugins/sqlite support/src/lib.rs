//! SQLite integration for Fusion/CSquared.
//!
//! This crate provides a small, safe(ish) Rust wrapper over the bundled SQLite
//! amalgamation. Native handles are owned and finalized deterministically.

use std::ffi::{CStr, CString};
use std::fmt;
use std::marker::PhantomData;
use std::os::raw::{c_char, c_int, c_void};
use std::ptr::{self, NonNull};
use std::slice;

pub const PLUGIN_ID: &str = "platform.sqlite";

#[repr(C)]
struct Sqlite3 {
    _private: [u8; 0],
}
#[repr(C)]
struct Sqlite3Stmt {
    _private: [u8; 0],
}
#[repr(C)]
struct Sqlite3Backup { _private: [u8; 0] }

type Destructor = Option<unsafe extern "C" fn(*mut c_void)>;

#[link(name = "sqlite3", kind = "static")]
extern "C" {
    fn sqlite3_open_v2(
        filename: *const c_char,
        db: *mut *mut Sqlite3,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close_v2(db: *mut Sqlite3) -> c_int;
    fn sqlite3_errmsg(db: *mut Sqlite3) -> *const c_char;
    fn sqlite3_exec(
        db: *mut Sqlite3,
        sql: *const c_char,
        callback: Option<unsafe extern "C" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int>,
        arg: *mut c_void,
        errmsg: *mut *mut c_char,
    ) -> c_int;
    fn sqlite3_free(ptr: *mut c_void);
    fn sqlite3_prepare_v2(db: *mut Sqlite3, sql: *const c_char, n: c_int, stmt: *mut *mut Sqlite3Stmt, tail: *mut *const c_char) -> c_int;
    fn sqlite3_finalize(stmt: *mut Sqlite3Stmt) -> c_int;
    fn sqlite3_step(stmt: *mut Sqlite3Stmt) -> c_int;
    fn sqlite3_reset(stmt: *mut Sqlite3Stmt) -> c_int;
    fn sqlite3_clear_bindings(stmt: *mut Sqlite3Stmt) -> c_int;
    fn sqlite3_bind_parameter_count(stmt: *mut Sqlite3Stmt) -> c_int;
    fn sqlite3_bind_parameter_index(stmt: *mut Sqlite3Stmt, name: *const c_char) -> c_int;
    fn sqlite3_bind_null(stmt: *mut Sqlite3Stmt, index: c_int) -> c_int;
    fn sqlite3_bind_int64(stmt: *mut Sqlite3Stmt, index: c_int, value: i64) -> c_int;
    fn sqlite3_bind_double(stmt: *mut Sqlite3Stmt, index: c_int, value: f64) -> c_int;
    fn sqlite3_bind_text(stmt: *mut Sqlite3Stmt, index: c_int, value: *const c_char, len: c_int, destructor: Destructor) -> c_int;
    fn sqlite3_bind_blob(stmt: *mut Sqlite3Stmt, index: c_int, value: *const c_void, len: c_int, destructor: Destructor) -> c_int;
    fn sqlite3_column_count(stmt: *mut Sqlite3Stmt) -> c_int;
    fn sqlite3_column_name(stmt: *mut Sqlite3Stmt, index: c_int) -> *const c_char;
    fn sqlite3_column_type(stmt: *mut Sqlite3Stmt, index: c_int) -> c_int;
    fn sqlite3_column_int64(stmt: *mut Sqlite3Stmt, index: c_int) -> i64;
    fn sqlite3_column_double(stmt: *mut Sqlite3Stmt, index: c_int) -> f64;
    fn sqlite3_column_text(stmt: *mut Sqlite3Stmt, index: c_int) -> *const u8;
    fn sqlite3_column_blob(stmt: *mut Sqlite3Stmt, index: c_int) -> *const c_void;
    fn sqlite3_column_bytes(stmt: *mut Sqlite3Stmt, index: c_int) -> c_int;
    fn sqlite3_last_insert_rowid(db: *mut Sqlite3) -> i64;
    fn sqlite3_changes(db: *mut Sqlite3) -> c_int;
    fn sqlite3_busy_timeout(db: *mut Sqlite3, ms: c_int) -> c_int;
    fn sqlite3_extended_errcode(db: *mut Sqlite3) -> c_int;
    fn sqlite3_backup_init(dest: *mut Sqlite3, dest_name: *const c_char, src: *mut Sqlite3, src_name: *const c_char) -> *mut Sqlite3Backup;
    fn sqlite3_backup_step(backup: *mut Sqlite3Backup, pages: c_int) -> c_int;
    fn sqlite3_backup_finish(backup: *mut Sqlite3Backup) -> c_int;
    fn sqlite3_errcode(db: *mut Sqlite3) -> c_int;
    #[cfg(feature = "sqlcipher")]
    fn sqlite3_key(db: *mut Sqlite3, key: *const c_void, key_len: c_int) -> c_int;
    #[cfg(feature = "sqlcipher")]
    fn sqlite3_rekey(db: *mut Sqlite3, key: *const c_void, key_len: c_int) -> c_int;
}

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_INTEGER: c_int = 1;
const SQLITE_FLOAT: c_int = 2;
const SQLITE_TEXT: c_int = 3;
const SQLITE_BLOB: c_int = 4;
const SQLITE_NULL: c_int = 5;
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;
const SQLITE_OPEN_URI: c_int = 0x0000_0040;
const SQLITE_BUSY: c_int = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub code: i32,
    pub message: String,
}
impl Error {
    fn new(code: i32, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SQLite error {}: {}", self.code, self.message)
    }
}
impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Values accepted by SQLite parameter binding and returned by column reads.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

/// An owned SQLite database connection.
pub struct Connection {
    handle: Option<NonNull<Sqlite3>>,
}

impl Connection {
    /// Open a database, creating it when it does not already exist.
    pub fn open(path: &str) -> Result<Self> {
        Self::open_with_mode(path, OpenMode::ReadWriteCreate)
    }

    /// Open a database with an explicit access mode.
    pub fn open_with_mode(path: &str, mode: OpenMode) -> Result<Self> {
        let path = CString::new(path)
            .map_err(|_| Error::new(-1, "database path contains an interior NUL byte"))?;
        let mut raw = ptr::null_mut();
        let flags = match mode {
            OpenMode::ReadWriteCreate => SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE,
            OpenMode::ReadWrite => SQLITE_OPEN_READWRITE,
            OpenMode::ReadOnly => SQLITE_OPEN_READONLY,
        };
        let rc = unsafe { sqlite3_open_v2(path.as_ptr(), &mut raw, flags | if path.to_bytes().starts_with(b"file:") { SQLITE_OPEN_URI } else { 0 }, ptr::null()) };
        let handle = NonNull::new(raw);
        if rc != SQLITE_OK {
            let message = handle
                .map(|h| unsafe { CStr::from_ptr(sqlite3_errmsg(h.as_ptr())).to_string_lossy().into_owned() })
                .unwrap_or_else(|| "could not allocate SQLite connection".to_string());
            if let Some(h) = handle {
                unsafe { sqlite3_close_v2(h.as_ptr()); }
            }
            return Err(Error::new(rc, message));
        }
        Ok(Self { handle })
    }

    fn raw(&self) -> Result<*mut Sqlite3> {
        self.handle.map(NonNull::as_ptr).ok_or_else(|| Error::new(-1, "database connection is closed"))
    }

    fn error(&self, code: c_int) -> Error {
        let code = self.handle.map(|h| unsafe { let extended = sqlite3_extended_errcode(h.as_ptr()); if extended != SQLITE_OK { extended } else { code } }).unwrap_or(code);
        let message = self.handle
            .map(|h| unsafe { CStr::from_ptr(sqlite3_errmsg(h.as_ptr())).to_string_lossy().into_owned() })
            .unwrap_or_else(|| "database connection is closed".to_string());
        Error::new(code, message)
    }

    /// Execute one or more SQL statements that do not need row-by-row results.
    pub fn execute(&self, sql: &str) -> Result<()> {
        let db = self.raw()?;
        let sql = CString::new(sql).map_err(|_| Error::new(-1, "SQL contains an interior NUL byte"))?;
        let mut error_message = ptr::null_mut();
        let rc = unsafe { sqlite3_exec(db, sql.as_ptr(), None, ptr::null_mut(), &mut error_message) };
        if rc == SQLITE_OK {
            return Ok(());
        }
        let message = if error_message.is_null() {
            self.error(rc).message
        } else {
            let text = unsafe { CStr::from_ptr(error_message).to_string_lossy().into_owned() };
            unsafe { sqlite3_free(error_message.cast()); }
            text
        };
        let code = self.error(rc).code;
        Err(Error::new(code, message))
    }

    /// Compile SQL into a reusable prepared statement.
    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>> {
        let db = self.raw()?;
        let sql = CString::new(sql).map_err(|_| Error::new(-1, "SQL contains an interior NUL byte"))?;
        let mut raw = ptr::null_mut();
        let rc = unsafe { sqlite3_prepare_v2(db, sql.as_ptr(), -1, &mut raw, ptr::null_mut()) };
        if rc != SQLITE_OK {
            return Err(self.error(rc));
        }
        let handle = NonNull::new(raw).ok_or_else(|| Error::new(-1, "SQL did not contain a statement"))?;
        Ok(Statement { handle, connection: self, _connection_borrow: PhantomData })
    }

    /// Number of rows changed by the most recent INSERT, UPDATE, or DELETE.
    pub fn changes(&self) -> Result<u64> {
        Ok(unsafe { sqlite3_changes(self.raw()?) as u64 })
    }

    /// Row ID generated by the most recent successful INSERT.
    pub fn last_insert_rowid(&self) -> Result<i64> {
        Ok(unsafe { sqlite3_last_insert_rowid(self.raw()?) })
    }

    /// Open a private in-memory database. It disappears when its connection closes.
    pub fn open_in_memory() -> Result<Self> { Self::open(":memory:") }

    /// Open a named in-memory database shared by connections using the same name.
    /// Keep at least one connection alive while other connections use it.
    pub fn open_shared_memory(name: &str) -> Result<Self> {
        if name.is_empty() || name.contains('?') || name.contains('#') {
            return Err(Error::new(-1, "shared in-memory database name must be non-empty and cannot contain '?' or '#'"));
        }
        Self::open(&format!("file:{name}?mode=memory&cache=shared"))
    }

    /// Configure SQLite's lock wait. Zero disables waiting; values are milliseconds.
    pub fn busy_timeout(&self, milliseconds: u64) -> Result<()> {
        let ms = c_int::try_from(milliseconds).map_err(|_| Error::new(-1, "busy timeout exceeds SQLite's integer range"))?;
        let rc = unsafe { sqlite3_busy_timeout(self.raw()?, ms) };
        if rc == SQLITE_OK { Ok(()) } else { Err(self.error(rc)) }
    }

    /// Enable WAL journaling. WAL is not supported for in-memory databases.
    pub fn enable_wal(&self) -> Result<()> {
        let mut stmt = self.prepare("PRAGMA journal_mode=WAL")?;
        let row = stmt.fetch_row()?.ok_or_else(|| Error::new(-1, "SQLite did not return a journal mode"))?;
        match row.first() {
            Some(Value::Text(mode)) if mode.eq_ignore_ascii_case("wal") => Ok(()),
            Some(Value::Text(mode)) => Err(Error::new(-1, format!("SQLite selected journal mode '{mode}' instead of WAL"))),
            _ => Err(Error::new(-1, "SQLite returned an invalid journal mode")),
        }
    }

    /// Create a consistent copy of this database at `destination`.
    pub fn backup_to(&self, destination: &Connection) -> Result<()> {
        let src = self.raw()?;
        let dst = destination.raw()?;
        let main = CString::new("main").unwrap();
        let backup = unsafe { sqlite3_backup_init(dst, main.as_ptr(), src, main.as_ptr()) };
        let backup = NonNull::new(backup).ok_or_else(|| destination.error(unsafe { sqlite3_errcode(dst) }))?;
        let result = loop {
            let rc = unsafe { sqlite3_backup_step(backup.as_ptr(), 128) };
            if rc == SQLITE_DONE { break rc; }
            if rc == SQLITE_OK { continue; }
            // Avoid an unbounded retry loop if another connection holds a lock.
            break rc;
        }
        let finish = unsafe { sqlite3_backup_finish(backup.as_ptr()) };
        if result == SQLITE_DONE {
            if finish == SQLITE_OK { Ok(()) } else { Err(destination.error(finish)) }
        } else {
            Err(destination.error(result))
        }
    }

    /// Apply versioned SQL migrations in order and atomically per migration.
    /// Migration versions must be strictly increasing and unique.
    pub fn migrate(&self, migrations: &[Migration]) -> Result<u64> {
        self.execute("CREATE TABLE IF NOT EXISTS __fusion_schema_migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL, applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)")?;
        let mut current = self.prepare("SELECT COALESCE(MAX(version), 0) FROM __fusion_schema_migrations")?;
        let current_version = match current.fetch_row()?.and_then(|r| r.into_iter().next()) {
            Some(Value::Integer(v)) => v as u64,
            _ => 0,
        };
        drop(current);
        let mut previous = 0;
        for migration in migrations {
            if migration.version == 0 || migration.version > i64::MAX as u64 || migration.version <= previous {
                return Err(Error::new(-1, "migration versions must be positive, fit in SQLite INTEGER, and be strictly increasing"));
            }
            previous = migration.version;
            if migration.version <= current_version { continue; }
            let tx = self.transaction()?;
            tx.execute(migration.sql)?;
            let mut record = self.prepare("INSERT INTO __fusion_schema_migrations(version, name) VALUES (?, ?)")?;
            record.bind_all(&[Value::Integer(migration.version as i64), Value::Text(migration.name.to_string())])?;
            record.execute()?;
            drop(record);
            tx.commit()?;
        }
        let mut version = self.prepare("SELECT COALESCE(MAX(version), 0) FROM __fusion_schema_migrations")?;
        let result = match version.fetch_row()?.and_then(|r| r.into_iter().next()) { Some(Value::Integer(v)) => v as u64, _ => 0 };
        Ok(result)
    }

    /// Begin a transaction. Dropping it without commit rolls it back.
    pub fn transaction(&self) -> Result<Transaction<'_>> {
        self.execute("BEGIN IMMEDIATE")?;
        Ok(Transaction { connection: self, active: true })
    }

    /// Apply a SQLCipher key. Requires building with the `sqlcipher` feature and
    /// a SQLCipher amalgamation; the bundled stock SQLite does not provide encryption.
    #[cfg(feature = "sqlcipher")]
    pub fn set_encryption_key(&self, key: &[u8]) -> Result<()> {
        let len = c_int::try_from(key.len()).map_err(|_| Error::new(-1, "encryption key is too long"))?;
        let rc = unsafe { sqlite3_key(self.raw()?, key.as_ptr().cast(), len) };
        if rc == SQLITE_OK { Ok(()) } else { Err(self.error(rc)) }
    }

    /// Change the SQLCipher key for an already encrypted database.
    #[cfg(feature = "sqlcipher")]
    pub fn rekey(&self, key: &[u8]) -> Result<()> {
        let len = c_int::try_from(key.len()).map_err(|_| Error::new(-1, "encryption key is too long"))?;
        let rc = unsafe { sqlite3_rekey(self.raw()?, key.as_ptr().cast(), len) };
        if rc == SQLITE_OK { Ok(()) } else { Err(self.error(rc)) }
    }

    /// Explicitly close the database. Statements must be dropped first.
    pub fn close(mut self) -> Result<()> {
        let handle = self.handle.take().expect("connection handle is present");
        let rc = unsafe { sqlite3_close_v2(handle.as_ptr()) };
        if rc == SQLITE_OK { Ok(()) } else { Err(Error::new(rc, "could not close SQLite connection")) }
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            unsafe { sqlite3_close_v2(handle.as_ptr()); }
        }
    }
}

/// A SQL migration. Versions must increase monotonically.
#[derive(Debug, Clone, Copy)]
pub struct Migration<'a> {
    pub version: u64,
    pub name: &'a str,
    pub sql: &'a str,
}

/// RAII transaction. Commit explicitly; otherwise drop performs a rollback.
pub struct Transaction<'conn> {
    connection: &'conn Connection,
    active: bool,
}
impl Transaction<'_> {
    pub fn execute(&self, sql: &str) -> Result<()> { self.connection.execute(sql) }
    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>> { self.connection.prepare(sql) }
    pub fn commit(mut self) -> Result<()> {
        self.connection.execute("COMMIT")?;
        self.active = false;
        Ok(())
    }
    pub fn rollback(mut self) -> Result<()> {
        self.connection.execute("ROLLBACK")?;
        self.active = false;
        Ok(())
    }
}
impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if self.active { let _ = self.connection.execute("ROLLBACK"); }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    ReadWriteCreate,
    ReadWrite,
    ReadOnly,
}

/// A prepared statement borrowing its connection. It is finalized on drop.
pub struct Statement<'conn> {
    handle: NonNull<Sqlite3Stmt>,
    connection: &'conn Connection,
    _connection_borrow: PhantomData<&'conn Connection>,
}

impl Statement<'_> {
    fn raw(&self) -> *mut Sqlite3Stmt { self.handle.as_ptr() }

    fn check(&self, rc: c_int) -> Result<()> {
        if rc == SQLITE_OK { Ok(()) } else { Err(self.connection.error(rc)) }
    }

    /// Number of bind parameters in this statement.
    pub fn parameter_count(&self) -> usize {
        unsafe { sqlite3_bind_parameter_count(self.raw()).max(0) as usize }
    }

    /// Find a named parameter (for example `:user_id`). Returns a 1-based index.
    pub fn parameter_index(&self, name: &str) -> Result<Option<usize>> {
        let name = CString::new(name).map_err(|_| Error::new(-1, "parameter name contains an interior NUL byte"))?;
        let index = unsafe { sqlite3_bind_parameter_index(self.raw(), name.as_ptr()) };
        Ok(if index == 0 { None } else { Some(index as usize) })
    }

    /// Bind one value to a 1-based parameter index.
    pub fn bind(&mut self, index: usize, value: &Value) -> Result<()> {
        if index == 0 || index > self.parameter_count() {
            return Err(Error::new(-1, format!("parameter index {index} is out of range")));
        }
        let i = index as c_int;
        let rc = unsafe {
            match value {
                Value::Null => sqlite3_bind_null(self.raw(), i),
                Value::Integer(v) => sqlite3_bind_int64(self.raw(), i, *v),
                Value::Real(v) => sqlite3_bind_double(self.raw(), i, *v),
                Value::Text(v) => {
                    let bytes = v.as_bytes();
                    if bytes.len() > c_int::MAX as usize { return Err(Error::new(-1, "text parameter is too large")); }
                    sqlite3_bind_text(self.raw(), i, bytes.as_ptr().cast(), bytes.len() as c_int, transient_destructor())
                }
                Value::Blob(v) => {
                    if v.len() > c_int::MAX as usize { return Err(Error::new(-1, "blob parameter is too large")); }
                    sqlite3_bind_blob(self.raw(), i, v.as_ptr().cast(), v.len() as c_int, transient_destructor())
                }
            }
        };
        self.check(rc)
    }

    /// Bind a slice of values starting at parameter 1.
    pub fn bind_all(&mut self, values: &[Value]) -> Result<()> {
        if values.len() != self.parameter_count() {
            return Err(Error::new(-1, format!(
                "expected {} parameters, received {}", self.parameter_count(), values.len()
            )));
        }
        for (index, value) in values.iter().enumerate() {
            self.bind(index + 1, value)?;
        }
        Ok(())
    }

    /// Advance the statement. Returns true when a row is available, false at completion.
    pub fn step(&mut self) -> Result<bool> {
        let rc = unsafe { sqlite3_step(self.raw()) };
        match rc {
            SQLITE_ROW => Ok(true),
            SQLITE_DONE => Ok(false),
            other => Err(self.connection.error(other)),
        }
    }

    /// Fetch the next row, decoding all columns into owned Rust values.
    pub fn fetch_row(&mut self) -> Result<Option<Vec<Value>>> {
        if !self.step()? { return Ok(None); }
        let count = unsafe { sqlite3_column_count(self.raw()) };
        let mut row = Vec::with_capacity(count as usize);
        for index in 0..count as usize {
            row.push(self.column_value(index)?);
        }
        Ok(Some(row))
    }

    /// Read one column in the current row using a zero-based column index.
    pub fn column_value(&self, index: usize) -> Result<Value> {
        let count = unsafe { sqlite3_column_count(self.raw()).max(0) as usize };
        if index >= count {
            return Err(Error::new(-1, format!("column index {index} is out of range")));
        }
        let i = index as c_int;
        let kind = unsafe { sqlite3_column_type(self.raw(), i) };
        Ok(unsafe {
            match kind {
                SQLITE_INTEGER => Value::Integer(sqlite3_column_int64(self.raw(), i)),
                SQLITE_FLOAT => Value::Real(sqlite3_column_double(self.raw(), i)),
                SQLITE_TEXT => {
                    let len = sqlite3_column_bytes(self.raw(), i).max(0) as usize;
                    let ptr = sqlite3_column_text(self.raw(), i);
                    if len == 0 { Value::Text(String::new()) }
                    else { Value::Text(String::from_utf8_lossy(slice::from_raw_parts(ptr, len)).into_owned()) }
                }
                SQLITE_BLOB => {
                    let len = sqlite3_column_bytes(self.raw(), i).max(0) as usize;
                    let ptr = sqlite3_column_blob(self.raw(), i);
                    if len == 0 { Value::Blob(Vec::new()) }
                    else { Value::Blob(slice::from_raw_parts(ptr.cast::<u8>(), len).to_vec()) }
                }
                SQLITE_NULL => Value::Null,
                _ => Value::Null,
            }
        })
    }

    /// Read a column name using a zero-based column index.
    pub fn column_name(&self, index: usize) -> Result<String> {
        let count = unsafe { sqlite3_column_count(self.raw()).max(0) as usize };
        if index >= count {
            return Err(Error::new(-1, format!("column index {index} is out of range")));
        }
        let name = unsafe { sqlite3_column_name(self.raw(), index as c_int) };
        if name.is_null() { return Ok(String::new()); }
        Ok(unsafe { CStr::from_ptr(name).to_string_lossy().into_owned() })
    }

    pub fn column_count(&self) -> usize {
        unsafe { sqlite3_column_count(self.raw()).max(0) as usize }
    }

    /// Run a statement to completion, discarding any returned rows.
    pub fn execute(&mut self) -> Result<()> {
        while self.step()? {}
        Ok(())
    }

    /// Reset the statement so it can be executed again.
    pub fn reset(&mut self) -> Result<()> {
        let rc = unsafe { sqlite3_reset(self.raw()) };
        self.check(rc)?;
        let rc = unsafe { sqlite3_clear_bindings(self.raw()) };
        self.check(rc)
    }
}
impl Drop for Statement<'_> {
    fn drop(&mut self) {
        unsafe { sqlite3_finalize(self.raw()); }
    }
}

fn transient_destructor() -> Destructor {
    // SQLite's SQLITE_TRANSIENT sentinel tells SQLite to copy bound data.
    Some(unsafe { std::mem::transmute::<isize, unsafe extern "C" fn(*mut c_void)>(-1) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_inserts_binds_and_reads_rows() {
        let db = Connection::open(":memory:").unwrap();
        db.execute("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, age INTEGER, note BLOB)")
            .unwrap();

        let mut insert = db.prepare("INSERT INTO users (name, age, note) VALUES (?, ?, ?)").unwrap();
        insert.bind_all(&[
            Value::Text("Ada".into()),
            Value::Integer(37),
            Value::Blob(vec![0, 1, 2, 255]),
        ]).unwrap();
        insert.execute().unwrap();
        drop(insert);

        assert_eq!(db.last_insert_rowid().unwrap(), 1);
        assert_eq!(db.changes().unwrap(), 1);

        let mut query = db.prepare("SELECT id, name, age, note FROM users WHERE name = ?").unwrap();
        query.bind(1, &Value::Text("Ada".into())).unwrap();
        let row = query.fetch_row().unwrap().unwrap();
        assert_eq!(row, vec![
            Value::Integer(1),
            Value::Text("Ada".into()),
            Value::Integer(37),
            Value::Blob(vec![0, 1, 2, 255]),
        ]);
        assert!(query.fetch_row().unwrap().is_none());
    }

    #[test]
    fn supports_null_and_named_parameters() {
        let db = Connection::open(":memory:").unwrap();
        let mut stmt = db.prepare("SELECT :value").unwrap();
        let index = stmt.parameter_index(":value").unwrap().unwrap();
        stmt.bind(index, &Value::Null).unwrap();
        assert_eq!(stmt.fetch_row().unwrap().unwrap(), vec![Value::Null]);
    }

    #[test]
    fn transactions_commit_and_rollback_on_drop() {
        let db = Connection::open_in_memory().unwrap();
        db.execute("CREATE TABLE t(v INTEGER)").unwrap();
        { let tx = db.transaction().unwrap(); tx.execute("INSERT INTO t VALUES (1)").unwrap(); }
        let mut q = db.prepare("SELECT count(*) FROM t").unwrap();
        assert_eq!(q.fetch_row().unwrap().unwrap(), vec![Value::Integer(0)]);
        drop(q);
        let tx = db.transaction().unwrap(); tx.execute("INSERT INTO t VALUES (2)").unwrap(); tx.commit().unwrap();
        let mut q = db.prepare("SELECT count(*) FROM t").unwrap();
        assert_eq!(q.fetch_row().unwrap().unwrap(), vec![Value::Integer(1)]);
    }

    #[test]
    fn migrations_wal_timeout_and_backup() {
        let db = Connection::open_in_memory().unwrap();
        db.busy_timeout(100).unwrap();
        let migrations = [Migration { version: 1, name: "create items", sql: "CREATE TABLE items(id INTEGER PRIMARY KEY, value TEXT)" }];
        assert_eq!(db.migrate(&migrations).unwrap(), 1);
        let backup = Connection::open_in_memory().unwrap();
        db.backup_to(&backup).unwrap();
        let mut q = backup.prepare("SELECT count(*) FROM items").unwrap();
        assert_eq!(q.fetch_row().unwrap().unwrap(), vec![Value::Integer(0)]);
    }

    #[test]
    fn shared_memory_connections_share_data() {
        let name = format!("fusion_shared_{}", std::process::id());
        let a = Connection::open_shared_memory(&name).unwrap();
        let b = Connection::open_shared_memory(&name).unwrap();
        a.execute("CREATE TABLE shared(v INTEGER)").unwrap();
        a.execute("INSERT INTO shared VALUES (42)").unwrap();
        let mut q = b.prepare("SELECT v FROM shared").unwrap();
        assert_eq!(q.fetch_row().unwrap().unwrap(), vec![Value::Integer(42)]);
    }

    #[test]
    fn close_and_reopen_file_database() {
        let path = std::env::temp_dir().join(format!("fusion-sqlite-{}.db", std::process::id()));
        let path = path.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&path);
        {
            let db = Connection::open(&path).unwrap();
            db.execute("CREATE TABLE IF NOT EXISTS t (v INTEGER)").unwrap();
            db.close().unwrap();
        }
        let db = Connection::open_with_mode(&path, OpenMode::ReadOnly).unwrap();
        let mut stmt = db.prepare("SELECT count(*) FROM t").unwrap();
        assert_eq!(stmt.fetch_row().unwrap().unwrap(), vec![Value::Integer(0)]);
        drop(stmt);
        drop(db);
        let _ = std::fs::remove_file(path);
    }
}
