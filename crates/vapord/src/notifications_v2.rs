// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Notification records on the daemon: records from what sessions report, the
//! `/v2/notifications` routes and who may use each, and the clock that ends snoozes and
//! expires requests.
//!
//! | Route | The person's token | A session's token | A wrapper's token |
//! | --- | --- | --- | --- |
//! | `GET` list, read, wait for an answer | Yes | What its session asked | What its session asked |
//! | `POST /v2/notifications` (open) | Yes | Yes, for its own session | No |
//! | `POST /v2/notifications/decision` | Yes | Yes, for its own session | No |
//! | `answer`, `acknowledge`, `snooze` | Yes | No | No |
//! | `resolve` | Yes | Only `withdrawn`, for what its session asked | No |
//! | `POST /v2/question/below`, and its `act` | No | No | Yes, for its own session |
//! | `POST /v2/session/details` | No | No | Yes, for its own Rex pane |
//!
//! A question and its answer can hold a password. A session needs no token to read its own,
//! because the daemon forgets them when it restarts and 0.7.85 sends none: the program that
//! asks has to run in that session. A program can outlive the terminal or the client that it
//! began in, and then the daemon can't place it there. So `vapor ask` can also read what it
//! asked with the ID of its request. Everybody can read the count.
//!
//! Every write is refused unless it was made on this host: through a listener on
//! another interface, nothing here changes. The person's token counts as the
//! person's only from a program outside every session. Inside one, it opens a request in that
//! session's own name and nothing else, for a session that has no token of its own (for
//! example, after a late first report). A session's programs run as the same user as the
//! person's, so these rules are one layer, not confinement.

mod decision;

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{ConnectInfo, FromRequestParts, Path, RawQuery, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use vapor_events::{Timestamp, Trust};
use vapor_notify::machine::MAX_SNOOZE_MS;
use vapor_notify::{
    AnswerPath, Content, Given, How, Need, Origin, REPORT_GONE, Reason, Refs, Refusal, Request,
    Urgency,
};
use vapor_proto::{AttentionKind, TaskRecord, TaskState};
use vapor_store::VaporStore;
use vapor_store::locks::Mutex as StdMutex;
use vapor_store::notifications::{ListQuery, NotificationRow, Step, StepReceipt, Write, fresh_id};

use crate::connections::{from_session, outside_sessions};
use crate::events_v2::{Guard, HostRule};
use crate::home::needs;
use crate::http::Peer;
use crate::state::DaemonState;
use crate::tokens::Writer;

/// How often the clock looks for records that are due.
const TICK: Duration = Duration::from_secs(15);
/// The most due records one tick handles.
const DUE_BATCH: usize = 256;
/// The largest body an ordinary notification route reads.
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
    seen: StdMutex<HashMap<String, Option<Box<Content>>>>,
    retries: StdMutex<BTreeSet<String>>,
    missed_read: AtomicBool,
    recovering_results: AtomicBool,
    retry_due: tokio::sync::Notify,
    // A long poll and the clock can find the same answer at once.
    ask_delivery: StdMutex<HashMap<String, usize>>,
    pub(crate) menus: needs::Menus,
}

impl NotificationNotes {
    pub(crate) fn recovering_results(&self) -> bool {
        self.recovering_results.load(Ordering::Acquire)
    }

    pub(crate) fn awaiting_recovery(&self, row: &NotificationRow) -> bool {
        self.recovering_results() && row.result_mission().is_some()
    }

    fn ask_readers(&self) -> BTreeSet<String> {
        self.ask_delivery
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// A session that starts again may ask for the same thing.
    fn forget(&self, id: &str) {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        seen.remove(id);
        self.menus.forget(id);
    }

    // Save only IDs. A retry must read the current task under the report lock.
    fn retry_session(&self, id: &str) {
        self.retries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_owned());
        self.retry_due.notify_one();
    }

    pub(crate) fn retry_read(&self) {
        self.missed_read.store(true, Ordering::Relaxed);
        self.retry_due.notify_one();
    }
}

pub(crate) fn session_retries(state: &DaemonState) -> BTreeSet<String> {
    std::mem::take(
        &mut *state
            .notifications()
            .retries
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    )
}

fn retry_failed(state: &DaemonState) {
    for session in session_retries(state) {
        refresh_session(state, &session);
    }
    if state
        .notifications()
        .missed_read
        .swap(false, Ordering::Relaxed)
    {
        crate::home::touch(state);
    }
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

/// [queue.changed] A delayed store write must not turn an old terminal
/// report into a prompt for a different login or a newer request.
pub(crate) fn current_prompt(task: &TaskRecord, content: &Content) -> bool {
    task.account_id.as_ref().map(|a| &a.0) == content.refs.harness.as_ref()
        && task.attention.as_ref().is_some_and(|a| {
            need_of(a.kind) == content.need && body_text(&a.message) == content.body
        })
}

/// The durable record holds a status message. The authenticated wrapper supplies
/// any live choices to the person's screen separately.
fn detected(task: &TaskRecord, need: Need, message: &str) -> Content {
    Content {
        need,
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
                .map(|a| detected(task, need_of(a.kind), &a.message))
                .or_else(|| {
                    state
                        .browser_message(task)
                        .map(|m| detected(task, Need::Handoff, m))
                })
                .map(Box::new)
        })
        .flatten();
    let notes = state.notifications();
    {
        let seen = notes.seen.lock().unwrap_or_else(|e| e.into_inner());
        if !ended && seen.get(&task.id) == Some(&current) {
            return;
        }
    }
    let Ok(db) = state.vapor_store() else {
        notes.retry_session(&task.id);
        return;
    };
    // [queue.changed] The login is part of the committed report. Repeating
    // the same words on a new login must survive an interrupted withdrawal.
    let key = current
        .as_ref()
        .map(|c| vapor_notify::pause_key(&task.id, c.need));
    if let Err(err) = db.sync_session_needs(
        write(state, None, "", Trust::Internal),
        &task.id,
        key.as_deref().zip(current.as_deref().cloned()),
        ended,
    ) {
        notes.retry_session(&task.id);
        eprintln!(
            "vapord: the notification for session {} was not recorded: {err}",
            task.id
        );
        return;
    }
    // Cache only committed records. A dismissal after a failed write must
    // still find the Browser notification that is open in the database.
    if ended {
        notes.forget(&task.id);
    } else {
        let mut seen = notes.seen.lock().unwrap_or_else(|e| e.into_inner());
        seen.insert(task.id.clone(), current);
    }
    wake_readers(state, &db);
}

