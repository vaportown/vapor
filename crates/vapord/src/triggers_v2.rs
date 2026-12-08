//! Triggers on the daemon: the evaluator that follows the event log from its cursor
//! and records firings, the actions it runs, and the `/v2/triggers` routes.
//!
//! The evaluator never takes the publish order lock and never runs inside a publish.
//! It reads the log after the broadcast is recorded, on the blocking pool, so the
//! only thing it shares with a publisher is the store's lock, which it holds for
//! one bounded transaction at a time.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde_json::{Value, json};
use vapor_events::{Append, Draft, Event, Origin, Refs, Subject, Timestamp};
use vapor_store::EventFilter;
use vapor_store::triggers::{
    EVALUATOR, FiringRow, NewFiring, RecordError, TriggerChange, TriggerCommand, TriggerError,
    TriggerRow,
};
use vapor_triggers::{Action, Armed, Definition, FiringKey, Link, Outcome, chain_triggers, decide};

use crate::state::DaemonState;

/// How many events the evaluator reads at a time.
const PAGE: usize = 64;
/// The most firings one transaction records. One event may need more (one per
/// trigger it matches); it is never split, so its cursor step stays atomic.
const CHUNK: usize = 256;
/// The most firings `GET /v2/triggers/<id>/firings` returns.
const MAX_FIRINGS: usize = 500;

/// Who wrote a request, as its token says. The page guard adds it to every request
/// that changes state; owners come from here and never from the request body.
#[derive(Debug, Clone)]
pub(crate) struct Writer {
    pub(crate) owner: &'static str,
}

impl Writer {
    /// The person's own token: the local token, or the daemon's `--auth-token`.
    pub(crate) const PERSON: Self = Self { owner: "user" };
}

/// The evaluator's memory: triggers parsed at one generation of the stored ones,
/// and the lock that lets one pass run at a time.
#[derive(Debug, Default)]
pub(crate) struct TriggerNotes {
    armed: StdMutex<Option<(u64, Arc<Vec<Armed>>)>>,
    pass: StdMutex<()>,
    /// Tests run this after a pass records firings and before their actions run.
    #[cfg(test)]
    pub(crate) after_record: StdMutex<Option<fn() -> bool>>,
}

fn now() -> Timestamp {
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
fn armed(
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
    }
}

/// One chunk of decisions: the firings it records and the position the cursor
/// moves to with them.
struct Chunk {
    firings: Vec<NewFiring>,
    through: u64,
}

/// Decides every event of a page against every trigger and cuts the firings into
/// chunks. Within a chunk, a trigger's firings that have not run their actions yet
/// are its unfinished ones, which the overlap policy reads.
fn evaluate(
    db: &vapor_store::VaporStore,
    triggers: &[Armed],
    events: &[Event],
    next: u64,
) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    let mut firings: Vec<NewFiring> = Vec::new();
    let mut open: HashMap<&str, Vec<usize>> = HashMap::new();
    for event in events {
        let chain = chain_triggers(event, |seq| link_of(db, seq));
        for trigger in triggers {
            let unfinished = open.get(trigger.id.as_str()).map_or(0, Vec::len);
            match decide(trigger, event, &chain, unfinished) {
                Outcome::NoMatch(_) => {}
                Outcome::Fire { source } => {
                    let firing =
                        new_firing(trigger, FiringKey::Event(event.seq), source, Some(event));
                    open.entry(trigger.id.as_str())
                        .or_default()
                        .push(firings.len());
                    firings.push(firing);
                }
                Outcome::Merge { .. } => {
                    if let Some(&at) = open.get(trigger.id.as_str()).and_then(|list| list.last()) {
                        let firing = &mut firings[at];
                        firing.count += 1;
                        firing.last_event = Some(event.seq);
                        firing.last = event.time;
                    }
                }
                Outcome::Suppress { source, reason } => {
                    let mut firing =
                        new_firing(trigger, FiringKey::Event(event.seq), source, Some(event));
                    firing.suppressed = Some(reason.as_str().to_owned());
                    firings.push(firing);
                }
            }
        }
        if firings.len() >= CHUNK {
            chunks.push(Chunk {
                firings: std::mem::take(&mut firings),
                through: event.seq,
            });
            open.clear();
        }
    }
    chunks.push(Chunk {
        firings,
        through: next,
    });
    chunks
}

