// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Triggers on the daemon: the evaluator that follows the event log from its cursor
//! and records firings, the actions it runs, and the `/v2/triggers` routes.
//!
//! The evaluator never takes the publish order lock and never runs inside a publish.
//! It reads the log after the broadcast is recorded, on the blocking pool, so the
//! only thing it shares with a publisher is the store's lock, which it holds for
//! one bounded transaction at a time.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::http::Uri;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde_json::{Value, json};
use vapor_events::{Append, Class, Event, EventType, Refs, Subject, Timestamp};
use vapor_store::triggers::{
    EVALUATOR, FiringRow, NewFiring, RecordError, TriggerChange, TriggerCommand, TriggerError,
    TriggerRow,
};
use vapor_store::{EventFilter, VaporStore};
use vapor_triggers::definition::field;
use vapor_triggers::{Action, Armed, Definition, FiringKey, Link, Outcome, chain_triggers, decide};

use crate::state::DaemonState;
use crate::tokens::Writer;

/// How many events the evaluator reads at a time.
const PAGE: usize = 64;
/// The most firings one transaction records, so a catch-up never holds the store
/// long enough to push a publisher past its append limit. One event may need more
/// (one per trigger it matches); it is never split, so its cursor step stays atomic.
const CHUNK: usize = 32;
/// The first wait before retrying a pass that failed, doubled up to [`RETRY_MAX`].
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// The largest definition a command may carry, in bytes of compact JSON.
const MAX_DEFINITION: usize = 16 * 1024;
/// The largest body a trigger route reads.
const MAX_BODY: usize = 64 * 1024;
/// The most firings `GET /v2/triggers/<id>/firings` returns.
const MAX_FIRINGS: usize = 500;

/// A test hook that sees the store and the host, run once.
#[cfg(test)]
pub(crate) type StoreHook = fn(&VaporStore, &str);
/// A test hook that sees how many firings a chunk held; `true` ends the pass.
#[cfg(test)]
pub(crate) type AfterRecord = fn(usize) -> bool;

/// The evaluator's memory: triggers parsed at one generation of the stored ones,
/// and the lock that lets one pass run at a time.
#[derive(Debug, Default)]
pub(crate) struct TriggerNotes {
    armed: StdMutex<Option<(u64, Arc<Vec<Armed>>)>>,
    pass: StdMutex<()>,
    /// Events retention removed before the evaluator read them, since the daemon
    /// started. They were never evaluated.
    skipped: AtomicU64,
    /// The commands of `run` actions this process runs.
    pub(crate) runs: crate::trigger_runs::RunNotes,
    /// The first wait before retrying a failed pass; zero means [`RETRY_FIRST`].
    #[cfg(test)]
    pub(crate) retry: StdMutex<Duration>,
    /// Tests run this after a pass records a chunk of firings, with how many, and
    /// before their actions run; `true` ends the pass there.
    #[cfg(test)]
    pub(crate) after_record: StdMutex<Option<AfterRecord>>,
    /// Tests run this once, after a pass or a manual fire decides and before it records.
    #[cfg(test)]
    pub(crate) before_record: StdMutex<Option<StoreHook>>,
    /// Tests run this once, after a firing's actions are built and before they are written.
    #[cfg(test)]
    pub(crate) before_finish: StdMutex<Option<StoreHook>>,
    /// Tests set this to fail the next pass before it reads anything.
    #[cfg(test)]
    pub(crate) fail_next: std::sync::atomic::AtomicBool,
}

impl TriggerNotes {
    fn first_retry(&self) -> Duration {
        #[cfg(test)]
        {
            let set = *self.retry.lock().unwrap_or_else(|e| e.into_inner());
            if !set.is_zero() {
                return set;
            }
        }
        RETRY_FIRST
    }

    /// Runs a test hook that takes the store, once.
    #[cfg(test)]
    fn hook(slot: &StdMutex<Option<StoreHook>>, db: &VaporStore, host: &str) {
        let hook = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(hook) = hook {
            hook(db, host);
        }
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

fn arm(row: &TriggerRow) -> Result<Armed, String> {
    Ok(Armed {
        id: row.id.clone(),
        definition: Definition::parse(&row.definition)
            .map_err(|e| format!("stored trigger {}: {e}", row.name))?,
        enabled: row.enabled,
        since: row.since,
        revision: row.revision,
    })
}

/// The triggers parsed at the store's current generation, parsing them again only
/// when a write changed them. A stored definition this build cannot read is skipped
/// and logged, never guessed at.
pub(crate) fn armed(
    state: &DaemonState,
    db: &vapor_store::VaporStore,
) -> Result<(u64, Arc<Vec<Armed>>), String> {
    let notes = state.triggers();
    let generation = db.trigger_generation()?;
    if let Some((cached, list)) = notes
        .armed
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        && *cached == generation
    {
        return Ok((generation, Arc::clone(list)));
    }
    let (generation, rows) = db.triggers()?;
    let list: Vec<Armed> = rows
        .iter()
        .filter_map(|row| arm(row).map_err(|e| eprintln!("vapord: {e}")).ok())
        .collect();
    let list = Arc::new(list);
    *notes.armed.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, Arc::clone(&list)));
    Ok((generation, list))
}

fn link_of(db: &vapor_store::VaporStore, seq: u64) -> Option<Link> {
    let (event_type, subject, cause) = db.event_link(seq).ok().flatten()?;
    Some(Link {
        event_type,
        subject: Subject::parse(&subject).ok()?,
        cause,
    })
}

fn new_firing(trigger: &Armed, key: FiringKey, source: String, event: Option<&Event>) -> NewFiring {
    let at = event.map_or_else(now, |e| e.time);
    NewFiring {
        id: key.firing_id(&trigger.id),
        trigger: trigger.id.clone(),
        trigger_name: trigger.definition.name.clone(),
        revision: trigger.revision,
        key: key.to_string(),
        source,
        suppressed: None,
        count: 1,
        first_event: event.map(|e| e.seq),
        last_event: event.map(|e| e.seq),
        first: at,
        last: at,
        trust: event.map_or(vapor_events::Trust::Internal, |e| e.trust),
        depth: event.map_or(0, |e| e.depth),
        refs: event.map_or_else(Refs::default, |e| e.refs.clone()),
        root: None,
        merge: false,
        hourly: trigger
            .definition
            .starts()
            .then_some(crate::trigger_runs::MAX_STARTS_PER_HOUR),
    }
}

/// One chunk of decisions: the firings it records and the position the cursor
/// moves to with them.
struct Chunk {
    firings: Vec<NewFiring>,
    through: u64,
}

/// Decides every event of a page against every trigger and cuts the firings into
/// chunks. The overlap policy reads each trigger's firings that are unfinished in
/// the store (`unfinished`, by trigger position) and, for a trigger that runs a
/// command, the firings this page decided before the event: those stay unfinished
/// while their command waits or runs, as they would in the store had a pass ended
/// between the two events. An `emit` or `notify` firing finishes in the pass that
/// records it, before a later pass decides anything, so it is never counted. Either
/// way the outcome does not depend on how the log was split into pages or passes.
fn evaluate(
    db: &vapor_store::VaporStore,
    triggers: &[Armed],
    unfinished: &[usize],
    events: &[Event],
    next: u64,
) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    let mut firings: Vec<NewFiring> = Vec::new();
    let mut open = unfinished.to_vec();
    for event in events {
        let (chain, root) = chain_triggers(event, |seq| link_of(db, seq));
        let starter = starts_on(triggers, event)
            .then(|| started_by(db, event))
            .flatten();
        for (index, trigger) in triggers.iter().enumerate() {
            if own_session(trigger, starter.as_deref()) {
                continue;
            }
            let (source, suppressed, merge) = match decide(trigger, event, &chain, open[index]) {
                Outcome::NoMatch(_) => continue,
                // The event joins the firing left starting and raises its count,
                // in the transaction that moves the cursor.
                Outcome::Merge { source } => (source, None, true),
                Outcome::Fire { source } => {
                    if trigger.definition.runs() {
                        open[index] += 1;
                    }
                    (source, None, false)
                }
                Outcome::Suppress { source, reason } => {
                    (source, Some(reason.as_str().to_owned()), false)
                }
            };
            let mut firing = new_firing(trigger, FiringKey::Event(event.seq), source, Some(event));
            firing.suppressed = suppressed;
            firing.merge = merge;
            firing.root = Some(root);
            firings.push(firing);
        }
        if firings.len() >= CHUNK {
            chunks.push(Chunk {
                firings: std::mem::take(&mut firings),
                through: event.seq,
            });
        }
    }
    chunks.push(Chunk {
        firings,
        through: next,
    });
    chunks
}

