// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Building `search.db` from `vapor.db`: a seed that pages through
//! `_vapor_vec_index` in rowid order, then the change log after the position the seed
//! started from. Each step reads one bounded batch under the store's lock and writes it
//! here in one transaction, so a crash between steps only repeats work.
use std::time::Duration;

use vapor_proto::search::{DataClass, DocKind};
use vapor_store::sqlite_ffi::{SqlVal, SqliteConn};
use vapor_store::{SearchSource, VaporStore, normalize_device_hex16};

use crate::{SearchError, SearchIndex};

/// What the rows were built from. A different value would make every row rebuild.
pub(crate) const BASIS: &str = "vapor.db/_vapor_vec_index ident.v1";

/// Where the index stands against the store's change log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncProgress {
    /// The last log entry the index holds.
    pub cursor: u64,
    /// Still copying the documents that existed when the index was created.
    pub seeding: bool,
    /// Nothing is left to read.
    pub current: bool,
}

struct State {
    store: String,
    /// The token of the log the index follows.
    log: String,
    cursor: u64,
    /// The rowid seeded through, or `None` once the seed is done.
    seed_after: Option<i64>,
}

/// A document as `search.db` holds it. `kind` is a `DocKind` name for documents a
/// `SearchQuery` returns; `record` and `media` documents serve `/v1/forum/search` only.
#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    /// `<reference>@<origin host>`.
    pub doc: String,
    pub kind: String,
    pub parent: Option<String>,
    pub host: String,
    pub class: DataClass,
    pub project: String,
    pub at_ms: u64,
    pub title: String,
    pub text: String,
    pub facts: Vec<(String, String)>,
    /// The embedding model, its `int8` vector, and its bits.
    pub vector: Option<(String, Vec<u8>, Vec<u8>)>,
}

/// The origin of a Forum row whose id names no device.
pub const UNKNOWN_HOST: &str = "unknown";

/// The 16-hex device part at the end of a clock stamp or an id minted from one.
pub(crate) fn device_of(stamp: &str) -> Option<String> {
    let (_, device) = stamp.rsplit_once('-')?;
    (device.len() == 16 && device.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| device.to_ascii_lowercase())
}

/// Maps a `vapor.db` search document to its kind, reference, origin host, and facts.
// spec[impl search.document.host-qualified]
pub(crate) fn project(src: &SearchSource, local: &str) -> Document {
    let (prefix, id) = src.doc_id.split_once(':').unwrap_or(("", &src.doc_id));
    // The device part of the id's clock stamp: on every synced row, and the same on
    // every device. An id without one (imported before ids carried it) gets a fixed
    // marker rather than a value that would differ by device.
    let minted = || device_of(id).unwrap_or_else(|| UNKNOWN_HOST.to_owned());
    let (kind, reference, host, class, form) = match prefix {
        "forum_post" => (
            "post",
            format!("post/{id}"),
            minted(),
            DataClass::Forum,
            "post",
        ),
        "forum_question" => (
            "post",
            format!("post/{id}"),
            minted(),
            DataClass::Forum,
            "question",
        ),
        "forum_decision" => (
            "post",
            format!("post/{id}"),
            minted(),
            DataClass::Forum,
            "decision",
        ),
        // A v1 session record: its prompt is content. Only `/v1/forum/search` returns it.
        "task" => (
            "record",
            format!("record/{id}"),
            src.host_id
                .as_deref()
                .filter(|h| !h.trim().is_empty())
                .map(normalize_device_hex16)
                .unwrap_or_else(|| local.to_owned()),
            DataClass::Content,
            "record",
        ),
        // Imported media on this device. Only `/v1/forum/search` returns it.
        "media" => (
            "media",
            format!("media/{id}"),
            local.to_owned(),
            DataClass::Content,
            "media",
        ),
        _ => (
            "other",
            format!("other/{}", src.doc_id),
            local.to_owned(),
            DataClass::Content,
            "other",
        ),
    };
    let mut facts = vec![("kind", form.to_owned()), ("host", host.clone())];
    if !src.project.is_empty() {
        facts.push(("project", src.project.clone()));
    }
    if let Some(author) = src.author.as_ref().filter(|a| !a.is_empty()) {
        facts.push(("author", author.clone()));
    }
    if let Some(state) = &src.state {
        facts.push(("state", state.clone()));
    }
    if src.kept {
        facts.push(("kept", "1".into()));
    }
    Document {
        doc: format!("{reference}@{host}"),
        kind: kind.into(),
        parent: None,
        host,
        class,
        project: src.project.clone(),
        at_ms: src.at_secs.saturating_mul(1000),
        title: src.title.clone(),
        text: src.body.clone(),
        facts: facts.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
        vector: Some((
            src.model_id.clone(),
            src.vec_int8.clone(),
            src.vec_bits.clone(),
        )),
    }
}

