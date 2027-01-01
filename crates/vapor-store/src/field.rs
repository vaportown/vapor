// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A project shares one decision per topic and at most one hour of work per file.
//! The writer checks both under SQLite's write lock. A reader can ask what was
//! current before a given time, even after a decision changed or work ended.

mod lookup;
mod reservations;
pub mod stats;
mod status;
mod suggest;

use crate::{
    VaporStore,
    sqlite_ffi::{SqlRow, SqlVal, SqliteConn},
};
use std::collections::HashSet;
use vapor_proto::field::{
    Action, Board, Change, Draft, Entry, Kind, Match, PAGE, Query, Read, RequestImpact,
    Reservation, Reserve, chapter_id, valid_topic,
};

/// Chosen by the authenticated caller, never read from an action.
#[derive(Debug, Clone, Copy)]
pub enum Author<'a> {
    Person,
    Session(&'a str),
    Local(LocalName<'a>),
}

#[derive(Debug, Clone, Copy)]
pub struct LocalName<'a>(&'a str);

impl<'a> Author<'a> {
    fn local(name: Option<&'a str>) -> Result<Self, String> {
        match name {
            Some(name) if valid_topic(name) && crate::scrub_text_secrets(name).1 == 0 => {
                Ok(Self::Local(LocalName(name)))
            }
            _ => Err("Start with vapor-field --as NAME and a short lowercase name.".into()),
        }
    }

    fn identity(self) -> Result<Option<String>, String> {
        match self {
            Self::Person => Ok(None),
            Self::Session(id) if !id.is_empty() && !id.starts_with("local:") => Ok(Some(id.into())),
            Self::Local(LocalName(name)) => Ok(Some(format!("local:{name}"))),
            Self::Session(_) => Err("Use a Vapor session ID.".into()),
        }
    }
}

pub struct FieldPage {
    pub entries: Vec<Entry>,
    pub more: bool,
    pub matches: Vec<Match>,
    pub request_impact: Vec<RequestImpact>,
    /// A chapter can match even if its record is on another page or uses
    /// different words. Read both on one SQLite snapshot so another
    /// writer cannot change the source between reads.
    pub sources: HashSet<String>,
}

/// [field.project] Only count explicit dependencies. Topic names can match
/// unrelated start keys, notes, or reservation labels. None of those count.
fn request_impact(
    conn: &SqliteConn,
    project: &str,
    topics: &[&str],
) -> Result<Vec<RequestImpact>, String> {
    if topics.is_empty()
        || conn
            .query_cached(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='work_records'",
                &[],
            )?
            .is_empty()
    {
        return Ok(Vec::new());
    }
    let allowed = serde_json::to_string(topics).map_err(|e| e.to_string())?;
    let rows = conn.query_cached(
        "WITH active AS (
            SELECT id,state FROM work_records WHERE open=1 AND json_valid(state)
            AND json_extract(state,'$.project')=?1
        ), refs AS (
            SELECT w.id, json_extract(d.value,'$.topic') AS topic,
                   json_extract(d.value,'$.number') AS cited, 0 AS pinned
            FROM active w, json_each(w.state,'$.dependencies') d
            UNION ALL
            SELECT w.id, json_extract(c.value,'$.id'), NULL, 1
            FROM active w, json_each(w.state,'$.checks') c
        )
        SELECT r.topic, count(DISTINCT r.id),
            count(DISTINCT CASE WHEN r.cited IS NOT NULL AND r.cited IS NOT e.id THEN r.id END),
            count(DISTINCT CASE WHEN r.pinned THEN r.id END)
        FROM refs r LEFT JOIN field_entries e ON e.project=?1 AND e.topic=r.topic
            AND e.kind='decision' AND e.ended IS NULL
        WHERE r.topic IN (SELECT value FROM json_each(?2))
        GROUP BY r.topic ORDER BY r.topic",
        &[project.into(), allowed.into()],
    )?;
    Ok(rows
        .iter()
        .map(|r| RequestImpact {
            topic: r.get_string(0),
            requests: r.get_u64(1),
            stale: r.get_u64(2),
            checks: r.get_u64(3),
        })
        .collect())
}

const SELECT: &str =
    "SELECT id,at,session,kind,topic,body,file,source,replaces,expires,ended FROM field_entries";

