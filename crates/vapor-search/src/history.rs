// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The local, opt-in history of human prompts and scrubbed turn/chapter summaries.
//! Its own derived index keeps these documents apart.

mod digests;
pub use digests::{ChapterText, DigestCommit, DigestSource, DigestState, DigestText, DigestTurn};

use crate::{SearchError, SearchIndex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use vapor_proto::search::DataClass;
use vapor_store::sqlite_ffi::{SqlVal, SqliteConn};

const FILTER: &str = "d.kind IN ('chunk','turn') AND d.host=?1 AND (?2='' OR d.project=?2) AND d.at_ms>=?3 AND d.at_ms<?4";
pub const MAX_DOCS: usize = 64;
pub const MAX_TEXT: usize = 64 * 1024;
const PASSAGE_OVERLAP: usize = 110;
/// What older versions record as the origin of a row's columns.
const BASIS: &str = "vapor.db/_vapor_vec_index ident.v1";
pub fn path(vapor_db: &Path) -> PathBuf {
    vapor_db
        .with_file_name("prompt-history")
        .join(crate::FILE_NAME)
}
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
        .take(16)
        .map(str::to_owned)
        .collect()
}
fn quoted(token: &str) -> String {
    format!("\"{}\"", token.replace('"', "\"\""))
}
fn invalid(msg: &str) -> SearchError {
    SearchError::Invalid(msg.into())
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
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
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

#[derive(Clone, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Upsert {
        exchange_id: String,
        started_at_secs: u64,
        text: String,
        kind: Kind,
    },
    Suppress {
        exchange_id: String,
    },
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub session_id: String,
    pub project: Option<String>,
    pub changes: Vec<Change>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    #[serde(default)]
    pub q: String,
    pub project: Option<String>,
    pub after: Option<u64>,
    pub before: Option<u64>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    /// Older clients ask for search by meaning, which is gone. Ignored.
    #[serde(default)]
    pub hybrid: bool,
}
impl Query {
    pub fn validate(&self) -> Result<(), SearchError> {
        let limit = self.limit.unwrap_or(25);
        if !(1..=50).contains(&limit)
            || self.q.len() > 512
            || self.project.as_deref().is_some_and(|p| !valid_project(p))
            || self.after.zip(self.before).is_some_and(|(a, b)| a >= b)
            || self
                .after
                .into_iter()
                .chain(self.before)
                .any(|n| n > 253402300799)
        {
            return Err(invalid("Invalid history query"));
        }
        Ok(())
    }
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub kind: Kind,
    pub session_id: String,
    pub project: Option<String>,
    pub started_at_secs: u64,
    pub excerpt: String,
}
#[derive(Default, Serialize)]
pub struct Page {
    pub items: Vec<Item>,
    pub next_cursor: Option<String>,
    pub projects: Vec<String>,
}

pub fn scrub(text: &str) -> String {
    let (text, _) = vapor_store::scrub_text_secrets(text);
    vapor_telemetry::scrub::scrub_search_text(&text)
}

