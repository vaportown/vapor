// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Scrubbed summaries of turns and chapters. Files from older versions also hold prompts that
//! the person imported.

mod digests;
pub use digests::{ChapterText, DigestCommit, DigestSource, DigestState, DigestText, DigestTurn};

use crate::SearchIndex;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use vapor_store::sqlite_ffi::SqliteConn;

/// What older versions record as the origin of a row's columns.
const BASIS: &str = "vapor.db/_vapor_vec_index ident.v1";

pub fn path(vapor_db: &Path) -> PathBuf {
    vapor_db
        .with_file_name("prompt-history")
        .join(crate::FILE_NAME)
}
fn hex(s: &str) -> bool {
    s.len() == 24
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn valid_session(s: &str) -> bool {
    s.split_once(':')
        .is_some_and(|(h, id)| matches!(h, "codex" | "claude" | "antigravity") && hex(id))
}
fn valid_exchange(s: &str) -> bool {
    s.strip_prefix("e_").is_some_and(hex)
}
fn valid_project(s: &str) -> bool {
    s.len() <= 80
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
fn key(kind: Kind, session: &str, exchange: &str, host: &str) -> String {
    format!("{}/{session}/{exchange}@{host}", kind.name())
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Prompt,
    TurnSummary,
    ChapterSummary,
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::TurnSummary => "turn_summary",
            Self::ChapterSummary => "chapter_summary",
        }
    }
}

pub fn scrub(text: &str) -> String {
    let (text, _) = vapor_store::scrub_text_secrets(text);
    vapor_telemetry::scrub::scrub_search_text(&text)
}

impl SearchIndex {
    /// Open only a dedicated, identified history index. A foreign or corrupt
    /// database stays in place. Only what writes may create the file.
    pub fn open_history(path: &Path, create_new: bool) -> Result<Self, String> {
        const APP_ID: u32 = 0x56504831;
        if path.file_name().and_then(|x| x.to_str()) != Some(crate::FILE_NAME)
            || path
                .parent()
                .and_then(Path::file_name)
                .and_then(|x| x.to_str())
                != Some("prompt-history")
        {
            return Err("Unexpected prompt history location".into());
        }
        let parent = path.parent().expect("validated above");
        let io = |_: std::io::Error| String::from("Cannot open private prompt history");
        if create_new && !parent.exists() {
            match vapor_os::private_file::create_dir(parent, false) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(e)),
            }
        }
        let dir = std::fs::symlink_metadata(parent).map_err(io)?;
        if !dir.is_dir() {
            return Err("Unsafe prompt history directory".into());
        }
        if vapor_os::private_file::is_private(&dir) != Some(true) {
            return Err("Prompt history directory must be owner-only".into());
        }
        let _publisher = if create_new && !path.exists() {
            Some(vapor_os::private_file::lock(&parent.join("initialize.lock")).map_err(io)?)
        } else {
            None
        };
        crate::refuse_links(path)?;
        if create_new && !path.exists() {
            // Initialize off to the side. Concurrent publishers race only on the
            // no-clobber operation. On interruption the published name is either
            // absent or contains the complete schema, never an empty reservation.
            if crate::index_files(path)
                .skip(1)
                .any(|sidecar| sidecar.exists())
                && !path.exists()
            {
                return Err("Unrecognized prompt history sidecar".into());
            }
            let staged = tempfile::NamedTempFile::new_in(parent).map_err(io)?;
            {
                let conn = SqliteConn::open_file(staged.path())?;
                conn.exec_batch(&format!(
                    "PRAGMA journal_mode=DELETE; PRAGMA application_id={APP_ID};"
                ))?;
                crate::create(&conn)?;
                conn.exec_batch(
                    "INSERT INTO fts(fts,rank) VALUES('secure-delete',1);
                                 INSERT INTO idfts(idfts,rank) VALUES('secure-delete',1);",
                )?;
            }
            staged.as_file().sync_all().map_err(io)?;
            match staged.persist_noclobber(path) {
                Ok(_) => {
                    std::fs::File::open(parent)
                        .and_then(|dir| dir.sync_all())
                        .map_err(io)?;
                }
                Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(e.error)),
            }
        }
        crate::refuse_links(path)?;
        let mut header = [0; 100];
        std::fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut header))
            .map_err(io)?;
        if &header[..16] != b"SQLite format 3\0"
            || u32::from_be_bytes(header[68..72].try_into().unwrap()) != APP_ID
        {
            return Err("Unrecognized prompt history file".into());
        }
        let conn = SqliteConn::open_file(path)?;
        conn.exec_batch("PRAGMA secure_delete=ON;")?;
        crate::create(&conn)?;
        digests::discard_checkpoints(&conn)?;
        Ok(Self { conn })
    }

    /// Rises with every change to what is stored. It is 0 while nothing was ever written.
    pub fn history_revision(&self) -> Result<u64, String> {
        let sql = "SELECT CAST(value AS INTEGER) FROM meta WHERE key='prompt_history_revision'";
        let rows = self.conn.query(sql, &[])?;
        Ok(rows.first().map_or(0, |row| row.get_u64(0)))
    }

    /// Takes out what is stored of one turn, and lets nothing about it in again.
    pub fn history_withhold(
        &self,
        host: &str,
        session: &str,
        exchange: &str,
    ) -> Result<(), String> {
        if !valid_session(session) || !valid_exchange(exchange) {
            return Err("Invalid history turn".into());
        }
        self.conn.with_tx(|conn| {
            conn.execute_cached(
                "INSERT OR IGNORE INTO meta(key,value) VALUES(?1,'1')",
                &[format!("excluded:{host}/{session}/{exchange}").into()],
            )?;
            for kind in [Kind::Prompt, Kind::TurnSummary, Kind::ChapterSummary] {
                remove_item(conn, &key(kind, session, exchange, host))?;
            }
            digests::withdraw(conn, host, session, exchange)?;
            bump(conn)
        })
    }

    /// Takes out what is stored of a session, and lets nothing about it in again. Returns how
    /// many texts there were.
    pub fn history_forget(&self, host: &str, session: &str) -> Result<usize, String> {
        if !valid_session(session) {
            return Err("Invalid history session".into());
        }
        self.conn.with_tx(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO meta(key,value) VALUES(?1,'1')",
                &[format!("forgotten:{session}").into()],
            )?;
            let rows = conn.query(
                "SELECT DISTINCT source_kind FROM docs WHERE host=?1 AND parent=?2",
                &[host.into(), session.into()],
            )?;
            for row in &rows {
                remove_item(conn, &row.get_string(0))?;
            }
            digests::forget_rows(conn, host, session)?;
            if !rows.is_empty() {
                bump(conn)?;
            }
            Ok(rows.len())
        })
    }
}

