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

const COLUMNS: &str = "id, key, kind, need, origin, signal, urgency, session, mission, harness, \
    title, body, detail, request, refs, grp, state, snoozed_until, resolution, count, round, \
    remind_at, opened, updated";

/// How long a resolved record keeps its body and detail, and the store keeps a
/// route's request id.
pub const TEXT_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// One stored record.
#[derive(Debug, Clone, PartialEq)]
pub struct NotificationRow {
    pub id: String,
    pub key: String,
    pub content: Content,
    pub life: Lifecycle,
}

impl NotificationRow {
    /// The record as the routes show it.
    pub fn to_json(&self) -> Value {
        let c = &self.content;
        let l = &self.life;
        let time = |t: Option<Timestamp>| t.map(|t| t.to_string());
        json!({
            "id": self.id,
            "key": self.key,
            "kind": c.kind,
            "need": c.need,
            "origin": c.origin,
            "urgency": c.urgency,
            "passive": !c.counts() && c.kind == Kind::NeedsYou,
            "refs": c.refs,
            "group": c.group,
            "title": c.title,
            "body": c.body,
            "detail": c.detail,
            "request": c.request,
            "state": l.state,
            "snoozed_until": time(l.snoozed_until),
            "resolution": l.resolution,
            "count": l.count,
            "round": l.round,
            "opened": l.opened.to_string(),
            "updated": l.updated.to_string(),
        })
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

/// Appends the events a step records, in the caller's transaction. Event data holds
/// ids, kinds, states, and counts: never a title, a body, or an answer's text.
fn record(
    conn: &SqliteConn,
    host: &str,
    row: &NotificationRow,
    types: &[&'static str],
    extra: &Value,
    trust: Trust,
    now: Timestamp,
) -> Result<(), String> {
    let c = &row.content;
    let l = &row.life;
    let mut data = json!({
        "key": row.key,
        "kind": c.kind,
        "origin": c.origin.how,
        "signal": c.origin.signal,
        "urgency": c.urgency,
        "state": l.state,
        "count": l.count,
        "round": l.round,
    });
    if let Some(need) = c.need {
        data["need"] = json!(need);
    }
    for (key, value) in [("session", &c.refs.session), ("mission", &c.refs.mission)] {
        if let Some(value) = value {
            data[key] = json!(value);
        }
    }
    if let Some(resolution) = &l.resolution {
        data["reason"] = json!(resolution.reason);
        if let Some(action) = &resolution.action {
            data["action"] = json!(action);
        }
    }
    if let Value::Object(extra) = extra {
        for (key, value) in extra {
            data[key] = value.clone();
        }
    }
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
            trust,
            cause: None,
            depth: 0,
        };
        let append = Append::built_in(draft, host, origin, now)?;
        let data = to_json(&append.data)?;
        insert(conn, &append, &data)?;
    }
    Ok(())
}

fn effect_data(effect: Effect) -> Value {
    match effect {
        Effect::Updated { urgency_rose } => json!({ "urgency_rose": urgency_rose }),
        Effect::Reminded { snooze_ended } => json!({ "snooze_ended": snooze_ended }),
        _ => json!({}),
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

/// The answer a request id stored, if any. A request id is one request: its repeat
/// for another record or another verb is refused.
fn repeated(
    conn: &SqliteConn,
    request_id: Option<&str>,
    verb: &str,
    notification: Option<&str>,
) -> Result<Option<Result<Value, Refusal>>, String> {
    let Some(request_id) = request_id else {
        return Ok(None);
    };
    let rows = conn.query(
        "SELECT notification, verb, response FROM notification_commands WHERE request_id = ?1",
        &[request_id.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    if row.get_string(1) != verb || notification.is_some_and(|id| id != row.get_string(0)) {
        return Ok(Some(Err(Refusal::Invalid(
            "this request id was used for another request".into(),
        ))));
    }
    Ok(Some(Ok(row.json(2).map_err(|e| e.to_string())?)))
}

fn remember(
    conn: &SqliteConn,
    request_id: Option<&str>,
    verb: &str,
    notification: &str,
    response: &Value,
    now: Timestamp,
) -> Result<(), String> {
    if let Some(request_id) = request_id {
        conn.execute(
            "INSERT INTO notification_commands(request_id, notification, verb, response, created) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            &[
                request_id.into(),
                notification.into(),
                verb.into(),
                to_json(response)?.into(),
                int(now.millis()),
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
    pub trust: Trust,
    pub now: Timestamp,
}

/// One step a route or the daemon asks of a record.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Acknowledge,
    Snooze(Timestamp),
    Due,
    Answer {
        given: Given,
        seen: Option<Timestamp>,
    },
    Resolve(Reason),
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

/// Which records a list shows.
#[derive(Debug, Clone, Default)]
pub struct ListQuery {
    /// Resolved records too, newest first.
    pub all: bool,
    pub session: Option<String>,
    pub limit: usize,
}

/// Opens a record, or updates the unresolved record with its key, in the caller's
/// transaction. Returns the record and whether it is new.
fn open_in(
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
        record(
            conn,
            w.host,
            &row,
            effect.events(),
            &effect_data(effect),
            w.trust,
            w.now,
        )?;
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
    record(
        conn,
        w.host,
        &row,
        &["notification.opened"],
        &json!({}),
        w.trust,
        w.now,
    )?;
    Ok((row, true))
}

/// Applies one step to a record in the caller's transaction.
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
        record(
            conn,
            w.host,
            &row,
            effect.events(),
            &effect_data(effect),
            w.trust,
            w.now,
        )?;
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
            if let Some(answer) = repeated(conn, w.request_id, "open", None)? {
                return Ok(answer);
            }
            let (row, opened) = open_in(conn, &w, new_id, key, content)?;
            let response = json!({ "notification": row.to_json(), "opened": opened });
            remember(conn, w.request_id, "open", &row.id, &response, w.now)?;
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
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        tx_or_refuse(&guard.conn, |conn| {
            if let Some(answer) = repeated(conn, w.request_id, step.verb(), Some(id))? {
                return Ok(answer.map(Some));
            }
            let Some(row) = by(conn, "id = ?1", id)? else {
                return Ok(Ok(None));
            };
            let (row, _) = match step_in(conn, &w, row, step)? {
                Ok(done) => done,
                Err(refusal) => return Ok(Err(refusal)),
            };
            let response = json!({ "notification": row.to_json() });
            remember(conn, w.request_id, step.verb(), &row.id, &response, w.now)?;
            Ok(Ok(Some(response)))
        })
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
        if !query.all {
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
        params.push(int(query.limit.clamp(1, 1000) as u64));
        guard
            .conn
            .query(
                &format!(
                    "SELECT {COLUMNS} FROM notifications {filter} \
                     ORDER BY state = 'resolved', opened DESC, id LIMIT ?{}",
                    params.len()
                ),
                &params,
            )?
            .iter()
            .map(decode)
            .collect()
    }

    /// The needs-you count every surface shows: unresolved needs-you records that are
    /// not passive and not snoozed at `now`. The one query for it.
    // spec[impl notification.count.same-everywhere+2]
    pub fn needs_you_count(&self, now: Timestamp) -> Result<u64, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard
            .conn
            .query(
                "SELECT COUNT(*) FROM notifications WHERE state <> 'resolved' \
                 AND kind = 'needs_you' AND urgency <> 'passive' \
                 AND (snoozed_until IS NULL OR snoozed_until <= ?1)",
                &[int(now.millis())],
            )?
            .first()
            .map_or(0, |row| row.get_u64(0)))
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
    /// `suppressed` with the reason: a resolved, passive, or snoozed record, a
    /// reminder for one the person acknowledged, or a manager with no Mission.
    /// Returns how many rows it wrote.
    #[allow(clippy::too_many_arguments)]
    pub fn deliver_notification(
        &self,
        host: &str,
        firing: &str,
        id: &str,
        round: u32,
        surfaces: &[String],
        now: Timestamp,
    ) -> Result<usize, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let Some(row) = by(conn, "id = ?1", id)? else {
                return Ok(0);
            };
            let mut written = 0;
            for surface in surfaces {
                let device = match surface.as_str() {
                    "manager" => row.content.refs.mission.clone().unwrap_or_default(),
                    _ => String::new(),
                };
                let reason = if row.life.state == State::Resolved {
                    Some("resolved")
                } else if row.content.urgency == Urgency::Passive {
                    // spec[impl needs-you.detected.followup-passive]
                    Some("passive")
                } else if row.life.snoozed_until.is_some_and(|until| until > now) {
                    Some("snoozed")
                } else if round > 0 && row.life.state == State::Acknowledged {
                    Some("acknowledged")
                } else if surface == "manager" && device.is_empty() {
                    Some("no_mission")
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
                        surface.as_str().into(),
                        device.as_str().into(),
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
                let mut extra = json!({ "surface": surface, "delivery": state, "round": round });
                if let Some(reason) = reason {
                    extra["why"] = json!(reason);
                }
                record(
                    conn,
                    host,
                    &row,
                    &["notification.delivered"],
                    &extra,
                    Trust::Internal,
                    now,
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

    /// Clears the body and detail of records resolved before `before`, and forgets
    /// request ids older than it, at most `limit` rows each. Returns how many rows
    /// it changed.
    pub fn prune_notification_text(&self, before: u64, limit: usize) -> Result<usize, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let cleared = conn.execute(
                "UPDATE notifications SET body = NULL, detail = NULL WHERE id IN \
                 (SELECT id FROM notifications WHERE state = 'resolved' AND changed < ?1 \
                  AND (body IS NOT NULL OR detail IS NOT NULL) LIMIT ?2)",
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

    // spec[verify notification.count.same-everywhere+2]
    #[test]
    fn the_count_holds_open_needs_that_are_not_passive_or_snoozed() {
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
        assert_eq!(db.needs_you_count(t(1)).unwrap(), 2);
        // Acknowledged still counts; snoozed does not until the snooze ends.
        db.notification_step(w(t(1), None), "ntf_1", &Step::Acknowledge)
            .unwrap()
            .unwrap();
        db.notification_step(w(t(1), None), "ntf_4", &Step::Snooze(t(100)))
            .unwrap()
            .unwrap();
        assert_eq!(db.needs_you_count(t(2)).unwrap(), 1);
        assert_eq!(db.needs_you_count(t(100)).unwrap(), 2);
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
        assert_eq!(db.needs_you_count(t(100)).unwrap(), 1);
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
        let surfaces = vec!["present".to_owned(), "manager".to_owned()];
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
        assert_eq!(rows[0]["surface"], "manager");
        assert_eq!(rows[0]["reason"], "no_mission");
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
        // The body goes, and so does the request id.
        assert_eq!(db.prune_notification_text(t(2).millis(), 10).unwrap(), 2);
        assert_eq!(
            db.notification("ntf_1").unwrap().unwrap().content.body,
            None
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
}
