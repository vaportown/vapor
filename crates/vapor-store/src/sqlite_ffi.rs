// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Parameterized SQLite access for the Vapor schema.
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, OpenFlags, ToSql, params_from_iter};
use std::path::Path;
use vapor_os::rusqlite;

/// Typed SQLite parameter or column value.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlVal {
    Real(f64),
    Int(i64),
    Blob(Vec<u8>),
    Null,
    Text(String),
}

impl SqlVal {
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_blob(&self) -> Option<&[u8]> {
        match self {
            Self::Blob(b) => Some(b.as_slice()),
            _ => None,
        }
    }
}

impl From<i64> for SqlVal {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<u64> for SqlVal {
    fn from(v: u64) -> Self {
        Self::Int(v as i64)
    }
}

impl From<bool> for SqlVal {
    fn from(v: bool) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<&str> for SqlVal {
    fn from(v: &str) -> Self {
        Self::Text(v.to_string())
    }
}

impl From<String> for SqlVal {
    fn from(v: String) -> Self {
        Self::Text(v)
    }
}

impl From<Option<String>> for SqlVal {
    fn from(v: Option<String>) -> Self {
        match v {
            Some(s) => Self::Text(s),
            None => Self::Null,
        }
    }
}

impl From<Vec<u8>> for SqlVal {
    fn from(v: Vec<u8>) -> Self {
        Self::Blob(v)
    }
}

/// Materialized SQLite result row.
#[derive(Debug, Clone, PartialEq)]
pub struct SqlRow(pub Vec<SqlVal>);

impl SqlRow {
    pub fn get_i64(&self, idx: usize) -> i64 {
        self.0.get(idx).and_then(SqlVal::as_i64).unwrap_or(0)
    }

    pub fn get_u64(&self, idx: usize) -> u64 {
        self.get_i64(idx).max(0) as u64
    }

    pub(crate) fn text(&self, idx: usize) -> &str {
        self.0.get(idx).and_then(SqlVal::as_str).unwrap_or_default()
    }

    pub fn get_string(&self, idx: usize) -> String {
        self.text(idx).to_owned()
    }

    /// Decode the stored text in place using the same byte-slice parser as the wire format.
    pub fn json<T: serde::de::DeserializeOwned>(&self, idx: usize) -> serde_json::Result<T> {
        serde_json::from_slice(self.text(idx).as_bytes())
    }

    pub fn get_opt_string(&self, idx: usize) -> Option<String> {
        match self.0.get(idx) {
            Some(SqlVal::Text(s)) => Some(s.clone()),
            _ => None,
        }
    }

    pub fn get_blob(&self, idx: usize) -> Vec<u8> {
        self.0
            .get(idx)
            .and_then(SqlVal::as_blob)
            .map(ToOwned::to_owned)
            .unwrap_or_default()
    }
}

impl ToSql for SqlVal {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(match self {
            Self::Null => ValueRef::Null,
            Self::Int(n) => ValueRef::Integer(*n),
            Self::Real(n) => ValueRef::Real(*n),
            Self::Text(s) => ValueRef::Text(s.as_bytes()),
            Self::Blob(bytes) => ValueRef::Blob(bytes),
        }))
    }
}
pub struct SqliteConn(Connection);

