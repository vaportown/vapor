// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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
//! listener on another interface, nothing here changes. The token rules keep a
//! session's own token from answering; a program running as the same user can still
//! read the person's local token, so they are one layer, not confinement. A client
//! without a session token (for example, after a late first report) writes
//! with the local token:
//! `open` naming a session is recorded as that session's, while any other change
//! sent with the local token is recorded as the person's.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex as StdMutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use vapor_events::{Timestamp, Trust};
use vapor_notify::machine::MAX_SNOOZE_MS;
use vapor_notify::{
    AnswerPath, Content, Given, How, Kind, Need, Origin, Reason, Refs, Refusal, Request, Urgency,
};
use vapor_proto::{AttentionKind, TaskRecord, TaskState};
use vapor_store::VaporStore;
use vapor_store::notifications::{ListQuery, NotificationRow, Step, Write, fresh_id};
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
/// The longest key suffix or request id a caller may send.
const MAX_ID: usize = 64;
/// The writer of the person's own requests.
const PERSON: &str = "user";

/// The default request of a declared question: answered with text, by mailbox.
const TEXT_REQUEST: &str = r#"{"answer": {"kind": "text"},
 "actions": [{"id": "reply", "label": "Reply"}, {"id": "dismiss", "label": "Dismiss"},
             {"id": "open", "label": "Open session"}],
 "answer_path": "mailbox"}"#;

/// What the daemon remembers of each session's reported need, so a report that
/// repeats it writes nothing. Not kept across a restart: the first report after
/// one brings the records up to date.
#[derive(Debug, Default)]
pub(crate) struct NotificationNotes {
    seen: StdMutex<HashMap<String, Option<(Need, String)>>>,
    browser_retries: StdMutex<BTreeSet<String>>,
}

impl NotificationNotes {
    fn retry_browser(&self, id: &str) {
        self.browser_retries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_owned());
    }
}

pub(crate) fn browser_retries(state: &DaemonState) -> BTreeSet<String> {
    std::mem::take(
        &mut *state
            .notifications()
            .browser_retries
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    )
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
            signal: if need == Need::Handoff {
                "browser"
            } else {
                "terminal"
            }
            .into(),
        },
        urgency: Urgency::Active,
        title: vapor_notify::detected_title(need).into(),
        body: body_text(message),
        detail: None,
        request: Some(Request::open_only()),
        group: None,
        refs: Refs {
            session: Some(task.id.clone()),
            harness: task
                .account_id
                .as_ref()
                .filter(|_| need != Need::Handoff)
                .map(|a| a.0.clone()),
            ..Refs::default()
        },
    }
}

/// Brings a session's records up to date with what it reports now: a need opens or
/// updates its record, and a need that went away resolves as cleared. Called in the
/// same call that applies the report, before the change is broadcast, so a reader
/// that hears of the session finds its record. A pending terminal request
/// takes priority while the Browser action stays available in the session.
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
                .or_else(|| {
                    state
                        .browser_message(task)
                        .map(|m| (Need::Handoff, m.to_owned()))
                })
        })
        .flatten();
    let notes = state.notifications();
    let browser = {
        let seen = notes.seen.lock().unwrap_or_else(|e| e.into_inner());
        if !ended && seen.get(&task.id) == Some(&current) {
            return;
        }
        matches!(seen.get(&task.id), Some(Some((Need::Handoff, _))))
            || matches!(current, Some((Need::Handoff, _)))
    };
    let Ok(db) = state.vapor_store() else {
        if browser {
            notes.retry_browser(&task.id);
        }
        return;
    };
    let record = current.as_ref().map(|(need, message)| {
        (
            vapor_notify::pause_key(&task.id, *need),
            detected(task, *need, message),
        )
    });
    if let Err(err) = db.sync_session_needs(
        write(state, None, "", Trust::Internal),
        &task.id,
        record
            .as_ref()
            .map(|(key, content)| (key.as_str(), content.clone())),
        ended,
    ) {
        if browser {
            notes.retry_browser(&task.id);
        }
        eprintln!(
            "vapord: the notification for session {} was not recorded: {err}",
            task.id
        );
        return;
    }
    // Cache only committed records. A dismissal after a failed write must
    // still find the Browser notification that is open in the database.
    let mut seen = notes.seen.lock().unwrap_or_else(|e| e.into_inner());
    if ended {
        seen.remove(&task.id);
    } else {
        seen.insert(task.id.clone(), current);
    }
    drop(seen);
    wake_readers(state, &db);
}

