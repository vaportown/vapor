// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Parameterized SQLite access for the Vapor schema.
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, OpenFlags, ToSql, params_from_iter};
use std::path::Path;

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

    fn text(&self, idx: usize) -> &str {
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

/// Opens a raw second connection to a store's file, for a test that needs one (another
/// process's lock, or a write the store's API refuses). Test builds only.
#[cfg(any(test, feature = "test-template"))]
pub fn open_raw_for_tests(path: impl AsRef<Path>) -> rusqlite::Result<Connection> {
    sqlite_init();
    Connection::open(path)
}

impl SqliteConn {
    pub fn read_snapshot(&self) -> Result<rusqlite::Transaction<'_>, String> {
        self.0.unchecked_transaction().map_err(|e| e.to_string())
    }

    pub fn read_column(
        &self,
        table: &str,
        column: &str,
        rowid: i64,
    ) -> Result<rusqlite::blob::Blob<'_>, String> {
        self.0
            .blob_open(rusqlite::MAIN_DB, table, column, rowid, true)
            .map_err(|e| e.to_string())
    }

    pub fn open_file(path: &Path) -> Result<Self, String> {
        sqlite_init();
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
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|e| e.to_string())?;
        }
        drop(file);
        Self::configure(
            Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|e| e.to_string())?,
        )
    }
    pub fn open_in_memory() -> Result<Self, String> {
        sqlite_init();
        Self::configure(Connection::open_in_memory().map_err(|e| e.to_string())?)
    }
    /// Replaces this database's contents with `source`'s, page by page.
    #[cfg(any(test, feature = "test-template"))]
    pub fn copy_from(mut self, source: &SqliteConn) -> Result<Self, String> {
        rusqlite::backup::Backup::new(&source.0, &mut self.0)
            .and_then(|backup| backup.run_to_completion(i32::MAX, std::time::Duration::ZERO, None))
            .map_err(|e| e.to_string())?;
        Ok(self)
    }
    fn configure(conn: Connection) -> Result<Self, String> {
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;",
        )
        .map_err(|e| e.to_string())?;
        Ok(Self(conn))
    }
    /// Sets how long a statement waits for another connection's lock.
    pub fn set_busy_timeout(&self, timeout: std::time::Duration) -> Result<(), String> {
        self.0.busy_timeout(timeout).map_err(|e| e.to_string())
    }
    /// Runs a write; when it fails only because the search log's table was dropped
    /// under the open store, puts the table back (or drops its triggers) and runs it
    /// once more. Nothing has run when that error comes: it is raised as the
    /// statement, with its triggers, is prepared.
    fn write<T>(&self, run: impl Fn() -> rusqlite::Result<T>) -> Result<T, String> {
        match run() {
            Err(e) if crate::search_source::is_missing_log(&e.to_string()) => {
                if crate::search_source::restore(self) {
                    run().map_err(|e| e.to_string())
                } else {
                    Err(e.to_string())
                }
            }
            other => other.map_err(|e| e.to_string()),
        }
    }
    /// Runs a batch as it is: a batch may have run some of its statements before one
    /// fails, so it is never run again. It gets no search log repair, so no batch may
    /// write `_vapor_vec_index` or a decision's status.
    pub fn exec_batch(&self, sql: &str) -> Result<(), String> {
        self.0.execute_batch(sql).map_err(|e| e.to_string())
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
            let mut stmt = self.0.prepare_cached(sql).map_err(|e| e.to_string())?;
            return rows_of(&mut stmt, params);
        }
        let mut stmt = self.0.prepare(sql).map_err(|e| e.to_string())?;
        rows_of(&mut stmt, params)
    }
    pub fn with_tx<T>(&self, apply: impl FnOnce(&Self) -> Result<T, String>) -> Result<T, String> {
        let tx =
            rusqlite::Transaction::new_unchecked(&self.0, rusqlite::TransactionBehavior::Immediate)
                .map_err(|e| e.to_string())?;
        let result = apply(self)?;
        tx.commit().map_err(|e| e.to_string())?;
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
        .map_err(|e| e.to_string())?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| e.to_string())
}