/// Configures SQLite once per process, before its first connection, in a fixed order.
/// Every connection goes through this first: [`SqliteConn`]'s opens call it, and tests
/// that need a raw second connection use [`open_raw_for_tests`]
/// (`scripts/verify-repo.sh` fails on any other raw open). The `Once` makes a second
/// thread wait until the configuration is done, so it runs exactly once, before SQLite
/// starts in this process.
///
/// 1. The static (musl) builds give SQLite mimalloc ([`crate::sqlite_alloc`]). A refusal
///    fails a test build; a release build says so once on standard error and carries on
///    with SQLite's default allocator, slower but working.
/// 2. Test builds run many stores on many threads in one process. SQLite's memory
///    statistics take one process-wide lock on every allocation, which those threads then
///    contend for; nothing in Vapor reads the statistics, so test builds turn them off. A
///    refusal fails the test that opened.
pub(crate) fn sqlite_init() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY (both steps): `sqlite3_config` must not run alongside any other SQLite
        // call. It runs inside the `Once` above, before this process's first connection:
        // every open passes through here first and waits for the `Once`, and no other
        // SQLite call is made before an open.
        #[cfg(target_env = "musl")]
        {
            let rc = crate::sqlite_alloc::install();
            #[cfg(any(test, feature = "test-template"))]
            assert_eq!(
                rc,
                rusqlite::ffi::SQLITE_OK,
                "SQLite started before it could be given mimalloc: a test opened a connection without vapor_store::sqlite_ffi::open_raw_for_tests"
            );
            #[cfg(not(any(test, feature = "test-template")))]
            if rc != rusqlite::ffi::SQLITE_OK {
                eprintln!(
                    "warning: SQLite refused its allocator (sqlite3_config returned {rc}); database work will be slower"
                );
            }
        }
        #[cfg(any(test, feature = "test-template"))]
        {
            let rc =
                unsafe { rusqlite::ffi::sqlite3_config(rusqlite::ffi::SQLITE_CONFIG_MEMSTATUS, 0) };
            assert_eq!(
                rc,
                rusqlite::ffi::SQLITE_OK,
                "SQLite started before its memory statistics could be turned off: a test opened a connection without vapor_store::sqlite_ffi::open_raw_for_tests"
            );
        }
    });
}

/// Read a live database, including committed WAL frames, without creating or
/// migrating it. Backup never attaches the independent session-view witness.
pub fn open_for_backup(path: &Path) -> rusqlite::Result<Connection> {
    sqlite_init();
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
    Ok(db)
}

/// Open a fresh private target for SQLite Online Backup. Leave the page size
/// and journal mode unset so SQLite can match a source with a different layout.
pub fn create_backup_target(path: &Path) -> std::io::Result<Connection> {
    use vapor_os::private_file::{self, Create};
    sqlite_init();
    let file = private_file::open(path, Create::New)?;
    let target = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(std::io::Error::other)?;
    if !private_file::owned_private_regular(&file)?
        || !vapor_os::object_dir::same_file(&file, &std::fs::File::open(path)?)?
    {
        return Err(std::io::Error::other(
            "expected a new private database file",
        ));
    }
    Ok(target)
}

/// Opens a raw second connection to a store's file, for a test that needs one (another
/// process's lock, or a write the store's API refuses). Test builds only.
#[cfg(any(test, feature = "test-template"))]
pub fn open_raw_for_tests(path: impl AsRef<Path>) -> rusqlite::Result<Connection> {
    sqlite_init();
    Connection::open(path)
}

/// What a store error was, by SQLite's primary result code, so a caller can tell a
/// condition that passes (another writer holding the database, a full disk) from a
/// refusal, without reading the message, which a trigger's `RAISE` may write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// `SQLITE_BUSY`: another connection holds the database.
    Busy,
    /// `SQLITE_LOCKED`: a table is locked within this connection's database.
    Locked,
    /// `SQLITE_FULL`: the disk, or the database's page limit, is full.
    Full,
    /// `SQLITE_READONLY`: the database cannot be written at the moment.
    ReadOnly,
    /// `SQLITE_CANTOPEN`: a file could not be opened, as when descriptors run out.
    CannotOpen,
    /// `SQLITE_IOERR`: the disk failed a read or a write.
    Io,
    /// `SQLITE_CORRUPT` or `SQLITE_NOTADB`: the file is damaged.
    Corrupt,
    /// `SQLITE_CONSTRAINT`, which a trigger's `RAISE` also gives.
    Constraint,
    /// Any other code.
    Other,
}

impl Fault {
    fn of(code: rusqlite::ErrorCode) -> Self {
        use rusqlite::ErrorCode as C;
        match code {
            C::DatabaseBusy => Self::Busy,
            C::DatabaseLocked => Self::Locked,
            C::DiskFull => Self::Full,
            C::ReadOnly => Self::ReadOnly,
            C::CannotOpen => Self::CannotOpen,
            C::SystemIoFailure => Self::Io,
            C::DatabaseCorrupt | C::NotADatabase => Self::Corrupt,
            C::ConstraintViolation => Self::Constraint,
            _ => Self::Other,
        }
    }
}

