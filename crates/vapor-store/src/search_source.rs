// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What `search.db` is built from: the rows of `_vapor_vec_index`, each with the
//! author, state, time, and minting clock of the Forum or session row it came from,
//! and a log of the documents that changed.
//!
//! `_vapor_vec_index` stays the record of which search documents exist. Its rows
//! cannot be rebuilt from the Forum tables alone: a synced post was indexed under its
//! thread id, and a media row holds the only copy of the media's vector. Triggers log
//! every insert, update, and delete in the same transaction as the change, so the
//! index never misses one. The log is local: no outbox trigger reads it.
//!
//! Only a store that follows the log installs it ([`VaporStore::enable_search_log`]:
//! the daemon); a phone's replica or any other opener gets no triggers. The log keeps
//! at most [`SEARCH_LOG_CAP`] entries: past that, the oldest go and the pruned mark
//! moves past them, so a follower that stopped, or a daemon older than the follower
//! running on a file that has the triggers, cannot grow it without limit, and a
//! follower that falls further behind rebuilds.
use std::time::Duration;

use crate::events::{Deadline, lock_until};
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};
use crate::{StoreInner, VaporStore};

/// The most entries the change log keeps: 64 of the follower's 256-entry batches.
pub const SEARCH_LOG_CAP: u64 = 16_384;

/// How often, in log entries, the cap is applied.
const CAP_STEP: u64 = 256;

const LOG_TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS _vapor_search_log (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    doc_id TEXT NOT NULL
);
"#;

const LOG_TRIGGERS_SQL: &str = r#"
CREATE TRIGGER IF NOT EXISTS trg_search_log_ins AFTER INSERT ON _vapor_vec_index
BEGIN INSERT INTO _vapor_search_log(doc_id) VALUES (NEW.doc_id); END;
CREATE TRIGGER IF NOT EXISTS trg_search_log_upd AFTER UPDATE ON _vapor_vec_index
BEGIN INSERT INTO _vapor_search_log(doc_id) VALUES (NEW.doc_id); END;
CREATE TRIGGER IF NOT EXISTS trg_search_log_del AFTER DELETE ON _vapor_vec_index
BEGIN INSERT INTO _vapor_search_log(doc_id) VALUES (OLD.doc_id); END;
-- A decision's status is a fact of its document; retiring one leaves its text alone.
CREATE TRIGGER IF NOT EXISTS trg_search_log_decision AFTER UPDATE OF status ON plugin_forum__decisions
BEGIN INSERT INTO _vapor_search_log(doc_id) VALUES ('forum_decision:' || NEW.id); END;
"#;

/// Every `step` entries, drops those more than `cap` behind and records how far the
/// log reaches back.
fn cap_sql(cap: u64, step: u64) -> String {
    format!(
        "CREATE TRIGGER IF NOT EXISTS trg_search_log_cap AFTER INSERT ON _vapor_search_log
         WHEN NEW.seq % {step} = 0 AND NEW.seq > {cap}
         BEGIN
           DELETE FROM _vapor_search_log WHERE seq <= NEW.seq - {cap};
           INSERT INTO _vapor_meta(key, value) VALUES ('{PRUNED_KEY}', NEW.seq - {cap})
             ON CONFLICT(key) DO UPDATE SET value = MAX(CAST(value AS INTEGER), excluded.value);
         END;"
    )
}

/// Names this log, so an index can tell a `vapor.db` restored or replaced under it.
const TOKEN_KEY: &str = "search_log_token";

/// Run by every opener: a file whose log triggers outlived their table (dropped by
/// hand, or by a tool) gets the table back.
pub(crate) fn repair(conn: &SqliteConn) {
    let present = |name: &str| {
        conn.query(
            "SELECT 1 FROM sqlite_master WHERE name = ?1",
            &[SqlVal::from(name)],
        )
        .is_ok_and(|rows| !rows.is_empty())
    };
    if present("trg_search_log_ins") && !present("_vapor_search_log") {
        restore(conn);
    }
}