/// Serialize with wrapper reports. A Browser poll may finish after the
/// person has answered a terminal request or the session has ended.
/// The tab is the only place that accepts the browser action.
// spec[impl session.turn.pause-notification+3]
// spec[impl notification.needs-you.through-triggers]
pub(crate) fn browser_changed(state: &DaemonState, id: &str) {
    let _reports = state.report_lock();
    if let Some(task) = state.get_task(id)
        && task.host_id.as_ref() == Some(state.host_id())
    {
        session_changed(state, &task);
        return;
    }
    // A dismissed session can disappear without another status report.
    // Leave questions the person was asked through other channels alone.
    let notes = state.notifications();
    let seen = notes.seen.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(seen.get(id), Some(Some((Need::Handoff, _)))) {
        drop(seen);
        if let Ok(db) = state.vapor_store()
            && db
                .sync_session_needs(write(state, None, "", Trust::Internal), id, None, false)
                .is_ok()
        {
            notes
                .seen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
            wake_readers(state, &db);
        } else {
            notes.retry_browser(id);
        }
    }
}

fn write<'a>(
    state: &'a DaemonState,
    request_id: Option<&'a str>,
    writer: &'a str,
    trust: Trust,
) -> Write<'a> {
    Write {
        host: &state.host_id().0,
        request_id,
        writer,
        trust,
        now: now(),
    }
}

/// Tells log readers that a record the daemon wrote on its own grew the log.
pub(crate) fn note_written(state: &DaemonState, db: &VaporStore) {
    wake_readers(state, db);
}

/// Tells log readers, the trigger evaluator among them, that the log grew.
pub(crate) fn wake_readers(state: &DaemonState, db: &VaporStore) {
    if let Ok(head) = db.event_head() {
        state.event_log().note_head(head);
    }
}

// Dispositions are durable. Notify the scheduler only for a Mission mailbox
// that can have become ready, including when its deadline fired after restart.
pub(crate) fn note_mailbox_disposition(state: &DaemonState, response: &Value) {
    let notification = &response["notification"];
    if notification["refs"]["mission"].is_string()
        && matches!(
            notification["resolution"]["reason"].as_str(),
            Some("answered" | "expired")
        )
    {
        state.mission_wake().notify_one();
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
            ..write(state, None, "", Trust::Internal)
        };
        if let Ok(Some(response)) = db.notification_step(w, &id, &Step::Due)? {
            note_mailbox_disposition(state, &response);
            changed += 1;
        }
    }
    if changed > 0 {
        wake_readers(state, &db);
    }
    Ok(changed)
}