/// A store operation's diagnostic and the SQLite fault that produced it, if any.
#[derive(Debug)]
pub struct StoreError {
    pub message: String,
    pub fault: Option<Fault>,
}

impl From<String> for StoreError {
    fn from(message: String) -> Self {
        Self {
            message,
            fault: None,
        }
    }
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

std::thread_local! {
    // Store APIs return strings. While a caller asks for the code as well, record it
    // where SQLite supplies it. Most operations never need a diagnostic copy.
    static CAPTURE: std::cell::RefCell<Option<FaultCapture>> = const { std::cell::RefCell::new(None) };
}

#[derive(Default)]
struct FaultCapture {
    last: Option<(String, Fault)>,
}

/// Run a synchronous store operation and retain SQLite's code in the returned error.
/// The capture is scoped to this call. Its returned value can move between workers.
pub fn with_fault<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, StoreError> {
    struct Restore(Option<FaultCapture>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CAPTURE.set(self.0.take());
        }
    }

    let _restore = Restore(CAPTURE.replace(Some(FaultCapture::default())));
    work().map_err(|message| {
        let fault = CAPTURE
            .take()
            .and_then(|capture| capture.last)
            .filter(|(original, _)| *original == message)
            .map(|(_, fault)| fault);
        StoreError { message, fault }
    })
}

fn text(e: rusqlite::Error) -> String {
    let message = e.to_string();
    CAPTURE.with_borrow_mut(|capture| {
        if let Some(capture) = capture {
            capture.last = e
                .sqlite_error_code()
                .map(|code| (message.clone(), Fault::of(code)));
        }
    });
    message
}

/// A store error as SQLite would give it for `fault`, through the same path, so a
/// test can make a caller meet each kind of failure.
#[cfg(any(test, feature = "test-template"))]
pub fn error_for_tests(fault: Fault) -> String {
    use rusqlite::ffi;
    let code = match fault {
        Fault::Busy => ffi::SQLITE_BUSY,
        Fault::Locked => ffi::SQLITE_LOCKED,
        Fault::Full => ffi::SQLITE_FULL,
        Fault::ReadOnly => ffi::SQLITE_READONLY,
        Fault::CannotOpen => ffi::SQLITE_CANTOPEN,
        Fault::Io => ffi::SQLITE_IOERR,
        Fault::Corrupt => ffi::SQLITE_CORRUPT,
        Fault::Constraint => ffi::SQLITE_CONSTRAINT,
        Fault::Other => ffi::SQLITE_ERROR,
    };
    text(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None))
}

impl SqliteConn {
    /// An open SQLite connection can keep reading an unlinked database on Unix.
    /// Its private reader must retire when either of its named files is replaced.
    pub(crate) fn view_files_current(&self) -> Result<bool, String> {
        vapor_os::sqlite_files_current(&self.0, &[c"main", c"view_witness"]).map_err(text)
    }

    /// Upload permissions and the sealed head belong to the file at this
    /// path. A moved, replaced, or unlinked primary authorizes nothing.
    #[cfg(feature = "sealed-sync")]
    pub(crate) fn primary_file_current(&self) -> Result<bool, String> {
        vapor_os::sqlite_files_current(&self.0, &[c"main"]).map_err(text)
    }

    /// An upload choice is local to this database file, even if its witness
    /// is copied with lookup tables. Never store the path or file numbers.
    pub(crate) fn upload_instance(&self) -> Option<String> {
        use sha2::{Digest, Sha256};
        let path = self.0.path()?;
        if path.is_empty() {
            return Some(String::new());
        }
        let metadata = std::fs::metadata(path).ok()?;
        let identity = vapor_os::private_file::file_identity(&metadata);
        let born = metadata.created().ok();
        if identity.is_none() && born.is_none() {
            return None;
        }
        let bytes = serde_json::to_vec(&(path, identity, born)).ok()?;
        Some(crate::hex_encode(&Sha256::digest(bytes)))
    }

