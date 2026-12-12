// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Notification records in `vapor.db`: one unresolved record per key, each change
//! applied by the lifecycle machine in `vapor-notify` and recorded as a
//! `notification.*` event in the same transaction, the deliveries the built-in
//! triggers write, and the request ids that make each route write idempotent.

use serde_json::{Value, json};
use vapor_events::{Append, Draft, Origin, Subject, Timestamp, Trust};
use vapor_notify::machine::{self, Command, Effect, Lifecycle, Refusal};
use vapor_notify::{Content, Given, How, Kind, Need, Reason, Refs, State, Urgency};

use super::VaporStore;
use crate::events::insert;
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};

// The same active/snoozed person requests counted by every surface, scoped by session for Archive.
const NEEDS_PERSON: &str = "state <> 'resolved' AND kind = 'needs_you' AND urgency <> 'passive'";

const COLUMNS: &str = "id, key, kind, need, origin, signal, urgency, session, mission, harness, \
    title, body, detail, request, refs, grp, state, snoozed_until, resolution, count, round, \
    remind_at, opened, updated";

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
    kind: Kind,
    need: Option<Need>,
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
    round: u32,
    opened: Timestamp,
    updated: Timestamp,
}

impl NotificationRow {
    /// The record as the routes show it.
    pub fn view(&self) -> RecordView<'_> {
        let c = &self.content;
        let l = &self.life;
        RecordView {
            id: &self.id,
            key: &self.key,
            kind: c.kind,
            need: c.need,
            origin: &c.origin,
            urgency: c.urgency,
            passive: !c.counts() && c.kind == Kind::NeedsYou,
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
            round: l.round,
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
        kind: Kind::parse(&row.get_string(2)).ok_or_else(|| bad("kind"))?,
        need: row
            .get_opt_string(3)
            .map(|need| Need::parse(&need).ok_or_else(|| bad("need")))
            .transpose()?,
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
        round: u32::try_from(row.get_u64(20)).unwrap_or(u32::MAX),
        remind_at: opt_ms(row, 21),
        opened: Timestamp::from_millis(row.get_u64(22)),
        updated: Timestamp::from_millis(row.get_u64(23)),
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
        &format!("SELECT {COLUMNS} FROM notifications WHERE {clause}"),
        &[value.into()],
    )?
    .first()
    .map(decode)
    .transpose()
}

fn unresolved(conn: &SqliteConn, key: &str) -> Result<Option<NotificationRow>, String> {
    by(conn, "key = ?1 AND state <> 'resolved'", key)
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
        c.kind.as_str().into(),
        text(c.need.map(|n| n.as_str())),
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
        int(u64::from(l.round)),
        opt_time(l.remind_at),
        int(l.opened.millis()),
        int(l.updated.millis()),
        opt_time(machine::due_at(l, c)),
        int(now.millis()),
    ];
    let sql = if insert {
        format!(
            "INSERT INTO notifications({COLUMNS}, due, changed) VALUES \
             (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, \
              ?20, ?21, ?22, ?23, ?24, ?25, ?26)"
        )
    } else {
        "UPDATE notifications SET key = ?2, kind = ?3, need = ?4, origin = ?5, signal = ?6, \
         urgency = ?7, session = ?8, mission = ?9, harness = ?10, title = ?11, body = ?12, \
         detail = ?13, request = ?14, refs = ?15, grp = ?16, state = ?17, snoozed_until = ?18, \
         resolution = ?19, count = ?20, round = ?21, remind_at = ?22, opened = ?23, \
         updated = ?24, due = ?25, changed = ?26 WHERE id = ?1"
            .to_owned()
    };
    conn.execute(&sql, &values)?;
    Ok(())
}

/// What a step adds to its events' data.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
struct Extra {
    #[serde(skip_serializing_if = "Option::is_none")]
    urgency_rose: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snooze_ended: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    surface: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<&'static str>,
}

/// The data of a `notification.*` event: ids, kinds, states, and counts. Never the
/// key, a title, a body, an answer's text, or anything else an agent or a person
/// wrote; the record's id names it.
#[derive(serde::Serialize)]
struct EventData<'a> {
    kind: Kind,
    origin: How,
    signal: &'a str,
    urgency: Urgency,
    state: State,
    count: u32,
    round: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    need: Option<Need>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mission: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<&'a str>,
    #[serde(flatten)]
    extra: Extra,
}

