// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Missions, their logs, and the sessions that belong to them.
//!
//! Every function here is one transaction. The database itself refuses an active mission
//! without a next check, because that check is what keeps a mission from stopping.

use crate::notifications::{self, NotificationRow, Write};
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};
use crate::{VaporStore, normalize_device_hex16};
use vapor_events::{Timestamp, Trust};
use vapor_notify::{
    Answer, AnswerKind, AnswerPath, Content, How, Kind, Need, Origin, Reason, Refs, Request,
    RequestAction, Resolution, Urgency,
};
use vapor_proto::home::{MissionAct, Role, Secs};
use vapor_proto::missions::{
    Author, Edit, Entry, EntryKind, MissionRecord, Schedule, Status, mission_of,
};
use vapor_proto::{TaskRecord, TaskState};

/// The chat can improve the brief before the manager looks at it for the first time.
pub const FIRST_CHECK_SECS: u64 = 120;
/// How many workers a mission may have open at the same time, until somebody changes it.
pub const MAX_WORKERS: u32 = 4;
/// What the list says about a mission that came back from the archive.
const OPENED: &str =
    "It was archived, so it is paused. Resume it, and it goes on: vapor mission resume";
/// A line that ends with this says why a mission is paused, so it goes when that is over.
const RESUME: &str = "vapor mission resume";
/// The most unread entries that one read returns.
const UNREAD: i64 = 200;
const MAX_TEXT: usize = 64 * 1024;

/// A session names its mission and its role in its own record. The index
/// `core_tasks_mission` is on these two, so a query must spell them the same way.
macro_rules! session {
    (mission) => {
        r#"CASE WHEN json_valid(facets_json) THEN json_extract(facets_json,'$."vapor.mission".mission_id') END"#
    };
    (role) => {
        r#"CASE WHEN json_valid(facets_json) THEN json_extract(facets_json,'$."vapor.mission".role') END"#
    };
}

const COLUMNS: &str = concat!(
    "id,title,brief,folder,status,status_line,done,check_at,every_secs,run_at,
     (SELECT t.id FROM core_tasks t WHERE ",
    session!(mission),
    // The `+` drops the column's type, or SQLite wouldn't use the index.
    "=+missions.id AND ",
    session!(role),
    "='chat' AND t.deleted=0 ORDER BY t.rowid DESC LIMIT 1),
     max_workers,models,read_to,revision,brief_revision,created,updated,
     (SELECT coalesce(max(l.seq),0) FROM mission_log l WHERE l.mission_id=missions.id),manager"
);

/// A mission to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMission {
    /// The same key never makes two missions.
    pub key: String,
    pub title: String,
    pub brief: String,
    /// An absolute path.
    pub folder: String,
    pub by: Author,
}

/// An entry to add to a log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEntry {
    pub author: Author,
    pub kind: EntryKind,
    pub text: String,
    pub session: Option<String>,
    /// The same key in the same mission is written once.
    pub key: Option<String>,
}

/// A question to the person. It belongs to the mission, so it stays open until the person
/// answers it, the manager takes it back, or the mission is archived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewQuestion {
    /// Asking again with the same key changes the open question.
    pub key: String,
    pub question: String,
    /// None, or two to eight.
    pub choices: Vec<String>,
}

/// A mission, as the manager reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct Managed {
    pub mission: MissionRecord,
    /// What the manager keeps for itself, as JSON. Only `vapor_core::missions` reads it.
    pub manager: String,
    /// The entries after `read_to`, oldest first.
    pub unread: Vec<Entry>,
}

/// A mission, as the screen and the commands show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub mission: MissionRecord,
    /// See [`Managed::manager`].
    pub manager: String,
    /// The newest entries, in the order they were written.
    pub log: Vec<Entry>,
}

