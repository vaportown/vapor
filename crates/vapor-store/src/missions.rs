// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Missions, their logs, and the sessions that belong to them.
//!
//! Every function here is one transaction. The database itself refuses an active mission
//! without a next check, because that check is what keeps a mission from stopping.

mod findings;
mod history;
mod proposal;

pub use findings::Handoff;

use crate::VaporStore;
use crate::notifications::{self, NotificationRow, Write};
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};
use crate::verification::Fence;
use crate::work::notice;
use std::collections::BTreeMap;
use vapor_events::{Timestamp, Trust};
use vapor_notify::{
    Answer, AnswerKind, AnswerPath, Content, How, Need, Origin, Reason, Refs, Request,
    RequestAction, Resolution, Urgency,
};
use vapor_proto::home::{MissionAct, Secs};
use vapor_proto::missions::edit_log::{
    CHANGED_FOLDER, CHANGED_MODELS, CHANGED_SCHEDULE, CHANGED_TITLE, CHANGED_WORKER_LIMIT,
    CLEARED_CHECKS, REPLACED_PLAN, REQUIRED_CHECKS,
};
use vapor_proto::missions::{
    ANSWER, Author, AutoStop, Bound, Edit, Entry, EntryKind, LIFECYCLE, Limit, MissionRecord,
    NO_ANSWER, Schedule, Shepherd, Status, StopPolicy,
};
use vapor_proto::missions::{Checks, Launch, Plan, check_ids};
use vapor_proto::verification::Requirement;
use vapor_proto::{InboxSettle, TaskRecord};

/// The chat can improve the brief before the manager looks at it for the first time.
pub const FIRST_CHECK_SECS: u64 = 120;
/// How many workers a mission may have open at the same time, until somebody changes it.
pub const MAX_WORKERS: u32 = 4;
/// What the list says about a mission that came back from the archive.
const OPENED: &str = "It was archived, so it is paused until you resume it.";
/// A line that ends with this says why a mission is paused, so it goes when that is over.
const RESUME: &str = "until you resume it.";
// A paused mission still watches its chat. Only an archive whose panes have
// closed can be left alone, even after a restart.
const MANAGED: &str = "status<>'archived' OR busy=1";
/// Read this many entries at a time, plus any later decisions.
const UNREAD: i64 = 200;
const MAX_TEXT: usize = Entry::MAX_BYTES;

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
     (SELECT coalesce(max(l.seq),0) FROM mission_log l WHERE l.mission_id=missions.id),
     CAST(manager AS BLOB),
     (SELECT fuel FROM mission_limits WHERE mission_id=missions.id),
     (SELECT json_object('max_checks',max_checks,'until',until_secs) FROM mission_auto_stop WHERE mission_id=missions.id),
     (SELECT effort FROM mission_efforts WHERE mission_id=missions.id),
     (SELECT CAST(pins AS BLOB) FROM mission_checks WHERE mission_id=missions.id)"
);

// Read bytes so that even invalid UTF-8 only stops its own mission. An empty
// string cannot decode as a manager. The original bytes stay in SQLite.
fn manager_text(row: &SqlRow, column: usize) -> &str {
    row.0[column]
        .as_blob()
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .unwrap_or_default()
}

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
    pub auto_stop: Option<StopPolicy>,
}

/// An entry to add to a log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEntry {
    pub author: Author,
    pub kind: EntryKind,
    pub text: String,
    pub session: Option<String>,
    /// A caller's key is unique within its session and the destination mission.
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
    /// When the question expires and its default takes effect.
    pub expires: Option<Secs>,
}

/// A mission report or a notice about a failed stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewNotice {
    pub key: String,
    pub title: String,
    pub body: String,
    pub failed: bool,
    pub choices: Vec<String>,
}

/// What the wrapper has acknowledged for one instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// There is no receipt of submission. The normal timeout still applies.
    Unconfirmed,
    Claimed,
    Delivered,
    /// The wrapper tried to submit. Neither success nor a safe retry is known.
    MayHaveSent,
}

/// A mission, as the manager reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct Managed {
    pub mission: MissionRecord,
    /// A status change or unfinished work needs the daemon's attention.
    pub busy: bool,
    /// What the manager keeps for itself, as JSON. Only `vapor_core::missions` reads it.
    pub manager: String,
    /// The oldest unread entries, later decisions, and each worker's latest result.
    pub unread: Vec<Entry>,
}

/// A manager and the folder for workers that don't have a session yet.
pub struct OtherManager {
    pub id: String,
    pub folder: String,
    pub manager: String,
}

/// A mission, as the screen and the commands show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    /// A missing or unreadable entry prevents a current view of the log.
    pub incomplete: bool,
    /// Latest result and problem, newest first, even for a zero-length log.
    pub reports: Vec<Entry>,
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
    /// The daemon still has work to do, even if the mission is archived.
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
    /// Lifecycle notices to open in Needs You.
    pub notices: Vec<NewNotice>,
    /// Lifecycle notices to clear.
    pub clear_notices: Vec<String>,
    /// The person chose another limit.
    pub limit: Option<Limit>,
    /// Auto-stop update applied by a bound extension.
    pub auto_stop: Option<AutoStop>,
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
    let status = parse(row.text(4)).map_err(|_| "Vapor can't read this mission's status.")?;
    if status == Status::Active && number(row, 7).is_none() {
        return Err("Vapor can't read the time of this mission's next check.".into());
    }
    if !matches!((number(row, 13), number(row, 18)), (Some(read), Some(last)) if read <= last) {
        return Err("Vapor can't tell how much of this mission's log was read.".into());
    }
    let mission = record(row, status);
    if !matches!(row.0[23], SqlVal::Null) && mission.checks.is_none() {
        return Err("Vapor can't read this mission's required project checks.".into());
    }
    if row.get_opt_string(22).is_some() && mission.effort.is_none() {
        return Err("Vapor can't read this mission's effort.".into());
    }
    Ok(mission)
}

fn record(row: &SqlRow, status: Status) -> MissionRecord {
    MissionRecord {
        id: row.get_string(0),
        title: row.get_string(1),
        brief: row.get_string(2),
        folder: row.get_string(3),
        status,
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
        checks: row.0[23].as_blob().and_then(|bytes| {
            let required = serde_json::from_slice::<Vec<Requirement>>(bytes).ok()?;
            valid_pins(&required).ok()?;
            Some(Checks {
                required,
                problem: Some("Waiting for Field results.".into()),
            })
        }),
        effort: row.get_opt_string(22).and_then(|value| parse(&value).ok()),
        limit: number(row, 20).map(|fuel| u32::try_from(fuel).unwrap_or(u32::MAX)),
        auto_stop: row
            .get_opt_string(21)
            .and_then(|json| serde_json::from_str(&json).ok()),
        read_to: row.get_u64(13),
        revision: row.get_u64(14),
        brief_revision: row.get_u64(15),
        created: row.get_u64(16),
        updated: row.get_u64(17),
        last_line: row.get_u64(18),
    }
}

fn valid_pins(pins: &[Requirement]) -> Result<(), String> {
    let ids = pins.iter().map(|pin| pin.id.clone()).collect::<Vec<_>>();
    check_ids(&ids)?;
    if pins
        .iter()
        .any(|pin| pin.digest.len() != 64 || !pin.digest.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("Invalid project check definition.".into());
    }
    Ok(())
}

fn set_checks(conn: &SqliteConn, id: &str, pins: &[Requirement]) -> Result<(), String> {
    if pins.is_empty() {
        conn.execute_cached(
            "DELETE FROM mission_checks WHERE mission_id=?1",
            &[id.into()],
        )?;
    } else {
        valid_pins(pins)?;
        let json = serde_json::to_string(pins).map_err(|e| e.to_string())?;
        conn.execute_cached(
            "INSERT OR REPLACE INTO mission_checks(mission_id,pins) VALUES(?1,?2)",
            &[id.into(), json.into()],
        )?;
    }
    Ok(())
}

fn labels(author: &str, kind: &str) -> Option<(Author, EntryKind)> {
    Some((parse(author).ok()?, parse(kind).ok()?))
}

/// Check the whole unread range, even when the screen only asks for the newest
/// lines. A newer version may have written a decision we don't understand.
fn log_problem(conn: &SqliteConn, mission: &MissionRecord) -> Result<Option<String>, String> {
    if mission.last_line <= mission.read_to {
        return Ok(None);
    }
    let rows = conn.query_cached(
        "SELECT min(seq),author,kind,count(*),
                typeof(seq)='integer' AND typeof(text)='text' AS readable
         FROM mission_log WHERE mission_id=?1 AND seq>?2 AND seq<=?3
         GROUP BY author,kind,readable ORDER BY min(seq)",
        &[
            mission.id.as_str().into(),
            mission.read_to.into(),
            mission.last_line.into(),
        ],
    )?;
    let mut count = 0;
    for row in rows {
        if row.get_i64(4) == 0 || labels(row.text(1), row.text(2)).is_none() {
            return Ok(Some(format!(
                "Vapor can't read log entry {}.",
                row.get_u64(0)
            )));
        }
        count += row.get_u64(3);
    }
    // The manager stops at a gap. A missing row would keep it reading the same page.
    if count != mission.last_line - mission.read_to {
        return Ok(Some("An entry is missing from this mission's log.".into()));
    }
    Ok(None)
}

/// A decoding problem belongs to this mission. A database error still fails the read.
fn inspect(conn: &SqliteConn, row: &SqlRow) -> Result<(MissionRecord, Option<String>), String> {
    let mission = match mission(row) {
        Ok(mission) => mission,
        Err(why) => return Ok((record(row, Status::Paused), Some(why))),
    };
    let problem = log_problem(conn, &mission)?;
    Ok((mission, problem))
}

// The repair may be visible before the supervisor has checked its contents.
// Read the indexed marker in the listing's snapshot, including linked missions.
const CHECKING: &str = "CASE WHEN status='paused' AND done=1 THEN
    EXISTS(SELECT 1 FROM mission_read_failures WHERE mission_id=missions.id) ELSE 0 END";

/// [missions.stop] Keep an unverified success out of lists and peer checks.
pub fn checking_result(mission: &mut MissionRecord, checking: bool) {
    if checking && mission.status == Status::Paused && mission.done {
        mission.done = false;
        mission.status_line = "Vapor hasn’t confirmed the result.".into();
    }
}

/// Leave the record and its read position intact for a version that understands them.
fn listed_record(conn: &SqliteConn, row: &SqlRow) -> Result<MissionRecord, String> {
    checked_record(conn, row).map(|(record, _)| record)
}

/// A missing or unreadable entry could be a change of brief. Only
/// promote a report if this version understands the whole unread range.
fn checked_record(conn: &SqliteConn, row: &SqlRow) -> Result<(MissionRecord, bool), String> {
    let (mut mission, problem) = inspect(conn, row)?;
    let checking = row.get_i64(24) != 0;
    let readable = !checking && problem.is_none();
    checking_result(&mut mission, checking);
    if let Some(why) = problem {
        mission.done = false;
        mission.status_line = why;
        if mission.status != Status::Archived {
            mission.status = Status::Paused;
            mission.check_at = None;
            mission
                .status_line
                .push_str(" This mission is paused until Vapor can read it.");
        }
    }
    Ok((mission, readable))
}