/// Whether `error` is a write failing because the log's table is gone.
pub(crate) fn is_missing_log(error: &str) -> bool {
    error.contains("no such table") && error.contains("_vapor_search_log")
}

/// Puts back a log table the triggers write to: empty, under a new token and with no
/// pruned mark, so a follower sees another log and rebuilds. When that fails, the
/// triggers go, so a person's write never fails because of the search log. Runs in
/// the caller's transaction when there is one. Returns whether a write can be tried
/// again.
pub(crate) fn restore(conn: &SqliteConn) -> bool {
    let sql = format!(
        "{LOG_TABLE_SQL}{cap}
         INSERT INTO _vapor_meta(key, value) VALUES ('{TOKEN_KEY}', lower(hex(randomblob(16))))
           ON CONFLICT(key) DO UPDATE SET value = excluded.value;
         DELETE FROM _vapor_meta WHERE key = '{PRUNED_KEY}';",
        cap = cap_sql(SEARCH_LOG_CAP, CAP_STEP)
    );
    conn.exec_batch(&sql).is_ok()
        || conn
            .exec_batch(
                "DROP TRIGGER IF EXISTS trg_search_log_ins; DROP TRIGGER IF EXISTS trg_search_log_upd;
                 DROP TRIGGER IF EXISTS trg_search_log_del; DROP TRIGGER IF EXISTS trg_search_log_decision;
                 DROP TRIGGER IF EXISTS trg_search_log_cap;",
            )
            .is_ok()
}

const PRUNED_KEY: &str = "search_log_pruned";

const SOURCE_SELECT: &str = "SELECT v.rowid, v.doc_id, v.kind, v.project, v.title, v.body,
    v.is_kept_decision, v.model_id, v.vec_int8, v.vec_bits, v.content_sha256,
    COALESCE(p.author, q.author, d.author),
    COALESCE(d.status, CASE WHEN q.id IS NULL THEN NULL WHEN q.answer IS NULL THEN 'open' ELSE 'answered' END),
    COALESCE(p.created_at_secs, q.updated_at_secs, d.updated_at_secs, t.updated_at_secs, 0),
    COALESCE(p.hlc, q.hlc, d.hlc, t.hlc),
    CASE WHEN t.id IS NULL THEN NULL ELSE json_extract(t.record_json, '$.host_id') END
  FROM _vapor_vec_index v
  LEFT JOIN plugin_forum__posts p ON v.kind = 'forum_post' AND p.id = substr(v.doc_id, 12)
  LEFT JOIN plugin_forum__questions q ON v.kind = 'forum_question' AND q.id = substr(v.doc_id, 16)
  LEFT JOIN plugin_forum__decisions d ON v.kind = 'forum_decision' AND d.id = substr(v.doc_id, 16)
  LEFT JOIN core_tasks t ON v.kind = 'task' AND t.id = substr(v.doc_id, 6)";

/// One search document as `vapor.db` holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchSource {
    /// The row's rowid in `_vapor_vec_index`; a rewritten document gets a new one.
    pub rowid: i64,
    /// `forum_post:<id>`, `forum_question:<id>`, `forum_decision:<id>`, `task:<id>`, or `media:<sha256>`.
    pub doc_id: String,
    pub kind: String,
    pub project: String,
    pub title: String,
    pub body: String,
    pub kept: bool,
    /// `vapor-hash-256d-v1` until the local embedding service replaces the vector.
    pub model_id: String,
    pub vec_int8: Vec<u8>,
    pub vec_bits: Vec<u8>,
    pub content_sha256: String,
    pub author: Option<String>,
    /// A decision's status, or `open` and `answered` for a question.
    pub state: Option<String>,
    /// A post's creation, or the last change of a question, decision, or session record.
    pub at_secs: u64,
    /// The source row's HLC stamp.
    pub hlc: Option<String>,
    /// A session record's host.
    pub host_id: Option<String>,
}