impl SearchIndex {
    /// Open only a dedicated, identified history index. A foreign or corrupt
    /// database stays in place. Only an explicit import may create the file.
    pub fn open_history(path: &Path, create_new: bool) -> Result<Self, SearchError> {
        const APP_ID: u32 = 0x56504831;
        if path.file_name().and_then(|x| x.to_str()) != Some(crate::FILE_NAME)
            || path
                .parent()
                .and_then(Path::file_name)
                .and_then(|x| x.to_str())
                != Some("prompt-history")
        {
            return Err(invalid("Unexpected prompt history location"));
        }
        let parent = path.parent().expect("validated above");
        let io =
            |_: std::io::Error| SearchError::Index("Cannot open private prompt history".into());
        if create_new && !parent.exists() {
            match vapor_os::private_file::create_dir(parent, false) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(e)),
            }
        }
        let dir = std::fs::symlink_metadata(parent).map_err(io)?;
        if !dir.is_dir() {
            return Err(invalid("Unsafe prompt history directory"));
        }
        if vapor_os::private_file::is_private(&dir) != Some(true) {
            return Err(invalid("Prompt history directory must be owner-only"));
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
                return Err(invalid("Unrecognized prompt history sidecar"));
            }
            let staged = tempfile::NamedTempFile::new_in(parent).map_err(io)?;
            {
                let conn = vapor_store::sqlite_ffi::SqliteConn::open_file(staged.path())
                    .map_err(SearchError::from_index)?;
                conn.exec_batch(&format!(
                    "PRAGMA journal_mode=DELETE; PRAGMA application_id={APP_ID};"
                ))
                .map_err(SearchError::from_index)?;
                let features = crate::create(&conn)?;
                if !features.lexical || !features.trigram {
                    return Err(SearchError::Index(
                        "Prompt history needs SQLite FTS5".into(),
                    ));
                }
                conn.exec_batch(
                    "INSERT INTO fts(fts,rank) VALUES('secure-delete',1);
                                 INSERT INTO idfts(idfts,rank) VALUES('secure-delete',1);",
                )
                .map_err(SearchError::from_index)?;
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
            return Err(invalid("Unrecognized prompt history file"));
        }
        let conn = vapor_store::sqlite_ffi::SqliteConn::open_file(path)
            .map_err(SearchError::from_index)?;
        conn.exec_batch("PRAGMA secure_delete=ON;")
            .map_err(SearchError::from_index)?;
        crate::create(&conn)?;
        digests::discard_checkpoints(&conn).map_err(SearchError::from_index)?;
        Ok(Self { conn })
    }
    /// Rises with every change to what is stored. It is 0 while nothing was ever written.
    pub fn history_revision(&self) -> Result<u64, SearchError> {
        self.conn
            .query(
                "SELECT CAST(value AS INTEGER) FROM meta WHERE key='prompt_history_revision'",
                &[],
            )
            .map(|rows| rows.first().map(|r| r.get_u64(0)).unwrap_or_default())
            .map_err(SearchError::from_index)
    }

    /// One bounded receipt page. Supply pre-authorized and broker-checked text.
    /// Scrubbing, validation and replacements precede the one atomic commit.
    pub fn history_apply(&self, host: &str, batch: Batch) -> Result<usize, SearchError> {
        self.history_batch(host, batch, true)
    }

    /// Count the exact changes this batch would make, including exclusions and replays.
    pub fn history_plan(&self, host: &str, batch: Batch) -> Result<usize, SearchError> {
        self.history_batch(host, batch, false)
    }

    fn history_batch(&self, host: &str, batch: Batch, persist: bool) -> Result<usize, SearchError> {
        if !valid_session(&batch.session_id)
            || batch.changes.len() > MAX_DOCS
            || batch.project.as_deref().is_some_and(|p| !valid_project(p))
        {
            return Err(invalid("Invalid history source or batch size"));
        }
        // A batch describes one source snapshot. Contradictory actions for a
        // single item would make the preview depend on their wire order.
        let mut seen = std::collections::HashMap::<&str, u8>::new();
        for change in &batch.changes {
            let (id, mask) = match change {
                Change::Suppress { exchange_id } => (exchange_id, 7),
                Change::Upsert {
                    exchange_id, kind, ..
                } => (
                    exchange_id,
                    match kind {
                        Kind::Prompt => 1,
                        Kind::TurnSummary => 2,
                        Kind::ChapterSummary => 4,
                    },
                ),
            };
            let old = seen.entry(id).or_default();
            if *old & mask != 0 {
                return Err(invalid("Conflicting history changes"));
            }
            *old |= mask;
        }
        let project = batch.project.unwrap_or_default();
        self.conn
            .with_tx(|conn| {
                let excluded = format!("forgotten:{}", batch.session_id);
                if !conn
                    .query_cached("SELECT 1 FROM meta WHERE key=?1", &[excluded.into()])?
                    .is_empty()
                {
                    return Ok(0);
                }
                // Once verified generation starts, historical batch replays may
                // still admit human prompts; only the digest CAS may publish derived text.
                let managed = !conn
                    .query_cached(
                        "SELECT 1 FROM meta WHERE key=?1",
                        &[format!("digest_managed:{host}/{}", batch.session_id).into()],
                    )?
                    .is_empty();
                let mut changed = 0;
                for change in batch.changes {
                    if managed
                        && matches!(
                            &change,
                            Change::Upsert {
                                kind: Kind::TurnSummary | Kind::ChapterSummary,
                                ..
                            }
                        )
                    {
                        continue;
                    }
                    changed +=
                        apply_change(conn, host, &batch.session_id, &project, change, "", persist)?;
                }
                if persist && changed > 0 {
                    bump(conn)?;
                }
                Ok(changed)
            })
            .map_err(SearchError::from_index)
    }

    pub fn history_forget(&self, host: &str, session: &str) -> Result<usize, SearchError> {
        if !valid_session(session) {
            return Err(invalid("Invalid history session"));
        }
        self.conn
            .with_tx(|conn| {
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
            .map_err(SearchError::from_index)
    }

    pub fn history_page(&self, host: &str, q: &Query) -> Result<Page, SearchError> {
        self.conn
            .exec_batch("BEGIN")
            .map_err(SearchError::from_index)?;
        let result = self.history_snapshot(host, q);
        self.conn
            .exec_batch("ROLLBACK")
            .map_err(SearchError::from_index)?;
        result
    }

    fn history_snapshot(&self, host: &str, q: &Query) -> Result<Page, SearchError> {
        let limit = q.limit.unwrap_or(25);
        q.validate()?;
        let project = q.project.clone().unwrap_or_default();
        let since = q.after.unwrap_or(0) * 1000;
        let until = q.before.unwrap_or(253402300799) * 1000;
        let mut params = vec![
            SqlVal::from(host),
            project.into(),
            since.into(),
            until.into(),
        ];
        let revision = self.history_revision()?;
        let context =
            serde_json::to_vec(&(host, revision, &q.q, &q.project, q.after, q.before, limit))
                .expect("primitive cursor fields");
        let fingerprint = format!("{:x}", Sha256::digest(context));
        let offset = match &q.cursor {
            None => 0,
            Some(cursor) => cursor
                .split_once('.')
                .filter(|(bound, _)| *bound == fingerprint)
                .and_then(|(_, n)| n.parse::<usize>().ok())
                .filter(|n| *n < 1_000_000)
                .ok_or_else(|| invalid("History cursor changed or expired"))?,
        };
        let projects = self
            .conn
            .query(
                "SELECT DISTINCT project FROM docs WHERE host=?1 AND project!='' ORDER BY project",
                &[host.into()],
            )
            .map_err(SearchError::from_index)?
            .iter()
            .map(|r| r.get_string(0))
            .collect();
        let mut page = Page {
            projects,
            ..Page::default()
        };
        params.extend([((limit + 1) as i64).into(), (offset as i64).into()]);
        let filter = FILTER;
        let sql = if q.q.trim().is_empty() {
            format!("SELECT d.doc,d.parent,d.project,d.at_ms,d.text,NULL FROM docs d
                WHERE d.doc=d.source_kind AND {filter} ORDER BY d.at_ms DESC,d.doc LIMIT ?5 OFFSET ?6")
        } else {
            let terms = history_terms(&self.conn, &q.q).map_err(SearchError::from_index)?;
            let expression = terms
                .iter()
                .map(|word| format!("{}*", quoted(word)))
                .collect::<Vec<_>>()
                .join(" OR ");
            if expression.is_empty() {
                return Ok(page);
            }
            params.push(expression.into());
            // One result per source document, using its best-scoring passage. Keep
            // the winning passage to center the excerpt on matches deep in a prompt.
            let ranked = format!(
                "WITH hits AS MATERIALIZED (
                SELECT d.source_kind AS root,d.doc,d.id,bm25(fts,0,1,0) AS score
                FROM fts JOIN docs d ON d.id=fts.rowid WHERE fts MATCH ?7 AND {filter}
            ), ranked AS (
                SELECT *,row_number() OVER(PARTITION BY root ORDER BY score,doc) AS n FROM hits
            ) SELECT h.root,h.id,-h.score AS score,d.at_ms
              FROM ranked h JOIN docs d ON d.id=h.id WHERE h.n=1"
            );
            // Compute FTS offsets only for the returned page and its lookahead.
            format!(
                "WITH page AS MATERIALIZED (
                    {ranked} ORDER BY score DESC,at_ms DESC,root LIMIT ?5 OFFSET ?6
                 ) SELECT p.root,d.parent,d.project,d.at_ms,d.text,
                    (SELECT highlight(fts,1,' ','') FROM fts WHERE rowid=d.id AND fts MATCH ?7)
                 FROM page p JOIN docs d ON d.id=p.id ORDER BY p.score DESC,p.at_ms DESC,p.root"
            )
        };
        let rows = self
            .conn
            .query(&sql, &params)
            .map_err(SearchError::from_index)?;
        if rows.len() > limit {
            page.next_cursor = Some(format!("{fingerprint}.{}", offset + limit));
        }
        for row in rows.iter().take(limit) {
            let id = row.get_string(0);

            let kind = match id.split('/').next() {
                Some("prompt") => Kind::Prompt,
                Some("turn_summary") => Kind::TurnSummary,
                Some("chapter_summary") => Kind::ChapterSummary,
                _ => continue,
            };
            let project = row.get_string(2);
            page.items.push(Item {
                id,
                kind,
                session_id: row.get_string(1),
                project: (!project.is_empty()).then_some(project),
                started_at_secs: row.get_u64(3) / 1000,
                excerpt: excerpt(&row.get_string(4), row.get_opt_string(5).as_deref()),
            });
        }
        Ok(page)
    }
}