/// Identifier-like words of `text` (paths, `snake_case`, `camelCase`, dotted and
/// `::` names), each once, then their parts split apart, so a word query and a
/// substring query both reach them.
pub(crate) fn identifiers(text: &str) -> String {
    let mut found: Vec<&str> = Vec::new();
    for word in text.split_whitespace() {
        let word = word.trim_matches(|c: char| {
            !(c.is_alphanumeric() || c == '_' || c == '/' || c == '.' || c == ':' || c == '-')
        });
        let word = word.trim_end_matches(['.', ':', '-']);
        let len = word.chars().count();
        if !(3..=128).contains(&len) || found.contains(&word) {
            continue;
        }
        let inner = word.trim_matches(|c: char| !c.is_alphanumeric());
        let camel = inner
            .as_bytes()
            .windows(2)
            .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase());
        if camel || inner.contains(['_', '/', '.']) || inner.contains("::") {
            found.push(word);
        }
        if found.len() == 64 {
            break;
        }
    }
    let mut out = found.join(" ");
    for word in &found {
        let mut parts = String::new();
        let mut prev_lower = false;
        for c in word.chars() {
            if !c.is_alphanumeric() {
                parts.push(' ');
                prev_lower = false;
                continue;
            }
            if prev_lower && c.is_uppercase() {
                parts.push(' ');
            }
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
            parts.extend(c.to_lowercase());
        }
        let parts = parts.split_whitespace().collect::<Vec<_>>().join(" ");
        if !parts.is_empty() && parts != *word {
            out.push(' ');
            out.push_str(&parts);
        }
    }
    out
}

pub(super) fn delete_doc(conn: &SqliteConn, legacy: bool, doc: &str) -> Result<(), String> {
    if legacy {
        // FTS5 reads the old terms through legacy_content during DELETE.
        // Keep the source row in docs until that statement finishes.
        conn.execute_cached(
            "DELETE FROM legacy_fts WHERE rowid = (SELECT source_rowid FROM docs WHERE doc = ?1)",
            &[SqlVal::from(doc)],
        )?;
    }
    for sql in [
        "DELETE FROM facts WHERE doc = (SELECT id FROM docs WHERE doc = ?1)",
        "DELETE FROM vecs WHERE doc = (SELECT id FROM docs WHERE doc = ?1)",
        "DELETE FROM docs WHERE doc = ?1",
    ] {
        conn.execute_cached(sql, &[SqlVal::from(doc)])?;
    }
    Ok(())
}

fn write_facts(conn: &SqliteConn, doc: &Document, replace: bool) -> Result<(), String> {
    if replace {
        conn.execute_cached(
            "DELETE FROM facts WHERE doc = (SELECT id FROM docs WHERE doc = ?1)",
            &[SqlVal::from(doc.doc.as_str())],
        )?;
    }
    for (key, value) in &doc.facts {
        conn.execute_cached(
            "INSERT OR IGNORE INTO facts(doc, key, value) SELECT id, ?2, ?3 FROM docs WHERE doc = ?1",
            &[
                SqlVal::from(doc.doc.as_str()),
                SqlVal::from(key.as_str()),
                SqlVal::from(value.as_str()),
            ],
        )?;
    }
    Ok(())
}

fn write_vector(conn: &SqliteConn, doc: &Document) -> Result<(), String> {
    match &doc.vector {
        Some((model, int8, bits)) => conn.execute_cached(
            "INSERT INTO vecs(doc, model, bits, i8) SELECT id, ?2, ?3, ?4 FROM docs WHERE doc = ?1
             ON CONFLICT(doc) DO UPDATE SET model = excluded.model, bits = excluded.bits, i8 = excluded.i8",
            &[
                SqlVal::from(doc.doc.as_str()),
                SqlVal::from(model.as_str()),
                SqlVal::from(bits.clone()),
                SqlVal::from(int8.clone()),
            ],
        ),
        None => conn.execute_cached(
            "DELETE FROM vecs WHERE doc = (SELECT id FROM docs WHERE doc = ?1)",
            &[SqlVal::from(doc.doc.as_str())],
        ),
    }?;
    Ok(())
}