/// The events an action list records for one firing, and the result it reports.
/// Each event's id is the firing id with the action's index, so it is recorded at
/// most once.
// spec[impl trigger.action.chain]
fn effects(
    host: &str,
    firing: &FiringRow,
    trigger: &TriggerRow,
    definition: &Definition,
) -> Result<(Vec<Append>, Value), String> {
    let at = now();
    let fired_depth = if firing.first_event.is_some() {
        firing.depth + 1
    } else {
        0
    };
    let origin = Origin {
        trust: firing.trust,
        cause: firing.recorded,
        depth: fired_depth + 1,
    };
    let mut appends = Vec::new();
    let mut results = Vec::new();
    for (index, action) in definition.actions.iter().enumerate() {
        match action {
            Action::Emit { name, data } => {
                let mut body = json!({
                    "name": name,
                    "trigger": trigger.id,
                    "trigger_name": trigger.name,
                    "firing": firing.id,
                    "count": firing.count,
                });
                if let Some(data) = data {
                    body["data"] = data.clone();
                }
                let draft = Draft {
                    event_type: vapor_triggers::EMITTED,
                    subject: Subject::new("trigger", &trigger.id)?,
                    refs: Refs::default(),
                    time: None,
                    data: body,
                };
                let mut append = Append::built_in(draft, host, origin, at)?;
                append.id = Some(format!("{}/{index}", firing.id));
                append.source = "trigger".into();
                appends.push(append);
                results.push(json!({ "emit": name }));
            }
            Action::Notify { title } => {
                results.push(json!({ "notify": title, "recorded": true }));
            }
        }
    }
    Ok((appends, Value::Array(results)))
}

/// Runs the actions of a firing that is still `starting`, and returns it finished.
/// A firing whose trigger changed after it was recorded fails with that reason
/// rather than running actions the person replaced.
fn finish(
    state: &DaemonState,
    db: &vapor_store::VaporStore,
    firing: &FiringRow,
) -> Result<Option<FiringRow>, String> {
    let Some(trigger) = db.trigger(&firing.trigger)? else {
        return Ok(None);
    };
    let (appends, result, failed) = if trigger.revision != firing.revision {
        (
            Vec::new(),
            json!([]),
            Some("the trigger changed before its actions ran"),
        )
    } else {
        let definition = Definition::parse(&trigger.definition)?;
        let (appends, result) = effects(&state.host_id().0, firing, &trigger, &definition)?;
        (appends, result, None)
    };
    let finished = db.finish_firing(&firing.id, &appends, failed, &result, now())?;
    Ok(finished.map(|(row, last)| {
        if let Some(seq) = last {
            state.event_log().note_head(seq);
        }
        row
    }))
}

/// Finishes every firing left `starting`: by a crash between recording a firing
/// and running its actions, or by a pass that recorded and has not finished yet.
fn finish_starting(state: &DaemonState, db: &vapor_store::VaporStore) -> Result<usize, String> {
    let mut done = 0;
    for firing in db.starting_firings()? {
        if finish(state, db, &firing)?.is_some() {
            done += 1;
        }
    }
    Ok(done)
}

