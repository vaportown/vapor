// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The search index: `search.db`, a derived file beside `vapor.db` that Vapor can
//! delete and rebuild at any time.
//!
//! It holds copies of documents whose sources live elsewhere: today the Forum, session
//! record, and media documents of `vapor.db`'s `_vapor_vec_index`, read through that
//! table's change log. Nothing in it is a source of truth, nothing in it enters the
//! sync outbox, and it is created owner-only like the daemon's other files. A file that
//! is missing, corrupt, from another schema, or behind a pruned log is rebuilt, never
//! repaired.
//!
//! Every document id is host-qualified, `<reference>@<origin host>`: the origin host is
//! the 16-hex device part of the clock stamp the row was minted with, which every
//! synced row carries and which is the same on every device.
//!
//! The index follows `vapor.db`'s search log (see `vapor_store::SEARCH_LOG_CAP` for its
//! bound). Background upkeep seeds and catches it up in batches with bounded waits on
//! the store; a search applies at most a few batches up to the head it saw, within
//! [`READ_BUDGET`], and otherwise answers from what is indexed and says so. Only
//! corruption, another schema, or broken bookkeeping rebuilds the file.
//!
//! `/v1/forum/search` returns the bytes the route returned before `search.db` for the
//! same documents. Its body cannot say an answer is partial, so until the index is
//! current it answers from `vapor.db` with the statements it used before; a v2 route
//! with a `partial` field replaces them. On a file upgraded from an older version the
//! two answers can differ where `_vapor_search_fts` held rows `_vapor_vec_index` did
//! not (or missed some): the copy here is built from `_vapor_vec_index` alone.
//!
//! Known limits of the link check on `search.db`: it runs just before the open, so a
//! link put in place between the two is followed, and it looks at the file and its
//! companions, not at the state folder, which may itself be a link. Both need write
//! access to that folder.

pub mod history;
mod legacy;
mod query;
pub mod ranking;
mod source;
pub mod vector;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use vapor_store::VaporStore;
use vapor_store::sqlite_ffi::{SqlVal, SqliteConn};

pub use legacy::{HASH_MODEL, SERVICE_MODEL};
pub use query::{MAX_LIMIT, QueryVector};
pub use source::{Document, SyncProgress, UNKNOWN_HOST};

/// The schema version. A different value in a file makes it rebuild.
pub const SCHEMA: &str = "search.v1";

