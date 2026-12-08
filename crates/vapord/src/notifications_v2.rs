//! Notification records on the daemon: records from what sessions report, the
//! `/v2/notifications` routes and who may use each, the clock that ends snoozes,
//! sends reminders, and expires requests, the built-in triggers that deliver
//! records, and their `deliver` action.
//!
//! | Route | The person's token | A session's token | A wrapper's token |
//! | --- | --- | --- | --- |
//! | `GET` list, count, read, wait for an answer | Yes, as every `/v2` read | Yes | Yes |
//! | `POST /v2/notifications` (open) | Yes | Yes, for its own session | No |
//! | `answer`, `acknowledge`, `snooze` | Yes | No | No |
//! | `resolve` | Yes | Only `withdrawn`, for what its session asked | No |
//!
//! Every write is refused unless it was made on this host: through Cloud Relay or a
//! listener on another interface, nothing here changes.

use std::collections::HashMap;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde_json::{Map, Value, json};
use vapor_events::{Timestamp, Trust};
use vapor_notify::machine::MAX_SNOOZE_MS;
use vapor_notify::{
    Answer, AnswerKind, AnswerPath, Content, Given, How, Kind, Need, Origin, Reason, Refs, Refusal,
    Request, RequestAction, Urgency,
};
use vapor_proto::{AttentionKind, TaskRecord, TaskState};
use vapor_store::VaporStore;
use vapor_store::notifications::{ListQuery, Step, Write, fresh_id};
use vapor_store::triggers::FiringRow;

use crate::events_v2::HostRule;
use crate::state::DaemonState;
use crate::tokens::Writer;

/// How often the clock looks for records that are due.
const TICK: Duration = Duration::from_secs(15);
/// The most due records one tick handles.
const DUE_BATCH: usize = 256;
/// The largest body a notification route reads.
const MAX_BODY: usize = 64 * 1024;
/// The longest a reader may wait for an answer in one request, in seconds.
const MAX_WAIT_SECS: u64 = 60;
/// The most records a list returns.
const MAX_LIST: usize = 500;

/// What the daemon remembers of each session's reported need, so a report that
/// repeats it writes nothing. Not kept across a restart: the first report after
/// one brings the records up to date.
#[derive(Debug, Default)]
pub(crate) struct NotificationNotes {
    seen: StdMutex<HashMap<String, Option<(Need, String)>>>,
}

pub(crate) fn now() -> Timestamp {
    Timestamp::from_millis(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
    )
}

fn need_of(kind: AttentionKind) -> Need {
    match kind {
        AttentionKind::Permission => Need::Permission,
        AttentionKind::Question => Need::Question,
        AttentionKind::Auth => Need::Auth,
        AttentionKind::Limit => Need::Limit,
        AttentionKind::Error => Need::Error,
    }
}

/// Text a session reported, made fit for a record's body.
fn body_text(message: &str) -> Option<String> {
    let text: String = message
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .take(vapor_notify::record::MAX_BODY)
        .collect();
    (!text.trim().is_empty()).then_some(text)
}

/// The record a session's reported need opens: a fixed title, the session's own
/// words as the body, and only `open`, because Vapor has no safe way to answer a
/// prompt it saw on a terminal.
fn detected(task: &TaskRecord, need: Need, message: &str) -> Content {
    Content {
        kind: Kind::NeedsYou,
        need: Some(need),
        origin: Origin {
            how: How::Detected,
            signal: "terminal".into(),
        },
        urgency: Urgency::Active,
        title: vapor_notify::detected_title(need).into(),
        body: body_text(message),
        detail: None,
        request: Some(Request::open_only()),
        group: None,
        refs: Refs {
            session: Some(task.id.clone()),
            harness: task.account_id.as_ref().map(|a| a.0.clone()),
            ..Refs::default()
        },
    }
}

/// Brings a session's records up to date with what it reports now: a need opens or
/// updates its record, and a need that went away resolves as cleared. Called in the
/// same call that applies the report, before the change is broadcast, so a reader
/// that hears of the session finds its record. `TaskAttention` on the v1 wire is
/// left exactly as it was.
// spec[impl notification.needs-you.detected]
// spec[impl notification.system.single]
pub(crate) fn session_changed(state: &DaemonState, task: &TaskRecord) {
    if task
        .host_id
        .as_ref()
        .is_some_and(|host| host != state.host_id())
    {
        return;
    }
    let ended = matches!(task.state, TaskState::Exited | TaskState::Failed);
    let current = (!ended)
        .then(|| {
            task.attention
                .as_ref()
                .map(|a| (need_of(a.kind), a.message.clone()))
        })
        .flatten();
    {
        let mut seen = state
            .notifications()
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !ended && seen.get(&task.id) == Some(&current) {
            return;
        }
        if ended {
            seen.remove(&task.id);
        } else {
            seen.insert(task.id.clone(), current.clone());
        }
    }
    let Ok(db) = state.vapor_store() else {
        return;
    };
    let record = current.map(|(need, message)| {
        (
            vapor_notify::pause_key(&task.id, need),
            detected(task, need, &message),
        )
    });
    let written = db.sync_session_needs(
        write(state, None, Trust::Internal),
        &task.id,
        record
            .as_ref()
            .map(|(key, content)| (key.as_str(), content.clone())),
        ended,
    );
    match written {
        Ok(_) => wake_readers(state, &db),
        Err(err) => {
            // Forget what was noted, so the next report tries again.
            state
                .notifications()
                .seen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&task.id);
            eprintln!(
                "vapord: the notification for session {} was not recorded: {err}",
                task.id
            );
        }
    }
}