/// What the manager changes in one go.
#[derive(Debug, Clone, PartialEq)]
pub struct MissionStep {
    pub id: String,
    /// The `revision` that this step was worked out from.
    pub revision: u64,
    pub manager: String,
    /// A worker is still open, so the manager must also see this mission when it is paused
    /// or archived.
    pub busy: bool,
    pub status: Status,
    pub status_line: String,
    pub done: bool,
    pub check_at: Option<Secs>,
    pub run_at: Option<Secs>,
    pub read_to: u64,
    pub lines: Vec<NewEntry>,
    /// The ID of another mission, and what to tell it.
    pub messages: Vec<(String, String)>,
    pub asks: Vec<NewQuestion>,
    /// The keys of open questions to take back.
    pub withdraw: Vec<String>,
}

fn word<T: serde::Serialize>(value: &T) -> Result<String, String> {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(word)) => Ok(word),
        other => Err(format!("not a word: {other:?}")),
    }
}

fn parse<T: serde::de::DeserializeOwned>(word: &str) -> Result<T, String> {
    serde_json::from_value(serde_json::Value::String(word.to_owned())).map_err(|e| e.to_string())
}

fn number(row: &SqlRow, i: usize) -> Option<u64> {
    row.0
        .get(i)
        .and_then(SqlVal::as_i64)
        .and_then(|n| u64::try_from(n).ok())
}

fn or_null(value: Option<u64>) -> SqlVal {
    value.map_or(SqlVal::Null, SqlVal::from)
}

fn mission(row: &SqlRow) -> Result<MissionRecord, String> {
    Ok(MissionRecord {
        id: row.get_string(0),
        title: row.get_string(1),
        brief: row.get_string(2),
        folder: row.get_string(3),
        status: parse(row.text(4))?,
        status_line: row.get_string(5),
        done: row.get_i64(6) != 0,
        check_at: number(row, 7),
        every_secs: number(row, 8),
        run_at: number(row, 9),
        chat: row.get_opt_string(10),
        max_workers: u32::try_from(row.get_u64(11)).unwrap_or(MAX_WORKERS),
        // A model that this version doesn't know is one that it can't choose either.
        models: row
            .json::<Vec<serde_json::Value>>(12)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|m| serde_json::from_value(m).ok())
            .collect(),
        read_to: row.get_u64(13),
        revision: row.get_u64(14),
        brief_revision: row.get_u64(15),
        created: row.get_u64(16),
        updated: row.get_u64(17),
        last_line: row.get_u64(18),
    })
}

fn entry(row: &SqlRow) -> Result<Entry, String> {
    Ok(Entry {
        seq: row.get_u64(0),
        at: row.get_u64(1),
        author: parse(row.text(2))?,
        kind: parse(row.text(3))?,
        text: row.get_string(4),
        session: row.get_opt_string(5),
        key: row.get_opt_string(6),
    })
}

fn find(conn: &SqliteConn, id: &str) -> Result<Option<MissionRecord>, String> {
    conn.query_cached(
        &format!("SELECT {COLUMNS} FROM missions WHERE id=?1"),
        &[id.into()],
    )?
    .first()
    .map(mission)
    .transpose()
}

fn get(conn: &SqliteConn, id: &str) -> Result<MissionRecord, String> {
    find(conn, id)?.ok_or_else(|| format!("There is no mission {id}."))
}

/// Entries of a mission in the order they were written: those after `after`, or the newest
/// `limit` when `after` is absent.
fn entries(
    conn: &SqliteConn,
    id: &str,
    after: Option<u64>,
    limit: i64,
) -> Result<Vec<Entry>, String> {
    let newest = after.is_none();
    let mut found = conn
        .query_cached(
            &format!(
                "SELECT seq,at,author,kind,text,session_id,request_id FROM mission_log
                 WHERE mission_id=?1 AND seq>?2 ORDER BY seq {} LIMIT ?3",
                if newest { "DESC" } else { "ASC" }
            ),
            &[id.into(), after.unwrap_or(0).into(), limit.into()],
        )?
        .iter()
        .map(entry)
        .collect::<Result<Vec<_>, _>>()?;
    if newest {
        found.reverse();
    }
    Ok(found)
}