    /// The library connection and the sync journal must refer to the same
    /// open file. A copied database can contain the same group and event IDs.
    /// SQLite reports whether either handle has lost its path on Unix.
    /// An unfinished statement holds a read snapshot in autocommit mode, so
    /// a source with one could answer from before a later write.
    #[cfg(feature = "sealed-sync")]
    pub(crate) fn same_primary(&self, source: &Connection) -> bool {
        source.is_autocommit()
            && !source.is_busy()
            && self
                .0
                .path()
                .is_some_and(|p| !p.is_empty() && source.path() == Some(p))
            && self.primary_file_current().unwrap_or(false)
            && vapor_os::sqlite_files_current(source, &[c"main"]).unwrap_or(false)
    }

    pub fn read_snapshot(&self) -> Result<rusqlite::Transaction<'_>, String> {
        self.0.unchecked_transaction().map_err(text)
    }

    pub fn read_column(
        &self,
        table: &str,
        column: &str,
        rowid: i64,
    ) -> Result<rusqlite::blob::Blob<'_>, String> {
        self.0
            .blob_open(rusqlite::MAIN_DB, table, column, rowid, true)
            .map_err(text)
    }

    /// Opens an existing file for inspection without creating it or running a migration.
    pub(crate) fn open_read_only(path: &Path, immutable: bool) -> Result<Self, String> {
        use std::fmt::Write;
        sqlite_init();
        let mut uri = String::from("file:");
        for &byte in path.as_os_str().as_encoded_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
                uri.push(char::from(byte));
            } else {
                write!(&mut uri, "%{byte:02X}").expect("writing to a string");
            }
        }
        uri.push_str(if immutable {
            "?mode=ro&immutable=1"
        } else {
            "?mode=ro&readonly_shm=1"
        });
        Connection::open_with_flags(
            &uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )
        .map(Self)
        .map_err(text)
    }

    /// Observation writers must never queue behind a lock held by the workload.
    /// Only the explicit opt-in command creates this database or configures WAL.
    pub(crate) fn open_observer(path: &Path) -> Result<Self, String> {
        Self::open_private(path, std::time::Duration::ZERO)
    }

    /// Open a prepared private file, without creating it or following links.
    /// Even the first connection pragmas may need to wait for WAL cleanup.
    pub(crate) fn open_private(path: &Path, timeout: std::time::Duration) -> Result<Self, String> {
        sqlite_init();
        let db = Self(
            Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX
                    | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )
            .map_err(text)?,
        );
        db.set_busy_timeout(timeout)?;
        db.exec_batch("PRAGMA synchronous=NORMAL; PRAGMA trusted_schema=OFF;")?;
        Ok(db)
    }

    /// Authoritative writers, including the file manifest in the same WAL.
    /// SQLite's synchronous setting belongs to each connection independently.
    pub fn open_durable(path: &Path) -> Result<Self, String> {
        let conn = Self::open_file(path)?;
        conn.exec_batch("PRAGMA synchronous=FULL;")?;
        Ok(conn)
    }

    /// Derived stores can use WAL without syncing each regenerable change.
    pub fn open_file(path: &Path) -> Result<Self, String> {
        Self::configure(Self::file_connection(path)?)
    }
    /// Seed a fresh test file from pre-migrated WAL or witness bytes, linking a
    /// completed private sibling into place so racing openers preserve the winner.
    #[cfg(any(test, feature = "test-template"))]
    pub(crate) fn seed_bytes_to_file(path: &Path, bytes: &[u8]) -> Result<bool, String> {
        use std::io::Write;
        use vapor_os::private_file::{Create, open};

        sqlite_init();
        Self::prepare_parent(path)?;
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let staged = path.with_file_name(format!(".vapor-{}-{nanos}-{seq}.db", std::process::id()));
        let mut file = open(&staged, Create::New).map_err(|e| e.to_string())?;
        let result = (|| {
            file.write_all(bytes).map_err(|e| e.to_string())?;
            drop(file);
            match std::fs::hard_link(&staged, path) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                Err(e) => Err(e.to_string()),
            }
        })();
        let _ = std::fs::remove_file(staged);
        result
    }
    #[cfg(any(test, feature = "test-template"))]
    pub(crate) fn open_existing_unsynced(path: &Path) -> Result<Self, String> {
        sqlite_init();
        let conn = Self::existing_file(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(text)?;
        conn.execute_batch("PRAGMA synchronous=OFF; PRAGMA foreign_keys=ON;")
            .map_err(text)?;
        Ok(Self(conn))
    }
    fn prepare_parent(path: &Path) -> Result<(), String> {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(parent) = parent {
            let mut dirs = std::fs::DirBuilder::new();
            dirs.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                dirs.mode(0o700);
            }
            dirs.create(parent).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn file_connection(path: &Path) -> Result<Connection, String> {
        sqlite_init();
        Self::prepare_parent(path)?;
        let file = Self::database_file(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|e| e.to_string())?;
        }
        drop(file);
        Self::existing_file(path)
    }
    fn existing_file(path: &Path) -> Result<Connection, String> {
        Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(text)
    }
    pub(crate) fn database_file(path: &Path) -> Result<std::fs::File, String> {
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(path).map_err(|e| e.to_string())
    }
    /// An independent local store can use the same initialized SQLite build, file
    /// permissions and connection settings as the daemon.
    pub fn into_companion_connection(self) -> Connection {
        self.0
    }

    pub fn open_in_memory() -> Result<Self, String> {
        sqlite_init();
        Self::configure(Connection::open_in_memory().map_err(text)?)
    }
    /// Replaces this database's contents with `source`'s, page by page.
    #[cfg(any(test, feature = "test-template"))]
    pub fn copy_from(mut self, source: &SqliteConn) -> Result<Self, String> {
        rusqlite::backup::Backup::new(&source.0, &mut self.0)
            .and_then(|backup| backup.run_to_completion(i32::MAX, std::time::Duration::ZERO, None))
            .map_err(text)?;
        Ok(self)
    }
    fn configure(conn: Connection) -> Result<Self, String> {
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(text)?;
        conn.execute_batch(
            "PRAGMA synchronous=NORMAL; PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;",
        )
        .map_err(text)?;
        Ok(Self(conn))
    }
    /// Sets how long a statement waits for another connection's lock.
    pub fn set_busy_timeout(&self, timeout: std::time::Duration) -> Result<(), String> {
        self.0.busy_timeout(timeout).map_err(text)
    }
    /// Runs a write; when it fails only because the search log's table was dropped
    /// under the open store, puts the table back (or drops its triggers) and runs it
    /// once more. Nothing has run when that error comes: it is raised as the
    /// statement, with its triggers, is prepared.
    fn write<T>(&self, run: impl Fn() -> rusqlite::Result<T>) -> Result<T, String> {
        match run() {
            Err(e) if crate::search_source::is_missing_log(&e.to_string()) => {
                if crate::search_source::restore(self) {
                    run().map_err(text)
                } else {
                    Err(text(e))
                }
            }
            other => other.map_err(text),
        }
    }
    /// Runs a batch as it is: a batch may have run some of its statements before one
    /// fails, so it is never run again. It gets no search log repair, so no batch may
    /// write `_vapor_vec_index` or a decision's status.
    pub fn exec_batch(&self, sql: &str) -> Result<(), String> {
        self.0.execute_batch(sql).map_err(text)
    }
    pub fn execute(&self, sql: &str, params: &[SqlVal]) -> Result<usize, String> {
        self.write(|| self.0.execute(sql, params_from_iter(params)))
    }
    /// `execute` through the connection's statement cache, for a statement a hot path
    /// runs again and again: one with triggers is costly to prepare.
    pub fn execute_cached(&self, sql: &str, params: &[SqlVal]) -> Result<usize, String> {
        self.write(|| {
            self.0
                .prepare_cached(sql)
                .and_then(|mut stmt| stmt.execute(params_from_iter(params)))
        })
    }
    pub fn query(&self, sql: &str, params: &[SqlVal]) -> Result<Vec<SqlRow>, String> {
        self.query_with(sql, params, false)
    }
    /// `query` through the connection's statement cache.
    pub fn query_cached(&self, sql: &str, params: &[SqlVal]) -> Result<Vec<SqlRow>, String> {
        self.query_with(sql, params, true)
    }
    fn query_with(
        &self,
        sql: &str,
        params: &[SqlVal],
        cached: bool,
    ) -> Result<Vec<SqlRow>, String> {
        if cached {
            let mut stmt = self.0.prepare_cached(sql).map_err(text)?;
            return rows_of(&mut stmt, params);
        }
        let mut stmt = self.0.prepare(sql).map_err(text)?;
        rows_of(&mut stmt, params)
    }
    fn immediate(&self) -> Result<rusqlite::Transaction<'_>, String> {
        rusqlite::Transaction::new_unchecked(&self.0, rusqlite::TransactionBehavior::Immediate)
            .map_err(text)
    }

    /// Reserve the writer without waiting behind another database's writer.
    /// Restore the connection's timeout on success and on contention.
    pub fn try_immediate(&self) -> Result<rusqlite::Transaction<'_>, String> {
        let ms = self
            .query_cached("PRAGMA busy_timeout", &[])?
            .first()
            .ok_or("Unable to read the SQLite busy timeout")?
            .get_u64(0);
        self.set_busy_timeout(std::time::Duration::ZERO)?;
        let tx = self.immediate();
        self.set_busy_timeout(std::time::Duration::from_millis(ms))?;
        tx
    }

    pub fn with_tx<T>(&self, apply: impl FnOnce(&Self) -> Result<T, String>) -> Result<T, String> {
        let tx = self.immediate()?;
        let result = apply(self)?;
        tx.commit().map_err(text)?;
        Ok(result)
    }
}