/// A logged change: the document as it is now, or `None` when it is gone.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchSourceChange {
    pub seq: u64,
    pub doc_id: String,
    pub row: Option<SearchSource>,
}

/// The changes logged after a sequence number, with the bounds the log had in the
/// same snapshot: a follower whose number is behind `bounds.pruned_through`, or whose
/// token differs, has lost entries and must rebuild instead of applying these.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchSourceChanges {
    pub bounds: SearchLogBounds,
    pub changes: Vec<SearchSourceChange>,
}

/// The log's newest sequence number, how far it has been pruned, and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchLogBounds {
    pub head: u64,
    pub pruned_through: u64,
    /// Made when the log is made; another value means another log.
    pub token: String,
}

fn source(row: &SqlRow) -> SearchSource {
    SearchSource {
        rowid: row.get_i64(0),
        doc_id: row.get_string(1),
        kind: row.get_string(2),
        project: row.get_string(3),
        title: row.get_string(4),
        body: row.get_string(5),
        kept: row.get_i64(6) != 0,
        model_id: row.get_string(7),
        vec_int8: row.get_blob(8),
        vec_bits: row.get_blob(9),
        content_sha256: row.get_string(10),
        author: row.get_opt_string(11),
        state: row.get_opt_string(12),
        at_secs: row.get_u64(13),
        hlc: row.get_opt_string(14),
        host_id: row.get_opt_string(15),
    }
}

fn bounds(conn: &SqliteConn) -> Result<SearchLogBounds, String> {
    let head = conn
        .query(
            "SELECT seq FROM sqlite_sequence WHERE name = '_vapor_search_log'",
            &[],
        )?
        .first()
        .map_or(0, |row| row.get_u64(0));
    let pruned_through = conn
        .query(
            "SELECT CAST(value AS INTEGER) FROM _vapor_meta WHERE key = ?1",
            &[PRUNED_KEY.into()],
        )?
        .first()
        .map_or(0, |row| row.get_u64(0));
    let token = conn
        .query(
            "SELECT value FROM _vapor_meta WHERE key = ?1",
            &[TOKEN_KEY.into()],
        )?
        .first()
        .map(|row| row.get_string(0))
        .ok_or("the search log is not enabled in this store")?;
    Ok(SearchLogBounds {
        head,
        pruned_through,
        token,
    })
}

impl VaporStore {
    /// Installs the change log `search.db` follows, if it is not there. Only a store
    /// that follows it calls this; it is additive, and a failure leaves the store
    /// usable with search unavailable.
    pub fn enable_search_log(&self) -> Result<(), String> {
        self.enable_search_log_capped(SEARCH_LOG_CAP, CAP_STEP)
    }