// spec[impl search.index.derived+2]
// spec[impl search.index.local]
const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS docs (
    id INTEGER PRIMARY KEY,
    doc TEXT NOT NULL UNIQUE,      -- <reference>@<origin host>
    kind TEXT NOT NULL,            -- session | turn | post | chunk; record and media are legacy only
    parent TEXT,
    host TEXT NOT NULL,
    class TEXT NOT NULL,           -- facts | derived | content | forum: the highest class of its text
    project TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    title TEXT NOT NULL,
    text TEXT NOT NULL,
    ident TEXT NOT NULL,
    basis TEXT NOT NULL,           -- what the row was built from
    content INTEGER NOT NULL DEFAULT 0,
    source TEXT UNIQUE,            -- its id in vapor.db's _vapor_vec_index
    source_kind TEXT,
    source_rowid INTEGER,
    -- the source row's content hash, kind, and project: a rewrite that keeps the rowid
    -- (the newest row of vapor.db gets its rowid back) still changes this
    source_version TEXT,
    kept INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS docs_kind_at ON docs(kind, at_ms DESC);
CREATE INDEX IF NOT EXISTS docs_source_rowid ON docs(source_rowid);
-- `doc` in facts and vecs is docs.id.
CREATE TABLE IF NOT EXISTS facts (
    doc INTEGER NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
    PRIMARY KEY (doc, key, value)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS facts_key_value ON facts(key, value, doc);
CREATE TABLE IF NOT EXISTS vecs (
    doc INTEGER PRIMARY KEY, model TEXT NOT NULL, bits BLOB NOT NULL, i8 BLOB NOT NULL
);
"#;

/// Words: `_` stays inside a token, so `source_path` is one word.
const FTS_SQL: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(title, text, ident, content='docs', content_rowid='id',
    tokenize='unicode61 remove_diacritics 2 tokenchars ''_''');
CREATE TRIGGER IF NOT EXISTS docs_fts_ins AFTER INSERT ON docs BEGIN
    INSERT INTO fts(rowid, title, text, ident) VALUES (NEW.id, NEW.title, NEW.text, NEW.ident);
END;
CREATE TRIGGER IF NOT EXISTS docs_fts_del AFTER DELETE ON docs BEGIN
    INSERT INTO fts(fts, rowid, title, text, ident) VALUES ('delete', OLD.id, OLD.title, OLD.text, OLD.ident);
END;
"#;

/// Identifier substrings, over the short `ident` column only.
const IDFTS_SQL: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS idfts USING fts5(ident, content='docs', content_rowid='id', tokenize='trigram');
CREATE TRIGGER IF NOT EXISTS docs_idfts_ins AFTER INSERT ON docs BEGIN
    INSERT INTO idfts(rowid, ident) VALUES (NEW.id, NEW.ident);
END;
CREATE TRIGGER IF NOT EXISTS docs_idfts_del AFTER DELETE ON docs BEGIN
    INSERT INTO idfts(idfts, rowid, ident) VALUES ('delete', OLD.id, OLD.ident);
END;
"#;

/// The table `/v1/forum/search` ranks with: the same columns and tokenizer as
/// `vapor.db`'s `_vapor_search_fts`, so its BM25 order is unchanged.
/// Only source rows participate. Their rowids preserve the order of ties.
/// Both layouts support the same inserts, deletes, and queries, so leave a
/// populated v1 table in place and share text on the next ordinary rebuild.
// spec[impl search.index.derived+2]
// spec[impl search.cli.old-form]
const LEGACY_FTS_SQL: &str = r#"
CREATE VIEW IF NOT EXISTS legacy_content AS
    SELECT source_rowid, source AS doc_id, source_kind AS kind, project, title, text AS body
    FROM docs WHERE source_rowid IS NOT NULL;
CREATE VIRTUAL TABLE IF NOT EXISTS legacy_fts USING fts5(
    doc_id UNINDEXED,
    kind UNINDEXED,
    project,
    title,
    body,
    content='legacy_content',
    content_rowid='source_rowid'
);
INSERT INTO legacy_fts(legacy_fts)
    SELECT 'rebuild' WHERE EXISTS (SELECT 1 FROM docs WHERE source_rowid IS NOT NULL);
"#;

/// Which SQLite features this host's library gave the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Features {
    /// FTS5 with the `unicode61` word tokenizer.
    pub lexical: bool,
    /// FTS5's `trigram` tokenizer (SQLite 3.34 and later).
    pub trigram: bool,
    /// The legacy FTS5 table.
    pub legacy: bool,
}

/// Why a search or an index step failed. Only `Corrupt` rebuilds the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchError {
    /// The request is not valid. Nothing is rebuilt.
    Invalid(String),
    /// `vapor.db` was busy or failed; a later try may work.
    Store(String),
    /// `search.db` failed in a way a later try may clear: busy, I/O, permission, or a
    /// full disk.
    Index(String),
    /// `search.db` is corrupt, of another schema, or broke its own bookkeeping.
    Corrupt(String),
}

/// Starts the message of an error that means the file cannot be used as it is.
const UNUSABLE: &str = "search.db is unusable: ";

impl SearchError {
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::Invalid(m) | Self::Store(m) | Self::Index(m) | Self::Corrupt(m) => m,
        }
    }

    /// Sorts an error from `search.db`'s SQLite connection: SQLite's own corruption
    /// results (`SQLITE_CORRUPT`, `SQLITE_NOTADB`) and the index's own invariant
    /// failures are `Corrupt`; everything else is `Index`.
    pub(crate) fn from_index(err: String) -> Self {
        let corrupt = err.starts_with(UNUSABLE)
            || err.contains("database disk image is malformed")
            || err.contains("file is not a database");
        if corrupt {
            Self::Corrupt(err)
        } else {
            Self::Index(err)
        }
    }

    pub(crate) fn unusable(what: impl std::fmt::Display) -> Self {
        Self::Corrupt(format!("{UNUSABLE}{what}"))
    }
}

