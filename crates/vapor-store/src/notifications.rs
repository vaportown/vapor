// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Notification records in `vapor.db`: one unresolved record per key, each change
//! applied by the lifecycle machine in `vapor-notify` and recorded as a
//! `notification.*` event in the same transaction, and the request ids that make each
//! route write idempotent.

mod decision;
pub use decision::DecisionImages;

use serde_json::{Value, json};
use vapor_events::{Append, Draft, Origin, Subject, Timestamp, Trust};
use vapor_notify::machine::{self, Command, Effect, Lifecycle, Refusal};
use vapor_notify::{Content, Given, How, Need, Reason, Refs, State, Urgency};

use super::VaporStore;
use crate::events::insert;
use crate::landings::{InboxPut, Queued};
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};

/// The one kind of record. 0.7.84 also kept reports and problems in this table. Their rows stay,
/// because the person may go back to it, and every query leaves them out.
const NEEDS_YOU: &str = "needs_you";

// The same active/snoozed person requests counted by every surface, scoped by session for Archive.
const NEEDS_PERSON: &str = "state <> 'resolved' AND kind = 'needs_you' AND urgency <> 'passive'";
// [queue.person-answers] Keep waiting decisions in the list and protect
// the session from archival. Only the count of requests for the person changes.
const COUNT_FOR_PERSON: &str = "COUNT(CASE WHEN NOT EXISTS (
    SELECT 1 FROM _vapor_notification_decisions d
    WHERE d.notification=notifications.id AND d.requested IS NOT NULL
    ) THEN 1 END)";

/// Leaves out requests that nobody can answer and that lead nowhere. The removed Files feature
/// left them, one for each file that it held back. They stay open in the table, because 0.7.84
/// gives such a file to sessions once its record is resolved, and it may hold a secret.
const LEADS_SOMEWHERE: &str = "coalesce(request, session, mission, harness) IS NOT NULL";

// [queue.changed] Match NotificationRow::result_mission before LIMIT or COUNT.
// During startup a failed write may have left no marker. Afterwards only an
// unreadable success stays hidden. Leave history, questions and warnings alone.
fn visible_results(recovering: bool) -> String {
    let held = if recovering {
        "need IN ('review','error')"
    } else {
        "need='review' AND EXISTS (SELECT 1 FROM mission_read_failures
                                   WHERE mission_id=notifications.mission)"
    };
    format!(
        "NOT (state<>'resolved' AND origin='declared' AND signal='manager'
              AND session IS NULL AND mission IS NOT NULL
              AND key='mission/'||mission||'/notice/lifecycle' AND {held})"
    )
}

const COLUMNS: &str = "id, key, kind, need, origin, signal, urgency, session, mission, harness, \
    title, body, detail, request, refs, grp, state, snoozed_until, resolution, count, \
    opened, updated";

/// How long a resolved record keeps its body and detail, and the store keeps a
/// route's request id.
pub const TEXT_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// One stored record.
#[derive(Debug, Clone, PartialEq)]
pub struct NotificationRow {
    pub key: String,
    pub life: Lifecycle,
    pub content: Content,
    pub id: String,
}

/// A record as the routes show it.
#[derive(serde::Serialize)]
pub struct RecordView<'a> {
    id: &'a str,
    key: &'a str,
    /// The commands of 0.7.84 don't read a record without it.
    kind: &'static str,
    need: Need,
    origin: &'a vapor_notify::Origin,
    urgency: Urgency,
    passive: bool,
    refs: &'a Refs,
    group: Option<&'a str>,
    title: &'a str,
    body: Option<&'a str>,
    detail: Option<&'a str>,
    request: Option<&'a vapor_notify::Request>,
    state: State,
    snoozed_until: Option<Timestamp>,
    resolution: Option<&'a machine::Resolution>,
    count: u32,
    opened: Timestamp,
    updated: Timestamp,
}

impl NotificationRow {
    /// An explicit deadline keeps a mailbox question independent of the
    /// asking process. The notification clock still enforces the deadline.
    pub fn has_question_deadline(&self) -> bool {
        self.content.request.as_ref().is_some_and(|request| {
            request.answer_path == vapor_notify::AnswerPath::Mailbox && request.expires.is_some()
        })
    }

    /// The record as the routes show it.
    pub fn view(&self) -> RecordView<'_> {
        let c = &self.content;
        let l = &self.life;
        RecordView {
            id: &self.id,
            key: &self.key,
            kind: NEEDS_YOU,
            need: c.need,
            origin: &c.origin,
            urgency: c.urgency,
            passive: !c.counts(),
            refs: &c.refs,
            group: c.group.as_deref(),
            title: &c.title,
            body: c.body.as_deref(),
            detail: c.detail.as_deref(),
            request: c.request.as_ref(),
            state: l.state,
            snoozed_until: l.snoozed_until,
            resolution: l.resolution.as_ref(),
            count: l.count,
            opened: l.opened,
            updated: l.updated,
        }
    }

    /// The record as JSON, as the routes show it.
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self.view()).unwrap_or(Value::Null)
    }
}

fn int(value: u64) -> SqlVal {
    SqlVal::Int(i64::try_from(value).unwrap_or(i64::MAX))
}

fn opt_time(value: Option<Timestamp>) -> SqlVal {
    value.map_or(SqlVal::Null, |t| int(t.millis()))
}

fn text(value: Option<&str>) -> SqlVal {
    value.map_or(SqlVal::Null, SqlVal::from)
}

fn opt_ms(row: &SqlRow, idx: usize) -> Option<Timestamp> {
    row.0
        .get(idx)
        .and_then(SqlVal::as_i64)
        .map(|v| Timestamp::from_millis(v.max(0) as u64))
}

fn to_json<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|e| e.to_string())
}

fn decode(row: &SqlRow) -> Result<NotificationRow, String> {
    let bad = |what: &str| format!("stored notification {} has a bad {what}", row.get_string(0));
    let request = match row.get_opt_string(13) {
        Some(json) => Some(serde_json::from_str(&json).map_err(|_| bad("request"))?),
        None => None,
    };
    let resolution = match row.get_opt_string(18) {
        Some(json) => Some(serde_json::from_str(&json).map_err(|_| bad("resolution"))?),
        None => None,
    };
    let refs: Refs = row.json(14).map_err(|_| bad("refs"))?;
    let content = Content {
        need: Need::parse(&row.get_string(3)).ok_or_else(|| bad("need"))?,
        origin: vapor_notify::Origin {
            how: How::parse(&row.get_string(4)).ok_or_else(|| bad("origin"))?,
            signal: row.get_string(5),
        },
        urgency: Urgency::parse(&row.get_string(6)).ok_or_else(|| bad("urgency"))?,
        title: row.get_string(10),
        body: row.get_opt_string(11),
        detail: row.get_opt_string(12),
        request,
        group: row.get_opt_string(15),
        refs,
    };
    let life = Lifecycle {
        state: State::parse(&row.get_string(16)).ok_or_else(|| bad("state"))?,
        snoozed_until: opt_ms(row, 17),
        resolution,
        count: u32::try_from(row.get_u64(19)).unwrap_or(u32::MAX),
        opened: Timestamp::from_millis(row.get_u64(20)),
        updated: Timestamp::from_millis(row.get_u64(21)),
    };
    Ok(NotificationRow {
        id: row.get_string(0),
        key: row.get_string(1),
        content,
        life,
    })
}

fn by(conn: &SqliteConn, clause: &str, value: &str) -> Result<Option<NotificationRow>, String> {
    conn.query(
        &format!("SELECT {COLUMNS} FROM notifications WHERE kind = 'needs_you' AND {clause}"),
        &[value.into()],
    )?
    .first()
    .map(decode)
    .transpose()
}

pub(crate) fn unresolved(conn: &SqliteConn, key: &str) -> Result<Option<NotificationRow>, String> {
    by(conn, "key = ?1 AND state <> 'resolved'", key)
}

/// [missions.chat] Match the questions, approvals, and sign-ins that
/// NeedKind::waits_for_person links from a mission. Reports can stay open.
pub(crate) fn mission_waits_for_person(conn: &SqliteConn, id: &str) -> Result<bool, String> {
    Ok(!conn
        .query_cached(
            &format!(
                "SELECT 1 FROM notifications WHERE mission=?1 AND {NEEDS_PERSON}
                 AND need IN ('question','permission','auth') LIMIT 1"
            ),
            &[id.into()],
        )?
        .is_empty())
}

