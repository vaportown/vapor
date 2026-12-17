// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local Links records. The host authenticates the writer and supplies the
//! narrowest authorized scope. The shared search index, event log and outbox
//! never receive these documents, addresses or their derived search text.

use super::{
    VaporStore,
    sqlite_ffi::{SqlRow, SqlVal, SqliteConn},
};
use serde::{Deserialize, Serialize};
use vapor_library::{
    SavedAddress,
    capture::{Decision, Selection, eligible},
    chunks,
};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub host: String,
    pub kind: String,
    pub id: String,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Save {
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub markdown: String,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Edit {
    pub title: Option<String>,
    pub markdown: Option<String>,
    pub summary: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: String,
    pub revision: u64,
    pub url: String,
    pub title: String,
    pub format: String,
    pub summary: String,
    pub markdown: String,
    pub kept: bool,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_for: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_revision: Option<u64>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filter {
    pub q: String,
    pub format: Option<String>,
    pub kept: Option<bool>,
    pub limit: usize,
    pub offset: usize,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            q: String::new(),
            format: None,
            kept: None,
            limit: 25,
            offset: 0,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hit {
    /// Lists and searches omit the full Markdown. Open by ID for the document.
    pub item: Item,
    pub page: Option<u32>,
    pub headings: Vec<String>,
    pub excerpt: String,
}

// Use the same local database as Field, with no replication or global search triggers.
// Only kept items participate in uniqueness. Even a matching proposed address gets
// its own random ID and cannot change another item's fields or timestamps.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS reading_policy(
    host TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL,
    epoch INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS reading_items(
    id TEXT PRIMARY KEY DEFAULT (lower(hex(randomblob(16)))),
    host TEXT NOT NULL, kind TEXT NOT NULL, owner TEXT NOT NULL,
    address_key TEXT NOT NULL, url TEXT NOT NULL,
    title TEXT NOT NULL, format TEXT NOT NULL, summary TEXT NOT NULL,
    folded TEXT NOT NULL, agent TEXT, revision INTEGER NOT NULL DEFAULT 1,
    created INTEGER NOT NULL, updated INTEGER NOT NULL,
    proposal_for TEXT, proposal_revision INTEGER, markdown TEXT NOT NULL,
    CHECK ((proposal_for IS NULL AND proposal_revision IS NULL) OR
           (proposal_for IS NOT NULL AND proposal_revision IS NOT NULL AND agent IS NOT NULL))
);
CREATE UNIQUE INDEX IF NOT EXISTS reading_kept
    ON reading_items(host,kind,owner,address_key) WHERE agent IS NULL;
CREATE INDEX IF NOT EXISTS reading_recent ON reading_items(host,kind,owner,updated DESC,id);
CREATE TABLE IF NOT EXISTS reading_chunks(
    item TEXT NOT NULL, ordinal INTEGER NOT NULL, page INTEGER,
    headings TEXT NOT NULL, folded TEXT NOT NULL, body TEXT NOT NULL, prefix INTEGER NOT NULL,
    PRIMARY KEY(item,ordinal)
) WITHOUT ROWID;
";

fn bounded_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && s.trim() == s && !s.chars().any(char::is_control)
}

impl Scope {
    pub fn valid(&self) -> bool {
        bounded_id(&self.host)
            && bounded_id(&self.id)
            && matches!(self.kind.as_str(), "session" | "mission" | "note")
    }

    fn args(&self) -> Result<[SqlVal; 3], String> {
        if !self.valid() {
            return Err("invalid".into());
        }
        Ok([
            self.host.as_str().into(),
            self.kind.as_str().into(),
            self.id.as_str().into(),
        ])
    }
}

fn safe_error(reason: String) -> String {
    match reason.as_str() {
        "invalid" | "unavailable" | "conflict" | "forbidden" | "limit" | "changed" => reason,
        _ => "storage".into(),
    }
}

/// A disabled host retains its revision so a panel opened before a later
/// opt-out cannot silently turn saving back on.
#[derive(Clone, Copy, Default)]
pub struct ReadingPolicy {
    /// Older clients authorized replies only. A separate value in the same
    /// transaction records an explicit upgrade. An older binary fails closed.
    pub writing: bool,
    pub enabled: bool,
    pub revision: u64,
}

impl ReadingPolicy {
    fn active_epoch(self) -> Option<u64> {
        self.enabled.then_some(self.revision)
    }
}

fn policy(db: &SqliteConn, host: &str) -> Result<ReadingPolicy, String> {
    if !bounded_id(host) {
        return Err("invalid".into());
    }
    Ok(db
        .query(
            "SELECT enabled,epoch FROM reading_policy WHERE host=?1",
            &[host.into()],
        )?
        .first()
        .map(|r| ReadingPolicy {
            enabled: matches!(r.get_i64(0), 1 | 2),
            writing: r.get_i64(0) == 2,
            revision: r.get_u64(1),
        })
        .unwrap_or_default())
}

fn validate_filter(filter: &Filter) -> Result<(), String> {
    if filter.q.len() > 512
        || filter.q.chars().any(char::is_control)
        || filter
            .format
            .as_deref()
            .is_some_and(|v| !matches!(v, "pdf" | "article"))
        || !(1..=100).contains(&filter.limit)
        || filter.offset > i64::MAX as usize
    {
        return Err("invalid".into());
    }
    Ok(())
}

fn hit(row: &SqlRow) -> Result<Hit, String> {
    Ok(Hit {
        item: item(row),
        page: u32::try_from(row.get_u64(12)).ok().filter(|v| *v > 0),
        headings: match row.get_opt_string(13) {
            Some(s) => serde_json::from_str(&s).map_err(|_| "storage")?,
            None => vec![],
        },
        excerpt: row.get_string(14),
    })
}

fn item(r: &SqlRow) -> Item {
    Item {
        id: r.get_string(0),
        revision: r.get_u64(1),
        url: r.get_string(2),
        title: r.get_string(3),
        format: r.get_string(4),
        summary: r.get_string(5),
        markdown: r.get_string(6),
        kept: r.get_i64(7) != 0,
        created_at: r.get_u64(8),
        updated_at: r.get_u64(9),
        proposal_for: r.get_opt_string(10),
        proposal_revision: r.0[11].as_i64().map(|v| v as u64),
    }
}

fn read(
    db: &SqliteConn,
    scope: &Scope,
    id: &str,
) -> Result<Option<(Item, Option<String>)>, String> {
    let [h, k, s] = scope.args()?;
    if id.len() != 32 || !id.bytes().all(|v| v.is_ascii_hexdigit()) {
        return Err("invalid".into());
    }
    let rows = db.query(
        "SELECT id,revision,url,title,format,summary,markdown,agent IS NULL,created,updated,
         proposal_for,proposal_revision,agent
         FROM reading_items WHERE host=?1 AND kind=?2 AND owner=?3 AND id=?4",
        &[h, k, s, id.into()],
    )?;
    Ok(rows.first().map(|r| (item(r), r.get_opt_string(12))))
}

fn current(
    db: &SqliteConn,
    scope: &Scope,
    id: &str,
    revision: u64,
) -> Result<(Item, Option<String>), String> {
    let (item, agent) = read(db, scope, id)?.ok_or("unavailable")?;
    if item.revision != revision {
        return Err("conflict".into());
    }
    Ok((item, agent))
}

fn folded(url: &str, title: &str, summary: &str) -> String {
    format!("{url}\n{title}\n{summary}").to_lowercase()
}

fn validate(
    title: &str,
    format: &str,
    summary: &str,
    markdown: &str,
    now: u64,
) -> Result<(), String> {
    if title.len() > 512
        || summary.len() > 2048
        || markdown.len() > 1024 * 1024
        || markdown.bytes().filter(|&c| c == 12).count() >= 1024
    {
        return Err("limit".into());
    }
    let control = |c: char| c.is_control() && !matches!(c, '\n' | '\t' | '\r');
    if !matches!(format, "article" | "pdf")
        || title.trim().is_empty()
        || title.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        || now > i64::MAX as u64
        || summary.chars().any(control)
        || markdown
            .chars()
            .any(|c| control(c) && !(format == "pdf" && c == '\u{c}'))
    {
        return Err("invalid".into());
    }
    Ok(())
}

// spec[impl library.search.chunks-structured] spec[impl library.search.heading-path]
fn index(db: &SqliteConn, value: &Item) -> Result<(), String> {
    let mut ordinal = 0_u64;
    let mut bytes = 0;
    for (index, page) in value.markdown.split('\u{c}').enumerate() {
        let number = (value.format == "pdf").then_some(index as u32 + 1);
        for chunk in chunks::page(&value.title, number, page)? {
            let headings = serde_json::to_string(&chunk.headings).map_err(|_| "invalid")?;
            let text = chunk.index_text().to_lowercase();
            bytes += text.len() + headings.len();
            if ordinal >= 4096 || bytes > 8 * 1024 * 1024 || headings.len() > 4096 {
                return Err("limit".into());
            }
            let prefix = text
                .chars()
                .count()
                .saturating_sub(chunk.body.to_lowercase().chars().count());
            db.execute_cached(
                "INSERT INTO reading_chunks(item,ordinal,page,headings,folded,body,prefix)
                VALUES(?1,?2,?3,?4,?5,?6,?7)",
                &[
                    value.id.as_str().into(),
                    ordinal.into(),
                    number.map_or(SqlVal::Null, |n| u64::from(n).into()),
                    headings.into(),
                    text.into(),
                    chunk.body.into(),
                    (prefix as u64).into(),
                ],
            )?;
            ordinal += 1;
        }
    }
    Ok(())
}

// spec[impl library.item.unkept-agent-save] spec[impl library.reader.markdown]
fn save(
    db: &SqliteConn,
    scope: &Scope,
    address: &SavedAddress,
    input: &Save,
    agent: Option<&str>,
    now: u64,
) -> Result<Item, String> {
    let [h, k, s] = scope.args()?;
    if agent.is_some_and(|s| !bounded_id(s)) {
        return Err("invalid".into());
    }
    let url = address.canonical_url();
    let title = if input.title.is_empty() {
        url.host_str().ok_or("invalid")?
    } else {
        &input.title
    };
    let format = if !input.format.is_empty() {
        input.format.as_str()
    } else if url.path().to_ascii_lowercase().ends_with(".pdf") {
        "pdf"
    } else {
        "article"
    };
    validate(title, format, &input.summary, &input.markdown, now)?;
    if agent.is_none() {
        let [host, kind, owner] = scope.args()?;
        let kept = db.query(
            "SELECT id FROM reading_items
             WHERE host=?1 AND kind=?2 AND owner=?3 AND address_key=?4 AND agent IS NULL",
            &[host, kind, owner, address.key().into()],
        )?;
        if let Some(row) = kept.first() {
            let (prior, _) = read(db, scope, &row.get_string(0))?.ok_or("unavailable")?;
            // Repeated capture is a no-op. Supplying different content requires
            // an explicit edit against the existing revision.
            if !input.markdown.is_empty() && input.markdown != prior.markdown
                || !input.summary.is_empty() && input.summary != prior.summary
                || !input.title.is_empty() && input.title != prior.title
                || !input.format.is_empty() && input.format != prior.format
            {
                return Err("conflict".into());
            }
            return Ok(prior);
        }
    }
    // If automatic capture already kept the exact address, let the person
    // compare this copy and fill that bookmark. URL aliases and prior full
    // articles keep their own identity. A proposal changes no kept content.
    let proposal = if agent.is_some() && !input.markdown.trim().is_empty() {
        db.query(
            "SELECT id,revision FROM reading_items WHERE host=?1 AND kind=?2 AND owner=?3
             AND address_key=?4 AND url=?5 AND format=?6 AND agent IS NULL AND markdown=''",
            &[
                h.clone(),
                k.clone(),
                s.clone(),
                address.key().into(),
                url.as_str().into(),
                format.into(),
            ],
        )?
        .first()
        .map(|row| (row.get_string(0), row.get_i64(1)))
    } else {
        None
    };
    let inserted = db.query(
        "INSERT INTO reading_items(host,kind,owner,address_key,url,title,format,summary,markdown,
         folded,agent,created,updated,proposal_for,proposal_revision)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?12,?13,?14)
         RETURNING id,revision,url,title,format,summary,markdown,agent IS NULL,created,updated,
         proposal_for,proposal_revision",
        &[
            h,
            k,
            s,
            address.key().into(),
            url.as_str().into(),
            title.into(),
            format.into(),
            input.summary.as_str().into(),
            input.markdown.as_str().into(),
            folded(url.as_str(), title, &input.summary).into(),
            agent.map(str::to_owned).into(),
            now.into(),
            proposal.as_ref().map(|(id, _)| id.clone()).into(),
            proposal.map_or(SqlVal::Null, |(_, rev)| rev.into()),
        ],
    )?;
    let saved = item(inserted.first().ok_or("storage")?);
    index(db, &saved)?;
    Ok(saved)
}