/// The trigger whose `start` wrote the session record `event` is about, read from
/// the record's stored `vapor.trigger` facet, whether or not the record was
/// removed. `None` for an event about anything else, or when the store cannot say.
///
/// An event about a wrapper's session that the session table could not map to its
/// record, as after the record was removed, is matched to the record that session
/// attached to by its stored wrapper session id.
fn started_by(db: &vapor_store::VaporStore, event: &Event) -> Option<String> {
    let id = event.subject.id();
    let facet = match event.subject.kind() {
        "session" if id.starts_with(crate::trigger_runs::SESSION_PREFIX) => {
            db.task_facet_any(id, crate::tasks::TRIGGER_FACET)
        }
        "wrapper-session" => db.started_facet_by_session(id, crate::tasks::TRIGGER_FACET),
        _ => return None,
    }
    .ok()??;
    facet["trigger"].as_str().map(str::to_owned)
}

/// Whether an enabled trigger that starts sessions listens for `event`'s type, so
/// a pass reads a session's record for the self guard only when it can matter.
fn starts_on(triggers: &[Armed], event: &Event) -> bool {
    triggers.iter().any(|t| {
        t.enabled
            && t.definition.starts()
            && t.definition
                .on
                .iter()
                .any(|s| s.types.covers(event.event_type.as_str()))
    })
}

/// Whether `trigger` starts sessions and `starter` says it started the session an
/// event is about. Such a trigger never fires on its own session's events, whatever
/// their trust or cause: a cause the log lost (a busy store, a removed record, or
/// retention) would otherwise let it start a session for each of them.
// spec[impl trigger.loop.self]
fn own_session(trigger: &Armed, starter: Option<&str>) -> bool {
    trigger.definition.starts() && starter == Some(trigger.id.as_str())
}

/// The event the action at `index` of a firing records. Its id is the firing id with
/// the action's index, so it is recorded at most once; its source names the trigger,
/// and its cause is the firing's event, which is how the loop guard finds the
/// trigger in its chain. A `user.<name>` event carries the data as written.
pub(crate) fn action_append(
    host: &str,
    firing: &FiringRow,
    index: usize,
    event_type: &str,
    data: Value,
) -> Result<Append, String> {
    let at = now();
    let fired_depth = if firing.first_event.is_some() {
        firing.depth + 1
    } else {
        0
    };
    let append = Append {
        id: Some(format!("{}/{index}", firing.id)),
        source: format!("trigger/{}", firing.trigger),
        event_type: EventType::parse(event_type)?,
        class: Class::Fact,
        time: at,
        received: at,
        host: host.to_owned(),
        subject: Subject::new("trigger", &firing.trigger)?,
        refs: Refs::default(),
        cause: firing.recorded,
        depth: fired_depth + 1,
        trust: firing.trust,
        data,
    };
    append.check()?;
    Ok(append)
}

/// The events an action list of `emit` and `notify` records for one firing, and the
/// result it reports. A list with a `run` action runs on its own task instead (see
/// `trigger_runs`), so its commands never run on the pass.
// spec[impl trigger.action.chain]
fn effects(
    host: &str,
    firing: &FiringRow,
    definition: &Definition,
) -> Result<(Vec<Append>, Value), String> {
    let mut appends = Vec::new();
    let mut results = Vec::new();
    for (index, action) in definition.actions.iter().enumerate() {
        match action {
            Action::Emit { event_type, data } => {
                appends.push(action_append(
                    host,
                    firing,
                    index,
                    event_type,
                    data.clone().unwrap_or_else(|| json!({})),
                )?);
                results.push(json!({ "emit": event_type }));
            }
            Action::Notify { title } => {
                results.push(json!({ "notify": title, "recorded": true }));
            }
            // Written by `finish` before the firing ends; this holds its place.
            Action::Deliver { surfaces } => results.push(json!({ "deliver": surfaces })),
            Action::Run { .. } | Action::Start { .. } => {
                return Err("a command or a session start runs only on its own task".into());
            }
        }
    }
    Ok((appends, Value::Array(results)))
}

/// Runs the actions of a firing that is still `starting`, and returns it finished.
/// A firing whose trigger changed after it was recorded fails with that reason
/// rather than running actions the person replaced.
pub(crate) fn finish(
    state: &DaemonState,
    db: &vapor_store::VaporStore,
    firing: &FiringRow,
) -> Result<Option<FiringRow>, String> {
    let Some(trigger) = db.trigger(&firing.trigger)? else {
        return Ok(None);
    };
    // A start whose session's record is written settles from that record, never
    // as though nothing ran.
    let why = if trigger.revision == firing.revision {
        "the trigger's actions could not run"
    } else {
        "the trigger changed while its session started"
    };
    if crate::trigger_runs::settle_pending_start(state, db, firing, &trigger.name, why)? {
        return db.firing(&firing.id);
    }
    // A reason that will not change on a retry fails the firing, so one bad firing
    // never stops the evaluator: a definition this build cannot read (a later build
    // may have written it), or an action whose event the log would refuse.
    let (appends, result, failed) = if trigger.revision != firing.revision {
        (
            Vec::new(),
            json!([]),
            Some("the trigger changed before its actions ran".to_owned()),
        )
    } else {
        match Definition::parse(&trigger.definition).and_then(|definition| {
            let (appends, mut result) = effects(&state.host_id().0, firing, &definition)?;
            // Deliveries are keyed by record, surface, and round, so a finish that a
            // crash interrupts writes them again as nothing.
            for (index, action) in definition.actions.iter().enumerate() {
                if let Action::Deliver { surfaces } = action {
                    result[index] = crate::notifications_v2::deliver(state, db, firing, surfaces)?;
                }
            }
            Ok((appends, result))
        }) {
            Ok((appends, result)) => (appends, result, None),
            Err(err) => (
                Vec::new(),
                json!([]),
                Some(format!("the actions could not run: {err}")),
            ),
        }
    };
    #[cfg(test)]
    TriggerNotes::hook(&state.triggers().before_finish, db, &state.host_id().0);
    let finished = db.finish_firing(&firing.id, &appends, failed.as_deref(), &result, now())?;
    Ok(finished.map(|(row, last)| {
        if let Some(seq) = last {
            state.event_log().note_head(seq);
        }
        row
    }))
}

/// Whether a firing's trigger runs a command, so its actions run on the command's
/// own task rather than on the pass.
fn runs_command(triggers: &[Armed], trigger: &str) -> bool {
    triggers
        .iter()
        .any(|t| t.id == trigger && t.definition.runs())
}

/// Finishes every firing left `starting` whose trigger runs no command: by a crash
/// between recording a firing and running its actions, or by a pass that recorded
/// and has not finished yet. A firing of a trigger this build cannot read is
/// finished here too, as failed.
fn finish_starting(state: &DaemonState, db: &vapor_store::VaporStore) -> Result<usize, String> {
    let (_, triggers) = armed(state, db)?;
    let mut done = 0;
    for firing in db.starting_firings()? {
        if firing.state != "starting" || runs_command(&triggers, &firing.trigger) {
            continue;
        }
        if finish(state, db, &firing)?.is_some() {
            done += 1;
        }
    }
    Ok(done)
}