fn apply_change(
    conn: &vapor_store::sqlite_ffi::SqliteConn,
    host: &str,
    session: &str,
    project: &str,
    change: Change,
    title: &str,
    persist: bool,
) -> Result<usize, String> {
    let exchange = match &change {
        Change::Upsert { exchange_id, .. } | Change::Suppress { exchange_id } => exchange_id,
    };
    if !valid_exchange(exchange) {
        return Err("Invalid history exchange".into());
    }
    let exclusion = format!("excluded:{host}/{session}/{exchange}");
    let withheld = !conn
        .query_cached(
            "SELECT 1 FROM meta WHERE key=?1",
            &[exclusion.as_str().into()],
        )?
        .is_empty();
    match change {
        Change::Suppress { exchange_id } => {
            let mut removed = 0;
            for kind in [Kind::Prompt, Kind::TurnSummary, Kind::ChapterSummary] {
                let doc = key(kind, session, &exchange_id, host);
                let present = if persist {
                    remove_item(conn, &doc)?
                } else {
                    !conn
                        .query_cached("SELECT 1 FROM docs WHERE doc=?1", &[doc.as_str().into()])?
                        .is_empty()
                };
                removed += usize::from(present);
            }
            removed += digests::withdraw(conn, host, session, &exchange_id, persist)?;
            if !withheld && persist {
                conn.execute_cached(
                    "INSERT INTO meta(key,value) VALUES(?1,'1')",
                    &[exclusion.into()],
                )?;
            }
            // A first exclusion changes the durable admission decision even when
            // history had no text yet. A later stale receipt may still be in flight.
            Ok(removed.max(usize::from(!withheld)))
        }
        Change::Upsert {
            exchange_id,
            started_at_secs,
            text,
            kind,
        } => {
            if withheld {
                return Ok(0);
            }
            if text.len() > MAX_TEXT || started_at_secs > 253402300799 {
                return Err("Invalid history text or timestamp".into());
            }
            let text = scrub(&text);
            if text.trim().is_empty() {
                return Err("Empty history document".into());
            }
            let doc = key(kind, session, &exchange_id, host);
            let at_ms = started_at_secs * 1000;
            let title = scrub(title);
            let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
            let existing = conn.query_cached(
                "SELECT 1 FROM docs WHERE doc=?1 AND project=?2 AND at_ms=?3 AND source_version=?4 AND title=?5",
                &[
                    doc.as_str().into(),
                    project.into(),
                    at_ms.into(),
                    digest.as_str().into(),
                    title.as_str().into(),
                ],
            )?;
            if !existing.is_empty() {
                return Ok(0);
            }
            if !persist {
                return Ok(1);
            }
            remove_item(conn, &doc)?;
            let (form, class) = if kind == Kind::Prompt {
                ("chunk", DataClass::Content)
            } else {
                ("turn", DataClass::Derived)
            };
            for (ordinal, passage) in passages(&text).into_iter().enumerate() {
                let passage_id = if ordinal == 0 {
                    doc.clone()
                } else {
                    format!("{doc}/{ordinal}")
                };
                insert(
                    conn,
                    &Document {
                        doc: &passage_id,
                        kind: form,
                        session,
                        host,
                        class,
                        project,
                        at_ms,
                        title: if ordinal == 0 { &title } else { "" },
                        text: &passage,
                        root: &doc,
                        version: &digest,
                    },
                )?;
            }
            Ok(1)
        }
    }
}
/// One passage of a history document.
struct Document<'a> {
    doc: &'a str,
    kind: &'a str,
    session: &'a str,
    host: &'a str,
    class: DataClass,
    project: &'a str,
    at_ms: u64,
    title: &'a str,
    text: &'a str,
    /// The document the passage belongs to.
    root: &'a str,
    /// The digest of that document's whole text.
    version: &'a str,
}