/// Run inside the writer's transaction or the reader's snapshot. After a
/// clock correction, commits on this board share a second until time catches
/// up. Only an explicit cutoff can reveal a superseded decision.
fn project_time(conn: &SqliteConn, project: &str, now: u64) -> Result<u64, String> {
    let latest = conn.query_cached(
        "SELECT max(coalesce((SELECT coalesce(ended,at) FROM field_entries WHERE project=?1
         ORDER BY coalesce(ended,at) DESC LIMIT 1),0),
         coalesce((SELECT max(at) FROM field_renewals WHERE project=?1),0))",
        &[project.into()],
    )?;
    Ok(latest.first().map_or(now, |row| now.max(row.get_u64(0))))
}

fn entry(row: &SqlRow, as_of: u64) -> Result<Entry, String> {
    let number = |i| (row.get_u64(i) != 0).then(|| row.get_u64(i));
    let expires = number(9);
    let ended = number(10).or(expires).filter(|end| *end <= as_of);
    Ok(Entry {
        id: row.get_u64(0),
        at: row.get_u64(1),
        session: row.get_opt_string(2),
        draft: Draft {
            kind: match row.text(3) {
                "decision" => Kind::Decision,
                "note" => Kind::Note,
                "work" => Kind::Work,
                _ => return Err("Unknown Field entry.".into()),
            },
            topic: row.get_string(4),
            text: row.get_string(5),
            file: row.get_opt_string(6),
            source: row.get_opt_string(7),
            replaces: number(8),
        },
        expires,
        ended,
        revision: None,
        worker: None,
    })
}

fn one(conn: &SqliteConn, project: &str, id: u64, at: u64) -> Result<Entry, String> {
    let rows = conn.query(
        &format!("{SELECT} WHERE project=?1 AND id=?2"),
        &[project.into(), id.into()],
    )?;
    let mut result = entry(rows.first().ok_or("No such entry in this project.")?, at)?;
    if result.draft.kind == Kind::Work {
        reservations::populate(conn, std::slice::from_mut(&mut result), at)?;
    }
    Ok(result)
}

fn single(board: Board) -> Result<Entry, String> {
    if let Some(conflict) = board.conflicts.first() {
        return Err(format!(
            "Check reservation #{} and its current revision.",
            conflict.id
        ));
    }
    board
        .entries
        .into_iter()
        .next()
        .ok_or_else(|| "No such entry in this project.".into())
}

impl VaporStore {
    /// Standalone writers can name themselves, but cannot act as a person or
    /// a registered session. Install only Field's tables in a fresh database.
    pub fn field_local(
        path: &std::path::Path,
        project: &str,
        name: Option<&str>,
        action: Action,
        now: impl FnOnce() -> u64,
    ) -> Result<Board, String> {
        let (db, author) = Self::open_local_field(path, name, &action)?;
        db.field_action(project, author, &action, now)
    }