fn write<'a>(state: &'a DaemonState, request_id: Option<&'a str>, trust: Trust) -> Write<'a> {
    Write {
        host: &state.host_id().0,
        request_id,
        trust,
        now: now(),
    }
}

/// Tells log readers, the trigger evaluator among them, that the log grew.
fn wake_readers(state: &DaemonState, db: &VaporStore) {
    if let Ok(head) = db.event_head() {
        state.event_log().note_head(head);
    }
}

/// One clock tick at `at`: every record whose expiry, snooze end, or reminder has
/// come takes its step. Returns how many changed.
pub(crate) fn tick(state: &DaemonState, at: Timestamp) -> Result<usize, String> {
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    let mut changed = 0;
    for id in db.notifications_due(at, DUE_BATCH)? {
        let w = Write {
            now: at,
            ..write(state, None, Trust::Internal)
        };
        if let Ok(Some(_)) = db.notification_step(w, &id, &Step::Due)? {
            changed += 1;
        }
    }
    if changed > 0 {
        wake_readers(state, &db);
    }
    Ok(changed)
}

/// Writes the built-in triggers that deliver records, each once, with owner `core`.
/// A person can disable one; it is never written again over their choice.
// spec[impl notification.interrupt.built-in-trigger]
pub(crate) fn seed_built_in_triggers(state: &DaemonState) -> Result<usize, String> {
    use vapor_store::triggers::{CORE, TriggerChange, TriggerCommand};
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    let mut written = 0;
    for spec in vapor_notify::built_in_triggers() {
        let name = spec["name"].as_str().unwrap_or_default().to_owned();
        if db.trigger(&name)?.is_some() {
            continue;
        }
        let cmd = TriggerCommand {
            request_id: format!("built-in/{name}/1"),
            owner: CORE.into(),
            target: None,
            expected_revision: None,
            change: TriggerChange::Create {
                name: name.clone(),
                spec: spec.clone(),
                enabled: true,
            },
            body: spec.to_string(),
        };
        let done = db
            .trigger_command(&state.host_id().0, &cmd, now())
            .map_err(|e| format!("built-in trigger {name}: {e:?}"))?;
        if let Some(seq) = done.head {
            state.event_log().note_head(seq);
        }
        written += 1;
    }
    Ok(written)
}

/// Brings every session's records up to date with the session table at start, and
/// withdraws records of sessions the table no longer holds.
pub(crate) fn reconcile_at_start(state: &DaemonState) -> Result<(), String> {
    let tasks = state.list_tasks();
    for task in &tasks {
        session_changed(state, task);
    }
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    let open = db.notifications(&ListQuery {
        limit: 1000,
        ..ListQuery::default()
    })?;
    let mut gone: Vec<&str> = open
        .iter()
        .filter_map(|row| row.content.refs.session.as_deref())
        .filter(|session| !tasks.iter().any(|t| t.id == *session))
        .collect();
    gone.sort_unstable();
    gone.dedup();
    for session in gone {
        db.sync_session_needs(write(state, None, Trust::Internal), session, None, true)?;
    }
    wake_readers(state, &db);
    Ok(())
}

/// Clears the text of records resolved more than thirty days ago, in batches, until
/// none is left or shutdown asks it to stop.
pub(crate) fn prune_text(db: &VaporStore, at: u64, stop: &dyn Fn() -> bool) -> Result<u64, String> {
    let before = at.saturating_sub(vapor_store::notifications::TEXT_RETENTION_MS);
    let mut total = 0;
    while !stop() {
        let changed = db.prune_notification_text(before, 500)?;
        total += changed as u64;
        if changed == 0 {
            break;
        }
    }
    Ok(total)
}

impl DaemonState {
    /// Starts the notification records: the built-in triggers, records brought up to
    /// date with the session table, and the clock, until shutdown.
    pub fn start_notifications(&self) -> tokio::task::JoinHandle<()> {
        if let Err(err) = seed_built_in_triggers(self) {
            eprintln!("vapord: the built-in notification triggers were not written: {err}");
        }
        if let Err(err) = reconcile_at_start(self) {
            eprintln!("vapord: notification records were not brought up to date: {err}");
        }
        let state = self.clone();
        crate::spawn_background(async move {
            let mut every = tokio::time::interval(TICK);
            loop {
                every.tick().await;
                if state.event_log().is_closing() {
                    return;
                }
                let at = now();
                let ticked = {
                    let state = state.clone();
                    crate::blocking::run(move || tick(&state, at)).await
                };
                match ticked {
                    Ok(Err(err)) => {
                        eprintln!("vapord: the notification clock stopped a tick: {err}")
                    }
                    Err(err) => eprintln!("vapord: the notification clock stopped a tick: {err}"),
                    Ok(Ok(_)) => {}
                }
            }
        })
    }
}