/// The text identifiers are taken from: the title and the text. Fact values are
/// matched whole, by the fact list and the filters, and stay out of this index, which
/// would otherwise double the cost of each write.
fn ident_text(doc: &Document) -> String {
    format!("{}\n{}", doc.title, doc.text)
}

/// Inserts `doc`, which no row holds, with its FTS rows, facts, and vector. A
/// document from `vapor.db` also gets its legacy FTS row under its rowid there, so
/// BM25 ties order as they did in `_vapor_search_fts`, which `vapor.db` fills in the
/// same order, and a rebuild orders them as the log did.
pub(super) fn insert(
    conn: &SqliteConn,
    legacy: bool,
    doc: &Document,
    src: Option<&SearchSource>,
) -> Result<(), String> {
    conn.query(
        "INSERT INTO docs(doc, kind, parent, host, class, project, at_ms, title, text, ident,
                basis, content, source, source_kind, source_rowid, kept, source_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
             RETURNING id",
        &[
            SqlVal::from(doc.doc.as_str()),
            SqlVal::from(doc.kind.as_str()),
            SqlVal::from(doc.parent.clone()),
            SqlVal::from(doc.host.as_str()),
            SqlVal::from(doc.class.as_str()),
            SqlVal::from(doc.project.as_str()),
            SqlVal::from(doc.at_ms),
            SqlVal::from(doc.title.as_str()),
            SqlVal::from(doc.text.as_str()),
            SqlVal::from(identifiers(&ident_text(doc))),
            SqlVal::from(BASIS),
            SqlVal::from(doc.class == DataClass::Content && doc.kind == "chunk"),
            SqlVal::from(src.map(|s| s.doc_id.clone())),
            SqlVal::from(src.map(|s| s.kind.clone())),
            src.map_or(SqlVal::Null, |s| SqlVal::from(s.rowid)),
            SqlVal::from(doc.facts.iter().any(|(k, v)| k == "kept" && v == "1")),
            SqlVal::from(src.map(source_version)),
        ],
    )?
    .first()
    .ok_or("search document insert returned no id")?;
    if let (true, Some(src)) = (legacy, src) {
        conn.execute_cached(
            "INSERT INTO legacy_fts(rowid, doc_id, kind, project, title, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            &[
                SqlVal::from(src.rowid),
                SqlVal::from(src.doc_id.as_str()),
                SqlVal::from(src.kind.as_str()),
                SqlVal::from(src.project.as_str()),
                SqlVal::from(src.title.as_str()),
                SqlVal::from(src.body.as_str()),
            ],
        )?;
    }
    write_facts(conn, doc, false)?;
    write_vector(conn, doc)
}

/// What a source row's searchable content is: its hash (over its id, title, body, and
/// kept flag), kind, and project.
fn source_version(src: &SearchSource) -> String {
    format!("{}\0{}\0{}", src.content_sha256, src.kind, src.project)
}

/// Writes one source document. A row rewritten in `vapor.db` is rewritten here too:
/// deleted and inserted again, which puts it last in BM25 ties exactly as it was in
/// `_vapor_search_fts`. Only a change that leaves the content alone (a new embedding,
/// a decision's status) updates the row in place and keeps its position.
fn upsert(conn: &SqliteConn, legacy: bool, src: &SearchSource, local: &str) -> Result<(), String> {
    let doc = project(src, local);
    // The row this source wrote before, any row holding the same document id, and a
    // row still holding this rowid for a document whose removal comes later in the log.
    let existing = conn.query_cached(
        "SELECT doc, source = ?1 AND doc = ?2 AND source_rowid = ?3 AND source_version IS ?4
         FROM docs WHERE source = ?1 OR doc = ?2 OR source_rowid = ?3",
        &[
            SqlVal::from(src.doc_id.as_str()),
            SqlVal::from(doc.doc.as_str()),
            SqlVal::from(src.rowid),
            SqlVal::from(source_version(src)),
        ],
    )?;
    if existing.len() == 1 && existing[0].get_i64(1) == 1 {
        conn.execute_cached(
            "UPDATE docs SET at_ms = ?2 WHERE doc = ?1",
            &[SqlVal::from(doc.doc.as_str()), SqlVal::from(doc.at_ms)],
        )?;
        write_facts(conn, &doc, true)?;
        return write_vector(conn, &doc);
    }
    for row in &existing {
        delete_doc(conn, legacy, &row.get_string(0))?;
    }
    insert(conn, legacy, &doc, Some(src))
}