/// How many firings of each trigger, by position, are unfinished in the store, and
/// how many sessions each started that still run, beyond those of its unfinished
/// firings. A trigger's session counts as its target, busy until the session ends.
pub(crate) fn unfinished(
    db: &VaporStore,
    triggers: &[Armed],
    sessions: &std::collections::HashMap<String, Vec<String>>,
) -> Result<Vec<usize>, String> {
    let starting = db.starting_firings()?;
    Ok(triggers
        .iter()
        .map(|t| {
            let open: Vec<&str> = starting
                .iter()
                .filter(|f| f.trigger == t.id)
                .map(|f| f.id.as_str())
                .collect();
            let live = sessions.get(&t.id).map_or(0, |s| {
                s.iter().filter(|f| !open.contains(&f.as_str())).count()
            });
            open.len() + live
        })
        .collect())
}

/// One evaluator pass, on the calling thread: finish what a crash left starting,
/// then read the log from the cursor to its end, recording firings and running
/// their actions. Returns how many firings it recorded.
// spec[impl trigger.fire.once]
pub(crate) fn pass(state: &DaemonState) -> Result<usize, String> {
    let notes = state.triggers();
    let _one = notes.pass.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(test)]
    if notes.fail_next.swap(false, Ordering::SeqCst) {
        return Err("a test failed this pass".into());
    }
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    let host = state.host_id().0.clone();
    finish_starting(state, &db)?;
    let mut recorded = 0;
    let mut first = true;
    loop {
        let cursor = db.event_cursor(EVALUATOR, now())?;
        let page = db.events_after(&host, cursor, PAGE, &EventFilter::default())?;
        if let Some(gap) = page.gap {
            let missed = gap.to.saturating_sub(gap.from) + 1;
            notes.skipped.fetch_add(missed, Ordering::Relaxed);
            eprintln!(
                "vapord: retention removed events {} to {} before the trigger evaluator read them; they were not evaluated",
                gap.from, gap.to
            );
        }
        if page.events.is_empty() && page.next <= cursor {
            return Ok(recorded);
        }
        let mut from = cursor;
        'decide: loop {
            let (generation, triggers) = armed(state, &db)?;
            let open = unfinished(&db, &triggers, &state.trigger_sessions())?;
            // After a refused chunk, decide again only what is not recorded yet.
            let rest: Vec<Event> = page
                .events
                .iter()
                .filter(|e| e.seq > from)
                .cloned()
                .collect();
            let chunks = evaluate(&db, &triggers, &open, &rest, page.next);
            #[cfg(test)]
            TriggerNotes::hook(&notes.before_record, &db, &host);
            for chunk in chunks {
                if !first {
                    // Shutdown does not wait for a long catch-up: it stops between
                    // chunks, and the next start goes on from the cursor.
                    if state.event_log().is_closing() {
                        return Ok(recorded);
                    }
                    // The store's lock is not fair: leave a gap a waiting append can use.
                    std::thread::sleep(Duration::from_millis(1));
                }
                first = false;
                match db.record_firings(
                    &host,
                    Some(generation),
                    Some((from, chunk.through)),
                    &chunk.firings,
                    now(),
                ) {
                    Ok((rows, last)) => {
                        from = chunk.through;
                        recorded += rows.len();
                        if let Some(seq) = last {
                            state.event_log().note_head(seq);
                        }
                        #[cfg(test)]
                        if notes
                            .after_record
                            .lock()
                            .unwrap()
                            .is_some_and(|stop| stop(chunk.firings.len()))
                        {
                            return Ok(recorded);
                        }
                        for row in rows.iter().filter(|row| {
                            row.state == "starting" && !runs_command(&triggers, &row.trigger)
                        }) {
                            finish(state, &db, row)?;
                        }
                    }
                    // Triggers changed after they were read: decide the rest again.
                    Err(RecordError::Stale) => continue 'decide,
                    Err(RecordError::CursorMoved) => break 'decide,
                    Err(RecordError::Store(err)) => return Err(err),
                }
            }
            break;
        }
    }
}

impl DaemonState {
    /// Runs the trigger evaluator once to the end of the log, on the blocking pool,
    /// and returns how many firings it recorded. The background evaluator calls it
    /// whenever the log grows; tests call it to evaluate without waiting.
    #[doc(hidden)]
    pub async fn run_triggers(&self) -> Result<usize, String> {
        let state = self.clone();
        let recorded = crate::blocking::run(move || pass(&state))
            .await
            .map_err(|e| e.to_string())?;
        // Commands start off the pass, whether or not it recorded anything: one a
        // firing by hand recorded, or one that waited for another to end.
        self.start_runs().await;
        recorded
    }

    /// Starts the evaluator: a pass at start, which also finishes firings a crash
    /// left starting, and one each time the log grows, until shutdown.
    pub fn spawn_trigger_evaluator(&self) -> tokio::task::JoinHandle<()> {
        let state = self.clone();
        crate::spawn_background(async move {
            let mut head = state.event_log().follow();
            let mut retry = None;
            loop {
                head.mark_unchanged();
                match state.run_triggers().await {
                    Ok(_) => retry = None,
                    Err(err) => {
                        eprintln!("vapord: the trigger evaluator stopped a pass: {err}");
                        let first = state.triggers().first_retry();
                        retry =
                            Some(retry.map_or(first, |wait: Duration| (wait * 2).min(RETRY_MAX)));
                    }
                }
                // A failed pass runs again after its wait, or sooner if the log grows
                // or a session a trigger started stops running.
                let freed = &state.triggers().runs.freed;
                let next = async {
                    tokio::select! {
                        changed = head.changed() => changed,
                        () = freed.notified() => Ok(()),
                    }
                };
                let changed = match retry {
                    Some(wait) => tokio::time::timeout(wait, next).await.unwrap_or(Ok(())),
                    None => next.await,
                };
                if changed.is_err() {
                    return;
                }
            }
        })
    }
}

/// A refused request: its status and the message the body carries.
pub(crate) struct Refusal(StatusCode, String);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

#[cold]
#[inline(never)]
fn error(status: StatusCode, message: impl Into<String>) -> Refusal {
    Refusal(status, message.into())
}

#[cold]
#[inline(never)]
fn store_error(err: String) -> Refusal {
    error(StatusCode::SERVICE_UNAVAILABLE, err)
}

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/triggers", get(read))
        .route("/triggers/{*rest}", get(read).post(write))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
}

/// One request to a trigger route, as the store work that answers it needs it.
struct Request {
    path: String,
    query: Option<String>,
    body: Option<Bytes>,
    writer: Option<Writer>,
}

async fn read(State(state): State<DaemonState>, uri: Uri) -> Response {
    let path = uri.path().to_owned();
    let query = uri.query().map(str::to_owned);
    answer(
        state,
        Request {
            path,
            query,
            body: None,
            writer: None,
        },
    )
    .await
}

/// A write carries the writer the page guard found. Only the person writes, fires,
/// or tests a trigger in this version: a wrapper token is for its session's reports,
/// and a session token's owner rules for agents are not built yet, so both are
/// refused here with the reason rather than acting as the person.
// spec[impl trigger.write.token]
async fn write(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    uri: Uri,
    body: Bytes,
) -> Response {
    if writer != Writer::Person {
        return error(
            StatusCode::FORBIDDEN,
            format!(
                "{} cannot write, fire, or test triggers in this version of Vapor; the person does, with the local token",
                writer.kind()
            ),
        )
        .into_response();
    }
    let path = uri.path().to_owned();
    answer(
        state,
        Request {
            path,
            query: None,
            body: Some(body),
            writer: Some(writer),
        },
    )
    .await
}