    /// [`Self::enable_search_log`] with another cap and step, for tests that fill it.
    #[doc(hidden)]
    pub fn enable_search_log_capped(&self, cap: u64, step: u64) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .conn
            .query(
                "SELECT 1 WHERE (
                     SELECT COUNT(*) FROM sqlite_master
                     WHERE (type = 'table' AND name = '_vapor_search_log')
                        OR (type = 'trigger' AND name IN (
                            'trg_search_log_ins',
                            'trg_search_log_upd',
                            'trg_search_log_del',
                            'trg_search_log_decision',
                            'trg_search_log_cap'
                        ))
                 ) = 6
                 AND EXISTS(SELECT 1 FROM _vapor_meta WHERE key = ?1)",
                &[TOKEN_KEY.into()],
            )
            .is_ok_and(|rows| !rows.is_empty())
        {
            return Ok(());
        }
        guard.conn.with_tx(|conn| {
            conn.exec_batch(LOG_TABLE_SQL)?;
            conn.exec_batch(LOG_TRIGGERS_SQL)?;
            conn.exec_batch(&cap_sql(cap, step))?;
            conn.execute(
                "INSERT INTO _vapor_meta(key, value) VALUES (?1, lower(hex(randomblob(16))))
                 ON CONFLICT(key) DO NOTHING",
                &[TOKEN_KEY.into()],
            )?;
            Ok(())
        })
    }

    /// Whether this store's file carries the change log's triggers.
    pub fn search_log_enabled(&self) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .conn
            .query(
                "SELECT 1 FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'trg_search_log_%'",
                &[],
            )
            .is_ok_and(|rows| !rows.is_empty())
    }

    /// Takes the store's lock, waiting at most `wait` when one is given.
    fn search_guard(
        &self,
        wait: Option<Duration>,
    ) -> Result<std::sync::MutexGuard<'_, StoreInner>, String> {
        match wait {
            None => Ok(self.inner.lock().unwrap_or_else(|e| e.into_inner())),
            Some(wait) => lock_until(&self.inner, &Deadline::system(wait)),
        }
    }

    pub fn search_log_bounds(&self, wait: Option<Duration>) -> Result<SearchLogBounds, String> {
        bounds(&self.search_guard(wait)?.conn)
    }

    /// Up to `limit` documents after `after_rowid`, in rowid order, read in one snapshot.
    pub fn search_source_page(
        &self,
        after_rowid: i64,
        limit: usize,
        wait: Option<Duration>,
    ) -> Result<Vec<SearchSource>, String> {
        let guard = self.search_guard(wait)?;
        let rows = guard.conn.query_cached(
            &format!("{SOURCE_SELECT} WHERE v.rowid > ?1 ORDER BY v.rowid LIMIT ?2"),
            &[SqlVal::from(after_rowid), SqlVal::from(limit as i64)],
        )?;
        Ok(rows.iter().map(source).collect())
    }

    /// The documents logged after `after_seq`, at most `limit` log entries, each once
    /// at its newest entry, in that order, with its current row, and the log's bounds.
    /// One lock hold and one snapshot, so the bounds say whether entries after
    /// `after_seq` were trimmed before these were read.
    pub fn search_source_changes(
        &self,
        after_seq: u64,
        limit: usize,
        wait: Option<Duration>,
    ) -> Result<SearchSourceChanges, String> {
        let guard = self.search_guard(wait)?;
        let _snapshot = guard.conn.read_snapshot()?;
        let bounds = bounds(&guard.conn)?;
        if after_seq < bounds.pruned_through {
            return Ok(SearchSourceChanges {
                bounds,
                changes: Vec::new(),
            });
        }
        let logged = guard.conn.query_cached(
            "SELECT doc_id, MAX(seq) AS last FROM
               (SELECT seq, doc_id FROM _vapor_search_log WHERE seq > ?1 ORDER BY seq LIMIT ?2)
             GROUP BY doc_id ORDER BY last",
            &[SqlVal::from(after_seq), SqlVal::from(limit as i64)],
        )?;
        let mut changes = Vec::with_capacity(logged.len());
        let one = format!("{SOURCE_SELECT} WHERE v.doc_id = ?1");
        for entry in logged {
            let doc_id = entry.get_string(0);
            let row = guard
                .conn
                .query_cached(&one, &[SqlVal::from(doc_id.as_str())])?
                .first()
                .map(source);
            changes.push(SearchSourceChange {
                seq: entry.get_u64(1),
                doc_id,
                row,
            });
        }
        Ok(SearchSourceChanges { bounds, changes })
    }

    /// Removes log entries through `through`, which an index has applied, and records
    /// how far the log reaches back so an index that is further behind rebuilds.
    pub fn prune_search_log(&self, through: u64, wait: Option<Duration>) -> Result<(), String> {
        let guard = self.search_guard(wait)?;
        guard.conn.with_tx(|conn| {
            let through = through.min(bounds(conn)?.head);
            conn.execute(
                "DELETE FROM _vapor_search_log WHERE seq <= ?1",
                &[SqlVal::from(through)],
            )?;
            conn.execute(
                "INSERT INTO _vapor_meta(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = MAX(CAST(value AS INTEGER), excluded.value)",
                &[PRUNED_KEY.into(), SqlVal::from(through)],
            )?;
            Ok(())
        })
    }
}