fn remove(conn: &SqliteConn, legacy: bool, source: &str) -> Result<(), String> {
    if let Some(row) = conn
        .query(
            "SELECT doc FROM docs WHERE source = ?1",
            &[SqlVal::from(source)],
        )?
        .first()
    {
        delete_doc(conn, legacy, &row.get_string(0))?;
    }
    Ok(())
}

impl SearchIndex {
    /// Writes one document as the change log would, in its own transaction. `local` is
    /// this device's clock id, the origin of rows that name no other.
    pub fn index_source(&self, src: &SearchSource, local: &str) -> Result<(), SearchError> {
        let legacy = self.features.legacy;
        self.conn
            .with_tx(|conn| upsert(conn, legacy, src, local))
            .map_err(SearchError::from_index)
    }

    /// Writes documents that have no `vapor.db` source row, each replacing any row
    /// with its id, in one transaction.
    pub fn index_documents(&self, docs: &[Document]) -> Result<(), SearchError> {
        let legacy = self.features.legacy;
        self.conn
            .with_tx(|conn| {
                for doc in docs {
                    let held = conn.query_cached(
                        "SELECT 1 FROM docs WHERE doc = ?1",
                        &[SqlVal::from(doc.doc.as_str())],
                    )?;
                    if !held.is_empty() {
                        delete_doc(conn, legacy, &doc.doc)?;
                    }
                    insert(conn, legacy, doc, None)?;
                }
                Ok(())
            })
            .map_err(SearchError::from_index)
    }

    /// Removes a document by id.
    pub fn remove_document(&self, doc: &str) -> Result<(), SearchError> {
        let legacy = self.features.legacy;
        self.conn
            .with_tx(|conn| delete_doc(conn, legacy, doc))
            .map_err(SearchError::from_index)
    }

    fn state(&self) -> Result<Option<State>, SearchError> {
        let Some(store) = self.meta("store")? else {
            return Ok(None);
        };
        let log = self
            .meta("log")?
            .ok_or_else(|| SearchError::unusable("no log token"))?;
        let cursor = self
            .meta("cursor")?
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| SearchError::unusable("no cursor"))?;
        let seed_after = match self.meta("seed_after")?.as_deref() {
            Some("done") => None,
            Some(after) => Some(
                after
                    .parse()
                    .map_err(|_| SearchError::unusable("a bad seed mark"))?,
            ),
            None => return Err(SearchError::unusable("no seed mark")),
        };
        Ok(Some(State {
            store,
            log,
            cursor,
            seed_after,
        }))
    }

    fn begin(&self, store: &str, log: &str, head: u64) -> Result<(), SearchError> {
        self.conn
            .with_tx(|conn| {
                Self::set_meta(conn, "store", store)?;
                Self::set_meta(conn, "log", log)?;
                Self::set_meta(conn, "cursor", &head.to_string())?;
                Self::set_meta(conn, "seed_after", "0")
            })
            .map_err(SearchError::from_index)
    }

    /// What a search does before it reads: applies logged changes up to the head the
    /// log had when the search began, until time runs out, at most a few batches, and
    /// never seeds. `current` says whether it reached that head.
    pub(crate) fn catch_up(
        &mut self,
        store: &VaporStore,
        left: impl Fn() -> Duration,
    ) -> Result<SyncProgress, SearchError> {
        let head = store
            .search_log_bounds(Some(left()))
            .map_err(SearchError::Store)?
            .head;
        let steps = if left().is_zero() {
            0
        } else {
            crate::READ_STEPS
        };
        self.sync(store, Some(left()), steps, Some(head), false, &|| {
            left().is_zero()
        })
    }

    /// Reads up to `max_steps` batches from `store` and applies them, stopping early
    /// once the cursor reaches `until`. A store of another device, a log with another
    /// token (a `vapor.db` replaced or restored under the index, or a log made again),
    /// or a log that has lost entries after the cursor, found before any batch, starts
    /// the index again. With `seed` false the index is left as it is while it still
    /// needs seeding, and only logged changes are applied.
    pub(crate) fn sync(
        &mut self,
        store: &VaporStore,
        wait: Option<Duration>,
        max_steps: usize,
        until: Option<u64>,
        seed: bool,
        stop: &dyn Fn() -> bool,
    ) -> Result<SyncProgress, SearchError> {
        let bounds = store.search_log_bounds(wait).map_err(SearchError::Store)?;
        let device = store.device_id();
        let state = self.state()?;
        let usable = state.as_ref().is_some_and(|s| {
            s.store == device
                && s.log == bounds.token
                && s.cursor >= bounds.pruned_through
                && s.cursor <= bounds.head
        });
        if !usable {
            if state.is_some() {
                self.reset()?;
            }
            self.begin(&device, &bounds.token, bounds.head)?;
        }
        let legacy = self.features.legacy;
        let batch = self.batch;
        let mut steps = 0;
        loop {
            let state = self
                .state()?
                .ok_or_else(|| SearchError::unusable("lost its state"))?;
            let progress = |current| SyncProgress {
                cursor: state.cursor,
                seeding: state.seed_after.is_some(),
                current,
            };
            if state.seed_after.is_some() && !seed {
                return Ok(progress(false));
            }
            if state.seed_after.is_none() && until.is_some_and(|u| state.cursor >= u) {
                return Ok(progress(true));
            }
            if steps >= max_steps || (steps > 0 && stop()) {
                return Ok(progress(false));
            }
            steps += 1;
            if let Some(after) = state.seed_after {
                let page = store
                    .search_source_page(after, batch, wait)
                    .map_err(SearchError::Store)?;
                self.conn
                    .with_tx(|conn| {
                        for src in &page {
                            upsert(conn, legacy, src, &device)?;
                        }
                        let mark = page
                            .last()
                            .map_or_else(|| "done".to_owned(), |src| src.rowid.to_string());
                        Self::set_meta(conn, "seed_after", &mark)
                    })
                    .map_err(SearchError::from_index)?;
                continue;
            }
            let read = store
                .search_source_changes(state.cursor, batch, wait)
                .map_err(SearchError::Store)?;
            // Checked on every batch, in the snapshot the batch came from: the log may
            // have been trimmed past the cursor, or made again, since the last one.
            if read.bounds.token != state.log
                || state.cursor < read.bounds.pruned_through
                || state.cursor > read.bounds.head
            {
                self.reset()?;
                self.begin(&device, &read.bounds.token, read.bounds.head)?;
                continue;
            }
            let changes = read.changes;
            let Some(last) = changes.last().map(|c| c.seq) else {
                return Ok(progress(true));
            };
            self.conn
                .with_tx(|conn| {
                    for change in &changes {
                        match &change.row {
                            Some(src) => upsert(conn, legacy, src, &device)?,
                            None => remove(conn, legacy, &change.doc_id)?,
                        }
                    }
                    Self::set_meta(conn, "cursor", &last.to_string())
                })
                .map_err(SearchError::from_index)?;
        }
    }
}