    /// [field.project] Validate the standalone request before opening a
    /// database. The CLI keeps the handle until it has encoded its reply.
    pub fn open_local_field<'a>(
        path: &std::path::Path,
        name: Option<&'a str>,
        action: &Action,
    ) -> Result<(Self, Author<'a>), String> {
        let author = if action.is_read() {
            if name.is_some() {
                return Err("Use --as only when writing a record.".into());
            }
            Author::Person
        } else {
            Author::local(name)?
        };
        if action.source().is_some_and(chapter_id) {
            return Err("Use vapor field in Vapor to cite a chapter.".into());
        }
        action.check()?;
        Ok((Self::field_open(path)?, author))
    }

    /// Both clients use the same writer transaction and conflict details.
    /// Sample the clock inside the transaction after acquiring the lock.
    pub fn field_action(
        &self,
        project: &str,
        author: Author<'_>,
        action: &Action,
        now: impl FnOnce() -> u64,
    ) -> Result<Board, String> {
        match action {
            Action::Read(q) => {
                let page = self.field_page(project, q.read()?, now(), false, None)?;
                Ok(Board {
                    entries: page.entries,
                    more: page.more,
                    request_impact: page.request_impact,
                    matches: page.matches,
                    ..Default::default()
                })
            }
            Action::Write(draft) => self.field_write_board(project, author, draft, now),
            Action::Done(id) => {
                let change = Change {
                    targets: vec![Reservation {
                        id: *id,
                        revision: 1,
                    }],
                    key: None,
                };
                reservations::change(self, project, author, &change, false, now)
            }
            Action::Reserve(batch) => reservations::reserve(self, project, author, batch, now),
            Action::Renew(change) | Action::Finish(change) => reservations::change(
                self,
                project,
                author,
                change,
                matches!(action, Action::Renew(_)),
                now,
            ),
            Action::Status(req) => status::status(self, project, req, now()),
            Action::Stats { days, storage } => stats::report(self, project, *days, *storage, now()),
        }
    }

    pub fn field_write(
        &self,
        project: &str,
        author: Author<'_>,
        draft: &Draft,
        now: impl FnOnce() -> u64,
    ) -> Result<Entry, String> {
        single(self.field_write_board(project, author, draft, now)?)
    }

    pub fn field_write_board(
        &self,
        project: &str,
        author: Author<'_>,
        draft: &Draft,
        now: impl FnOnce() -> u64,
    ) -> Result<Board, String> {
        draft.check()?;
        if draft.kind == Kind::Work {
            let batch = Reserve {
                files: vec![
                    draft
                        .file
                        .clone()
                        .ok_or("Name the file you plan to edit with --file.")?,
                ],
                topic: draft.topic.clone(),
                text: draft.text.clone(),
                source: draft.source.clone(),
                worker: None,
                key: None,
            };
            return reservations::reserve(self, project, author, &batch, now);
        }
        let identity = author.identity()?;
        let session = identity.as_deref();
        self.write_tx(|conn| {
            let at = project_time(conn, project, now())?;
            let mut file = draft.file.clone();
            match draft.kind {
                Kind::Decision => {
                    let current = conn.query(
                        "SELECT id,session,file FROM field_entries WHERE project=?1 AND topic=?2 AND kind='decision' AND ended IS NULL",
                        &[project.into(), draft.topic.as_str().into()])?;
                    if let Some(row) = current.first() {
                        let id = row.get_u64(0);
                        if row.get_opt_string(1).is_none() && session.is_some() {
                            return Err("Only the person can replace this decision. Add a note instead.".into());
                        }
                        if matches!(author, Author::Local(_))
                            && !row.text(1).starts_with("local:") {
                            return Err("Use a Vapor session to replace a session's decision. Add a note instead.".into());
                        }
                        if draft.replaces != Some(id) {
                            return Err(format!("Read decision #{id} before using --replaces {id}."));
                        }
                        file = file.or_else(|| row.get_opt_string(2));
                        conn.execute("UPDATE field_entries SET ended=?1 WHERE id=?2", &[at.into(), id.into()])?;
                    } else if draft.replaces.is_some() {
                        return Err("This topic has no decision to replace.".into());
                    }
                }
                Kind::Work => unreachable!("reservations use the batch transaction"),
                Kind::Note => {
                    // A retry after a lost reply returns the writer's last identical note.
                    let last = conn.query(&format!("{SELECT} WHERE project=?1 AND topic=?2 AND session IS ?3 AND kind='note' ORDER BY id DESC LIMIT 1"),
                        &[project.into(), draft.topic.as_str().into(), session.map(str::to_owned).into()])?;
                    if let Some(row) = last.first() {
                        let last = entry(row, at)?;
                        if last.draft == *draft {
                            return Ok(Board { entries: vec![last], reused_note: true, ..Default::default() });
                        }
                    }
                }
            }
            let saved = conn.query(
                "INSERT INTO field_entries(project,session,at,kind,topic,body,file,source,replaces,expires)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) RETURNING id",
                &[project.into(), session.map(str::to_owned).into(), at.into(), draft.kind.name().into(),
                  draft.topic.as_str().into(), draft.text.as_str().into(), file.into(), draft.source.clone().into(),
                  draft.replaces.map_or(SqlVal::Null, Into::into), SqlVal::Null])?;
            let impact = if draft.kind == Kind::Decision {
                request_impact(conn, project, &[&draft.topic])?
            } else { Vec::new() };
            Ok(Board {entries:vec![one(conn, project, saved[0].get_u64(0), at)?],
                request_impact:impact, ..Default::default()})
        })
    }

    pub fn field_done(
        &self,
        project: &str,
        author: Author<'_>,
        id: u64,
        now: impl FnOnce() -> u64,
    ) -> Result<Entry, String> {
        single(self.field_action(project, author, &Action::Done(id), now)?)
    }

    pub fn field_read(&self, project: &str, q: &Query, now: u64) -> Result<FieldPage, String> {
        self.field_read_timed(project, q, now, None)
    }

    pub fn field_read_timed(
        &self,
        project: &str,
        q: &Query,
        now: u64,
        timing: Option<&mut stats::ReadTiming>,
    ) -> Result<FieldPage, String> {
        self.field_page(project, q.read()?, now, q.chapters, timing)
    }

    fn field_reader<T>(
        &self,
        scan: bool,
        read: impl FnOnce(&SqliteConn) -> Result<T, String>,
    ) -> Result<T, String> {
        let Some(path) = self.path.as_deref().filter(|p| scan && p.is_absolute()) else {
            return self.read(read);
        };
        let mut slot = self.field_scans.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            let scan = SqliteConn::open_read_only(path)?;
            // [field.project] The path can have changed since this store
            // opened. Never mix a replacement with the primary reader.
            if !self.read(SqliteConn::file_current)? || !scan.file_current()? {
                return Err("The Field database moved. Reopen it before searching.".into());
            }
            *slot = Some(scan);
        }
        read(slot.as_ref().expect("Field scan reader initialized"))
    }

    fn field_page(
        &self,
        project: &str,
        read: Read<'_>,
        now: u64,
        chapters: bool,
        timing: Option<&mut stats::ReadTiming>,
    ) -> Result<FieldPage, String> {
        let q = match read {
            Read::Ask {
                question,
                file,
                related,
            } => {
                return self.field_reader(file.is_none() || related, |conn| {
                    if let Some(timing) = timing {
                        timing.mark(stats::Phase::Reader);
                    }
                    conn.with_snapshot(|conn| {
                        suggest::suggestions(
                            conn,
                            project,
                            question,
                            file,
                            related,
                            project_time(conn, project, now)?,
                        )
                    })
                });
            }
            Read::Find(filters) => filters,
        };
        let scan = !q.words.is_empty() || q.history || q.until.is_some();
        self.field_reader(scan, |conn| {
            if let Some(timing) = timing {
                timing.mark(stats::Phase::Reader);
            }
            conn.with_snapshot(|conn| {
                let current = project_time(conn, project, now)?;
                let at = q.until.map_or(current, |until| current.min(until - 1));
                let rows = lookup::rows(conn, project, q, at)?;
                let sources = if chapters
                    && q.kind.is_none()
                    && (q.file.is_some() || q.topic.is_some())
                    && q.source.as_deref().is_none_or(chapter_id)
                {
                    field_sources(conn, project, q, at)?
                } else {
                    HashSet::new()
                };
                // A historical cutoff cannot show who relied on a topic at that time.
                let impact = if q.until.is_some() {
                    Vec::new()
                } else {
                    let mut topics = rows
                        .iter()
                        .take(PAGE)
                        .filter(|r| r.text(3) == "decision")
                        .map(|r| r.text(4))
                        .collect::<Vec<_>>();
                    if let Some(topic) = q.topic.as_deref()
                        && q.file.is_none()
                        && q.page == 0
                    {
                        topics.push(topic);
                    }
                    request_impact(conn, project, &topics)?
                };
                let mut entries = rows
                    .iter()
                    .take(PAGE)
                    .map(|row| entry(row, at))
                    .collect::<Result<Vec<_>, _>>()?;
                reservations::populate(conn, &mut entries, at)?;
                Ok(FieldPage {
                    entries,
                    matches: Vec::new(),
                    more: rows.len() > PAGE,
                    sources,
                    request_impact: impact,
                })
            })
        })
    }
}

fn field_sources(
    conn: &SqliteConn,
    project: &str,
    q: &Query,
    at: u64,
) -> Result<HashSet<String>, String> {
    let mut sql = String::from(
        "SELECT DISTINCT source FROM field_entries
             WHERE project=?1 AND source GLOB 'ch-*' AND at<=?2
               AND (?3 OR ended IS NULL OR ended>?2)
               AND (?3 OR expires IS NULL OR expires>?2)",
    );
    let mut args = vec![project.into(), at.into(), q.history.into()];
    if let Some(file) = q.file.as_deref() {
        sql.push_str(" AND file=?");
        args.push(file.into());
    }
    if let Some(topic) = q.topic.as_deref() {
        sql.push_str(" AND topic=?");
        args.push(topic.into());
    }
    let rows = conn.query(&sql, &args)?;
    Ok(rows.into_iter().map(|row| row.get_string(0)).collect())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod lookup_tests;