/// Appends the events a step records, in the caller's transaction.
#[inline(never)]
fn record(
    conn: &SqliteConn,
    row: &NotificationRow,
    types: &[&'static str],
    extra: Extra,
    w: &Write<'_>,
) -> Result<(), String> {
    let c = &row.content;
    let l = &row.life;
    let resolution = l.resolution.as_ref();
    let data = serde_json::to_value(EventData {
        kind: c.kind,
        origin: c.origin.how,
        signal: &c.origin.signal,
        urgency: c.urgency,
        state: l.state,
        count: l.count,
        round: l.round,
        need: c.need,
        session: c.refs.session.as_deref(),
        mission: c.refs.mission.as_deref(),
        reason: resolution.map(|r| r.reason),
        // An action id from the fixed list, never free text.
        action: resolution
            .and_then(|r| r.action.as_deref())
            .filter(|a| vapor_notify::record::ACTION_IDS.contains(a)),
        extra,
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

fn effect_data(effect: Effect) -> Extra {
    match effect {
        Effect::Updated { urgency_rose } => Extra {
            urgency_rose: Some(urgency_rose),
            ..Extra::default()
        },
        Effect::Reminded { snooze_ended } => Extra {
            snooze_ended: Some(snooze_ended),
            ..Extra::default()
        },
        _ => Extra::default(),
    }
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
    /// Page only unresolved requests with a mailbox answer available to this Mac.
    pub mac_mailbox: bool,
    /// The last notification on the preceding page, in opened-descending, ID-ascending order.
    pub before: Option<String>,
    pub limit: usize,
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
        // A Mission's session names its run; the run names the Mission.
        content.refs.mission = conn
            .query(
                "SELECT mission_id FROM mission_runs WHERE id = ?1",
                &[session.as_str().into()],
            )?
            .first()
            .map(|row| row.get_string(0));
    }
    if let Some(old) = unresolved(conn, key)? {
        let (merged, changed, rose) = machine::merge(&old.content, content);
        let command = Command::Report {
            changed,
            urgency_rose: rose,
        };
        let (life, effect) = machine::step(&old.life, &merged, &command, w.now)
            .map_err(|_| "an unresolved record refused a report".to_owned())?;
        let row = NotificationRow {
            id: old.id,
            key: old.key,
            content: merged,
            life,
        };
        write(conn, &row, false, w.now)?;
        record(conn, &row, effect.events(), effect_data(effect), w)?;
        return Ok((row, false));
    }
    let life = machine::open(&content, w.now);
    let row = NotificationRow {
        id: new_id.to_owned(),
        key: key.to_owned(),
        content,
        life,
    };
    write(conn, &row, true, w.now)?;
    record(conn, &row, &["notification.opened"], Extra::default(), w)?;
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

/// Withdraw only the generation parked by the pass, using the ordinary event log.
pub(crate) fn withdraw_parked_in(
    conn: &SqliteConn,
    host: &str,
    now: u64,
    id: &str,
    seen: u64,
    origin: &str,
) -> Result<(), String> {
    let Some(row) = by(conn, "id=?1", id)? else {
        return Ok(());
    };
    if row.life.resolution.is_some()
        || row.life.updated.millis() != seen
        || row.content.refs.session.as_deref() != Some(origin)
    {
        return Ok(());
    }
    let w = Write {
        host,
        writer: "",
        request_id: None,
        trust: Trust::Internal,
        now: Timestamp::from_millis(now.saturating_mul(1000)),
    };
    step_in(conn, &w, row, &Step::Resolve(Reason::Withdrawn))?
        .map_err(|_| "cannot withdraw the parked request".to_owned())?;
    Ok(())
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
        record(conn, &row, effect.events(), effect_data(effect), w)?;
    }
    Ok(Ok((row, effect)))
}

impl VaporStore {
    /// Opens a record with `key`, or, while one is unresolved, updates it and raises
    /// its count. `new_id` names a record this call opens. A repeat of `request_id`
    /// answers as the first did. The answer is `{"notification": .., "opened": ..}`.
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
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        tx_or_refuse(&guard.conn, |conn| {
            if let Some(answer) = repeated(conn, &w, "open", None)? {
                return Ok(answer);
            }
            let (row, opened) = open_in(conn, &w, new_id, key, content)?;
            let mut response = json!({ "notification": row.view(), "opened": opened });
            if let Some(wake) = crate::missions::request_wait::proposal(&row) {
                response["notification"]["mission_next_wake"] = json!(wake);
            }
            remember(conn, &w, "open", &row.id, &response)?;
            Ok(Ok(response))
        })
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
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let digest = step.answer_digest(surface)?;
            if let Some(answer) = repeated(conn, &w, step.verb(), Some(id))? {
                if let (Ok(response), Some(request), Some(digest)) =
                    (&answer, w.request_id, &digest)
                {
                    let stored = conn.query_cached(
                        "SELECT digest FROM _vapor_notification_answer_inputs WHERE request_id=?1",
                        &[request.into()],
                    )?;
                    let matches = match stored.first() {
                        Some(row) => row.0[0].as_blob() == Some(digest.as_slice()),
                        None => {
                            surface.is_none()
                                && step.matches_legacy_answer(&response["notification"])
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
            // Settle the deadline in the same transaction even if the timer was
            // suspended. A late person action receives the recorded disposition.
            if matches!(step, Step::Answer { .. })
                && row.life.resolution.is_none()
                && row
                    .content
                    .request
                    .as_ref()
                    .and_then(|r| r.expires)
                    .is_some_and(|expiry| expiry <= w.now)
            {
                let (expired, _) = step_in(conn, &w, row, &Step::Due)?
                    .map_err(|_| "due notification refused its deadline")?;
                let reason = expired
                    .life
                    .resolution
                    .ok_or("notification deadline did not resolve")?;
                return Ok(Err(Refusal::Resolved(reason)));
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
        })
    }

    /// The unresolved record with `key`, if there is one.
    pub fn unresolved_notification(&self, key: &str) -> Result<Option<NotificationRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        unresolved(&guard.conn, key)
    }

    /// One record.
    pub fn notification(&self, id: &str) -> Result<Option<NotificationRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        by(&guard.conn, "id = ?1", id)
    }

    /// Records, unresolved first by when they opened; with `all`, resolved ones too.
    // spec[impl notification.inbox.always]
    pub fn notifications(&self, query: &ListQuery) -> Result<Vec<NotificationRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut clauses = Vec::new();
        let mut params = Vec::new();
        if query.mac_mailbox {
            clauses.push("state <> 'resolved' AND kind = 'needs_you' AND json_extract(request, '$.answer_path') = 'mailbox'".to_owned());
            // Content::check admits known action IDs only. Open and view are navigation.
            clauses.push("EXISTS (SELECT 1 FROM json_each(request, '$.actions') a
                WHERE json_extract(a.value, '$.id') NOT IN ('open','view')
                AND (coalesce(json_array_length(a.value,'$.surfaces'),0) = 0
                     OR EXISTS (SELECT 1 FROM json_each(a.value, '$.surfaces') s WHERE s.value = 'mac')))".to_owned());
            if let Some(before) = &query.before {
                params.push(SqlVal::from(before.as_str()));
                clauses.push(
                    "(opened < (SELECT opened FROM notifications WHERE id=?1)
                    OR (opened = (SELECT opened FROM notifications WHERE id=?1) AND id > ?1))"
                        .to_owned(),
                );
            }
        } else if !query.all {
            clauses.push("state <> 'resolved'".to_owned());
        }
        if let Some(session) = &query.session {
            params.push(SqlVal::from(session.as_str()));
            clauses.push(format!("session = ?{}", params.len()));
        }
        let filter = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let order = if query.mac_mailbox {
            "opened DESC, id"
        } else {
            "state = 'resolved', opened DESC, id"
        };
        params.push(int(query.limit.clamp(1, 1000) as u64));
        guard
            .conn
            .query(
                &format!(
                    "SELECT {COLUMNS} FROM notifications {filter} \
                     ORDER BY {order} LIMIT ?{}",
                    params.len()
                ),
                &params,
            )?
            .iter()
            .map(decode)
            .collect()
    }

    /// The needs-you count every surface shows: unresolved needs-you records that are
    /// not passive, snoozed or not. The one query for it.
    // spec[ref notification.count.same-everywhere+3]
    pub fn needs_you_count(&self) -> Result<u64, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard
            .conn
            .query(
                &format!("SELECT COUNT(*) FROM notifications WHERE {NEEDS_PERSON}"),
                &[],
            )?
            .first()
            .map_or(0, |row| row.get_u64(0)))
    }

    /// Whether this session still has an unresolved request for the person.
    pub fn session_needs_you(&self, session: &str) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            &format!("SELECT 1 FROM notifications WHERE session = ?1 AND {NEEDS_PERSON} LIMIT 1"),
            &[session.into()],
        )?;
        Ok(!rows.is_empty())
    }

    /// Every session that names an unresolved record.
    pub fn sessions_with_open_notifications(&self) -> Result<Vec<String>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard
            .conn
            .query(
                "SELECT DISTINCT session FROM notifications \
                 WHERE state <> 'resolved' AND session IS NOT NULL",
                &[],
            )?
            .iter()
            .map(|row| row.get_string(0))
            .collect())
    }

    /// Records whose expiry, snooze end, or reminder has come by `now`.
    pub fn notifications_due(&self, now: Timestamp, limit: usize) -> Result<Vec<String>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard
            .conn
            .query(
                "SELECT id FROM notifications WHERE due IS NOT NULL AND due <= ?1 \
                 ORDER BY due LIMIT ?2",
                &[int(now.millis()), int(limit as u64)],
            )?
            .iter()
            .map(|row| row.get_string(0))
            .collect())
    }

    /// Brings a session's records from what it reports up to date in one
    /// transaction: the record for `current`, the need it reports now, opens or
    /// updates, and every other record Vapor opened from its reports resolves, as
    /// `cleared` while the session runs and `withdrawn` once it ended. Records an
    /// agent declared are left alone while the session runs and withdrawn when it ends.
    /// Returns how many records it opened or resolved.
    pub fn sync_session_needs(
        &self,
        w: Write<'_>,
        session: &str,
        current: Option<(&str, Content)>,
        ended: bool,
    ) -> Result<usize, String> {
        let prefix = format!("session/{session}/pause/");
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let open: Vec<NotificationRow> = conn
                .query(
                    &format!(
                        "SELECT {COLUMNS} FROM notifications \
                         WHERE session = ?1 AND state <> 'resolved'"
                    ),
                    &[session.into()],
                )?
                .iter()
                .map(decode)
                .collect::<Result<_, _>>()?;
            let mut changed = 0;
            for row in open {
                let from_reports = row.key.starts_with(&prefix);
                let keep = current.as_ref().is_some_and(|(key, _)| *key == row.key);
                if ended
                    && !from_reports
                    && row.content.refs.mission.is_some()
                    && crate::missions::request_wait::keeps_notification(
                        conn,
                        session,
                        &row.id,
                        row.life.updated.millis(),
                    )?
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

    /// Writes the deliveries of one `deliver` action for one round of a record, in
    /// one transaction with a `notification.delivered` event for each new row. Each
    /// row is keyed by record, surface, device, and round, so running the action
    /// again writes nothing. A delivery the record's state rules out is written
    /// `suppressed` with the reason: a resolved, passive, or snoozed record.
    /// Returns how many rows it wrote.
    pub fn deliver_notification(
        &self,
        host: &str,
        firing: &str,
        id: &str,
        round: u32,
        surfaces: &[&'static str],
        now: Timestamp,
    ) -> Result<usize, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let Some(row) = by(conn, "id = ?1", id)? else {
                return Ok(0);
            };
            let mut written = 0;
            for &surface in surfaces {
                let reason = if row.life.state == State::Resolved {
                    Some("resolved")
                } else if row.content.urgency == Urgency::Passive {
                    // spec[impl needs-you.detected.followup-passive]
                    Some("passive")
                } else if row.life.snoozed_until.is_some_and(|until| until > now) {
                    Some("snoozed")
                } else {
                    None
                };
                let state = if reason.is_some() {
                    "suppressed"
                } else {
                    "pending"
                };
                let fresh = conn.execute(
                    "INSERT OR IGNORE INTO notification_deliveries \
                     (notification, surface, device, round, state, reason, firing, at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    &[
                        id.into(),
                        surface.into(),
                        "".into(),
                        int(u64::from(round)),
                        state.into(),
                        text(reason),
                        firing.into(),
                        int(now.millis()),
                    ],
                )?;
                if fresh == 0 {
                    continue;
                }
                written += 1;
                let extra = Extra {
                    surface: Some(surface),
                    delivery: Some(state),
                    why: reason,
                    ..Extra::default()
                };
                // The event names the round delivered, which may be one the record left.
                let shown = NotificationRow {
                    life: Lifecycle {
                        round,
                        ..row.life.clone()
                    },
                    ..row.clone()
                };
                record(
                    conn,
                    &shown,
                    &["notification.delivered"],
                    extra,
                    &Write {
                        host,
                        request_id: None,
                        writer: "",
                        trust: Trust::Internal,
                        now,
                    },
                )?;
            }
            Ok(written)
        })
    }

    /// The deliveries of one record, oldest round first.
    pub fn notification_deliveries(&self, id: &str) -> Result<Vec<Value>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard
            .conn
            .query(
                "SELECT surface, device, round, state, reason, firing, at \
                 FROM notification_deliveries WHERE notification = ?1 \
                 ORDER BY round, surface, device",
                &[id.into()],
            )?
            .iter()
            .map(|row| {
                json!({
                    "surface": row.get_string(0),
                    "device": row.get_string(1),
                    "round": row.get_u64(2),
                    "state": row.get_string(3),
                    "reason": row.get_opt_string(4),
                    "firing": row.get_string(5),
                    "at": Timestamp::from_millis(row.get_u64(6)).to_string(),
                })
            })
            .collect())
    }

    /// Clears the text of records resolved before `before`: the body, the detail, a
    /// declared title, and the text of the answer. Forgets request ids older than it,
    /// with the responses they stored. At most `limit` rows each. Returns how many
    /// rows it changed.
    pub fn prune_notification_text(&self, before: u64, limit: usize) -> Result<usize, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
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
            kind: Kind::NeedsYou,
            need: Some(Need::Question),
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
                answer_action: None,
                purpose: None,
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
        let mut changed = asked("s1");
        changed.title = "Which database, again?".into();
        let second = db
            .open_notification(w(t(2), Some("r2")), "ntf_2", "k/1", changed)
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
        db.open_notification(w(t(11), None), "ntf_unused", "k/1", edited)
            .unwrap()
            .unwrap();
        assert!(matches!(
            db.notification_step(w(t(12), Some("a")), "ntf_1", &reply("staging"))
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

    // spec[verify notification.answer.first-wins]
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

    // spec[ref notification.count.same-everywhere+3]
    #[test]
    fn the_count_holds_open_needs_that_are_not_passive() {
        let db = store();
        db.open_notification(w(t(0), None), "ntf_1", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        let mut followup = asked("s1");
        followup.need = Some(Need::Followup);
        followup.urgency = Urgency::Passive;
        db.open_notification(w(t(0), None), "ntf_2", "k/2", followup)
            .unwrap()
            .unwrap();
        let mut report = asked("s1");
        report.kind = Kind::Report;
        report.need = None;
        report.request = None;
        db.open_notification(w(t(0), None), "ntf_3", "k/3", report)
            .unwrap()
            .unwrap();
        db.open_notification(w(t(0), None), "ntf_4", "k/4", asked("s2"))
            .unwrap()
            .unwrap();
        assert_eq!(db.needs_you_count().unwrap(), 2);
        assert!(db.session_needs_you("s1").unwrap());
        assert!(db.session_needs_you("s2").unwrap());
        assert!(!db.session_needs_you("s3").unwrap());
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
        assert_eq!(listed.len(), 4);
        db.notification_step(w(t(3), None), "ntf_1", &Step::Resolve(Reason::Cleared))
            .unwrap()
            .unwrap();
        assert_eq!(db.needs_you_count().unwrap(), 1);
        assert!(
            !db.session_needs_you("s1").unwrap(),
            "the report and passive follow-up remain"
        );
        assert!(db.session_needs_you("s2").unwrap());
        let only_s1 = db
            .notifications(&ListQuery {
                session: Some("s1".into()),
                limit: 50,
                ..ListQuery::default()
            })
            .unwrap();
        assert_eq!(only_s1.len(), 2);
    }

    #[test]
    fn a_session_that_stops_needing_you_resolves_its_record_as_cleared() {
        let db = store();
        let detected = |need: Need| {
            let mut content = asked("s1");
            content.need = Some(need);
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
    fn deliveries_are_written_once_per_round_and_suppressed_by_the_record_state() {
        let db = store();
        db.open_notification(w(t(0), None), "ntf_1", "k/1", asked("s1"))
            .unwrap()
            .unwrap();
        let surfaces = ["present", "mac"];
        assert_eq!(
            db.deliver_notification("host-a", "f1", "ntf_1", 0, &surfaces, t(1))
                .unwrap(),
            2
        );
        assert_eq!(
            db.deliver_notification("host-a", "f1", "ntf_1", 0, &surfaces, t(2))
                .unwrap(),
            0,
            "a repeated action writes nothing"
        );
        let rows = db.notification_deliveries("ntf_1").unwrap();
        assert_eq!(
            (&rows[0]["surface"], &rows[0]["state"]),
            (&json!("mac"), &json!("pending"))
        );
        assert_eq!(rows[1]["state"], "pending");
        db.notification_step(w(t(3), None), "ntf_1", &Step::Snooze(t(1000)))
            .unwrap()
            .unwrap();
        db.deliver_notification("host-a", "f2", "ntf_1", 1, &surfaces[..1], t(4))
            .unwrap();
        assert_eq!(
            db.notification_deliveries("ntf_1").unwrap()[2]["reason"],
            "snoozed"
        );
        assert_eq!(events(&db, "notification.delivered").len(), 3);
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