/// Adds an entry and returns its number. An entry whose key is already there is left alone.
fn append(conn: &SqliteConn, id: &str, new: &NewEntry, now: Secs) -> Result<u64, String> {
    if new.text.trim().is_empty() || new.text.len() > MAX_TEXT {
        return Err("A log entry has 1 to 65,536 bytes of text.".into());
    }
    if let Some(key) = &new.key
        && let Some(row) = conn
            .query_cached(
                "SELECT seq FROM mission_log WHERE request_id=?1 AND mission_id=?2",
                &[key.as_str().into(), id.into()],
            )?
            .first()
    {
        return Ok(row.get_u64(0));
    }
    let seq = conn
        .query_cached(
            "INSERT INTO mission_log(mission_id,seq,at,author,kind,text,session_id,request_id)
             VALUES(?1,(SELECT coalesce(max(seq),0)+1 FROM mission_log WHERE mission_id=?1),
                    ?2,?3,?4,?5,?6,?7) RETURNING seq",
            &[
                id.into(),
                now.into(),
                String::from(new.author.clone()).into(),
                word(&new.kind)?.into(),
                new.text.trim_end().into(),
                new.session.clone().into(),
                new.key.clone().into(),
            ],
        )?
        .first()
        .ok_or("The log entry wasn't stored.")?
        .get_u64(0);
    conn.execute_cached(
        "UPDATE missions SET revision=revision+1,updated=max(updated,?2) WHERE id=?1",
        &[id.into(), now.into()],
    )?;
    Ok(seq)
}

fn note(conn: &SqliteConn, id: &str, text: &str, now: Secs) -> Result<(), String> {
    let new = NewEntry {
        author: Author::Person,
        kind: EntryKind::Note,
        text: text.into(),
        session: None,
        key: None,
    };
    append(conn, id, &new, now).map(drop)
}

/// Writes a message into the log of another mission, or says in the sender's own log that
/// nobody is there to read it.
fn send(conn: &SqliteConn, from: &str, to: &str, text: &str, now: Secs) -> Result<(), String> {
    let open = to != from && is_open(conn, to)?;
    let (id, author, kind, text) = if open {
        let from = Author::Mission(from.into());
        (to, from, EntryKind::Message, text.into())
    } else {
        let text = format!("No open mission is called {to}, so nobody got this message: {text}");
        (from, Author::Vapor, EntryKind::Problem, text)
    };
    let new = NewEntry {
        author,
        kind,
        text,
        session: None,
        key: None,
    };
    append(conn, id, &new, now).map(drop)
}

/// The next time after `now` that keeps the schedule's rhythm. Several missed times make one.
fn next_run(run_at: Secs, every: u64, now: Secs) -> Secs {
    if run_at > now {
        return run_at;
    }
    run_at.saturating_add(((now - run_at) / every.max(1) + 1).saturating_mul(every.max(1)))
}

fn check_title(title: &str) -> Result<(), String> {
    if title.trim().is_empty()
        || title.chars().count() > vapor_notify::record::MAX_TITLE
        || title.chars().any(char::is_control)
    {
        return Err("A title has 1 to 200 characters on one line.".into());
    }
    Ok(())
}

fn check_brief(brief: &str) -> Result<(), String> {
    if brief.trim().is_empty() || brief.len() > MAX_TEXT || brief.contains('\0') {
        return Err("A brief has 1 to 65,536 bytes of text.".into());
    }
    Ok(())
}

fn check_folder(folder: &str) -> Result<(), String> {
    if folder.len() > 4096 || folder.contains('\0') || !std::path::Path::new(folder).is_absolute() {
        return Err("The folder must be an absolute path.".into());
    }
    Ok(())
}

fn question_key(mission: &str, key: &str) -> String {
    format!("mission/{mission}/ask/{key}")
}

fn by_vapor(host: &str, now: Secs) -> Write<'_> {
    Write {
        host,
        request_id: None,
        writer: "user",
        trust: Trust::Internal,
        now: Timestamp::from_millis(now.saturating_mul(1000)),
    }
}

impl NewQuestion {
    /// Says what is wrong with a question before anything is stored.
    pub fn check(&self) -> Result<(), String> {
        self.content("m").check()?;
        vapor_notify::record::check_key(&question_key("m", &self.key))
    }

