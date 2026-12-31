// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A project shares one decision per topic and at most one hour of work per file.
//! The writer checks both under SQLite's write lock. A reader can ask what was
//! current before a given time, even after a decision changed or work ended.

mod suggest;

use crate::{
    VaporStore,
    sqlite_ffi::{SqlRow, SqlVal, SqliteConn},
};
use std::collections::HashSet;
use vapor_proto::field::{
    Action, Board, Draft, Entry, Kind, PAGE, Query, Read, RequestImpact, chapter_id, valid_id,
    valid_topic,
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
    let latest = conn.query(
        "SELECT coalesce(ended,at) FROM field_entries WHERE project=?1
         ORDER BY coalesce(ended,at) DESC LIMIT 1",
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
    })
}

fn one(conn: &SqliteConn, project: &str, id: u64, at: u64) -> Result<Entry, String> {
    let rows = conn.query(
        &format!("{SELECT} WHERE project=?1 AND id=?2"),
        &[project.into(), id.into()],
    )?;
    entry(rows.first().ok_or("No such entry in this project.")?, at)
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
        let open = || -> Result<Self, String> {
            let conn = SqliteConn::open_durable(path)?;
            if conn
                .query(
                    "SELECT id FROM field_entries INDEXED BY field_latest LIMIT 0",
                    &[],
                )
                .is_err()
            {
                conn.with_tx(|c| c.exec_batch(include_str!("field.sql")))?;
            }
            Ok(Self::with_conn(conn, "field"))
        };
        let entry = match action {
            Action::Read(q) => {
                if name.is_some() {
                    return Err("Use --as only when writing a record.".into());
                }
                let read = q.read()?;
                let page = open()?.field_page(project, read, now(), false)?;
                return Ok(Board {
                    project: None,
                    entries: page.entries,
                    more: page.more,
                    chapters: Vec::new(),
                    request_impact: page.request_impact,
                });
            }
            Action::Write(draft) => {
                let author = Author::local(name)?;
                if draft.source.as_deref().is_some_and(chapter_id) {
                    return Err("Use vapor field in Vapor to cite a chapter.".into());
                }
                return open()?.field_write_board(project, author, &draft, now);
            }
            Action::Done(id) => {
                let author = Author::local(name)?;
                open()?.field_done(project, author, id, now)?
            }
        };
        Ok(Board {
            entries: vec![entry],
            ..Board::default()
        })
    }

    pub fn field_write(
        &self,
        project: &str,
        author: Author<'_>,
        draft: &Draft,
        now: impl FnOnce() -> u64,
    ) -> Result<Entry, String> {
        self.save_entry(project, author, draft, now)
            .map(|(entry, _)| entry)
    }

    pub fn field_write_board(
        &self,
        project: &str,
        author: Author<'_>,
        draft: &Draft,
        now: impl FnOnce() -> u64,
    ) -> Result<Board, String> {
        let (entry, request_impact) = self.save_entry(project, author, draft, now)?;
        Ok(Board {
            entries: vec![entry],
            request_impact,
            ..Board::default()
        })
    }

    fn save_entry(
        &self,
        project: &str,
        author: Author<'_>,
        draft: &Draft,
        now: impl FnOnce() -> u64,
    ) -> Result<(Entry, Vec<RequestImpact>), String> {
        draft.check()?;
        let identity = author.identity()?;
        let session = identity.as_deref();
        self.write_tx(|conn| {
            let at = project_time(conn, project, now())?;
            let mut expires = SqlVal::Null;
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
                Kind::Work => {
                    let active = conn.query(
                        "SELECT id FROM field_entries WHERE project=?1 AND file=?2 AND kind='work' AND ended IS NULL AND expires>?3 LIMIT 1",
                        &[project.into(), file.clone().into(), at.into()])?;
                    if let Some(row) = active.first() {
                        return Err(format!("Reservation #{} is active. Look up the file with --file to see who reserved it.", row.get_u64(0)));
                    }
                    expires = (at + 3600).into();
                }
                Kind::Note => {
                    // A retry after a lost reply returns the writer's last identical note.
                    let last = conn.query(&format!("{SELECT} WHERE project=?1 AND topic=?2 AND session IS ?3 AND kind='note' ORDER BY id DESC LIMIT 1"),
                        &[project.into(), draft.topic.as_str().into(), session.map(str::to_owned).into()])?;
                    if let Some(row) = last.first() {
                        let last = entry(row, at)?;
                        if last.draft == *draft {
                            return Ok((last, Vec::new()));
                        }
                    }
                }
            }
            let saved = conn.query(
                "INSERT INTO field_entries(project,session,at,kind,topic,body,file,source,replaces,expires)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) RETURNING id",
                &[project.into(), session.map(str::to_owned).into(), at.into(), draft.kind.name().into(),
                  draft.topic.as_str().into(), draft.text.as_str().into(), file.into(), draft.source.clone().into(),
                  draft.replaces.map_or(SqlVal::Null, Into::into), expires])?;
            let impact = if draft.kind == Kind::Decision {
                request_impact(conn, project, &[&draft.topic])?
            } else { Vec::new() };
            Ok((one(conn, project, saved[0].get_u64(0), at)?, impact))
        })
    }

    pub fn field_done(
        &self,
        project: &str,
        author: Author<'_>,
        id: u64,
        now: impl FnOnce() -> u64,
    ) -> Result<Entry, String> {
        let identity = author.identity()?;
        let session = identity.as_deref();
        if !valid_id(id) {
            return Err("Give the number of the reservation to release.".into());
        }
        self.write_tx(|conn| {
            let at = project_time(conn, project, now())?;
            let found = one(conn, project, id, at)?;
            if found.draft.kind != Kind::Work
                || found.ended.is_some()
                || (session.is_some() && session != found.session.as_deref())
            {
                return Err(
                    "Only the writer or the person can release an active reservation.".into(),
                );
            }
            conn.execute(
                "UPDATE field_entries SET ended=?1 WHERE id=?2",
                &[at.into(), id.into()],
            )?;
            conn.execute(
                "INSERT INTO field_changes(entry,op,author,at) VALUES(?1,'done',?2,?3)",
                &[id.into(), session.map(str::to_owned).into(), at.into()],
            )?;
            one(conn, project, id, at)
        })
    }

    pub fn field_read(&self, project: &str, q: &Query, now: u64) -> Result<FieldPage, String> {
        self.field_page(project, q.read()?, now, q.chapters)
    }

    fn field_page(
        &self,
        project: &str,
        read: Read<'_>,
        now: u64,
        chapters: bool,
    ) -> Result<FieldPage, String> {
        let q = match read {
            Read::Ask { question, file } => {
                return self.read(|conn| {
                    conn.with_snapshot(|conn| {
                        suggest::suggestions(
                            conn,
                            project,
                            question,
                            file,
                            project_time(conn, project, now)?,
                        )
                    })
                });
            }
            Read::Find(filters) => filters,
        };
        // An ordered index can look cheaper to SQLite than finding a single
        // file and sorting its matches, especially on a fresh database without
        // statistics. Keep exact lookups proportional to their own records.
        let index = if q.topic.is_some() {
            " INDEXED BY field_topic"
        } else if q.file.is_some() {
            " INDEXED BY field_file"
        } else if q.source.is_some() {
            " INDEXED BY field_source"
        } else {
            ""
        };
        let mut sql = format!("{SELECT}{index} WHERE project=?1 AND at>=?2 AND at<=?3");
        let mut args = vec![project.into(), q.since.into(), SqlVal::Null];
        if !q.history {
            sql.push_str(" AND (ended IS NULL OR ended>?3) AND (expires IS NULL OR expires>?3)");
        }
        if let Some(kind) = q.kind {
            // Supply both parts of the ordering key, even when the requested
            // kind is absent and the answer can be empty.
            sql.push_str(" AND (kind='work')=? AND kind=?");
            args.push((kind == Kind::Work).into());
            args.push(kind.name().into());
        }
        for (column, value) in [
            ("file", q.file.as_deref()),
            ("topic", q.topic.as_deref()),
            ("session", q.session.as_deref()),
            ("source", q.source.as_deref()),
        ] {
            if let Some(value) = value {
                sql.push_str(&format!(" AND {column}=?"));
                args.push(value.into());
            }
        }
        if !q.words.is_empty() {
            sql.push_str(" AND instr(lower(topic||char(10)||body||char(10)||coalesce(file,'')||char(10)||coalesce(source,'')),lower(?))>0");
            args.push(q.words.as_str().into());
        }
        if !q.history && q.words.is_empty() && q.kind.is_none() {
            sql.push_str(" ORDER BY (kind='work') DESC,kind,id DESC");
        } else {
            sql.push_str(" ORDER BY id DESC");
        }
        sql.push_str(" LIMIT ? OFFSET ?");
        args.push((PAGE as u64 + 1).into());
        args.push((u64::from(q.page) * PAGE as u64).into());
        let (rows, sources, at, request_impact) = self.read(|conn| {
            conn.with_snapshot(|conn| {
                let current = project_time(conn, project, now)?;
                let at = q.until.map_or(current, |until| current.min(until - 1));
                args[2] = at.into();
                let rows = conn.query(&sql, &args)?;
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
                Ok((rows, sources, at, impact))
            })
        })?;
        let entries = rows
            .iter()
            .take(PAGE)
            .map(|row| entry(row, at))
            .collect::<Result<_, _>>()?;
        Ok(FieldPage {
            entries,
            more: rows.len() > PAGE,
            sources,
            request_impact,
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