/// A row of `_vapor_vec_index` as the search before `search.db` read it.
#[derive(Debug, Clone, PartialEq)]
pub struct StoreSearchDoc {
    pub project: String,
    pub kind: String,
    pub kept: bool,
    pub vec_bits: Vec<u8>,
    pub doc_id: String,
    pub model_id: String,
    pub vec_int8: Vec<u8>,
    pub title: String,
    pub body: String,
}

impl VaporStore {
    /// What `GET /v1/forum/search` read before `search.db`, with the same statements:
    /// every document (of `project`), and the ids `_vapor_search_fts` ranks first for
    /// `fts_expr`, at most `fts_limit`. It answers that route while `search.db` is not
    /// current; a v2 route that can say its answer is partial replaces it.
    pub fn search_documents_in_store(
        &self,
        project: Option<&str>,
        fts_expr: Option<&str>,
        fts_limit: usize,
    ) -> Result<(Vec<StoreSearchDoc>, Vec<String>), String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let project = project.filter(|p| !p.trim().is_empty());
        let rows = guard.conn.query(
            "SELECT doc_id, kind, project, title, body, is_kept_decision, vec_int8, vec_bits, model_id
             FROM _vapor_vec_index WHERE (?1 IS NULL OR project = ?1)",
            &[project.map(SqlVal::from).unwrap_or(SqlVal::Null)],
        )?;
        let docs = rows
            .iter()
            .map(|row| StoreSearchDoc {
                doc_id: row.get_string(0),
                kind: row.get_string(1),
                project: row.get_string(2),
                title: row.get_string(3),
                body: row.get_string(4),
                kept: row.get_i64(5) != 0,
                vec_int8: row.get_blob(6),
                vec_bits: row.get_blob(7),
                model_id: row.get_string(8),
            })
            .collect();
        let mut fts_ids = Vec::new();
        if guard.fts5_enabled
            && let Some(expr) = fts_expr
        {
            let limit = SqlVal::from(fts_limit as i64);
            let rows = match project {
                Some(project) => guard.conn.query(
                    "SELECT doc_id FROM _vapor_search_fts
                     WHERE _vapor_search_fts MATCH ?1 AND project = ?2
                     ORDER BY bm25(_vapor_search_fts) LIMIT ?3",
                    &[SqlVal::from(expr), SqlVal::from(project), limit],
                ),
                None => guard.conn.query(
                    "SELECT doc_id FROM _vapor_search_fts
                     WHERE _vapor_search_fts MATCH ?1
                     ORDER BY bm25(_vapor_search_fts) LIMIT ?2",
                    &[SqlVal::from(expr), limit],
                ),
            };
            fts_ids.extend(rows.unwrap_or_default().iter().map(|r| r.get_string(0)));
        }
        Ok((docs, fts_ids))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_log_records_every_document_change_once_per_document_and_prunes() {
        let db = VaporStore::open_in_memory("log").unwrap();
        db.enable_search_log().unwrap();
        let start = db.search_log_bounds(None).unwrap();
        db.index_document("one", "post", "p", "One", "first", false)
            .unwrap();
        db.index_document("two", "post", "p", "Two", "second", false)
            .unwrap();
        db.index_document("one", "post", "p", "One", "changed", false)
            .unwrap();
        // An unchanged document writes nothing.
        db.index_document("two", "post", "p", "Two", "second", false)
            .unwrap();
        let changes = db
            .search_source_changes(start.head, 100, None)
            .unwrap()
            .changes;
        assert_eq!(
            changes
                .iter()
                .map(|c| (c.doc_id.as_str(), c.row.as_ref().map(|r| r.body.as_str())))
                .collect::<Vec<_>>(),
            [("two", Some("second")), ("one", Some("changed"))]
        );
        let head = db.search_log_bounds(None).unwrap().head;
        assert_eq!(changes.last().unwrap().seq, head);
        assert!(db.remove_task("missing", 1).is_ok());
        db.prune_search_log(head, Some(Duration::from_millis(50)))
            .unwrap();
        let bounds = db.search_log_bounds(None).unwrap();
        assert_eq!(bounds.pruned_through, head);
        assert!(
            db.search_source_changes(head, 100, None)
                .unwrap()
                .changes
                .is_empty()
        );
        // Sequence numbers keep rising after the log is emptied.
        db.index_document("one", "post", "p", "One", "again", false)
            .unwrap();
        assert!(db.search_log_bounds(None).unwrap().head > head);
        assert_eq!(db.outbox_len().unwrap(), 0, "the log never syncs");
    }