/// Answers on the blocking pool: the store's lock can be held for a while by a
/// write waiting on another process, and that must not hold an async worker.
async fn answer(state: DaemonState, request: Request) -> Response {
    let done = crate::blocking::run(move || {
        let db = state
            .vapor_store()
            .map_err(|e| store_error(e.to_string()))?;
        dispatch(&state, &db, request)
    })
    .await
    .map_err(|e| store_error(e.to_string()))
    .and_then(|answer| answer);
    match done {
        Ok(value) => Json(value).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

fn to_value<T: serde::Serialize>(row: &T) -> Result<Value, Refusal> {
    serde_json::to_value(row).map_err(|e| store_error(e.to_string()))
}

fn dispatch(state: &DaemonState, db: &VaporStore, request: Request) -> Result<Value, Refusal> {
    let rest = request.path.strip_prefix("/triggers").unwrap_or_default();
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    match (request.body, request.writer, parts.as_slice()) {
        (None, _, []) => {
            let rows = db.triggers().map_err(store_error)?.1;
            let triggers = rows
                .iter()
                .map(|row| shown(state, row))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!({
                "triggers": triggers,
                "skipped_events": state.triggers().skipped.load(Ordering::Relaxed),
            }))
        }
        (None, _, [id]) => shown(state, &trigger_row(db, id)?),
        (None, _, [id, "firings"]) => {
            let limit = firings_limit(request.query.as_deref())?;
            let row = trigger_row(db, id)?;
            Ok(json!({ "firings": db.firings(&row.id, limit).map_err(store_error)? }))
        }
        (Some(body), Some(writer), ["commands"]) => command(state, db, &writer, &body),
        (Some(body), Some(writer), [id, "fire"]) => fire(state, db, &writer, id, &body),
        (Some(body), Some(_), [id, "test"]) => test(state, db, id, &body),
        (None, _, _) | (Some(_), _, _) => Err(error(StatusCode::NOT_FOUND, "no such route")),
    }
}

/// A trigger as the routes show it. One that runs a command says so at the top
/// level, with each command's arguments and the folder it runs in; one that starts
/// a session lists each start's folder, provider, and prompt length in `starts`
/// (the prompt itself is in the definition beside it).
fn shown(state: &DaemonState, row: &TriggerRow) -> Result<Value, Refusal> {
    let mut value = to_value(row)?;
    let Ok(definition) = Definition::parse(&row.definition) else {
        return Ok(value);
    };
    if !definition.commands().is_empty() {
        value["runs"] = json!(definition.commands());
        if let Some(folder) = state.trigger_folder(&row.name) {
            value["folder"] = json!(folder);
        }
    }
    let starts: Vec<Value> = definition
        .actions
        .iter()
        .filter_map(|a| match a {
            Action::Start {
                prompt,
                project,
                provider,
            } => Some(json!({
                "project": project,
                "provider": provider.as_deref().unwrap_or("routing"),
                "prompt_chars": prompt.chars().count(),
            })),
            _ => None,
        })
        .collect();
    if !starts.is_empty() {
        value["starts"] = json!(starts);
    }
    Ok(value)
}

fn trigger_row(db: &VaporStore, id: &str) -> Result<TriggerRow, Refusal> {
    db.trigger(id)
        .map_err(store_error)?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such trigger"))
}

fn body_object(body: &Bytes) -> Result<serde_json::Map<String, Value>, Refusal> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(error(StatusCode::BAD_REQUEST, "send a JSON object")),
    }
}

fn request_id(map: &serde_json::Map<String, Value>) -> Result<String, Refusal> {
    field(map, "request_id")
        .and_then(Value::as_str)
        .filter(|id| FiringKey::manual(id).is_ok())
        .map(str::to_owned)
        .ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                "request_id is 1 to 128 visible characters with no spaces",
            )
        })
}

/// Reads a command body into a store command, taking the owner from the writer.
// spec[impl trigger.owner.from-token]
fn parse_command(
    state: &DaemonState,
    writer: &Writer,
    body: &Bytes,
) -> Result<(TriggerCommand, Vec<String>), Refusal> {
    let map = body_object(body)?;
    let bad = |message: String| error(StatusCode::BAD_REQUEST, message);
    if field(&map, "owner").is_some() {
        return Err(bad(
            "owner comes from the token that sends the command; leave it out".into(),
        ));
    }
    // Each command takes only the keys that mean something to it; a key it would
    // ignore is refused, so a mistaken request never looks accepted.
    let command = field(&map, "command").and_then(Value::as_str).unwrap_or("");
    let allowed: &[&str] = match command {
        "create" => &["request_id", "command", "definition", "enabled"],
        "update" => &[
            "request_id",
            "command",
            "trigger",
            "expected_revision",
            "definition",
        ],
        "enable" | "disable" | "remove" => {
            &["request_id", "command", "trigger", "expected_revision"]
        }
        _ => {
            return Err(bad(
                "command is create, update, enable, disable, or remove".into()
            ));
        }
    };
    if let Some(extra) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(bad(format!("{command} does not take {extra:?}")));
    }
    let request_id = request_id(&map)?;
    let target = field(&map, "trigger")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let expected_revision = match field(&map, "expected_revision") {
        None => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| bad("expected_revision is a whole number".into()))?,
        ),
    };
    let mut warnings = Vec::new();
    // The definition is stored as sent, once it parses; the evaluator parses it
    // again when it loads, so a former type name resolves the same way each time.
    let mut definition = || -> Result<(String, Value), Refusal> {
        let value =
            field(&map, "definition").ok_or_else(|| bad("send the trigger's definition".into()))?;
        if value.to_string().len() > MAX_DEFINITION {
            return Err(bad(format!(
                "a definition is at most {MAX_DEFINITION} bytes of JSON"
            )));
        }
        let parsed = Definition::parse(value).map_err(bad)?;
        // A command runs with the sandbox's permissions, and a started session with
        // the person's, each time the trigger fires, so only the person writes one,
        // whatever later versions let other writers do.
        if parsed.acts_as_person() && *writer != Writer::Person {
            return Err(error(
                StatusCode::FORBIDDEN,
                format!(
                    "{} cannot write a trigger that runs a command or starts a session; only the person can",
                    writer.kind()
                ),
            ));
        }
        // A registered type this daemon does not record yet never fires; say so.
        for source in &parsed.on {
            if let vapor_triggers::Types::Exact(names) = &source.types {
                for name in names {
                    if vapor_events::lookup(name).is_some() && !state.records_event_type(name) {
                        warnings.push(format!(
                            "{name} is registered but this daemon does not record it yet, so the trigger will not fire on it"
                        ));
                    }
                }
            }
        }
        let name = parsed.name;
        Ok((name, value.clone()))
    };
    let change = match command {
        "create" => {
            let (name, spec) = definition()?;
            let enabled = match field(&map, "enabled") {
                None => true,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(bad("enabled is true or false".into())),
            };
            TriggerChange::Create {
                name,
                spec,
                enabled,
            }
        }
        "update" => {
            let (name, spec) = definition()?;
            TriggerChange::Update { name, spec }
        }
        "enable" => TriggerChange::Enable,
        "disable" => TriggerChange::Disable,
        _ => TriggerChange::Remove,
    };
    let is_create = matches!(change, TriggerChange::Create { .. });
    if is_create == target.is_some() {
        return Err(bad(if is_create {
            "create takes no trigger; the definition names it".into()
        } else {
            "name the trigger to change with \"trigger\"".into()
        }));
    }
    let owner = match writer {
        Writer::Person => vapor_store::triggers::PERSON.to_owned(),
        Writer::Wrapper { session } => format!("wrapper/{session}"),
        Writer::Session { session } => format!("session/{session}"),
    };
    let cmd = TriggerCommand {
        request_id,
        owner,
        target,
        expected_revision,
        change,
        body: String::from_utf8_lossy(body).into_owned(),
    };
    Ok((cmd, warnings))
}