fn rows_of(stmt: &mut rusqlite::Statement<'_>, params: &[SqlVal]) -> Result<Vec<SqlRow>, String> {
    let n = stmt.column_count();
    let rows = stmt
        .query_map(params_from_iter(params), |row| {
            (0..n)
                .map(|i| {
                    Ok(match row.get_ref(i)? {
                        ValueRef::Null => SqlVal::Null,
                        ValueRef::Integer(v) => SqlVal::Int(v),
                        ValueRef::Real(v) => SqlVal::Real(v),
                        ValueRef::Text(_) => SqlVal::Text(row.get(i)?),
                        ValueRef::Blob(bytes) => SqlVal::Blob(bytes.to_vec()),
                    })
                })
                .collect::<rusqlite::Result<Vec<_>>>()
                .map(SqlRow)
        })
        .map_err(text)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(text)
}

#[cfg(test)]
mod fault_tests {
    use super::*;

    // A store error's fault comes from SQLite's result code, never its message: a
    // trigger's RAISE that says "locked" is a constraint, and a text SQLite never gave
    // has no fault.
    #[test]
    fn a_fault_is_named_by_its_code_and_not_by_its_message() {
        let conn = SqliteConn::open_in_memory().unwrap();
        conn.exec_batch(
            "CREATE TABLE t(x); CREATE TRIGGER refuse BEFORE INSERT ON t \
             BEGIN SELECT RAISE(ABORT, 'database is locked by the test'); END;",
        )
        .unwrap();
        let err = with_fault(|| conn.execute("INSERT INTO t VALUES (1)", &[])).unwrap_err();
        assert_eq!(err.message, "database is locked by the test");
        assert_eq!(err.fault, Some(Fault::Constraint));
        let other = with_fault(|| Err::<(), _>(err.message)).unwrap_err();
        assert_eq!(
            other.fault, None,
            "an independent error may have the same message"
        );
        for fault in [Fault::Busy, Fault::Locked, Fault::Full, Fault::ReadOnly] {
            let err = with_fault(|| Err::<(), _>(error_for_tests(fault))).unwrap_err();
            assert_eq!(err.fault, Some(fault));
        }
    }

    #[test]
    fn other_threads_and_nested_calls_cannot_replace_a_store_operations_fault() {
        let err = with_fault(|| {
            let busy = error_for_tests(Fault::Busy);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let _ = with_fault(|| {
                        let e = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT);
                        Err::<(), _>(text(rusqlite::Error::SqliteFailure(e, Some(busy.clone()))))
                    });
                });
            });
            let nested = with_fault(|| Err::<(), _>(error_for_tests(Fault::Full))).unwrap_err();
            assert_eq!(nested.fault, Some(Fault::Full));
            Err::<(), _>(busy)
        })
        .unwrap_err();
        assert_eq!(err.fault, Some(Fault::Busy));
    }
}