impl std::fmt::Display for SearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for SearchError {}

/// An open `search.db`.
pub struct SearchIndex {
    conn: SqliteConn,
    path: Option<PathBuf>,
    features: Features,
    /// Log entries or documents read from `vapor.db` per step.
    batch: usize,
}

fn ensure_legacy_fts(conn: &SqliteConn) -> Result<bool, String> {
    // Opening a populated v1 cache needs no schema write. In particular, a
    // busy writer must never disable updates to the table behind its cursor.
    let present = |db: &SqliteConn| {
        db.query(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='legacy_fts'",
            &[],
        )
        .map(|rows| !rows.is_empty())
    };
    if present(conn)? {
        return Ok(true);
    }
    if conn
        .query("SELECT 1 FROM pragma_module_list WHERE name='fts5'", &[])?
        .is_empty()
    {
        return Ok(false);
    }
    // Another writer may have installed either layout while we waited.
    // Publish the view, index, and any pre-seeded postings together.
    conn.with_tx(|db| {
        if !present(db)? {
            db.exec_batch(LEGACY_FTS_SQL)?;
        }
        Ok(true)
    })
}

fn create(conn: &SqliteConn) -> Result<Features, SearchError> {
    conn.exec_batch(SCHEMA_SQL)
        .map_err(SearchError::from_index)?;
    let features = Features {
        lexical: conn.exec_batch(FTS_SQL).is_ok(),
        trigram: conn.exec_batch(IDFTS_SQL).is_ok(),
        legacy: ensure_legacy_fts(conn).map_err(SearchError::from_index)?,
    };
    let current = conn
        .query("SELECT value FROM meta WHERE key = 'schema'", &[])
        .map_err(SearchError::from_index)?
        .first()
        .map(|row| row.get_string(0));
    match current.as_deref() {
        None => {
            conn.execute(
                "INSERT INTO meta(key, value) VALUES ('schema', ?1)",
                &[SCHEMA.into()],
            )
            .map_err(SearchError::from_index)?;
        }
        Some(SCHEMA) => {}
        Some(other) => return Err(SearchError::unusable(format!("schema {other}"))),
    }
    Ok(features)
}

/// The only file name the index deletes.
pub const FILE_NAME: &str = "search.db";

/// Deletes `search.db` and its sidecar files. Any other path is refused, so no caller
/// can point the rebuild at a file that is not the index.
/// The index's file and its SQLite companions.
fn index_files(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    ["", "-wal", "-shm", "-journal"]
        .into_iter()
        .map(move |suffix| {
            let mut file = path.as_os_str().to_owned();
            file.push(suffix);
            PathBuf::from(file)
        })
}

/// Refuses an index whose file, or a companion, is a link: opening it would write the
/// index into whatever it names, and the open would change that file's mode.
fn refuse_links(path: &Path) -> Result<(), SearchError> {
    for file in index_files(path) {
        if std::fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(SearchError::Index(format!(
                "refusing {}: it is a link",
                file.display()
            )));
        }
    }
    Ok(())
}

fn remove_files(path: &Path) -> Result<(), SearchError> {
    if path.file_name().and_then(|n| n.to_str()) != Some(FILE_NAME) {
        return Err(SearchError::Index(format!(
            "refusing to delete {}: the index file is named {FILE_NAME}",
            path.display()
        )));
    }
    refuse_links(path)?;
    for file in index_files(path) {
        match std::fs::remove_file(file) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(SearchError::Index(err.to_string())),
        }
    }
    Ok(())
}

impl SearchIndex {
    /// Opens `path`, creating it owner-only. Only a file that is corrupt or of another
    /// schema is deleted and created again; any other failure (busy, I/O, permission,
    /// or a file that is a link) is returned and leaves the file alone.
    pub fn open(path: &Path) -> Result<Self, SearchError> {
        let attempt = || -> Result<Self, SearchError> {
            refuse_links(path)?;
            let conn = SqliteConn::open_file(path).map_err(SearchError::from_index)?;
            let features = create(&conn)?;
            Ok(Self {
                conn,
                path: Some(path.to_owned()),
                features,
                batch: BATCH,
            })
        };
        match attempt() {
            Err(SearchError::Corrupt(_)) => {
                remove_files(path)?;
                attempt()
            }
            other => other,
        }
    }