/// Inserts a passage which no row holds, with its FTS rows.
fn insert(conn: &SqliteConn, doc: &Document) -> Result<(), String> {
    conn.execute_cached(
        "INSERT INTO docs(doc, kind, parent, host, class, project, at_ms, title, text, ident,
                basis, content, source_kind, source_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '', ?10, ?11, ?12, ?13)",
        &[
            doc.doc.into(),
            doc.kind.into(),
            doc.session.into(),
            doc.host.into(),
            doc.class.as_str().into(),
            doc.project.into(),
            doc.at_ms.into(),
            doc.title.into(),
            doc.text.into(),
            BASIS.into(),
            SqlVal::from(doc.class == DataClass::Content && doc.kind == "chunk"),
            doc.root.into(),
            doc.version.into(),
        ],
    )?;
    Ok(())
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

fn remove_item(conn: &SqliteConn, root: &str) -> Result<bool, String> {
    let rows = conn.query_cached("SELECT doc FROM docs WHERE source_kind=?1", &[root.into()])?;
    for row in &rows {
        delete_doc(conn, &row.get_string(0))?;
    }
    Ok(!rows.is_empty())
}

/// Match the on-device retrieval evaluation: 640 Unicode scalars with 110 scalars
/// shared across boundaries. Every character is covered, including a short tail.
fn passages(text: &str) -> Vec<String> {
    const WIDTH: usize = 640;
    const STRIDE: usize = WIDTH - PASSAGE_OVERLAP;
    let chars: Vec<_> = text.chars().collect();
    let mut result = Vec::new();
    for start in (0..chars.len()).step_by(STRIDE) {
        let end = (start + WIDTH).min(chars.len());
        result.push(chars[start..end].iter().collect());
        if end == chars.len() {
            break;
        }
    }
    result
}