// spec[impl trigger.write.token]
// The writer was admitted with the local token the daemon issues at each start,
// or with the operator's `--auth-token` value when the daemon runs with one. The
// operator chose that token rather than Vapor issuing it; the pull request lists
// this as an open point against the statement.
pub(crate) fn command(
    state: &DaemonState,
    db: &VaporStore,
    writer: &Writer,
    body: &Bytes,
) -> Result<Value, Refusal> {
    let (cmd, warnings) = parse_command(state, writer, body)?;
    // Built-in triggers keep their names and definitions: a person enables or
    // disables one, and copies it under another name to change it.
    let built_in = |name: &str| name.starts_with(vapor_notify::BUILT_IN_PREFIX);
    match &cmd.change {
        TriggerChange::Create { name, .. } | TriggerChange::Update { name, .. }
            if built_in(name) =>
        {
            return Err(error(
                StatusCode::FORBIDDEN,
                "names that start with core. belong to built-in triggers; choose another name",
            ));
        }
        TriggerChange::Update { .. } | TriggerChange::Remove => {
            let target = cmd.target.as_deref().unwrap_or("");
            // A trigger of another owner that holds a `core.` name, written by a
            // daemon that allowed the name, can still be removed, so the built-in
            // trigger it blocks is written at the next start.
            let removing = matches!(cmd.change, TriggerChange::Remove);
            if let Ok(Some(row)) = db.trigger(target)
                && (row.owner == vapor_store::triggers::CORE || (built_in(&row.name) && !removing))
            {
                return Err(error(
                    StatusCode::FORBIDDEN,
                    "a built-in trigger is enabled or disabled, never edited or removed; copy it under another name to change it",
                ));
            }
        }
        _ => {}
    }
    // Enabling a trigger that runs a command or starts a session lets it act as
    // the person, so only the person does it, as only the person writes or fires
    // one. Disable and remove stop it and follow the ordinary owner rule.
    if matches!(cmd.change, TriggerChange::Enable) && *writer != Writer::Person {
        let row = trigger_row(db, cmd.target.as_deref().unwrap_or(""))?;
        if arm(&row).is_ok_and(|t| t.definition.acts_as_person()) {
            return Err(error(
                StatusCode::FORBIDDEN,
                format!(
                    "{} cannot enable a trigger that runs a command or starts a session; only the person can",
                    writer.kind()
                ),
            ));
        }
    }
    let written = db
        .trigger_command(&state.host_id().0, &cmd, now())
        .map_err(|err| match err {
            TriggerError::NotFound(m) => error(StatusCode::NOT_FOUND, m),
            TriggerError::Conflict(m) => error(StatusCode::CONFLICT, m),
            TriggerError::Forbidden(m) => error(StatusCode::FORBIDDEN, m),
            TriggerError::Store(m) => store_error(m),
        })?;
    if let Some(seq) = written.head {
        state.event_log().note_head(seq);
    }
    let mut response = written.response;
    if !warnings.is_empty() {
        response["warnings"] = json!(warnings);
    }
    Ok(response)
}

// spec[impl trigger.manual.fire]
fn fire(
    state: &DaemonState,
    db: &VaporStore,
    writer: &Writer,
    id: &str,
    body: &Bytes,
) -> Result<Value, Refusal> {
    let key = FiringKey::Manual(request_id(&body_object(body)?)?);
    let row = trigger_row(db, id)?;
    let acts = arm(&row).is_ok_and(|t| t.definition.acts_as_person());
    if acts && *writer != Writer::Person {
        return Err(error(
            StatusCode::FORBIDDEN,
            format!(
                "{} cannot fire a trigger that runs a command or starts a session; only the person can",
                writer.kind()
            ),
        ));
    }
    let runs = arm(&row).is_ok_and(|t| t.definition.runs());
    let firing_id = key.firing_id(&row.id);
    // A request id already used answers with its firing, whatever changed since,
    // and finishes it if its first attempt stopped before the actions ran.
    let replayed = match db.firing(&firing_id).map_err(store_error)? {
        Some(firing) => Some(firing),
        None if !row.enabled => {
            return Err(error(
                StatusCode::CONFLICT,
                "the trigger is disabled; enable it to fire it",
            ));
        }
        None => None,
    };
    // A firing by hand is recorded and finished under the evaluator's pass lock, so
    // no pass decides an event while it is starting.
    let notes = state.triggers();
    let _one = notes.pass.lock().unwrap_or_else(|e| e.into_inner());
    if replayed.is_none() {
        let trigger = arm(&row).map_err(store_error)?;
        let firing = new_firing(&trigger, key, "manual".into(), None);
        #[cfg(test)]
        TriggerNotes::hook(&state.triggers().before_record, db, &state.host_id().0);
        let (_, last) = db
            .record_firings(
                &state.host_id().0,
                None,
                None,
                std::slice::from_ref(&firing),
                now(),
            )
            .map_err(|e| store_error(format!("{e:?}")))?;
        if let Some(seq) = last {
            state.event_log().note_head(seq);
        }
    }
    // Nothing is recorded for a trigger removed since it was read.
    let firing = db
        .firing(&firing_id)
        .map_err(store_error)?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such trigger"))?;
    // A command runs on its own task once the evaluator wakes for the firing's
    // event: the answer says `starting`, and the firing's state shows the rest.
    if firing.state == "starting" && !runs {
        finish(state, db, &firing).map_err(store_error)?;
    }
    let firing = db
        .firing(&firing_id)
        .map_err(store_error)?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such trigger"))?;
    to_value(&firing)
}

/// What a recorded event would do to a trigger, with nothing recorded or run. The
/// trigger is tested as if enabled and created before the event.
// spec[impl trigger.manual.test]
fn test(state: &DaemonState, db: &VaporStore, id: &str, body: &Bytes) -> Result<Value, Refusal> {
    let seq = body_object(body)?
        .get("event")
        .and_then(Value::as_u64)
        .filter(|seq| *seq > 0)
        .ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                "event is the position of a recorded event",
            )
        })?;
    let row = trigger_row(db, id)?;
    let page = db
        .events_after(&state.host_id().0, seq - 1, 1, &EventFilter::default())
        .map_err(store_error)?;
    let event = page
        .events
        .into_iter()
        .find(|e| e.seq == seq)
        .ok_or_else(|| {
            error(
                StatusCode::NOT_FOUND,
                "the log holds no event at that position",
            )
        })?;
    let mut trigger = arm(&row).map_err(store_error)?;
    trigger.enabled = true;
    trigger.since = 0;
    let (chain, _) = chain_triggers(&event, |s| link_of(db, s));
    let decided = if own_session(&trigger, started_by(db, &event).as_deref()) {
        Outcome::NoMatch(vapor_triggers::Miss::OwnAction)
    } else {
        decide(&trigger, &event, &chain, 0)
    };
    let (outcome, source, reason) = match decided {
        Outcome::NoMatch(miss) => ("no_match", None, Some(miss.as_str())),
        Outcome::Fire { source } => ("fire", Some(source), None),
        Outcome::Merge { source } => ("merge", Some(source), None),
        Outcome::Suppress { source, reason } => ("suppress", Some(source), Some(reason.as_str())),
    };
    let mut out = json!({
        "outcome": outcome,
        "trigger": row.id,
        "event": seq,
        "enabled": row.enabled,
    });
    if let Some(source) = source {
        out["source"] = json!(source);
    }
    if let Some(reason) = reason {
        out["reason"] = json!(reason);
    }
    Ok(out)
}

