// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The summaries of sessions, in their own `search.db` under `prompt-history`. The tables and
//! columns are the ones older versions made, so a file opens in both.

pub mod history;

use std::path::{Path, PathBuf};

use vapor_store::sqlite_ffi::SqliteConn;

/// The schema version. A file with a different value isn't used.
const SCHEMA: &str = "search.v1";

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
-- Older histories split one summary into passages ordered by id.
CREATE INDEX IF NOT EXISTS docs_source_kind_id ON docs(source_kind, id);
-- `doc` in facts and vecs is docs.id.
CREATE TABLE IF NOT EXISTS facts (
    doc INTEGER NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
    PRIMARY KEY (doc, key, value)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS facts_key_value ON facts(key, value, doc);
CREATE TABLE IF NOT EXISTS vecs (
    doc INTEGER PRIMARY KEY, model TEXT NOT NULL, bits BLOB NOT NULL, i8 BLOB NOT NULL
);
-- Only older versions search by words. A row that their word tables didn't have would break them.
CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(title, text, ident, content='docs', content_rowid='id',
    tokenize='unicode61 remove_diacritics 2 tokenchars ''_''');
CREATE TRIGGER IF NOT EXISTS docs_fts_ins AFTER INSERT ON docs BEGIN
    INSERT INTO fts(rowid, title, text, ident) VALUES (NEW.id, NEW.title, NEW.text, NEW.ident);
END;
CREATE TRIGGER IF NOT EXISTS docs_fts_del AFTER DELETE ON docs BEGIN
    INSERT INTO fts(fts, rowid, title, text, ident) VALUES ('delete', OLD.id, OLD.title, OLD.text, OLD.ident);
END;
CREATE VIRTUAL TABLE IF NOT EXISTS idfts USING fts5(ident, content='docs', content_rowid='id', tokenize='trigram');
CREATE TRIGGER IF NOT EXISTS docs_idfts_ins AFTER INSERT ON docs BEGIN
    INSERT INTO idfts(rowid, ident) VALUES (NEW.id, NEW.ident);
END;
CREATE TRIGGER IF NOT EXISTS docs_idfts_del AFTER DELETE ON docs BEGIN
    INSERT INTO idfts(idfts, rowid, ident) VALUES ('delete', OLD.id, OLD.ident);
END;
"#;

/// An open `search.db`.
pub struct SearchIndex {
    conn: SqliteConn,
}

fn create(conn: &SqliteConn) -> Result<(), String> {
    conn.exec_batch(SCHEMA_SQL)?;
    let found = conn.query("SELECT value FROM meta WHERE key = 'schema'", &[])?;
    match found.first().map(|row| row.get_string(0)).as_deref() {
        None => conn
            .execute(
                "INSERT INTO meta(key, value) VALUES ('schema', ?1)",
                &[SCHEMA.into()],
            )
            .map(drop),
        Some(SCHEMA) => Ok(()),
        Some(other) => Err(format!("search.db has another schema: {other}")),
    }
}

/// The index's file name.
const FILE_NAME: &str = "search.db";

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
fn refuse_links(path: &Path) -> Result<(), String> {
    for file in index_files(path) {
        if std::fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("refusing {}: it is a link", file.display()));
        }
    }
    Ok(())
}

impl SearchIndex {
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = SqliteConn::open_in_memory()?;
        create(&conn)?;
        Ok(Self { conn })
    }
}
