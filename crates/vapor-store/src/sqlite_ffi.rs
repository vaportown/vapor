// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Parameterized SQLite access for the Vapor schema.
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, OpenFlags, ToSql, params_from_iter};
use std::path::Path;
use std::time::Duration;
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

    pub fn get_opt_i64(&self, idx: usize) -> Option<i64> {
        self.0.get(idx).and_then(SqlVal::as_i64)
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

#[cfg(test)]
thread_local! {
    pub(crate) static QUERY_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// SQLite's own count of the steps its queries took, also over rows it skipped.
    pub(crate) static QUERY_STEPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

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

fn text(e: rusqlite::Error) -> String {
    e.to_string()
}

impl SqliteConn {
    /// Whether the database's path still leads to the file that this connection has open. On
    /// Unix a connection goes on with a file that was replaced.
    pub fn file_current(&self) -> Result<bool, String> {
        vapor_os::sqlite_files_current(&self.0, &[c"main"]).map_err(text)
    }

    /// Authoritative writers, including the file manifest in the same WAL.
    /// SQLite's synchronous setting belongs to each connection independently.
    pub fn open_durable(path: &Path) -> Result<Self, String> {
        let conn = Self::open_file(path)?;
        conn.exec_batch("PRAGMA synchronous=FULL; PRAGMA journal_size_limit=8388608;")?;
        Ok(conn)
    }

    /// Opens an existing WAL database for concurrent reads without touching
    /// the writer connection's lock.
    pub fn open_read_only(path: &Path) -> Result<Self, String> {
        sqlite_init();
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(text)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(text)?;
        conn.execute_batch("PRAGMA query_only=ON;").map_err(text)?;
        Ok(Self(conn))
    }

    /// Read a client's snapshot without waiting on its writer or following
    /// redirects. The caller supplies an absolute path with a resolved login
    /// root and checks `file_current` before returning any of the data.
    pub fn open_client_snapshot(path: &Path) -> Result<Self, String> {
        if !path.is_absolute() || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err("Choose a regular file in the login folder.".into());
        }
        sqlite_init();
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NOFOLLOW
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(text)?;
        conn.busy_timeout(Duration::ZERO).map_err(text)?;
        conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN")
            .map_err(text)?;
        Ok(Self(conn))
    }

    /// Opens a dedicated connection for off-mutex WAL checkpoints without
    /// acquiring the writer mutex.
    pub(crate) fn open_checkpointer(path: &Path) -> Result<Self, String> {
        sqlite_init();
        let conn = Self::existing_file(path)?;
        conn.busy_timeout(std::time::Duration::from_millis(50))
            .map_err(text)?;
        conn.execute_batch("PRAGMA synchronous=FULL; PRAGMA journal_size_limit=8388608;")
            .map_err(text)?;
        Ok(Self(conn))
    }

    /// Runs `PRAGMA wal_checkpoint(PASSIVE)` and returns `(busy, log, checkpointed)`.
    pub fn checkpoint_passive(&self) -> Result<(i64, i64, i64), String> {
        self.checkpoint("PASSIVE")
    }

    /// Runs `PRAGMA wal_checkpoint(TRUNCATE)` and returns `(busy, log, checkpointed)`.
    pub fn checkpoint_truncate(&self) -> Result<(i64, i64, i64), String> {
        self.checkpoint("TRUNCATE")
    }

    fn checkpoint(&self, mode: &str) -> Result<(i64, i64, i64), String> {
        let rows = self.query(&format!("PRAGMA wal_checkpoint({mode})"), &[])?;
        let row = rows
            .first()
            .ok_or_else(|| format!("SQLite returned no row for wal_checkpoint({mode})"))?;
        Ok((row.get_i64(0), row.get_i64(1), row.get_i64(2)))
    }

    /// Derived stores can use WAL without syncing each regenerable change.
    pub fn open_file(path: &Path) -> Result<Self, String> {
        Self::configure(Self::file_connection(path)?)
    }
    /// Publish a private sibling only after closing it. Racing openers
    /// all use the winner, including tests that seed a migrated image.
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
        // [missions.recover] A worker can open the same database as the
        // daemon. Close a new file before publishing its name, and let
        // SQLite own every descriptor for the published database.
        if !path.try_exists().map_err(|e| e.to_string())? {
            Self::seed_bytes_to_file(path, &[])?;
        }
        let identity = vapor_os::private_file::private_database(path).map_err(|e| e.to_string())?;
        Self::checked_file(path, identity)
    }
    pub(super) fn checked_file(
        path: &Path,
        identity: Option<(u64, u64)>,
    ) -> Result<Connection, String> {
        let conn = Self::existing_file(path)?;
        if vapor_os::private_file::private_database(path).map_err(|e| e.to_string())? != identity
            || !vapor_os::sqlite_files_current(&conn, &[c"main"]).map_err(text)?
        {
            return Err("The database changed while Vapor was opening it".into());
        }
        if conn.is_readonly("main").map_err(text)? {
            return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).to_string());
        }
        Ok(conn)
    }
    fn existing_file(path: &Path) -> Result<Connection, String> {
        Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(text)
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
        use std::time::{Duration, Instant};

        // On a new file, two processes can both hold a read lock and try
        // to switch to WAL. SQLite can skip the busy handler to avoid a
        // deadlock. Retry only connection setup, never a user's transaction.
        let timeout = Duration::from_secs(5);
        let start = Instant::now();
        let mut left = timeout;
        loop {
            conn.busy_timeout(left).map_err(text)?;
            match conn.execute_batch(
                "PRAGMA synchronous=NORMAL; PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;",
            ) {
                Ok(()) => break,
                Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) => {
                    if start.elapsed() >= timeout {
                        return Err(text(e));
                    }
                    std::thread::sleep(Duration::from_millis(2));
                    left = timeout.saturating_sub(start.elapsed());
                }
                Err(e) => return Err(text(e)),
            }
        }
        if left != timeout {
            conn.busy_timeout(timeout).map_err(text)?;
        }
        Ok(Self(conn))
    }
    /// Sets how long a statement waits for another connection's lock.
    pub fn set_busy_timeout(&self, timeout: std::time::Duration) -> Result<(), String> {
        self.0.busy_timeout(timeout).map_err(text)
    }
    pub fn exec_batch(&self, sql: &str) -> Result<(), String> {
        self.0.execute_batch(sql).map_err(text)
    }
    pub fn execute(&self, sql: &str, params: &[SqlVal]) -> Result<usize, String> {
        self.0.execute(sql, params_from_iter(params)).map_err(text)
    }
    /// `execute` through the connection's statement cache, for a statement a hot path
    /// runs again and again: one with triggers is costly to prepare.
    pub fn execute_cached(&self, sql: &str, params: &[SqlVal]) -> Result<usize, String> {
        self.0
            .prepare_cached(sql)
            .and_then(|mut stmt| stmt.execute(params_from_iter(params)))
            .map_err(text)
    }
    /// Returns the rowid assigned by the most recent successful `INSERT` on
    /// this connection.
    pub fn last_insert_rowid(&self) -> i64 {
        self.0.last_insert_rowid()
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
        #[cfg(test)]
        QUERY_COUNT.with(|count| count.set(count.get() + 1));
        if cached {
            let mut stmt = self.0.prepare_cached(sql).map_err(text)?;
            return rows_of(&mut stmt, params);
        }
        let mut stmt = self.0.prepare(sql).map_err(text)?;
        rows_of(&mut stmt, params)
    }
    fn immediate(&self) -> rusqlite::Result<rusqlite::Transaction<'_>> {
        rusqlite::Transaction::new_unchecked(&self.0, rusqlite::TransactionBehavior::Immediate)
    }

    fn busy_timeout(&self) -> Result<Duration, String> {
        let ms = self
            .query_cached("PRAGMA busy_timeout", &[])?
            .first()
            .ok_or("Unable to read the SQLite busy timeout")?
            .get_u64(0);
        Ok(Duration::from_millis(ms))
    }

    fn immediate_for(
        &self,
        wait: Duration,
        restore: Duration,
    ) -> rusqlite::Result<rusqlite::Transaction<'_>> {
        self.0.busy_timeout(wait)?;
        let tx = self.immediate();
        self.0.busy_timeout(restore)?;
        tx
    }

    /// Reserve the writer without waiting behind another database's writer.
    /// Restore the connection's timeout on success and on contention.
    pub fn try_immediate(&self) -> Result<rusqlite::Transaction<'_>, String> {
        self.immediate_for(Duration::ZERO, self.busy_timeout()?)
            .map_err(text)
    }

    /// Keep multiple reads on the same WAL snapshot while another process writes.
    pub(crate) fn with_snapshot<T>(
        &self,
        read: impl FnOnce(&Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let tx = self.0.unchecked_transaction().map_err(text)?;
        let value = read(self)?;
        tx.commit().map_err(text)?;
        Ok(value)
    }

    pub fn with_tx<T>(&self, apply: impl FnOnce(&Self) -> Result<T, String>) -> Result<T, String> {
        let tx = self.immediate().map_err(text)?;
        let result = apply(self)?;
        tx.commit().map_err(text)?;
        Ok(result)
    }

    /// [missions.recover] A worker checks permission on a separate connection
    /// to the same file. Join the store's queue only for the attempt to get
    /// the writer. Never hold the queue while waiting on another connection
    /// or sending. The check must not reenter the store or wait for a reply.
    pub fn with_worker_check_until<T>(
        &self,
        store: &crate::VaporStore,
        deadline: &crate::Deadline,
        check: impl FnOnce(&Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let timeout = self.busy_timeout()?;
        let turn = store.gate.acquire_urgent_until(deadline)?;
        let tx = self.immediate_for(Duration::ZERO, timeout);
        drop(turn);
        let tx = match tx {
            Err(err) if err.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) => {
                let left = deadline.left().min(timeout);
                if left.is_zero() {
                    return Err(text(err));
                }
                self.immediate_for(left, timeout).map_err(text)?
            }
            other => other.map_err(text)?,
        };
        let value = check(self)?;
        tx.commit().map_err(text)?;
        Ok(value)
    }

    /// Runs `apply` in an `IMMEDIATE` transaction without waiting behind
    /// another connection's writer. Fails immediately on lock contention.
    pub fn try_with_tx<T>(
        &self,
        apply: impl FnOnce(&Self) -> Result<T, String>,
    ) -> Result<T, String> {
        self.with_tx_for(Duration::ZERO, apply)
    }

    /// Override the busy timeout for acquiring this transaction only.
    pub(crate) fn with_tx_for<T>(
        &self,
        wait: Duration,
        apply: impl FnOnce(&Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let tx = self
            .immediate_for(wait, self.busy_timeout()?)
            .map_err(text)?;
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
    let rows = rows.collect::<rusqlite::Result<Vec<_>>>().map_err(text)?;
    #[cfg(test)]
    {
        let steps = stmt.reset_status(rusqlite::StatementStatus::VmStep);
        QUERY_STEPS.set(QUERY_STEPS.get() + u64::from(steps.unsigned_abs()));
    }
    Ok(rows)
}