fn entry(row: &SqlRow) -> Entry {
    // Keep the text visible without treating an unknown entry as an instruction.
    let (author, kind) =
        labels(row.text(2), row.text(3)).unwrap_or((Author::Vapor, EntryKind::Note));
    Entry {
        seq: row.get_u64(0),
        at: row.get_u64(1),
        author,
        kind,
        text: row.get_string(4),
        session: row.get_opt_string(5),
        key: row.get_opt_string(6),
    }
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

/// [queue.changed] The same check runs on a peer observation and under
/// the writer lock before a success can clear any session's question.
pub(crate) fn reviewable(
    conn: &SqliteConn,
    id: &str,
    fence: Option<&Fence>,
) -> Result<bool, String> {
    let mission = get(conn, id)?;
    if !mission.done || mission.status != Status::Paused || mission.check_at.is_some() {
        return Ok(false);
    }
    if let Some(checks) = &mission.checks
        && !fence.is_some_and(|f| {
            f.matches(&mission.folder, &checks.required) && f.validate(conn).is_ok()
        })
    {
        return Ok(false);
    }
    // [queue.changed] The saved success cannot be acted on until the
    // supervisor has checked the repaired history against the manager.
    if !conn
        .query_cached(
            "SELECT 1 FROM mission_read_failures WHERE mission_id=?1",
            &[id.into()],
        )?
        .is_empty()
    {
        return Ok(false);
    }
    // [missions.chat] A question from the chat or a worker can outlive its pane.
    Ok(conn
        .query_cached(
            "SELECT 1 FROM notifications WHERE mission=?1 AND state<>'resolved'
         AND need='question' AND session IS NOT NULL LIMIT 1",
            &[id.into()],
        )?
        .is_empty())
}

fn start_key(key: &str) -> String {
    format!("start/{key}")
}

/// The missions that began as Shepherd. Home reads this with every change on the screen.
/// `LIKE` ignores case, so it can't search the index and would read every entry that has a
/// request ID.
pub(crate) const SHEPHERD_BRIEFS: &str = "SELECT mission_id FROM mission_log
     WHERE kind='brief' AND request_id GLOB 'start/shepherd/*'";

fn started_by(conn: &SqliteConn, request_id: &str) -> Result<Option<MissionRecord>, String> {
    conn.query_cached(
        "SELECT mission_id FROM mission_log WHERE request_id=?1 AND kind='brief'",
        &[request_id.into()],
    )?
    .first()
    .map(|row| get(conn, row.text(0)))
    .transpose()
}

/// Questions and messages must still work when the schedule or read position is unreadable.
fn stored_status(conn: &SqliteConn, id: &str) -> Result<Option<String>, String> {
    let rows = conn.query_cached("SELECT status FROM missions WHERE id=?1", &[id.into()])?;
    Ok(rows.first().map(|row| row.get_string(0)))
}

/// [missions.list] Read at most two candidates from the mission snapshot.
/// Seek backwards for each kind, stopping at a new brief or pause report.
/// A settings edit or a chat decision may leave both reports relevant.
fn latest_reports(
    conn: &SqliteConn,
    mission: &MissionRecord,
    manager: &str,
) -> Result<Vec<Entry>, String> {
    if mission.status == Status::Archived || mission.read_to >= mission.last_line {
        return Ok(Vec::new());
    }
    let rows = conn.query_cached(
        "WITH ahead AS (
           SELECT value FROM json_each(CASE WHEN json_valid(?4) THEN ?4 END,'$.read_ahead')
           WHERE type='integer'
         ), wanted(kind) AS (VALUES('result'),('problem'))
         SELECT seq,at,author,kind,text,session_id,NULL FROM mission_log
         WHERE mission_id=?1 AND seq IN (
           SELECT (
             SELECT seq FROM mission_log AS line
             WHERE mission_id=?1 AND seq>?2 AND seq<=?3 AND (
               line.kind='brief'
               OR (line.kind='result' AND author='vapor' AND session_id IS NULL)
               OR (line.kind=wanted.kind AND author IN ('worker','vapor') AND seq NOT IN ahead)
             )
             ORDER BY seq DESC LIMIT 1
           ) FROM wanted
         ) AND kind IN ('result','problem')
           AND NOT (kind='result' AND author='vapor' AND session_id IS NULL)
         ORDER BY seq DESC",
        &[
            mission.id.as_str().into(),
            mission.read_to.into(),
            mission.last_line.into(),
            manager.into(),
        ],
    )?;
    let mut reports: Vec<_> = rows.iter().map(entry).collect();
    let Some(oldest) = reports.last().map(|e| e.seq) else {
        return Ok(reports);
    };
    // A plan, folder, or checks edit can also change the assignment.
    // Reuse the recovery parser. Bound memory even across a long history
    // of unrelated chat actions, and never scan before the older report.
    const PAGE: usize = 16;
    let mut through = mission.last_line;
    while through > oldest {
        let edits = conn.query_cached(
            "SELECT seq,text FROM mission_log
             WHERE mission_id=?1 AND seq>?2 AND seq<=?3 AND kind='decision'
               AND request_id IS NULL AND author IN ('person','chat')
             ORDER BY seq DESC LIMIT ?4",
            &[
                mission.id.as_str().into(),
                oldest.into(),
                through.into(),
                (PAGE as i64).into(),
            ],
        )?;
        if let Some(edit) = edits.iter().find(|r| scope_change(r.text(1))) {
            reports.retain(|e| e.seq > edit.get_u64(0));
            break;
        }
        if edits.len() < PAGE {
            break;
        }
        through = edits[PAGE - 1].get_u64(0) - 1;
    }
    Ok(reports)
}

/// The newest entries through a given line, in the order they were written.
fn entries(conn: &SqliteConn, id: &str, through: u64, limit: i64) -> Result<Vec<Entry>, String> {
    let rows = conn.query_cached(
        "SELECT seq,at,author,kind,text,session_id,request_id FROM mission_log
         WHERE mission_id=?1 AND seq<=?2 ORDER BY seq DESC LIMIT ?3",
        &[id.into(), through.into(), limit.into()],
    )?;
    Ok(rows.iter().rev().map(entry).collect())
}

fn unread(conn: &SqliteConn, mission: &MissionRecord, through: u64) -> Result<Vec<Entry>, String> {
    // The log keeps the notification ID for deduplication. Only the rules get the
    // question key and selected option in its place. Typed replies have no choice. They
    // come third, so nothing takes them for one.
    let rows = conn.query_cached(
        "SELECT seq,at,author,kind,text,session_id,
           CASE
             WHEN kind='answer' THEN (
               SELECT CASE json_extract(n.resolution,'$.action')
                 WHEN 'choose' THEN json_array(substr(n.key,length(?5)+1),
                   json_extract(n.resolution,'$.value'))
                 WHEN 'reply' THEN json_array(substr(n.key,length(?5)+1),NULL,
                   json_extract(n.resolution,'$.text'))
                 WHEN 'dismiss' THEN json_object('dismissed',substr(n.key,length(?5)+1))
               END
               FROM notifications n
               WHERE n.id=l.request_id AND n.mission=l.mission_id AND n.session IS NULL
                 AND n.signal='manager' AND substr(n.key,1,length(?5))=?5
                 AND n.state='resolved' AND CASE WHEN json_valid(n.resolution) THEN
                   json_extract(n.resolution,'$.reason')='answered' END
             )
             WHEN kind='problem' THEN coalesce((
               SELECT json_object('expired',substr(n.key,length(?5)+1))
               FROM notifications n
               WHERE n.id=l.request_id AND n.mission=l.mission_id AND n.session IS NULL
                 AND n.signal='manager' AND substr(n.key,1,length(?5))=?5
                 AND n.state='resolved' AND CASE WHEN json_valid(n.resolution) THEN
                   json_extract(n.resolution,'$.reason')='expired' END
             ), request_id)
             ELSE request_id
           END
         FROM mission_log l
         WHERE mission_id=?1 AND seq>?2 AND seq<=?3
           AND (seq<=?2+?4 OR author IN ('person','chat') OR kind='answer'
             OR (author='vapor' AND kind='problem' AND request_id IS NOT NULL)
             OR seq IN (
               SELECT max(seq) FROM mission_log
               WHERE mission_id=?1 AND seq>?2+?4 AND seq<=?3
                 AND author='worker' AND kind='result' AND session_id IS NOT NULL
               GROUP BY session_id
             ))
         ORDER BY seq",
        &[
            mission.id.as_str().into(),
            mission.read_to.into(),
            through.into(),
            UNREAD.into(),
            question_key(&mission.id, "").into(),
        ],
    )?;
    Ok(rows.iter().map(entry).collect())
}

/// Adds an entry and returns its number. An entry whose key is already there is left alone.
fn append(conn: &SqliteConn, id: &str, new: &NewEntry, now: Secs) -> Result<u64, String> {
    append_with_key(conn, id, new, new.key.clone(), now).map(|(seq, _)| seq)
}

// [missions.stop] A new request from the person or a late report supersedes
// a final decision. Replaying an entry the manager read changes nothing.
fn append_report(
    conn: &SqliteConn,
    host: &str,
    id: &str,
    new: &NewEntry,
    key: Option<String>,
    now: Secs,
) -> Result<u64, String> {
    let (seq, added) = append_with_key(conn, id, new, key, now)?;
    if added
        && ((new.author == Author::Person && new.kind == EntryKind::Message)
            || (matches!(new.author, Author::Worker | Author::Chat | Author::Vapor)
                && matches!(new.kind, EntryKind::Problem | EntryKind::Result)))
        && conn.execute_cached(
            "UPDATE missions SET done=0,status_line='' WHERE id=?1 AND status='paused' AND done=1",
            &[id.into()],
        )? == 1
    {
        withdraw_result(conn, host, id, now)?;
    }
    Ok(seq)
}

fn open_work_message(work: u64) -> String {
    format!(
        "Work {work} is open. Ask a worker to run vapor work show {work} and report the next step. The request grants no permission."
    )
}

/// A message wakes the manager once. Its revision change also fences a
/// manager step that read the mission before work changed hands.
pub(crate) fn work_changed(
    conn: &SqliteConn,
    host: &str,
    id: &str,
    work: u64,
    destination: Option<&str>,
    now: Secs,
) -> Result<(), String> {
    let text = if let Some(folder) = destination {
        if conn.execute_cached(
            "UPDATE missions SET status_line=CASE WHEN done THEN '' ELSE status_line END,
             done=0 WHERE id=?1 AND folder=?2 AND status IN ('active','paused')",
            &[id.into(), folder.into()],
        )? != 1
        {
            return Err("Read the mission again. It moved, was archived, or is missing.".into());
        }
        withdraw_result(conn, host, id, now)?;
        open_work_message(work)
    } else {
        format!("Work {work} left this mission's open list.")
    };
    work_message(conn, id, text, now)
}

pub(crate) fn work_reviewed(
    conn: &SqliteConn,
    id: &str,
    work: u64,
    now: Secs,
) -> Result<(), String> {
    let text = format!(
        "Work {work} has a review. Ask a worker to run vapor work show {work} for the current result. The request grants no permission."
    );
    work_message(conn, id, text, now)
}

pub(crate) fn work_message(
    conn: &SqliteConn,
    id: &str,
    text: String,
    now: Secs,
) -> Result<(), String> {
    append(
        conn,
        id,
        &NewEntry {
            author: Author::Vapor,
            kind: EntryKind::Message,
            text,
            session: None,
            key: None,
        },
        now,
    )
    .map(drop)
}