/// One text about a turn or a chapter. A chapter's is stored under its last turn.
struct Document<'a> {
    session: &'a str,
    exchange: String,
    kind: Kind,
    project: &'a str,
    started_at_secs: u64,
    title: &'a str,
    text: &'a str,
}

/// Stores a text in place of the one before it.
fn put(conn: &SqliteConn, host: &str, doc: &Document) -> Result<(), String> {
    let text = scrub(doc.text);
    if text.trim().is_empty() {
        return Err("Empty history document".into());
    }
    let key = key(doc.kind, doc.session, &doc.exchange, host);
    let version = format!("{:x}", Sha256::digest(text.as_bytes()));
    remove_item(conn, &key)?;
    conn.execute_cached(
        "INSERT INTO docs(doc, kind, parent, host, class, project, at_ms, title, text, ident,
                basis, content, source_kind, source_version)
             VALUES (?1, 'turn', ?2, ?3, 'derived', ?4, ?5, ?6, ?7, '', ?8, 0, ?1, ?9)",
        &[
            key.into(),
            doc.session.into(),
            host.into(),
            doc.project.into(),
            (doc.started_at_secs * 1000).into(),
            scrub(doc.title).into(),
            text.into(),
            BASIS.into(),
            version.into(),
        ],
    )
    .map(drop)
}

/// Older versions kept facts and vectors beside a document. They go with it.
fn delete_doc(conn: &SqliteConn, doc: &str) -> Result<(), String> {
    for sql in [
        "DELETE FROM facts WHERE doc = (SELECT id FROM docs WHERE doc = ?1)",
        "DELETE FROM vecs WHERE doc = (SELECT id FROM docs WHERE doc = ?1)",
        "DELETE FROM docs WHERE doc = ?1",
    ] {
        conn.execute_cached(sql, &[doc.into()])?;
    }
    Ok(())
}