fn bump(conn: &vapor_store::sqlite_ffi::SqliteConn) -> Result<(), String> {
    conn.execute("INSERT INTO meta VALUES ('prompt_history_revision','1') ON CONFLICT(key) DO UPDATE SET value=CAST(value AS INTEGER)+1",&[])?;
    Ok(())
}
/// FTS tokenization still handles case and accent folding. For at most four
/// misspelled words, ask the host's live term dictionary which one-edit neighbors
/// actually exist. Exact and prefix matches take precedence over spelling expansion.
fn history_terms(conn: &SqliteConn, query: &str) -> Result<Vec<String>, String> {
    let original = words(query);
    conn.exec_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS temp.history_terms USING fts5vocab(main,fts,row)",
    )?;
    let mut terms = original.clone();
    for word in original.iter().take(4) {
        let word = word.to_lowercase();
        let chars: Vec<_> = word.chars().collect();
        if !(4..=24).contains(&chars.len()) || !chars.iter().all(|c| c.is_alphabetic()) {
            continue;
        }
        let prefix = format!("{word}*");
        if !conn
            .query_cached(
                "SELECT 1 FROM temp.history_terms WHERE term GLOB ?1 LIMIT 1",
                &[prefix.into()],
            )?
            .is_empty()
        {
            continue;
        }
        let mut edits = std::collections::BTreeSet::new();
        for i in 0..=chars.len() {
            let mut edited = chars.clone();
            if i < chars.len() {
                edited.remove(i);
                edits.insert(edited.iter().collect::<String>());
                if i + 1 < chars.len() {
                    let mut swapped = chars.clone();
                    swapped.swap(i, i + 1);
                    edits.insert(swapped.iter().collect());
                }
            }
            for letter in 'a'..='z' {
                let mut insertion = chars.clone();
                insertion.insert(i, letter);
                edits.insert(insertion.iter().collect());
                if i < chars.len() && chars[i] != letter {
                    let mut replacement = chars.clone();
                    replacement[i] = letter;
                    edits.insert(replacement.iter().collect());
                }
            }
        }
        let encoded = serde_json::to_string(&edits).expect("strings serialize");
        let rows = conn.query_cached(
            "SELECT term FROM temp.history_terms
            WHERE term IN (SELECT value FROM json_each(?1)) ORDER BY doc DESC,term LIMIT 8",
            &[encoded.into()],
        )?;
        terms.extend(rows.iter().map(|r| r.get_string(0)));
    }
    Ok(terms)
}