fn append_with_key(
    conn: &SqliteConn,
    id: &str,
    new: &NewEntry,
    key: Option<String>,
    now: Secs,
) -> Result<(u64, bool), String> {
    if new.text.trim().is_empty() || new.text.len() > MAX_TEXT {
        return Err("A log entry has 1 to 65,536 bytes of text.".into());
    }
    if let Some(key) = &key
        && let Some(row) = conn
            .query_cached(
                "SELECT seq FROM mission_log WHERE request_id=?1 AND mission_id=?2",
                &[key.as_str().into(), id.into()],
            )?
            .first()
    {
        return Ok((row.get_u64(0), false));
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
                key.into(),
            ],
        )?
        .first()
        .ok_or("The log entry wasn't stored.")?
        .get_u64(0);
    // While archived, updated dates the archive in the list. Late reports
    // still advance the revision and have their own times in the log.
    conn.execute_cached(
        "UPDATE missions SET revision=revision+1,
             updated=CASE WHEN status='archived' THEN updated ELSE max(updated,?2) END WHERE id=?1",
        &[id.into(), now.into()],
    )?;
    Ok((seq, true))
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
fn send(
    conn: &SqliteConn,
    host: &str,
    from: &str,
    to: &str,
    text: &str,
    now: Secs,
) -> Result<(), String> {
    // An unknown status in the destination must not roll back the sender's turn.
    let open = to != from
        && matches!(
            stored_status(conn, to)?.as_deref(),
            Some("active" | "paused")
        );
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
    append_report(conn, host, id, &new, None, now).map(drop)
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

fn notice_key(mission: &str, key: &str) -> String {
    format!("mission/{mission}/notice/{key}")
}

impl NotificationRow {
    /// [missions.stop] A progress report or a worker's review can also name the mission.
    pub fn result_mission(&self) -> Option<&str> {
        let content = &self.content;
        let id = content.refs.mission.as_deref()?;
        (content.origin.how == How::Declared
            && content.origin.signal == "manager"
            && content.refs.session.is_none()
            && matches!(content.need, Need::Review | Need::Error)
            && self.key == notice_key(id, LIFECYCLE))
        .then_some(id)
    }

    pub(crate) fn stale_mission_result(&self, conn: &SqliteConn) -> Result<bool, String> {
        let Some(id) = self.result_mission() else {
            return Ok(false);
        };
        let success = self.content.need == Need::Review;
        Ok(conn
            .query_cached(
                "SELECT 1 FROM missions WHERE id=?1 AND status='paused' AND done=?2",
                &[id.into(), success.into()],
            )?
            .is_empty())
    }
}

fn withdraw_result(conn: &SqliteConn, host: &str, id: &str, now: Secs) -> Result<(), String> {
    notifications::clear_in(conn, &by_vapor(host, now), &notice_key(id, LIFECYCLE))
}

/// What to compare with the manager's saved assignments during recovery.
pub enum StopHistory<'a> {
    /// Report and auto-stop edit numbers beyond the manager's read position.
    Finished(&'a [u64]),
    /// Decisions logged after the failure.
    Failed(&'a [String]),
}

// None means the saved manager could not be decoded.
type CheckHistory<'a> = dyn Fn(&str, StopHistory<'_>) -> Option<bool> + 'a;

// [missions.stop] A known late report can disprove success even when the
// log has a gap. Callers also check the unread range before trusting a result.
fn result_pending(
    conn: &SqliteConn,
    row: &SqlRow,
    decoded: Option<&MissionRecord>,
    pending: Option<&CheckHistory<'_>>,
) -> Result<Option<bool>, String> {
    let id = row.text(0);
    if crate::work::mission_has_open_work(conn, id)? {
        return Ok(Some(true));
    }
    // Only a decoded position can identify unread reports. The display
    // fallback can replace a damaged cursor with zero.
    let (Some(mission), Some(check)) = (decoded, pending) else {
        return Ok(None);
    };
    let changes: Vec<_> = conn
        .query_cached(
            "SELECT seq, CASE WHEN kind='decision' THEN text END
             FROM mission_log WHERE mission_id=?1 AND seq>?2 AND typeof(seq)='integer' AND (
               (author IN ('worker','chat','vapor') AND kind IN ('problem','result'))
               OR (author='person' AND kind='message')
               OR (author='person' AND kind='decision' AND request_id IS NULL AND typeof(text)='text'))",
            &[id.into(), mission.read_to.into()],
        )?
        .iter()
        .filter(|r| r.0[1].as_str().is_none_or(AutoStop::is_logged))
        .map(|r| r.get_u64(0))
        .collect();
    Ok(check(
        manager_text(row, 19),
        StopHistory::Finished(&changes),
    ))
}

fn check_completion(
    conn: &SqliteConn,
    row: &SqlRow,
    host: &str,
    now: Secs,
    pending: Option<&CheckHistory<'_>>,
) -> Result<bool, String> {
    let decoded = mission(row).ok();
    let Some(stale) = result_pending(conn, row, decoded.as_ref(), pending)? else {
        return Ok(false);
    };
    if stale {
        let id = row.text(0);
        conn.execute_cached(
            "UPDATE missions SET done=0,status_line='',revision=revision+1 WHERE id=?1",
            &[id.into()],
        )?;
        // Another entry can still be unreadable. Retire this review before
        // returning, even when the warning has to stay.
        if notifications::unresolved(conn, &notice_key(id, LIFECYCLE))?
            .is_some_and(|r| r.content.need == Need::Review && r.result_mission() == Some(id))
        {
            withdraw_result(conn, host, id, now)?;
        }
    }
    let Some(mission) = decoded else {
        return Ok(false);
    };
    Ok(log_problem(conn, &mission)?.is_none())
}

// Older edits have no separate scope marker. In edit_in the plan, checks,
// title, and folder precede other settings. Ignore quoted edits in a task.
fn scope_change(decision: &str) -> bool {
    let mut changes = decision.split_inclusive(". ").map(str::trim_end);
    let Some(change) = changes.find(|s| *s != CHANGED_TITLE) else {
        return false;
    };
    matches!(change, REPLACED_PLAN | CLEARED_CHECKS | CHANGED_FOLDER)
        || (change.starts_with(REQUIRED_CHECKS) && change.ends_with(")."))
}

// [queue.changed] A failed stop can have unfinished work. Anchor the check
// to the Problem saved with its notice, even for edits in the same second.
fn work_after_failure(
    conn: &SqliteConn,
    id: &str,
    body: Option<&str>,
    assigned: impl FnOnce(&[String]) -> bool,
) -> Result<bool, String> {
    let Some(body) = body else { return Ok(false) };
    let stops = conn.query_cached(
        "SELECT seq FROM mission_log WHERE mission_id=?1 AND author='vapor'
           AND kind='problem' AND session_id IS NULL AND text=?2 ORDER BY seq DESC LIMIT 1",
        &[id.into(), body.into()],
    )?;
    let Some(stop) = stops.first() else {
        return Ok(false);
    };
    let seq = stop.get_u64(0);
    let mut decisions = Vec::new();
    let mut messages = std::collections::BTreeSet::new();
    for row in conn.query_cached(
        "SELECT author,kind,text FROM mission_log WHERE mission_id=?1 AND seq>?2
         AND request_id IS NULL AND (kind='brief' OR (author IN ('person','chat') AND kind='decision')
           OR (author='person' AND kind='note') OR (author='vapor' AND kind='message'))",
        &[id.into(), seq.into()],
    )? {
        let (author, kind, text) = (row.text(0), row.text(1), row.text(2));
        match kind {
            "brief" => return Ok(true),
            "decision" if scope_change(text) || (author == "person" && AutoStop::is_logged(text)) => {
                return Ok(true);
            }
            "message" => {
                messages.insert(text.to_owned());
            }
            _ => decisions.push(text.to_owned()),
        }
    }
    if !messages.is_empty() {
        let owner = vapor_proto::work::Subject::Mission(id.into()).key();
        for work in conn.query_cached(
            "SELECT id FROM work_records WHERE owner=?1 AND open=1",
            &[owner.into()],
        )? {
            if messages.contains(&open_work_message(work.get_u64(0))) {
                return Ok(true);
            }
        }
    }
    Ok(!decisions.is_empty() && assigned(&decisions))
}

fn saved_plan(conn: &SqliteConn, id: &str) -> Result<(serde_json::Value, Plan), String> {
    let rows = conn.query_cached(
        "SELECT CAST(manager AS BLOB) FROM missions WHERE id=?1",
        &[id.into()],
    )?;
    let row = rows.first().ok_or("Unreadable mission plan.")?;
    let saved: serde_json::Value =
        serde_json::from_str(manager_text(row, 0)).map_err(|e| e.to_string())?;
    let plan = saved
        .as_object()
        .ok_or("Unreadable mission plan.")?
        .get("plan")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    Ok((saved, plan))
}

// [missions.stop] Resume in the same transaction that lifts the report deadline.
// Keep the watch cursor, GitHub result, schedule, and every other limit.
fn lift_report_deadline(
    conn: &SqliteConn,
    old: &MissionRecord,
    revision: u64,
    now: Secs,
) -> Result<(), String> {
    const CHANGED: &str = "The mission changed. Open it again to check the latest report.";
    if old.status != Status::Paused || old.done || old.revision != revision {
        return Err(CHANGED.into());
    }
    let (mut saved, mut plan) = saved_plan(conn, &old.id)?;
    let wake = &saved["wake"];
    let at = plan.reported_deadline(wake["reported_at"].as_u64(), !wake["observed_at"].is_null());
    if at.is_none_or(|deadline| deadline > now) {
        return Err(CHANGED.into());
    }
    if old
        .auto_stop
        .is_some_and(|policy| policy.blocks_report_resume(&saved, now))
    {
        return Err(format!(
            "This mission also reached a stop limit. Run vapor mission show {} to review the limits before changing --until or --max-checks.",
            old.id
        ));
    }
    let review_due = saved["watches"]["objectives"]
        .as_object()
        .is_some_and(|goals| {
            goals.values().any(|goal| {
                vapor_proto::missions::objective_needs_review(
                    goal["state"].as_str().unwrap_or_default(),
                    goal["unchanged"].as_u64().unwrap_or_default(),
                )
            })
        });
    plan.report_at = None;
    let manager = saved.as_object_mut().ok_or(CHANGED)?;
    // Preserve the original watch definitions, including fields a newer
    // client may have added and omitted defaults.
    manager
        .get_mut("plan")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or(CHANGED)?
        .remove("report_at");
    let wake = manager
        .get_mut("wake")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or(CHANGED)?;
    wake.remove("reported_at");
    wake.remove("reason");
    // Discard a turn interrupted by the deadline. Its ID stays consumed.
    for key in ["turn", "queued", "before_hourly_wait"] {
        manager.remove(key);
    }
    // Run the scheduler immediately without moving a later manager review.
    // Skip missed worker ticks. A manager's investigation may have been
    // due at that exact time, even during a long pause.
    manager.insert("check_at".into(), now.into());
    if let (Some(run), Some(every)) = (old.run_at, old.every_secs)
        && manager.get("look_at").and_then(serde_json::Value::as_u64) == Some(run)
        && !review_due
    {
        manager.insert("look_at".into(), next_run(run, every, now).into());
    }
    if let Some(count) = manager
        .get("turns")
        .and_then(|turns| turns.get("planned"))
        .and_then(serde_json::Value::as_u64)
    {
        manager.insert("turns".into(), serde_json::json!(plan.turns(count)));
    }
    conn.execute_cached(
        "UPDATE missions SET manager=?2 WHERE id=?1",
        &[old.id.as_str().into(), saved.to_string().into()],
    )?;
    Ok(())
}

// [missions.chat] Offer only stop policies that the approved plan permits.
fn check_plan_stop(plan: &Plan, policy: Option<StopPolicy>) -> Result<(), String> {
    if policy.is_some() && plan.watches.as_ref().is_some_and(|w| w.maintain) {
        return Err("Choose a standing mission or automatic completion.".into());
    }
    Ok(())
}

fn check_stop_policy(policy: StopPolicy, now: Secs) -> Result<(), String> {
    if policy.max_checks == Some(0) {
        return Err("An auto-stop check limit must be at least 1.".into());
    }
    if policy.until.is_some_and(|at| at <= now) {
        return Err("An auto-stop deadline must be in the future.".into());
    }
    Ok(())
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

/// The text as a title: one line, and not too long.
fn one_line(text: &str) -> String {
    let words: Vec<_> = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect();
    let line = words.join(" ");
    let end = line.char_indices().nth(vapor_notify::record::MAX_TITLE);
    end.map_or(line.clone(), |(end, _)| line[..end].into())
}

fn mission_review(
    conn: &SqliteConn,
    host: &str,
    key: &str,
    title: String,
    body: String,
    now: Secs,
    mission: Option<&str>,
) -> Result<(), String> {
    let content = Content {
        need: Need::Review,
        origin: Origin {
            how: How::Declared,
            signal: if mission.is_some() {
                "mission"
            } else {
                "upgrade"
            }
            .into(),
        },
        urgency: Urgency::Active,
        title,
        body: Some(body),
        detail: None,
        request: Some(Request {
            answer: None,
            actions: vec![RequestAction {
                id: "dismiss".into(),
                label: "Dismiss".into(),
                surfaces: Vec::new(),
            }],
            answer_path: AnswerPath::Mailbox,
            expires: None,
        }),
        group: None,
        refs: Refs {
            mission: mission.map(str::to_owned),
            ..Refs::default()
        },
    };
    content.check()?;
    let id = notifications::fresh_id()?;
    notifications::open_in(conn, &by_vapor(host, now), &id, key, content).map(drop)
}

/// The single-line preview of a manager's question or notice.
pub fn notification_title(text: &str) -> String {
    const TITLE: usize = vapor_notify::record::MAX_TITLE;
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > TITLE {
        line.chars().take(TITLE - 1).chain(['…']).collect()
    } else {
        line
    }
}

impl NewQuestion {
    /// Says what is wrong with a question before anything is stored.
    pub fn check(&self) -> Result<(), String> {
        self.content("m").check()?;
        vapor_notify::record::check_key(&question_key("m", &self.key))
    }

    fn content(&self, mission: &str) -> Content {
        let title = notification_title(&self.question);
        // The person may answer open questions in their own words. Fixed-choice bound prompts
        // (`auto-stop-limit`) only offer explicit choices so free text cannot wedge the mission.
        let fixed_choice = self.key == "auto-stop-limit" && !self.choices.is_empty();
        let (kind, actions) = if fixed_choice {
            (AnswerKind::Choice, vec![("choose", "Choose")])
        } else {
            let mut actions = vec![("reply", "Reply"), ("dismiss", "Dismiss")];
            let kind = if self.choices.is_empty() {
                AnswerKind::Text
            } else {
                actions.insert(0, ("choose", "Choose"));
                AnswerKind::Choice
            };
            (kind, actions)
        };
        Content {
            need: Need::Question,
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
                expires: self
                    .expires
                    .map(|at| Timestamp::from_millis(at.saturating_mul(1000))),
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

impl NewNotice {
    fn request(&self) -> Request {
        let (answer, actions) = if self.choices.len() >= vapor_notify::record::MIN_OPTIONS {
            (
                Some(Answer {
                    kind: AnswerKind::Choice,
                    options: self.choices.clone(),
                }),
                vec![RequestAction {
                    id: "choose".into(),
                    label: "Choose".into(),
                    surfaces: Vec::new(),
                }],
            )
        } else {
            (
                None,
                vec![RequestAction {
                    id: "dismiss".into(),
                    label: "Dismiss".into(),
                    surfaces: Vec::new(),
                }],
            )
        };
        Request {
            answer,
            actions,
            answer_path: AnswerPath::Mailbox,
            expires: None,
        }
    }

    fn content(&self, mission: &str) -> Content {
        const BODY: usize = vapor_notify::record::MAX_BODY;
        let title = notification_title(&self.title);
        // [missions.stop] A finished brief needs no answer. Keep scheduled
        // progress reports and failures separate even when choices are empty.
        let finished = self.key == LIFECYCLE && !self.failed;
        // A long result must not prevent the transaction from pausing the mission.
        let (body, detail) = if self.body.chars().count() > BODY {
            let preview = self.body.chars().take(BODY - 1).chain(['…']).collect();
            let hint = format!("Run vapor mission show {mission} to read the full result.");
            (Some(preview), Some(hint))
        } else {
            (
                (!self.body.trim().is_empty()).then(|| self.body.clone()),
                None,
            )
        };
        Content {
            need: if self.failed {
                Need::Error
            } else {
                Need::Review
            },
            origin: Origin {
                how: How::Declared,
                signal: "manager".into(),
            },
            urgency: if finished {
                Urgency::Passive
            } else {
                Urgency::Active
            },
            title,
            body,
            detail,
            request: (!finished).then(|| self.request()),
            group: None,
            refs: Refs {
                mission: Some(mission.into()),
                ..Refs::default()
            },
        }
    }
}

fn open_notice(
    conn: &SqliteConn,
    host: &str,
    mission: &str,
    new: &NewNotice,
    now: Secs,
) -> Result<(), String> {
    let key = notice_key(mission, &new.key);
    vapor_notify::record::check_key(&key)?;
    let content = new.content(mission);
    content.check()?;
    let id = notifications::fresh_id()?;
    notifications::open_in(conn, &by_vapor(host, now), &id, &key, content).map(drop)
}

fn clear_notices(conn: &SqliteConn, host: &str, id: &str, now: Secs) -> Result<(), String> {
    let prefix = notice_key(id, "");
    for row in conn.query_cached(
        "SELECT key FROM notifications
         WHERE mission=?1 AND state<>'resolved' AND substr(key,1,length(?2))=?2",
        &[id.into(), prefix.as_str().into()],
    )? {
        notifications::clear_in(conn, &by_vapor(host, now), row.text(0))?;
    }
    Ok(())
}

fn set_auto_stop(conn: &SqliteConn, id: &str, policy: Option<StopPolicy>) -> Result<(), String> {
    match policy {
        Some(policy) => conn.execute_cached(
            "INSERT OR REPLACE INTO mission_auto_stop(mission_id,max_checks,until_secs)
             VALUES(?1,?2,?3)",
            &[
                id.into(),
                or_null(policy.max_checks.map(u64::from)),
                or_null(policy.until),
            ],
        ),
        None => conn.execute_cached(
            "DELETE FROM mission_auto_stop WHERE mission_id=?1",
            &[id.into()],
        ),
    }
    .map(drop)
}

/// Writes how a mission's question ended into the mission's log. The caller's transaction
/// also closes the question, so an answer can't be lost between the two.
pub(crate) fn settled(
    conn: &SqliteConn,
    host: &str,
    question: &NotificationRow,
    now: Timestamp,
) -> Result<(), String> {
    let content = &question.content;
    let (Some(id), Some(end)) = (&content.refs.mission, &question.life.resolution) else {
        return Ok(());
    };
    let Some(status) = stored_status(conn, id)? else {
        return Ok(());
    };
    let now_secs = now.millis() / 1000;
    if content.origin.signal == "mission_edit" && question.key == format!("mission/{id}/edit") {
        return proposal::settle(conn, id, question, end, now_secs);
    }
    let notice_prefix = notice_key(id, "");
    if question.key.starts_with(&notice_prefix) {
        if question.result_mission().is_some()
            && end.reason == Reason::Answered
            && end.action.as_deref() == Some("choose")
            && end.value.as_ref().and_then(serde_json::Value::as_str) == Some("Archive")
            && status == "paused"
        {
            proposal::withdraw(conn, id, now_secs)?;
            withdraw_all(conn, host, id, now_secs)?;
            conn.execute_cached(
                "UPDATE missions SET status='archived',check_at=NULL,busy=1,updated=?2
                 WHERE id=?1",
                &[id.as_str().into(), now_secs.into()],
            )?;
            notice::withdraw(conn, host, id, now_secs)?;
            note(conn, id, "Archived.", now_secs)?;
        }
        return Ok(());
    }
    if content.need != Need::Question {
        return Ok(());
    }
    let Some((author, kind, answer)) = ending(end) else {
        return Ok(());
    };
    let new = NewEntry {
        author,
        kind,
        text: answer_entry(question, &answer),
        session: content.refs.session.clone(),
        key: Some(question.id.clone()),
    };
    append_report(conn, host, id, &new, new.key.clone(), now_secs).map(drop)
}

// [queue.answer-once] [missions.turn] A worker's decision can outlive the
// worker. Keep its identity in the text. Only manager questions have a
// structured answer key in unread().
fn answer_entry(question: &NotificationRow, answer: &str) -> String {
    let content = &question.content;
    if question.decision().is_none() {
        let asked = content.body.as_ref().unwrap_or(&content.title);
        return format!("{asked}\n\n{answer}");
    }
    let key = question.key.rsplit('/').next().unwrap_or_default();
    let revision = content
        .detail
        .as_deref()
        .and_then(|detail| detail.lines().next_back())
        .unwrap_or_default();
    let mut text = format!(
        "Decision {key} · {} · {revision}\n{}",
        question.id, content.title
    );
    let result = format!("\n\nThis decision grants no permission.\n{answer}");
    if let Some(body) = &content.body {
        // The manager reads up to 1,200 bytes of an older log entry.
        // Shorten only the background, never the person's answer.
        text.push('\n');
        let room = 1_200usize.saturating_sub(text.len() + result.len());
        if body.len() > room {
            text.push_str(&body[..body.floor_char_boundary(room.saturating_sub('…'.len_utf8()))]);
            text.push('…');
        } else {
            text.push_str(body);
        }
    }
    text.push_str(&result);
    text
}

/// Who ended a question, and how the log says it. Absent when somebody took it back, because
/// whoever did that knows why.
fn ending(end: &Resolution) -> Option<(Author, EntryKind, String)> {
    Some(match (end.reason, end.action.as_deref()) {
        (Reason::Answered, Some("dismiss")) => {
            (Author::Person, EntryKind::Answer, NO_ANSWER.into())
        }
        (Reason::Answered, _) => (
            Author::Person,
            EntryKind::Answer,
            format!("{ANSWER}{}", words(end)),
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

fn set_limit(conn: &SqliteConn, id: &str, fuel: Option<u32>) -> Result<(), String> {
    match fuel {
        Some(fuel) => conn.execute_cached(
            "INSERT OR REPLACE INTO mission_limits(mission_id,fuel) VALUES(?1,?2)",
            &[id.into(), u64::from(fuel).into()],
        ),
        None => conn.execute_cached(
            "DELETE FROM mission_limits WHERE mission_id=?1",
            &[id.into()],
        ),
    }
    .map(drop)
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
        self.read(|conn| conn.with_snapshot(work))
    }

    fn write_missions<T>(
        &self,
        work: impl FnOnce(&SqliteConn) -> Result<T, String>,
    ) -> Result<T, String> {
        self.write_tx(work)
    }

    /// [queue.changed] Older daemons could leave a result open after an edit
    /// or queue work on a stopped mission. The manager checks assignments
    /// and which entries past its cursor it already read.
    /// A decoder can return None to keep an uncertain success under review.
    pub fn reconcile_mission_results<T: Into<Option<bool>>>(
        &self,
        host: &str,
        now: Secs,
        pending: impl Fn(&str, StopHistory<'_>) -> T,
    ) -> Result<(), String> {
        let checked = |saved: &str, history: StopHistory<'_>| -> Option<bool> {
            pending(saved, history).into()
        };
        self.write_missions(|conn| {
            // A paused manager never turns the page. Check every report and reset past
            // its cursor, even when the person already dismissed the notice.
            for row in conn.query_cached(
                &format!("SELECT {COLUMNS},{CHECKING} FROM missions WHERE status='paused' AND done=1"),
                &[],
            )? {
                if check_completion(conn, &row, host, now, Some(&checked))? {
                    if row.get_i64(24) != 0 {
                        conn.execute_cached(
                            "DELETE FROM mission_read_failures WHERE mission_id=?1 AND since<0",
                            &[row.text(0).into()],
                        )?;
                    }
                } else {
                    // Suppress the review immediately. Only the first supervisor
                    // observation starts the warning timer. Preserve a running
                    // timer and any dismissal across further restarts.
                    conn.execute_cached(
                        "INSERT OR IGNORE INTO mission_read_failures(mission_id,since) VALUES(?1,-1)",
                        &[row.text(0).into()],
                    )?;
                }
            }
            for row in conn.query_cached(
                "SELECT n.key,CAST(m.manager AS BLOB) FROM notifications n
                 LEFT JOIN missions m ON n.mission=m.id WHERE n.state<>'resolved'
                 AND n.signal='manager' AND n.session IS NULL AND n.mission IS NOT NULL
                 AND n.need IN ('review','error')",
                &[],
            )? {
                let Some(result) = notifications::unresolved(conn, row.text(0))? else {
                    continue;
                };
                let Some(id) = result.result_mission() else {
                    continue;
                };
                // [missions.stop] Older versions asked whether to archive a
                // completed brief. Clear that request without choosing an answer.
                if (result.content.need == Need::Review && result.content.counts())
                    || result.stale_mission_result(conn)?
                    || (result.content.need == Need::Error
                        && work_after_failure(
                            conn,
                            id,
                            result.content.body.as_deref(),
                            |decisions| {
                                checked(manager_text(&row, 1), StopHistory::Failed(decisions)) == Some(true)
                            },
                        )?)
                {
                    withdraw_result(conn, host, id, now)?;
                }
            }
            Ok(())
        })
    }

    /// Looks up a start by its original key, even if the folder has since moved.
    pub fn mission_started_by(&self, key: &str) -> Result<Option<MissionRecord>, String> {
        self.read_missions(|conn| started_by(conn, &start_key(key)))
    }

    /// Starts a mission, or returns the one that this key started before. The flag says
    /// whether it is new.
    pub fn create_mission(
        &self,
        new: &NewMission,
        now: Secs,
    ) -> Result<(MissionRecord, bool), String> {
        self.create_mission_with_schedule(new, now, None)
    }

    /// Commit the schedule with the brief. A crash or a competing start must
    /// never let a worker run with the defaults of an unscheduled mission.
    pub fn create_mission_with_schedule(
        &self,
        new: &NewMission,
        now: Secs,
        schedule: Option<Shepherd>,
    ) -> Result<(MissionRecord, bool), String> {
        self.create_mission_with_checks(new, now, schedule, &[])
    }

    /// [missions.start-once] A mission cannot start between saving the brief and its checks.
    pub fn create_mission_with_checks(
        &self,
        new: &NewMission,
        now: Secs,
        schedule: Option<Shepherd>,
        pins: &[Requirement],
    ) -> Result<(MissionRecord, bool), String> {
        self.create_mission_with_plan(new, now, schedule, pins, None)
    }

    /// Install the wake rule, spending limits and brief in one transaction.
    pub fn create_mission_with_plan(
        &self,
        new: &NewMission,
        now: Secs,
        schedule: Option<Shepherd>,
        pins: &[Requirement],
        launch: Option<&Launch>,
    ) -> Result<(MissionRecord, bool), String> {
        if let Some(settings) = launch {
            settings.check(now)?;
            check_plan_stop(&settings.plan, new.auto_stop)?;
            if let Some(watches) = &settings.plan.watches
                && new.by != Author::Person
                && watches.sources.values().any(|source| source.person_only())
            {
                return Err("Set up these observations from your own terminal.".into());
            }
            if schedule.is_some() {
                return Err("Choose one schedule for a mission.".into());
            }
        }
        if !pins.is_empty() && new.by != Author::Person {
            return Err("Only the person can require project checks.".into());
        }
        if let Some(plan) = schedule {
            plan.check()?;
        }
        check_title(&new.title)?;
        check_brief(&new.brief)?;
        check_folder(&new.folder)?;
        if let Some(policy) = new.auto_stop {
            check_stop_policy(policy, now)?;
        }
        let key = start_key(&new.key);
        self.write_missions(|conn| {
            if let Some(mission) = started_by(conn, &key)? {
                return Ok((mission, false));
            }
            let first_check = now.saturating_add(FIRST_CHECK_SECS);
            let first_check = new
                .auto_stop
                .and_then(|p| p.until)
                .map_or(first_check, |until| first_check.min(until));
            let id = conn
                .query_cached(
                    "INSERT INTO missions(id,title,brief,folder,status,check_at,max_workers,created,updated)
                     VALUES('m-'||lower(hex(randomblob(4))),?1,?2,?3,'active',?4,?5,?6,?6) RETURNING id",
                    &[
                        new.title.trim().into(),
                        new.brief.as_str().into(),
                        new.folder.as_str().into(),
                        first_check.into(),
                        u64::from(MAX_WORKERS).into(),
                        now.into(),
                    ],
                )?
                .first()
                .ok_or("The mission wasn't stored.")?
                .get_string(0);
            if let Some(plan) = schedule {
                conn.execute_cached(
                    "UPDATE missions SET check_at=?2,run_at=?2,every_secs=?3,max_workers=?4,models=?5 WHERE id=?1",
                    &[
                        id.as_str().into(),
                        now.into(),
                        plan.every_secs.into(),
                        u64::from(Shepherd::WORKERS).into(),
                        serde_json::to_string(&[plan.model]).map_err(|e| e.to_string())?.into(),
                    ],
                )?;
                conn.execute_cached(
                    "INSERT INTO mission_efforts(mission_id,effort) VALUES(?1,?2)",
                    &[id.as_str().into(), Shepherd::EFFORT.name().into()],
                )?;
            }
            if let Some(settings) = launch {
                let (every, run_at) = match settings.schedule {
                    Some(Schedule::Every { secs, next }) => (Some(secs), Some(next)),
                    _ => (None, None),
                };
                // [missions.start-once] An earlier bound wakes the scheduler
                // without changing the manager's first scheduled review.
                let look = run_at.unwrap_or(first_check);
                let check = settings.plan.report_at.into_iter()
                    .chain(new.auto_stop.and_then(|p| p.until)).fold(look, Secs::min);
                let mut saved = serde_json::json!({"turns": settings.plan.turns(0),"plan":settings.plan,"look_at":look,"check_at":check});
                if settings.plan.watches.is_some(){
                    saved["watches"]=serde_json::json!({"approved_folder":new.folder});
                }
                conn.execute_cached(
                    "UPDATE missions SET manager=?2,check_at=?3,every_secs=?4,run_at=?5 WHERE id=?1",
                    &[id.as_str().into(), saved.to_string().into(), check.into(), or_null(every), or_null(run_at)],
                )?;
                if settings.limit.is_some() {
                    set_limit(conn, &id, settings.limit)?;
                }
            }
            if !pins.is_empty() {
                set_checks(conn, &id, pins)?;
            }
            if new.auto_stop.is_some() {
                set_auto_stop(conn, &id, new.auto_stop)?;
            }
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
        self.linked_missions(id, lines, |_| Vec::new())
    }

    /// [missions.stop] Read both ends of each handoff at one revision
    /// of the database. Only the requested mission needs its log.
    pub fn linked_missions(
        &self,
        id: Option<&str>,
        lines: usize,
        links: impl FnOnce(&str) -> Vec<String>,
    ) -> Result<Vec<Listed>, String> {
        let lines = i64::try_from(lines).unwrap_or(i64::MAX);
        self.read_missions(|conn| {
            let mut listed = conn
                .query_cached(
                    &format!(
                        "SELECT {COLUMNS},{CHECKING} FROM missions WHERE ?1 IS NULL OR id=?1
                     ORDER BY updated DESC,id"
                    ),
                    &[id.map(str::to_owned).into()],
                )?
                .iter()
                .map(|row| {
                    let (mission, readable) = checked_record(conn, row)?;
                    Ok(Listed {
                        incomplete: !readable,
                        reports: if readable {
                            latest_reports(conn, &mission, manager_text(row, 19))?
                        } else {
                            Vec::new()
                        },
                        log: entries(conn, &mission.id, mission.last_line, lines)?,
                        manager: manager_text(row, 19).to_owned(),
                        mission,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            if id.is_some()
                && let Some(first) = listed.first()
            {
                for other in links(&first.manager) {
                    if let Some(row) = conn
                        .query_cached(
                            &format!("SELECT {COLUMNS},{CHECKING} FROM missions WHERE id=?1"),
                            &[other.into()],
                        )?
                        .first()
                    {
                        listed.push(Listed {
                            incomplete: false,
                            reports: Vec::new(),
                            mission: listed_record(conn, row)?,
                            manager: manager_text(row, 19).into(),
                            log: Vec::new(),
                        });
                    }
                }
            }
            Ok(listed)
        })
    }

    /// Every mission, the one that changed last first.
    pub fn mission_records(&self) -> Result<Vec<MissionRecord>, String> {
        self.read_missions(|conn| {
            conn.query_cached(
                &format!("SELECT {COLUMNS},{CHECKING} FROM missions ORDER BY updated DESC,id"),
                &[],
            )?
            .iter()
            .map(|row| listed_record(conn, row))
            .collect()
        })
    }

    pub fn mission_record(&self, id: &str) -> Result<Option<MissionRecord>, String> {
        self.read_missions(|conn| find(conn, id))
    }

    pub fn mission_reviewable(&self, id: &str, fence: Option<&Fence>) -> Result<bool, String> {
        self.read_missions(|conn| reviewable(conn, id, fence))
    }

    /// [missions.wait] Read the peer and any hold in one snapshot. Displaying
    /// a pause while the log is unreadable must not fire a watch for a pause.
    /// When the startup write failed, check the evidence without changing it.
    pub fn observed_mission(
        &self,
        id: &str,
        recovering: Option<&CheckHistory<'_>>,
    ) -> Result<Option<Listed>, String> {
        self.read_missions(|conn| {
            let rows = conn.query_cached(
                &format!("SELECT {COLUMNS},{CHECKING} FROM missions WHERE id=?1"),
                &[id.into()],
            )?;
            let Some(row) = rows.first() else {
                return Ok(None);
            };
            let (mut mission, problem) = inspect(conn, row)?;
            if problem.is_some() || row.get_i64(24) != 0 {
                return Ok(None);
            }
            if mission.status == Status::Paused && mission.done && recovering.is_some() {
                let Some(stale) = result_pending(conn, row, Some(&mission), recovering)? else {
                    return Ok(None);
                };
                mission.done = !stale;
            }
            Ok(Some(Listed {
                incomplete: false,
                reports: Vec::new(),
                mission,
                manager: manager_text(row, 19).to_owned(),
                log: Vec::new(),
            }))
        })
    }

    /// The newest entries of a mission's log, in the order they were written.
    pub fn mission_log(&self, id: &str, limit: usize) -> Result<Vec<Entry>, String> {
        self.mission_log_through(id, i64::MAX as u64, limit)
    }

    /// New entries cannot move the boundary of a page already being read.
    pub fn mission_log_through(
        &self,
        id: &str,
        through: u64,
        limit: usize,
    ) -> Result<Vec<Entry>, String> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.read_missions(|conn| entries(conn, id, through.min(i64::MAX as u64), limit))
    }

    /// Keep the turn's unread entries fixed even if someone wrote while the client started.
    /// Fill any remaining space with earlier context.
    pub fn mission_turn_log(
        &self,
        seen: &Managed,
        through: u64,
        context: usize,
    ) -> Result<Vec<Entry>, String> {
        // A newer result from the same worker can displace one beyond the page.
        let mission = &seen.mission;
        let snapshot;
        let page = if through < mission.last_line
            && through.saturating_sub(mission.read_to) > UNREAD as u64
        {
            snapshot = self.read_missions(|conn| unread(conn, mission, through))?;
            snapshot.as_slice()
        } else {
            let end = seen.unread.partition_point(|e| e.seq <= through);
            &seen.unread[..end]
        };
        let older = context.saturating_sub(page.len());
        let mut log = if older == 0 {
            Vec::new()
        } else {
            let limit = i64::try_from(older).unwrap_or(i64::MAX);
            self.read_missions(|conn| entries(conn, &mission.id, mission.read_to, limit))?
        };
        log.extend_from_slice(page);
        Ok(log)
    }

    /// Adds an entry and returns its number. The manager reads it on its next turn.
    pub fn add_to_mission(&self, id: &str, new: &NewEntry, now: Secs) -> Result<u64, String> {
        // The daemon supplies the author and session. Only Vapor may use its own
        // keys here. A caller can put anything in a key, including slashes.
        let key = match (&new.author, &new.key) {
            (Author::Vapor, _) | (_, None) => new.key.clone(),
            (_, Some(key)) => Some(
                serde_json::to_string(&("log", &new.session, key)).map_err(|e| e.to_string())?,
            ),
        };
        self.write_missions(|conn| {
            get(conn, id)?;
            append_report(conn, &self.device.host, id, new, key, now)
        })
    }

    /// A wrapper confirmed the person's choice. The menu may contain secrets,
    /// so only the decision and the session that asked belong in the log.
    pub fn mission_permission(&self, session: &str, allow: bool, now: Secs) -> Result<(), String> {
        self.write_missions(|conn| {
            let Some(id) = of_session(conn, session)? else {
                return Ok(());
            };
            // A closed worker also leaves a personal decision with a session.
            // Mark permissions separately. Each append advances the revision
            // in this transaction, even for two choices in the same second.
            let rows = conn.query_cached(
                "SELECT revision FROM missions WHERE id=?1",
                &[id.as_str().into()],
            )?;
            let Some(mission) = rows.first() else {
                return Ok(());
            };
            let who = vapor_proto::missions::short_name(&id, session).unwrap_or("this session");
            let choice = if allow { "allowed" } else { "rejected" };
            let decision = NewEntry {
                author: Author::Person,
                kind: EntryKind::Decision,
                text: format!("The person {choice} the permission request from {who}."),
                session: Some(session.into()),
                key: Some(format!("permission/{}", mission.get_u64(0))),
            };
            append(conn, &id, &decision, now).map(drop)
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
        Self::validate_edit(edit, now)?;
        self.write_missions(|conn| {
            Self::edit_in(conn, id, edit, by, session, (&self.device.host, now), None)
        })
    }

    /// A person pinned definitions outside the write transaction. A concurrent
    /// folder or settings change must not apply those definitions elsewhere.
    pub fn edit_mission_checks(
        &self,
        base: &MissionRecord,
        edit: &Edit,
        pins: &[Requirement],
        now: Secs,
    ) -> Result<MissionRecord, String> {
        Self::validate_edit(edit, now)?;
        self.write_missions(|conn| {
            if get(conn, &base.id)?.revision != base.revision {
                return Err("The mission changed. Read it again before setting its checks.".into());
            }
            Self::edit_in(
                conn,
                &base.id,
                edit,
                Author::Person,
                None,
                (&self.device.host, now),
                Some(pins),
            )
        })
    }

    fn validate_edit(edit: &Edit, now: Secs) -> Result<(), String> {
        edit.title.as_deref().map(check_title).transpose()?;
        edit.brief.as_deref().map(check_brief).transpose()?;
        edit.folder.as_deref().map(check_folder).transpose()?;
        if edit.max_workers.is_some_and(|n| !(1..=16).contains(&n)) {
            return Err("A mission has 1 to 16 workers.".into());
        }
        if edit.limit == Some(Limit::Fuel(0)) {
            return Err("A limit is at least 1 fuel. To stop a mission, pause it.".into());
        }
        if let Some(Schedule::Every { secs, next }) = edit.schedule
            && (!(60..=366 * 86_400).contains(&secs) || next <= now)
        {
            return Err(
                "A schedule repeats every minute to every year, from a time to come.".into(),
            );
        }
        if let Some(AutoStop::WhenDone { max_checks, until }) = edit.auto_stop {
            if max_checks == Some(Bound::Set(0)) {
                return Err("An auto-stop check limit must be at least 1.".into());
            }
            if matches!(until, Some(Bound::Set(at)) if at <= now) {
                return Err("An auto-stop deadline must be in the future.".into());
            }
        }
        Ok(())
    }

    fn edit_in(
        conn: &SqliteConn,
        id: &str,
        edit: &Edit,
        by: Author,
        session: Option<&str>,
        (host, now): (&str, Secs),
        pins: Option<&[Requirement]>,
    ) -> Result<MissionRecord, String> {
        let old = get(conn, id)?;
        let title = edit.title.as_deref().unwrap_or(&old.title).trim();
        let folder = edit.folder.as_deref().unwrap_or(&old.folder);
        let move_pinned = old.checks.is_some() && folder != old.folder;
        if move_pinned && pins.is_none() {
            return Err("To move this mission, set --require-checks for its new folder or use --clear-checks.".into());
        }
        match (&edit.require_checks, pins) {
            (None, None) => {}
            (Some(ids), Some(pins))
                if by == Author::Person
                    && session.is_none()
                    && ids.iter().eq(pins.iter().map(|p| &p.id)) => {}
            _ => return Err("Only the person can set the required project checks.".into()),
        }
        let max_workers = edit.max_workers.unwrap_or(old.max_workers);
        let models = edit.models.as_ref().unwrap_or(&old.models);
        let limit = edit.limit.map_or(old.limit, Limit::fuel);
        let auto_stop = edit
            .auto_stop
            .map_or(old.auto_stop, |change| change.apply(old.auto_stop));
        if by != Author::Person && edit.limit.is_some_and(|new| new.raises(old.limit)) {
            return Err("Only the person can raise a mission's limit or take it away.".into());
        }
        if by != Author::Person && edit.auto_stop.is_some_and(|new| new.loosens(old.auto_stop)) {
            return Err("Only the person can turn auto-stop off or relax its bounds.".into());
        }
        let brief = edit.brief.as_ref().filter(|b| **b != old.brief);
        let (every, run_at) = match edit.schedule {
            Some(Schedule::Every { secs, next }) => (Some(secs), Some(next)),
            Some(Schedule::Off) => (None, None),
            None => (old.every_secs, old.run_at),
        };

        // A retry reads the new revision. The log tells it which decisions
        // came after the manager started, even if someone undid an edit.
        let mut changes = Vec::new();
        let moved = folder != old.folder;
        let scope_changed = moved || brief.is_some();
        let mut plan_changed = false;
        if edit.plan.is_some()
            || edit.schedule.is_some()
            || edit.limit.is_some()
            || edit.auto_stop.is_some()
            || scope_changed
        {
            let (mut saved, prior) = saved_plan(conn, id)?;
            let object = saved.as_object_mut().ok_or("Unreadable mission plan.")?;
            let needs_binding = prior.watches.is_some()
                && object
                    .get("watches")
                    .and_then(|w| w["approved_folder"].as_str())
                    != Some(old.folder.as_str());
            if (moved || needs_binding) && prior.watches.is_some() && edit.plan.is_none() {
                return Err(
                    "When moving a watched mission, replace the plan for its new folder.".into(),
                );
            }
            let next = edit.plan.as_ref().unwrap_or(&prior);
            plan_changed = next != &prior || needs_binding;
            let reset_watches = needs_binding
                || next.watches != prior.watches
                || scope_changed && (object.contains_key("watches") || next.watches.is_some());
            check_plan_stop(next, auto_stop)?;
            if let Some(plan) = &edit.plan {
                if by != Author::Person || session.is_some() {
                    return Err("Only the person can replace a mission plan.".into());
                }
                plan.check(now, every.is_some(), limit)?;
                if plan_changed {
                    if plan.notify_only {
                        findings::check_notify_only(object)?;
                    }
                    object.insert("plan".into(), serde_json::json!(plan));
                    object.remove("pace");
                    object.remove("wake");
                    changes.push(REPLACED_PLAN);
                }
            } else if edit.schedule.is_some()
                && (prior.judge && every.is_none() || prior.github_run.is_some() && every.is_some())
            {
                return Err("Replace the mission plan before changing its wake source.".into());
            }
            // [missions.turn] Reset observations with their scope. Pacing and deadline
            // changes alone must preserve pending waits and consumed signals.
            if plan_changed || reset_watches {
                object.remove("turn");
                object.remove("queued");
                object.remove("look_at");
                if reset_watches {
                    // Changing the brief resets observations. Keep the fact
                    // that this plan already paused for its report.
                    if prior.watches.is_some()
                        && let Some(wake) = object.remove("wake")
                        && !plan_changed
                        && old.status == Status::Paused
                        && let Some(at) = wake["reported_at"].as_u64()
                        && prior.reported_deadline(Some(at), false).is_some()
                    {
                        object.insert("wake".into(), serde_json::json!({"reported_at":at}));
                    }
                    object.remove("watches");
                    let mut state = serde_json::json!({"ignore_through":old.last_line});
                    if next.watches.is_some() {
                        state["armed_at"] = now.into();
                        state["approved_folder"] = folder.into();
                    }
                    object.insert("watches".into(), state);
                }
                let count = match object.get("turns") {
                    Some(value) => {
                        vapor_proto::missions::TurnCount::read(value).map_err(|e| e.to_string())?
                    }
                    None => 0,
                };
                let previous_watched = object
                    .get("turns")
                    .is_some_and(|t| t.get("watched").is_some());
                let opening = object
                    .get("turns")
                    .is_some_and(|t| t.get("scaling").is_some());
                let turns = if object.contains_key("follow_up") {
                    vapor_proto::missions::TurnCount::FollowUp { follow_up: count }
                } else if opening {
                    vapor_proto::missions::TurnCount::Scaling { scaling: count }
                } else if object.contains_key("findings") {
                    vapor_proto::missions::TurnCount::Findings { findings: count }
                } else if !reset_watches && previous_watched {
                    vapor_proto::missions::TurnCount::Watched { watched: count }
                } else {
                    next.turns(count)
                };
                object.insert("turns".into(), serde_json::json!(turns));
            }
            // Do not let the old headline return when an hourly wait ends.
            // A display change alone cannot discard an in-flight turn.
            if scope_changed {
                object.remove("review");
                object.remove("before_hourly_wait");
            }
            if plan_changed || reset_watches || scope_changed {
                conn.execute_cached(
                    "UPDATE missions SET manager=?2 WHERE id=?1",
                    &[id.into(), saved.to_string().into()],
                )?;
            }
        }
        let previous = old
            .checks
            .as_ref()
            .map_or(&[][..], |c| c.required.as_slice());
        let checks_changed = move_pinned || pins.is_some_and(|p| p != previous);
        let check_words;
        let changed_pins = pins.filter(|_| checks_changed);
        if let Some(pins) = changed_pins {
            check_words = if pins.is_empty() {
                CLEARED_CHECKS.into()
            } else {
                let ids = pins
                    .iter()
                    .map(|pin| pin.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{REQUIRED_CHECKS}{ids}).")
            };
            changes.push(check_words.as_str());
        }
        if title != old.title {
            changes.push(CHANGED_TITLE);
        }
        if folder != old.folder {
            changes.push(CHANGED_FOLDER);
        }
        if (every, run_at) != (old.every_secs, old.run_at) {
            changes.push(CHANGED_SCHEDULE);
        }
        if max_workers != old.max_workers {
            changes.push(CHANGED_WORKER_LIMIT);
        }
        if models != &old.models {
            changes.push(CHANGED_MODELS);
        }
        let words;
        if limit != old.limit {
            words = limit.map_or(Limit::Off, Limit::Fuel).logged();
            changes.push(&words);
            set_limit(conn, id, limit)?;
        }
        let stop_words;
        if auto_stop != old.auto_stop {
            stop_words = AutoStop::logged_policy(auto_stop);
            changes.push(&stop_words);
            set_auto_stop(conn, id, auto_stop)?;
        }
        if changes.is_empty() && brief.is_none() {
            return Ok(old);
        }
        proposal::withdraw(conn, id, now)?;
        let log = |kind, text| {
            append(
                conn,
                id,
                &NewEntry {
                    author: by.clone(),
                    kind,
                    text,
                    session: session.map(str::to_owned),
                    key: None,
                },
                now,
            )
        };
        if !changes.is_empty() {
            log(EntryKind::Decision, changes.join(" "))?;
        }
        if let Some(brief) = brief {
            log(EntryKind::Brief, brief.clone())?;
        }
        let reset_stop = by == Author::Person && auto_stop != old.auto_stop;
        let reconsider =
            scope_changed || checks_changed || plan_changed || (reset_stop && old.done);
        let check_at = old.check_at.map(|at| {
            let at = if reconsider { now } else { at };
            let at = run_at.map_or(at, |run| at.min(run));
            auto_stop
                .and_then(|p| p.until)
                .map_or(at, |until| at.min(until))
        });
        // Release the old pins for a move and install the new ones after
        // the folder changes. A rollback always keeps the original pair.
        if move_pinned {
            set_checks(conn, id, &[])?;
        }
        conn.execute_cached(
                "UPDATE missions SET title=?2,brief=?3,folder=?4,every_secs=?5,run_at=?6,
                     check_at=?7,max_workers=?8,models=?9,done=CASE WHEN ?10 THEN 0 ELSE done END,
                     status_line=CASE WHEN ?12 OR (?10 AND done) THEN '' ELSE status_line END,
                     revision=revision+1,
                     brief_revision=CASE WHEN ?10 THEN revision+1 ELSE brief_revision END,
                     updated=CASE WHEN status='archived' THEN updated ELSE max(updated,?11) END WHERE id=?1",
                &[
                    id.into(),
                    title.into(),
                    edit.brief.as_deref().unwrap_or(&old.brief).into(),
                    folder.into(),
                    or_null(every),
                    or_null(run_at),
                    or_null(check_at),
                    u64::from(max_workers).into(),
                    serde_json::to_string(models)
                        .map_err(|e| e.to_string())?
                        .into(),
                    reconsider.into(),
                    now.into(),
                    scope_changed.into(),
                ],
            )?;
        if reconsider {
            notice::withdraw(conn, host, id, now)?;
        }
        if reconsider || reset_stop {
            withdraw_result(conn, host, id, now)?;
        }
        if let Some(pins) = changed_pins {
            set_checks(conn, id, pins)?;
        }
        get(conn, id)
    }

    /// [missions.chat] A tap can arrive after a new request. Check the
    /// sessions with live client prompts and the saved questions in the
    /// transaction that would withdraw them. Explicit commands use set_mission.
    pub fn archive_mission_from_home(
        &self,
        host: &str,
        id: &str,
        native_sessions: &[String],
        now: Secs,
    ) -> Result<MissionRecord, String> {
        const WAIT: &str = "Review the request in Needs you before archiving this mission.";
        self.write_missions(|conn| {
            if notifications::mission_waits_for_person(conn, id)? {
                return Err(WAIT.into());
            }
            for session in native_sessions {
                if of_session(conn, session)?.as_deref() == Some(id) {
                    return Err(WAIT.into());
                }
            }
            Self::set_mission_in(conn, host, id, MissionAct::Archive, now)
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
        self.write_missions(|conn| Self::set_mission_in(conn, host, id, act, now))
    }

    fn set_mission_in(
        conn: &SqliteConn,
        host: &str,
        id: &str,
        act: MissionAct,
        now: Secs,
    ) -> Result<MissionRecord, String> {
        let old = get(conn, id)?;
        let (status, words) = match (act, old.status) {
            (MissionAct::Pause, Status::Active) => (Status::Paused, "Paused."),
            (MissionAct::Pause, Status::Archived) => (Status::Paused, "Opened, and paused."),
            (MissionAct::Resume, Status::Paused) => (Status::Active, "Resumed."),
            (MissionAct::ResumeAfterReport { revision }, _) => {
                lift_report_deadline(conn, &old, revision, now)?;
                (Status::Active, "Removed the report deadline and resumed.")
            }
            (MissionAct::Archive, Status::Active | Status::Paused) => {
                (Status::Archived, "Archived.")
            }
            (MissionAct::Reopen | MissionAct::Resume, Status::Archived) => {
                (Status::Active, "Reopened.")
            }
            _ => return Ok(old),
        };
        proposal::withdraw(conn, id, now)?;
        if status == Status::Active && !conn.query_cached(
            "SELECT 1 FROM missions WHERE id=?1 AND CASE WHEN json_valid(manager) THEN
               json_extract(manager,'$.plan.report_at')<=?2 OR
               (json_extract(manager,'$.plan.notify_only') AND json_extract(manager,'$.wake.observed_at') IS NOT NULL)
               ELSE 0 END",
            &[id.into(), now.into()],
        )?.is_empty() {
            return Err(format!("This plan ended. Run vapor mission show {id} to check the report before resuming or replacing the plan."));
        }
        // [missions.turn] A manual pause does not certify an active
        // manager's provisional answer against the pinned project checks.
        let keep_done = old.done && old.status == Status::Paused && status == Status::Archived;
        let status_line = match (old.status, status) {
            _ if matches!(act, MissionAct::ResumeAfterReport { .. }) => "",
            (Status::Archived, Status::Paused) => OPENED,
            _ if old.done && !keep_done => "",
            // Its next line comes from the manager.
            (Status::Paused, Status::Active) if old.status_line.ends_with(RESUME) => "",
            _ => old.status_line.as_str(),
        };
        let run_at = match (old.run_at, old.every_secs) {
            (Some(at), Some(every)) if status == Status::Active => Some(next_run(at, every, now)),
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
            clear_notices(conn, host, id, now)?;
        } else if status == Status::Active {
            clear_notices(conn, host, id, now)?;
        }
        // Even two changes between looks need a fresh decision about the panes.
        conn.execute_cached(
            "UPDATE missions SET status=?2,check_at=?3,run_at=?4,status_line=?5,busy=1,
                 done=?7,
                 updated=CASE WHEN ?2='archived' THEN ?6 ELSE updated END WHERE id=?1",
            &[
                id.into(),
                word(&status)?.into(),
                or_null(check_at.map(|at| run_at.map_or(at, |run| at.min(run)))),
                or_null(run_at),
                status_line.into(),
                now.into(),
                keep_done.into(),
            ],
        )?;
        notice::withdraw(conn, host, id, now)?;
        note(conn, id, words, now)?;
        get(conn, id)
    }

    /// All Shepherd missions created on this host, newest update first.
    pub fn shepherd_missions(&self) -> Result<Vec<MissionRecord>, String> {
        self.read_missions(Self::shepherd_missions_in)
    }

    fn shepherd_missions_in(conn: &SqliteConn) -> Result<Vec<MissionRecord>, String> {
        conn.query_cached(
            &format!(
                "SELECT {COLUMNS},{CHECKING} FROM missions WHERE id IN ({SHEPHERD_BRIEFS})
                 ORDER BY updated DESC,id"
            ),
            &[],
        )?
        .iter()
        .map(|row| listed_record(conn, row))
        .collect()
    }

    /// Ensures one Shepherd mission is active: reuses an active Shepherd mission,
    /// resumes the most recently updated paused Shepherd mission, reopens the
    /// folder's archived Shepherd mission, or creates a new default Shepherd mission.
    pub fn enable_default_shepherd(
        &self,
        host: &str,
        key: &str,
        folder: &str,
        brief: &str,
        schedule: Shepherd,
        now: Secs,
    ) -> Result<(MissionRecord, bool), String> {
        schedule.check()?;
        check_brief(brief)?;
        check_folder(folder)?;
        let request_id = start_key(key);
        self.write_missions(|conn| {
            let existing = Self::shepherd_missions_in(conn)?;
            if let Some(active) = existing.iter().find(|m| m.status == Status::Active) {
                return Ok((active.clone(), false));
            }
            if let Some(paused) = existing.iter().find(|m| m.status == Status::Paused) {
                let resumed = Self::set_mission_in(conn, host, &paused.id, MissionAct::Resume, now)?;
                return Ok((resumed, true));
            }
            if let Some(archived) = started_by(conn, &request_id)? {
                let reopened =
                    Self::set_mission_in(conn, host, &archived.id, MissionAct::Reopen, now)?;
                return Ok((reopened, true));
            }
            let id = conn
                .query_cached(
                    "INSERT INTO missions(id,title,brief,folder,status,check_at,max_workers,created,updated)
                     VALUES('m-'||lower(hex(randomblob(4))),'Shepherd',?1,?2,'active',?3,?4,?5,?5) RETURNING id",
                    &[
                        brief.into(),
                        folder.into(),
                        now.into(),
                        u64::from(Shepherd::WORKERS).into(),
                        now.into(),
                    ],
                )?
                .first()
                .ok_or("The mission wasn't stored.")?
                .get_string(0);
            conn.execute_cached(
                "UPDATE missions SET check_at=?2,run_at=?2,every_secs=?3,max_workers=?4,models=?5 WHERE id=?1",
                &[
                    id.as_str().into(),
                    now.into(),
                    schedule.every_secs.into(),
                    u64::from(Shepherd::WORKERS).into(),
                    serde_json::to_string(&[schedule.model])
                        .map_err(|e| e.to_string())?
                        .into(),
                ],
            )?;
            conn.execute_cached(
                "INSERT INTO mission_efforts(mission_id,effort) VALUES(?1,?2)",
                &[id.as_str().into(), Shepherd::EFFORT.name().into()],
            )?;
            append(
                conn,
                &id,
                &NewEntry {
                    author: Author::Person,
                    kind: EntryKind::Brief,
                    text: brief.into(),
                    session: None,
                    key: Some(request_id),
                },
                now,
            )?;
            Ok((get(conn, &id)?, true))
        })
    }

    /// Pauses every active Shepherd mission without discarding its edits or history.
    pub fn pause_shepherd_missions(&self, host: &str, now: Secs) -> Result<usize, String> {
        self.write_missions(|conn| {
            let active: Vec<_> = Self::shepherd_missions_in(conn)?
                .into_iter()
                .filter(|m| m.status == Status::Active)
                .collect();
            for mission in &active {
                Self::set_mission_in(conn, host, &mission.id, MissionAct::Pause, now)?;
            }
            Ok(active.len())
        })
    }

    /// Session IDs of mission workers that recorded a result or problem entry in the log.
    pub fn mission_workers_with_report(
        &self,
    ) -> Result<std::collections::BTreeSet<String>, String> {
        self.read_missions(|conn| {
            let rows = conn.query_cached(
                "SELECT DISTINCT session_id FROM mission_log
                 WHERE session_id IS NOT NULL AND kind IN ('result','problem')",
                &[],
            )?;
            Ok(rows.iter().map(|r| r.get_string(0)).collect())
        })
    }

    /// Moves the next check of an active mission that is still as the caller read it. Says
    /// whether it was. A step of the manager from before can't undo this.
    pub fn check_mission(
        &self,
        id: &str,
        revision: u64,
        at: Secs,
        manager: &str,
    ) -> Result<bool, String> {
        self.write_missions(|conn| {
            let changed = conn.execute_cached(
                "UPDATE missions SET check_at=?3,manager=?4,revision=revision+1
                 WHERE id=?1 AND revision=?2 AND status='active'",
                &[id.into(), revision.into(), at.into(), manager.into()],
            )?;
            Ok(changed > 0)
        })
    }

    /// Time a continuous read failure separately from the mission. Both the
    /// timer and a dismissal survive a restart. Recovery clears the notice
    /// and lets a later, unrelated failure get its own ten minutes.
    pub fn mission_read_warnings(
        &self,
        host: &str,
        now: Secs,
        problems: &BTreeMap<String, String>,
    ) -> Result<bool, String> {
        self.mission_read_warnings_checked(host, now, problems, None)
    }

    /// [missions.stop] Check the restored log under the same writer lock that
    /// makes its review visible. The manager knows which reports it already saw.
    pub fn mission_read_warnings_checked(
        &self,
        host: &str,
        now: Secs,
        problems: &BTreeMap<String, String>,
        unread: Option<&CheckHistory<'_>>,
    ) -> Result<bool, String> {
        let pending = self.read_missions(|conn| {
            conn.query_cached(
                "SELECT mission_id,since,warned FROM mission_read_failures",
                &[],
            )
        })?;
        // Most looks require no write, even while a mission waits.
        let due = |row: &SqlRow| {
            row.get_i64(1) < 0 || (row.get_i64(2) == 0 && now.saturating_sub(row.get_u64(1)) >= 600)
        };
        if pending.len() == problems.len()
            && pending
                .iter()
                .all(|row| problems.contains_key(row.text(0)) && !due(row))
        {
            return Ok(false);
        }
        self.write_missions(|conn| {
            let mut changed = false;
            for row in &pending {
                let id = row.text(0);
                let key = format!("missions/unreadable/{id}");
                if let Some(why) = problems.get(id) {
                    if row.get_i64(1) < 0 {
                        changed |= conn.execute_cached(
                            "UPDATE mission_read_failures SET since=?2 WHERE mission_id=?1 AND since<0",
                            &[id.into(), now.into()],
                        )? != 0;
                        continue;
                    }
                    if !due(row) {
                        continue;
                    }
                    let rows =
                        conn.query_cached("SELECT title FROM missions WHERE id=?1", &[id.into()])?;
                    let Some(mission) = rows.first() else {
                        continue;
                    };
                    let title = one_line(&format!("{} is waiting", mission.text(0)));
                    mission_review(conn, host, &key, title, why.clone(), now, Some(id))?;
                    conn.execute_cached(
                        "UPDATE mission_read_failures SET warned=1 WHERE mission_id=?1",
                        &[id.into()],
                    )?;
                } else {
                    if let Some(saved) = conn.query_cached(
                        &format!("SELECT {COLUMNS} FROM missions
                                  WHERE id=?1 AND status='paused' AND done=1"),
                        &[id.into()],
                    )?.first()
                        && !check_completion(conn, saved, host, now, unread)?
                    {
                        continue;
                    }
                    notifications::clear_in(conn, &by_vapor(host, now), &key)?;
                    conn.execute_cached(
                        "DELETE FROM mission_read_failures WHERE mission_id=?1",
                        &[id.into()],
                    )?;
                }
                changed = true;
            }
            for id in problems.keys() {
                changed |= conn.execute_cached(
                    "INSERT OR IGNORE INTO mission_read_failures(mission_id,since) VALUES(?1,?2)",
                    &[id.as_str().into(), now.into()],
                )? != 0;
            }
            Ok(changed)
        })
    }

    /// Active and paused missions, plus archives still closing. A mission that can't be
    /// read stays on the screen with the reason and gets no work until it can be read.
    pub fn managed_missions(&self) -> Result<Vec<Managed>, String> {
        self.managed(None, &mut BTreeMap::new())
    }

    pub fn managed_mission(&self, id: &str) -> Result<Option<Managed>, String> {
        Ok(self.managed(Some(id), &mut BTreeMap::new())?.pop())
    }

    /// Only the wrapper can confirm delivery. A queue entry or a claim alone
    /// doesn't mean the text reached the client.
    pub fn mission_delivery(
        &self,
        session: &str,
        key: &str,
        now: Secs,
    ) -> Result<Delivery, String> {
        self.read_missions(|conn| {
            let rows = conn.query_cached(
                "SELECT state,claimed_at,outcome FROM session_inbox WHERE id=?1 AND session=?2
                 AND source='mission'",
                &[key.into(), session.into()],
            )?;
            Ok(match rows.first() {
                Some(row) if row.text(0) == "delivered" => Delivery::Delivered,
                Some(row) if row.text(0) == "failed" && row.text(2) == InboxSettle::UNCONFIRMED => {
                    Delivery::MayHaveSent
                }
                Some(row)
                    if row.text(0) == "claimed"
                        && now.saturating_sub(row.get_u64(1))
                            < crate::landings::INBOX_CLAIM_SECS =>
                {
                    Delivery::Claimed
                }
                _ => Delivery::Unconfirmed,
            })
        })
    }

    /// The daemon compares the actual session directories. A mission can have
    /// workers outside its current folder or an unreadable schedule or log.
    pub fn other_mission_managers(
        &self,
        mission: &MissionRecord,
    ) -> Result<Vec<OtherManager>, String> {
        self.read_missions(|conn| {
            let rows = conn.query_cached(
                &format!(
                    "SELECT id,folder,CAST(manager AS BLOB) FROM missions
                     WHERE id<>?1 AND ({MANAGED})"
                ),
                &[mission.id.as_str().into()],
            )?;
            Ok(rows
                .iter()
                .map(|row| OtherManager {
                    id: row.get_string(0),
                    folder: row.get_string(1),
                    manager: manager_text(row, 2).to_owned(),
                })
                .collect())
        })
    }

    /// Include any problem with a schedule or log in the same pass that
    /// checks the manager records. A failed query is not a recovery.
    pub fn managed_with_problems(
        &self,
        problems: &mut BTreeMap<String, String>,
    ) -> Result<Vec<Managed>, String> {
        self.managed(None, problems)
    }

    fn managed(
        &self,
        id: Option<&str>,
        problems: &mut BTreeMap<String, String>,
    ) -> Result<Vec<Managed>, String> {
        self.read_missions(|conn| {
            let which = if id.is_some() { "id=?1" } else { MANAGED };
            let params: Vec<_> = id.into_iter().map(SqlVal::from).collect();
            let rows = conn.query_cached(
                &format!("SELECT {COLUMNS},busy FROM missions WHERE {which} ORDER BY check_at,id"),
                &params,
            )?;
            let mut all = Vec::new();
            for row in &rows {
                let (mission, problem) = inspect(conn, row)?;
                if let Some(why) = problem {
                    if id.is_some() {
                        return Err(why);
                    }
                    problems.insert(mission.id, why);
                    continue;
                }
                let unread = unread(conn, &mission, mission.last_line)?;
                all.push(Managed {
                    manager: manager_text(row, 19).to_owned(),
                    busy: row.get_u64(24) != 0,
                    mission,
                    unread,
                });
            }
            Ok(all)
        })
    }

    /// The open questions that the manager asked for this mission, the oldest first. The ones
    /// that a session asked itself aren't here, because the manager can't take them back.
    pub fn mission_questions(&self, id: &str) -> Result<Vec<NewQuestion>, String> {
        let prefix = question_key(id, "");
        self.read_missions(|conn| {
            conn.query_cached(
                "SELECT key,coalesce(body,title),json_extract(request,'$.answer.options'),
                        json_extract(request,'$.expires')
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
                    expires: row
                        .get_opt_string(3)
                        .and_then(|s| Timestamp::parse(&s).ok())
                        .map(|ts| ts.millis() / 1000),
                })
            })
            .collect()
        })
    }

    /// Writes all of a manager's step, or nothing and answers false because somebody changed
    /// the mission or its log after the manager read it.
    pub fn step_mission(&self, host: &str, step: &MissionStep, now: Secs) -> Result<bool, String> {
        self.step_mission_with_checks(host, step, now, None)
    }

    /// [missions.turn] Commit the decision and the notice only if both the mission
    /// and every Field result used to accept it are unchanged.
    pub fn step_mission_with_checks(
        &self,
        host: &str,
        step: &MissionStep,
        now: Secs,
        fence: Option<&Fence>,
    ) -> Result<bool, String> {
        self.write_missions(|conn| {
            let old = get(conn, &step.id)?;
            if old.revision != step.revision {
                return Ok(false);
            }
            if step.notices.iter().any(|n| n.key == LIFECYCLE
                && (step.status != Status::Paused || n.failed == step.done)) {
                return Err("The result does not match the mission's stop.".into());
            }
            let announces_success = step.notices.iter().any(|notice| {
                !notice.failed && notice.key != vapor_proto::missions::PROGRESS_REPORT
            });
            if (step.done || announces_success) && crate::work::mission_has_open_work(conn, &step.id)? {
                // Reload so the manager can defer completion using the current list.
                return Ok(false);
            }
            if old.checks.is_some() && announces_success && !step.done {
                return Err("A mission can announce completion only after the checks pass.".into());
            }
            if let Some(checks) = &old.checks
                && step.done
                && (!old.done || (old.status == Status::Active && step.status == Status::Paused)
                    || announces_success || fence.is_some())
            {
                let fence = fence.filter(|f| f.matches(&old.folder, &checks.required))
                    .ok_or("The mission needs passing project checks.")?;
                if fence.validate(conn).is_err() {
                    return Ok(false);
                }
                conn.execute_cached(
                    "UPDATE mission_checks SET authorized_revision=?2 WHERE mission_id=?1",
                    &[step.id.as_str().into(), step.revision.saturating_add(1).into()],
                )?;
            }
            if step.read_to > old.last_line {
                return Err("The manager tried to mark a future log entry as read.".into());
            }
            if let Some(why) = log_problem(conn, &old)? {
                return Err(why);
            }
            if step.status == Status::Archived && old.status != Status::Archived {
                withdraw_all(conn, host, &step.id, now)?;
                clear_notices(conn, host, &step.id, now)?;
            }
            let run_at = old.every_secs.and(step.run_at.or(old.run_at));
            if old.status != step.status
                || old.run_at != run_at
                || step.limit.is_some()
                || step.auto_stop.is_some()
            {
                proposal::withdraw(conn, &step.id, now)?;
            }
            let check_at = step.check_at.map(|at| run_at.map_or(at, |run| at.min(run)));
            conn.execute_cached(
                "UPDATE missions SET manager=?2,busy=?3,status=?4,status_line=?5,done=?6,
                     check_at=?7,run_at=?8,read_to=max(read_to,?9),revision=revision+1,
                     updated=CASE WHEN status='archived' THEN updated
                                  WHEN ?4='archived' THEN ?10 ELSE max(updated,?10) END WHERE id=?1",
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
            if old.status != step.status {
                notice::withdraw(conn, host, &step.id, now)?;
            }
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
            for key in &step.clear_notices {
                let key = notice_key(&step.id, key);
                notifications::clear_in(conn, &by_vapor(host, now), &key)?;
            }
            for notice in &step.notices {
                open_notice(conn, host, &step.id, notice, now)?;
            }
            for (to, text) in &step.messages {
                send(conn, host, &step.id, to, text, now)?;
            }
            if let Some(limit) = step.limit {
                set_limit(conn, &step.id, limit.fuel())?;
            }
            if let Some(auto_stop) = step.auto_stop {
                set_auto_stop(conn, &step.id, auto_stop.apply(old.auto_stop))?;
            }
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

// [missions.stop] The wrapper can poll before the scheduler notices either
// deadline. A report can lapse while a separate --until remains in force.
fn work_held(manager: &serde_json::Value, until: Option<Secs>, now: Secs) -> bool {
    until.is_some_and(|end| end <= now)
        || manager["plan"]["notify_only"] == true
        || manager["limit"]["full"].is_object()
        || manager["pace"]["waiting"] == true
        || manager["plan"]["report_at"]
            .as_u64()
            .is_some_and(|end| end <= now)
        || (manager["plan"]["github_run"].is_string() && manager["wake"]["observed_at"].is_null())
}

fn tell_key(key: &str) -> Option<(&str, &str)> {
    key.strip_prefix("mission/")?.rsplit_once('/')
}

fn pending_tell(worker: &serde_json::Value, session: &str, key: &str) -> bool {
    worker["session"] == session
        && worker["tell"]["delivered"] != true
        && worker["tell"]["uncertain"] != true
        && worker["tell"]["key"] == key
        && worker["tell"]["at"].is_u64()
}

/// [missions.turn] A manager that saw no delivery could move the same words
/// to the next pane. Make it read again if the wrapper claimed the instruction
/// or confirmed it after the claim expired. A pause can precede confirmation.
pub(crate) fn tell_changed(conn: &SqliteConn, key: &str) -> Result<(), String> {
    let Some((id, _)) = tell_key(key) else {
        return Ok(());
    };
    let rows = conn.query_cached(
        "SELECT CAST(m.manager AS BLOB),i.session,i.state,i.outcome FROM missions m
         JOIN session_inbox i ON i.id=?2 AND i.source='mission' WHERE m.id=?1",
        &[id.into(), key.into()],
    )?;
    if let Some(row) = rows.first()
        && let Ok(manager) = serde_json::from_str::<serde_json::Value>(manager_text(row, 0))
        && let Some(workers) = manager["workers"].as_array()
        && let Some(index) = workers
            .iter()
            .position(|worker| pending_tell(worker, row.text(1), key))
    {
        let receipt = match row.text(2) {
            "delivered" => Some("delivered"),
            "failed" if row.text(3) == InboxSettle::UNCONFIRMED => Some("uncertain"),
            _ => None,
        };
        if let Some(field) = receipt {
            // [missions.recover] A pause can outlast inbox retention. Save
            // the receipt with its instruction before cleanup can erase it.
            let path = format!("$.workers[{index}].tell.{field}");
            conn.execute_cached(
                "UPDATE missions SET manager=json_set(manager,?2,json('true')),
                 revision=revision+1 WHERE id=?1",
                &[id.into(), path.into()],
            )?;
        } else {
            conn.execute_cached(
                "UPDATE missions SET revision=revision+1 WHERE id=?1",
                &[id.into()],
            )?;
        }
    }
    Ok(())
}

/// A wrapper can poll after a pause, or after the manager moved the same
/// words to a new pane's first prompt. Check the saved instruction in the
/// transaction that queues or claims it.
pub(crate) fn may_tell(
    conn: &SqliteConn,
    session: &str,
    key: &str,
    now: Secs,
) -> Result<bool, String> {
    let Some((id, event)) = tell_key(key) else {
        return Ok(false);
    };
    let rows = conn.query_cached(
        "SELECT CAST(manager AS BLOB),until_secs FROM missions
           LEFT JOIN mission_auto_stop ON mission_id=missions.id
           WHERE id=?1 AND status='active'
           AND NOT EXISTS(SELECT 1 FROM mission_read_failures WHERE mission_id=?1)",
        &[id.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    let Ok(manager) = serde_json::from_str::<serde_json::Value>(manager_text(row, 0)) else {
        return Ok(false);
    };
    // The one model notice goes only to the mission's own chat.
    if event == "weaker" {
        return Ok(manager["chat"]["weaker"].is_string()
            && get(conn, id)?.chat.as_deref() == Some(session));
    }
    // A mission at its limit gives no more work, also none that was queued before.
    if work_held(&manager, number(row, 1), now) {
        return Ok(false);
    }
    Ok(manager["workers"].as_array().is_some_and(|workers| {
        workers.iter().any(|worker| {
            worker["stage"] == "open"
                && worker["owes"].as_bool() == Some(true)
                && pending_tell(worker, session, key)
        })
    }))
}

/// Whether this session works for a mission that is paused or at its limit. The chat never waits,
/// and neither does a session that the mission is done with.
pub(crate) fn rests(conn: &SqliteConn, session: &str, now: Secs) -> Result<bool, String> {
    let Some(id) = of_session(conn, session)? else {
        return Ok(false);
    };
    let rows = conn.query_cached(
        "SELECT CAST(manager AS BLOB),until_secs,status='paused' FROM missions
           LEFT JOIN mission_auto_stop ON mission_id=missions.id WHERE id=?1",
        &[id.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    let manager: serde_json::Value = serde_json::from_str(manager_text(row, 0)).unwrap_or_default();
    let works = |worker: &serde_json::Value| {
        worker["session"] == session && worker["stage"].get("ended").is_none()
    };
    let workers = manager["workers"].as_array();
    Ok(workers.is_some_and(|all| all.iter().any(works))
        && (row.get_i64(2) != 0 || work_held(&manager, number(row, 1), now)))
}

/// The mission that a session's own record names.
pub(crate) fn of_session(conn: &SqliteConn, session: &str) -> Result<Option<String>, String> {
    let rows = conn.query_cached(
        concat!("SELECT ", session!(mission), " FROM core_tasks WHERE id=?1"),
        &[session.into()],
    )?;
    Ok(rows.first().and_then(|row| row.get_opt_string(0)))
}

/// Whether a question of this mission stays open when the session that asked it is gone.
pub(crate) fn keeps_questions(conn: &SqliteConn, id: &str) -> Result<bool, String> {
    if let Some(status) = stored_status(conn, id)? {
        return Ok(status != "archived");
    }
    old::left_behind(conn, id)
}

mod old;
#[cfg(test)]
mod tests;