/// One evaluator pass, on the calling thread: finish what a crash left starting,
/// then read the log from the cursor to its end, recording firings and running
/// their actions. Returns how many firings it recorded.
// spec[impl trigger.fire.once]
fn pass(state: &DaemonState) -> Result<usize, String> {
    let notes = state.triggers();
    let _one = notes.pass.lock().unwrap_or_else(|e| e.into_inner());
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    let host = state.host_id().0.clone();
    finish_starting(state, &db)?;
    let mut recorded = 0;
    loop {
        let cursor = db.event_cursor(EVALUATOR, now())?;
        let page = db.events_after(&host, cursor, PAGE, &EventFilter::default())?;
        if page.events.is_empty() && page.next <= cursor {
            return Ok(recorded);
        }
        let mut from = cursor;
        'decide: loop {
            let (generation, triggers) = armed(state, &db)?;
            // After a refused chunk, decide again only what is not recorded yet.
            let rest: Vec<Event> = page
                .events
                .iter()
                .filter(|e| e.seq > from)
                .cloned()
                .collect();
            for chunk in evaluate(&db, &triggers, &rest, page.next) {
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
                            .is_some_and(|stop| stop())
                        {
                            return Ok(recorded);
                        }
                        for row in rows.iter().filter(|row| row.state == "starting") {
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
        crate::blocking::run(move || pass(&state))
            .await
            .map_err(|e| e.to_string())?
    }

    /// Starts the evaluator: a pass at start, which also finishes firings a crash
    /// left starting, and one each time the log grows, until shutdown.
    pub fn spawn_trigger_evaluator(&self) -> tokio::task::JoinHandle<()> {
        let state = self.clone();
        crate::spawn_background(async move {
            let mut head = state.event_log().follow();
            loop {
                head.mark_unchanged();
                if let Err(err) = state.run_triggers().await {
                    eprintln!("vapord: the trigger evaluator stopped a pass: {err}");
                }
                if head.changed().await.is_err() {
                    return;
                }
            }
        })
    }
}

/// A refused request: its status and the message the body carries.
struct Refusal(StatusCode, String);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn error(status: StatusCode, message: impl Into<String>) -> Refusal {
    Refusal(status, message.into())
}

fn store_error(err: String) -> Refusal {
    error(StatusCode::SERVICE_UNAVAILABLE, err)
}

/// Runs store work on the blocking pool; the store's lock can be held for a while
/// by a write waiting on another process, and that must not hold an async worker.
async fn on_store<T: Send + 'static>(
    state: &DaemonState,
    work: impl FnOnce(DaemonState, vapor_store::VaporStore) -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Refusal> {
    let state = state.clone();
    crate::blocking::run(move || {
        let db = state
            .vapor_store()
            .map_err(|e| store_error(e.to_string()))?;
        work(state, db)
    })
    .await
    .map_err(|e| store_error(e.to_string()))?
}

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/triggers", get(list))
        .route("/triggers/commands", post(command))
        .route("/triggers/{id}", get(show))
        .route("/triggers/{id}/fire", post(fire))
        .route("/triggers/{id}/test", post(test))
        .route("/triggers/{id}/firings", get(firings))
}

async fn list(State(state): State<DaemonState>) -> Response {
    match on_store(&state, |_, db| db.triggers().map_err(store_error)).await {
        Ok((_, rows)) => Json(json!({ "triggers": rows })).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

async fn show(State(state): State<DaemonState>, Path(id): Path<String>) -> Response {
    match on_store(&state, move |_, db| db.trigger(&id).map_err(store_error)).await {
        Ok(Some(row)) => Json(row).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "no such trigger").into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

fn body_object(body: &Bytes) -> Result<serde_json::Map<String, Value>, Refusal> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(error(StatusCode::BAD_REQUEST, "send a JSON object")),
    }
}

fn request_id(map: &serde_json::Map<String, Value>) -> Result<String, Refusal> {
    map.get("request_id")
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
fn parse_command(writer: &Writer, body: &Bytes) -> Result<TriggerCommand, Refusal> {
    let map = body_object(body)?;
    let bad = |message: String| error(StatusCode::BAD_REQUEST, message);
    if map.contains_key("owner") {
        return Err(bad(
            "owner comes from the token that sends the command; leave it out".into(),
        ));
    }
    const KNOWN: &[&str] = &[
        "request_id",
        "command",
        "trigger",
        "expected_revision",
        "definition",
        "enabled",
    ];
    if let Some(extra) = map.keys().find(|k| !KNOWN.contains(&k.as_str())) {
        return Err(bad(format!("unknown key {extra:?}")));
    }
    let request_id = request_id(&map)?;
    let target = map
        .get("trigger")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let expected_revision = match map.get("expected_revision") {
        None => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| bad("expected_revision is a whole number".into()))?,
        ),
    };
    let definition = || -> Result<Definition, Refusal> {
        let value = map
            .get("definition")
            .ok_or_else(|| bad("send the trigger's definition".into()))?;
        Definition::parse(value).map_err(bad)
    };
    let change = match map.get("command").and_then(Value::as_str) {
        Some("create") => {
            let definition = definition()?;
            let enabled = match map.get("enabled") {
                None => true,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(bad("enabled is true or false".into())),
            };
            TriggerChange::Create {
                name: definition.name.clone(),
                spec: definition.to_json(),
                enabled,
            }
        }
        Some("update") => {
            let definition = definition()?;
            TriggerChange::Update {
                name: definition.name.clone(),
                spec: definition.to_json(),
            }
        }
        Some("enable") => TriggerChange::Enable,
        Some("disable") => TriggerChange::Disable,
        Some("remove") => TriggerChange::Remove,
        _ => {
            return Err(bad(
                "command is create, update, enable, disable, or remove".into()
            ));
        }
    };
    let is_create = matches!(change, TriggerChange::Create { .. });
    if is_create == target.is_some() {
        return Err(bad(if is_create {
            "create takes no trigger; the definition names it".into()
        } else {
            "name the trigger to change with \"trigger\"".into()
        }));
    }
    Ok(TriggerCommand {
        request_id,
        owner: writer.owner.to_owned(),
        target,
        expected_revision,
        change,
        body: String::from_utf8_lossy(body).into_owned(),
    })
}

// spec[impl trigger.write.token]
async fn command(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    body: Bytes,
) -> Response {
    let cmd = match parse_command(&writer, &body) {
        Ok(cmd) => cmd,
        Err(refusal) => return refusal.into_response(),
    };
    let written = on_store(&state, move |state, db| {
        db.trigger_command(&state.host_id().0, &cmd, now())
            .map_err(|err| match err {
                TriggerError::NotFound(m) => error(StatusCode::NOT_FOUND, m),
                TriggerError::Conflict(m) => error(StatusCode::CONFLICT, m),
                TriggerError::Store(m) => store_error(m),
            })
    })
    .await;
    match written {
        Ok(written) => {
            if let Some(seq) = written.head {
                state.event_log().note_head(seq);
            }
            Json(written.response).into_response()
        }
        Err(refusal) => refusal.into_response(),
    }
}

// spec[impl trigger.manual.fire]
async fn fire(
    State(state): State<DaemonState>,
    Extension(_writer): Extension<Writer>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let key = match body_object(&body).and_then(|map| request_id(&map)) {
        Ok(rid) => FiringKey::Manual(rid),
        Err(refusal) => return refusal.into_response(),
    };
    let fired = on_store(&state, move |state, db| {
        let row = db
            .trigger(&id)
            .map_err(store_error)?
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such trigger"))?;
        if !row.enabled {
            return Err(error(
                StatusCode::CONFLICT,
                "the trigger is disabled; enable it to fire it",
            ));
        }
        let trigger = arm(&row).map_err(store_error)?;
        let firing = new_firing(&trigger, key, "manual".into(), None);
        let (rows, last) = db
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
        for row in &rows {
            finish(&state, &db, row).map_err(store_error)?;
        }
        db.firing(&firing.id)
            .map_err(store_error)?
            .ok_or_else(|| store_error("the firing was not recorded".into()))
    })
    .await;
    match fired {
        Ok(row) => Json(row).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// What a recorded event would do to a trigger, with nothing recorded or run. The
/// trigger is tested as if enabled and created before the event.
// spec[impl trigger.manual.test]
async fn test(State(state): State<DaemonState>, Path(id): Path<String>, body: Bytes) -> Response {
    let seq = match body_object(&body).map(|map| map.get("event").and_then(Value::as_u64)) {
        Ok(Some(seq)) if seq > 0 => seq,
        Ok(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "event is the position of a recorded event",
            )
            .into_response();
        }
        Err(refusal) => return refusal.into_response(),
    };
    let answer = on_store(&state, move |state, db| {
        let row = db
            .trigger(&id)
            .map_err(store_error)?
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such trigger"))?;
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
        let chain = chain_triggers(&event, |s| link_of(&db, s));
        let outcome = decide(&trigger, &event, &chain, 0);
        let mut out = match outcome {
            Outcome::NoMatch(miss) => json!({ "outcome": "no_match", "reason": miss.as_str() }),
            Outcome::Fire { source } => json!({ "outcome": "fire", "source": source }),
            Outcome::Merge { source } => json!({ "outcome": "merge", "source": source }),
            Outcome::Suppress { source, reason } => {
                json!({ "outcome": "suppress", "source": source, "reason": reason.as_str() })
            }
        };
        out["trigger"] = json!(row.id);
        out["event"] = json!(seq);
        out["enabled"] = json!(row.enabled);
        Ok(out)
    })
    .await;
    match answer {
        Ok(value) => Json(value).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

async fn firings(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let mut limit = 50;
    for pair in raw
        .as_deref()
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
    {
        match pair.split_once('=') {
            Some(("limit", n)) => match n.parse::<usize>() {
                Ok(n) if (1..=MAX_FIRINGS).contains(&n) => limit = n,
                _ => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        format!("limit is 1 to {MAX_FIRINGS}"),
                    )
                    .into_response();
                }
            },
            _ => {
                return error(StatusCode::BAD_REQUEST, "the only query parameter is limit")
                    .into_response();
            }
        }
    }
    let rows = on_store(&state, move |_, db| {
        let row = db
            .trigger(&id)
            .map_err(store_error)?
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such trigger"))?;
        db.firings(&row.id, limit).map_err(store_error)
    })
    .await;
    match rows {
        Ok(rows) => Json(json!({ "firings": rows })).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_core::RoutingPolicy;
    use vapor_store::triggers::TriggerChange;

    fn file_state(dir: &std::path::Path) -> DaemonState {
        DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
            .unwrap()
    }

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("vapord-trigger-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn create(state: &DaemonState, name: &str) {
        let definition = Definition::parse(&json!({
            "name": name,
            "on": [{"event": "session.ended"}],
            "do": [{"emit": "finished"}],
        }))
        .unwrap();
        let cmd = TriggerCommand {
            request_id: format!("create-{name}"),
            owner: Writer::PERSON.owner.into(),
            target: None,
            expected_revision: None,
            change: TriggerChange::Create {
                name: name.into(),
                spec: definition.to_json(),
                enabled: true,
            },
            body: name.into(),
        };
        state
            .vapor_store()
            .unwrap()
            .trigger_command(&state.host_id().0, &cmd, now())
            .unwrap();
    }

    fn ended(state: &DaemonState) {
        let fixtures: Value =
            serde_json::from_str(include_str!("../../vapor-proto/fixtures/v1.json")).unwrap();
        state.emit_event(
            serde_json::from_value(fixtures["pool_events"]["session_ended"].clone()).unwrap(),
        );
    }

    fn count(state: &DaemonState, event_type: &str) -> usize {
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
    // spec[verify trigger.fire.effect-once]
    #[tokio::test]
    async fn a_crash_between_a_firing_and_its_action_yields_one_effect() {
        let dir = temp_dir("crash");
        let first = file_state(&dir);
        create(&first, "on-end");
        first.run_triggers().await.unwrap();
        ended(&first);
        *first.triggers().after_record.lock().unwrap() = Some(|| true);
        assert_eq!(first.run_triggers().await.unwrap(), 1);
        assert_eq!(count(&first, "trigger.fired"), 1);
        assert_eq!(
            count(&first, "trigger.emitted"),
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
        assert_eq!(count(&second, "trigger.emitted"), 1);
        let db = second.vapor_store().unwrap();
        assert!(db.starting_firings().unwrap().is_empty());
        drop(second);

        let third = file_state(&dir);
        third.run_triggers().await.unwrap();
        assert_eq!(count(&third, "trigger.fired"), 1);
        assert_eq!(count(&third, "trigger.emitted"), 1);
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
}