fn write(
    conn: &SqliteConn,
    row: &NotificationRow,
    insert: bool,
    now: Timestamp,
) -> Result<(), String> {
    let c = &row.content;
    let l = &row.life;
    let values = vec![
        row.id.as_str().into(),
        row.key.as_str().into(),
        NEEDS_YOU.into(),
        c.need.as_str().into(),
        c.origin.how.as_str().into(),
        c.origin.signal.as_str().into(),
        c.urgency.as_str().into(),
        text(c.refs.session.as_deref()),
        text(c.refs.mission.as_deref()),
        text(c.refs.harness.as_deref()),
        c.title.as_str().into(),
        text(c.body.as_deref()),
        text(c.detail.as_deref()),
        c.request.as_ref().map(to_json).transpose()?.into(),
        to_json(&c.refs)?.into(),
        text(c.group.as_deref()),
        l.state.as_str().into(),
        opt_time(l.snoozed_until),
        l.resolution.as_ref().map(to_json).transpose()?.into(),
        int(u64::from(l.count)),
        int(l.opened.millis()),
        int(l.updated.millis()),
        opt_time(machine::due_at(l, c)),
        int(now.millis()),
    ];
    let sql = if insert {
        // An older Vapor counted its reminders in `round`, which must not be empty.
        format!(
            "INSERT INTO notifications({COLUMNS}, due, changed, round) VALUES \
             (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, \
              ?20, ?21, ?22, ?23, ?24, 0)"
        )
    } else {
        "UPDATE notifications SET key = ?2, kind = ?3, need = ?4, origin = ?5, signal = ?6, \
         urgency = ?7, session = ?8, mission = ?9, harness = ?10, title = ?11, body = ?12, \
         detail = ?13, request = ?14, refs = ?15, grp = ?16, state = ?17, snoozed_until = ?18, \
         resolution = ?19, count = ?20, opened = ?21, updated = ?22, due = ?23, changed = ?24 \
         WHERE id = ?1"
            .to_owned()
    };
    conn.execute(&sql, &values)?;
    Ok(())
}

/// The data of a `notification.*` event: ids, needs, states, and counts. Never the
/// key, a title, a body, an answer's text, or anything else an agent or a person
/// wrote; the record's id names it.
#[derive(serde::Serialize)]
struct EventData<'a> {
    kind: &'static str,
    need: Need,
    origin: How,
    signal: &'a str,
    urgency: Urgency,
    state: State,
    count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mission: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<&'a str>,
}

/// Appends the events a step records, in the caller's transaction.
#[inline(never)]
fn record(
    conn: &SqliteConn,
    row: &NotificationRow,
    types: &[&'static str],
    w: &Write<'_>,
) -> Result<(), String> {
    let c = &row.content;
    let l = &row.life;
    let resolution = l.resolution.as_ref();
    let data = serde_json::to_value(EventData {
        kind: NEEDS_YOU,
        need: c.need,
        origin: c.origin.how,
        signal: &c.origin.signal,
        urgency: c.urgency,
        state: l.state,
        count: l.count,
        session: c.refs.session.as_deref(),
        mission: c.refs.mission.as_deref(),
        reason: resolution.map(|r| r.reason),
        // An action id from the fixed list, never free text.
        action: resolution
            .and_then(|r| r.action.as_deref())
            .filter(|a| vapor_notify::record::ACTION_IDS.contains(a)),
    })
    .map_err(|e| e.to_string())?;
    for event_type in types {
        let draft = Draft {
            event_type,
            subject: Subject::new("notification", &row.id)?,
            refs: vapor_events::Refs {
                session: c.refs.session.clone(),
                mission: c.refs.mission.clone(),
                harness: c.refs.harness.clone(),
                project: None,
            },
            time: None,
            data: data.clone(),
        };
        let origin = Origin {
            trust: w.trust,
            cause: None,
            depth: 0,
        };
        let mut append = Append::built_in(draft, w.host, origin, w.now)?;
        // What a session wrote names the session as its source, never the person.
        if w.writer.starts_with("session/") {
            append.source = w.writer.to_owned();
        }
        let data = to_json(&append.data)?;
        insert(conn, &append, &data)?;
    }
    Ok(())
}

/// Runs `apply` in one transaction that commits only on `Ok(Ok(..))`.
fn tx_or_refuse<T, E>(
    conn: &SqliteConn,
    apply: impl FnOnce(&SqliteConn) -> Result<Result<T, E>, String>,
) -> Result<Result<T, E>, String> {
    let mut refused = None;
    let done = conn.with_tx(|conn| match apply(conn)? {
        Ok(value) => Ok(value),
        Err(refusal) => {
            refused = Some(refusal);
            Err(String::new())
        }
    });
    match (done, refused) {
        (_, Some(refusal)) => Ok(Err(refusal)),
        (Ok(value), None) => Ok(Ok(value)),
        (Err(err), None) => Err(err),
    }
}

/// The answer a request id stored, if any. A request id is one request of one
/// writer: its repeat by another writer, for another record, or for another verb is
/// refused.
fn repeated(
    conn: &SqliteConn,
    w: &Write<'_>,
    verb: &str,
    notification: Option<&str>,
) -> Result<Option<Result<Value, Refusal>>, String> {
    let Some(request_id) = w.request_id else {
        return Ok(None);
    };
    let rows = conn.query(
        "SELECT notification, verb, response, writer FROM notification_commands \
         WHERE request_id = ?1",
        &[request_id.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    if row.get_string(3) != w.writer
        || row.get_string(1) != verb
        || notification.is_some_and(|id| id != row.get_string(0))
    {
        return Ok(Some(Err(Refusal::Invalid(
            "this request id was used for another request".into(),
        ))));
    }
    Ok(Some(Ok(row.json(2).map_err(|e| e.to_string())?)))
}

fn remember(
    conn: &SqliteConn,
    w: &Write<'_>,
    verb: &str,
    notification: &str,
    response: &Value,
) -> Result<(), String> {
    if let Some(request_id) = w.request_id {
        conn.execute(
            "INSERT INTO notification_commands(request_id, writer, notification, verb, response, \
             created) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            &[
                request_id.into(),
                w.writer.into(),
                notification.into(),
                verb.into(),
                to_json(response)?.into(),
                int(w.now.millis()),
            ],
        )?;
    }
    Ok(())
}

/// What a route asks of the store, beyond the record.
#[derive(Debug, Clone, Copy)]
pub struct Write<'a> {
    pub host: &'a str,
    /// The route's request id; `None` for the daemon's own writes.
    pub request_id: Option<&'a str>,
    /// Who sent it: `user`, or `session/<id>` for a session. A request id belongs to
    /// its writer.
    pub writer: &'a str,
    pub trust: Trust,
    pub now: Timestamp,
}

/// One step a route or the daemon asks of a record.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Resolve(Reason),
    Answer {
        given: Given,
        seen: Option<Timestamp>,
    },
    Acknowledge,
    Due,
    Snooze(Timestamp),
}

impl Step {
    fn verb(&self) -> &'static str {
        match self {
            Self::Acknowledge => "acknowledge",
            Self::Snooze(_) => "snooze",
            Self::Due => "due",
            Self::Answer { .. } => "answer",
            Self::Resolve(_) => "resolve",
        }
    }
}

/// A stored response and whether this transaction applied a new lifecycle effect.
pub struct StepReceipt {
    pub response: Value,
    pub applied: bool,
}

impl Step {
    fn answer_digest(&self, surface: Option<&str>) -> Result<Option<Vec<u8>>, String> {
        use sha2::{Digest, Sha256};
        let Self::Answer { given, seen } = self else {
            return Ok(None);
        };
        let input = serde_json::to_vec(&(given, seen, surface)).map_err(|e| e.to_string())?;
        Ok(Some(Sha256::digest(input).to_vec()))
    }

    fn matches_legacy_answer(&self, record: &Value) -> bool {
        let Self::Answer { given, seen } = self else {
            return false;
        };
        let applied = &record["resolution"];
        applied["reason"] == "answered"
            && applied["action"] == given.action
            && applied["text"].as_str() == given.text.as_deref()
            && applied.get("value") == given.value.as_ref()
            && seen.is_none_or(|t| {
                record["updated"]
                    .as_str()
                    .and_then(|v| Timestamp::parse(v).ok())
                    == Some(t)
            })
    }
}

/// Which records a list shows.
#[derive(Debug, Clone, Default)]
pub struct ListQuery {
    /// Resolved records too, newest first.
    pub all: bool,
    pub session: Option<String>,
    pub limit: usize,
}

// 0.7.85 did not offer the free-text alternative to a choice.
// Leave the original question and all its options as the person saw them.
fn same_question(old: &Content, next: &Content) -> bool {
    if old == next {
        return true;
    }
    let mut earlier = next.clone();
    if let Some(request) = &mut earlier.request
        && request
            .actions
            .iter()
            .any(|a| matches!(a.id.as_str(), "choose" | "choose_many"))
    {
        request.actions.retain(|action| action.id != "reply");
    }
    old == &earlier
}