    fn content(&self, mission: &str) -> Content {
        const TITLE: usize = vapor_notify::record::MAX_TITLE;
        let line = self
            .question
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let title = if line.chars().count() > TITLE {
            line.chars().take(TITLE - 1).chain(['…']).collect()
        } else {
            line
        };
        // The person may always answer in their own words.
        let mut actions = vec![("reply", "Reply"), ("dismiss", "Dismiss")];
        let kind = if self.choices.is_empty() {
            AnswerKind::Text
        } else {
            actions.insert(0, ("choose", "Choose"));
            AnswerKind::Choice
        };
        Content {
            kind: Kind::NeedsYou,
            need: Some(Need::Question),
            origin: Origin {
                how: How::Declared,
                signal: "manager".into(),
            },
            urgency: Urgency::Active,
            body: (title != self.question).then(|| self.question.clone()),
            title,
            detail: None,
            request: Some(Request {
                answer: Some(Answer {
                    kind,
                    options: self.choices.clone(),
                }),
                actions: actions
                    .into_iter()
                    .map(|(id, label)| RequestAction {
                        id: id.into(),
                        label: label.into(),
                        surfaces: Vec::new(),
                    })
                    .collect(),
                answer_path: AnswerPath::Mailbox,
                answer_action: None,
                purpose: None,
                expires: None,
            }),
            group: None,
            refs: Refs {
                mission: Some(mission.into()),
                ..Refs::default()
            },
        }
    }
}

fn ask(
    conn: &SqliteConn,
    host: &str,
    mission: &str,
    new: &NewQuestion,
    now: Secs,
) -> Result<(), String> {
    new.check()?;
    let key = question_key(mission, &new.key);
    let id = notifications::fresh_id()?;
    let content = new.content(mission);
    notifications::open_in(conn, &by_vapor(host, now), &id, &key, content).map(drop)
}

/// Writes how a mission's question ended into the mission's log. The caller's transaction
/// also closes the question, so an answer can't be lost between the two.
pub(crate) fn settled(
    conn: &SqliteConn,
    question: &NotificationRow,
    now: Timestamp,
) -> Result<(), String> {
    let content = &question.content;
    let (Some(id), Some(end)) = (&content.refs.mission, &question.life.resolution) else {
        return Ok(());
    };
    if content.need != Some(Need::Question) || find(conn, id)?.is_none() {
        return Ok(());
    }
    let Some((author, kind, answer)) = ending(end) else {
        return Ok(());
    };
    let asked = content.body.as_ref().unwrap_or(&content.title);
    let new = NewEntry {
        author,
        kind,
        text: format!("{asked}\n\n{answer}"),
        session: content.refs.session.clone(),
        key: Some(question.id.clone()),
    };
    append(conn, id, &new, now.millis() / 1000).map(drop)
}

/// Who ended a question, and how the log says it. Absent when somebody took it back, because
/// whoever did that knows why.
fn ending(end: &Resolution) -> Option<(Author, EntryKind, String)> {
    Some(match (end.reason, end.action.as_deref()) {
        (Reason::Answered, Some("dismiss")) => (
            Author::Person,
            EntryKind::Answer,
            "The person closed this question without an answer.".into(),
        ),
        (Reason::Answered, _) => (
            Author::Person,
            EntryKind::Answer,
            format!("Answer: {}", words(end)),
        ),
        (Reason::Expired, _) => (
            Author::Vapor,
            EntryKind::Problem,
            "Nobody answered this question in time.".into(),
        ),
        _ => return None,
    })
}