/// Writes each built-in trigger that delivers records with owner `core` when it is
/// missing, at every start. A person can disable one, which is kept; no route
/// renames, edits, or removes one.
// spec[impl notification.interrupt.built-in-trigger]
pub(crate) fn seed_built_in_triggers(state: &DaemonState) -> Result<usize, String> {
    use vapor_store::triggers::{CORE, TriggerChange, TriggerCommand};
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    let mut written = 0;
    for spec in vapor_notify::built_in_triggers() {
        let name = spec["name"].as_str().unwrap_or_default().to_owned();
        match db.trigger(&name)? {
            Some(row) if row.owner == CORE => continue,
            Some(_) => {
                eprintln!(
                    "vapord: a trigger that is not built in holds the name {name}; the built-in trigger was not written"
                );
                continue;
            }
            None => {}
        }
        let cmd = TriggerCommand {
            request_id: format!("built-in/{name}/{}", now().millis()),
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
    for session in db.sessions_with_open_notifications()? {
        if !tasks.iter().any(|t| t.id == session) {
            db.sync_session_needs(
                write(state, None, "", Trust::Internal),
                &session,
                None,
                true,
            )?;
        }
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
/// Nothing shows these rows yet: the surfaces that read them come later.
pub(crate) fn deliver(
    state: &DaemonState,
    db: &VaporStore,
    firing: &FiringRow,
    surfaces: &[String],
) -> Result<Value, String> {
    let surfaces: Vec<&'static str> = surfaces
        .iter()
        .filter_map(|s| {
            vapor_triggers::definition::SURFACES
                .iter()
                .copied()
                .find(|k| k == s)
        })
        .collect();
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
        return Ok(json!({ "deliver": surfaces, "written": 0 }));
    };
    let round = u32::try_from(event.data["round"].as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
    let asker = asker_session(event.subject.id(), db);
    let busy = state.attention().lock().busy_for(asker.as_deref());
    let routes = route_by_presence(&surfaces, state.presence().follow().borrow().state, busy);
    let written = db.deliver_notification(
        &state.host_id().0,
        &firing.id,
        event.subject.id(),
        round,
        &routes,
        now(),
    )?;
    if written > 0 {
        wake_readers(state, db);
    }
    Ok(json!({ "deliver": surfaces, "round": round, "written": written }))
}

/// Resolves `present`, wherever the person is, by the presence reading: the phone
/// while the person is away, and this host marked `quiet` during a call or a screen
/// share, so no window or sound appears on a screen others may see. Only the choice
/// of the phone says anything about presence, and it stays in this host's log until
/// a phone surface reads it.
// spec[impl person.ask.away-to-phone]
// spec[impl person.ask.quiet]
// spec[impl person.ask.away-bit]
// spec[impl person.ask.away-bit-by-surface]
/// The session that opened a record, from its key (`session/<id>/...`), or `None`
/// for the person's own programs.
fn asker_session(id: &str, db: &VaporStore) -> Option<String> {
    let key = db.notification(id).ok().flatten()?.key;
    key.strip_prefix("session/")?
        .split('/')
        .next()
        .map(str::to_owned)
}

/// Where a delivery goes. `present` follows the person: away sends it to the phone,
/// and a call, a share, or another program holding the person's attention (`busy`)
/// keeps it on the host without sound or focus. Only the surface and the word
/// `quiet` are recorded, never the presence state.
pub(crate) fn route_by_presence(
    surfaces: &[&'static str],
    presence: vapor_events::presence::State,
    busy: bool,
) -> Vec<(&'static str, Option<&'static str>)> {
    use vapor_events::presence::State as P;
    let mut routes: Vec<(&'static str, Option<&'static str>)> = Vec::new();
    for &surface in surfaces {
        let route = match (surface, presence) {
            ("present", P::Away) => ("ios", None),
            ("present", P::OnCall | P::Sharing) => ("present", Some("quiet")),
            ("present", _) if busy => ("present", Some("quiet")),
            (surface, _) => (surface, None),
        };
        if !routes.iter().any(|(s, _)| *s == route.0) {
            routes.push(route);
        }
    }
    routes
}

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/notifications", get(list).post(open))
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

/// A query string as key and value pairs, at most 8 of them.
fn query_pairs(raw: Option<&str>) -> Result<Vec<(&str, &str)>, Refused> {
    let pairs: Vec<_> = raw
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| p.split_once('=').unwrap_or((p, "")))
        .collect();
    if pairs.len() > 8 {
        return Err(refuse(StatusCode::BAD_REQUEST, "too many query parameters"));
    }
    Ok(pairs)
}

/// `GET /v2/notifications`: the records and the needs-you count, or with
/// `count_only` the count alone.
// spec[impl notification.inbox.always]
// spec[ref notification.count.same-everywhere+3]
async fn list(State(state): State<DaemonState>, RawQuery(raw): RawQuery) -> Response {
    let mut query = ListQuery {
        limit: 100,
        ..ListQuery::default()
    };
    let mut count_only = false;
    let pairs = match query_pairs(raw.as_deref()) {
        Ok(pairs) => pairs,
        Err(refused) => return refused.into_response(),
    };
    for (key, value) in pairs {
        match key {
            "mailbox_for" if value == "mac" => query.mac_mailbox = true,
            "before" if vapor_notify::form::record_id(value) => {
                query.before = Some(value.to_owned())
            }
            "all" if matches!(value, "" | "1" | "true") => query.all = true,
            "count_only" if matches!(value, "" | "1" | "true") => count_only = true,
            "session" if !value.is_empty() && value.len() <= 256 => {
                query.session = Some(value.to_owned());
            }
            "limit"
                if value
                    .parse()
                    .is_ok_and(|n: usize| (1..=MAX_LIST).contains(&n)) =>
            {
                query.limit = value.parse().unwrap_or(100);
            }
            _ => {
                return refuse(StatusCode::BAD_REQUEST, format!("bad query {key:?}"))
                    .into_response();
            }
        }
    }
    if (query.before.is_some() && !query.mac_mailbox)
        || (query.mac_mailbox
            && (query.all || count_only || query.limit > vapor_notify::form::LIST_LIMIT))
    {
        return bad_request(
            "mailbox pages use a limit of 1 to 32 with an optional previous notification",
        )
        .into_response();
    }
    on_pool(state, move |_, db| {
        let count = db.needs_you_count().map_err(unavailable)?;
        if count_only {
            return Ok(json!({ "needs_you": count }));
        }
        // Fetch one extra eligible row to determine whether another page exists.
        let page_size = query.limit;
        if query.mac_mailbox {
            query.limit += 1;
        }
        let mut rows = db.notifications(&query).map_err(unavailable)?;
        let has_more = rows.len() > page_size;
        rows.truncate(page_size);
        let views: Vec<_> = rows.iter().map(NotificationRow::view).collect();
        if query.mac_mailbox {
            let next_before = rows.last().filter(|_| has_more).map(|row| &row.id);
            return Ok(
                json!({ "notifications": views, "needs_you": count, "next_before": next_before }),
            );
        }
        Ok(json!({ "notifications": views, "needs_you": count }))
    })
    .await
}

fn found(db: &VaporStore, id: &str) -> Result<NotificationRow, Refused> {
    db.notification(id)
        .map_err(unavailable)?
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such notification"))
}

async fn show(
    State(state): State<DaemonState>,
    rule: Option<Extension<HostRule>>,
    Path(id): Path<String>,
) -> Response {
    let local = rule.is_some_and(|Extension(rule)| on_this_host(rule).is_ok());
    on_pool(state, move |_, db| {
        let row = found(db, &id)?;
        let mut shown = row.to_json();
        let mut deliveries = db.notification_deliveries(&id).map_err(unavailable)?;
        // A quiet delivery says the person is on a call, sharing, or busy with another
        // program. That stays on this host.
        // spec[impl person.ask.away-bit]
        if !local {
            for delivery in &mut deliveries {
                if delivery["reason"] == "quiet" {
                    delivery["reason"] = Value::Null;
                }
            }
        }
        shown["deliveries"] = json!(deliveries);
        Ok(shown)
    })
    .await
}

/// `GET /v2/notifications/<id>/answer?wait=<secs>`: the asker's long poll. Answers
/// at once when the record is resolved, else when it resolves or the wait ends. It
/// only reads: the clock expires requests.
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
    match query_pairs(raw.as_deref()) {
        Ok(pairs) => {
            for (key, value) in pairs {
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
        }
        Err(refused) => return refused.into_response(),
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
                Ok(json!({
                    "id": row.id,
                    "state": row.life.state,
                    "resolution": row.life.resolution,
                    "updated": row.life.updated,
                }))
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

/// A request id or a key suffix: 1 to 64 of letters, digits, and `- _ .`.
fn is_id(text: &str) -> bool {
    (1..=MAX_ID).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn bad_request(err: impl std::fmt::Display) -> Refused {
    refuse(StatusCode::BAD_REQUEST, err.to_string())
}

/// Reads a route's JSON body into its typed form, refusing unknown fields, and
/// checks its request id.
fn body<T: serde::de::DeserializeOwned>(
    bytes: &Bytes,
    request_id: impl Fn(&T) -> &str,
) -> Result<T, Refused> {
    let parsed: T = serde_json::from_slice(bytes).map_err(bad_request)?;
    if !is_id(request_id(&parsed)) {
        return Err(bad_request(
            "request_id is 1 to 64 of letters, digits, and - _ .",
        ));
    }
    Ok(parsed)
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

/// The body of `POST /v2/notifications`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenBody {
    request_id: String,
    key: Option<String>,
    kind: Option<Kind>,
    need: Option<Need>,
    urgency: Option<Urgency>,
    #[serde(default)]
    title: String,
    body: Option<String>,
    detail: Option<String>,
    request: Option<Request>,
    group: Option<String>,
    /// Under a wrapper that gives its session no token: the session that asks.
    session: Option<String>,
}

/// `POST /v2/notifications`: an agent or the person declares a need, a report, or a
/// problem. A session token's record names its own session, whatever the body
/// says, and its key sits under that session. A write with the local token that
/// names a session is that session's, recorded as declared with the session as its
/// source, never as the person's.
// spec[impl notification.needs-you.declared]
// spec[impl notification.needs-you.question]
// spec[impl notification.report.declared]
async fn open(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    bytes: Bytes,
) -> Response {
    if let Err(refused) = on_this_host(rule) {
        return refused.into_response();
    }
    on_pool(state, move |state, db| {
        let b: OpenBody = body(&bytes, |b: &OpenBody| &b.request_id)?;
        let named = match &writer {
            Writer::Session { session } => Some(session.as_str()),
            Writer::Person => b.session.as_deref(),
            Writer::Wrapper { .. } => {
                return Err(refuse(
                    StatusCode::FORBIDDEN,
                    "a wrapper token reports its session's lifecycle; it does not open notifications",
                ));
            }
        };
        let session = named
            .map(|named| {
                session_record(state, named)
                    .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such session on this host"))
            })
            .transpose()?;
        let kind = b.kind.unwrap_or(Kind::NeedsYou);
        let need = b.need.or((kind == Kind::NeedsYou).then_some(Need::Question));
        let urgency = match b.urgency {
            // Time-sensitive is a Mission's choice, not an agent's.
            Some(Urgency::TimeSensitive) if session.is_some() => {
                return Err(bad_request("a session cannot mark a notification time_sensitive"));
            }
            Some(urgency) => urgency,
            None if kind == Kind::Report || need == Some(Need::Followup) => Urgency::Passive,
            None => Urgency::Active,
        };
        let request = match b.request {
            Some(request) => Some(request),
            None if kind == Kind::NeedsYou => serde_json::from_str(TEXT_REQUEST).ok(),
            None => None,
        };
        if request
            .as_ref()
            .is_some_and(|r| !matches!(r.answer_path, AnswerPath::Mailbox | AnswerPath::None))
        {
            return Err(bad_request(
                "this daemon delivers answers by mailbox only; use answer_path mailbox or none",
            ));
        }
        let suffix = b.key.unwrap_or_else(|| b.request_id.clone());
        if !is_id(&suffix) {
            return Err(bad_request("key is 1 to 64 of letters, digits, and - _ ."));
        }
        let (key, writer_id, signal) = match &session {
            Some(session) => (
                format!("session/{session}/ask/{suffix}"),
                format!("session/{session}"),
                "agent",
            ),
            None => (format!("ask/{suffix}"), PERSON.to_owned(), "person"),
        };
        let content = Content {
            kind,
            need,
            origin: Origin {
                how: How::Declared,
                signal: signal.into(),
            },
            urgency,
            title: b.title,
            body: b.body,
            detail: b.detail,
            request,
            group: b.group,
            refs: Refs {
                session: session.clone(),
                ..Refs::default()
            },
        };
        let id = fresh_id().map_err(unavailable)?;
        let trust = if session.is_some() {
            Trust::Declared
        } else {
            Trust::Internal
        };
        let w = write(state, Some(&b.request_id), &writer_id, trust);
        let named_question = session.as_deref().filter(|_| content.counts());
        let opened = state.admit_question(named_question, || db.open_notification(w, &id, &key, content))
            .map_err(|err| match err {
                crate::state::TaskControlError::Conflict(message) => refuse(StatusCode::CONFLICT, message),
                _ => unavailable("Cannot verify the session's archive state."),
            })?.map_err(unavailable)?;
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
        Refusal::Invalid(why) => bad_request(why),
    }
}

/// The body of `POST /v2/notifications/<id>/<verb>`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeBody {
    /// Versioned person submissions name the host that showed this request.
    host_id: Option<String>,
    request_id: String,
    /// `snooze`: for how long.
    seconds: Option<u64>,
    /// `resolve`: why.
    reason: Option<Reason>,
    /// `answer`: the action, its value or text, and the version the person saw.
    action: Option<String>,
    value: Option<Value>,
    text: Option<String>,
    seen_updated: Option<Timestamp>,
}

/// `POST /v2/notifications/<id>/<verb>`: answer, acknowledge, snooze, or resolve.
// spec[impl notification.answer.not-agent]
pub(crate) async fn change(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    peer: Option<Extension<axum::extract::ConnectInfo<crate::http::Peer>>>,
    Path((id, verb)): Path<(String, String)>,
    bytes: Bytes,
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
        // Every answer uses the person's local authority, including older clients.
        if verb == "answer"
            && let Err(denied) = crate::connections::not_from_a_session(state, peer.map(|p| p.0.0))
        {
            return Err(refuse(denied.into_response().status(), "answer from the local person's app"));
        }
        let b: ChangeBody = body(&bytes, |b: &ChangeBody| &b.request_id)?;
        if let Some(host) = &b.host_id {
            if host != &state.host_id().0 {
                return Err(refuse(StatusCode::FORBIDDEN, "the request belongs to another host"));
            }
            if verb != "answer" || b.seen_updated.is_none() {
                return Err(bad_request("a host-bound answer names the version shown"));
            }

        }
        let row = found(db, &id)?;
        let mut answered: Option<String> = None;
        let mut writer_id = PERSON.to_owned();
        let step = match verb.as_str() {
            "acknowledge" => Step::Acknowledge,
            "snooze" => {
                let secs = b
                    .seconds
                    .filter(|s| (1..=MAX_SNOOZE_MS / 1000).contains(s))
                    .ok_or_else(|| bad_request("seconds is a whole number from 1 to 604800"))?;
                Step::Snooze(Timestamp::from_millis(now().millis() + secs * 1000))
            }
            "resolve" => {
                let reason = b.reason.unwrap_or(Reason::Withdrawn);
                if let Some(wrapper) = &session {
                    // An agent takes back only what its own session asked.
                    let own = session_record(state, wrapper);
                    let mine = own
                        .as_ref()
                        .is_some_and(|r| row.key.starts_with(&format!("session/{r}/ask/")));
                    if reason != Reason::Withdrawn || !mine {
                        return Err(refuse(
                            StatusCode::FORBIDDEN,
                            "a session token withdraws only what its own session asked",
                        ));
                    }
                    writer_id = format!("session/{}", own.unwrap_or_default());
                }
                Step::Resolve(reason)
            }
            _ => {
                answered = b.action.clone();
                let given = Given {
                    action: b.action.ok_or_else(|| bad_request("an answer names its action"))?,
                    value: b.value,
                    text: b.text,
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
                Step::Answer {
                    given,
                    seen: b.seen_updated,
                }
            }
        };
        let trust = if session.is_some() {
            Trust::Declared
        } else {
            Trust::Internal
        };
        let w = write(state, Some(&b.request_id), &writer_id, trust);
        let surface = b.host_id.as_ref().map(|_| "mac");
        let done = db.notification_step_receipt(w, &id, &step, surface).map_err(unavailable)?;
        wake_readers(state, db);
        match done {
            Ok(Some(receipt)) => {
                if row.life.resolution.is_none() {
                    note_mailbox_disposition(state, &receipt.response);
                }
                if let Some(action) = &answered
                    && receipt.applied
                {
                    crate::claude_login::answered(state, &row.key, action);
                }
                Ok(receipt.response)
            }
            Ok(None) => Err(refuse(StatusCode::NOT_FOUND, "no such notification")),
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
                host_id: Some(state.host_id().clone()),
                session_id: SessionId(session.into()),
                account_id: AccountId("claude:work".into()),
                provider: ProviderKind::Claude,
                cwd: "/w".into(),
                rex_session: None,
                rex_block: None,
                native_session_id: None,
            })
            .await
            .unwrap();
        (state, task.id)
    }

    #[tokio::test]
    async fn local_answer_requires_an_attributable_person_before_reading_the_form() {
        let (state, task) = adopted("peer-check").await;
        assert_eq!(state.get_task(&task).unwrap().pid, Some(std::process::id()));
        let response = change(
            State(state),
            Extension(Writer::Person),
            Extension(HostRule::Socket),
            Some(Extension(axum::extract::ConnectInfo(
                crate::http::Peer::Unknown,
            ))),
            Path(("unused".into(), "answer".into())),
            Bytes::new(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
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
        assert_eq!(state.vapor_store().unwrap().needs_you_count().unwrap(), 1);
        status(&state, "s1", None);
        assert!(rows(&state, false).is_empty());
        let resolved = &rows(&state, true)[0];
        assert_eq!(
            resolved.life.resolution.as_ref().unwrap().reason,
            Reason::Cleared
        );
        assert_eq!(state.vapor_store().unwrap().needs_you_count().unwrap(), 0);
        // After a restart the notes are empty: the first report brings records up to
        // date and opens no second record for a need already open.
        status(&state, "s1", Some((AttentionKind::Question, "Pick one")));
        state.notifications().seen.lock().unwrap().clear();
        status(&state, "s1", Some((AttentionKind::Question, "Pick one")));
        assert_eq!(rows(&state, false).len(), 1);
    }

    fn declared(db: &VaporStore, state: &DaemonState, key: &str, urgency: Urgency) -> String {
        let content = Content {
            kind: Kind::NeedsYou,
            need: Some(Need::Question),
            origin: Origin {
                how: How::Declared,
                signal: "agent".into(),
            },
            urgency,
            title: "Which database?".into(),
            body: None,
            detail: None,
            request: serde_json::from_str(TEXT_REQUEST).ok(),
            group: None,
            refs: Refs::default(),
        };
        let id = fresh_id().unwrap();
        db.open_notification(write(state, None, "", Trust::Declared), &id, key, content)
            .unwrap()
            .unwrap();
        wake_readers(state, db);
        id
    }

    fn deliveries(db: &VaporStore, id: &str) -> Vec<(u64, String)> {
        db.notification_deliveries(id)
            .unwrap()
            .iter()
            .map(|d| {
                assert_eq!(d["surface"], "present");
                (
                    d["round"].as_u64().unwrap(),
                    d["state"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    fn rounds(pairs: &[(u64, &str)]) -> Vec<(u64, String)> {
        pairs.iter().map(|(r, s)| (*r, (*s).to_owned())).collect()
    }

    // The delivery rules are built-in triggers a person can list and disable. A
    // declared request is delivered where the person is; a detected one is listed and
    // counted and delivers nothing. A reminder, a snooze that ends, and a rise in
    // urgency each deliver it again, acknowledged or not, until it resolves.
    // spec[verify notification.interrupt.built-in-trigger]
    // spec[verify notification.needs-you.reminds+2]
    // spec[verify notification.needs-you.through-triggers]
    #[tokio::test]
    async fn built_in_triggers_deliver_declared_records_and_their_reminders() {
        let (state, task) = adopted("s1").await;
        assert_eq!(seed_built_in_triggers(&state).unwrap(), 3);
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
        let asked = declared(&db, &state, "session/x/ask/q1", Urgency::Active);
        state.run_triggers().await.unwrap();
        let detected = rows(&state, false)
            .into_iter()
            .find(|r| r.key.starts_with(&format!("session/{task}/pause/")))
            .unwrap();
        assert!(
            deliveries(&db, &detected.id).is_empty(),
            "a detected record never interrupts"
        );
        assert_eq!(deliveries(&db, &asked), rounds(&[(0, "pending")]));
        // Running the evaluator again delivers nothing twice.
        state.run_triggers().await.unwrap();
        assert_eq!(deliveries(&db, &asked).len(), 1);

        let w = |at: Timestamp| Write {
            now: at,
            ..write(&state, None, "", Trust::Internal)
        };
        let at = |ms: u64| Timestamp::from_millis(now().millis() + ms);
        // Acknowledged, it is still reminded: the first reminder is due five minutes on.
        db.notification_step(w(at(0)), &asked, &Step::Acknowledge)
            .unwrap()
            .unwrap();
        assert!(tick(&state, at(vapor_notify::machine::REMIND_FIRST_MS)).unwrap() >= 1);
        state.run_triggers().await.unwrap();
        // Snoozed, it is silent, and it comes back when the snooze ends.
        let snooze_at = at(vapor_notify::machine::REMIND_FIRST_MS + 1);
        let until = at(vapor_notify::machine::REMIND_FIRST_MS + 1000);
        db.notification_step(w(snooze_at), &asked, &Step::Snooze(until))
            .unwrap()
            .unwrap();
        tick(&state, until).unwrap();
        state.run_triggers().await.unwrap();
        assert_eq!(
            deliveries(&db, &asked),
            rounds(&[(0, "pending"), (1, "pending"), (2, "pending")]),
            "the reminder of an acknowledged record and the snooze's end each deliver"
        );

        // A passive request that turns active is delivered for the rise.
        let quiet = declared(&db, &state, "session/x/ask/q2", Urgency::Passive);
        state.run_triggers().await.unwrap();
        assert_eq!(deliveries(&db, &quiet), rounds(&[(0, "suppressed")]));
        declared(&db, &state, "session/x/ask/q2", Urgency::Active);
        state.run_triggers().await.unwrap();
        assert_eq!(
            deliveries(&db, &quiet),
            rounds(&[(0, "suppressed"), (1, "pending")])
        );

        // A person disables the reminder rule: no more deliveries for reminders.
        let other = declared(&db, &state, "session/x/ask/q3", Urgency::Active);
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
        tick(&state, at(vapor_notify::machine::REMIND_MAX_MS * 3)).unwrap();
        state.run_triggers().await.unwrap();
        assert_eq!(deliveries(&db, &other).len(), 1);
        // A disabled built-in stays as the person left it after a restart's seed.
        assert_eq!(seed_built_in_triggers(&state).unwrap(), 0);
        assert!(
            !db.trigger("core.needs-you-remind")
                .unwrap()
                .unwrap()
                .enabled
        );
    }

    // A person's trigger that took a built-in name on a daemon that allowed it is
    // never replaced: the seed leaves it, and once the person removes it, the
    // next start writes the built-in trigger.
    #[tokio::test]
    async fn a_persons_trigger_with_a_built_in_name_is_kept_until_removed() {
        use vapor_store::triggers::{PERSON, TriggerChange, TriggerCommand};
        let (state, _) = adopted("s1").await;
        let db = state.vapor_store().unwrap();
        let spec = json!({"name": "core.problem", "on": [{"event": "session.ended"}],
                          "do": [{"emit": "mine"}]});
        db.trigger_command(
            &state.host_id().0,
            &TriggerCommand {
                request_id: "old".into(),
                owner: PERSON.into(),
                target: None,
                expected_revision: None,
                change: TriggerChange::Create {
                    name: "core.problem".into(),
                    spec: spec.clone(),
                    enabled: true,
                },
                body: spec.to_string(),
            },
            now(),
        )
        .unwrap();
        assert_eq!(seed_built_in_triggers(&state).unwrap(), 2);
        let mine = db.trigger("core.problem").unwrap().unwrap();
        assert_eq!(mine.owner, PERSON, "never silently replaced");
        let edit = json!({"request_id": "e1", "command": "update", "trigger": "core.problem",
                          "definition": spec});
        let refused =
            crate::triggers_v2::command(&state, &db, &Writer::Person, &edit.to_string().into());
        assert!(refused.is_err(), "still not edited under a built-in name");
        let remove = json!({"request_id": "r1", "command": "remove", "trigger": "core.problem"});
        assert!(
            crate::triggers_v2::command(&state, &db, &Writer::Person, &remove.to_string().into())
                .is_ok(),
            "a person's trigger under a built-in name is removed"
        );
        assert_eq!(seed_built_in_triggers(&state).unwrap(), 1);
        assert_eq!(db.trigger("core.problem").unwrap().unwrap().owner, "core");
        let built_in = json!({"request_id": "r2", "command": "remove", "trigger": "core.problem"});
        assert!(
            crate::triggers_v2::command(&state, &db, &Writer::Person, &built_in.to_string().into())
                .is_err(),
            "the built-in trigger is not removed"
        );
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
            write(&state, None, "", Trust::Internal),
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
        let id = declared(&db, &state, "ask/q1", Urgency::Active);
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

    // A question delivered to wherever the person is follows presence: to the phone
    // while the person is away, and quiet on this host during a call or a share.
    // spec[verify person.ask.away-to-phone]
    // spec[verify person.ask.quiet]
    // spec[verify person.ask.away-bit-by-surface]
    // spec[verify person.ask.away-bit]
    // spec[verify person.ask.quiet-when-held]
    #[tokio::test]
    async fn present_deliveries_follow_presence() {
        use vapor_events::presence::{Reading, State as P};
        assert_eq!(
            route_by_presence(&["present", "ios"], P::Away, false),
            [("ios", None)],
            "one phone delivery, and the surface alone says away"
        );
        assert_eq!(route_by_presence(&["mac"], P::Away, false), [("mac", None)]);
        assert_eq!(
            route_by_presence(&["present"], P::Available, true),
            [("present", Some("quiet"))],
            "another program holds the turn"
        );
        assert_eq!(
            route_by_presence(&["present"], P::Away, true),
            [("ios", None)]
        );
        let (state, _) = adopted("s1").await;
        seed_built_in_triggers(&state).unwrap();
        // The first run starts the evaluator after the events already written.
        state.run_triggers().await.unwrap();
        let db = state.vapor_store().unwrap();
        for (presence, key, surface, reason) in [
            (P::Away, "ask/away", "ios", None),
            (P::OnCall, "ask/call", "present", Some("quiet")),
            (P::Sharing, "ask/share", "present", Some("quiet")),
            (P::Available, "ask/here", "present", None),
            (P::Typing, "ask/typing", "present", None),
        ] {
            state.presence().publish(Reading {
                state: presence,
                since: now(),
                sampled_at: now(),
                unread: vec![],
            });
            let id = declared(&db, &state, key, Urgency::Active);
            state.run_triggers().await.unwrap();
            let shown = db.notification_deliveries(&id).unwrap();
            assert_eq!(shown.len(), 1, "{presence}");
            assert_eq!(shown[0]["surface"], surface, "{presence}");
            assert_eq!(shown[0]["state"], "pending", "{presence}");
            assert_eq!(shown[0]["reason"].as_str(), reason, "{presence}");
        }

        // While another program holds the person's attention, a question from someone
        // else opens quietly; the holder's own question does not.
        state.presence().publish(Reading {
            state: P::Available,
            since: now(),
            sampled_at: now(),
            unread: vec![],
        });
        let holder = crate::attention::Holder {
            pid: None,
            session: Some("task-x".into()),
        };
        state
            .attention()
            .lock()
            .ask(
                &vapor_events::attention::Ask {
                    purpose: Some(vapor_events::attention::Purpose::Window),
                    ..Default::default()
                },
                holder,
                || "att_busy".into(),
                0,
            )
            .unwrap();
        state.attention().lock().step(0, P::Available, &|_| true);
        let other = declared(&db, &state, "ask/other", Urgency::Active);
        let own = declared(&db, &state, "session/task-x/ask/own", Urgency::Active);
        state.run_triggers().await.unwrap();
        let reason = |id: &str| db.notification_deliveries(id).unwrap()[0]["reason"].clone();
        assert_eq!(reason(&other), "quiet");
        assert_eq!(reason(&own), Value::Null);

        // The word stays on this host.
        let read = |rule: Option<HostRule>| {
            let state = state.clone();
            let other = other.clone();
            async move {
                let response = show(State(state), rule.map(Extension), Path(other)).await;
                let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                    .await
                    .unwrap();
                serde_json::from_slice::<Value>(&bytes).unwrap()["deliveries"][0]["reason"].clone()
            }
        };
        assert_eq!(read(Some(HostRule::Socket)).await, "quiet");
        assert_eq!(read(Some(HostRule::Loopback(7845))).await, "quiet");
        assert_eq!(read(Some(HostRule::Remote)).await, Value::Null);
        assert_eq!(read(None).await, Value::Null);
    }

    mod parsers {
        use super::super::{is_id, query_pairs};
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 64,
                rng_seed: proptest::test_runner::RngSeed::Fixed(0x717279),
                ..ProptestConfig::default()
            })]
            // A query string splits into at most 8 pairs, each taken from the text
            // as written; more is refused, never a panic.
            #[test]
            fn a_query_splits_into_its_pairs(raw in "[a-z=&]{0,40}") {
                let parts = raw.split('&').filter(|p| !p.is_empty()).count();
                match query_pairs(Some(&raw)) {
                    Ok(pairs) => {
                        prop_assert!(parts <= 8);
                        prop_assert_eq!(pairs.len(), parts);
                        for (key, value) in pairs {
                            prop_assert!(!key.contains('&') && !value.contains('&'));
                            prop_assert!(raw.contains(key) && raw.contains(value));
                        }
                    }
                    Err(_) => prop_assert!(parts > 8),
                }
            }

            // A key suffix or request id is accepted only as 1 to 64 of letters,
            // digits, and `- _ .`, so no text reaches a key that is not an id.
            #[test]
            fn an_id_is_accepted_only_in_its_charset(text in "\\PC{0,70}") {
                let form = (1..=64).contains(&text.len())
                    && text.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
                prop_assert_eq!(is_id(&text), form);
            }
        }
    }
}