/// The kinds `SearchQuery` may return.
pub(crate) fn query_kind(kind: &str) -> Option<DocKind> {
    DocKind::ALL.into_iter().find(|k| k.as_str() == kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_keep_code_words_and_their_parts() {
        assert_eq!(
            identifiers(
                "Fixed source_path in crates/vapord/src/relay.rs; see fuseTwoPass and vapor::search. Plain words stay out."
            ),
            "source_path crates/vapord/src/relay.rs fuseTwoPass vapor::search source path crates vapord src relay rs fuse two pass vapor search"
        );
        assert_eq!(identifiers("no code here at all"), "");
    }

    #[test]
    fn origin_host_comes_from_the_minting_clock() {
        let src = SearchSource {
            rowid: 1,
            doc_id: "forum_post:post-17650000410000000-00000000000000aa".into(),
            kind: "forum_post".into(),
            project: "vapor".into(),
            title: "t".into(),
            body: "b".into(),
            kept: false,
            model_id: "vapor-hash-256d-v1".into(),
            vec_int8: vec![],
            vec_bits: vec![],
            content_sha256: String::new(),
            author: Some("agent".into()),
            state: None,
            at_secs: 2,
            hlc: Some("17650000990000000-00000000000000bb".into()),
            host_id: None,
        };
        let doc = project(&src, "1111111111111111");
        assert_eq!(
            doc.doc,
            "post/post-17650000410000000-00000000000000aa@00000000000000aa"
        );
        assert_eq!((doc.kind.as_str(), doc.at_ms), ("post", 2000));
        let mut record = src.clone();
        record.doc_id = "task:t1".into();
        record.kind = "task".into();
        record.host_id = Some("laptop".into());
        assert_eq!(
            project(&record, "1111111111111111").doc,
            format!("record/t1@{}", normalize_device_hex16("laptop"))
        );
        // An id that names no device gets the fixed marker, not this device or the
        // last writer's.
        let mut synced = src;
        synced.doc_id = "forum_question:q-imported".into();
        assert!(
            project(&synced, "1111111111111111")
                .doc
                .ends_with(&format!("@{UNKNOWN_HOST}"))
        );
    }
}