/// Runs a `deliver` action of a firing: one delivery row per surface for the round
/// of the record the firing's event is about. Writing it again writes nothing.
pub(crate) fn deliver(
    state: &DaemonState,
    db: &VaporStore,
    firing: &FiringRow,
    surfaces: &[String],
) -> Result<Value, String> {
    let event = match firing.first_event {
        Some(seq) => db
            .events_after(
                &state.host_id().0,
                seq.saturating_sub(1),
                1,
                &vapor_store::EventFilter::default(),
            )?
            .events
            .into_iter()
            .find(|e| e.seq == seq),
        None => None,
    };
    let Some(event) = event.filter(|e| e.subject.kind() == "notification") else {
        return Ok(
            json!({ "deliver": surfaces, "written": 0, "why": "the firing's event is about no notification" }),
        );
    };
    let round = u32::try_from(event.data["round"].as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
    let written = db.deliver_notification(
        &state.host_id().0,
        &firing.id,
        event.subject.id(),
        round,
        surfaces,
        now(),
    )?;
    if written > 0 {
        wake_readers(state, db);
    }
    Ok(
        json!({ "deliver": surfaces, "notification": event.subject.id(), "round": round, "written": written }),
    )
}

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/notifications", get(list).post(open))
        .route("/notifications/count", get(count))
        .route("/notifications/{id}", get(show))
        .route("/notifications/{id}/{verb}", get(wait).post(change))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
}

/// A refused request: its status and the body it carries.
struct Refused(StatusCode, Value);

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

#[cold]
#[inline(never)]
fn refuse(status: StatusCode, message: impl Into<String>) -> Refused {
    Refused(status, json!({ "error": message.into() }))
}

fn unavailable(err: impl ToString) -> Refused {
    refuse(StatusCode::SERVICE_UNAVAILABLE, err.to_string())
}

/// Runs store work on the blocking pool and answers with its JSON.
async fn on_pool(
    state: DaemonState,
    work: impl FnOnce(&DaemonState, &VaporStore) -> Result<Value, Refused> + Send + 'static,
) -> Response {
    let done = crate::blocking::run(move || {
        let db = state.vapor_store().map_err(unavailable)?;
        work(&state, &db)
    })
    .await
    .map_err(unavailable)
    .and_then(|answer| answer);
    match done {
        Ok(value) => Json(value).into_response(),
        Err(refused) => refused.into_response(),
    }
}

fn query_pairs(raw: Option<&str>) -> Vec<(&str, &str)> {
    raw.unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| p.split_once('=').unwrap_or((p, "")))
        .collect()
}

// spec[impl notification.inbox.always]
async fn list(State(state): State<DaemonState>, RawQuery(raw): RawQuery) -> Response {
    let mut query = ListQuery {
        limit: 100,
        ..ListQuery::default()
    };
    for (key, value) in query_pairs(raw.as_deref()) {
        match key {
            "all" if matches!(value, "" | "1" | "true") => query.all = true,
            "session" if !value.is_empty() && value.len() <= 256 => {
                query.session = Some(value.to_owned());
            }
            "limit" => match value.parse::<usize>() {
                Ok(n) if (1..=MAX_LIST).contains(&n) => query.limit = n,
                _ => {
                    return refuse(
                        StatusCode::BAD_REQUEST,
                        "limit is a whole number from 1 to 500",
                    )
                    .into_response();
                }
            },
            _ => {
                return refuse(StatusCode::BAD_REQUEST, format!("unknown query {key:?}"))
                    .into_response();
            }
        }
    }
    on_pool(state, move |_, db| {
        let rows = db.notifications(&query).map_err(unavailable)?;
        let count = db.needs_you_count(now()).map_err(unavailable)?;
        Ok(json!({
            "notifications": rows.iter().map(|row| row.to_json()).collect::<Vec<_>>(),
            "needs_you": count,
        }))
    })
    .await
}

/// The needs-you count every surface shows.
// spec[impl notification.count.same-everywhere+2]
async fn count(State(state): State<DaemonState>) -> Response {
    on_pool(state, |_, db| {
        Ok(json!({ "needs_you": db.needs_you_count(now()).map_err(unavailable)? }))
    })
    .await
}

fn found(
    db: &VaporStore,
    id: &str,
) -> Result<vapor_store::notifications::NotificationRow, Refused> {
    db.notification(id)
        .map_err(unavailable)?
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such notification"))
}

async fn show(State(state): State<DaemonState>, Path(id): Path<String>) -> Response {
    on_pool(state, move |_, db| {
        let row = found(db, &id)?;
        let mut shown = row.to_json();
        shown["deliveries"] = json!(db.notification_deliveries(&id).map_err(unavailable)?);
        Ok(shown)
    })
    .await
}

/// What a waiting asker reads: the state and, once resolved, how.
fn settled(row: &vapor_store::notifications::NotificationRow) -> Value {
    json!({
        "id": row.id,
        "state": row.life.state,
        "resolution": row.life.resolution,
        "updated": row.life.updated.to_string(),
    })
}