fn words(end: &Resolution) -> String {
    match (&end.text, &end.value) {
        (Some(text), _) => text.clone(),
        (None, Some(serde_json::Value::String(choice))) => choice.clone(),
        (None, Some(serde_json::Value::Array(choices))) => choices
            .iter()
            .filter_map(|c| c.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        _ => end.action.clone().unwrap_or_default(),
    }
}

/// Takes back every open question of a mission, whoever asked it.
fn withdraw_all(conn: &SqliteConn, host: &str, id: &str, now: Secs) -> Result<(), String> {
    for row in conn.query_cached(
        "SELECT key FROM notifications WHERE mission=?1 AND state<>'resolved' AND need='question'",
        &[id.into()],
    )? {
        notifications::clear_in(conn, &by_vapor(host, now), row.text(0))?;
    }
    Ok(())
}

impl VaporStore {
    fn read_missions<T>(
        &self,
        work: impl FnOnce(&SqliteConn) -> Result<T, String>,
    ) -> Result<T, String> {
        work(&self.inner.lock().unwrap_or_else(|e| e.into_inner()).conn)
    }

    fn write_missions<T>(
        &self,
        work: impl FnOnce(&SqliteConn) -> Result<T, String>,
    ) -> Result<T, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(work)
    }

    /// Starts a mission, or returns the one that this key started before. The flag says
    /// whether it is new.
    pub fn create_mission(
        &self,
        new: &NewMission,
        now: Secs,
    ) -> Result<(MissionRecord, bool), String> {
        check_title(&new.title)?;
        check_brief(&new.brief)?;
        check_folder(&new.folder)?;
        let key = format!("start/{}", new.key);
        self.write_missions(|conn| {
            if let Some(row) = conn
                .query_cached(
                    "SELECT mission_id FROM mission_log WHERE request_id=?1",
                    &[key.as_str().into()],
                )?
                .first()
            {
                return Ok((get(conn, row.text(0))?, false));
            }
            let id = conn
                .query_cached(
                    "INSERT INTO missions(id,title,brief,folder,status,check_at,max_workers,created,updated)
                     VALUES('m-'||lower(hex(randomblob(4))),?1,?2,?3,'active',?4,?5,?6,?6) RETURNING id",
                    &[
                        new.title.trim().into(),
                        new.brief.as_str().into(),
                        new.folder.as_str().into(),
                        now.saturating_add(FIRST_CHECK_SECS).into(),
                        u64::from(MAX_WORKERS).into(),
                        now.into(),
                    ],
                )?
                .first()
                .ok_or("The mission wasn't stored.")?
                .get_string(0);
            append(
                conn,
                &id,
                &NewEntry {
                    author: new.by.clone(),
                    kind: EntryKind::Brief,
                    text: new.brief.clone(),
                    session: None,
                    key: Some(key),
                },
                now,
            )?;
            Ok((get(conn, &id)?, true))
        })
    }

    /// One mission or every one, the one that changed last first, with the newest `lines` of
    /// each log.
    pub fn list_missions(&self, id: Option<&str>, lines: usize) -> Result<Vec<Listed>, String> {
        let lines = i64::try_from(lines).unwrap_or(i64::MAX);
        self.read_missions(|conn| {
            conn.query_cached(
                &format!(
                    "SELECT {COLUMNS} FROM missions WHERE ?1 IS NULL OR id=?1
                     ORDER BY updated DESC,id"
                ),
                &[id.map(str::to_owned).into()],
            )?
            .iter()
            .map(|row| {
                let mission = mission(row)?;
                Ok(Listed {
                    log: entries(conn, &mission.id, None, lines)?,
                    manager: row.get_string(19),
                    mission,
                })
            })
            .collect()
        })
    }

    /// Every mission, the one that changed last first.
    pub fn mission_records(&self) -> Result<Vec<MissionRecord>, String> {
        self.read_missions(|conn| {
            conn.query_cached(
                &format!("SELECT {COLUMNS} FROM missions ORDER BY updated DESC,id"),
                &[],
            )?
            .iter()
            .map(mission)
            .collect()
        })
    }

    pub fn mission_record(&self, id: &str) -> Result<Option<MissionRecord>, String> {
        self.read_missions(|conn| find(conn, id))
    }

    /// The newest entries of a mission's log, in the order they were written.
    pub fn mission_log(&self, id: &str, limit: usize) -> Result<Vec<Entry>, String> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.read_missions(|conn| entries(conn, id, None, limit))
    }

    /// Adds an entry and returns its number. The manager reads it on its next turn.
    pub fn add_to_mission(&self, id: &str, new: &NewEntry, now: Secs) -> Result<u64, String> {
        self.write_missions(|conn| {
            get(conn, id)?;
            append(conn, id, new, now)
        })
    }

    /// Changes what a mission is asked to do. A new brief is looked at at once.
    pub fn edit_mission(
        &self,
        id: &str,
        edit: &Edit,
        by: Author,
        session: Option<&str>,
        now: Secs,
    ) -> Result<MissionRecord, String> {
        edit.title.as_deref().map(check_title).transpose()?;
        edit.brief.as_deref().map(check_brief).transpose()?;
        edit.folder.as_deref().map(check_folder).transpose()?;
        if edit.max_workers.is_some_and(|n| !(1..=16).contains(&n)) {
            return Err("A mission has 1 to 16 workers.".into());
        }
        if let Some(Schedule::Every { secs, next }) = edit.schedule
            && (!(60..=366 * 86_400).contains(&secs) || next <= now)
        {
            return Err(
                "A schedule repeats every minute to every year, from a time to come.".into(),
            );
        }
        self.write_missions(|conn| {
            let old = get(conn, id)?;
            let brief = edit.brief.as_ref().filter(|b| **b != old.brief);
            if let Some(brief) = brief {
                append(
                    conn,
                    id,
                    &NewEntry {
                        author: by,
                        kind: EntryKind::Brief,
                        text: brief.clone(),
                        session: session.map(str::to_owned),
                        key: None,
                    },
                    now,
                )?;
            }
            let (every, run_at) = match edit.schedule {
                Some(Schedule::Every { secs, next }) => (Some(secs), Some(next)),
                Some(Schedule::Off) => (None, None),
                None => (old.every_secs, old.run_at),
            };
            let check_at = old.check_at.map(|at| {
                let at = if brief.is_some() { now } else { at };
                run_at.map_or(at, |run| at.min(run))
            });
            conn.execute_cached(
                "UPDATE missions SET title=?2,brief=?3,folder=?4,every_secs=?5,run_at=?6,
                     check_at=?7,max_workers=?8,models=?9,done=CASE WHEN ?10 THEN 0 ELSE done END,
                     revision=revision+1,
                     brief_revision=CASE WHEN ?10 THEN revision+1 ELSE brief_revision END,
                     updated=max(updated,?11) WHERE id=?1",
                &[
                    id.into(),
                    edit.title.as_deref().unwrap_or(&old.title).trim().into(),
                    edit.brief.as_deref().unwrap_or(&old.brief).into(),
                    edit.folder.as_deref().unwrap_or(&old.folder).into(),
                    or_null(every),
                    or_null(run_at),
                    or_null(check_at),
                    u64::from(edit.max_workers.unwrap_or(old.max_workers)).into(),
                    serde_json::to_string(edit.models.as_ref().unwrap_or(&old.models))
                        .map_err(|e| e.to_string())?
                        .into(),
                    brief.is_some().into(),
                    now.into(),
                ],
            )?;
            get(conn, id)
        })
    }

    /// Pauses, resumes, archives, or reopens a mission. Doing it twice changes nothing.
    ///
    /// Pausing an archived mission brings it back without a next check, so the person can look
    /// at it and nothing runs.
    pub fn set_mission(
        &self,
        host: &str,
        id: &str,
        act: MissionAct,
        now: Secs,
    ) -> Result<MissionRecord, String> {
        self.write_missions(|conn| {
            let old = get(conn, id)?;
            let (status, words) = match (act, old.status) {
                (MissionAct::Pause, Status::Active) => (Status::Paused, "Paused."),
                (MissionAct::Pause, Status::Archived) => (Status::Paused, "Opened, and paused."),
                (MissionAct::Resume, Status::Paused) => (Status::Active, "Resumed."),
                (MissionAct::Archive, Status::Active | Status::Paused) => {
                    (Status::Archived, "Archived.")
                }
                (MissionAct::Reopen | MissionAct::Resume, Status::Archived) => {
                    (Status::Active, "Reopened.")
                }
                _ => return Ok(old),
            };
            let status_line = match (old.status, status) {
                (Status::Archived, Status::Paused) => OPENED,
                // Its next line comes from the manager.
                (Status::Paused, Status::Active) if old.status_line.ends_with(RESUME) => "",
                _ => old.status_line.as_str(),
            };
            let run_at = match (old.run_at, old.every_secs) {
                (Some(at), Some(every)) if status == Status::Active => {
                    Some(next_run(at, every, now))
                }
                (at, _) => at,
            };
            let check_at = match (old.status, status) {
                // The person reopened it to say something first.
                (Status::Archived, Status::Active) => Some(now.saturating_add(FIRST_CHECK_SECS)),
                (_, Status::Active) => Some(now),
                _ => None,
            };
            if status == Status::Archived {
                withdraw_all(conn, host, id, now)?;
            }
            conn.execute_cached(
                "UPDATE missions SET status=?2,check_at=?3,run_at=?4,status_line=?5 WHERE id=?1",
                &[
                    id.into(),
                    word(&status)?.into(),
                    or_null(check_at.map(|at| run_at.map_or(at, |run| at.min(run)))),
                    or_null(run_at),
                    status_line.into(),
                ],
            )?;
            note(conn, id, words, now)?;
            get(conn, id)
        })
    }

    /// The missions that the manager looks after: every active one, and any other that still
    /// has a worker to close.
    pub fn managed_missions(&self) -> Result<Vec<Managed>, String> {
        self.managed("status='active' OR busy=1", &[])
    }

    pub fn managed_mission(&self, id: &str) -> Result<Option<Managed>, String> {
        Ok(self.managed("id=?1", &[id.into()])?.pop())
    }

    fn managed(&self, which: &str, params: &[SqlVal]) -> Result<Vec<Managed>, String> {
        self.read_missions(|conn| {
            conn.query_cached(
                &format!("SELECT {COLUMNS} FROM missions WHERE {which} ORDER BY check_at,id"),
                params,
            )?
            .iter()
            .map(|row| {
                let mission = mission(row)?;
                let unread = entries(conn, &mission.id, Some(mission.read_to), UNREAD)?;
                Ok(Managed {
                    manager: row.get_string(19),
                    mission,
                    unread,
                })
            })
            .collect()
        })
    }

    /// The open questions that the manager asked for this mission, the oldest first. The ones
    /// that a session asked itself aren't here, because the manager can't take them back.
    pub fn mission_questions(&self, id: &str) -> Result<Vec<NewQuestion>, String> {
        let prefix = question_key(id, "");
        self.read_missions(|conn| {
            conn.query_cached(
                "SELECT key,coalesce(body,title),json_extract(request,'$.answer.options')
                 FROM notifications
                 WHERE mission=?1 AND state<>'resolved' AND substr(key,1,length(?2))=?2
                 ORDER BY opened,id",
                &[id.into(), prefix.as_str().into()],
            )?
            .iter()
            .map(|row| {
                Ok(NewQuestion {
                    key: row.text(0)[prefix.len()..].into(),
                    question: row.get_string(1),
                    choices: match row.get_opt_string(2) {
                        Some(choices) => {
                            serde_json::from_str(&choices).map_err(|e| e.to_string())?
                        }
                        None => Vec::new(),
                    },
                })
            })
            .collect()
        })
    }

    /// Writes all of a manager's step, or nothing and answers false because somebody changed
    /// the mission or its log after the manager read it.
    pub fn step_mission(&self, host: &str, step: &MissionStep, now: Secs) -> Result<bool, String> {
        self.write_missions(|conn| {
            let old = get(conn, &step.id)?;
            if old.revision != step.revision {
                return Ok(false);
            }
            if step.status == Status::Archived && old.status != Status::Archived {
                withdraw_all(conn, host, &step.id, now)?;
            }
            let run_at = old.every_secs.and(step.run_at.or(old.run_at));
            let check_at = step.check_at.map(|at| run_at.map_or(at, |run| at.min(run)));
            conn.execute_cached(
                "UPDATE missions SET manager=?2,busy=?3,status=?4,status_line=?5,done=?6,
                     check_at=?7,run_at=?8,read_to=max(read_to,?9),revision=revision+1,
                     updated=max(updated,?10) WHERE id=?1",
                &[
                    step.id.as_str().into(),
                    step.manager.as_str().into(),
                    step.busy.into(),
                    word(&step.status)?.into(),
                    step.status_line.as_str().into(),
                    step.done.into(),
                    or_null(check_at),
                    or_null(run_at),
                    step.read_to.into(),
                    now.into(),
                ],
            )?;
            for line in &step.lines {
                append(conn, &step.id, line, now)?;
            }
            for key in &step.withdraw {
                let key = question_key(&step.id, key);
                notifications::clear_in(conn, &by_vapor(host, now), &key)?;
            }
            for question in &step.asks {
                ask(conn, host, &step.id, question, now)?;
            }
            for (to, text) in &step.messages {
                send(conn, &step.id, to, text, now)?;
            }
            Ok(true)
        })
    }

    /// Writes the record of a mission's session before its pane opens. The record names its
    /// mission. False when that session was claimed before, or when the mission isn't going:
    /// then nothing may be opened. That is what keeps one start from opening two panes.
    pub fn claim_mission_session(&self, host: &str, task: &TaskRecord) -> Result<bool, String> {
        let Some((mission, role)) = mission_of(task) else {
            return Err("This session names no mission.".into());
        };
        if task.host_id.as_ref().map(|h| h.0.as_str()) != Some(host)
            || task.state != TaskState::Launching
        {
            return Err("This session can't start for a mission.".into());
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != normalize_device_hex16(host) {
            return Err("This mission belongs to another computer.".into());
        }
        guard.conn.with_tx(|conn| {
            let status = get(conn, mission)?.status;
            let going = match role {
                Role::Worker => status == Status::Active,
                Role::Chat => status != Status::Archived,
            };
            let known = conn.query_cached(
                "SELECT 1 FROM core_tasks WHERE id=?1",
                &[task.id.as_str().into()],
            )?;
            if !going || !known.is_empty() {
                return Ok(false);
            }
            crate::write_task(
                conn,
                guard.fts5_enabled,
                guard.stamp(task.updated_at_secs.saturating_mul(1000))?,
                task,
                0,
                guard.mission_shadow_host.as_deref(),
            )?;
            crate::session_views::birth(conn, task, host)?;
            Ok(true)
        })
    }

    /// The sessions of a mission, the oldest first. `vapor_proto::missions::mission_of` says
    /// which is the chat.
    pub fn mission_sessions(&self, id: &str) -> Result<Vec<TaskRecord>, String> {
        self.read_missions(|conn| {
            conn.query_cached(
                concat!(
                    "SELECT record_json,facets_json FROM core_tasks WHERE ",
                    session!(mission),
                    "=?1 AND deleted=0 ORDER BY rowid"
                ),
                &[id.into()],
            )?
            .iter()
            .map(crate::decode_task)
            .collect()
        })
    }
}

/// The mission that a session's own record names.
pub(crate) fn of_session(conn: &SqliteConn, session: &str) -> Result<Option<String>, String> {
    let rows = conn.query_cached(
        concat!("SELECT ", session!(mission), " FROM core_tasks WHERE id=?1"),
        &[session.into()],
    )?;
    Ok(rows.first().and_then(|row| row.get_opt_string(0)))
}

/// Whether the mission is there and not archived.
pub(crate) fn is_open(conn: &SqliteConn, id: &str) -> Result<bool, String> {
    Ok(find(conn, id)?.is_some_and(|m| m.status != Status::Archived))
}

/// What the daemon's `state.rs` still calls for the Missions before 0.8. None can run.
impl VaporStore {
    pub fn mission_retry_launches(&self, _host: &str) -> Result<(), String> {
        Ok(())
    }

    pub fn mission_retry_run(&self, _host: &str, _run: &str) -> Result<(), String> {
        Ok(())
    }

    pub fn mission_claim_launch_with_task(
        &self,
        _host: &str,
        _run: &str,
        _task: &TaskRecord,
    ) -> Result<bool, String> {
        Ok(false)
    }
}

mod old;
#[cfg(test)]
mod tests;