impl VaporStore {
    fn reading_tx<T>(
        &self,
        work: impl FnOnce(&SqliteConn) -> Result<T, String>,
    ) -> Result<T, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .conn
            .with_tx(|db| {
                db.exec_batch(SCHEMA)?;
                work(db)
            })
            .map_err(safe_error)
    }

    // A first check of the opt-in must not write to the database on every prompt.
    fn reading_lookup<T: Default>(
        &self,
        work: impl FnOnce(&SqliteConn) -> Result<T, String>,
    ) -> Result<T, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let db = &inner.conn;
        if db
            .query_cached(
                "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='reading_policy'",
                &[],
            )
            .map_err(safe_error)?
            .is_empty()
        {
            return Ok(T::default());
        }
        work(db).map_err(safe_error)
    }

    pub fn reading_enabled(&self, host: &str) -> Result<Option<u64>, String> {
        Ok(self.reading_policy(host)?.active_epoch())
    }

    pub fn reading_policy(&self, host: &str) -> Result<ReadingPolicy, String> {
        if !bounded_id(host) {
            return Err("invalid".into());
        }
        self.reading_lookup(|db| policy(db, host))
    }

    pub fn set_reading_enabled(&self, host: &str, on: bool) -> Result<Option<u64>, String> {
        Ok(self.change_reading_policy(host, on, None)?.active_epoch())
    }

    /// A panel sends the revision it showed. Existing direct commands
    /// explicitly request a state without reading a previous value.
    pub fn change_reading_policy(
        &self,
        host: &str,
        on: bool,
        expected: Option<u64>,
    ) -> Result<ReadingPolicy, String> {
        self.change_capture(host, on, expected, false)
    }

    pub fn change_writing_policy(
        &self,
        host: &str,
        on: bool,
        expected: u64,
    ) -> Result<ReadingPolicy, String> {
        self.change_capture(host, on, Some(expected), true)
    }

    fn change_capture(
        &self,
        host: &str,
        on: bool,
        expected: Option<u64>,
        writing: bool,
    ) -> Result<ReadingPolicy, String> {
        self.reading_tx(|db| {
            let before = policy(db, host)?;
            let upgrade = on && writing && !before.writing;
            if expected.is_some_and(|revision| before.revision != revision
                || before.enabled == on && !upgrade) {
                return Err("changed".into());
            }
            // An idempotent legacy "on" cannot revoke an existing grant.
            let mode = if !on { 0u64 } else if writing || before.writing { 2 } else { 1 };
            db.execute(
                "INSERT INTO reading_policy(host,enabled,epoch) VALUES(?1,?2,1)
                 ON CONFLICT(host) DO UPDATE SET enabled=excluded.enabled,epoch=reading_policy.epoch+1
                 WHERE reading_policy.enabled!=excluded.enabled",
                &[host.into(), mode.into()],
            )?;
            policy(db, host)
        })
    }

    // spec[impl library.capture.prompt-links+2] spec[impl library.capture.per-writing-limit]
    pub fn reading_capture(
        &self,
        scope: &Scope,
        selection: &Selection,
        epoch: u64,
        now: u64,
    ) -> Result<Vec<Item>, String> {
        if selection.decision != Decision::Save {
            return Ok(vec![]);
        }
        if selection.items.is_empty() || selection.items.len() > 5 {
            return Err("limit".into());
        }
        self.reading_tx(|db| {
            if policy(db, &scope.host)?.active_epoch() != Some(epoch) {
                return Err("changed".into());
            }
            let mut seen = std::collections::HashSet::new();
            let mut saved = Vec::new();
            for address in &selection.items {
                if eligible(address.canonical_url().as_str()).is_none()
                    || !seen.insert(address.key())
                {
                    return Err("invalid".into());
                }
                let mut row = save(db, scope, address, &Save::default(), None, now)?;
                row.markdown.clear();
                saved.push(row);
            }
            Ok(saved)
        })
    }

    /// Agent IDs come from host authentication, never from a request's document fields.
    // spec[impl library.agent.save]
    pub fn reading_save(
        &self,
        scope: &Scope,
        input: &Save,
        agent: Option<&str>,
        now: u64,
    ) -> Result<Item, String> {
        let address = eligible(&input.url).ok_or("invalid")?;
        self.reading_tx(|db| save(db, scope, &address, input, agent, now))
    }

    pub fn reading_read(&self, scope: &Scope, id: &str) -> Result<Option<Item>, String> {
        if !scope.valid() {
            return Err("invalid".into());
        }
        self.reading_lookup(|db| Ok(read(db, scope, id)?.map(|(value, _)| value)))
    }

    // spec[impl library.reader.summary]
    pub fn reading_edit(
        &self,
        scope: &Scope,
        id: &str,
        revision: u64,
        edit: &Edit,
        agent: Option<&str>,
        now: u64,
    ) -> Result<Item, String> {
        self.reading_tx(|db| {
            let (mut value, writer) = current(db, scope, id, revision)?;
            if agent.is_some_and(|s| !bounded_id(s)) {
                return Err("invalid".into());
            }
            if !value.kept && agent.is_some() && writer.as_deref() != agent {
                return Err("forbidden".into());
            }
            let title = edit.title.as_deref().unwrap_or(&value.title);
            let markdown = edit.markdown.as_deref().unwrap_or(&value.markdown);
            let summary = edit.summary.as_deref().unwrap_or_else(|| {
                if markdown != value.markdown {
                    ""
                } else {
                    &value.summary
                }
            });
            validate(title, &value.format, summary, markdown, now)?;
            if title == value.title && markdown == value.markdown && summary == value.summary {
                return Ok(value);
            }
            let refresh = title != value.title || markdown != value.markdown;
            let [h, k, s] = scope.args()?;
            // Editing a kept item as an agent creates a separate draft for
            // review. Its original ID, URL and base revision are immutable.
            if value.kept && let Some(actor) = agent {
                let row = db.query(
                    "INSERT INTO reading_items(host,kind,owner,address_key,url,title,format,summary,
                     markdown,folded,agent,created,updated,proposal_for,proposal_revision)
                     SELECT host,kind,owner,address_key,url,?6,format,?7,?8,?9,?10,?11,?11,id,revision
                     FROM reading_items WHERE host=?1 AND kind=?2 AND owner=?3 AND id=?4
                     AND revision=?5 AND agent IS NULL
                     RETURNING id,revision,url,title,format,summary,markdown,agent IS NULL,created,
                     updated,proposal_for,proposal_revision",
                    &[h,k,s,id.into(),revision.into(),title.into(),summary.into(),markdown.into(),
                      folded(&value.url,title,summary).into(),actor.into(),now.into()],
                )?;
                let proposal = item(row.first().ok_or("conflict")?);
                index(db, &proposal)?;
                return Ok(proposal);
            }
            if db.execute(
                "UPDATE reading_items SET title=?6,markdown=?7,summary=?8,folded=?9,
                updated=max(updated,?10),revision=revision+1
                WHERE host=?1 AND kind=?2 AND owner=?3 AND id=?4 AND revision=?5",
                &[
                    h,
                    k,
                    s,
                    id.into(),
                    revision.into(),
                    title.into(),
                    markdown.into(),
                    summary.into(),
                    folded(&value.url, title, summary).into(),
                    now.into(),
                ],
            )? != 1
            {
                return Err("conflict".into());
            }
            value = current(db, scope, id, revision + 1)?.0;
            if refresh {
                db.execute("DELETE FROM reading_chunks WHERE item=?1", &[id.into()])?;
                index(db, &value)?;
            }
            Ok(value)
        })
    }

    pub fn reading_keep(
        &self,
        scope: &Scope,
        id: &str,
        revision: u64,
        now: u64,
    ) -> Result<Item, String> {
        self.reading_tx(|db| {
            let (mut value, _) = current(db, scope, id, revision)?;
            if value.kept {
                return Ok(value);
            }
            if now > i64::MAX as u64 {
                return Err("invalid".into());
            }
            let [h, k, s] = scope.args()?;
            if let (Some(target), Some(base)) = (&value.proposal_for, value.proposal_revision) {
                // The person reviewed this exact proposed revision. Check both
                // sides in one transaction and move its already checked chunks.
                if db.execute(
                    "UPDATE reading_items SET title=?6,summary=?7,markdown=?8,folded=?9,
                     updated=max(updated,?10),revision=revision+1
                     WHERE host=?1 AND kind=?2 AND owner=?3 AND id=?4 AND revision=?5
                     AND agent IS NULL AND url=?11 AND format=?12",
                    &[
                        h,
                        k,
                        s,
                        target.as_str().into(),
                        base.into(),
                        value.title.as_str().into(),
                        value.summary.as_str().into(),
                        value.markdown.as_str().into(),
                        folded(&value.url, &value.title, &value.summary).into(),
                        now.into(),
                        value.url.as_str().into(),
                        value.format.as_str().into(),
                    ],
                )? != 1
                {
                    return Err("conflict".into());
                }
                db.execute(
                    "DELETE FROM reading_chunks WHERE item=?1",
                    &[target.as_str().into()],
                )?;
                db.execute(
                    "UPDATE reading_chunks SET item=?1 WHERE item=?2",
                    &[target.as_str().into(), id.into()],
                )?;
                db.execute("DELETE FROM reading_items WHERE id=?1", &[id.into()])?;
                return Ok(current(db, scope, target, base + 1)?.0);
            }
            // A matching kept URL cannot be silently overwritten by a suggestion.
            if db.execute(
                "UPDATE OR IGNORE reading_items
                 SET agent=NULL,updated=max(updated,?6),revision=revision+1
                 WHERE host=?1 AND kind=?2 AND owner=?3 AND id=?4 AND revision=?5",
                &[h, k, s, id.into(), revision.into(), now.into()],
            )? != 1
            {
                return Err("conflict".into());
            }
            value.kept = true;
            value.updated_at = now.max(value.updated_at);
            value.revision += 1;
            Ok(value)
        })
    }

    pub fn reading_forget(&self, scope: &Scope, id: &str, revision: u64) -> Result<(), String> {
        self.reading_tx(|db| {
            current(db, scope, id, revision)?;
            let [h, k, s] = scope.args()?;
            // Deleting an original must forget every pending copy of its text.
            let binding = [h, k, s, id.into()];
            db.execute("DELETE FROM reading_chunks WHERE item IN (
                        SELECT id FROM reading_items WHERE host=?1 AND kind=?2 AND owner=?3 AND proposal_for=?4)",
                       &binding)?;
            db.execute("DELETE FROM reading_items WHERE host=?1 AND kind=?2 AND owner=?3 AND proposal_for=?4",
                       &binding)?;
            let [h,k,s] = scope.args()?;
            if db.execute(
                "DELETE FROM reading_items
                 WHERE host=?1 AND kind=?2 AND owner=?3 AND id=?4 AND revision=?5",
                &[h, k, s, id.into(), revision.into()],
            )? != 1
            {
                return Err("conflict".into());
            }
            db.execute("DELETE FROM reading_chunks WHERE item=?1", &[id.into()])?;
            Ok(())
        })
    }

    /// Literal Unicode terms must match the same passage or its source metadata.
    /// The subquery chooses just one passage per item, never crossing PDF pages.
    // spec[impl library.reader.search]
    pub fn reading_list(&self, scope: &Scope, filter: &Filter) -> Result<Vec<Hit>, String> {
        self.list_readings(scope, filter, false)
    }

    /// Only the local person can include private note URLs. Do this before
    /// pagination to preserve the ordering without exposing private row counts.
    pub fn personal_readings(&self, scope: &Scope, filter: &Filter) -> Result<Vec<Hit>, String> {
        self.list_readings(scope, filter, scope.kind == "session")
    }

    fn list_readings(
        &self,
        scope: &Scope,
        filter: &Filter,
        include_notes: bool,
    ) -> Result<Vec<Hit>, String> {
        let [h, k, s] = scope.args()?;
        validate_filter(filter)?;
        let q = filter.q.to_lowercase();
        let terms = q.split_whitespace().collect::<Vec<_>>();
        if terms.len() > 16 {
            return Err("limit".into());
        }
        let mut args = vec![
            h,
            k,
            s,
            filter.format.clone().into(),
            filter.kept.map_or(SqlVal::Null, Into::into),
            (filter.limit as u64).into(),
            (filter.offset as u64).into(),
            terms.first().copied().unwrap_or_default().into(),
            include_notes.into(),
        ];
        let mut terms_sql = String::new();
        let mut meta = String::new();
        let mut score = Vec::new();
        for term in terms {
            args.push(term.into());
            let i = args.len();
            terms_sql.push_str(&format!(
                " AND (instr(i.folded,?{i}) OR instr(x.folded,?{i}))"
            ));
            meta.push_str(&format!(" AND instr(i.folded,?{i})"));
            // A term quoted in the summary must still lead to the matching PDF page.
            score.push(format!("(instr(substr(x.folded,x.prefix+1),?{i}) > 0)"));
        }
        let order = if score.is_empty() {
            String::new()
        } else {
            format!("{} DESC, ", score.join(" + "))
        };
        let sql = format!(
            "SELECT i.id,i.revision,i.url,i.title,i.format,i.summary,'',i.agent IS NULL,
                i.created,i.updated,i.proposal_for,i.proposal_revision,c.page,c.headings,
                COALESCE(substr(c.body,max(1,instr(c.folded,?8)-c.prefix-80),240),substr(i.summary,1,240))
            FROM reading_items i LEFT JOIN reading_chunks c ON c.item=i.id AND c.ordinal=(
                SELECT x.ordinal FROM reading_chunks x WHERE x.item=i.id {terms_sql} ORDER BY {order}x.ordinal LIMIT 1
            )
            WHERE i.host=?1 AND (i.kind=?2 OR (?9 AND i.kind='note')) AND i.owner=?3
              AND (?4 IS NULL OR i.format=?4) AND (?5 IS NULL OR (i.agent IS NULL)=?5)
              AND (c.ordinal IS NOT NULL OR (1 {meta}))
            ORDER BY i.updated DESC,i.id LIMIT ?6 OFFSET ?7"
        );
        self.reading_lookup(|db| {
            db.query(&sql, &args)?
                .iter()
                .map(|row| {
                    let mut passage = hit(row)?;
                    passage.excerpt = passage
                        .excerpt
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    Ok(passage)
                })
                .collect()
        })
    }

    /// Capture a complete, bounded local snapshot in deterministic order.
    /// None requires lexical fallback. Never truncate a passage or silently
    /// embed just a subset. The caller rechecks this snapshot after inference.
    /// Person-only. Includes personal notes in the same session.
    pub fn personal_reading_passages(
        &self,
        scope: &Scope,
        filter: &Filter,
    ) -> Result<Option<Vec<Hit>>, String> {
        validate_filter(filter)?;
        let [h, k, s] = scope.args()?;
        self.reading_lookup(|db| {
            let rows = db.query(
                "SELECT i.id,i.revision,i.url,i.title,i.format,i.summary,'',i.agent IS NULL,
                 i.created,i.updated,i.proposal_for,i.proposal_revision,c.page,c.headings,
                 CASE WHEN length(cast(c.body AS BLOB))<=8192 THEN c.body
                      WHEN c.ordinal IS NULL THEN '' ELSE NULL END
                 FROM reading_items i LEFT JOIN reading_chunks c ON c.item=i.id
                 WHERE i.host=?1 AND (i.kind=?2 OR (?2='session' AND i.kind='note')) AND i.owner=?3
                   AND (?4 IS NULL OR i.format=?4) AND (?5 IS NULL OR (i.agent IS NULL)=?5)
                 ORDER BY i.updated DESC,i.id,c.ordinal LIMIT 65",
                &[
                    h,
                    k,
                    s,
                    filter.format.clone().into(),
                    filter.kept.map_or(SqlVal::Null, Into::into),
                ],
            )?;
            if rows.len() > 64 || rows.iter().any(|r| r.0[14].as_str().is_none()) {
                return Ok(None);
            }
            rows.iter()
                .map(hit)
                .collect::<Result<Vec<_>, _>>()
                .map(Some)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_library::capture::{Source, select};

    fn fixture() -> (VaporStore, Scope) {
        (
            VaporStore::open_in_memory("test-device").unwrap(),
            Scope {
                host: "local".into(),
                kind: "session".into(),
                id: "alpha".into(),
            },
        )
    }

    fn material(url: &str) -> Save {
        Save {
            url: url.into(),
            title: "Reading list".into(),
            markdown: "# Guide\n\nLearn about tides.".into(),
            summary: "A short introduction.".into(),
            ..Save::default()
        }
    }
    fn search(db: &VaporStore, scope: &Scope, q: &str) -> Vec<Hit> {
        db.reading_list(
            scope,
            &Filter {
                q: q.into(),
                ..Filter::default()
            },
        )
        .unwrap()
    }

    #[test]
    fn an_agent_can_fill_a_bookmark_only_after_review_and_preserve_pdf_page() {
        let (db, scope) = fixture();
        let url = "https://example.org/plan.pdf";
        let saved = db
            .reading_save(
                &scope,
                &Save {
                    url: url.into(),
                    ..Save::default()
                },
                None,
                1,
            )
            .unwrap();
        let paper = Save {
            url: url.into(),
            title: "Seagrass".into(),
            summary: "Seagrass returned to the cove.".into(),
            markdown: "First page.\x0c\x0cSeagrass returned to the cove.".into(),
            ..Save::default()
        };
        let draft = db.reading_save(&scope, &paper, Some("writer"), 2).unwrap();
        assert_eq!(draft.proposal_for.as_deref(), Some(saved.id.as_str()));
        assert!(db.reading_read(&scope, &saved.id).unwrap() == Some(saved.clone()));
        let approved = db
            .reading_keep(&scope, &draft.id, draft.revision, 3)
            .unwrap();
        assert_eq!(approved.id, saved.id);
        assert_eq!(approved.revision, saved.revision + 1);
        assert_eq!(approved.markdown, paper.markdown);
        assert_eq!(search(&db, &scope, "seagrass")[0].page, Some(3));
    }

    #[test]
    // spec[verify library.item.unkept-agent-save] spec[verify library.agent.save]
    fn suggestions_never_merge_into_saved_work_or_expose_authority() {
        let (db, scope) = fixture();
        let page = material("https://arxiv.org/abs/2401.12345");
        let paper = material("https://arxiv.org/pdf/2401.12345.pdf");
        let first = db.reading_save(&scope, &page, None, 1).unwrap();
        let duplicate = db.reading_save(&scope, &paper, None, 2).unwrap();
        assert!(first == duplicate);
        let mut changed = paper;
        changed.title = "New proposal".into();
        assert_eq!(
            db.reading_save(&scope, &changed, None, 2).err().as_deref(),
            Some("conflict")
        );
        let suggested = db
            .reading_save(&scope, &changed, Some("agent-1"), 3)
            .unwrap();
        assert!(!suggested.kept && suggested.id != first.id);
        assert_eq!(
            db.reading_keep(&scope, &suggested.id, 1, 4)
                .err()
                .as_deref(),
            Some("conflict")
        );
        let edit = Edit {
            title: Some("Changed".into()),
            ..Edit::default()
        };
        assert_eq!(
            db.reading_edit(&scope, &suggested.id, 1, &edit, Some("agent-2"), 5)
                .err()
                .as_deref(),
            Some("forbidden")
        );
        assert_eq!(
            db.reading_edit(&scope, &suggested.id, 1, &edit, Some("agent-1"), 6)
                .unwrap()
                .revision,
            2
        );
        assert!(db.reading_read(&scope, &first.id).unwrap() == Some(first));
        assert_eq!(
            db.reading_list(
                &scope,
                &Filter {
                    kept: Some(false),
                    ..Filter::default()
                }
            )
            .unwrap()
            .len(),
            1
        );
        db.reading_forget(&scope, &duplicate.id, 1).unwrap();
        let kept = db.reading_keep(&scope, &suggested.id, 2, 7).unwrap();
        assert!(kept.kept && kept.revision == 3);
    }

    #[test]
    // spec[verify library.reader.summary]
    fn agent_edits_require_review_of_both_the_original_and_proposal() {
        let (db, scope) = fixture();
        let base = db
            .reading_save(&scope, &material("https://example.org/story"), None, 1)
            .unwrap();
        let edit = Edit {
            markdown: Some("A change about sand.".into()),
            ..Edit::default()
        };
        let propose = |revision| {
            db.reading_edit(&scope, &base.id, revision, &edit, Some("writer"), 2)
                .unwrap()
        };
        let rejected = propose(1);
        assert_eq!(rejected.proposal_for.as_deref(), Some(base.id.as_str()));
        assert_eq!(rejected.proposal_revision, Some(1));
        assert!(!rejected.kept && rejected.id != base.id);
        db.reading_forget(&scope, &rejected.id, 1).unwrap();
        assert!(db.reading_read(&scope, &base.id).unwrap().as_ref() == Some(&base));
        let losing = propose(1);
        let accepted = propose(1);
        let update = Edit {
            summary: Some("Sand summary.".into()),
            ..Edit::default()
        };
        db.reading_edit(&scope, &accepted.id, 1, &update, Some("writer"), 3)
            .unwrap();
        assert_eq!(
            db.reading_keep(&scope, &accepted.id, 1, 4).err().as_deref(),
            Some("conflict")
        );
        let reviewed = db.reading_keep(&scope, &accepted.id, 2, 4).unwrap();
        assert!(reviewed.kept && reviewed.revision == 2 && reviewed.id == base.id);
        assert_eq!(reviewed.summary, "Sand summary.");
        assert_eq!(
            db.reading_keep(&scope, &losing.id, 1, 5).err().as_deref(),
            Some("conflict")
        );
        assert!(db.reading_read(&scope, &base.id).unwrap() == Some(reviewed));
        assert!(search(&db, &scope, "tides").is_empty());
        assert_eq!(search(&db, &scope, "sand").len(), 2);
        db.reading_forget(&scope, &base.id, 2).unwrap();
        assert!(search(&db, &scope, "sand").is_empty());
        assert!(db.reading_read(&scope, &losing.id).unwrap().is_none());
    }

    #[test]
    fn dense_candidates_are_whole_filtered_passages_or_fall_back() {
        let (db, scope) = fixture();
        let f = Filter {
            format: Some("pdf".into()),
            ..Filter::default()
        };
        let mut paper = material("https://example.org/report.pdf");
        paper.markdown = "# One\n\nA.\u{c}# Two\n\nB.".into();
        let item = db.reading_save(&scope, &paper, None, 1).unwrap();
        db.reading_save(&scope, &material("https://example.org/story"), None, 2)
            .unwrap();
        let passages = || db.personal_reading_passages(&scope, &f).unwrap();
        let p = passages().unwrap();
        assert_eq!(p.len(), 2);
        assert!(p[1].page == Some(2) && p[1].headings == ["Two"] && p[1].excerpt == "B.");
        for (rev, md) in [(1, "x".repeat(8193)), (2, "x\n\n".repeat(65))] {
            db.reading_edit(
                &scope,
                &item.id,
                rev,
                &Edit {
                    markdown: Some(md),
                    ..Edit::default()
                },
                None,
                3,
            )
            .unwrap();
            assert!(passages().is_none());
        }
    }

    #[test]
    // spec[verify library.reader.markdown] spec[verify library.reader.search]
    fn scope_separates_records_search_and_mutation_even_for_matching_ids() {
        let (db, scope) = fixture();
        let page = material("https://www.example.org/story?utm_source=example#top");
        let saved = db.reading_save(&scope, &page, None, 1).unwrap();
        assert_eq!(saved.url, "https://example.org/story");
        for scope in &[
            Scope {
                host: "second".into(),
                ..scope.clone()
            },
            Scope {
                id: "beta".into(),
                ..scope.clone()
            },
            Scope {
                kind: "mission".into(),
                ..scope.clone()
            },
        ] {
            assert!(db.reading_read(scope, &saved.id).unwrap().is_none());
            assert!(search(&db, scope, "tides").is_empty());
            assert_eq!(
                db.reading_keep(scope, &saved.id, 1, 1).err().as_deref(),
                Some("unavailable")
            );
            assert_eq!(
                db.reading_forget(scope, &saved.id, 1).err().as_deref(),
                Some("unavailable")
            );
            assert_eq!(
                db.reading_edit(scope, &saved.id, 1, &Edit::default(), None, 2)
                    .err()
                    .as_deref(),
                Some("unavailable")
            );
            assert_ne!(db.reading_save(scope, &page, None, 2).unwrap().id, saved.id);
        }
        assert!(db.reading_read(&scope, &saved.id).unwrap() == Some(saved));
        assert_eq!(search(&db, &scope, "").len(), 1);
    }

    #[test]
    // spec[verify library.capture.prompt-links+2] spec[verify library.capture.per-writing-limit]
    fn disabled_and_reenabled_capture_cannot_replay_prior_prompt() {
        let (db, scope) = fixture();
        let key = &scope.host;
        assert_eq!(db.reading_enabled(key).unwrap(), None);
        let selected = select(
            "https://example.org/one https://example.org/two.pdf",
            Source::SentByPerson,
            true,
        );
        assert_eq!(selected.decision, Decision::Save);
        let first = db.set_reading_enabled(key, true).unwrap().unwrap();
        assert_eq!(db.set_reading_enabled(key, false).unwrap(), None);
        assert_eq!(
            db.reading_capture(&scope, &selected, first, 1)
                .err()
                .as_deref(),
            Some("changed")
        );
        let next = db.set_reading_enabled(key, true).unwrap().unwrap();
        assert_ne!(first, next);
        assert_eq!(
            db.reading_capture(&scope, &selected, first, 2)
                .err()
                .as_deref(),
            Some("changed")
        );
        let many = select(
            &(1..=6)
                .map(|i| format!("https://example.org/{i} "))
                .collect::<String>(),
            Source::NoteByPerson,
            true,
        );
        assert_eq!(many.decision, Decision::Choose);
        assert!(
            db.reading_capture(&scope, &many, next, 3)
                .unwrap()
                .is_empty()
        );
        let mut bad = selected.clone();
        bad.items
            .push(SavedAddress::parse("http://localhost/account").unwrap());
        assert_eq!(
            db.reading_capture(&scope, &bad, next, 4).err().as_deref(),
            Some("invalid")
        );
        assert!(search(&db, &scope, "").is_empty());
        let captured = db.reading_capture(&scope, &selected, next, 5).unwrap();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[1].format, "pdf");
        assert!(db.reading_capture(&scope, &selected, next, 6).unwrap() == captured);
        assert_eq!(search(&db, &scope, "example.org").len(), 2);
        assert_eq!(db.reading_enabled("other").unwrap(), None);
    }

    #[test]
    // spec[verify library.reader.markdown] spec[verify library.reader.search]
    // spec[verify library.search.heading-path] spec[verify library.search.chunks-structured]
    fn search_preserves_page_and_heading_and_requires_terms_in_one_passage() {
        let (db, scope) = fixture();
        let mut paper = material("https://example.org/manual.pdf");
        paper.markdown="# Before\n\nShoreline information.\u{c}# Énergie\n\n## Ocean\n\nThis describes a wave.\n\nAnother paragraph.".into();
        let item = db.reading_save(&scope, &paper, None, 1).unwrap();
        assert_eq!(item.format, "pdf");
        let hits = search(&db, &scope, "reading énergie OCEAN wave");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].page, Some(2));
        assert_eq!(hits[0].headings, ["Énergie", "Ocean"]);
        assert_eq!(hits[0].excerpt, "This describes a wave.");
        assert!(hits[0].item.markdown.is_empty());
        assert!(search(&db, &scope, "shoreline wave").is_empty());
        assert!(search(&db, &scope, "wave another").is_empty());
        assert!(search(&db, &scope, "%_").is_empty());
        assert!(search(&db, &scope, "' OR 1=1--").is_empty());
        let f: Filter = serde_json::from_str(r#"{"format":"article"}"#).unwrap();
        assert_eq!(f.limit, 25);
        assert!(db.reading_list(&scope, &f).unwrap().is_empty());
        assert_eq!(
            db.reading_read(&scope, &item.id).unwrap().unwrap().markdown,
            paper.markdown
        );
        assert!(
            db.reading_list(
                &scope,
                &Filter {
                    offset: 1,
                    ..Filter::default()
                }
            )
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    // spec[verify library.reader.summary] spec[verify library.reader.search]
    fn edit_and_forget_replace_the_index_in_the_same_transaction() {
        let (db, scope) = fixture();
        let page = material("https://example.org/story");
        let first = db.reading_save(&scope, &page, None, 10).unwrap();
        let change = Edit {
            markdown: Some("## New\n\nA note on the sea.".into()),
            ..Edit::default()
        };
        let changed = db
            .reading_edit(&scope, &first.id, 1, &change, None, 8)
            .unwrap();
        assert_eq!((changed.revision, changed.updated_at), (2, 10));
        assert!(changed.summary.is_empty());
        assert!(search(&db, &scope, "tides").is_empty());
        assert!(search(&db, &scope, "introduction").is_empty());
        assert_eq!(
            db.reading_edit(&scope, &first.id, 1, &change, None, 11)
                .err()
                .as_deref(),
            Some("conflict")
        );
        assert_eq!(
            db.reading_forget(&scope, &first.id, 1).err().as_deref(),
            Some("conflict")
        );
        let too_many = Edit {
            markdown: Some(format!("## {}\n\nText.", "x".repeat(5000))),
            ..Edit::default()
        };
        assert_eq!(
            db.reading_edit(&scope, &first.id, 2, &too_many, None, 12)
                .err()
                .as_deref(),
            Some("limit")
        );
        assert!(db.reading_read(&scope, &first.id).unwrap() == Some(changed));
        assert_eq!(search(&db, &scope, "sea").len(), 1);
        db.reading_forget(&scope, &first.id, 2).unwrap();
        assert!(search(&db, &scope, "sea").is_empty());
        assert!(db.reading_read(&scope, &first.id).unwrap().is_none());
        assert!(
            db.inner
                .lock()
                .unwrap()
                .conn
                .query("SELECT 1 FROM reading_chunks", &[])
                .unwrap()
                .is_empty()
        );
        let replacement = db.reading_save(&scope, &page, None, 14).unwrap();
        assert_ne!(replacement.id, first.id);
        assert!(db.reading_forget(&scope, &first.id, 1).is_err());
    }

    #[test]
    fn restart_keeps_policy_and_fences_stale_edits_from_another_handle() {
        let fixture = crate::mission_shadow::tests::Fixture::new();
        let open = || VaporStore::open(&fixture.path(), "test-device").unwrap();
        let scope = Scope {
            host: "local".into(),
            kind: "mission".into(),
            id: "reader".into(),
        };
        let first = open();
        let epoch = first.set_reading_enabled(&scope.host, true).unwrap();
        let saved = first
            .reading_save(&scope, &material("https://example.org/story"), None, 1)
            .unwrap();
        let second = open();
        let edit = Edit {
            summary: Some("The tide retreats.".into()),
            ..Edit::default()
        };
        let latest = second
            .reading_edit(&scope, &saved.id, 1, &edit, None, 2)
            .unwrap();
        assert_eq!(
            first
                .reading_edit(&scope, &saved.id, 1, &edit, None, 3)
                .err()
                .as_deref(),
            Some("conflict")
        );
        drop(first);
        drop(second);
        let reopened = open();
        assert_eq!(reopened.reading_enabled(&scope.host).unwrap(), epoch);
        assert_eq!(search(&reopened, &scope, "retreats")[0].item.revision, 2);
        assert!(reopened.reading_read(&scope, &saved.id).unwrap() == Some(latest));
    }

    #[test]
    fn reject_private_addresses_and_unbounded_content() {
        let (db, scope) = fixture();
        for url in [
            "file:///tmp/text",
            "http://127.0.0.1/x",
            "https://user@example.org/",
            "https://example.org/login",
        ] {
            assert_eq!(
                db.reading_save(&scope, &material(url), None, 1)
                    .err()
                    .as_deref(),
                Some("invalid")
            );
        }
        let mut large = material("https://example.org/chapter");
        large.markdown = "a".repeat(1024 * 1024 + 1);
        assert_eq!(
            db.reading_save(&scope, &large, None, 1).err().as_deref(),
            Some("limit")
        );
        assert!(search(&db, &scope, "").is_empty());
    }
}