/// `GET /v2/notifications/<id>/answer?wait=<secs>`: the asker's long poll. Answers
/// at once when the record is resolved, else when it resolves or the wait ends. A
/// request whose expiry passed resolves as expired here, without waiting for the
/// clock.
// spec[impl notification.answer.reaches-asker]
async fn wait(
    State(state): State<DaemonState>,
    Path((id, verb)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
) -> Response {
    if verb != "answer" {
        return refuse(StatusCode::NOT_FOUND, "no such route").into_response();
    }
    let mut wait = 0;
    for (key, value) in query_pairs(raw.as_deref()) {
        match (key, value.parse::<u64>()) {
            ("wait", Ok(secs)) if secs <= MAX_WAIT_SECS => wait = secs,
            _ => {
                return refuse(
                    StatusCode::BAD_REQUEST,
                    "wait is a whole number of seconds from 0 to 60",
                )
                .into_response();
            }
        }
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(wait);
    let mut head = state.event_log().follow();
    loop {
        head.mark_unchanged();
        let read = {
            let (state, id) = (state.clone(), id.clone());
            crate::blocking::run(move || -> Result<Value, Refused> {
                let db = state.vapor_store().map_err(unavailable)?;
                let row = found(&db, &id)?;
                if vapor_notify::machine::due_at(&row.life, &row.content)
                    .is_some_and(|at| at <= now())
                {
                    db.notification_step(write(&state, None, Trust::Internal), &id, &Step::Due)
                        .map_err(unavailable)?
                        .ok();
                    wake_readers(&state, &db);
                    return Ok(settled(&found(&db, &id)?));
                }
                Ok(settled(&row))
            })
            .await
            .map_err(unavailable)
            .and_then(|r| r)
        };
        let value = match read {
            Ok(value) => value,
            Err(refused) => return refused.into_response(),
        };
        if value["state"] == "resolved" || state.event_log().is_closing() {
            return Json(value).into_response();
        }
        match tokio::time::timeout_at(deadline, head.changed()).await {
            Ok(Ok(())) => continue,
            _ => return Json(value).into_response(),
        }
    }
}

fn body_object(body: &Bytes) -> Result<Map<String, Value>, Refused> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(refuse(StatusCode::BAD_REQUEST, "send a JSON object")),
    }
}

fn request_id(map: &Map<String, Value>) -> Result<String, Refused> {
    map.get("request_id")
        .and_then(Value::as_str)
        .filter(|id| {
            (1..=128).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        })
        .map(str::to_owned)
        .ok_or_else(|| {
            refuse(
                StatusCode::BAD_REQUEST,
                "request_id is 1 to 128 of letters, digits, and - _ . :",
            )
        })
}

/// Refuses a write that did not come from this host: notifications change only
/// through a loopback listener or the daemon's socket, never through Cloud Relay or
/// a listener on another interface.
fn on_this_host(rule: HostRule) -> Result<(), Refused> {
    match rule {
        HostRule::Loopback(_) | HostRule::Socket => Ok(()),
        HostRule::Remote | HostRule::Relay => Err(refuse(
            StatusCode::FORBIDDEN,
            "notifications change only through a request made on this host",
        )),
    }
}

/// The session record a session token, or a session the person named, stands for.
fn session_record(state: &DaemonState, named: &str) -> Option<String> {
    if state.get_task(named).is_some() {
        return Some(named.to_owned());
    }
    state.task_id_for_session(named)
}

fn parse<T: serde::de::DeserializeOwned>(value: &Value, what: &str) -> Result<T, Refused> {
    serde_json::from_value(value.clone())
        .map_err(|e| refuse(StatusCode::BAD_REQUEST, format!("{what}: {e}")))
}

/// A request a person or an agent declares, with its defaults: a question with no
/// request is answered with text, and the answer waits on the record for the asker.
fn declared_request(kind: Kind, given: Option<&Value>) -> Result<Option<Request>, Refused> {
    let request = match given {
        Some(value) => Some(parse::<Request>(value, "request")?),
        None if kind == Kind::NeedsYou => Some(Request {
            answer: Some(Answer {
                kind: AnswerKind::Text,
                options: Vec::new(),
            }),
            actions: [
                ("reply", "Reply"),
                ("dismiss", "Dismiss"),
                ("open", "Open session"),
            ]
            .iter()
            .map(|(id, label)| RequestAction {
                id: (*id).into(),
                label: (*label).into(),
                surfaces: Vec::new(),
            })
            .collect(),
            answer_path: AnswerPath::Mailbox,
            answer_action: None,
            purpose: None,
            expires: None,
        }),
        None => None,
    };
    if let Some(request) = &request
        && !matches!(request.answer_path, AnswerPath::Mailbox | AnswerPath::None)
    {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "this daemon delivers answers by mailbox only; use answer_path mailbox or none",
        ));
    }
    Ok(request)
}

