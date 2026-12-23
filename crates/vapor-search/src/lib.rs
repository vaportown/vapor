// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The history of prompts and summaries, in its own `search.db` under `prompt-history`,
//! and the summaries' receipts. The tables and columns are the ones older versions made,
//! so a file opens in both.

pub mod history;

use std::path::{Path, PathBuf};

use vapor_store::sqlite_ffi::SqliteConn;

/// The schema version. A different value in a file makes it rebuild.
pub const SCHEMA: &str = "search.v1";

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS docs (
    id INTEGER PRIMARY KEY,
    doc TEXT NOT NULL UNIQUE,      -- <reference>@<origin host>
    kind TEXT NOT NULL,            -- chunk | turn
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
}

/// Which SQLite features this host's library gave the index.
struct Features {
    /// FTS5 with the `unicode61` word tokenizer.
    lexical: bool,
    /// FTS5's `trigram` tokenizer (SQLite 3.34 and later). Older versions write to that
    /// table, so a new file still gets it.
    trigram: bool,
}

fn create(conn: &SqliteConn) -> Result<Features, SearchError> {
    conn.exec_batch(SCHEMA_SQL)
        .map_err(SearchError::from_index)?;
    let features = Features {
        lexical: conn.exec_batch(FTS_SQL).is_ok(),
        trigram: conn.exec_batch(IDFTS_SQL).is_ok(),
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

/// The index's file name.
pub const FILE_NAME: &str = "search.db";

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

impl SearchIndex {
    pub fn open_in_memory() -> Result<Self, SearchError> {
        let conn = SqliteConn::open_in_memory().map_err(SearchError::from_index)?;
        create(&conn)?;
        Ok(Self { conn })
    }
}