    pub fn open_in_memory() -> Result<Self, SearchError> {
        let conn = SqliteConn::open_in_memory().map_err(SearchError::from_index)?;
        let features = create(&conn)?;
        Ok(Self {
            conn,
            path: None,
            features,
            batch: BATCH,
        })
    }

    pub fn features(&self) -> Features {
        self.features
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Deletes everything and starts again empty.
    pub fn reset(&mut self) -> Result<(), SearchError> {
        let batch = self.batch;
        *self = match self.path.take() {
            Some(path) => {
                // Closing first releases the file, so the new one does not share its WAL.
                let placeholder = Self::open_in_memory()?;
                drop(std::mem::replace(self, placeholder));
                remove_files(&path)?;
                Self::open(&path)?
            }
            None => Self::open_in_memory()?,
        };
        self.batch = batch;
        Ok(())
    }

    /// Counts documents by kind.
    pub fn counts(&self) -> Result<Vec<(String, u64)>, SearchError> {
        Ok(self
            .conn
            .query(
                "SELECT kind, COUNT(*) FROM docs GROUP BY kind ORDER BY kind",
                &[],
            )
            .map_err(SearchError::from_index)?
            .iter()
            .map(|row| (row.get_string(0), row.get_u64(1)))
            .collect())
    }

    fn meta(&self, key: &str) -> Result<Option<String>, SearchError> {
        Ok(self
            .conn
            .query(
                "SELECT value FROM meta WHERE key = ?1",
                &[SqlVal::from(key)],
            )
            .map_err(SearchError::from_index)?
            .first()
            .map(|row| row.get_string(0)))
    }

    fn set_meta(conn: &SqliteConn, key: &str, value: &str) -> Result<(), String> {
        conn.execute(
            "INSERT INTO meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            &[SqlVal::from(key), SqlVal::from(value)],
        )?;
        Ok(())
    }
}

/// The daemon's handle: one index, opened on first use, rebuilt when it is corrupt.
pub struct SearchHandle {
    path: Option<PathBuf>,
    index: Mutex<Option<SearchIndex>>,
}

/// Log entries or documents read from `vapor.db` per step; each step holds the store's
/// lock for one bounded read.
const BATCH: usize = 256;

/// The most a search spends catching the index up before it answers.
pub const READ_BUDGET: Duration = Duration::from_millis(150);

/// The most batches a search applies before it answers.
const READ_STEPS: usize = 8;

impl SearchHandle {
    /// `path` is `search.db` beside `vapor.db`; `None` keeps the index in memory.
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            index: Mutex::new(None),
        }
    }

    /// The open index. A file that cannot be opened for a reason other than
    /// corruption is not replaced by an in-memory copy: the error is returned, and the
    /// next call tries again.
    fn opened<'a>(
        &self,
        slot: &'a mut Option<SearchIndex>,
    ) -> Result<&'a mut SearchIndex, SearchError> {
        if slot.is_none() {
            *slot = Some(match &self.path {
                Some(path) => SearchIndex::open(path)?,
                None => SearchIndex::open_in_memory()?,
            });
        }
        Ok(slot.as_mut().expect("opened above"))
    }

    /// Catches the index up with `store`, as far as the log's head when the search
    /// began and for at most `budget` and a few batches, then runs `read` on it. The
    /// flag is `true` when the index held everything up to that head; past the budget,
    /// while the background seed runs, or when `vapor.db` is busy, it answers from what
    /// is indexed with `false`. A search never seeds the index: only `refresh` does. A
    /// corrupt index is reset, left for `refresh` to seed, and read empty.
    pub fn read<T>(
        &self,
        store: &VaporStore,
        budget: Duration,
        read: impl Fn(&SearchIndex) -> Result<T, SearchError>,
    ) -> Result<(T, bool), SearchError> {
        let deadline = std::time::Instant::now() + budget;
        self.read_with_time(
            store,
            || deadline.saturating_duration_since(std::time::Instant::now()),
            read,
        )
    }

    fn read_with_time<T>(
        &self,
        store: &VaporStore,
        left: impl Fn() -> Duration,
        read: impl Fn(&SearchIndex) -> Result<T, SearchError>,
    ) -> Result<(T, bool), SearchError> {
        let mut slot = self.index.lock().unwrap_or_else(|e| e.into_inner());
        let index = self.opened(&mut slot)?;
        let caught_up = Self::catch_up(index, store, left)?;
        Self::run(index, caught_up, &read)
    }

    fn catch_up(
        index: &mut SearchIndex,
        store: &VaporStore,
        left: impl Fn() -> Duration,
    ) -> Result<bool, SearchError> {
        match index.catch_up(store, left) {
            Ok(progress) => Ok(progress.current),
            Err(SearchError::Corrupt(err)) => {
                eprintln!("vapord: search.db is reset after an error: {err}");
                index.reset()?;
                Ok(false)
            }
            Err(SearchError::Store(_)) => Ok(false),
            Err(err) => Err(err),
        }
    }

    fn run<T>(
        index: &mut SearchIndex,
        caught_up: bool,
        read: &impl Fn(&SearchIndex) -> Result<T, SearchError>,
    ) -> Result<(T, bool), SearchError> {
        match read(index) {
            Ok(value) => Ok((value, caught_up)),
            Err(SearchError::Corrupt(err)) => {
                eprintln!("vapord: search.db is reset after an error: {err}");
                index.reset()?;
                Ok((read(index)?, false))
            }
            Err(err) => Err(err),
        }
    }

    /// Background upkeep: opens, seeds, and catches up the index one batch at a time,
    /// each waiting at most `wait` for the store's lock, until it is current or `stop`
    /// says so; then prunes the change log through what the index holds.
    pub fn refresh(
        &self,
        store: &VaporStore,
        wait: Duration,
        stop: &dyn Fn() -> bool,
    ) -> Result<SyncProgress, SearchError> {
        loop {
            let progress = {
                let mut slot = self.index.lock().unwrap_or_else(|e| e.into_inner());
                let index = self.opened(&mut slot)?;
                match index.sync(store, Some(wait), 1, None, true, stop) {
                    Ok(progress) => progress,
                    Err(SearchError::Corrupt(err)) => {
                        eprintln!("vapord: search.db is rebuilt after an error: {err}");
                        index.reset()?;
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            };
            if progress.current {
                store
                    .prune_search_log(progress.cursor, Some(wait))
                    .map_err(SearchError::Store)?;
                return Ok(progress);
            }
            if stop() {
                return Ok(progress);
            }
        }
    }

    /// `GET /v1/forum/search`. Its body cannot say an answer is partial, so it never
    /// answers from an index that is not current: while upkeep seeds the index, when
    /// the index is further behind than a search may catch up, or when it cannot be
    /// read, it answers from `vapor.db` as it did before `search.db`, with the same
    /// bytes.
    pub fn forum_search(
        &self,
        store: &VaporStore,
        project: Option<&str>,
        query: &str,
        embedding: Option<(&[i8; 256], &[u8; 32])>,
        limit: usize,
    ) -> Result<Vec<vapor_proto::HybridSearchHit>, SearchError> {
        let deadline = std::time::Instant::now() + READ_BUDGET;
        let from_index = {
            let mut slot = self.index.lock().unwrap_or_else(|e| e.into_inner());
            match self.opened(&mut slot) {
                Ok(index) => match Self::catch_up(index, store, || {
                    deadline.saturating_duration_since(std::time::Instant::now())
                }) {
                    Ok(true) => Self::run(index, true, &|index: &SearchIndex| {
                        index.forum_search(project, query, embedding, limit)
                    })
                    .ok()
                    .filter(|(_, current)| *current)
                    .map(|(hits, _)| hits),
                    Ok(false) | Err(_) => None,
                },
                Err(_) => None,
            }
        };
        match from_index {
            Some(hits) => Ok(hits),
            None => legacy::forum_search_in_store(store, project, query, embedding, limit),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_index<T>(&self, f: impl FnOnce(&mut SearchIndex) -> T) -> T {
        let mut slot = self.index.lock().unwrap_or_else(|e| e.into_inner());
        f(self.opened(&mut slot).unwrap())
    }
}

#[cfg(test)]
mod tests;