fn firings_limit(query: Option<&str>) -> Result<usize, Refusal> {
    let mut limit = 50;
    for pair in query
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
    {
        match pair.split_once('=') {
            Some(("limit", n)) => match n.parse::<usize>() {
                Ok(n) if (1..=MAX_FIRINGS).contains(&n) => limit = n,
                _ => {
                    return Err(error(
                        StatusCode::BAD_REQUEST,
                        format!("limit is 1 to {MAX_FIRINGS}"),
                    ));
                }
            },
            _ => {
                return Err(error(
                    StatusCode::BAD_REQUEST,
                    "the only query parameter is limit",
                ));
            }
        }
    }
    Ok(limit)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use vapor_core::RoutingPolicy;
    use vapor_store::triggers::TriggerChange;

    pub(crate) fn file_state(dir: &std::path::Path) -> DaemonState {
        DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
            .unwrap()
    }

    pub(crate) fn temp_dir(label: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("vapord-trigger-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn create(state: &DaemonState, name: &str) {
        create_with(
            state,
            json!({"name": name, "on": [{"event": "session.ended"}], "do": [{"emit": "finished"}]}),
        );
    }

    pub(crate) fn create_with(state: &DaemonState, spec: Value) -> String {
        let definition = Definition::parse(&spec).unwrap();
        let name = definition.name.clone();
        let cmd = TriggerCommand {
            request_id: format!("create-{name}"),
            owner: vapor_store::triggers::PERSON.into(),
            target: None,
            expected_revision: None,
            change: TriggerChange::Create {
                name: name.clone(),
                spec,
                enabled: true,
            },
            body: name.clone(),
        };
        let written = state
            .vapor_store()
            .unwrap()
            .trigger_command(&state.host_id().0, &cmd, now())
            .unwrap();
        written.response["id"].as_str().unwrap().to_owned()
    }

    pub(crate) fn ended(state: &DaemonState) {
        let fixtures: Value =
            serde_json::from_str(include_str!("../../vapor-proto/fixtures/v1.json")).unwrap();
        state.emit_event(
            serde_json::from_value(fixtures["pool_events"]["session_ended"].clone()).unwrap(),
        );
    }

    pub(crate) fn count(state: &DaemonState, event_type: &str) -> usize {
        let filter = EventFilter {
            event_type: Some(event_type.into()),
            subject: None,
        };
        state
            .vapor_store()
            .unwrap()
            .events_after("", 0, 500, &filter)
            .unwrap()
            .events
            .len()
    }

    // The daemon stops after a firing is recorded and before its action runs. The
    // next start finishes it from the stored firing: one emitted event, not zero,
    // and starting again after that adds none.
    // spec[ref trigger.fire.effect-once]
    #[tokio::test]
    async fn a_crash_between_a_firing_and_its_action_yields_one_effect() {
        let dir = temp_dir("crash");
        let first = file_state(&dir);
        create(&first, "on-end");
        first.run_triggers().await.unwrap();
        ended(&first);
        *first.triggers().after_record.lock().unwrap() = Some(|_| true);
        assert_eq!(first.run_triggers().await.unwrap(), 1);
        assert_eq!(count(&first, "trigger.fired"), 1);
        assert_eq!(
            count(&first, "user.finished"),
            0,
            "the crash came before the action"
        );
        drop(first);

        let second = file_state(&dir);
        assert_eq!(
            second.run_triggers().await.unwrap(),
            0,
            "the cursor moved with the firing"
        );
        assert_eq!(count(&second, "trigger.fired"), 1);
        assert_eq!(count(&second, "user.finished"), 1);
        let db = second.vapor_store().unwrap();
        assert!(db.starting_firings().unwrap().is_empty());
        drop(second);

        let third = file_state(&dir);
        third.run_triggers().await.unwrap();
        assert_eq!(count(&third, "trigger.fired"), 1);
        assert_eq!(count(&third, "user.finished"), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    // The evaluator reads the log after a publish records it and never takes the
    // publish order lock: a pass completes while another thread holds that lock.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pass_runs_while_the_publish_order_lock_is_held() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        create(&state, "on-end");
        state.run_triggers().await.unwrap();
        ended(&state);
        let (locked_tx, locked) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let holder = {
            let state = state.clone();
            std::thread::spawn(move || {
                let _order = state.event_log().order.lock().unwrap();
                locked_tx.send(()).unwrap();
                let _ = released.recv();
            })
        };
        locked.recv().unwrap();
        let pass =
            tokio::time::timeout(std::time::Duration::from_secs(10), state.run_triggers()).await;
        release.send(()).unwrap();
        holder.join().unwrap();
        assert_eq!(
            pass.expect("the pass waited on the publish order lock")
                .unwrap(),
            1
        );
    }

    // One fire of a reentrant, parallel trigger with three emits would multiply
    // without end; the per-root bound stops it however the passes split it.
    // spec[verify trigger.loop.depth]
    #[tokio::test]
    async fn one_root_event_causes_a_bounded_number_of_firings() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let id = create_with(
            &state,
            json!({"name": "fan", "on": [{"event": "user.fan"}], "reentrant": true,
                   "overlap": "parallel", "parallel": 64,
                   "do": [{"emit": "fan"}, {"emit": "fan"}, {"emit": "fan"}]}),
        );
        state.run_triggers().await.unwrap();
        let db = state.vapor_store().unwrap();
        assert!(
            fire(
                &state,
                &db,
                &Writer::Person,
                &id,
                &Bytes::from_static(br#"{"request_id": "go"}"#)
            )
            .is_ok()
        );
        let mut passes = 0;
        while state.run_triggers().await.unwrap() > 0 {
            passes += 1;
            assert!(passes < 64, "the evaluator did not go quiet");
        }
        let bound = vapor_store::triggers::MAX_ROOT_FIRINGS;
        let head = db.event_head().unwrap();
        assert!(head <= (bound + 2) * 4 + 4, "the log grew to {head}");
        let firings = db.firings(&id, 500).unwrap();
        assert!(
            firings.len() as u64 <= bound + 2,
            "{} firings",
            firings.len()
        );
        assert!(firings.iter().any(|f| {
            f.reason
                .as_deref()
                .is_some_and(|r| r.contains("already caused"))
        }));
    }

    // A later build stored a definition this one cannot read, while one of its
    // firings was starting. The firing fails with the reason, and the evaluator
    // carries on: the healthy trigger keeps firing.
    #[tokio::test]
    async fn a_definition_this_build_cannot_read_fails_its_firing_and_the_rest_run() {
        let dir = temp_dir("unreadable");
        let first = file_state(&dir);
        create(&first, "healthy");
        let broken = create_with(
            &first,
            json!({"name": "broken", "on": [{"event": "session.ended"}], "do": [{"notify": "x"}]}),
        );
        first.run_triggers().await.unwrap();
        ended(&first);
        *first.triggers().after_record.lock().unwrap() = Some(|_| true);
        assert_eq!(first.run_triggers().await.unwrap(), 2);
        drop(first);
        vapor_store::sqlite_ffi::open_raw_for_tests(dir.join("vapor.db"))
            .unwrap()
            .execute(
                r#"UPDATE trigger_records SET spec = json_set(spec, '$.do', json('[{"run": "x"}]')) WHERE id = ?1"#,
                [&broken],
            )
            .unwrap();

        let second = file_state(&dir);
        second.run_triggers().await.unwrap();
        let db = second.vapor_store().unwrap();
        let failed = &db.firings(&broken, 10).unwrap()[0];
        assert_eq!(failed.state, "failed");
        assert!(failed.reason.as_deref().unwrap().contains("could not run"));
        assert_eq!(count(&second, "user.finished"), 1);
        ended(&second);
        assert_eq!(
            second.run_triggers().await.unwrap(),
            1,
            "only the healthy one"
        );
        assert_eq!(count(&second, "user.finished"), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Writes one command for the trigger named `target`, as the person.
    fn change_trigger(
        db: &VaporStore,
        host: &str,
        request: &str,
        target: &str,
        change: TriggerChange,
    ) {
        let cmd = TriggerCommand {
            request_id: request.into(),
            owner: vapor_store::triggers::PERSON.into(),
            target: Some(target.into()),
            expected_revision: None,
            change,
            body: request.into(),
        };
        db.trigger_command(host, &cmd, now()).unwrap();
    }

    /// Writes a trigger command as `writer` would through the route.
    pub(crate) fn command_as(
        state: &DaemonState,
        writer: &Writer,
        body: &Bytes,
    ) -> Result<Value, (StatusCode, String)> {
        let db = state.vapor_store().unwrap();
        command(state, &db, writer, body).map_err(|Refusal(status, m)| (status, m))
    }

    /// Fires a trigger by hand as `writer` would through the route.
    pub(crate) fn fire_as(
        state: &DaemonState,
        writer: &Writer,
        id: &str,
        body: &Bytes,
    ) -> Result<Value, (StatusCode, String)> {
        let db = state.vapor_store().unwrap();
        fire(state, &db, writer, id, body).map_err(|Refusal(status, m)| (status, m))
    }

    pub(crate) fn shown_of(state: &DaemonState, trigger: &str) -> Value {
        let row = state
            .vapor_store()
            .unwrap()
            .trigger(trigger)
            .unwrap()
            .unwrap();
        shown(state, &row).unwrap_or_else(|_| panic!("{trigger} cannot be shown"))
    }

    // Only a trigger that starts a session carries the hourly bound to the store.
    #[test]
    fn a_start_triggers_firing_carries_the_hourly_bound() {
        let armed = |action: Value| Armed {
            id: "t".into(),
            definition: Definition::parse(
                &json!({"name": "t", "on": [{"event": "session.ended"}], "do": [action]}),
            )
            .unwrap(),
            enabled: true,
            since: 0,
            revision: 1,
        };
        let start = armed(json!({"start": {"prompt": "x", "project": "/w"}}));
        let emit = armed(json!({"emit": "x.y"}));
        let key = || FiringKey::Manual("k".into());
        assert_eq!(
            new_firing(&start, key(), "manual".into(), None).hourly,
            Some(crate::trigger_runs::MAX_STARTS_PER_HOUR)
        );
        assert_eq!(new_firing(&emit, key(), "manual".into(), None).hourly, None);
    }

    /// A trigger's firings, newest first. No test ever reaches a session start
    /// without a fake Rex client: a firing that says it did fails the test.
    pub(crate) fn firings_of(state: &DaemonState, trigger: &str) -> Vec<FiringRow> {
        let db = state.vapor_store().unwrap();
        let row = db.trigger(trigger).unwrap().unwrap();
        let firings = db.firings(&row.id, 500).unwrap();
        assert!(
            firings
                .iter()
                .all(|f| f.reason.as_deref() != Some(crate::trigger_runs::NO_FAKE_LAUNCH)),
            "a test reached a session start without a fake Rex client"
        );
        firings
    }

    // The same events give the same firings whether one pass decides them or one
    // pass each: with emit and notify nothing is unfinished when an event is
    // decided, so even `skip` fires on every event.
    // spec[verify trigger.overlap.policy]
    #[tokio::test]
    async fn firings_do_not_depend_on_how_passes_split_the_log() {
        let spec = json!({"name": "once", "on": [{"event": "session.ended"}], "overlap": "skip", "do": [{"notify": "x"}]});
        let together = DaemonState::new(RoutingPolicy::default(), None, None);
        let apart = DaemonState::new(RoutingPolicy::default(), None, None);
        for state in [&together, &apart] {
            create_with(state, spec.clone());
            state.run_triggers().await.unwrap();
        }
        ended(&together);
        ended(&together);
        together.run_triggers().await.unwrap();
        for _ in 0..2 {
            ended(&apart);
            apart.run_triggers().await.unwrap();
        }
        let states = |state: &DaemonState| {
            firings_of(state, "once")
                .iter()
                .map(|f| f.state.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(states(&together), vec!["done", "done"]);
        assert_eq!(states(&together), states(&apart));
    }

    static LARGEST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    // A catch-up records at most CHUNK firings per transaction, so a publisher
    // waiting on the store's lock is never held up for a whole backlog.
    #[tokio::test]
    async fn a_catch_up_records_in_small_transactions() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        create(&state, "on-end");
        state.run_triggers().await.unwrap();
        for _ in 0..(CHUNK * 2 + 1) {
            ended(&state);
        }
        *state.triggers().after_record.lock().unwrap() = Some(|n| {
            LARGEST.fetch_max(n, Ordering::SeqCst);
            false
        });
        assert_eq!(state.run_triggers().await.unwrap(), CHUNK * 2 + 1);
        let largest = LARGEST.load(Ordering::SeqCst);
        assert!(
            largest > 0 && largest <= 32,
            "{largest} firings in one transaction"
        );
    }

    // A disable that commits after a firing's actions are built and before they
    // are written leaves them unwritten, and the firing fails with the reason.
    #[tokio::test]
    async fn a_change_between_building_and_writing_actions_stops_them() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        create(&state, "on-end");
        state.run_triggers().await.unwrap();
        ended(&state);
        *state.triggers().before_finish.lock().unwrap() = Some(|db, host| {
            change_trigger(db, host, "off", "on-end", TriggerChange::Disable);
        });
        assert_eq!(state.run_triggers().await.unwrap(), 1);
        assert_eq!(count(&state, "user.finished"), 0);
        let firing = &firings_of(&state, "on-end")[0];
        assert_eq!(firing.state, "failed");
        assert!(firing.reason.as_deref().unwrap().contains("changed"));
    }

    // A trigger disabled after the pass read the triggers and before it records:
    // the generation check refuses the chunk, and deciding again fires nothing.
    #[tokio::test]
    async fn a_trigger_changed_mid_pass_is_decided_again() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        create(&state, "on-end");
        state.run_triggers().await.unwrap();
        ended(&state);
        *state.triggers().before_record.lock().unwrap() = Some(|db, host| {
            change_trigger(db, host, "off", "on-end", TriggerChange::Disable);
        });
        assert_eq!(state.run_triggers().await.unwrap(), 0);
        assert!(firings_of(&state, "on-end").is_empty());
    }

    // Another writer moved the cursor past the events this pass decided: its
    // chunk is refused and nothing is recorded twice or out of order.
    #[tokio::test]
    async fn a_cursor_moved_by_another_writer_refuses_the_chunk() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        create(&state, "on-end");
        state.run_triggers().await.unwrap();
        ended(&state);
        *state.triggers().before_record.lock().unwrap() = Some(|db, host| {
            let cursor = db.event_cursor(EVALUATOR, now()).unwrap();
            let head = db.event_head().unwrap();
            db.record_firings(host, None, Some((cursor, head)), &[], now())
                .unwrap();
        });
        assert_eq!(state.run_triggers().await.unwrap(), 0);
        assert!(firings_of(&state, "on-end").is_empty());
    }

    // The emitted event's id is derived from its firing, so appending it again,
    // as a retry after a crash would, records nothing.
    #[tokio::test]
    async fn an_emitted_event_keeps_its_derived_id() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        create(&state, "on-end");
        state.run_triggers().await.unwrap();
        ended(&state);
        state.run_triggers().await.unwrap();
        let firing = &firings_of(&state, "on-end")[0];
        let db = state.vapor_store().unwrap();
        let filter = EventFilter {
            event_type: Some("user.finished".into()),
            subject: None,
        };
        let emitted = db.events_after("", 0, 10, &filter).unwrap().events;
        assert_eq!(emitted[0].id, format!("{}/0", firing.id));
        assert_eq!(emitted[0].source, format!("trigger/{}", firing.trigger));
        let mut again = Append::built_in(
            vapor_events::Draft {
                event_type: "user.finished",
                subject: emitted[0].subject.clone(),
                refs: Refs::default(),
                time: None,
                data: json!({}),
            },
            &state.host_id().0,
            vapor_events::Origin::INTERNAL,
            now(),
        )
        .unwrap();
        again.id = Some(emitted[0].id.clone());
        again.source = emitted[0].source.clone();
        assert_eq!(db.append_events(&[again], None).unwrap(), vec![None]);
        assert_eq!(count(&state, "user.finished"), 1);
    }

    // The spawned evaluator: a pass that fails is retried on its timer, and a
    // recorded event wakes it. It waits on the log's head, never on a sleep.
    #[tokio::test]
    async fn the_evaluator_retries_a_failed_pass_and_wakes_on_new_events() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        create(&state, "on-end");
        state.run_triggers().await.unwrap();
        *state.triggers().retry.lock().unwrap() = Duration::from_millis(5);
        state.triggers().fail_next.store(true, Ordering::SeqCst);
        ended(&state);
        let evaluator = state.spawn_trigger_evaluator();
        let wait_for = |n: usize| {
            let state = state.clone();
            // Subscribed before the count is read, so no change is missed.
            let mut head = state.event_log().follow();
            async move {
                while count(&state, "user.finished") < n {
                    head.changed().await.unwrap();
                }
            }
        };
        // The first pass fails; the retry fires on the ending recorded before it.
        tokio::time::timeout(Duration::from_secs(10), wait_for(1))
            .await
            .expect("the failed pass was not retried");
        ended(&state);
        tokio::time::timeout(Duration::from_secs(10), wait_for(2))
            .await
            .expect("a new event did not wake the evaluator");
        evaluator.abort();
    }

    // spec[verify trigger.manual.fire]
    #[tokio::test]
    async fn a_manual_fire_replays_finishes_and_names_a_removed_trigger() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let id = create_with(
            &state,
            json!({"name": "hand", "on": [{"event": "session.ended"}], "do": [{"emit": "by-hand"}]}),
        );
        let db = state.vapor_store().unwrap();
        let body = |request: &'static str| Bytes::from(format!(r#"{{"request_id": "{request}"}}"#));
        let first = fire(&state, &db, &Writer::Person, &id, &body("a"))
            .ok()
            .unwrap();
        // A replay after the trigger is disabled answers with the same firing.
        change_trigger(
            &db,
            &state.host_id().0,
            "off",
            "hand",
            TriggerChange::Disable,
        );
        let again = fire(&state, &db, &Writer::Person, &id, &body("a"))
            .ok()
            .unwrap();
        assert_eq!(again["id"], first["id"]);
        assert!(matches!(
            fire(&state, &db, &Writer::Person, &id, &body("b")),
            Err(Refusal(StatusCode::CONFLICT, _))
        ));
        change_trigger(&db, &state.host_id().0, "on", "hand", TriggerChange::Enable);
        // A replay of a firing left starting finishes it.
        let trigger = arm(&db.trigger(&id).unwrap().unwrap()).unwrap();
        let stuck = new_firing(
            &trigger,
            FiringKey::manual("c").unwrap(),
            "manual".into(),
            None,
        );
        db.record_firings(&state.host_id().0, None, None, &[stuck], now())
            .unwrap();
        let finished = fire(&state, &db, &Writer::Person, &id, &body("c"))
            .ok()
            .unwrap();
        assert_eq!(finished["state"], "done");
        assert_eq!(count(&state, "user.by-hand"), 2);
        // Removed between the read and the write: 404, not a store error.
        *state.triggers().before_record.lock().unwrap() = Some(|db, host| {
            change_trigger(db, host, "rm", "hand", TriggerChange::Remove);
        });
        assert!(matches!(
            fire(&state, &db, &Writer::Person, &id, &body("d")),
            Err(Refusal(StatusCode::NOT_FOUND, _))
        ));
    }

    // Retention removes a firing once the evaluator has passed its event, and the
    // next pass, which starts after that event, records nothing more. A pass never
    // decides an event behind its cursor again, so this does not show what keeps a
    // firing the cursor has not passed: the store's
    // `retention_keeps_every_firing_whose_key_could_be_recorded_again` does.
    #[tokio::test]
    async fn retention_after_a_pass_removes_its_firings_and_the_next_pass_adds_none() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        create(&state, "on-end");
        state.run_triggers().await.unwrap();
        ended(&state);
        assert_eq!(state.run_triggers().await.unwrap(), 1);
        let db = state.vapor_store().unwrap();
        let everything = vapor_store::triggers::TriggerRetention {
            max_age_ms: 0,
            kept_per_trigger: 0,
            min_age_ms: 0,
        };
        let later = now().millis() + 1;
        assert!(
            db.prune_triggers_until(everything, later, &|| false)
                .unwrap()
                >= 1
        );
        assert!(firings_of(&state, "on-end").is_empty());
        assert_eq!(state.run_triggers().await.unwrap(), 0);
        assert_eq!(count(&state, "user.finished"), 1);
    }

    // Retention removed events before the evaluator read them: they are not
    // evaluated, and the count of them is served with the triggers.
    #[tokio::test]
    async fn events_pruned_before_evaluation_are_counted_as_skipped() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        create(&state, "on-end");
        state.run_triggers().await.unwrap();
        ended(&state);
        ended(&state);
        let db = state.vapor_store().unwrap();
        let keep_one = vapor_events::Retention {
            max_age_ms: u64::MAX,
            max_rows: 1,
        };
        assert!(db.prune_events(keep_one, now().millis()).unwrap() > 0);
        state.run_triggers().await.unwrap();
        let request = Request {
            path: "/triggers".into(),
            query: None,
            body: None,
            writer: None,
        };
        let listed = dispatch(&state, &db, request).ok().unwrap();
        assert!(listed["skipped_events"].as_u64().unwrap() > 0, "{listed}");
    }

    // An event decided while a firing of a coalescing trigger is starting joins
    // that firing and raises its count, in the transaction that moves the cursor:
    // a matched event never leaves no record.
    #[tokio::test]
    async fn an_event_decided_while_a_firing_is_starting_raises_its_count() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let id = create_with(
            &state,
            json!({"name": "c", "on": [{"event": "session.ended"}], "do": [{"notify": "x"}]}),
        );
        state.run_triggers().await.unwrap();
        let db = state.vapor_store().unwrap();
        let host = state.host_id().0.clone();
        let (generation, triggers) = armed(&state, &db).unwrap();
        // A firing by hand, recorded and not finished yet.
        let manual = new_firing(
            &triggers[0],
            FiringKey::Manual("m".into()),
            "manual".into(),
            None,
        );
        db.record_firings(&host, None, None, &[manual], now())
            .unwrap();
        ended(&state);
        let cursor = db.event_cursor(EVALUATOR, now()).unwrap();
        let page = db
            .events_after(&host, cursor, PAGE, &EventFilter::default())
            .unwrap();
        let open = unfinished(&db, &triggers, &Default::default()).unwrap();
        assert_eq!(open, vec![1]);
        for chunk in evaluate(&db, &triggers, &open, &page.events, page.next) {
            db.record_firings(
                &host,
                Some(generation),
                Some((cursor, chunk.through)),
                &chunk.firings,
                now(),
            )
            .ok()
            .unwrap();
        }
        let firings = db.firings(&id, 10).unwrap();
        assert_eq!(firings.len(), 1, "the event joined the open firing");
        assert_eq!(firings[0].count, 2);
        assert_eq!(firings[0].last_event, page.events.last().map(|e| e.seq));
        // Once nothing is starting, a merge is recorded as a firing of its own.
        state.run_triggers().await.unwrap();
        ended(&state);
        let firings_before = db.firings(&id, 10).unwrap().len();
        let (generation, triggers) = armed(&state, &db).unwrap();
        let cursor = db.event_cursor(EVALUATOR, now()).unwrap();
        let page = db
            .events_after(&host, cursor, PAGE, &EventFilter::default())
            .unwrap();
        for chunk in evaluate(&db, &triggers, &[1], &page.events, page.next) {
            db.record_firings(
                &host,
                Some(generation),
                Some((cursor, chunk.through)),
                &chunk.firings,
                now(),
            )
            .ok()
            .unwrap();
        }
        assert_eq!(db.firings(&id, 10).unwrap().len(), firings_before + 1);
    }

    // A firing by hand waits for a pass in progress, so no pass decides an event
    // while it is starting.
    #[tokio::test]
    async fn a_manual_fire_waits_for_a_pass_in_progress() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let id = create_with(
            &state,
            json!({"name": "c", "on": [{"event": "session.ended"}], "do": [{"notify": "x"}]}),
        );
        let db = state.vapor_store().unwrap();
        let held = state.triggers().pass.lock().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let firing = std::thread::spawn({
            let (state, db, id) = (state.clone(), db.clone(), id.clone());
            move || {
                let fired = fire(
                    &state,
                    &db,
                    &Writer::Person,
                    &id,
                    &Bytes::from_static(br#"{"request_id": "m"}"#),
                )
                .is_ok();
                done_tx.send(()).unwrap();
                fired
            }
        });
        assert!(
            done_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "the fire did not wait for the pass"
        );
        drop(held);
        assert!(firing.join().unwrap());
        assert_eq!(db.firings(&id, 10).unwrap()[0].state, "done");
    }

    // Shutdown stops a pass between chunks; the next start goes on from the cursor.
    #[tokio::test]
    async fn a_pass_stops_between_chunks_at_shutdown() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        create(&state, "on-end");
        state.run_triggers().await.unwrap();
        for _ in 0..(CHUNK * 3) {
            ended(&state);
        }
        state.event_log().close();
        let recorded = state.run_triggers().await.unwrap();
        assert!(
            recorded > 0 && recorded <= CHUNK,
            "{recorded} firings after shutdown began"
        );
    }
}