/// `POST /v2/notifications`: an agent or the person declares a need, a report, or a
/// problem. A session token's record names its own session, whatever the body
/// says, and its key sits under that session.
// spec[impl notification.needs-you.declared]
// spec[impl notification.needs-you.question]
// spec[impl notification.report.declared]
async fn open(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    body: Bytes,
) -> Response {
    if let Err(refused) = on_this_host(rule) {
        return refused.into_response();
    }
    on_pool(state, move |state, db| {
        let map = body_object(&body)?;
        const KNOWN: &[&str] = &[
            "request_id", "key", "kind", "need", "urgency", "title", "body", "detail", "request",
            "group", "session",
        ];
        if let Some(extra) = map.keys().find(|k| !KNOWN.contains(&k.as_str())) {
            return Err(refuse(StatusCode::BAD_REQUEST, format!("unknown field {extra:?}")));
        }
        let request_id = request_id(&map)?;
        let (session, signal) = match &writer {
            Writer::Session { session } => (
                Some(session_record(state, session).ok_or_else(|| {
                    refuse(StatusCode::CONFLICT, "this session is not known to the daemon")
                })?),
                "agent",
            ),
            Writer::Person => match map.get("session").and_then(Value::as_str) {
                Some(named) => (
                    Some(session_record(state, named).ok_or_else(|| {
                        refuse(StatusCode::NOT_FOUND, "no such session on this host")
                    })?),
                    "agent",
                ),
                None => (None, "person"),
            },
            Writer::Wrapper { .. } => {
                return Err(refuse(
                    StatusCode::FORBIDDEN,
                    "a wrapper token reports its session's lifecycle; it does not open notifications",
                ));
            }
        };
        let kind = match map.get("kind") {
            None => Kind::NeedsYou,
            Some(value) => parse(value, "kind")?,
        };
        let need = match (map.get("need"), kind) {
            (Some(value), _) => Some(parse(value, "need")?),
            (None, Kind::NeedsYou) => Some(Need::Question),
            (None, _) => None,
        };
        let urgency = match map.get("urgency") {
            Some(value) => parse(value, "urgency")?,
            None if kind == Kind::Report || need == Some(Need::Followup) => Urgency::Passive,
            None => Urgency::Active,
        };
        let text = |name: &str| map.get(name).and_then(Value::as_str).map(str::to_owned);
        let content = Content {
            kind,
            need,
            origin: Origin {
                how: How::Declared,
                signal: signal.into(),
            },
            urgency,
            title: text("title").unwrap_or_default(),
            body: text("body"),
            detail: text("detail"),
            request: declared_request(kind, map.get("request"))?,
            group: text("group"),
            refs: Refs {
                session: session.clone(),
                ..Refs::default()
            },
        };
        let suffix = text("key").unwrap_or_else(|| request_id.clone());
        let key = match &session {
            Some(session) => format!("session/{session}/ask/{suffix}"),
            None => format!("ask/{suffix}"),
        };
        let id = fresh_id().map_err(unavailable)?;
        let trust = match writer {
            Writer::Session { .. } => Trust::Declared,
            _ => Trust::Internal,
        };
        let opened = db
            .open_notification(write(state, Some(&request_id), trust), &id, &key, content)
            .map_err(unavailable)?;
        wake_readers(state, db);
        opened.map_err(refusal)
    })
    .await
}

fn refusal(refusal: Refusal) -> Refused {
    match refusal {
        Refusal::Resolved(resolution) => Refused(
            StatusCode::CONFLICT,
            json!({
                "error": "this notification is resolved; the answer that applied is in resolution",
                "resolution": resolution,
            }),
        ),
        Refusal::Stale => refuse(
            StatusCode::CONFLICT,
            "this notification changed after it was shown; read it again",
        ),
        Refusal::Invalid(why) => refuse(StatusCode::BAD_REQUEST, why),
    }
}