    fn log_rows(db: &VaporStore) -> Option<u64> {
        let guard = db.inner.lock().unwrap();
        guard
            .conn
            .query("SELECT COUNT(*) FROM _vapor_search_log", &[])
            .ok()
            .map(|rows| rows[0].get_u64(0))
    }

    fn temp_db(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vapor-search-log-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        dir.join("vapor.db")
    }

    #[test]
    fn only_a_store_that_follows_the_log_gets_its_triggers() {
        let memory = VaporStore::open_in_memory("plain").unwrap();
        let path = temp_db("plain");
        let file = VaporStore::open(&path, "plain").unwrap();
        for db in [&memory, &file] {
            db.index_document("one", "post", "p", "One", "first", false)
                .unwrap();
            assert!(!db.search_log_enabled());
            assert_eq!(log_rows(db), None, "no log table");
            assert!(db.search_log_bounds(None).is_err());
        }
        file.enable_search_log().unwrap();
        file.index_document("two", "post", "p", "Two", "second", false)
            .unwrap();
        assert!(file.search_log_enabled());
        assert_eq!(log_rows(&file), Some(1));
        // Opening the file again without asking keeps what is there and adds nothing.
        drop(file);
        let again = VaporStore::open(&path, "plain").unwrap();
        assert!(again.search_log_enabled());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_full_log_drops_its_oldest_entries_and_never_fails_a_write() {
        let db = VaporStore::open_in_memory("cap").unwrap();
        db.enable_search_log_capped(8, 4).unwrap();
        for i in 0..30 {
            db.index_document(&format!("d{i}"), "post", "p", "T", "body", false)
                .unwrap();
        }
        let bounds = db.search_log_bounds(None).unwrap();
        assert_eq!(bounds.head, 30);
        assert_eq!(bounds.pruned_through, 28 - 8);
        assert!(log_rows(&db).unwrap() <= 8 + 4);
        // What is left starts right after the pruned mark.
        let changes = db
            .search_source_changes(bounds.pruned_through, 100, None)
            .unwrap()
            .changes;
        assert_eq!(changes.first().unwrap().seq, bounds.pruned_through + 1);
        assert_eq!(changes.last().unwrap().seq, 30);
        // A reader behind the mark gets nothing and the bounds that say why.
        let behind = db.search_source_changes(3, 100, None).unwrap();
        assert!(behind.changes.is_empty());
        assert_eq!(behind.bounds, bounds);
    }

    #[test]
    fn triggers_whose_table_is_gone_get_it_back_on_open() {
        let path = temp_db("gone");
        let db = VaporStore::open(&path, "gone").unwrap();
        db.enable_search_log().unwrap();
        db.index_document("one", "post", "p", "One", "first", false)
            .unwrap();
        let before = db.search_log_bounds(None).unwrap();
        db.inner
            .lock()
            .unwrap()
            .conn
            .exec_batch("DROP TABLE _vapor_search_log")
            .unwrap();
        drop(db);
        let db = VaporStore::open(&path, "gone").unwrap();
        db.index_document("one", "post", "p", "One", "changed", false)
            .unwrap();
        let after = db.search_log_bounds(None).unwrap();
        assert_ne!(after.token, before.token, "a follower sees another log");
        assert!(after.head < before.head + 2, "the sequence started again");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