/// Opens a record, or updates the unresolved record with its key, in the caller's
/// transaction. Returns the record and whether it is new.
#[inline(never)]
pub(crate) fn open_in(
    conn: &SqliteConn,
    w: &Write<'_>,
    new_id: &str,
    key: &str,
    mut content: Content,
) -> Result<(NotificationRow, bool), String> {
    if content.refs.mission.is_none()
        && let Some(session) = &content.refs.session
    {
        content.refs.mission = crate::missions::of_session(conn, session)?;
    }
    // An unkeyed ask uses its request ID as the suffix. A new process has
    // a fresh ID, even when the question it lost is still open. Search and
    // open under the same write lock. Explicit keys keep their own scope.
    if content.need == Need::Question
        && !matches!(content.origin.signal.as_str(), "decision" | "comparison")
        && let (Some(session), Some(request)) = (&content.refs.session, w.request_id)
        && key == format!("session/{session}/ask/{request}")
    {
        for candidate in conn.query(
            &format!(
                "SELECT {COLUMNS} FROM notifications WHERE session=?1 AND title=?2 \
               AND state <> 'resolved' AND kind='needs_you' AND need='question' \
               AND key LIKE 'session/%/ask/%' ORDER BY opened, id"
            ),
            &[session.as_str().into(), content.title.as_str().into()],
        )? {
            let old = decode(&candidate)?;
            if old.key.starts_with(&format!("session/{session}/ask/"))
                && same_question(&old.content, &content)
            {
                return Ok((old, false));
            }
        }
    }
    if let Some(old) = unresolved(conn, key)? {
        let (merged, changed) = machine::merge(&old.content, content);
        // An old waiter and the Later action know only the id. Close the
        // old question before inserting its replacement in this transaction.
        // The daemon also uses the mailbox for reminders. A new reading
        // of the time left on a login updates the same reminder.
        let question = |c: &Content| {
            (c.need == Need::Question || c.origin.signal != "daemon")
                && c.request
                    .as_ref()
                    .is_some_and(|request| request.answer_path == vapor_notify::AnswerPath::Mailbox)
        };
        if changed && (question(&old.content) || question(&merged)) {
            step_in(conn, w, old, &Step::Resolve(Reason::Superseded))?
                .map_err(|_| "an open question refused replacement".to_owned())?;
            content = merged;
        } else {
            let command = Command::Report { changed };
            let (life, effect) = machine::step(&old.life, &merged, &command, w.now)
                .map_err(|_| "an unresolved record refused a report".to_owned())?;
            let row = NotificationRow {
                id: old.id,
                key: old.key,
                content: merged,
                life,
            };
            write(conn, &row, false, w.now)?;
            record(conn, &row, effect.events(), w)?;
            return Ok((row, false));
        }
    }
    let life = machine::open(w.now);
    let row = NotificationRow {
        id: new_id.to_owned(),
        key: key.to_owned(),
        content,
        life,
    };
    write(conn, &row, true, w.now)?;
    record(conn, &row, &["notification.opened"], w)?;
    Ok((row, true))
}

/// Clears this internal problem after its tracked condition is observed resolved.
pub(crate) fn clear_in(conn: &SqliteConn, w: &Write<'_>, key: &str) -> Result<(), String> {
    if let Some(row) = unresolved(conn, key)? {
        step_in(conn, w, row, &Step::Resolve(Reason::Cleared))?
            .map_err(|_| "an unresolved record refused to resolve".to_owned())?;
    }
    Ok(())
}

/// After a conversation reset, only the caller still waiting by ID gets the answer.
pub(crate) fn caller_only(session: Option<&str>, key: &str) -> bool {
    session.is_some_and(|session| key.starts_with(&format!("session/{session}/waiting/")))
}