/// `POST /v2/notifications/<id>/<verb>`: answer, acknowledge, snooze, or resolve.
// spec[impl notification.answer.not-agent]
async fn change(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    Path((id, verb)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if let Err(refused) = on_this_host(rule) {
        return refused.into_response();
    }
    if !matches!(
        verb.as_str(),
        "answer" | "acknowledge" | "snooze" | "resolve"
    ) {
        return refuse(StatusCode::NOT_FOUND, "no such route").into_response();
    }
    let session = match &writer {
        Writer::Person => None,
        Writer::Session { session } if verb == "resolve" => Some(session.clone()),
        other => {
            return refuse(
                StatusCode::FORBIDDEN,
                format!(
                    "{} cannot {verb} a notification; the person does, with the local token",
                    other.kind()
                ),
            )
            .into_response();
        }
    };
    on_pool(state, move |state, db| {
        let map = body_object(&body)?;
        let request_id = request_id(&map)?;
        let row = found(db, &id)?;
        let step = match verb.as_str() {
            "acknowledge" => Step::Acknowledge,
            "snooze" => {
                let secs = map
                    .get("seconds")
                    .and_then(Value::as_u64)
                    .filter(|s| (1..=MAX_SNOOZE_MS / 1000).contains(s))
                    .ok_or_else(|| {
                        refuse(StatusCode::BAD_REQUEST, "seconds is a whole number from 1 to 604800")
                    })?;
                Step::Snooze(Timestamp::from_millis(now().millis() + secs * 1000))
            }
            "resolve" => {
                let reason: Reason = parse(
                    map.get("reason").unwrap_or(&json!("withdrawn")),
                    "reason",
                )?;
                if let Some(wrapper) = &session {
                    // An agent takes back only what its own session asked.
                    let own = session_record(state, wrapper).map(|r| format!("session/{r}/ask/"));
                    if reason != Reason::Withdrawn
                        || !own.is_some_and(|prefix| row.key.starts_with(&prefix))
                    {
                        return Err(refuse(
                            StatusCode::FORBIDDEN,
                            "a session token withdraws only what its own session asked",
                        ));
                    }
                }
                Step::Resolve(reason)
            }
            _ => {
                let given: Given = parse(&Value::Object(map.clone()), "answer")
                    .map_err(|_| refuse(StatusCode::BAD_REQUEST, "an answer names its action, with value or text when the action takes one"))?;
                let seen = match map.get("seen_updated") {
                    None => None,
                    Some(value) => Some(parse::<Timestamp>(value, "seen_updated")?),
                };
                let path = row.content.request.as_ref().map(|r| r.answer_path);
                if row.life.resolution.is_none() {
                    match path {
                        Some(AnswerPath::Mailbox) => {}
                        Some(AnswerPath::None) | None => {
                            return Err(refuse(
                                StatusCode::CONFLICT,
                                "Vapor has no safe way to deliver an answer to this request; open the session",
                            ));
                        }
                        Some(other) => {
                            return Err(refuse(
                                StatusCode::CONFLICT,
                                format!(
                                    "this daemon cannot deliver an answer by {} yet; open the session",
                                    other.as_str()
                                ),
                            ));
                        }
                    }
                }
                Step::Answer { given, seen }
            }
        };
        let done = db
            .notification_step(write(state, Some(&request_id), Trust::Internal), &id, &step)
            .map_err(unavailable)?;
        wake_readers(state, db);
        match done {
            Ok(Some(value)) => Ok(value),
            Ok(None) => Err(refuse(StatusCode::NOT_FOUND, "no such notification")),
            Err(Refusal::Stale) => {
                let mut refused = refusal(Refusal::Stale);
                refused.1["notification"] = found(db, &id)?.to_json();
                Err(refused)
            }
            Err(other) => {
                let mut refused = refusal(other);
                if refused.0 == StatusCode::CONFLICT {
                    refused.1["notification"] = found(db, &id)?.to_json();
                }
                Err(refused)
            }
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_core::RoutingPolicy;
    use vapor_proto::{
        AccountId, AdoptSessionRequest, PoolEvent, ProviderKind, SessionId, TaskAttention,
    };
    use vapor_store::notifications::NotificationRow;

    async fn adopted(session: &str) -> (DaemonState, String) {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let task = state
            .adopt_session(AdoptSessionRequest {
                pid: std::process::id(),
                host_id: None,
                session_id: SessionId(session.into()),
                account_id: AccountId("claude:work".into()),
                provider: ProviderKind::Claude,
                cwd: "/w".into(),
                rex_session: None,
                rex_block: None,
            })
            .await
            .unwrap();
        (state, task.id)
    }

    fn status(state: &DaemonState, session: &str, attention: Option<(AttentionKind, &str)>) {
        state.emit_event(PoolEvent::SessionStatus {
            session_id: SessionId(session.into()),
            activity: if attention.is_some() {
                vapor_proto::SessionActivity::NeedsYou
            } else {
                vapor_proto::SessionActivity::Working
            },
            attention: attention.map(|(kind, message)| TaskAttention {
                kind,
                message: message.into(),
                since_secs: 1,
            }),
            detail: None,
        });
    }

    fn rows(state: &DaemonState, all: bool) -> Vec<NotificationRow> {
        state
            .vapor_store()
            .unwrap()
            .notifications(&ListQuery {
                all,
                limit: 50,
                ..ListQuery::default()
            })
            .unwrap()
    }

    // The wrapper reports a permission prompt: the record is there when the report
    // call returns, before any later report, and the session's v1 attention is as it
    // always was. The person answers in the terminal: the record resolves as cleared.
    // spec[verify notification.needs-you.detected]
    #[tokio::test]
    async fn a_permission_report_opens_a_record_and_the_terminal_answer_clears_it() {
        let (state, task) = adopted("s1").await;
        status(
            &state,
            "s1",
            Some((AttentionKind::Permission, "Run git push origin main?")),
        );
        let open = rows(&state, false);
        assert_eq!(
            open.len(),
            1,
            "the record opens in the call that applies the report"
        );
        let record = &open[0];
        assert_eq!(record.key, format!("session/{task}/pause/permission"));
        assert_eq!(record.content.title, "A session asks for permission");
        assert_eq!(
            record.content.body.as_deref(),
            Some("Run git push origin main?")
        );
        assert_eq!(record.content.origin.how, How::Detected);
        assert_eq!(
            record.content.request.as_ref().unwrap().answer_path,
            AnswerPath::None
        );
        // TaskAttention on the v1 record is as the report set it.
        let v1 = state.get_task(&task).unwrap().attention.unwrap();
        assert_eq!(v1.kind, AttentionKind::Permission);
        assert_eq!(v1.message, "Run git push origin main?");
        // The same report again writes nothing.
        status(
            &state,
            "s1",
            Some((AttentionKind::Permission, "Run git push origin main?")),
        );
        assert_eq!(rows(&state, false)[0].life.count, 1);
        assert_eq!(
            state.vapor_store().unwrap().needs_you_count(now()).unwrap(),
            1
        );
        status(&state, "s1", None);
        assert!(rows(&state, false).is_empty());
        let resolved = &rows(&state, true)[0];
        assert_eq!(
            resolved.life.resolution.as_ref().unwrap().reason,
            Reason::Cleared
        );
        assert_eq!(
            state.vapor_store().unwrap().needs_you_count(now()).unwrap(),
            0
        );
        // After a restart the notes are empty: the first report brings records up to
        // date and opens no second record for a need already open.
        status(&state, "s1", Some((AttentionKind::Question, "Pick one")));
        state.notifications().seen.lock().unwrap().clear();
        status(&state, "s1", Some((AttentionKind::Question, "Pick one")));
        assert_eq!(rows(&state, false).len(), 1);
    }

    fn declared(db: &VaporStore, state: &DaemonState, key: &str, mission: Option<&str>) -> String {
        let mut content = Content {
            kind: Kind::NeedsYou,
            need: Some(Need::Question),
            origin: Origin {
                how: How::Declared,
                signal: "agent".into(),
            },
            urgency: Urgency::Active,
            title: "Which database?".into(),
            body: None,
            detail: None,
            request: declared_request(Kind::NeedsYou, None).ok().flatten(),
            group: None,
            refs: Refs::default(),
        };
        content.refs.mission = mission.map(str::to_owned);
        let id = fresh_id().unwrap();
        db.open_notification(write(state, None, Trust::Declared), &id, key, content)
            .unwrap()
            .unwrap();
        wake_readers(state, db);
        id
    }

    fn deliveries(db: &VaporStore, id: &str) -> Vec<(String, u64, String)> {
        db.notification_deliveries(id)
            .unwrap()
            .iter()
            .map(|d| {
                (
                    d["surface"].as_str().unwrap().to_owned(),
                    d["round"].as_u64().unwrap(),
                    d["state"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    // The delivery rules are built-in triggers a person can list and disable. A
    // declared request is delivered where the person is, and to its Mission's
    // manager; a detected one is listed and counted and delivers nothing; a
    // reminder and a snooze that ends deliver it again; acknowledging stops them.
    // spec[verify notification.interrupt.built-in-trigger]
    // spec[verify notification.needs-you.reminds+2]
    // spec[verify notification.mission.wakes-manager+2]
    // spec[verify notification.needs-you.through-triggers]
    #[tokio::test]
    async fn built_in_triggers_deliver_declared_records_and_their_reminders() {
        let (state, task) = adopted("s1").await;
        assert_eq!(seed_built_in_triggers(&state).unwrap(), 4);
        assert_eq!(seed_built_in_triggers(&state).unwrap(), 0, "written once");
        state.run_triggers().await.unwrap();
        let db = state.vapor_store().unwrap();
        let listed = db.triggers().unwrap().1;
        assert!(
            listed
                .iter()
                .filter(|t| t.name.starts_with("core."))
                .all(|t| t.owner == "core" && t.enabled)
        );

        status(&state, "s1", Some((AttentionKind::Question, "Pick one")));
        let asked = declared(&db, &state, "session/x/ask/q1", Some("deps"));
        state.run_triggers().await.unwrap();
        let detected = rows(&state, false)
            .into_iter()
            .find(|r| r.key.starts_with(&format!("session/{task}/pause/")))
            .unwrap();
        assert!(
            deliveries(&db, &detected.id).is_empty(),
            "a detected record never interrupts"
        );
        assert_eq!(
            deliveries(&db, &asked),
            [
                ("manager".to_owned(), 0, "pending".to_owned()),
                ("present".to_owned(), 0, "pending".to_owned())
            ]
        );
        // Running the evaluator again delivers nothing twice.
        state.run_triggers().await.unwrap();
        assert_eq!(deliveries(&db, &asked).len(), 2);

        // The first reminder is due five minutes on.
        let later = Timestamp::from_millis(now().millis() + vapor_notify::machine::REMIND_FIRST_MS);
        assert!(tick(&state, later).unwrap() >= 1);
        state.run_triggers().await.unwrap();
        assert!(deliveries(&db, &asked).contains(&("present".to_owned(), 1, "pending".to_owned())));

        // Acknowledged, it is not reminded; snoozed, it comes back when the snooze ends.
        let w = |at: Timestamp| Write {
            now: at,
            ..write(&state, None, Trust::Internal)
        };
        db.notification_step(w(later), &asked, &Step::Acknowledge)
            .unwrap()
            .unwrap();
        let much_later =
            Timestamp::from_millis(later.millis() + 10 * vapor_notify::machine::REMIND_MAX_MS);
        tick(&state, much_later).unwrap();
        db.notification_step(
            w(much_later),
            &asked,
            &Step::Snooze(Timestamp::from_millis(much_later.millis() + 1000)),
        )
        .unwrap()
        .unwrap();
        tick(&state, Timestamp::from_millis(much_later.millis() + 1000)).unwrap();
        state.run_triggers().await.unwrap();
        let rounds: Vec<u64> = deliveries(&db, &asked)
            .iter()
            .filter(|d| d.0 == "present")
            .map(|d| d.1)
            .collect();
        assert_eq!(
            rounds,
            [0, 1, 2],
            "no reminder while acknowledged; one when the snooze ended"
        );

        // A person disables the reminder rule: no more deliveries for reminders.
        let other = declared(&db, &state, "session/x/ask/q2", None);
        state.run_triggers().await.unwrap();
        assert_eq!(deliveries(&db, &other).len(), 1);
        let reminder = db.trigger("core.needs-you-remind").unwrap().unwrap();
        db.trigger_command(
            &state.host_id().0,
            &vapor_store::triggers::TriggerCommand {
                request_id: "off".into(),
                owner: vapor_store::triggers::PERSON.into(),
                target: Some(reminder.id.clone()),
                expected_revision: None,
                change: vapor_store::triggers::TriggerChange::Disable,
                body: "off".into(),
            },
            now(),
        )
        .unwrap();
        tick(
            &state,
            Timestamp::from_millis(much_later.millis() + vapor_notify::machine::REMIND_MAX_MS * 3),
        )
        .unwrap();
        state.run_triggers().await.unwrap();
        assert_eq!(deliveries(&db, &other).len(), 1);
    }

    #[tokio::test]
    async fn an_ended_session_withdraws_its_records_and_a_restart_withdraws_unknown_ones() {
        let (state, task) = adopted("s1").await;
        status(&state, "s1", Some((AttentionKind::Auth, "Sign in")));
        let db = state.vapor_store().unwrap();
        let orphan = fresh_id().unwrap();
        let mut content = detected(&state.get_task(&task).unwrap(), Need::Error, "x");
        content.refs.session = Some("gone".into());
        db.open_notification(
            write(&state, None, Trust::Internal),
            &orphan,
            "session/gone/pause/error",
            content,
        )
        .unwrap()
        .unwrap();
        reconcile_at_start(&state).unwrap();
        assert_eq!(
            db.notification(&orphan)
                .unwrap()
                .unwrap()
                .life
                .resolution
                .unwrap()
                .reason,
            Reason::Withdrawn
        );
        assert_eq!(
            rows(&state, false).len(),
            1,
            "the live session's record stays"
        );
        state.emit_event(PoolEvent::SessionEnded {
            session_id: SessionId("s1".into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            exit_code: 0,
            transcript_path: None,
            duration_secs: 3,
        });
        assert!(rows(&state, false).is_empty());
    }

    // Cloud Relay forwards no notification route, and the routes refuse a change
    // through the relay or a listener on another interface even if one were forwarded.
    #[tokio::test]
    async fn relay_and_other_hosts_change_nothing() {
        use tower::ServiceExt;
        let (state, _) = adopted("s1").await;
        state.set_local_token("t".into());
        let db = state.vapor_store().unwrap();
        let id = declared(&db, &state, "ask/q1", None);
        let relay = crate::http::relay_router(state.clone());
        let answer = json!({"request_id": "p1", "action": "reply", "text": "yes"});
        for path in [
            format!("/v2/notifications/{id}/answer"),
            "/v2/notifications".to_owned(),
            format!("/v2/notifications/{id}"),
        ] {
            let (status, _) =
                crate::relay::execute_rpc(&relay, "POST", &path, Some(answer.clone())).await;
            assert_eq!(status, 403, "{path}");
            let (status, _) = crate::relay::execute_rpc(&relay, "GET", &path, None).await;
            assert_eq!(status, 403, "{path}");
        }
        let direct = axum::http::Request::post(format!("/v2/notifications/{id}/answer"))
            .header("content-type", "application/json")
            .header("authorization", "Bearer t")
            .body(axum::body::Body::from(answer.to_string()))
            .unwrap();
        let status = relay.oneshot(direct).await.unwrap().status();
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(on_this_host(HostRule::Remote).is_err());
        assert!(on_this_host(HostRule::Relay).is_err());
        assert!(on_this_host(HostRule::Socket).is_ok());
        assert!(on_this_host(HostRule::Loopback(1)).is_ok());
        assert_eq!(
            db.notification(&id).unwrap().unwrap().life.state,
            vapor_notify::State::Open
        );
    }

    // Every test here runs on a state with no paths: its store is in memory, and its
    // local token is set in memory, so no test reaches a file of a real install.
    #[tokio::test]
    async fn tests_reach_no_real_path() {
        let (state, _) = adopted("s1").await;
        assert!(state.state_path().is_none());
        seed_built_in_triggers(&state).unwrap();
        tick(&state, now()).unwrap();
        assert!(
            state.state_path().is_none(),
            "nothing opened a database file"
        );
    }
}