fn excerpt(text: &str, marked: Option<&str>) -> String {
    // FTS inserts a space immediately before each matched token. A token cannot
    // start with a space, so the first difference is the match, even after
    // diacritic folding or inside a path. Only the original text is displayed.
    let pos = marked
        .and_then(|marked| text.chars().zip(marked.chars()).position(|(a, b)| a != b))
        .unwrap_or(0);
    let start = pos.saturating_sub(64);
    let fragment: String = text.chars().skip(start).take(220).collect();
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        fragment,
        if text.chars().count() > start + 220 {
            "…"
        } else {
            ""
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "claude:000000000000000000000001";
    fn batch(n: u32, text: &str) -> Batch {
        Batch {
            session_id: SESSION.into(),
            project: Some("fixture".into()),
            changes: vec![Change::Upsert {
                exchange_id: format!("e_{n:024x}"),
                started_at_secs: n.into(),
                text: text.into(),
                kind: Kind::Prompt,
            }],
        }
    }
    #[test]
    fn history_filters_and_forgets_without_storing_raw_paths_urls_or_credentials() {
        let db = SearchIndex::open_in_memory().unwrap();
        let text = format!(
            "{} needle /Users/dev/secrets https://example.test/a?private=yes#fragment Bearer abcdefghijklmnop",
            "earlier words ".repeat(32)
        );
        assert_eq!(db.history_apply("host", batch(1, &text)).unwrap(), 1);
        assert_eq!(db.history_apply("host", batch(1, &text)).unwrap(), 0);
        assert_eq!(db.history_plan("host", batch(1, &text)).unwrap(), 0);
        assert_eq!(
            db.history_apply("host", batch(2, "another entry")).unwrap(),
            1
        );
        let first = db
            .history_page(
                "host",
                &Query {
                    limit: Some(1),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(first.items[0].started_at_secs, 2);
        let cursor = first.next_cursor.unwrap();
        let next = db
            .history_page(
                "host",
                &Query {
                    limit: Some(1),
                    cursor: Some(cursor.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(next.items[0].started_at_secs, 1);
        assert!(
            db.history_page(
                "host",
                &Query {
                    q: "different".into(),
                    cursor: Some(cursor.clone()),
                    ..Default::default()
                },
            )
            .is_err()
        );
        let page = db
            .history_page(
                "host",
                &Query {
                    q: "needle".into(),
                    after: Some(1),
                    before: Some(2),
                    project: Some("fixture".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert!(page.items[0].excerpt.contains("needle") && page.items[0].excerpt.starts_with('…'));
        assert_eq!(page.projects, vec!["fixture"]);
        let text = db
            .conn
            .query("SELECT text FROM docs WHERE at_ms=1000", &[])
            .unwrap()[0]
            .get_string(0);
        for excluded in [
            "Users/dev",
            "private=yes",
            "example.test",
            "abcdefghijklmnop",
        ] {
            assert!(!text.contains(excluded))
        }
        assert_eq!(db.history_forget("host", SESSION).unwrap(), 2);
        assert_eq!(db.history_apply("host", batch(1, &text)).unwrap(), 0);
        assert_eq!(db.history_plan("host", batch(1, &text)).unwrap(), 0);
        assert!(
            db.history_page("host", &Query::default())
                .unwrap()
                .items
                .is_empty()
        );
        assert!(
            db.history_page(
                "host",
                &Query {
                    limit: Some(1),
                    cursor: Some(cursor),
                    ..Default::default()
                },
            )
            .is_err()
        );
    }
    #[test]
    fn verified_suppression_survives_a_stale_batch_and_can_precede_the_first_upsert() {
        let db = SearchIndex::open_in_memory().unwrap();
        let suppress = |n: u32| Batch {
            session_id: SESSION.into(),
            project: None,
            changes: vec![Change::Suppress {
                exchange_id: format!("e_{n:024x}"),
            }],
        };
        db.history_apply("host", batch(1, "old human text"))
            .unwrap();
        assert_eq!(db.history_apply("host", suppress(1)).unwrap(), 1);
        db.history_apply("host", suppress(2)).unwrap();
        for n in [1, 2] {
            for kind in [Kind::Prompt, Kind::TurnSummary, Kind::ChapterSummary] {
                let late = || Batch {
                    session_id: SESSION.into(),
                    project: None,
                    changes: vec![Change::Upsert {
                        kind,
                        exchange_id: format!("e_{n:024x}"),
                        started_at_secs: 3,
                        text: "previously read".into(),
                    }],
                };
                assert_eq!(db.history_plan("host", late()).unwrap(), 0);
                assert_eq!(db.history_apply("host", late()).unwrap(), 0);
            }
        }
        assert!(
            db.history_page("host", &Query::default())
                .unwrap()
                .items
                .is_empty()
        );
        assert_eq!(
            db.history_apply("host", batch(3, "eligible unrelated turn"))
                .unwrap(),
            1
        );
    }

    #[test]
    fn deeper_matches_return_one_source_with_the_winning_passage() {
        let db = SearchIndex::open_in_memory().unwrap();
        let payload = format!(
            "{}{} unique_tail_signal after the overlap",
            "αβ🙂 ".repeat(257),
            " filler memory".repeat(93)
        );
        assert!(passages(&payload).len() > 3);
        db.history_apply("host", batch(1, &payload)).unwrap();
        let page = db
            .history_page(
                "host",
                &Query {
                    q: "unique_tail_signal".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert!(page.items[0].excerpt.contains("unique_tail_signal"));
        assert!(page.next_cursor.is_none());
        let repeated = db
            .history_page(
                "host",
                &Query {
                    q: "filler".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(repeated.items.len(), 1);
        assert_eq!(repeated.items[0].id, page.items[0].id);
        db.history_apply("host", batch(1, "replacement")).unwrap();
        assert!(
            db.history_page(
                "host",
                &Query {
                    q: "unique_tail_signal".into(),
                    ..Default::default()
                }
            )
            .unwrap()
            .items
            .is_empty()
        );
        assert_eq!(db.history_forget("host", SESSION).unwrap(), 1);
        assert!(
            db.conn
                .query("SELECT id FROM docs", &[])
                .unwrap()
                .is_empty()
        );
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