/// Applies one step to a record in the caller's transaction.
#[inline(never)]
fn step_in(
    conn: &SqliteConn,
    w: &Write<'_>,
    row: NotificationRow,
    step: &Step,
) -> Result<Result<(NotificationRow, Effect), Refusal>, String> {
    let command = match step {
        Step::Acknowledge => Command::Acknowledge,
        Step::Snooze(until) => Command::Snooze { until: *until },
        Step::Due => Command::Due,
        // [queue.person-answers] Every answer path must name the observed revision.
        Step::Answer { seen, .. }
            if row.life.resolution.is_none()
                && row.decision().is_some_and(|d| {
                    !decision::person(w) || d.requested || *seen != Some(row.life.updated)
                }) =>
        {
            return Ok(Err(Refusal::Stale));
        }
        Step::Answer { given, seen } => Command::Answer { given, seen: *seen },
        Step::Resolve(reason) => Command::Resolve { reason: *reason },
    };
    let (life, effect) = match machine::step(&row.life, &row.content, &command, w.now) {
        Ok(next) => next,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let row = NotificationRow { life, ..row };
    if effect != Effect::Nothing {
        write(conn, &row, false, w.now)?;
        record(conn, &row, effect.events(), w)?;
        if row.life.resolution.is_some() && row.decision().is_some_and(|d| d.requested) {
            decision::retire_request(conn, &row.id)?;
        }
        let session = row.content.refs.session.as_deref();
        if caller_only(session, &row.key) {
            return Ok(Ok((row, effect)));
        }
        // A dismissal tells the manager to proceed without an answer, even
        // after the worker exits. It never starts a turn in the worker.
        crate::missions::settled(conn, w.host, &row, w.now)?;
        let action = row
            .life
            .resolution
            .as_ref()
            .and_then(|r| r.action.as_deref());
        // Save the delivery with the answer, including for questions opened
        // by 0.7.85. A restart before the inbox write must not lose it.
        if effect == Effect::Answered
            && action != Some("dismiss")
            && row.content.need == Need::Question
            && let Some(session) = session
            && row.key.starts_with(&format!("session/{session}/ask/"))
        {
            pending_delivery(conn, &row.id, "answer", w.now)?;
        }
    } else if *step == Step::Due {
        // An older Vapor also asked for the clock to send a reminder. Without a new time, the
        // clock would find this record again on each tick.
        write(conn, &row, false, w.now)?;
    }
    Ok(Ok((row, effect)))
}

impl VaporStore {
    /// Repeated reports update the open record and raise its count.
    /// Changing a mailbox question replaces it with a new record named by
    /// `new_id`. A repeat of `request_id` returns the original response.
    pub fn open_notification(
        &self,
        w: Write<'_>,
        new_id: &str,
        key: &str,
        content: Content,
    ) -> Result<Result<Value, Refusal>, String> {
        if let Err(why) = vapor_notify::record::check_key(key).and_then(|()| content.check()) {
            return Ok(Err(Refusal::Invalid(why)));
        }
        let guard = self.lock();
        let res = tx_or_refuse(&guard.conn, |conn| {
            if let Some(answer) = repeated(conn, &w, "open", None)? {
                return Ok(answer);
            }
            if decision::reserved(conn, key)? {
                return Ok(Err(Refusal::Invalid(
                    "Choose another key. A decision uses this one.".into(),
                )));
            }
            let (row, opened) = open_in(conn, &w, new_id, key, content)?;
            let response = json!({ "notification": row.view(), "opened": opened });
            remember(conn, &w, "open", &row.id, &response)?;
            Ok(Ok(response))
        })?;
        self.record_commit();
        Ok(res)
    }

    /// Applies one step to record `id`, in one transaction with its events.
    /// `Ok(Err(..))` is a refusal: for an answer to a resolved record, it carries the
    /// resolution that applied. `Ok(Ok(None))` when there is no such record.
    pub fn notification_step(
        &self,
        w: Write<'_>,
        id: &str,
        step: &Step,
    ) -> Result<Result<Option<Value>, Refusal>, String> {
        Ok(self
            .notification_step_receipt(w, id, step, None)?
            .map(|row| row.map(|receipt| receipt.response)))
    }

    /// Replays retain their response while only the committing writer receives
    /// permission to deliver the edge-triggered consequence of a new step.
    pub fn notification_step_receipt(
        &self,
        w: Write<'_>,
        id: &str,
        step: &Step,
        surface: Option<&str>,
    ) -> Result<Result<Option<StepReceipt>, Refusal>, String> {
        self.notification_step_with_checks(w, id, step, surface, None)
    }

    /// [missions.turn] A later Field attempt can supersede a pass after
    /// the daemon checked the files and before the person’s answer commits.
    pub fn notification_step_with_checks(
        &self,
        w: Write<'_>,
        id: &str,
        step: &Step,
        surface: Option<&str>,
        fence: Option<&crate::verification::Fence>,
    ) -> Result<Result<Option<StepReceipt>, Refusal>, String> {
        self.write_tx(|conn| Self::notification_step_in(conn, w, id, step, surface, fence))
    }

    fn notification_step_in(
        conn: &SqliteConn,
        w: Write<'_>,
        id: &str,
        step: &Step,
        surface: Option<&str>,
        fence: Option<&crate::verification::Fence>,
    ) -> Result<Result<Option<StepReceipt>, Refusal>, String> {
        let digest = step.answer_digest(surface)?;
        if let Some(answer) = repeated(conn, &w, step.verb(), Some(id))? {
            if let (Ok(response), Some(request), Some(digest)) = (&answer, w.request_id, &digest) {
                let stored = conn.query_cached(
                    "SELECT digest FROM _vapor_notification_answer_inputs WHERE request_id=?1",
                    &[request.into()],
                )?;
                let matches = match stored.first() {
                    Some(row) => row.0[0].as_blob() == Some(digest.as_slice()),
                    None => {
                        surface.is_none() && step.matches_legacy_answer(&response["notification"])
                    }
                };
                if !matches {
                    return Ok(Err(Refusal::Invalid(
                        "this request id was used for another answer".into(),
                    )));
                }
            }
            return Ok(answer.map(|response| {
                Some(StepReceipt {
                    response,
                    applied: false,
                })
            }));
        }
        let Some(row) = by(conn, "id = ?1", id)? else {
            return Ok(Ok(None));
        };
        // [queue.changed] Check the saved action in the same transaction,
        // even if an older writer left it open or the timer was suspended.
        if matches!(step, Step::Answer { .. }) && row.life.resolution.is_none() {
            let expired = row
                .content
                .request
                .as_ref()
                .and_then(|r| r.expires)
                .is_some_and(|expiry| expiry <= w.now);
            let close = if expired {
                Some(Step::Due)
            } else if row.stale_mission_result(conn)? {
                Some(Step::Resolve(Reason::Cleared))
            } else if row.content.need == Need::Review
                && let Some(mission) = row.result_mission()
                && !crate::missions::reviewable(conn, mission, fence)?
            {
                // A passing replay or a worker's answer can restore this result.
                return Ok(Err(Refusal::Stale));
            } else {
                None
            };
            if let Some(close) = close {
                let (closed, _) = step_in(conn, &w, row, &close)?
                    .map_err(|_| "the notification refused to close")?;
                let reason = closed
                    .life
                    .resolution
                    .ok_or("the notification stayed open")?;
                return Ok(Err(Refusal::Resolved(reason)));
            }
        }
        if matches!(step, Step::Answer { .. })
            && row.life.resolution.is_none()
            && row
                .content
                .request
                .as_ref()
                .is_none_or(|r| r.answer_path != vapor_notify::AnswerPath::Mailbox)
        {
            return Ok(Err(Refusal::Invalid(
                "this request no longer accepts mailbox answers".into(),
            )));
        }
        if let (Some(surface), Step::Answer { given, .. }) = (surface, step)
            && row.life.resolution.is_none()
            && !row.content.request.as_ref().is_some_and(|r| {
                r.actions.iter().any(|a| {
                    a.id == given.action
                        && (a.surfaces.is_empty() || a.surfaces.iter().any(|s| s == surface))
                })
            })
        {
            return Ok(Err(Refusal::Invalid(
                "this action is unavailable on this surface".into(),
            )));
        }
        let (row, effect) = match step_in(conn, &w, row, step)? {
            Ok(done) => done,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let response = json!({ "notification": row.view() });
        remember(conn, &w, step.verb(), &row.id, &response)?;
        if let (Some(request), Some(digest)) = (w.request_id, digest) {
            conn.execute_cached(
                "INSERT INTO _vapor_notification_answer_inputs VALUES(?1,?2)",
                &[request.into(), digest.into()],
            )?;
        }
        Ok(Ok(Some(StepReceipt {
            response,
            applied: effect != Effect::Nothing,
        })))
    }

    /// A reset ends the conversation, but a process may still be waiting by ID.
    /// Give that question a separate key so a new ask cannot join it and its
    /// answer cannot create a delivery for the new conversation.
    pub fn reset_session_asks(
        &self,
        w: Write<'_>,
        session: &str,
        waiting: &std::collections::BTreeSet<String>,
    ) -> Result<(), String> {
        self.write_tx(|conn| {
            conn.execute(
                "DELETE FROM notification_deliveries WHERE surface='session_inbox' AND firing='answer'
                 AND notification IN (SELECT id FROM notifications WHERE session=?1)",
                &[session.into()],
            )?;
            let prefix = format!("session/{session}/ask/");
            for candidate in conn.query(
                &format!("SELECT {COLUMNS} FROM notifications WHERE session=?1
                    AND state<>'resolved' AND kind='needs_you' AND need='question'"),
                &[session.into()],
            )? {
                let row = decode(&candidate)?;
                if !row.key.starts_with(&prefix) {
                    continue;
                }
                if waiting.contains(&row.id) {
                    if row.decision().is_some_and(|d| d.requested) {
                        decision::retire_request(conn, &row.id)?;
                    }
                    conn.execute(
                        "UPDATE notifications SET key='session/'||session||'/waiting/'||id WHERE id=?1",
                        &[row.id.into()],
                    )?;
                } else {
                    step_in(conn, &w, row, &Step::Resolve(Reason::Withdrawn))?
                        .map_err(|_| "an open question refused withdrawal".to_owned())?;
                }
            }
            // [queue.person-answers] A request from the new conversation cannot replay
            // an answer given in the previous one.
            conn.execute(
                "DELETE FROM _vapor_notification_decisions WHERE notification IN
                 (SELECT id FROM notifications WHERE session=?1 AND state='resolved'
                    AND signal IN ('decision','comparison'))",
                &[session.into()],
            )?;
            Ok(())
        })
    }

    /// After a reset, the last reader can disappear on a disconnect or restart.
    pub fn asks_waiting_after_reset(&self) -> Result<Vec<String>, String> {
        self.read(|conn| {
            Ok(conn
                .query(
                    "SELECT id FROM notifications WHERE state<>'resolved'
             AND key='session/'||session||'/waiting/'||id",
                    &[],
                )?
                .iter()
                .map(|row| row.get_string(0))
                .collect())
        })
    }

    /// Answers not yet returned to their waiting process or queued in its inbox.
    pub fn pending_ask_answers(&self, through: u64) -> Result<Vec<NotificationRow>, String> {
        self.read(|conn| {
            conn.query(
                &format!(
                    "SELECT {COLUMNS} FROM notifications WHERE id IN \
                (SELECT notification FROM notification_deliveries \
                 WHERE surface='session_inbox' AND firing='answer' AND at<=?1) \
                 ORDER BY changed, id"
                ),
                &[int(through)],
            )?
            .iter()
            .map(decode)
            .collect()
        })
    }

    /// The clock may have read the answer or evidence request before a reset,
    /// a replacement, or an HTTP receipt. Transfer only a matching pending
    /// delivery and retire it in the same transaction.
    pub fn enqueue_ask_answer(&self, put: &InboxPut<'_>, now: u64) -> Result<Queued, String> {
        let (id, firing) = match put.id.strip_prefix("ask/info/") {
            Some(id) => (id, "request_info"),
            None => (
                put.id.strip_prefix("ask/").ok_or("invalid answer key")?,
                "answer",
            ),
        };
        self.write_tx(|conn| {
            let added = conn.execute(
                "INSERT OR IGNORE INTO session_inbox(id,session,wrapper_session,text,source,state,created)
                 SELECT ?1,?2,?3,?4,'ask','queued',?5 FROM notification_deliveries d
                 JOIN notifications n ON n.id=d.notification
                 WHERE d.notification=?6 AND d.surface='session_inbox' AND d.firing=?7
                   AND n.session=?2 AND n.title<>''",
                &[put.id.into(), put.session.into(), put.wrapper_session.into(), put.text.into(),
                  now.into(), id.into(), firing.into()],
            )?;
            if added == 0 && conn.query_cached(
                "SELECT 1 FROM session_inbox WHERE id=?1 AND session=?2 AND source='ask'",
                &[put.id.into(), put.session.into()],
            )?.is_empty() {
                return Ok(Queued::NoSession);
            }
            forget_delivery(conn, id, firing)?;
            Ok(if added > 0 { Queued::Queued } else { Queued::AlreadyQueued })
        })
    }

    /// A direct read can also beat the wrapper to a message already in the inbox.
    pub fn finish_ask_answer(&self, id: &str) -> Result<(), String> {
        self.write_tx(|conn| {
            forget_delivery(conn, id, "answer")?;
            conn.execute(
                "DELETE FROM session_inbox WHERE id='ask/'||?1 AND source='ask' AND state='queued'",
                &[id.into()],
            )?;
            Ok(())
        })
    }

    /// The unresolved record with `key`, if there is one.
    pub fn unresolved_notification(&self, key: &str) -> Result<Option<NotificationRow>, String> {
        self.read(|conn| unresolved(conn, key))
    }

    /// The newest record with `key`, resolved or not.
    pub fn newest_notification(&self, key: &str) -> Result<Option<NotificationRow>, String> {
        self.read(|conn| {
            by(
                conn,
                "key = ?1 ORDER BY opened DESC, rowid DESC LIMIT 1",
                key,
            )
        })
    }

    /// Whether the request `request_id` asked the question `id`.
    pub fn notification_asked_by(&self, id: &str, request_id: &str) -> Result<bool, String> {
        self.read(|conn| {
            let rows = conn.query(
                "SELECT 1 FROM notification_commands \
                 WHERE request_id = ?1 AND notification = ?2 AND verb IN ('open','decision')",
                &[request_id.into(), id.into()],
            )?;
            Ok(!rows.is_empty())
        })
    }

    /// One record.
    pub fn notification(&self, id: &str) -> Result<Option<NotificationRow>, String> {
        self.read(|conn| by(conn, &format!("id = ?1 AND {}", visible_results(false)), id))
    }

    /// Records, unresolved first by when they opened; with `all`, resolved ones too.
    pub fn notifications(&self, query: &ListQuery) -> Result<Vec<NotificationRow>, String> {
        self.read(|conn| Self::notification_rows(conn, query, false))
    }

    /// The API reads the global count and the requested page in one snapshot,
    /// even if recovery commits between those two queries.
    pub fn notification_page(
        &self,
        query: Option<&ListQuery>,
        recovering: bool,
    ) -> Result<(u64, Vec<NotificationRow>), String> {
        self.read(|conn| {
            conn.with_snapshot(|conn| {
                let count = Self::queue_rows(conn, COUNT_FOR_PERSON, recovering)?
                    .first()
                    .map_or(0, |row| row.get_u64(0));
                let rows = match query {
                    Some(query) => Self::notification_rows(conn, query, recovering)?,
                    None => Vec::new(),
                };
                Ok((count, rows))
            })
        })
    }

    fn notification_rows(
        conn: &SqliteConn,
        query: &ListQuery,
        recovering: bool,
    ) -> Result<Vec<NotificationRow>, String> {
        let mut clauses = vec![
            "kind = 'needs_you'".to_owned(),
            LEADS_SOMEWHERE.to_owned(),
            visible_results(recovering),
        ];
        let mut params = Vec::new();
        if !query.all {
            clauses.push("state <> 'resolved'".to_owned());
        }
        if let Some(session) = &query.session {
            params.push(SqlVal::from(session.as_str()));
            clauses.push(format!("session = ?{}", params.len()));
        }
        let filter = clauses.join(" AND ");
        params.push(int(query.limit.clamp(1, 1000) as u64));
        conn.query(
            &format!(
                "SELECT {COLUMNS} FROM notifications WHERE {filter} \
                 ORDER BY state = 'resolved', opened DESC, id LIMIT ?{}",
                params.len()
            ),
            &params,
        )?
        .iter()
        .map(decode)
        .collect()
    }

    // The full queue includes postponed requests and decisions awaiting evidence.
    fn needs_you_rows(&self, columns: &str) -> Result<Vec<SqlRow>, String> {
        self.read(|conn| Self::queue_rows(conn, columns, false))
    }

    fn queue_rows(
        conn: &SqliteConn,
        columns: &str,
        recovering: bool,
    ) -> Result<Vec<SqlRow>, String> {
        conn.query(
            &format!(
                "SELECT {columns} FROM notifications WHERE {NEEDS_PERSON} AND {LEADS_SOMEWHERE} AND {}",
                visible_results(recovering)
            ),
            &[],
        )
    }

    /// Read the whole queue in one snapshot. A limit before the screen orders it
    /// would hide the requests that have waited longest.
    pub fn needs_you(&self) -> Result<Vec<NotificationRow>, String> {
        self.home_queue(false)
    }

    /// [queue.changed] Skip unverified results before decoding. A damaged
    /// result must not hide unrelated questions during startup recovery.
    pub fn home_queue(&self, recovering: bool) -> Result<Vec<NotificationRow>, String> {
        self.read(|conn| Self::queue_rows(conn, COLUMNS, recovering))?
            .iter()
            .map(decode)
            .collect()
    }

    /// Count requests for the person, including those they postponed.
    pub fn needs_you_count(&self) -> Result<u64, String> {
        Ok(self
            .needs_you_rows(COUNT_FOR_PERSON)?
            .first()
            .map_or(0, |row| row.get_u64(0)))
    }

    /// The latest time a person put off a request until.
    pub fn last_snooze(&self) -> Result<Option<Timestamp>, String> {
        Ok(self
            .needs_you_rows("MAX(snoozed_until)")?
            .first()
            .and_then(|row| opt_ms(row, 0)))
    }

    /// What the queue has for one session, in no order. Such a record leads to its session.
    pub fn session_needs(&self, session: &str) -> Result<Vec<NotificationRow>, String> {
        self.read(|conn| {
            conn.query(
                &format!(
                    "SELECT {COLUMNS} FROM notifications WHERE session = ?1 AND {NEEDS_PERSON}"
                ),
                &[session.into()],
            )?
            .iter()
            .map(decode)
            .collect()
        })
    }

    /// Whether this session still has an unresolved request for the person.
    pub fn session_needs_you(&self, session: &str) -> Result<bool, String> {
        self.read(|conn| {
            let rows = conn.query(
                &format!(
                    "SELECT 1 FROM notifications WHERE session = ?1 AND {NEEDS_PERSON} LIMIT 1"
                ),
                &[session.into()],
            )?;
            Ok(!rows.is_empty())
        })
    }

    /// Every session that names an unresolved record.
    pub fn sessions_with_open_notifications(&self) -> Result<Vec<String>, String> {
        self.read(|conn| {
            Ok(conn
                .query(
                    "SELECT DISTINCT session FROM notifications \
                     WHERE kind = 'needs_you' AND state <> 'resolved' AND session IS NOT NULL",
                    &[],
                )?
                .iter()
                .map(|row| row.get_string(0))
                .collect())
        })
    }

    /// Records whose expiry or snooze end has come by `now`.
    pub fn notifications_due(&self, now: Timestamp, limit: usize) -> Result<Vec<String>, String> {
        self.read(|conn| {
            Ok(conn
                .query(
                    "SELECT id FROM notifications \
                     WHERE kind = 'needs_you' AND due IS NOT NULL AND due <= ?1 \
                     ORDER BY due LIMIT ?2",
                    &[int(now.millis()), int(limit as u64)],
                )?
                .iter()
                .map(|row| row.get_string(0))
                .collect())
        })
    }

    /// Brings a session's records from what it reports up to date in one
    /// transaction: the record for `current`, the need it reports now, opens or
    /// updates, and every other record Vapor opened from its reports resolves, as
    /// `cleared` while the session runs and `withdrawn` once it ended. Records an
    /// agent declared can outlive the session if they have a deadline or belong to a mission.
    /// Returns how many records it opened or resolved.
    pub fn sync_session_needs(
        &self,
        w: Write<'_>,
        session: &str,
        current: Option<(&str, Content)>,
        ended: bool,
    ) -> Result<usize, String> {
        let prefix = format!("session/{session}/pause/");
        self.write_tx(|conn| {
            let open: Vec<NotificationRow> = conn
                .query(
                    &format!(
                        "SELECT {COLUMNS} FROM notifications \
                         WHERE kind = 'needs_you' AND session = ?1 AND state <> 'resolved'"
                    ),
                    &[session.into()],
                )?
                .iter()
                .map(decode)
                .collect::<Result<_, _>>()?;
            let mut changed = 0;
            for row in open {
                let from_reports = row.key.starts_with(&prefix);
                // [queue.changed] An interrupted login switch can leave a
                // record with the same key. Start a new request for its new owner.
                let keep = current.as_ref().is_some_and(|(key, content)| {
                    *key == row.key && content.refs.harness == row.content.refs.harness
                });
                if ended && row.has_question_deadline() {
                    continue;
                }
                // [queue.person-answers] A mission can receive an answer after
                // exit. Only the asking session can revise a decision.
                if ended
                    && !from_reports
                    && let Some(mission) = &row.content.refs.mission
                    && !row.decision().is_some_and(|d| d.requested)
                    && crate::missions::keeps_questions(conn, mission)?
                {
                    continue;
                }
                let reason = match (ended, from_reports) {
                    (true, _) => Reason::Withdrawn,
                    (false, true) if !keep => Reason::Cleared,
                    _ => continue,
                };
                step_in(conn, &w, row, &Step::Resolve(reason))?
                    .map_err(|_| "an unresolved record refused to resolve".to_owned())?;
                changed += 1;
            }
            if let Some((key, content)) = current.filter(|_| !ended) {
                let id = fresh_id()?;
                let (_, opened) = open_in(conn, &w, &id, key, content)?;
                changed += usize::from(opened);
            }
            Ok(changed)
        })
    }

    /// Clears the text of records resolved before `before`: the body, the detail, a
    /// declared title, and the text of the answer. Forgets request ids older than it,
    /// with the responses they stored. At most `limit` rows each. Returns how many
    /// rows it changed.
    pub fn prune_notification_text(&self, before: u64, limit: usize) -> Result<usize, String> {
        self.write_tx(|conn| {
            let cleared = conn.execute(
                "UPDATE notifications SET body = NULL, detail = NULL, \
                 title = CASE WHEN origin = 'declared' THEN '' ELSE title END, \
                 resolution = json_remove(resolution, '$.text') WHERE id IN \
                 (SELECT id FROM notifications WHERE state = 'resolved' AND changed < ?1 \
                  AND (body IS NOT NULL OR detail IS NOT NULL \
                       OR (origin = 'declared' AND title <> '') \
                       OR json_extract(resolution, '$.text') IS NOT NULL) LIMIT ?2)",
                &[int(before), int(limit as u64)],
            )?;
            let forgotten = conn.execute(
                "DELETE FROM notification_commands WHERE request_id IN \
                 (SELECT request_id FROM notification_commands WHERE created < ?1 LIMIT ?2)",
                &[int(before), int(limit as u64)],
            )?;
            Ok(cleared + forgotten)
        })
    }
}

fn pending_delivery(
    conn: &SqliteConn,
    id: &str,
    firing: &str,
    at: Timestamp,
) -> Result<(), String> {
    conn.execute(
        "INSERT OR IGNORE INTO notification_deliveries
         (notification,surface,device,round,state,firing,at)
         VALUES(?1,'session_inbox','',0,'pending',?2,?3)",
        &[id.into(), firing.into(), int(at.millis())],
    )?;
    Ok(())
}

fn forget_delivery(conn: &SqliteConn, id: &str, firing: &str) -> Result<(), String> {
    conn.execute(
        "DELETE FROM notification_deliveries WHERE notification=?1
         AND surface='session_inbox' AND firing=?2",
        &[id.into(), firing.into()],
    )?;
    Ok(())
}

/// A new record id: `ntf_` and 16 random hex digits.
pub fn fresh_id() -> Result<String, String> {
    use std::io::Read;
    let mut bytes = [0u8; 8];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("no random bytes for a notification id: {e}"))?;
    Ok(format!(
        "ntf_{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ))
}

#[cfg(test)]
mod tests {
    mod decision;

    use super::*;
    use vapor_notify::{AnswerPath, Origin, Request, RequestAction};

    fn store() -> VaporStore {
        VaporStore::open_in_memory("host-a").unwrap()
    }

    fn t(ms: u64) -> Timestamp {
        Timestamp::from_millis(1_800_000_000_000 + ms)
    }

    fn w(now: Timestamp, request_id: Option<&str>) -> Write<'_> {
        Write {
            host: "host-a",
            request_id,
            writer: "user",
            trust: Trust::Internal,
            now,
        }
    }

    pub(crate) fn asked(session: &str) -> Content {
        Content {
            need: Need::Question,
            origin: Origin {
                how: How::Declared,
                signal: "agent".into(),
            },
            urgency: Urgency::Active,
            title: "Which database?".into(),
            body: Some("Staging or production".into()),
            detail: None,
            request: Some(Request {
                answer: None,
                actions: ["reply", "open"]
                    .iter()
                    .map(|id| RequestAction {
                        id: (*id).into(),
                        label: (*id).into(),
                        surfaces: Vec::new(),
                    })
                    .collect(),
                answer_path: AnswerPath::Mailbox,
                expires: None,
            }),
            group: None,
            refs: Refs {
                session: Some(session.into()),
                ..Refs::default()
            },
        }
    }

    fn events(db: &VaporStore, event_type: &str) -> Vec<vapor_events::Event> {
        db.events_after(
            "",
            0,
            500,
            &crate::EventFilter {
                event_type: Some(event_type.into()),
                subject: None,
            },
        )
        .unwrap()
        .events
    }

    fn reply(text: &str) -> Step {
        Step::Answer {
            given: Given {
                action: "reply".into(),
                value: None,
                text: Some(text.into()),
            },
            seen: None,
        }
    }

    #[test]
    fn a_need_reported_again_updates_its_record_until_it_resolves() {
        let db = store();
        let first = db
            .open_notification(w(t(0), Some("r1")), "ntf_1", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        assert_eq!(first["opened"], true);
        // The same request again answers as the first did and changes nothing.
        let repeat = db
            .open_notification(w(t(1), Some("r1")), "ntf_x", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        assert_eq!(repeat, first);
        let second = db
            .open_notification(w(t(2), Some("r2")), "ntf_2", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        assert_eq!(second["opened"], false);
        assert_eq!(second["notification"]["id"], "ntf_1");
        assert_eq!(second["notification"]["count"], 2);
        assert_eq!(events(&db, "notification.opened").len(), 1);
        assert_eq!(events(&db, "notification.updated").len(), 1);
        db.notification_step(w(t(3), None), "ntf_1", &Step::Resolve(Reason::Withdrawn))
            .unwrap()
            .unwrap();
        let third = db
            .open_notification(w(t(4), Some("r3")), "ntf_3", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        assert_eq!(
            third["notification"]["id"], "ntf_3",
            "a resolved key opens anew"
        );
        // The store itself holds the rule: a second unresolved row with the key is refused.
        let guard = db.inner.lock().unwrap();
        let mut row = decode(
            &guard
                .conn
                .query(
                    &format!("SELECT {COLUMNS} FROM notifications WHERE id = 'ntf_3'"),
                    &[],
                )
                .unwrap()[0],
        )
        .unwrap();
        row.id = "ntf_4".into();
        assert!(write(&guard.conn, &row, true, t(5)).is_err());
    }

    // [queue.answer-once] The 0.7.85 caller knows only the ID.
    #[test]
    fn an_old_waiter_sees_replacement_even_after_the_new_question_is_answered() {
        let db = store();
        db.open_notification(w(t(1), None), "ntf_a", "ask/key", asked("s1"))
            .unwrap()
            .unwrap();
        let mut changed = asked("s1");
        changed.body = Some("Production or local".into());
        // A failed insert must roll back the resolution too.
        assert!(
            db.open_notification(w(t(1), None), "ntf_a", "ask/key", changed.clone())
                .is_err()
        );
        assert!(
            db.notification("ntf_a")
                .unwrap()
                .unwrap()
                .life
                .resolution
                .is_none()
        );
        let next = db
            .open_notification(w(t(1), None), "ntf_b", "ask/key", changed)
            .unwrap()
            .unwrap();
        assert_eq!(next["notification"]["id"], "ntf_b");
        assert_eq!(
            db.newest_notification("ask/key").unwrap().unwrap().id,
            "ntf_b"
        );
        assert_eq!(next["opened"], true);
        assert!(matches!(
            db.notification_step(w(t(2), None), "ntf_a", &reply("local"))
                .unwrap(),
            Err(Refusal::Resolved(_))
        ));
        db.notification_step(w(t(3), None), "ntf_b", &reply("local"))
            .unwrap()
            .unwrap()
            .unwrap();
        let old = db
            .notification("ntf_a")
            .unwrap()
            .unwrap()
            .life
            .resolution
            .unwrap();
        assert_eq!(old.reason, Reason::Superseded);
        assert!(old.text.is_none() && old.value.is_none());
        assert_eq!(
            db.notification("ntf_b")
                .unwrap()
                .unwrap()
                .life
                .resolution
                .unwrap()
                .text
                .as_deref(),
            Some("local")
        );
    }

    #[test]
    fn a_replayed_answer_receipt_binds_the_choice_and_observed_generation() {
        let db = store();
        db.open_notification(w(t(10), None), "ntf_1", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        let submit = |step: &Step| {
            db.notification_step(w(t(20), Some("person-reply")), "ntf_1", step)
                .unwrap()
        };
        let committed = db
            .notification_step_receipt(
                w(t(20), Some("person-reply")),
                "ntf_1",
                &reply("staging"),
                None,
            )
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(committed.applied);
        let original = Some(committed.response);
        assert_eq!(submit(&reply("staging")).unwrap(), original);
        let replay = db
            .notification_step_receipt(
                w(t(20), Some("person-reply")),
                "ntf_1",
                &reply("staging"),
                None,
            )
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            !replay.applied,
            "an identical retry cannot trigger delivery again"
        );
        assert!(matches!(
            submit(&reply("production")),
            Err(Refusal::Invalid(_))
        ));
        let Step::Answer { given, .. } = reply("staging") else {
            unreachable!()
        };
        assert!(matches!(
            submit(&Step::Answer {
                given,
                seen: Some(t(10))
            }),
            Err(Refusal::Invalid(_))
        ));
        assert_eq!(events(&db, "notification.answered").len(), 1);
    }

    #[test]
    fn an_authorized_retry_of_a_pre_upgrade_receipt_uses_its_stored_wire_version() {
        let db = store();
        db.open_notification(w(t(10), None), "ntf_1", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        let at = |seen| Step::Answer {
            given: Given {
                action: "reply".into(),
                text: Some("staging".into()),
                value: None,
            },
            seen: Some(t(seen)),
        };
        let submit = |step: &Step| {
            db.notification_step(w(t(20), Some("legacy")), "ntf_1", step)
                .unwrap()
        };
        let first = submit(&at(10)).unwrap();
        // Simulate the receipt of a previous host, which kept only the wire response.
        db.inner
            .lock()
            .unwrap()
            .conn
            .execute("DELETE FROM _vapor_notification_answer_inputs", &[])
            .unwrap();
        assert_eq!(submit(&at(10)).unwrap(), first);
        assert!(matches!(submit(&at(9)), Err(Refusal::Invalid(_))));
        assert!(matches!(
            submit(&reply("production")),
            Err(Refusal::Invalid(_))
        ));
        assert_eq!(events(&db, "notification.answered").len(), 1);
    }

    #[test]
    fn concurrent_clients_recover_the_same_disposition_after_restart_and_retention() {
        let dir = std::env::temp_dir().join(format!(
            "vapor-notification-concurrency-{}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("host.db");
        let db = VaporStore::open(&path, "host-a").unwrap();
        db.open_notification(w(t(10), None), "ntf_1", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        let gate = std::sync::Barrier::new(2);
        let mac = VaporStore::open(&path, "host-a").unwrap();
        let phone = VaporStore::open(&path, "host-a").unwrap();
        let submit = |peer: VaporStore, id, text| {
            gate.wait();
            let result = peer
                .notification_step(w(t(20), Some(id)), "ntf_1", &reply(text))
                .unwrap();
            match result {
                Ok(Some(v)) => (
                    true,
                    v["notification"]["resolution"]["text"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                ),
                Err(Refusal::Resolved(r)) => (false, r.text.unwrap()),
                other => panic!("expected one committed or recovered answer, got {other:?}"),
            }
        };
        let (a, b) = std::thread::scope(|s| {
            let a = s.spawn(|| submit(mac, "mac", "first"));
            let b = s.spawn(|| submit(phone, "phone", "second"));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_ne!(a.0, b.0);
        assert_eq!(a.1, b.1);
        drop(db);
        let reopened = VaporStore::open(&path, "host-a").unwrap();
        let stored = reopened.notification("ntf_1").unwrap().unwrap();
        assert_eq!(stored.life.resolution.unwrap().text, Some(a.1));
        assert_eq!(events(&reopened, "notification.answered").len(), 1);
        assert_eq!(reopened.needs_you_count().unwrap(), 0);
        assert!(
            reopened
                .prune_notification_text(t(21).millis(), 10)
                .unwrap()
                > 0
        );
        assert!(
            reopened
                .inner
                .lock()
                .unwrap()
                .conn
                .query("SELECT 1 FROM _vapor_notification_answer_inputs", &[],)
                .unwrap()
                .is_empty()
        );
        drop(reopened);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_current_request_must_still_accept_mailbox_answers() {
        let db = store();
        db.open_notification(w(t(10), None), "ntf_1", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        let mut edited = asked("s1");
        edited.request.as_mut().unwrap().answer_path = AnswerPath::Client;
        db.open_notification(w(t(11), None), "ntf_2", "k/1", edited)
            .unwrap()
            .unwrap();
        assert!(matches!(
            db.notification_step(w(t(12), Some("a")), "ntf_2", &reply("staging"))
                .unwrap(),
            Err(Refusal::Invalid(_))
        ));
        assert!(events(&db, "notification.answered").is_empty());
    }

    #[test]
    fn answering_at_the_deadline_cannot_overtake_a_late_clock_tick() {
        let db = store();
        let mut need = asked("s1");
        need.request.as_mut().unwrap().expires = Some(t(100));
        db.open_notification(w(t(10), None), "ntf_1", "k/1", need)
            .unwrap()
            .unwrap();
        let result = db
            .notification_step(w(t(100), Some("late")), "ntf_1", &reply("late"))
            .unwrap();
        assert!(matches!(result, Err(Refusal::Resolved(r)) if r.reason==Reason::Expired));
        assert_eq!(db.needs_you_count().unwrap(), 0);
        assert!(events(&db, "notification.answered").is_empty());
    }

    #[test]
    fn two_answers_yield_one_applied_and_the_second_learns_which() {
        let db = store();
        db.open_notification(w(t(0), None), "ntf_1", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        let first = db
            .notification_step(w(t(1), Some("a1")), "ntf_1", &reply("staging"))
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(first["notification"]["state"], "resolved");
        // The same request again: the stored answer, no second event.
        let again = db
            .notification_step(w(t(2), Some("a1")), "ntf_1", &reply("staging"))
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(again, first);
        let Err(Refusal::Resolved(applied)) = db
            .notification_step(w(t(3), Some("a2")), "ntf_1", &reply("production"))
            .unwrap()
        else {
            panic!("the second answer must be refused");
        };
        assert_eq!(applied.text.as_deref(), Some("staging"));
        assert_eq!(events(&db, "notification.answered").len(), 1);
        let answered = &events(&db, "notification.answered")[0];
        assert_eq!(answered.data["action"], "reply");
        assert!(
            !answered.data.to_string().contains("staging"),
            "event data never holds the answer's text"
        );
        // A request id is one request.
        assert!(matches!(
            db.notification_step(w(t(4), Some("a1")), "ntf_1", &Step::Acknowledge)
                .unwrap(),
            Err(Refusal::Invalid(_))
        ));
    }

    #[test]
    // [sessions.live] [missions.fuel] Remember a request even after it was
    // answered. A passive follow-up never appears as a stop.
    fn fuel_markers_use_only_the_time_and_owner_of_active_requests() {
        let db = store();
        let now = t(0).millis() / 1_000;
        let mut question = asked("s1");
        question.refs.mission = Some("job".into());
        db.open_notification(w(t(600), None), "n1", "k/1", question)
            .unwrap()
            .unwrap();
        db.sync_session_needs(w(t(900), None), "s1", None, true)
            .unwrap();
        let mut update = asked("s1");
        update.urgency = Urgency::Passive;
        db.open_notification(w(t(950), None), "n2", "k/2", update)
            .unwrap()
            .unwrap();
        db.fuel_events(now + 1, now + 10, |_| panic!("outside the window"))
            .unwrap();
        let mut events = Vec::new();
        db.fuel_events(now, now, |page| events.extend(page))
            .unwrap();
        assert_eq!(
            events,
            [crate::used::FuelMark::Request {
                task: Some("s1".into()),
                mission: Some("job".into()),
                at: now
            }]
        );
    }

    // [sessions.live] More than four thousand unrelated newer requests
    // can share a timestamp. Reach both ends without repeating a page.
    #[test]
    fn a_busy_archive_cannot_hide_an_earlier_request() {
        let db = store();
        let now = t(0).millis() / 1_000;
        db.open_notification(w(t(0), None), "first", "k/1", asked("selected"))
            .unwrap()
            .unwrap();
        db.write_tx(|conn| conn.exec_batch(
            "WITH RECURSIVE many(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM many WHERE n<4096)
             INSERT INTO notifications
                (id,key,kind,origin,signal,urgency,session,title,refs,state,count,round,opened,updated,changed)
             SELECT 'more-'||n,'other-'||n,kind,origin,signal,urgency,'other',title,refs,
                    state,count,round,opened+1,updated+1,changed+1
             FROM many,notifications WHERE id='first'"
        )).unwrap();
        db.open_notification(w(t(2), None), "last", "k/2", asked("final"))
            .unwrap()
            .unwrap();
        let mut pages = 0;
        let mut tasks = Vec::new();
        db.fuel_events(now, now, |page| {
            pages += 1;
            for mark in page {
                let crate::used::FuelMark::Request { task: Some(id), .. } = mark else {
                    panic!("expected a session request")
                };
                tasks.push(id);
            }
        })
        .unwrap();
        assert!(pages > 1);
        assert_eq!(tasks.len(), 4098);
        assert_eq!(tasks[0], "selected");
        assert_eq!(tasks[4097], "final");
    }

    #[test]
    fn the_count_holds_open_needs_that_are_not_passive() {
        let db = store();
        db.open_notification(w(t(0), None), "ntf_1", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        let mut followup = asked("s1");
        followup.need = Need::Followup;
        followup.urgency = Urgency::Passive;
        db.open_notification(w(t(0), None), "ntf_2", "k/2", followup)
            .unwrap()
            .unwrap();
        db.open_notification(w(t(0), None), "ntf_4", "k/4", asked("s2"))
            .unwrap()
            .unwrap();
        assert_eq!(db.needs_you_count().unwrap(), 2);
        assert!(db.session_needs_you("s1").unwrap());
        assert!(db.session_needs_you("s2").unwrap());
        assert!(!db.session_needs_you("s3").unwrap());
        for session in ["s1", "s2", "s3"] {
            let mut queue = db.needs_you().unwrap();
            queue.retain(|row| row.content.refs.session.as_deref() == Some(session));
            assert_eq!(db.session_needs(session).unwrap(), queue);
        }
        // Acknowledged and snoozed records are open, and count.
        db.notification_step(w(t(1), None), "ntf_1", &Step::Acknowledge)
            .unwrap()
            .unwrap();
        db.notification_step(w(t(1), None), "ntf_4", &Step::Snooze(t(100)))
            .unwrap()
            .unwrap();
        assert_eq!(db.needs_you_count().unwrap(), 2);
        // Every record is listed, the passive one included.
        let listed = db
            .notifications(&ListQuery {
                limit: 50,
                ..ListQuery::default()
            })
            .unwrap();
        assert_eq!(listed.len(), 3);
        let mut ids: Vec<_> = db
            .needs_you()
            .unwrap()
            .into_iter()
            .map(|row| row.id)
            .collect();
        ids.sort();
        assert_eq!(ids, ["ntf_1", "ntf_4"]);
        assert_eq!(db.last_snooze().unwrap(), Some(t(100)));
        db.notification_step(w(t(3), None), "ntf_1", &Step::Resolve(Reason::Cleared))
            .unwrap()
            .unwrap();
        assert_eq!(db.needs_you_count().unwrap(), 1);
        assert!(
            !db.session_needs_you("s1").unwrap(),
            "the passive follow-up remains"
        );
        assert!(db.session_needs_you("s2").unwrap());
        let only_s1 = db
            .notifications(&ListQuery {
                session: Some("s1".into()),
                limit: 50,
                ..ListQuery::default()
            })
            .unwrap();
        assert_eq!(only_s1.len(), 1);
    }

    #[test]
    fn a_session_that_stops_needing_you_resolves_its_record_as_cleared() {
        let db = store();
        let detected = |need: Need| {
            let mut content = asked("s1");
            content.need = need;
            content.origin = Origin {
                how: How::Detected,
                signal: "terminal".into(),
            };
            content.request = Some(Request::open_only());
            content
        };
        let key = vapor_notify::pause_key("s1", Need::Permission);
        db.open_notification(w(t(0), None), "ntf_ask", "session/s1/ask/q1", asked("s1"))
            .unwrap()
            .unwrap();
        assert_eq!(
            db.sync_session_needs(
                w(t(1), None),
                "s1",
                Some((&key, detected(Need::Permission))),
                false
            )
            .unwrap(),
            1
        );
        let open = db
            .notifications(&ListQuery {
                session: Some("s1".into()),
                limit: 9,
                ..ListQuery::default()
            })
            .unwrap();
        assert_eq!(open.len(), 2);
        // The same need again only updates; another need clears the first.
        db.sync_session_needs(
            w(t(2), None),
            "s1",
            Some((&key, detected(Need::Permission))),
            false,
        )
        .unwrap();
        let question = vapor_notify::pause_key("s1", Need::Question);
        db.sync_session_needs(
            w(t(3), None),
            "s1",
            Some((&question, detected(Need::Question))),
            false,
        )
        .unwrap();
        db.sync_session_needs(w(t(4), None), "s1", None, false)
            .unwrap();
        let all = db
            .notifications(&ListQuery {
                all: true,
                limit: 9,
                ..ListQuery::default()
            })
            .unwrap();
        let reasons: Vec<(String, Option<Reason>)> = all
            .iter()
            .map(|row| {
                (
                    row.key.clone(),
                    row.life.resolution.as_ref().map(|r| r.reason),
                )
            })
            .collect();
        assert!(reasons.contains(&(key.clone(), Some(Reason::Cleared))));
        assert!(reasons.contains(&(question.clone(), Some(Reason::Cleared))));
        assert!(
            reasons.contains(&("session/s1/ask/q1".into(), None)),
            "the agent's own question stays while the session runs"
        );
        db.sync_session_needs(w(t(5), None), "s1", None, true)
            .unwrap();
        assert_eq!(
            db.notification("ntf_ask")
                .unwrap()
                .unwrap()
                .life
                .resolution
                .unwrap()
                .reason,
            Reason::Withdrawn
        );
    }

    #[test]
    fn a_request_that_leads_nowhere_stays_open_and_no_list_or_count_has_it() {
        let db = store();
        // As 0.7.84 wrote it for a file that it held back.
        let mut held = asked("s1");
        held.need = Need::Review;
        held.origin = Origin {
            how: How::Detected,
            signal: "files.screen".into(),
        };
        (held.request, held.refs) = (None, Refs::default());
        let open = |id: &str, key: &str, content: &Content| {
            db.open_notification(w(t(0), None), id, key, content.clone())
                .unwrap()
                .unwrap();
        };
        // In the count, the person's list, the list of what is open, and the list of everything.
        let seen = || {
            let listed = |all| {
                let query = ListQuery {
                    all,
                    limit: 50,
                    ..ListQuery::default()
                };
                db.notifications(&query).unwrap().len()
            };
            let count = db.needs_you_count().unwrap() as usize;
            [
                count,
                db.needs_you().unwrap().len(),
                listed(false),
                listed(true),
            ]
        };
        open("ntf_file", "files.screen/f1", &held);
        assert_eq!(seen(), [0; 4]);
        let kept = db.unresolved_notification("files.screen/f1").unwrap();
        assert!(kept.is_some(), "0.7.84 would give the file to sessions");
        // Any of these is something to open, or a way to answer.
        let mut others = [held.clone(), held.clone(), held.clone(), held];
        others[0].refs.session = Some("s1".into());
        others[1].refs.mission = Some("m1".into());
        others[2].refs.harness = Some("claude:work".into());
        others[3].request = asked("s1").request;
        for (n, content) in (1..).zip(&others) {
            open(&format!("ntf_{n}"), &format!("k/{n}"), content);
            assert_eq!(seen(), [n; 4]);
        }
    }

    #[test]
    fn a_report_that_an_older_vapor_kept_stays_in_the_table_and_nothing_reads_it() {
        let db = store();
        db.open_notification(w(t(0), None), "ntf_1", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        let seen = || {
            let all = ListQuery {
                all: true,
                limit: 50,
                ..ListQuery::default()
            };
            [
                db.notifications(&all).unwrap().len(),
                db.needs_you().unwrap().len(),
                db.sessions_with_open_notifications().unwrap().len(),
                db.notifications_due(t(9), 10).unwrap().len(),
                usize::from(db.notification("ntf_1").unwrap().is_some()),
                usize::from(db.unresolved_notification("k/1").unwrap().is_some()),
            ]
        };
        let sql = "UPDATE notifications SET due = ?1";
        let at = int(t(5).millis());
        db.inner.lock().unwrap().conn.execute(sql, &[at]).unwrap();
        assert_eq!(seen(), [1; 6]);

        let sql = "UPDATE notifications SET kind = 'report', need = NULL, request = NULL";
        db.inner.lock().unwrap().conn.execute(sql, &[]).unwrap();
        assert_eq!(seen(), [0; 6]);
        let done = Step::Resolve(Reason::Cleared);
        assert!(matches!(
            db.notification_step(w(t(9), None), "ntf_1", &done),
            Ok(Ok(None))
        ));
        // The end of its session doesn't touch it.
        let ended = db.sync_session_needs(w(t(9), None), "s1", None, true);
        assert_eq!(ended.unwrap(), 0);
        let sql = "SELECT 1 FROM notifications WHERE kind = 'report' AND state = 'open'";
        let left = db.inner.lock().unwrap().conn.query(sql, &[]).unwrap();
        assert_eq!(left.len(), 1);
    }

    #[test]
    fn a_reminder_that_an_older_vapor_asked_for_wakes_the_clock_once() {
        let db = store();
        db.open_notification(w(t(0), None), "ntf_1", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        let due = || db.notifications_due(t(9), 10).unwrap();
        assert!(due().is_empty());
        let sql = "UPDATE notifications SET remind_at = ?1, due = ?1";
        let at = int(t(5).millis());
        db.inner.lock().unwrap().conn.execute(sql, &[at]).unwrap();
        assert_eq!(due(), ["ntf_1"]);
        db.notification_step(w(t(9), None), "ntf_1", &Step::Due)
            .unwrap()
            .unwrap();
        assert!(due().is_empty());
        assert!(events(&db, "notification.reminded").is_empty());
    }

    #[test]
    fn a_resolved_record_loses_its_body_after_retention() {
        let db = store();
        db.open_notification(w(t(0), None), "ntf_1", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        db.open_notification(w(t(0), None), "ntf_2", "k/2", asked("s1"))
            .unwrap()
            .unwrap();
        db.notification_step(
            w(t(1), Some("r1")),
            "ntf_1",
            &Step::Resolve(Reason::Withdrawn),
        )
        .unwrap()
        .unwrap();
        assert_eq!(db.prune_notification_text(t(1).millis(), 10).unwrap(), 0);
        // The body, the agent's title, and the request id go.
        assert_eq!(db.prune_notification_text(t(2).millis(), 10).unwrap(), 2);
        let pruned = db.notification("ntf_1").unwrap().unwrap();
        assert_eq!(
            (pruned.content.body, pruned.content.title.as_str()),
            (None, "")
        );
        assert!(
            db.notification("ntf_2")
                .unwrap()
                .unwrap()
                .content
                .body
                .is_some()
        );
    }

    // A request id belongs to its writer: the same id from another writer opens
    // nothing and learns nothing, and a request asked again after it resolved, with
    // a new id, opens a new record.
    #[test]
    fn a_request_id_is_one_writers_and_an_answered_key_opens_anew() {
        let db = store();
        let as_writer = |writer: &'static str, id: &'static str| Write {
            writer,
            ..w(t(1), Some(id))
        };
        let first = db
            .open_notification(
                as_writer("session/a", "r1"),
                "ntf_1",
                "session/a/ask/deploy",
                asked("a"),
            )
            .unwrap()
            .unwrap();
        let other = db
            .open_notification(
                as_writer("session/b", "r1"),
                "ntf_2",
                "session/b/ask/deploy",
                asked("b"),
            )
            .unwrap();
        assert!(matches!(other, Err(Refusal::Invalid(_))), "{other:?}");
        assert!(db.notification("ntf_2").unwrap().is_none());
        assert_eq!(first["opened"], true);
        db.notification_step(w(t(2), Some("p1")), "ntf_1", &reply("no"))
            .unwrap()
            .unwrap();
        let again = db
            .open_notification(
                as_writer("session/a", "r2"),
                "ntf_3",
                "session/a/ask/deploy",
                asked("a"),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                again["opened"].clone(),
                again["notification"]["state"].clone()
            ),
            (json!(true), json!("open"))
        );
    }

    // Event data names records by id: no key, title, body, or answer text.
    #[test]
    fn events_carry_no_text_an_agent_or_a_person_wrote() {
        let db = store();
        db.open_notification(
            w(t(0), None),
            "ntf_1",
            "session/a/ask/secret-plan",
            asked("a"),
        )
        .unwrap()
        .unwrap();
        db.notification_step(
            w(t(1), None),
            "ntf_1",
            &reply("the password is in the vault"),
        )
        .unwrap()
        .unwrap();
        let all: Vec<_> = [
            "notification.opened",
            "notification.answered",
            "notification.resolved",
        ]
        .iter()
        .flat_map(|t| events(&db, t))
        .collect();
        assert_eq!(all.len(), 3);
        for event in all {
            let data = event.data.to_string();
            for text in ["secret-plan", "Which database", "Staging", "password"] {
                assert!(!data.contains(text), "{data}");
            }
        }
    }
}