/// Serialize with wrapper reports. A browser poll or a retry can finish
/// after the person answered a request or the session ended.
pub(crate) fn refresh_session(state: &DaemonState, id: &str) {
    let _reports = state.report_lock();
    if let Some(task) = state.get_task(id)
        && task
            .host_id
            .as_ref()
            .is_none_or(|host| host == state.host_id())
    {
        session_changed(state, &task);
        return;
    }
    // A dismissed session can disappear without another status report.
    // Leave questions the person was asked through other channels alone.
    let notes = state.notifications();
    let seen = notes.seen.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(seen.get(id), Some(Some(c)) if c.need == Need::Handoff) {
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
            notes.retry_session(id);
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

/// Tells log readers that the log grew, and the person's screen that the queue changed.
pub(crate) fn wake_readers(state: &DaemonState, db: &VaporStore) {
    if let Ok(head) = db.event_head() {
        state.event_log().note_head(head);
    }
    crate::home::touch(state);
}

/// Takes a step for the person, from Vapor's own screen.
pub(crate) fn person_step(
    state: &DaemonState,
    db: &VaporStore,
    row: &NotificationRow,
    step: &Step,
) -> Result<Result<Option<StepReceipt>, Refusal>, String> {
    let w = write(state, None, PERSON, Trust::Internal);
    take_step(state, db, w, row, step, Some(vapor_notify::TERMINAL))
}

/// [queue.person-answers] Only the person's Home action can request more evidence.
pub(crate) fn person_request_info(
    state: &DaemonState,
    db: &VaporStore,
    row: &NotificationRow,
    seen: Timestamp,
    text: &str,
) -> Result<Result<(), Refusal>, String> {
    let w = write(state, None, PERSON, Trust::Internal);
    // Hold the task read lock through the write. An exit either prevents
    // the request or withdraws the waiting decision in sync_session_needs.
    let session = row.content.refs.session.as_deref();
    let delivery = session.and_then(|id| {
        state
            .admit_delivery(id, None)
            .filter(|tasks| tasks.by_id(id).is_some_and(|t| t.session_id.is_some()))
    });
    if session.is_some() && delivery.is_none() {
        return Ok(Err(Refusal::Invalid(
            "The asking session can't receive your question. Choose an option or write a reply."
                .into(),
        )));
    }
    let result = db.request_decision_info(w, &row.id, seen, text)?;
    drop(delivery);
    if matches!(result, Ok(true)) {
        wake_readers(state, db);
    }
    Ok(result.map(|_| ()))
}

const CHECKING_RESULT: &str = "Vapor is checking this mission's result. Try again shortly.";

/// Records a step, and passes an answer on to what waits for it.
fn take_step(
    state: &DaemonState,
    db: &VaporStore,
    w: Write<'_>,
    row: &NotificationRow,
    step: &Step,
    surface: Option<&str>,
) -> Result<Result<Option<StepReceipt>, Refusal>, String> {
    if state.notifications().awaiting_recovery(row) {
        return Err(CHECKING_RESULT.into());
    }
    // [queue.changed] Order Archive with incoming reports until the store
    // checks the pause and commits the answer in the same transaction.
    let (reports, fence) = if matches!(step, Step::Answer { .. })
        && row.life.resolution.is_none()
        && row.content.need == Need::Review
        && let Some(id) = row.result_mission()
    {
        let Some(mut listed) = db.list_missions(Some(id), 0)?.pop() else {
            return Ok(Err(Refusal::Stale));
        };
        // Check the worktree before serializing with live client reports.
        let fence = state.mission_memory().refresh_checks(
            state,
            db,
            &mut listed.mission,
            DaemonState::now_secs(),
        );
        let guard = state.report_lock();
        if state.mission_finished(&listed) != Ok(true) {
            return Ok(Err(Refusal::Stale));
        }
        (Some(guard), fence)
    } else {
        (None, None)
    };
    let done = db.notification_step_with_checks(w, &row.id, step, surface, fence.as_ref())?;
    drop(reports);
    wake_readers(state, db);
    if let Ok(Some(receipt)) = &done {
        if row.life.resolution.is_none() {
            note_mailbox_disposition(state, &receipt.response);
        }
        if let Step::Answer { given, .. } = step
            && receipt.applied
        {
            if row.content.origin.signal == "mission_edit"
                && given.action == "allow_once"
                && let Some(id) = row.content.refs.mission.as_ref()
                && let Ok(Some(mission)) = db.mission_record(id)
            {
                let state = state.clone();
                crate::spawn_background(async move {
                    crate::home::missions::name_chat(&state, &mission).await;
                });
            }
            crate::claude_login::answered(state, &row.key, &given.action);
            crate::resets::answered(state, &row.key, &given.action);
            needs::lost::answered(state, &row.key, &given.action);
            crate::home::usage::items::answered(state, &row.key, &given.action);
        }
    }
    Ok(done)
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

pub(crate) fn reset_asks(
    state: &DaemonState,
    db: &VaporStore,
    session: &str,
) -> Result<(), String> {
    let readers = state.notifications().ask_readers();
    db.reset_session_asks(write(state, None, "", Trust::Internal), session, &readers)?;
    wake_readers(state, db);
    Ok(())
}

/// One clock tick at `at`: every record whose expiry or snooze end has come takes its
/// step. Withdraw requests that ended with their session. Return how many changed.
pub(crate) fn tick(state: &DaemonState, at: Timestamp) -> Result<usize, String> {
    retry_failed(state);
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
    changed += withdraw_ended(state, &db)?;
    // Let the waiting command read the answer first, including when it
    // reconnects after an update. A stopped command leaves no reader.
    let through = at.millis().saturating_sub(2_000);
    let pending = db.pending_ask_answers(through)?;
    let requests = db.pending_decision_requests(through)?;
    let waiting = db.asks_waiting_after_reset()?;
    let readers = state.notifications().ask_readers();
    for id in waiting {
        if !readers.contains(&id) {
            let w = write(state, None, "", Trust::Internal);
            if let Ok(Some(_)) = db.notification_step(w, &id, &Step::Resolve(Reason::Withdrawn))? {
                changed += 1;
            }
        }
    }
    for row in pending {
        if !readers.contains(&row.id) {
            state.queue_ask_answer(&row).map_err(|e| e.to_string())?;
        }
    }
    for (id, session) in requests {
        if !readers.contains(&id) {
            state
                .queue_decision_request(&session, &id)
                .map_err(|e| e.to_string())?;
        }
    }
    if changed > 0 {
        wake_readers(state, &db);
    }
    if state.notifications().recovering_results() {
        recover_results(state, &db)?;
    }
    Ok(changed)
}

/// A killed wrapper never reports its exit. Apply the same session-end rules here.
fn withdraw_ended(state: &DaemonState, db: &VaporStore) -> Result<usize, String> {
    let mut changed = 0;
    for session in db.sessions_with_open_notifications()? {
        // A report from a session that starts again waits until this one is done.
        let _reports = state.report_lock();
        let task = state.get_task(&session);
        if task.is_none_or(|t| matches!(t.state, TaskState::Exited | TaskState::Failed)) {
            let w = write(state, None, "", Trust::Internal);
            changed += db.sync_session_needs(w, &session, None, true)?;
            state.notifications().forget(&session);
        }
    }
    Ok(changed)
}

/// Brings every session's records up to date with the session table at start, and
/// applies session-end rules to records whose session the table no longer holds.
pub(crate) fn reconcile_at_start(state: &DaemonState) -> Result<(), String> {
    // [queue.changed] A failed startup write leaves old results unverified.
    // The clock retries while other questions remain available.
    state
        .notifications()
        .recovering_results
        .store(true, Ordering::Release);
    for task in &state.list_tasks() {
        session_changed(state, task);
    }
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    withdraw_ended(state, &db)?;
    recover_results(state, &db)
}

pub(crate) fn pending_after_stop(
    saved: &str,
    history: vapor_store::missions::StopHistory<'_>,
) -> Option<bool> {
    use vapor_store::missions::StopHistory;
    vapor_core::missions::Manager::decode(saved)
        .ok()
        .map(|manager| match history {
            StopHistory::Finished(reports) => {
                manager.has_pending_work()
                    || reports.iter().any(|seq| !manager.read_ahead.contains(seq))
            }
            StopHistory::Failed(decisions) => decisions
                .iter()
                .any(|line| manager.has_pending_assignment(line)),
        })
}

fn recover_results(state: &DaemonState, db: &VaporStore) -> Result<(), String> {
    db.reconcile_mission_results(
        &state.host_id().0,
        DaemonState::now_secs(),
        pending_after_stop,
    )?;
    state
        .notifications()
        .recovering_results
        .store(false, Ordering::Release);
    wake_readers(state, db);
    Ok(())
}

/// Maximum rows cleared per transaction while pruning expired notification text.
const PRUNE_TEXT_BATCH: usize = 200;

/// Clears the text of records resolved more than thirty days ago, in batches, until
/// none is left or shutdown asks it to stop.
pub(crate) fn prune_text(db: &VaporStore, at: u64, stop: &dyn Fn() -> bool) -> Result<u64, String> {
    let before = at.saturating_sub(vapor_store::notifications::TEXT_RETENTION_MS);
    let mut total = 0;
    while !stop() {
        let changed = db.prune_notification_text(before, PRUNE_TEXT_BATCH)?;
        total += changed as u64;
        if changed < PRUNE_TEXT_BATCH || stop() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(total)
}

impl DaemonState {
    /// Starts the notification records: brings them up to date with the session table,
    /// then runs the clock until shutdown.
    pub fn start_notifications(&self) -> tokio::task::JoinHandle<()> {
        if let Err(err) = reconcile_at_start(self) {
            eprintln!("vapord: notification records were not brought up to date: {err}");
        }
        let state = self.clone();
        crate::spawn_background(async move {
            let mut every = tokio::time::interval(TICK);
            loop {
                // Keep the normal clock quiet. Coalesce failures across sessions
                // and feeds, and limit retries during a persistent outage.
                let retry = tokio::select! {
                    _ = every.tick() => false,
                    _ = state.notifications().retry_due.notified() => {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        true
                    }
                };
                if state.event_log().is_closing() {
                    return;
                }
                let at = now();
                let ticked = {
                    let state = state.clone();
                    crate::blocking::run(move || {
                        if retry {
                            retry_failed(&state);
                            Ok(0)
                        } else {
                            tick(&state, at)
                        }
                    })
                    .await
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

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/notifications", get(list).post(open))
        .route("/notifications/{id}", get(show))
        .route("/notifications/{id}/{verb}", get(wait).post(change))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
        // [queue.show-all] Two 2 MiB images encoded in base64, plus the question.
        .route(
            "/notifications/decision",
            post(open)
                .layer::<_, std::convert::Infallible>(Extension(decision::Upload))
                .layer(axum::extract::DefaultBodyLimit::max(6 * 1024 * 1024)),
        )
        .merge(
            Router::new()
                .route("/permission-menu/timed", post(needs::report))
                .route("/question/timed", post(needs::report_question))
                .route("/question/below", post(needs::read_below))
                .route("/session/details", post(crate::home::pane::read))
                .route("/question/below/act", post(needs::act_below))
                .route("/question/ask", post(needs::ask_client))
                .route("/question/opencode", post(needs::opencode_question))
                .layer(axum::extract::DefaultBodyLimit::max(needs::MENU_BODY)),
        )
}

/// A refused request: its status and the body it carries.
struct Refused(StatusCode, Value);

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

impl From<crate::connections::Refused> for Refused {
    fn from(refused: crate::connections::Refused) -> Self {
        let (status, message): (_, String) = refused.into();
        refuse(status, message)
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

/// Who reads.
#[derive(Clone)]
struct Reader {
    guard: Arc<Guard>,
    headers: HeaderMap,
    peer: Option<Peer>,
}

impl FromRequestParts<DaemonState> for Reader {
    type Rejection = axum::extract::rejection::ExtensionRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &DaemonState,
    ) -> Result<Self, Self::Rejection> {
        let Extension(guard) = Extension::from_request_parts(parts, state).await?;
        let peer = parts.extensions.get::<ConnectInfo<Peer>>();
        Ok(Self {
            guard,
            headers: parts.headers.clone(),
            peer: peer.map(|peer| peer.0),
        })
    }
}

impl Reader {
    /// Whether `session` reads what it asked, and not the person. Refuses everybody else.
    fn is_session(&self, state: &DaemonState, session: Option<&str>) -> Result<bool, Refused> {
        if crate::http::local_person_refusal(state, &self.guard, &self.headers, self.peer).is_none()
        {
            return Ok(false);
        }
        match session {
            Some(session) if from_session(state, self.peer, session).is_ok() => Ok(true),
            _ => Err(refuse(
                StatusCode::FORBIDDEN,
                "read a question in the session that asked it, or run `vapor notification` in a \
                 terminal outside every session",
            )),
        }
    }

    /// Whether the reader shows the ID of the request that asked the question `id`. `vapor ask`
    /// makes 32 random digits, so only the command that asked knows them. A shorter ID could be
    /// guessed.
    fn asked(&self, db: &VaporStore, id: &str) -> Result<bool, Refused> {
        let shown = self
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok());
        match shown.and_then(|v| v.strip_prefix("Bearer ")) {
            Some(request) if request.len() >= 32 => {
                db.notification_asked_by(id, request).map_err(unavailable)
            }
            _ => Ok(false),
        }
    }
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
/// `count_only` the count alone. A session names itself, and gets its own records.
async fn list(
    State(state): State<DaemonState>,
    reader: Reader,
    RawQuery(raw): RawQuery,
) -> Response {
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
    on_pool(state, move |state, db| {
        if !count_only {
            reader.is_session(state, query.session.as_deref())?;
            let named = query.session.take();
            query.session = named.map(|named| session_record(state, &named).unwrap_or(named));
        }
        let recovering = state.notifications().recovering_results();
        let (count, rows) = db
            .notification_page((!count_only).then_some(&query), recovering)
            .map_err(unavailable)?;
        if count_only {
            return Ok(json!({ "needs_you": count }));
        }
        let views: Vec<_> = rows.iter().map(NotificationRow::view).collect();
        Ok(json!({ "notifications": views, "needs_you": count }))
    })
    .await
}

fn found(state: &DaemonState, db: &VaporStore, id: &str) -> Result<NotificationRow, Refused> {
    let recovering = state.notifications().recovering_results();
    let row = db
        .notification(id)
        .map_err(unavailable)?
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such notification"))?;
    if recovering && row.life.resolution.is_none() && row.result_mission().is_some() {
        return Err(unavailable(CHECKING_RESULT));
    }
    Ok(row)
}

async fn show(
    State(state): State<DaemonState>,
    method: axum::http::Method,
    reader: Reader,
    Path(id): Path<String>,
) -> Response {
    read_record(state, method, reader, id, None).await
}

// Dropping a cancelled request leaves the answer for its session.
struct AskReader {
    state: DaemonState,
    id: String,
}

impl AskReader {
    fn received(self, requested: bool) {
        // The clock skips this question until the receipt is stored or
        // this reader drops. A failed write leaves delivery pending.
        let result = self
            .state
            .vapor_store()
            .map_err(|e| e.to_string())
            .and_then(|db| {
                if requested {
                    db.finish_decision_request(&self.id)
                } else {
                    db.finish_ask_answer(&self.id)
                }
            });
        if let Err(e) = result {
            eprintln!("vapord: could not record delivery to the asker: {e}");
        }
    }
}

impl Drop for AskReader {
    fn drop(&mut self) {
        let mut readers = self
            .state
            .notifications()
            .ask_delivery
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(n) = readers.get_mut(&self.id) {
            *n -= 1;
            if *n == 0 {
                readers.remove(&self.id);
            }
        }
    }
}

/// `GET /v2/notifications/<id>/answer?wait=<secs>`: the asker's long poll. Answers
/// at once when the record is resolved, else when it resolves or the wait ends. It
/// records receipt only for a long poll from the session that asked.
async fn wait(
    State(state): State<DaemonState>,
    method: axum::http::Method,
    reader: Reader,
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
    read_record(state, method, reader, id, Some(wait)).await
}

/// A direct read and a long poll both give the asking session the answer.
/// A status probe with wait=0, a HEAD, or a read by the person never does.
async fn read_record(
    state: DaemonState,
    method: axum::http::Method,
    reader: Reader,
    id: String,
    wait: Option<u64>,
) -> Response {
    let show = wait.is_none();
    let wait = wait.unwrap_or(0);
    let mut is_session = None;
    let mut waiter = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(wait);
    let mut head = state.event_log().follow();
    let mut closing = state.event_log().closing();
    loop {
        head.mark_unchanged();
        let read = {
            let (state, id, reader) = (state.clone(), id.clone(), reader.clone());
            let get = method == axum::http::Method::GET;
            crate::blocking::run(move || -> Result<_, Refused> {
                let db = state.vapor_store().map_err(unavailable)?;
                let row = found(&state, &db, &id)?;
                let session = row.content.refs.session.as_deref();
                // Asked once, so that a wait goes on whatever becomes of the session.
                let is_session = match is_session {
                    Some(known) => known,
                    None => match reader.is_session(&state, session) {
                        // A command can wait longer than the terminal that it began in. Its
                        // session gets the answer too, because what it prints may go nowhere.
                        Err(_) if reader.asked(&db, &id)? => false,
                        known => known?,
                    },
                };
                let mut value = if show {
                    row.to_json()
                } else {
                    json!({
                        "id": row.id,
                        "state": row.life.state,
                        "resolution": row.life.resolution,
                        "updated": row.life.updated,
                    })
                };
                if row.decision().is_some_and(|d| d.requested)
                    && let Some((version, text)) = db.decision_request(&id).map_err(unavailable)?
                {
                    value["info_requested"] = json!(true);
                    value["requested_from"] = json!(version);
                    value["text"] = json!(text);
                }
                let settled = row.life.resolution.is_some() || value["info_requested"] == true;
                let takes = is_session
                    && get
                    && (wait > 0 || (show && settled))
                    && session.is_some_and(|session| {
                        row.key.starts_with(&format!("session/{session}/ask/"))
                            || row.key == format!("session/{session}/waiting/{id}")
                    });
                Ok((is_session, takes, value))
            })
            .await
            .map_err(unavailable)
            .and_then(|r| r)
        };
        let (known, takes, value) = match read {
            Ok(value) => value,
            Err(refused) => return refused.into_response(),
        };
        is_session = Some(known);
        if takes && waiter.is_none() {
            let mut readers = state
                .notifications()
                .ask_delivery
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *readers.entry(id.clone()).or_default() += 1;
            waiter = Some(AskReader {
                state: state.clone(),
                id: id.clone(),
            });
        }
        let requested = value["info_requested"] == true;
        if show || requested || value["state"] == "resolved" || state.event_log().is_closing() {
            let reply = if let Some(waiter) = waiter {
                crate::inbox::ask_answer_response(value, move || waiter.received(requested))
            } else {
                Json(value).into_response()
            };
            if requested {
                return ([(axum::http::header::CACHE_CONTROL, "no-store")], reply).into_response();
            }
            return reply;
        }
        let change = async {
            tokio::select! {
                changed = head.changed() => changed.is_ok(),
                // The next daemon starts after this one's last request.
                _ = closing.wait_for(|closing| *closing) => true,
            }
        };
        match tokio::time::timeout_at(deadline, change).await {
            Ok(true) => continue,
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
/// through a loopback listener or the daemon's socket, never through a listener on
/// another interface.
fn on_this_host(rule: HostRule) -> Result<(), Refused> {
    match rule {
        HostRule::Loopback(_) | HostRule::Socket => Ok(()),
        HostRule::Remote => Err(refuse(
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
    /// Only `needs_you` is left. The `vapor report` of 0.7.84 names another one.
    kind: Option<String>,
    need: Option<Need>,
    urgency: Option<Urgency>,
    #[serde(default)]
    title: String,
    body: Option<String>,
    detail: Option<String>,
    request: Option<Request>,
    group: Option<String>,
    decision: Option<vapor_notify::record::Decision<vapor_proto::home::Comparison>>,
    /// Under a wrapper that gives its session no token: the session that asks.
    session: Option<String>,
}

/// `POST /v2/notifications`: an agent or the person declares a need. A session token's
/// record names its own session, whatever the body says, and its key sits under that
/// session. A write with the local token that names a session is that session's,
/// recorded as declared with the session as its source, never as the person's. From
/// inside a session, it can name only that one.
async fn open(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    upload: Option<Extension<decision::Upload>>,
    bytes: Bytes,
) -> Response {
    if let Err(refused) = on_this_host(rule) {
        return refused.into_response();
    }
    on_pool(state, move |state, db| {
        let b: OpenBody = body(&bytes, |b: &OpenBody| &b.request_id).map_err(|err| {
            if upload.is_some() {
                bad_request("Give the decision and both PNGs, or omit the comparison.")
            } else {
                err
            }
        })?;
        if b.decision.is_some() != upload.is_some()
            || (upload.is_some() && (b.key.is_none() || b.kind.is_some() || b.need.is_some()
                || b.urgency.is_some() || b.request.is_some() || b.detail.is_some() || b.group.is_some()))
        {
            return Err(bad_request("Give a keyed decision without other notification actions."));
        }
        let named = match &writer {
            Writer::Session { session } => Some(session.as_str()),
            Writer::Person => {
                let peer = peer.map(|p| p.0.0);
                let named = b.session.as_deref();
                let own = named.is_some_and(|session| from_session(state, peer, session).is_ok());
                if !own {
                    outside_sessions(state, peer, "a session asks only in its own name")?;
                }
                named
            }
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
        if b.kind.is_some_and(|kind| kind != "needs_you") {
            // The command ends the sentence itself.
            return Err(bad_request(REPORT_GONE.trim_end_matches('.')));
        }
        let need = b.need.unwrap_or(Need::Question);
        let urgency = match b.urgency {
            // Time-sensitive is a Mission's choice, not an agent's.
            Some(Urgency::TimeSensitive) if session.is_some() => {
                return Err(bad_request("a session cannot mark a notification time_sensitive"));
            }
            Some(urgency) => urgency,
            None if need == Need::Followup => Urgency::Passive,
            None => Urgency::Active,
        };
        let request = b.request.or_else(|| serde_json::from_str(TEXT_REQUEST).ok());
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
        let mut content = Content {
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
        let decision = b.decision.map(|d| decision::prepare(&mut content,d)).transpose()?;
        let id = fresh_id().map_err(unavailable)?;
        let trust = if session.is_some() {
            Trust::Declared
        } else {
            Trust::Internal
        };
        let w = write(state, Some(&b.request_id), &writer_id, trust);
        let named_question = session.as_deref().filter(|_| content.counts());
        let opened = state.admit_question(named_question, || match decision {
            Some(d) => db.open_decision(w, &id, &key, content, d.revision, d.images),
            None => db.open_notification(w, &id, &key, content),
        })
            .map_err(|err| match err {
                crate::state::TaskControlError::Conflict(message) => refuse(StatusCode::CONFLICT, message),
                _ => unavailable("Cannot verify the session's archive state."),
            })?.map_err(unavailable)?;
        // A lost response can replay the exact receipt of an earlier open.
        // Only the new id belongs to this write.
        if upload.is_none() || opened.as_ref().is_ok_and(|r| r["notification"]["id"] == id) {
            wake_readers(state, db);
            if opened.is_ok()
                && let Some(task) = named_question
            {
                state.approval_controls().wake_question(task);
            }
        }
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
pub(crate) async fn change(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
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
        // The person's token alone doesn't show that the person sent this.
        if session.is_none() {
            let why = "only the person does this, from outside a session";
            outside_sessions(state, peer.map(|p| p.0.0), why)?;
        }
        let b: ChangeBody = body(&bytes, |b: &ChangeBody| &b.request_id)?;
        let row = found(state, db, &id)?;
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
                let given = Given {
                    action: b.action.ok_or_else(|| bad_request("an answer names its action"))?,
                    value: b.value,
                    text: b.text,
                };
                let path = row.content.request.as_ref().map(|r| r.answer_path);
                if row.life.resolution.is_none() && path != Some(AnswerPath::Mailbox) {
                    return Err(refuse(
                        StatusCode::CONFLICT,
                        "Vapor has no safe way to deliver an answer to this request; open the session",
                    ));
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
        match take_step(state, db, w, &row, &step, None).map_err(unavailable)? {
            Ok(Some(receipt)) => Ok(receipt.response),
            Ok(None) => Err(refuse(StatusCode::NOT_FOUND, "no such notification")),
            Err(other) => {
                let mut refused = refusal(other);
                if refused.0 == StatusCode::CONFLICT {
                    refused.1["notification"] = found(state, db, &id)?.to_json();
                }
                Err(refused)
            }
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    mod decision;

    use super::*;
    use vapor_core::RoutingPolicy;
    use vapor_proto::{
        AccountId, AdoptSessionRequest, PoolEvent, ProviderKind, SessionId, TaskAttention,
    };
    use vapor_store::notifications::NotificationRow;

    async fn adopted(session: &str) -> (DaemonState, String) {
        adopt(
            DaemonState::new(RoutingPolicy::default(), None, None),
            session,
        )
        .await
    }

    async fn adopt(state: DaemonState, session: &str) -> (DaemonState, String) {
        let task = register_terminal(&state, session, "claude:work").await;
        (state, task.id)
    }

    async fn register_terminal(state: &DaemonState, session: &str, login: &str) -> TaskRecord {
        state
            .adopt_session(AdoptSessionRequest {
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId(session.into()),
                account_id: AccountId(login.into()),
                provider: ProviderKind::Claude,
                cwd: "/w".into(),
                rex_session: None,
                rex_block: None,
                native_session_id: None,
            })
            .await
            .unwrap()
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

    // [queue.first] [sessions.live] Only the person can respond to a reviewed reply.
    #[tokio::test]
    async fn a_reviewed_question_opens_the_session_once_and_clears_on_new_work() {
        use vapor_proto::home::{NeedKind, Reply, TurnEnd};
        let (state, task) = adopted("s1").await;
        let report = || {
            status(
                &state,
                "s1",
                Some((AttentionKind::Question, TurnEnd::Input.label())),
            )
        };
        report();
        let screen = crate::home::read(&state);
        let [item] = screen.needs.as_slice() else {
            panic!("expected one question")
        };
        assert_eq!(item.session.as_ref(), Some(&task));
        assert_eq!(item.kind, NeedKind::Question);
        assert_eq!(item.reply, Reply::Pane);
        report();
        assert_eq!(crate::home::read(&state).needs, screen.needs);
        status(&state, "s1", None);
        assert!(crate::home::read(&state).needs.is_empty());
    }

    // [queue.first] The wrapper sends a change once. Recover even if it then goes quiet.
    #[tokio::test]
    async fn a_terminal_question_survives_failed_open_and_clear_without_a_second_report() {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), Some(dir.path().join("pool.json")), None);
        let (state, _) = adopt(state, "s1").await;
        let db = state.vapor_store().unwrap();
        let raw = vapor_store::sqlite_ffi::open_raw_for_tests(dir.path().join("vapor.db")).unwrap();
        let fail = |operation| {
            raw.execute_batch(&format!(
                "CREATE TRIGGER fail_write BEFORE {operation} ON notifications
                 BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END"
            ))
            .unwrap();
        };
        fail("INSERT");
        status(&state, "s1", Some((AttentionKind::Question, "Which file?")));
        tick(&state, now()).unwrap();
        assert!(db.needs_you().unwrap().is_empty());
        raw.execute_batch("DROP TRIGGER fail_write").unwrap();
        tick(&state, now()).unwrap();
        tick(&state, now()).unwrap();
        assert_eq!(db.needs_you().unwrap().len(), 1);
        assert_eq!(
            db.needs_you().unwrap()[0].content.body.as_deref(),
            Some("Which file?")
        );

        fail("UPDATE");
        status(&state, "s1", None);
        assert_eq!(db.needs_you_count().unwrap(), 1);
        raw.execute_batch("DROP TRIGGER fail_write").unwrap();
        tick(&state, now()).unwrap();
        assert_eq!(db.needs_you_count().unwrap(), 0);
        assert_eq!(rows(&state, true).len(), 1);
    }

    // [queue.changed] Never replay the failed write after a different report won.
    #[tokio::test]
    async fn a_retry_uses_the_live_question_after_a_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), Some(dir.path().join("pool.json")), None);
        let (state, _) = adopt(state, "s1").await;
        let raw = vapor_store::sqlite_ffi::open_raw_for_tests(dir.path().join("vapor.db")).unwrap();
        raw.execute_batch(
            "CREATE TRIGGER fail_write BEFORE INSERT ON notifications
             BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END",
        )
        .unwrap();
        status(&state, "s1", Some((AttentionKind::Question, "Which file?")));
        // Replay QuestionRecoveryStale. Claim before the replacement, commit after it.
        let claimed = session_retries(&state);
        assert_eq!(claimed.len(), 1);
        raw.execute_batch("DROP TRIGGER fail_write").unwrap();
        status(
            &state,
            "s1",
            Some((AttentionKind::Question, "Which folder?")),
        );
        refresh_session(&state, claimed.first().unwrap());
        assert!(session_retries(&state).is_empty());
        assert_eq!(rows(&state, true).len(), 1);
        assert_eq!(needs::read(&state)[0].text, "Which folder?");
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

    // [queue.changed] A failed clear must not hide the next login's identical request.
    #[tokio::test]
    async fn a_retry_distinguishes_the_same_question_from_a_new_login() {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), Some(dir.path().join("pool.json")), None);
        let (state, _) = adopt(state, "s1").await;
        let prompt = Some((AttentionKind::Question, "Which file?"));
        status(&state, "s1", prompt);
        let old = needs::read(&state).remove(0);
        let raw = vapor_store::sqlite_ffi::open_raw_for_tests(dir.path().join("vapor.db")).unwrap();
        raw.execute_batch(
            "CREATE TRIGGER fail_write BEFORE UPDATE ON notifications
             BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END",
        )
        .unwrap();
        register_terminal(&state, "s1", "claude:other").await;
        status(&state, "s1", prompt);
        assert!(needs::read(&state).is_empty());
        raw.execute_batch("DROP TRIGGER fail_write").unwrap();
        tick(&state, now()).unwrap();
        let needs = needs::read(&state);
        assert_eq!(needs.len(), 1);
        assert_ne!(needs[0].id, old.id);
        assert_eq!(needs[0].text, "Which file?");
        assert_eq!(
            rows(&state, false)[0].content.refs.harness.as_deref(),
            Some("claude:other")
        );
    }

    // [queue.changed] A registration can precede the switch report.
    #[tokio::test]
    async fn registration_of_a_terminal_session_retires_only_the_previous_logins_question() {
        let (state, id) = adopted("s1").await;
        status(&state, "s1", Some((AttentionKind::Question, "Which file?")));
        let before = needs::read(&state);
        assert_eq!(before.len(), 1);
        register_terminal(&state, "s1", "claude:work").await;
        assert_eq!(needs::read(&state), before);
        let task = register_terminal(&state, "s1", "claude:other").await;
        assert_eq!(task.id, id);
        assert_eq!(task.state, TaskState::Working);
        assert!(task.attention.is_none());
        assert!(needs::read(&state).is_empty());
        assert!(rows(&state, false).is_empty());
        status(&state, "s1", Some((AttentionKind::Question, "Which file?")));
        assert_ne!(needs::read(&state)[0].id, before[0].id);
    }

    // [queue.changed] A switch leaves a separate question from `vapor ask` open.
    #[tokio::test]
    async fn registration_of_a_worker_retires_only_the_previous_logins_prompt() {
        let (state, id) = adopted("s1").await;
        let mut worker = state.get_task(&id).unwrap();
        worker.origin = vapor_proto::TaskOrigin::Dispatch;
        state.hold_tasks().upsert(worker);
        let register = async |login: &str| {
            let request = vapor_proto::AttachTaskRequest {
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("s1".into()),
                account_id: AccountId(login.into()),
                rex_block: None,
                native_session_id: None,
            };
            state.attach_task(&id, request).await.unwrap().unwrap()
        };
        let ask = post_ask(
            &state,
            json!({"request_id":"a", "title":"Which branch?", "session":"s1"}),
        )
        .await;
        let declared = needs::read(&state);
        status(
            &state,
            "s1",
            Some((AttentionKind::Permission, "Run tests?")),
        );
        let before = needs::read(&state);
        assert_eq!(before.len(), 2);
        register("claude:work").await;
        assert_eq!(needs::read(&state), before);
        let task = register("claude:other").await;
        assert_eq!(task.state, TaskState::Working);
        assert!(task.attention.is_none());
        assert_eq!(needs::read(&state), declared);
        assert_eq!(rows(&state, false), [ask]);
    }

    // [queue.next] A full page of newer questions used to hide the oldest one.
    #[tokio::test]
    async fn the_queue_keeps_every_question_in_order_past_a_thousand() {
        let (state, id) = adopted("s1").await;
        let task = state.get_task(&id).unwrap();
        let db = state.vapor_store().unwrap();
        let question = detected(&task, Need::Question, "Continue?");
        let question_id = |n: usize| format!("ntf_{}_{n:04}", n % 2);
        for n in (0..1002).rev() {
            let id = question_id(n);
            // Two at the same instant, inserted in reverse ID order.
            let w = Write {
                now: Timestamp::from_millis(n as u64 / 2),
                ..write(&state, None, PERSON, Trust::Internal)
            };
            db.open_notification(w, &id, &id, question.clone())
                .unwrap()
                .unwrap();
        }
        for first in 0..=2 {
            if first > 0 {
                let w = write(&state, None, PERSON, Trust::Internal);
                db.notification_step(
                    w,
                    &question_id(first - 1),
                    &Step::Resolve(Reason::Withdrawn),
                )
                .unwrap()
                .unwrap()
                .unwrap();
            }
            let queue = needs::read(&state);
            assert_eq!(queue.len(), 1002 - first);
            assert_eq!(queue.len() as u64, db.needs_you_count().unwrap());
            for (n, need) in queue.iter().enumerate() {
                assert_eq!(need.id, question_id(first + n));
            }
        }
    }

    // The wrapper reports a permission prompt: the record is there when the report
    // call returns, before any later report, and the session's v1 attention is as it
    // always was. The person answers in the terminal: the record resolves as cleared.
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
            need: Need::Question,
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
        end_session(&state, "s1");
        assert!(rows(&state, false).is_empty());
    }

    fn end_session(state: &DaemonState, session: &str) {
        state.emit_event(PoolEvent::SessionEnded {
            session_id: SessionId(session.into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            exit_code: 0,
            transcript_path: None,
            duration_secs: 3,
        });
    }

    // [queue.answer-once]
    #[tokio::test]
    async fn retrying_a_lost_ask_shares_the_question_and_only_an_absent_reader_needs_inbox() {
        use axum::body::{Body, to_bytes};
        use tower::ServiceExt;
        let (state, record) = adopted("s1").await;
        let db = state.vapor_store().unwrap();
        let router = ask_routes(&state);
        let ask = async |req: &str, choices: &[&str]| {
            let mut body = json!({"request_id":req, "title":"Which branch?", "session":"s1"});
            if !choices.is_empty() {
                body["request"] = json!({
                    "answer":{"kind":"choice","options":choices},
                    "actions":[{"id":"choose","label":"Choose"}],
                    "answer_path":"mailbox",
                });
            }
            post_ask(&state, body).await.id
        };
        let answer = |id: &str| {
            let row = db.notification(id).unwrap().unwrap();
            reply_to(&state, &row, Some("Use staging."));
        };
        let poll = async |id: &str| {
            let request = axum::http::Request::get(format!("/notifications/{id}/answer?wait=60"))
                .body(Body::empty())
                .unwrap();
            let reply = router.clone().oneshot(request).await.unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            reply.into_body()
        };
        let readers = |id: &str| {
            state
                .notifications()
                .ask_delivery
                .lock()
                .unwrap()
                .get(id)
                .copied()
                .unwrap_or(0)
        };
        let first = ask("a", &[]).await;
        {
            let pending = poll(&first);
            tokio::pin!(pending);
            while readers(&first) == 0 {
                tokio::select! {
                    _ = &mut pending => panic!("the question is still open"),
                    () = tokio::task::yield_now() => {}
                }
            }
            // The old command loses its connection here.
        }
        assert_eq!(readers(&first), 0);
        reconcile_at_start(&state).unwrap();
        assert_eq!(ask("b", &[]).await, first);
        answer(&first);
        // The read completes but nobody collects the response body.
        drop(poll(&first).await);
        tick(&state, later()).unwrap();
        tick(&state, later()).unwrap();
        let lines = db.inbox(&record).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].text.contains("Which branch?"));
        assert!(lines[0].text.contains("Use staging."));

        // Two processes ask again together. Both must be waiting when the person answers.
        let (left, right) = tokio::join!(ask("c", &[]), ask("d", &[]));
        assert_ne!(first, left);
        assert_eq!(left, right);
        assert_eq!(db.needs_you_count().unwrap(), 1);
        let replies = async { tokio::join!(poll(&left), poll(&right)) };
        tokio::pin!(replies);
        while readers(&left) < 2 {
            tokio::select! {
                _ = &mut replies => panic!("the question is still open"),
                () = tokio::task::yield_now() => {}
            }
        }
        answer(&left);
        tick(&state, later()).unwrap();
        let (one, two) = replies.await;
        for body in [one, two] {
            let bytes = to_bytes(body, 65536).await.unwrap();
            let reply: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(reply["id"], left);
            assert_eq!(reply["resolution"]["text"], "Use staging.");
        }
        while readers(&left) != 0 {
            tokio::task::yield_now().await;
        }
        tick(&state, later()).unwrap();
        assert_eq!(db.inbox(&record).unwrap().len(), 1);

        // The same words can offer different decisions.
        let (one, two) = tokio::join!(
            ask("e", &["main", "staging"]),
            ask("f", &["main", "release"])
        );
        assert_ne!(one, two);
        assert_eq!(db.needs_you_count().unwrap(), 2);
    }

    fn ask_routes(state: &DaemonState) -> Router {
        routes()
            .layer(Extension(Writer::Person))
            .layer(Extension(HostRule::Socket))
            .layer(Extension(Guard::new(state.clone(), HostRule::Socket, None)))
            .with_state(state.clone())
    }

    async fn open_ask(state: &DaemonState, id: &str) -> NotificationRow {
        let mut options: Value = serde_json::from_str(TEXT_REQUEST).unwrap();
        options["expires"] = json!(Timestamp::from_millis(now().millis() + 600_000));
        post_ask(
            state,
            json!({
                "request_id":id, "key":format!("branch-{id}"), "title":"Which branch?",
                "session":"s1", "request":options
            }),
        )
        .await
    }

    async fn post_ask(state: &DaemonState, ask: Value) -> NotificationRow {
        use tower::ServiceExt;
        let request = axum::http::Request::post("/notifications")
            .body(axum::body::Body::from(ask.to_string()))
            .unwrap();
        let reply = ask_routes(state).oneshot(request).await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(reply.into_body(), 65536)
            .await
            .unwrap();
        let opened: Value = serde_json::from_slice(&bytes).unwrap();
        state
            .vapor_store()
            .unwrap()
            .notification(opened["notification"]["id"].as_str().unwrap())
            .unwrap()
            .unwrap()
    }

    fn reply_to(state: &DaemonState, row: &NotificationRow, text: Option<&str>) {
        let given = Given {
            action: if text.is_some() { "reply" } else { "dismiss" }.into(),
            value: None,
            text: text.map(str::to_owned),
        };
        let step = Step::Answer {
            given,
            seen: Some(row.life.updated),
        };
        person_step(state, &state.vapor_store().unwrap(), row, &step)
            .unwrap()
            .unwrap()
            .unwrap();
    }

    async fn read_ask(state: &DaemonState, path: String) -> Value {
        use tower::ServiceExt;
        let request = axum::http::Request::get(path)
            .body(axum::body::Body::empty())
            .unwrap();
        let reply = ask_routes(state).oneshot(request).await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(reply.into_body(), 65536)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn later() -> Timestamp {
        Timestamp::from_millis(now().millis() + 30_000)
    }

    // [queue.answer-once]
    #[tokio::test]
    async fn second_look_a_fresh_conversation_is_not_told_an_answer_to_the_one_before() {
        let (state, record) = adopted("s1").await;
        let db = state.vapor_store().unwrap();
        let row = post_ask(
            &state,
            json!({
                "request_id":"a", "title":"Delete the old branch?", "session":"s1"
            }),
        )
        .await;
        // The clock may already have picked up a different answer when /clear arrives.
        let other = open_ask(&state, "b").await;
        reply_to(&state, &other, Some("Yes."));
        let pending = db.pending_ask_answers(later().millis()).unwrap().remove(0);
        state.reset_session_inbox("s1").unwrap();
        assert_eq!(
            db.notification(&row.id)
                .unwrap()
                .unwrap()
                .life
                .resolution
                .unwrap()
                .reason,
            Reason::Withdrawn
        );
        let given = Given {
            action: "reply".into(),
            value: None,
            text: Some("Yes, delete it.".into()),
        };
        let step = Step::Answer { given, seen: None };
        assert!(person_step(&state, &db, &row, &step).unwrap().is_err());
        assert_eq!(
            state.queue_ask_answer(&pending).unwrap(),
            crate::inbox::Queued::NoSession
        );
        tick(&state, later()).unwrap();
        assert!(db.inbox(&record).unwrap().is_empty());
    }

    // [queue.answer-once]
    #[tokio::test]
    async fn after_reset_only_the_waiting_caller_gets_the_answer() {
        let (state, record) = adopted("s1").await;
        let db = state.vapor_store().unwrap();
        for (id, answer) in [("reply", Some("Yes.")), ("dismiss", None), ("lost", None)] {
            let row = open_ask(&state, id).await;
            {
                let waiting = read_ask(&state, format!("/notifications/{}/answer?wait=60", row.id));
                tokio::pin!(waiting);
                while !state.notifications().ask_readers().contains(&row.id) {
                    tokio::select! {
                        _ = &mut waiting => panic!("still waiting for the person"),
                        () = tokio::task::yield_now() => {}
                    }
                }
                state.reset_session_inbox("s1").unwrap();
                tick(&state, later()).unwrap();
                assert_eq!(db.needs_you_count().unwrap(), 1);
                if id != "lost" {
                    reply_to(&state, &row, answer);
                    assert!(db.pending_ask_answers(later().millis()).unwrap().is_empty());
                    let reply = waiting.await;
                    assert_eq!(reply["resolution"]["text"].as_str(), answer);
                    if answer.is_none() {
                        assert_eq!(reply["resolution"]["action"], "dismiss");
                    }
                }
            }
            tick(&state, later()).unwrap();
            assert_eq!(db.needs_you_count().unwrap(), 0);
            assert!(db.inbox(&record).unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn an_agent_that_waits_for_an_answer_does_not_hold_up_the_stop() {
        let (state, _) = adopted("s1").await;
        let row = open_ask(&state, "a").await;
        let waiting = read_ask(&state, format!("/notifications/{}/answer?wait=60", row.id));
        tokio::pin!(waiting);
        while !state.notifications().ask_readers().contains(&row.id) {
            tokio::select! {
                _ = &mut waiting => panic!("still waiting for the person"),
                () = tokio::task::yield_now() => {}
            }
        }
        state.event_log().close();
        let reply = tokio::time::timeout(Duration::from_secs(10), waiting).await;
        // It asks the next daemon again.
        assert_eq!(reply.expect("the stop ends it")["state"], "open");
    }

    async fn mission_worker() -> (DaemonState, String, String) {
        use vapor_proto::home::Role;
        use vapor_proto::missions::{Author, FACET, facet};
        use vapor_store::missions::NewMission;

        let (state, record) = adopted("s1").await;
        let db = state.vapor_store().unwrap();
        let new = NewMission {
            key: "news".into(),
            title: "News".into(),
            brief: "Write the news.".into(),
            folder: "/work".into(),
            by: Author::Person,
            auto_stop: None,
        };
        let (mission, _) = db.create_mission(&new, 0).unwrap();
        let mut worker = state.get_task(&record).unwrap();
        worker.origin = vapor_proto::TaskOrigin::Dispatch;
        worker
            .facets
            .insert(FACET.into(), facet(&mission.id, Role::Worker));
        db.upsert_task(&worker).unwrap();
        state.reload_tasks();
        (state, record, mission.id)
    }

    // [queue.answer-once]
    #[tokio::test]
    async fn dismissing_a_workers_question_wakes_its_manager_even_after_the_worker_exits() {
        use vapor_proto::missions::{Author, EntryKind};

        for ended in [false, true] {
            let (state, record, mission) = mission_worker().await;
            let db = state.vapor_store().unwrap();
            let row = post_ask(
                &state,
                json!({"request_id":"a", "title":"Which branch?", "session":"s1"}),
            )
            .await;
            assert_eq!(row.content.refs.mission.as_deref(), Some(mission.as_str()));
            if ended {
                end_session(&state, "s1");
            }
            assert_eq!(
                state.get_task(&record).unwrap().state == TaskState::Exited,
                ended
            );
            // Consume any wake from the exit before checking the dismissal.
            let take_wake = || std::pin::pin!(state.mission_wake().notified()).enable();
            let _ = take_wake();
            reply_to(&state, &row, None);
            assert!(take_wake());
            let mut unread = db.managed_mission(&mission).unwrap().unwrap().unread;
            unread.retain(|e| e.kind == EntryKind::Answer);
            assert_eq!(unread.len(), 1);
            assert_eq!(unread[0].author, Author::Person);
            assert_eq!(unread[0].session.as_deref(), Some(record.as_str()));
            assert_eq!(
                unread[0].text,
                "Which branch?\n\nThe person closed this question without an answer."
            );
            assert!(db.pending_ask_answers(later().millis()).unwrap().is_empty());
            tick(&state, later()).unwrap();
            assert!(db.inbox(&record).unwrap().is_empty());
        }
    }

    // [queue.answer-once]
    #[tokio::test]
    async fn a_dismissal_or_a_direct_read_never_starts_an_inbox_turn() {
        let (state, record) = adopted("s1").await;
        state.set_local_token("person".into());
        let db = state.vapor_store().unwrap();
        let dismissed = open_ask(&state, "dismiss").await;
        reply_to(&state, &dismissed, None);
        assert!(db.pending_ask_answers(later().millis()).unwrap().is_empty());
        for (id, queued) in [("early", false), ("late", true)] {
            let row = open_ask(&state, id).await;
            reply_to(&state, &row, Some("Yes."));
            if queued {
                tick(&state, later()).unwrap();
                assert_eq!(db.inbox(&record).unwrap().len(), 1);
            }
            // The person can read it too, and that gives no receipt.
            let path = format!("/notifications/{}", row.id);
            let bearer = "Bearer person".parse().unwrap();
            let outside = show(
                State(state.clone()),
                axum::http::Method::GET,
                Reader {
                    guard: Guard::new(state.clone(), HostRule::Socket, None),
                    headers: HeaderMap::from_iter([(axum::http::header::AUTHORIZATION, bearer)]),
                    peer: None,
                },
                Path(row.id.clone()),
            )
            .await;
            let bytes = axum::body::to_bytes(outside.into_body(), 65536)
                .await
                .unwrap();
            let viewed: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(viewed["resolution"]["text"], "Yes.");
            assert_eq!(
                db.pending_ask_answers(later().millis()).unwrap().is_empty(),
                queued
            );
            assert_eq!(db.inbox(&record).unwrap().is_empty(), !queued);
            let shown = read_ask(&state, path).await;
            assert_eq!(shown["resolution"]["text"], "Yes.");
            while state.notifications().ask_readers().contains(&row.id) {
                tokio::task::yield_now().await;
            }
            tick(&state, later()).unwrap();
            assert!(db.inbox(&record).unwrap().is_empty());
        }
    }

    // [queue.answer-once]
    #[tokio::test]
    async fn a_closed_session_gets_its_answer_on_reopening() {
        let (state, record) = adopted("s1").await;
        let db = state.vapor_store().unwrap();
        let row = open_ask(&state, "closed").await;
        let mut task = state.get_task(&record).unwrap();
        let mut closed = task.clone();
        closed.state = TaskState::Exited;
        state.hold_tasks().upsert(closed);
        tick(&state, later()).unwrap();
        reply_to(&state, &row, Some("Yes."));
        tick(&state, later()).unwrap();
        assert!(db.inbox(&record).unwrap().is_empty());
        assert_eq!(db.pending_ask_answers(later().millis()).unwrap().len(), 1);
        task.session_id = Some(SessionId("s2".into()));
        state.hold_tasks().upsert(task);
        tick(&state, later()).unwrap();
        tick(&state, later()).unwrap();
        let lines = db.inbox(&record).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].wrapper_session, "s2");
        assert!(lines[0].text.contains("Yes."));
    }

    #[tokio::test]
    async fn a_request_from_another_host_answers_nothing() {
        use tower::ServiceExt;
        let (state, _) = adopted("s1").await;
        let db = state.vapor_store().unwrap();
        let id = declared(&db, &state, "ask/q1", Urgency::Active);
        let answer = json!({"request_id": "p1", "action": "reply", "text": "yes"});
        let request = axum::http::Request::post(format!("/notifications/{id}/answer"))
            .header("content-type", "application/json")
            .header("authorization", "Bearer t")
            .body(axum::body::Body::from(answer.to_string()))
            .unwrap();
        let outside = crate::events_v2::routes(state.clone(), HostRule::Remote, Some("t".into()));
        let status = outside.with_state(state.clone()).oneshot(request).await;
        assert_eq!(status.unwrap().status(), StatusCode::FORBIDDEN);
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
        tick(&state, now()).unwrap();
        assert!(
            state.state_path().is_none(),
            "nothing opened a database file"
        );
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