fn remove_item(conn: &SqliteConn, root: &str) -> Result<(), String> {
    for row in conn.query_cached("SELECT doc FROM docs WHERE source_kind=?1", &[root.into()])? {
        delete_doc(conn, &row.get_string(0))?;
    }
    Ok(())
}

fn bump(conn: &SqliteConn) -> Result<(), String> {
    conn.execute_cached(
        "INSERT INTO meta VALUES('prompt_history_revision','1') ON CONFLICT(key)
         DO UPDATE SET value=CAST(value AS INTEGER)+1",
        &[],
    )
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "claude:000000000000000000000001";

    fn turn(n: u64, text: &str) -> Document<'_> {
        Document {
            session: SESSION,
            exchange: format!("e_{n:024x}"),
            kind: Kind::TurnSummary,
            project: "fixture",
            started_at_secs: n,
            title: "",
            text,
        }
    }

    fn texts(db: &SearchIndex) -> Vec<String> {
        let rows = db.conn.query("SELECT text FROM docs ORDER BY at_ms", &[]);
        rows.unwrap().iter().map(|row| row.get_string(0)).collect()
    }

    #[test]
    fn what_is_stored_has_no_paths_addresses_or_credentials_and_can_be_forgotten() {
        let db = SearchIndex::open_in_memory().unwrap();
        let text = "Fixed it in /Users/dev/secrets with https://example.test/a?private=yes#here and Bearer abcdefghijklmnop";
        put(&db.conn, "host", &turn(1, text)).unwrap();
        put(&db.conn, "host", &turn(2, "Another turn")).unwrap();
        let stored = texts(&db);
        assert!(stored[0].starts_with("Fixed it in "), "{stored:?}");
        for secret in [
            "Users/dev",
            "private=yes",
            "example.test",
            "abcdefghijklmnop",
        ] {
            assert!(!stored[0].contains(secret), "{stored:?}");
        }
        assert_eq!(stored[1], "Another turn");
        let before = db.history_revision().unwrap();
        assert_eq!(db.history_forget("host", SESSION).unwrap(), 2);
        assert!(texts(&db).is_empty());
        assert!(db.history_revision().unwrap() > before);
        assert!(db.history_session_has_exclusions("host", SESSION).unwrap());
    }

    #[test]
    fn a_withheld_turn_goes_with_all_its_texts_and_the_others_stay() {
        let db = SearchIndex::open_in_memory().unwrap();
        for kind in [Kind::Prompt, Kind::TurnSummary, Kind::ChapterSummary] {
            let doc = Document {
                kind,
                ..turn(1, "First")
            };
            put(&db.conn, "host", &doc).unwrap();
        }
        put(&db.conn, "host", &turn(2, "Second")).unwrap();
        let before = db.history_revision().unwrap();
        db.history_withhold("host", SESSION, &turn(1, "").exchange)
            .unwrap();
        assert_eq!(texts(&db), ["Second"]);
        assert!(db.history_revision().unwrap() > before);
        assert!(db.history_session_has_exclusions("host", SESSION).unwrap());
        assert!(db.history_withhold("host", SESSION, "e_1").is_err());
    }

    #[test]
    fn initialization_can_retry_after_an_interrupted_unpublished_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let target = path(&dir.path().join("vapor.db"));
        let parent = target.parent().unwrap();
        vapor_os::private_file::create_dir(parent, false).unwrap();
        std::fs::write(parent.join("abandoned-candidate"), b"interrupted").unwrap();
        assert!(!target.exists());
        let readers: Vec<_> = (0..2)
            .map(|_| {
                let target = target.clone();
                std::thread::spawn(move || SearchIndex::open_history(&target, true).is_ok())
            })
            .collect();
        for result in readers {
            assert!(result.join().unwrap());
        }
        assert!(SearchIndex::open_history(&target, false).is_ok());
    }

    #[test]
    fn open_refuses_foreign_history_and_keeps_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = path(&dir.path().join("vapor.db"));
        assert!(SearchIndex::open_history(&path, false).is_err() && !path.exists());
        drop(SearchIndex::open_history(&path, true).unwrap());
        assert!(SearchIndex::open_history(&path, false).is_ok());
        std::fs::write(&path, b"foreign file").unwrap();
        assert!(SearchIndex::open_history(&path, true).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"foreign file");
    }
}
