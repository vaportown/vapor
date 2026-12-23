// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The event log on the daemon: recording each broadcast, reconciliation at start,
//! retention, and the `/v2` routes that serve the log, behind the page guard.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{RawQuery, Request, State};
use axum::http::header::{HOST, ORIGIN};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use tokio::sync::watch;
use vapor_events::map::{harness_state, harness_target, session_state, session_target};
use vapor_events::{
    Append, Draft, Loaded, LogStatus, Meta, Origin, Page, PageQuery, Reconciled, Retention,
    StreamFrame, Timestamp, reconcile,
};
use vapor_proto::{AccountId, PoolEvent};
use vapor_store::triggers::TriggerRetention;
use vapor_store::{Deadline, EventFilter, SystemClock, WaitClock};

use crate::state::DaemonState;
use crate::tokens::Writer;

/// How often retention runs while the daemon is up.
const RETENTION_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// How many events the stream sends per read of the log.
const STREAM_BATCH: usize = 256;

/// How long recording a broadcast waits on the store in all: for the lookup of the
/// session's origin and the append together, from when the event enters the log's
/// path. The broadcast goes out either way; past this the event is counted as lost
/// instead of holding up the caller.
pub(crate) const APPEND_BUSY: Duration = Duration::from_millis(50);

/// The start of every producer id the daemon gives a wrapper report's event.
pub(crate) const REPORT_ID_PREFIX: &str = "report/";

/// What the daemon keeps in memory for the log: the latest position, which wakes
/// waiting readers, the person's local token, the count of broadcasts the log
/// failed to record, whether the daemon is shutting down, which session record each
/// wrapper session belongs to, and the lock that orders session record publishes.
#[derive(Debug)]
pub(crate) struct EventLogNotes {
    head: watch::Sender<u64>,
    local_token: StdMutex<Option<String>>,
    lost: AtomicU64,
    last_lost_ms: AtomicU64,
    closing: watch::Sender<bool>,
    /// Wrapper session id to session record id, as the log last heard of them, so a
    /// wrapper report finds its subject without waiting on the session table's lock.
    sessions: StdMutex<HashMap<String, String>>,
    /// The publish order lock. The rule: every publish of a session record update or
    /// removal holds it from reading the record's current state in the table through
    /// the broadcast, and sends that state: the record as the table holds it now,
    /// nothing when it is gone, a removal only while it is gone. So readers hear
    /// session changes in the table's order, and no update follows a removal. Lock
    /// order: this lock, then the table's; never take it holding the table's lock.
    pub(crate) order: StdMutex<()>,
    /// Tests run this between a session change and its publish, to act in that window.
    #[cfg(test)]
    pub(crate) before_publish: StdMutex<Option<PublishHook>>,
    /// The clock an event's [`APPEND_BUSY`] deadline is read on.
    clock: StdMutex<EventClock>,
    /// What each append was given of its deadline, zero for one it skipped.
    #[cfg(test)]
    pub(crate) granted: StdMutex<Vec<Duration>>,
    /// The waits an emit has reached, by name, so a test knows it is held there.
    #[cfg(test)]
    pub(crate) waits: StdMutex<Vec<&'static str>>,
}

#[derive(Clone)]
struct EventClock(Arc<dyn WaitClock>);

impl std::fmt::Debug for EventClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EventClock")
    }
}

/// What a test runs between a session record change and its publish.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct PublishHook(pub(crate) Arc<HookFn>);

#[cfg(test)]
type HookFn = dyn Fn(&DaemonState, &str) + Send + Sync;

#[cfg(test)]
impl std::fmt::Debug for PublishHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PublishHook")
    }
}

impl Default for EventLogNotes {
    fn default() -> Self {
        Self {
            head: watch::Sender::new(0),
            local_token: StdMutex::new(None),
            lost: AtomicU64::new(0),
            last_lost_ms: AtomicU64::new(0),
            closing: watch::Sender::new(false),
            sessions: StdMutex::new(HashMap::new()),
            order: StdMutex::new(()),
            #[cfg(test)]
            before_publish: StdMutex::new(None),
            clock: StdMutex::new(EventClock(Arc::new(SystemClock))),
            #[cfg(test)]
            granted: StdMutex::new(Vec::new()),
            #[cfg(test)]
            waits: StdMutex::new(Vec::new()),
        }
    }
}

impl EventLogNotes {
    fn local_token(&self) -> Option<String> {
        self.local_token
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The deadline of an event entering the log's path: [`APPEND_BUSY`] from now,
    /// shared by the lookup of its origin and its append.
    pub(crate) fn deadline(&self) -> Deadline {
        let clock = self
            .clock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone();
        Deadline::after(clock, APPEND_BUSY)
    }

    /// Notes that an emit reached the wait `name`. For tests.
    #[cfg(test)]
    pub(crate) fn note_wait(&self, name: &'static str) {
        self.waits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(name);
    }

    /// Ends every page wait and stream, so the server's graceful shutdown never
    /// waits on a reader.
    pub(crate) fn close(&self) {
        self.closing.send_replace(true);
    }

    /// Whether shutdown has begun, for work on the blocking pool that stops between
    /// batches.
    pub(crate) fn is_closing(&self) -> bool {
        *self.closing.borrow()
    }

    pub(crate) fn closing(&self) -> watch::Receiver<bool> {
        self.closing.subscribe()
    }

    /// How many broadcasts the log failed to record, and when the latest was lost.
    pub(crate) fn lost(&self) -> (u64, Option<Timestamp>) {
        let lost = self.lost.load(Ordering::Relaxed);
        let at = self.last_lost_ms.load(Ordering::Relaxed);
        (lost, (lost > 0).then(|| Timestamp::from_millis(at)))
    }

    /// The session record a wrapper session belongs to, as the log last heard.
    pub(crate) fn session_record(&self, wrapper: &str) -> Option<String> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(wrapper)
            .cloned()
    }

    /// Forgets wrapper sessions whose record is no longer in `records`.
    pub(crate) fn keep_sessions(&self, records: &std::collections::HashSet<String>) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, id| records.contains(id));
    }

    /// How many wrapper sessions the map holds.
    #[cfg(test)]
    pub(crate) fn session_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// Notes which wrapper session a record has, or that the record is gone.
    pub(crate) fn note_session(&self, record: &str, wrapper: Option<&str>) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions.retain(|_, id| id != record);
        if let Some(wrapper) = wrapper {
            sessions.insert(wrapper.to_owned(), record.to_owned());
        }
    }

    /// Wakes readers after a write outside [`append_drafts`] recorded `seq`.
    pub(crate) fn note_head(&self, seq: u64) {
        self.head.send_if_modified(|head| {
            let newer = seq > *head;
            if newer {
                *head = seq;
            }
            newer
        });
    }

    /// A receiver that changes each time the log grows.
    pub(crate) fn follow(&self) -> watch::Receiver<u64> {
        self.head.subscribe()
    }

    pub(crate) fn note_lost(&self, count: u64, at: Timestamp) {
        self.lost.fetch_add(count, Ordering::Relaxed);
        self.last_lost_ms.store(at.millis(), Ordering::Relaxed);
    }

    /// Takes back a count [`Self::note_lost`] made for a report a repeat recorded.
    pub(crate) fn note_found(&self, count: u64) {
        let mut lost = self.lost.load(Ordering::Relaxed);
        while let Err(now) = self.lost.compare_exchange_weak(
            lost,
            lost.saturating_sub(count),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            lost = now;
        }
    }
}

/// Resolves when the daemon starts shutting down.
async fn closing(mut rx: watch::Receiver<bool>) {
    let _ = rx.wait_for(|closing| *closing).await;
}

fn now() -> Timestamp {
    Timestamp::from_millis(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
    )
}

/// Appends built-in drafts in one transaction and returns the position of the last
/// one recorded. `deadline` bounds the wait for the store, and an append whose
/// deadline has passed is not tried.
///
/// A failure to record never holds up the broadcast: it is logged and counted, and
/// `GET /v2/meta` reports the count. A wrapper report, which carries `id`, is
/// counted by the report route instead, once, however often its repeats fail.
pub(crate) fn append_drafts(
    state: &DaemonState,
    drafts: Vec<Draft>,
    origin: Origin,
    deadline: Option<&Deadline>,
    id: Option<&str>,
) -> Option<u64> {
    if drafts.is_empty() {
        return None;
    }
    let left = deadline.map(Deadline::left);
    #[cfg(test)]
    if let Some(left) = left {
        state
            .event_log()
            .granted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(left);
    }
    let received = now();
    let count = drafts.len() as u64;
    let types: Vec<&str> = drafts.iter().map(|draft| draft.event_type).collect();
    let appended = state
        .vapor_store()
        .map_err(|e| e.to_string())
        .and_then(|db| {
            if left.is_some_and(|left| left.is_zero()) {
                return Err(format!(
                    "its {APPEND_BUSY:?} deadline passed before the append"
                ));
            }
            let appends = drafts
                .into_iter()
                .enumerate()
                .map(|(index, draft)| {
                    let mut append = Append::built_in(draft, &state.host_id().0, origin, received)?;
                    // A producer id names each event the change stands for.
                    append.id = id.map(|id| match index {
                        0 => id.to_owned(),
                        n => format!("{id}/{n}"),
                    });
                    append.check()?;
                    Ok(append)
                })
                .collect::<Result<Vec<_>, String>>()?;
            db.append_events_until(&appends, deadline)
        });
    match appended {
        Ok(events) => {
            let last = events.into_iter().flatten().map(|event| event.seq).max();
            if let Some(seq) = last {
                state.event_log().head.send_replace(seq);
            }
            last
        }
        Err(err) => {
            if id.is_none() {
                state.event_log().note_lost(count, received);
            }
            eprintln!(
                "vapord: the event log did not record {}: {err}",
                types.join(", ")
            );
            None
        }
    }
}

/// Records the log events a broadcast stands for, before any reader hears of it.
/// `session` is the session record a wrapper report belongs to, when the daemon
/// knows it. Session records that a paired host synced here belong to that host's
/// log.
///
/// `id` is the producer id a wrapper report gives the event, so a repeated report
/// records nothing.
///
/// The origin of an event about a session a trigger started is looked up only
/// when `resolve` is set: a caller that already did ([`effective_origin`]) passes
/// the result, so each event is looked up once. `deadline` is the one the event
/// took when it entered, which the lookup and the append share.
///
/// Callers must not hold the session table's lock: the lookup and the append can
/// wait up to [`APPEND_BUSY`] for the store, in all.
// spec[impl event.log.single]
pub(crate) fn record_with(
    state: &DaemonState,
    event: &PoolEvent,
    origin: Origin,
    session: Option<&str>,
    id: Option<&str>,
    resolve: bool,
    deadline: &Deadline,
) -> Option<u64> {
    match event {
        PoolEvent::TaskUpdated(task) => state
            .event_log()
            .note_session(&task.id, task.session_id.as_ref().map(|s| s.0.as_str())),
        PoolEvent::TaskRemoved { task_id } => state.event_log().note_session(task_id, None),
        _ => {}
    }
    if let PoolEvent::TaskUpdated(task) = event
        && task
            .host_id
            .as_ref()
            .is_some_and(|host| host != state.host_id())
    {
        return None;
    }
    let origin = if resolve {
        effective_origin(state, event, origin, session, deadline)
    } else {
        origin
    };
    append_drafts(
        state,
        vapor_events::map::from_pool_event(event, session),
        origin,
        Some(deadline),
        id,
    )
}

/// The origin an event about a session is recorded with: `origin`, unless nothing
/// caused the event and the session is one a trigger started on this host. Then
/// it is the firing's: its cause is the firing's `trigger.fired` event and its
/// depth one past that event's, so the session's own events lead back to the
/// trigger, never fire it, and count against the firing's root event and depth.
///
/// Only the stored record says so, read under the event's `deadline`, which its
/// append then shares: never the event's own payload, which the released emit
/// route lets any local program write, and never for an event that route sent.
/// Only record ids that begin with [`crate::trigger_runs::SESSION_PREFIX`] are
/// looked up; only the `start` action writes such a record.
pub(crate) fn effective_origin(
    state: &DaemonState,
    event: &PoolEvent,
    origin: Origin,
    session: Option<&str>,
    deadline: &Deadline,
) -> Origin {
    if origin.cause.is_some() || origin.trust == vapor_events::Trust::Legacy {
        return origin;
    }
    started_by_trigger(state, event, session, origin, deadline).unwrap_or(origin)
}

fn started_by_trigger(
    state: &DaemonState,
    event: &PoolEvent,
    session: Option<&str>,
    origin: Origin,
    deadline: &Deadline,
) -> Option<Origin> {
    let id = match event {
        PoolEvent::TaskUpdated(task) => task.id.as_str(),
        PoolEvent::TaskRemoved { task_id } => task_id.as_str(),
        _ => session?,
    };
    if !id.starts_with(crate::trigger_runs::SESSION_PREFIX) {
        return None;
    }
    let task = state
        .vapor_store()
        .ok()?
        .get_task_until(id, deadline)
        .ok()??;
    if task.host_id.as_ref() != Some(state.host_id()) {
        return None;
    }
    let facet = task.facets.get(crate::tasks::TRIGGER_FACET)?;
    Some(Origin {
        trust: origin.trust,
        cause: Some(facet["cause"].as_u64()?),
        depth: u32::try_from(facet["depth"].as_u64()?).ok()?,
    })
}

/// Records a claim for an earned reset the daemon honoured as a person's, with the
/// handler that served it and what came of it.
pub(crate) fn record_reset_claimed_by_person(
    state: &DaemonState,
    response: &vapor_proto::ClaimResetResponse,
) {
    if let Some((subject, refs)) = harness_target(&response.account_id.0) {
        let draft = Draft {
            event_type: "harness.reset.claimed",
            subject,
            refs,
            time: None,
            data: serde_json::json!({
                "by": "person",
                "source": response.source,
                "status": response.status,
            }),
        };
        append_drafts(
            state,
            vec![draft],
            Origin::INTERNAL,
            Some(&state.event_log().deadline()),
            None,
        );
    }
}

/// Records a `harness.limit.reset` event for each usage window reset in `marks`.
pub(crate) fn record_limit_resets(state: &DaemonState, marks: &[vapor_proto::HarnessQuotaMark]) {
    let drafts = marks
        .iter()
        .filter_map(vapor_events::map::limit_reset)
        .collect();
    append_drafts(
        state,
        drafts,
        Origin::INTERNAL,
        Some(&state.event_log().deadline()),
        None,
    );
}

/// Records that a harness was removed from the pool.
pub(crate) fn record_harness_removed(state: &DaemonState, id: &AccountId) {
    if let Some((subject, refs)) = harness_target(&id.0) {
        let draft = Draft {
            event_type: "harness.removed",
            subject,
            refs,
            time: None,
            data: serde_json::json!({}),
        };
        append_drafts(
            state,
            vec![draft],
            Origin::INTERNAL,
            Some(&state.event_log().deadline()),
            None,
        );
    }
}

/// Compares the harnesses and sessions the daemon loaded with the last state the
/// log recorded for each, and records a correcting event for every difference, all
/// in one transaction. Returns how many it recorded.
///
/// The session and harness families are appended after their in-memory change, so
/// a crash between the two can leave them apart; this is what puts them back.
// spec[impl event.log.reconcile]
pub async fn reconcile_at_start(state: &DaemonState) -> Result<usize, String> {
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    let accounts = state.snapshot().await.accounts;
    let harnesses: Vec<Loaded> = accounts
        .iter()
        .filter_map(|account| {
            let (subject, refs) = harness_target(&account.id.0)?;
            Some(Loaded {
                subject,
                refs,
                data: harness_state(account),
            })
        })
        .collect();
    let tasks = state.list_tasks();
    for task in &tasks {
        state
            .event_log()
            .note_session(&task.id, task.session_id.as_ref().map(|s| s.0.as_str()));
    }
    let sessions: Vec<Loaded> = tasks
        .iter()
        .filter(|task| {
            task.host_id
                .as_ref()
                .is_none_or(|host| host == state.host_id())
        })
        .filter_map(|task| {
            let (subject, refs) = session_target(task)?;
            Some(Loaded {
                subject,
                refs,
                data: session_state(task),
            })
        })
        .collect();
    let mut drafts = Vec::new();
    for (family, loaded) in [
        (Reconciled::Harness, &harnesses),
        (Reconciled::Session, &sessions),
    ] {
        let recorded = db.latest_events_by_subject(&[family.updated(), family.removed()])?;
        drafts.extend(reconcile(family, loaded, &recorded));
    }
    let count = drafts.len();
    if count > 0 && append_drafts(state, drafts, Origin::INTERNAL, None, None).is_none() {
        return Err("the correcting events were not recorded".into());
    }
    Ok(count)
}

/// Runs retention at start and then every hour, on a blocking thread and in
/// bounded batches, so no async worker and no publisher waits on a large delete:
/// the event log's, then finished trigger firings and stored trigger commands.
pub fn spawn_retention(state: DaemonState) -> tokio::task::JoinHandle<()> {
    crate::spawn_background(async move {
        let mut tick = tokio::time::interval(RETENTION_INTERVAL);
        loop {
            tick.tick().await;
            let Ok(db) = state.vapor_store() else {
                continue;
            };
            // Records the table dropped without a removal leave the wrapper map here,
            // under the publish order lock, so an adoption cannot fall between the
            // look at the table and the pruning of the map.
            {
                let _order = state
                    .event_log()
                    .order
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let records: std::collections::HashSet<String> =
                    state.list_tasks().into_iter().map(|task| task.id).collect();
                state.event_log().keep_sessions(&records);
            }
            let closing = state.event_log().closing.subscribe();
            let file_state = state.clone();
            let pruned = crate::blocking::run(move || {
                // Shutdown does not wait for a long run: it stops between batches.
                let stop = || *closing.borrow();
                let at = now().millis();
                // Each table goes on its own: a failure in one never stops the other.
                [
                    db.prune_events_until(Retention::DEFAULT, at, &stop)
                        .map_err(|e| format!("event retention failed: {e}")),
                    db.prune_triggers_until(TriggerRetention::DEFAULT, at, &stop)
                        .map_err(|e| format!("trigger retention failed: {e}")),
                    // A wrapper repeats a report within seconds; its id is kept as long
                    // as the log keeps events, and never while the log holds its event.
                    db.prune_event_ids_until(
                        vapor_events::DAEMON_SOURCE,
                        REPORT_ID_PREFIX,
                        at.saturating_sub(Retention::DEFAULT.max_age_ms),
                        &stop,
                    )
                    .map_err(|e| format!("report id retention failed: {e}")),
                    db.prune_mission_journal_until(at / 1000, &stop)
                        .map_err(|e| format!("mission journal retention failed: {e}")),
                    crate::files::maintenance(&file_state)
                        .map(|()| 0)
                        .map_err(|e| format!("file retention failed: {e}")),
                    crate::notifications_v2::prune_text(&db, at, &stop)
                        .map_err(|e| format!("notification retention failed: {e}")),
                ]
            })
            .await;
            match pruned {
                Ok(results) => {
                    for err in results.into_iter().filter_map(Result::err) {
                        eprintln!("vapord: {err}");
                    }
                }
                Err(err) => eprintln!("vapord: retention stopped: {err}"),
            }
        }
    })
}

/// Where requests to a router come from, which decides the `Host` a request may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostRule {
    /// A loopback TCP listener on this port: `Host` names a loopback address and it.
    Loopback(u16),
    /// A TCP listener on another interface. Those always require the bearer token
    /// set with `--auth-token`, and the machine's names are not known here.
    Remote,
    /// A Unix socket: `Host` is absent or names a loopback address.
    Socket,
    /// Requests the relay agent builds in this process: they carry no `Host`.
    Relay,
}

#[derive(Clone)]
pub(crate) struct Guard {
    rule: HostRule,
    state: DaemonState,
    /// The `--auth-token`, which also acts as the person.
    auth_token: Option<Arc<String>>,
}

/// `localhost`, or a loopback address in numbers. A page that reaches this machine through
/// a name of its own still sends that name.
fn loopback_name(name: &str) -> bool {
    let address = name.trim_start_matches('[').trim_end_matches(']');
    name.eq_ignore_ascii_case("localhost")
        || address
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

/// Splits `Host` into a name and an optional port.
fn split_host(host: &str) -> Option<(&str, Option<u16>)> {
    let (name, port) = if host.starts_with('[') {
        let end = host.find(']')?;
        let (name, rest) = host.split_at(end + 1);
        (name, rest.strip_prefix(':'))
    } else {
        match host.rsplit_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (host, None),
        }
    };
    let port = match port {
        Some(port) => Some(port.parse().ok()?),
        None => None,
    };
    Some((name, port))
}

fn host_allowed(rule: HostRule, host: Option<&str>) -> bool {
    match (rule, host) {
        (HostRule::Remote, _) | (HostRule::Relay, None) | (HostRule::Socket, None) => true,
        (HostRule::Relay, Some(_)) | (HostRule::Loopback(_), None) => false,
        (HostRule::Socket, Some(host)) => {
            split_host(host).is_some_and(|(name, _)| loopback_name(name))
        }
        (HostRule::Loopback(port), Some(host)) => {
            split_host(host).is_some_and(|(name, given)| loopback_name(name) && given == Some(port))
        }
    }
}

/// A refused request's status and message.
pub(crate) type Refused = (StatusCode, &'static str);

/// Why a request was refused, if it was: a page's request, or a write without a token.
/// A write that passes is answered with its writer: the person for the local token
/// or `--auth-token`, or what `issued` finds for a token this daemon issued.
pub(crate) fn refusal(
    rule: HostRule,
    method: &Method,
    headers: &HeaderMap,
    token: Option<&str>,
    auth_token: Option<&str>,
    issued: &dyn Fn(&str) -> Option<Writer>,
) -> Result<Option<Writer>, Refused> {
    check_page_headers(rule, method, headers)?;
    if matches!(*method, Method::GET | Method::HEAD) {
        return Ok(None);
    }
    if rule == HostRule::Relay {
        return Err((
            StatusCode::FORBIDDEN,
            "this route does not accept changes through Cloud Relay",
        ));
    }
    bearer_writer(headers, token, auth_token, issued).map(Some)
}

pub(crate) fn check_page_headers(
    rule: HostRule,
    method: &Method,
    headers: &HeaderMap,
) -> Result<(), Refused> {
    check_transport_headers(rule, headers)?;
    let header = |name: &str| headers.get(name).map(|v| v.to_str().unwrap_or("\u{0}"));
    if matches!(*method, Method::POST | Method::PUT | Method::PATCH) {
        let json = header("content-type").is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
        });
        if !json {
            return Err((StatusCode::FORBIDDEN, "send Content-Type: application/json"));
        }
    }
    Ok(())
}

/// HTTP origin and Host guards shared with the one binary upload endpoint.
// spec[impl ui.local.origin-check+2]
pub(crate) fn check_transport_headers(rule: HostRule, headers: &HeaderMap) -> Result<(), Refused> {
    let header = |name: &str| headers.get(name).map(|v| v.to_str().unwrap_or("\u{0}"));
    let forbidden = (StatusCode::FORBIDDEN, "web pages cannot reach this route");
    if headers.contains_key(ORIGIN) {
        return Err(forbidden);
    }
    if header("sec-fetch-site").is_some_and(|site| site != "none") {
        return Err(forbidden);
    }
    let hosts: Vec<_> = headers.get_all(HOST).iter().collect();
    let host = match hosts.as_slice() {
        [] => None,
        [one] => match one.to_str() {
            Ok(host) => Some(host),
            Err(_) => return Err(forbidden),
        },
        _ => return Err(forbidden),
    };
    if !host_allowed(rule, host) {
        return Err(forbidden);
    }
    Ok(())
}

fn bearer_writer(
    headers: &HeaderMap,
    token: Option<&str>,
    auth_token: Option<&str>,
    issued: &dyn Fn(&str) -> Option<Writer>,
) -> Result<Writer, Refused> {
    let presented = headers
        .get("authorization")
        .and_then(|header| header.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let matches = |expected: Option<&str>| {
        expected
            .filter(|expected| !expected.trim().is_empty())
            .zip(presented)
            .is_some_and(|(e, p)| crate::http::constant_time_eq(e.as_bytes(), p.as_bytes()))
    };
    if matches(token) || matches(auth_token) {
        return Ok(Writer::Person);
    }
    presented.and_then(issued).ok_or((
        StatusCode::UNAUTHORIZED,
        "send the local token from the daemon's local-token file",
    ))
}

impl Guard {
    pub(crate) fn daemon_state(&self) -> &DaemonState {
        &self.state
    }

    pub(crate) fn authenticated_writer(&self, headers: &HeaderMap) -> Result<Writer, Refused> {
        bearer_writer(
            headers,
            self.state.event_log().local_token().as_deref(),
            self.auth_token.as_deref().map(String::as_str),
            &|presented| self.state.tokens().resolve(presented),
        )
    }

    pub(crate) fn new(state: DaemonState, rule: HostRule, token: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            rule,
            state,
            auth_token: token.filter(|token| !token.trim().is_empty()).map(Arc::new),
        })
    }
}

async fn page_guard(State(guard): State<Arc<Guard>>, req: Request, next: Next) -> Response {
    let token = guard.state.event_log().local_token();
    let tokens = guard.state.tokens();
    match refusal(
        guard.rule,
        req.method(),
        req.headers(),
        token.as_deref(),
        guard.auth_token.as_deref().map(String::as_str),
        &|presented| tokens.resolve(presented),
    ) {
        Err((status, message)) => {
            (status, Json(serde_json::json!({ "error": message }))).into_response()
        }
        Ok(writer) => {
            let mut req = req;
            // Routes that act only for requests made on this host read the rule.
            req.extensions_mut().insert(guard.rule);
            // A write passed the token check. Routes take the writer from here,
            // never from the body.
            if let Some(writer) = writer {
                req.extensions_mut().insert(writer);
            }
            next.run(req).await
        }
    }
}

/// The `/v2` routes, to nest under `/v2`. Every path below it, known or not, passes
/// the page guard first.
pub(crate) fn routes(
    state: DaemonState,
    rule: HostRule,
    auth_token: Option<String>,
) -> Router<DaemonState> {
    let guard = Guard::new(state, rule, auth_token);
    // A configured bearer must match every request. A scoped wrapper or
    // session credential cannot pass that outer check.
    let enrollment = guard.auth_token.is_none();
    let routes = Router::new()
        .route(
            "/meta",
            get(move |state, rule| meta(state, rule, enrollment)),
        )
        .route("/events", get(events_page))
        .route("/events/stream", get(events_stream))
        // The wrapper's reports sit behind the same guard, and take its token.
        .merge(crate::reports_v2::routes())
        // The trigger routes sit behind the same guard as the log.
        // spec[impl trigger.write.page-guard]
        .merge(crate::triggers_v2::routes())
        // So do the notification routes.
        .merge(crate::notifications_v2::routes())
        // So do the connection routes, which also check the `connections` switch.
        .merge(crate::connections::routes())
        .fallback(not_found);
    let routes = if matches!(rule, HostRule::Socket | HostRule::Loopback(_)) {
        routes
            // Presence stays on the host: never through Cloud Relay or another interface.
            // spec[impl person.presence.stays-on-host]
            .merge(crate::presence::routes())
            // spec[impl person.attention.stays-on-host]
            .merge(crate::attention::routes())
            .merge(crate::mission_commands::routes().layer(axum::Extension(guard.clone())))
            .merge(
                crate::session_approval::routes(enrollment).layer(axum::Extension(guard.clone())),
            )
            .merge(
                crate::session_views::management(guard.state.clone())
                    .merge(crate::sync::management(guard.state.clone()))
                    .merge(crate::selection_effects::routes())
                    .layer(axum::Extension(guard.clone())),
            )
    } else {
        routes
    };
    let routes = routes.layer(middleware::from_fn_with_state(guard.clone(), page_guard));
    if matches!(rule, HostRule::Socket | HostRule::Loopback(_)) {
        routes.merge(crate::files::routes(guard, rule))
    } else {
        routes
    }
}

/// Puts `routes` behind the page guard: a request from a web page is refused,
/// and one that changes state needs the local token, `--auth-token`, or a token
/// this daemon issued. Routes outside `/v2` that act for the person use it too.
pub(crate) fn guarded(
    routes: Router<DaemonState>,
    state: DaemonState,
    rule: HostRule,
    auth_token: Option<String>,
) -> Router<DaemonState> {
    let guard = Guard::new(state, rule, auth_token);
    routes.layer(middleware::from_fn_with_state(guard, page_guard))
}

/// Runs the page and host checks and supplies the credential checker to
/// read handlers that also require an authenticated principal.
pub(crate) fn guarded_read(
    routes: Router<DaemonState>,
    state: DaemonState,
    rule: HostRule,
    auth_token: Option<String>,
) -> Router<DaemonState> {
    let guard = Guard::new(state, rule, auth_token);
    routes
        .layer(axum::Extension(guard.clone()))
        .layer(middleware::from_fn_with_state(guard, page_guard))
}

async fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": "no such /v2 route" })),
    )
        .into_response()
}

fn bad_request(message: String) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": message })),
    )
        .into_response()
}

fn unavailable(message: String) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({ "error": message })),
    )
        .into_response()
}

/// The log's identity and latest position. Like every `/v2` read of the store it runs
/// on the blocking pool: the store's lock can be held for seconds by a write waiting
/// on another process, and that must not hold an async worker.
async fn log_position(state: &DaemonState) -> Result<(String, u64), String> {
    let state = state.clone();
    crate::blocking::run(move || {
        let db = state.vapor_store().map_err(|e| e.to_string())?;
        Ok((db.event_log_id()?, db.event_head()?))
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn meta(
    State(state): State<DaemonState>,
    axum::Extension(rule): axum::Extension<HostRule>,
    enrollment: bool,
) -> Json<Meta> {
    let (lost, last_lost) = state.event_log().lost();
    let (id, head) = log_position(&state).await.unwrap_or_default();
    let mut meta = Meta::for_host(
        &state.host_id().0,
        LogStatus {
            id,
            head,
            lost,
            last_lost,
        },
    );
    for name in [
        vapor_triggers::TRIGGERS_FEATURE,
        vapor_events::REPORTS_FEATURE,
        vapor_notify::NOTIFICATIONS_FEATURE,
    ] {
        meta.features.push(vapor_events::Feature {
            name: name.to_owned(),
            levels: Vec::new(),
        });
    }
    if rule == HostRule::Relay && state.database_path().is_some() {
        meta.features.push(vapor_events::Feature {
            name: crate::files::capture::FEATURE.into(),
            levels: Vec::new(),
        });
    }
    if rule != HostRule::Remote {
        meta.features.push(vapor_events::Feature {
            name: vapor_proto::dispatch::WRITING_FEATURE.into(),
            levels: Vec::new(),
        });
        meta.features.push(vapor_events::Feature {
            name: vapor_proto::dispatch::MODEL_SELECTION_FEATURE.into(),
            levels: Vec::new(),
        });
    }
    if matches!(rule, HostRule::Socket | HostRule::Loopback(_)) {
        if vapor_os::import_file::directory::SUPPORTED {
            meta.features.push(vapor_events::Feature {
                name: vapor_files::preview::DIRECTORY_FEATURE.into(),
                levels: Vec::new(),
            });
        }
        meta.features.push(vapor_events::Feature {
            name: vapor_store::notifications::paired::wire::DECISIONS_FEATURE.into(),
            levels: Vec::new(),
        });
        if cfg!(feature = "paired-session-input") {
            meta.features.push(vapor_events::Feature {
                name: vapor_proto::session_input::paired::FEATURE.into(),
                levels: Vec::new(),
            });
            meta.features.push(vapor_events::Feature {
                name: crate::session_views::WHILE_SHARED_FEATURE.into(),
                levels: Vec::new(),
            });
        }
        if state.database_path().is_some() {
            meta.features.push(vapor_events::Feature {
                name: crate::files::PREVIEW_FEATURE.into(),
                levels: Vec::new(),
            });
        }
        if state.mission_checkpoint_reminders() {
            meta.features.push(vapor_events::Feature {
                name: vapor_proto::session_approval::CHECKPOINT_FEATURE.into(),
                levels: Vec::new(),
            });
        }
        if enrollment {
            meta.features.push(vapor_events::Feature {
                name: vapor_proto::session_approval::ENROLL_FEATURE.into(),
                levels: Vec::new(),
            });
        }
        for name in [
            vapor_proto::selection_effects::FEATURE,
            vapor_proto::selection_effects::FUEL_FEATURE,
            vapor_proto::session_approval::FEATURE,
            vapor_proto::session_input::FEATURE,
            vapor_proto::session_input::STEER_FEATURE,
            vapor_providers::rex_recovery::FEATURE,
            vapor_proto::dispatch::DISPATCH_RECEIPTS_FEATURE,
            vapor_proto::dispatch::PROVIDER_RECEIPTS_FEATURE,
            vapor_proto::session_views::READ_FEATURE,
            vapor_proto::session_views::SUBSCRIPTIONS_FEATURE,
            vapor_proto::forum_claim::FEATURE,
            vapor_proto::fuel_views::READ_FEATURE,
            "local-field-fuel-marks-v1",
            vapor_notify::LOCAL_ANSWER_FEATURE,
            "local-forum-quotes-v1",
            "local-forum-quotes-origin-session-v1",
            vapor_proto::chapters::FEATURE,
            vapor_proto::chapters::TIMELINE_FEATURE,
            vapor_proto::chapters::COMPLETION_FEATURE,
            vapor_proto::chapters::SUMMARIES_FEATURE,
            vapor_proto::chapters::BOUND_SUMMARIES_FEATURE,
            vapor_proto::chapters::REPLY_EXCERPT_FEATURE,
            vapor_proto::chapters::ORIGINAL_FEATURE,
            "history-auto-summaries-v1",
            "history-auto-summaries-v2",
            "routing-review-v1",
            vapor_proto::rex_grid::FEATURE,
            vapor_proto::rex_grid::MOVE_FEATURE,
            vapor_proto::panel::FEATURE,
            "notes-v1",
            "notes-library-v1",
            "links-v1",
            vapor_proto::search::HISTORY_HYBRID_FEATURE,
        ] {
            // spec[impl naming.compat.features]
            let levels = if name == vapor_proto::session_approval::FEATURE {
                vec![
                    vapor_events::registry::LAUNCH_CHOICE_LEVEL.into(),
                    vapor_events::registry::NATIVE_HOOK_LEVEL.into(),
                ]
            } else {
                Vec::new()
            };
            meta.features.push(vapor_events::Feature {
                name: name.into(),
                levels,
            });
        }
    }
    for spec in &mut meta.event_types {
        spec.emitted = state.records_event_type(&spec.name);
    }
    // Clients gate local sign-in discovery, self-update, and archive on these features.
    for name in ["account-discovery", "update", "confirmed-session-archive"] {
        meta.features.push(vapor_events::Feature {
            name: name.to_owned(),
            levels: Vec::new(),
        });
    }
    let local = state.clone();
    let (shadow, effects, limits) = crate::blocking::run(move || {
        local
            .vapor_store()
            .map(|db| {
                (
                    db.mission_shadow_enabled(),
                    db.mission_effects_enabled(),
                    db.mission_limit_edits_enabled(),
                )
            })
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    if effects && matches!(rule, HostRule::Socket | HostRule::Loopback(_)) {
        meta.features.push(vapor_events::Feature {
            name: vapor_proto::missions::local::FEATURE.into(),
            levels: Vec::new(),
        });
        if limits {
            meta.features.push(vapor_events::Feature {
                name: vapor_store::mission_effects::limits::FEATURE.into(),
                levels: Vec::new(),
            });
        }
    }
    if shadow {
        meta.features.push(vapor_events::Feature {
            name: "missions".into(),
            levels: vec!["shadow".into()],
        });
    }
    if state.routing_scoped() {
        meta.features.push(vapor_events::Feature {
            name: crate::scoped_settings::ROUTING_SCOPED_FEATURE.to_owned(),
            levels: Vec::new(),
        });
    }
    if state.connections_on() {
        meta.features.push(vapor_events::Feature {
            name: crate::connections::CONNECTIONS_FEATURE.to_owned(),
            levels: Vec::new(),
        });
    }
    meta.routing_scoped_fallback = state.routing_scoped_fallback();
    meta.version = Some(env!("CARGO_PKG_VERSION").to_owned());
    meta.daemon_protocol = Some(vapor_events::DAEMON_PROTOCOL);
    meta.update_pending =
        Some(crate::update::pending().map(|version| vapor_events::PendingUpdate { version }));
    meta.live_sessions = Some(crate::update::live_sessions(&state).await);
    meta.running_jobs = Some(crate::update::running_jobs(&state));
    Json(meta)
}

fn filter(query: &PageQuery) -> EventFilter {
    EventFilter {
        event_type: query.event_type.clone(),
        subject: query.subject.clone(),
    }
}

/// Removes the events that stay on this host from a page read off it: presence
/// changes never leave through Cloud Relay or a listener on another interface.
/// `next` still moves past them, so the reader does not scan them again.
// spec[impl person.presence.stays-on-host]
fn withhold_host_only(rule: HostRule, page: &mut Page) {
    if !matches!(rule, HostRule::Socket | HostRule::Loopback(_)) {
        page.events
            .retain(|event| event.event_type.as_str() != vapor_events::presence::CHANGED);
    }
}

/// One page of the log, read on the blocking pool (see [`log_position`]).
async fn read_page(
    state: &DaemonState,
    after: u64,
    limit: usize,
    filter: &EventFilter,
) -> Result<Page, String> {
    let (state, filter) = (state.clone(), filter.clone());
    crate::blocking::run(move || {
        state
            .vapor_store()
            .map_err(|e| e.to_string())?
            .events_after(&state.host_id().0, after, limit, &filter)
    })
    .await
    .map_err(|e| e.to_string())?
}

// spec[impl event.log.single]
// spec[impl event.cursor.resume]
async fn events_page(
    State(state): State<DaemonState>,
    axum::Extension(rule): axum::Extension<HostRule>,
    RawQuery(raw): RawQuery,
) -> Response {
    let query = match PageQuery::parse(raw.as_deref()) {
        Ok(query) => query,
        Err(err) => return bad_request(err),
    };
    let filter = filter(&query);
    // Watch before reading, so an append between the read and the wait wakes us.
    let mut head = state.event_log().head.subscribe();
    let closed = state.event_log().closing.subscribe();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(query.wait_secs);
    loop {
        head.mark_unchanged();
        let mut page = match read_page(&state, query.after, query.limit, &filter).await {
            Ok(page) => page,
            Err(err) => return unavailable(err),
        };
        let empty = page.events.is_empty() && page.gap.is_none();
        withhold_host_only(rule, &mut page);
        if !empty || query.wait_secs == 0 || *closed.borrow() {
            return Json(page).into_response();
        }
        tokio::select! {
            changed = tokio::time::timeout_at(deadline, head.changed()) => match changed {
                Ok(Ok(())) => continue,
                _ => return Json(page).into_response(),
            },
            () = closing(closed.clone()) => return Json(page).into_response(),
        }
    }
}

async fn events_stream(
    ws: WebSocketUpgrade,
    State(state): State<DaemonState>,
    axum::Extension(rule): axum::Extension<HostRule>,
    RawQuery(raw): RawQuery,
) -> Response {
    let query = match PageQuery::parse(raw.as_deref()) {
        Ok(query) if query.wait_secs == 0 && query.limit == vapor_events::query::DEFAULT_LIMIT => {
            query
        }
        Ok(_) => return bad_request("the stream takes after, type, and subject only".into()),
        Err(err) => return bad_request(err),
    };
    ws.on_upgrade(move |socket| stream(socket, state, rule, query))
}

async fn send(socket: &mut WebSocket, frame: &StreamFrame) -> Result<(), ()> {
    let text = serde_json::to_string(frame).map_err(|_| ())?;
    socket
        .send(Message::Text(text.into()))
        .await
        .map_err(|_| ())
}

/// Replays the log after the reader's position, then sends each new event as it is
/// recorded. The stream reads the log itself, so a slow reader only waits; it never
/// skips an event or receives a substitute.
// spec[impl event.cursor.resume]
async fn stream(mut socket: WebSocket, state: DaemonState, rule: HostRule, query: PageQuery) {
    let filter = filter(&query);
    let mut after = query.after;
    let mut head = state.event_log().head.subscribe();
    let closed = state.event_log().closing.subscribe();
    let Ok((log, at)) = log_position(&state).await else {
        let _ = socket.send(Message::Close(None)).await;
        return;
    };
    let hello = StreamFrame::Hello {
        host: state.host_id().0.clone(),
        log,
        head: at,
    };
    if send(&mut socket, &hello).await.is_err() {
        return;
    }
    loop {
        if *closed.borrow() {
            break;
        }
        head.mark_unchanged();
        let mut page = match read_page(&state, after, STREAM_BATCH, &filter).await {
            Ok(page) => page,
            Err(_) => break,
        };
        if let Some(gap) = page.gap
            && send(
                &mut socket,
                &StreamFrame::Gap {
                    from: gap.from,
                    to: gap.to,
                },
            )
            .await
            .is_err()
        {
            return;
        }
        let caught_up = page.events.len() < STREAM_BATCH;
        withhold_host_only(rule, &mut page);
        for event in page.events {
            if send(
                &mut socket,
                &StreamFrame::Event {
                    event: Box::new(event),
                },
            )
            .await
            .is_err()
            {
                return;
            }
        }
        after = page.next;
        if !caught_up {
            continue;
        }
        loop {
            tokio::select! {
                changed = head.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    break;
                }
                () = closing(closed.clone()) => {
                    let _ = socket.send(Message::Close(None)).await;
                    return;
                }
                incoming = socket.recv() => match incoming {
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            return;
                        }
                    }
                    Some(Ok(_)) => {}
                },
            }
        }
    }
    let _ = socket.send(Message::Close(None)).await;
}

impl DaemonState {
    /// How many page waits and streams are following the log now. For tests.
    #[doc(hidden)]
    pub fn event_followers(&self) -> usize {
        self.event_log().head.receiver_count()
    }

    /// Reads each event's deadline on `clock` instead of the wall clock. For tests.
    #[doc(hidden)]
    pub fn set_event_clock(&self, clock: Arc<dyn WaitClock>) {
        *self
            .event_log()
            .clock
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = EventClock(clock);
    }

    /// Sets the person's local token that `/v2` writes must present.
    pub fn set_local_token(&self, token: String) {
        *self
            .event_log()
            .local_token
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(token);
    }

    /// Writes a new local token beside the daemon's database and uses it. A daemon
    /// with no database folder keeps no token, and `/v2` writes stay closed.
    pub fn issue_local_token(&self) -> std::io::Result<Option<std::path::PathBuf>> {
        let Some(dir) = self
            .database_path()
            .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
        else {
            return Ok(None);
        };
        let token = crate::local_auth::issue(&dir)?;
        self.set_local_token(token);
        Ok(Some(dir.join(crate::local_auth::TOKEN_FILE)))
    }

    /// Reconciles the event log with the state this daemon loaded.
    pub async fn reconcile_event_log(&self) -> Result<usize, String> {
        reconcile_at_start(self).await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    // spec[verify naming.compat.features]
    #[tokio::test]
    async fn while_shared_is_a_local_person_capability_only() {
        let home = tempfile::tempdir().unwrap();
        let state =
            DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
        for rule in [
            HostRule::Socket,
            HostRule::Loopback(7845),
            HostRule::Remote,
            HostRule::Relay,
        ] {
            let Json(reply) = meta(State(state.clone()), axum::Extension(rule), false).await;
            assert_eq!(
                reply.has_feature(vapor_files::preview::DIRECTORY_FEATURE),
                vapor_os::import_file::directory::SUPPORTED
                    && matches!(rule, HostRule::Socket | HostRule::Loopback(_))
            );
            assert_eq!(
                reply
                    .features
                    .iter()
                    .any(|f| f.name == crate::session_views::WHILE_SHARED_FEATURE),
                cfg!(feature = "paired-session-input")
                    && matches!(rule, HostRule::Socket | HostRule::Loopback(_))
            );
        }
    }

    #[test]
    fn the_page_guard_refuses_pages_foreign_hosts_and_untokened_writes() {
        let get = Method::GET;
        let post = Method::POST;
        let rule = HostRule::Loopback(7845);
        let none = |_: &str| None;
        let ok = |m: &Method, h: &[(&'static str, &str)]| {
            refusal(rule, m, &headers(h), Some("t"), None, &none).err()
        };
        assert_eq!(ok(&get, &[("host", "127.0.0.1:7845")]), None);
        assert_eq!(ok(&get, &[("host", "localhost:7845")]), None);
        assert_eq!(ok(&get, &[("host", "[::1]:7845")]), None);
        assert_eq!(
            ok(
                &get,
                &[("host", "127.0.0.1:7845"), ("sec-fetch-site", "none")]
            ),
            None
        );
        for refused in [
            vec![
                ("host", "127.0.0.1:7845"),
                ("origin", "https://evil.example"),
            ],
            vec![("host", "127.0.0.1:7845"), ("origin", "null")],
            vec![("host", "127.0.0.1:7845"), ("sec-fetch-site", "cross-site")],
            vec![
                ("host", "127.0.0.1:7845"),
                ("sec-fetch-site", "same-origin"),
            ],
            // DNS rebinding: a page's name resolved to 127.0.0.1.
            vec![("host", "evil.example:7845")],
            vec![("host", "127.0.0.1:7846")],
            vec![("host", "127.0.0.1")],
            vec![("host", "127.0.0.1:7845"), ("host", "127.0.0.1:7845")],
            vec![],
        ] {
            assert_eq!(
                ok(&get, &refused).map(|r| r.0),
                Some(StatusCode::FORBIDDEN),
                "{refused:?}"
            );
        }
        let json = ("content-type", "application/json; charset=utf-8");
        let host = ("host", "127.0.0.1:7845");
        assert_eq!(
            ok(&post, &[host, json]).map(|r| r.0),
            Some(StatusCode::UNAUTHORIZED)
        );
        assert_eq!(
            ok(&post, &[host, json, ("authorization", "Bearer wrong")]).map(|r| r.0),
            Some(StatusCode::UNAUTHORIZED)
        );
        assert_eq!(
            ok(&post, &[host, json, ("authorization", "Bearer t")]),
            None
        );
        assert_eq!(
            ok(
                &post,
                &[
                    host,
                    ("content-type", "text/plain"),
                    ("authorization", "Bearer t")
                ]
            )
            .map(|r| r.0),
            Some(StatusCode::FORBIDDEN),
            "a form or text post is what a page can send without a preflight"
        );
        assert_eq!(
            ok(&Method::DELETE, &[host]).map(|r| r.0),
            Some(StatusCode::UNAUTHORIZED)
        );
        // An empty token never matches, even against an empty `Bearer `.
        assert_eq!(
            refusal(
                rule,
                &post,
                &headers(&[host, json, ("authorization", "Bearer ")]),
                Some(""),
                Some(" "),
                &none,
            )
            .err()
            .map(|r| r.0),
            Some(StatusCode::UNAUTHORIZED)
        );
        // With no local token issued, writes stay closed.
        assert_eq!(
            refusal(
                rule,
                &post,
                &headers(&[host, json, ("authorization", "Bearer t")]),
                None,
                None,
                &none,
            )
            .err()
            .map(|r| r.0),
            Some(StatusCode::UNAUTHORIZED)
        );
        // The socket accepts no Host or a loopback one; the relay accepts no Host.
        let socket = |h: &[(&'static str, &str)]| {
            refusal(HostRule::Socket, &get, &headers(h), None, None, &none).err()
        };
        assert_eq!(socket(&[]), None);
        assert_eq!(socket(&[("host", "localhost")]), None);
        assert!(socket(&[("host", "evil.example")]).is_some());
        let relay = |m: &Method, h: &[(&'static str, &str)]| {
            refusal(HostRule::Relay, m, &headers(h), Some("t"), None, &none).err()
        };
        assert_eq!(relay(&get, &[]), None);
        assert!(relay(&get, &[("host", "127.0.0.1:7845")]).is_some());
        assert_eq!(
            relay(&post, &[json, ("authorization", "Bearer t")]).map(|r| r.0),
            Some(StatusCode::FORBIDDEN)
        );
        // A write names its writer: the person for the local token, or whatever an
        // issued token stands for, and a token the daemon did not issue is refused.
        let issued = |presented: &str| {
            (presented == "w").then(|| Writer::Wrapper {
                session: "s1".into(),
            })
        };
        let writer = |bearer: &str| {
            let auth = format!("Bearer {bearer}");
            refusal(
                rule,
                &post,
                &headers(&[host, json, ("authorization", &auth)]),
                Some("t"),
                None,
                &issued,
            )
        };
        assert_eq!(writer("t"), Ok(Some(Writer::Person)));
        assert_eq!(
            writer("w"),
            Ok(Some(Writer::Wrapper {
                session: "s1".into()
            }))
        );
        assert_eq!(writer("x").map_err(|r| r.0), Err(StatusCode::UNAUTHORIZED));
        // A web page holding an issued token is still refused.
        assert_eq!(
            refusal(
                rule,
                &post,
                &headers(&[
                    host,
                    json,
                    ("authorization", "Bearer w"),
                    ("origin", "https://evil.example")
                ]),
                Some("t"),
                None,
                &issued,
            )
            .map_err(|r| r.0),
            Err(StatusCode::FORBIDDEN)
        );
    }

    /// A clock that moves only when a wait pauses on it, by the pause's step, until
    /// it reaches `stop`; there it runs `at_stop` once and stands still.
    pub(crate) struct Stepping {
        moved: StdMutex<Duration>,
        at_stop: StdMutex<Option<Box<dyn FnOnce() + Send>>>,
        stop: Option<Duration>,
        start: std::time::Instant,
    }

    impl Stepping {
        pub(crate) fn new(
            stop: Option<Duration>,
            at_stop: Option<Box<dyn FnOnce() + Send>>,
        ) -> Arc<Self> {
            Arc::new(Self {
                start: std::time::Instant::now(),
                moved: StdMutex::new(Duration::ZERO),
                stop,
                at_stop: StdMutex::new(at_stop),
            })
        }

        pub(crate) fn moved(&self) -> Duration {
            *self.moved.lock().unwrap()
        }

        /// Moves the clock on by `by`, as time passing outside any store wait.
        fn advance(&self, by: Duration) {
            *self.moved.lock().unwrap() += by;
        }
    }

    impl WaitClock for Stepping {
        fn now(&self) -> std::time::Instant {
            self.start + self.moved()
        }

        fn pause(&self, step: Duration) {
            let stopped = {
                let mut moved = self.moved.lock().unwrap();
                *moved = self
                    .stop
                    .map_or(*moved + step, |stop| (*moved + step).min(stop));
                Some(*moved) == self.stop
            };
            if stopped && let Some(at_stop) = self.at_stop.lock().unwrap().take() {
                at_stop();
            }
            std::thread::yield_now();
        }
    }

    /// A daemon with a database file, and a session record a trigger started, whose
    /// events lead back to the firing at position 7.
    pub(crate) fn with_started(
        label: &str,
    ) -> (crate::TempDir, DaemonState, vapor_proto::TaskRecord) {
        let dir = crate::TempDir::new(&format!("vapord-deadline-{label}"));
        let state = DaemonState::load_or_new(
            vapor_core::RoutingPolicy::default(),
            Some(dir.join("pool.json")),
            None,
        )
        .unwrap();
        let task: vapor_proto::TaskRecord = serde_json::from_value(serde_json::json!({
            "id": format!("{}{label}", crate::trigger_runs::SESSION_PREFIX),
            "prompt": "p", "title": "t", "provider": "claude", "cwd": "/", "project": "p",
            "rex_session": "s", "rex_window": null, "rex_block": null, "account_id": null,
            "session_id": null, "pid": null, "state": "working", "headline": "Working",
            "created_at_secs": 1, "updated_at_secs": 1, "host_id": state.host_id().0,
            "facets": { crate::tasks::TRIGGER_FACET: {"cause": 7, "depth": 1} },
        }))
        .unwrap();
        state.vapor_store().unwrap().upsert_task(&task).unwrap();
        (dir, state, task)
    }

    /// Another process holds `vapor.db`'s write lock, and other store work holds the
    /// store's lock while it waits on it. Returns once the store's lock is held. The
    /// other work waits on SQLite's own busy timeout, five seconds of wall time, as
    /// it does in the daemon: the caller rolls the other process back well before.
    pub(crate) fn hold_store(
        state: &DaemonState,
        dir: &std::path::Path,
        task: &vapor_proto::TaskRecord,
    ) -> (
        rusqlite::Connection,
        std::thread::JoinHandle<Result<(), String>>,
    ) {
        let other = vapor_store::sqlite_ffi::open_raw_for_tests(dir.join("vapor.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let db = state.vapor_store().unwrap();
        let writer = {
            let (db, task) = (db.clone(), task.clone());
            std::thread::spawn(move || db.upsert_task(&task))
        };
        // The store answers a lookup with no time to wait only while its lock is free.
        let spent = Deadline::system(Duration::ZERO);
        while db.get_task_until("probe", &spent).is_ok() {
            std::thread::yield_now();
        }
        (other, writer)
    }

    fn cause_at(state: &DaemonState, seq: u64) -> Option<u64> {
        let page = state
            .vapor_store()
            .unwrap()
            .events_after("", seq - 1, 1, &EventFilter::default())
            .unwrap();
        page.events
            .into_iter()
            .find(|e| e.seq == seq)
            .unwrap()
            .cause
    }

    /// Records a session update the way a broadcast does, with a fresh deadline.
    fn record(state: &DaemonState, task: vapor_proto::TaskRecord) -> Option<u64> {
        let deadline = state.event_log().deadline();
        let event = PoolEvent::TaskUpdated(task);
        record_with(state, &event, Origin::INTERNAL, None, None, true, &deadline)
    }

    /// Returns once an emit has reached the wait `name`. It has not read the clock
    /// for its deadline yet, whether or not it is blocked there already.
    fn held_at(state: &DaemonState, name: &str) {
        while !state.event_log().waits.lock().unwrap().contains(&name) {
            std::thread::yield_now();
        }
    }

    fn granted(state: &DaemonState) -> Vec<Duration> {
        state.event_log().granted.lock().unwrap().clone()
    }

    // spec[verify timeline.approval.shown]
    #[test]
    fn concurrent_approval_and_exit_publish_in_history_order() {
        use serde_json::{Value, json};
        use std::sync::Barrier;
        use std::sync::atomic::AtomicBool;
        use std::time::Instant;
        use vapor_proto::{ApprovalState, WithdrawalEvent};

        // Hold the first writer between updating history and appending its event.
        // The second can reach the publication queue but must not pass the first.
        struct FirstAppend(AtomicBool, Barrier);
        impl WaitClock for FirstAppend {
            fn now(&self) -> Instant {
                if !self.0.swap(true, Ordering::SeqCst) {
                    self.1.wait();
                    self.1.wait();
                }
                Instant::now()
            }
            fn pause(&self, _: Duration) {
                std::thread::yield_now();
            }
        }

        let fixture: Value =
            serde_json::from_str(include_str!("../../vapor-proto/fixtures/v1.json")).unwrap();
        let mut end = fixture["pool_events"]["session_ended"].clone();
        let PoolEvent::ApprovalUpdated(mut request) =
            serde_json::from_value(fixture["pool_events"]["approval_updated"].clone()).unwrap()
        else {
            unreachable!()
        };
        end["session_id"] = json!(request.session_id);
        let end: PoolEvent = serde_json::from_value(end).unwrap();
        for result in [
            ApprovalState::Approved,
            ApprovalState::Answered,
            ApprovalState::Withdrawn,
            ApprovalState::Escalated,
        ] {
            let state = DaemonState::new(vapor_core::RoutingPolicy::default(), None, None);
            request.state = ApprovalState::Reviewing;
            request.withdrawn_on = None;
            state.emit_event(PoolEvent::ApprovalUpdated(request.clone()));
            let mut rx = state.subscribe();
            request.state = result;
            request.withdrawn_on =
                (result == ApprovalState::Withdrawn).then_some(WithdrawalEvent::OtherDialog);
            let report = PoolEvent::ApprovalUpdated(request.clone());
            let (first, second) = if result == ApprovalState::Escalated {
                (report, end.clone())
            } else {
                (end.clone(), report)
            };
            let clock = Arc::new(FirstAppend(AtomicBool::new(false), Barrier::new(2)));
            state.set_event_clock(clock.clone());
            std::thread::scope(|scope| {
                let publish = |event| match event {
                    PoolEvent::SessionEnded { .. } => state.emit_event_as(
                        event,
                        Origin {
                            trust: vapor_events::Trust::Legacy,
                            ..Origin::INTERNAL
                        },
                    ),
                    _ => {
                        state.emit_report(event, "wrapper-result").unwrap();
                    }
                };
                let a = scope.spawn(move || publish(first));
                clock.1.wait();
                state.event_log().waits.lock().unwrap().clear();
                let b = scope.spawn(move || publish(second));
                while !b.is_finished()
                    && !state
                        .event_log()
                        .waits
                        .lock()
                        .unwrap()
                        .contains(&"approval order")
                {
                    std::thread::yield_now();
                }
                clock.1.wait();
                a.join().unwrap();
                b.join().unwrap();
            });
            let mut live = Vec::new();
            while let Ok(event) = rx.try_recv() {
                if let PoolEvent::ApprovalUpdated(row) = event {
                    live.push(row);
                }
            }
            let history = state.session_approvals(&request.session_id.0).unwrap();
            assert_eq!(live.len(), 2);
            assert_eq!(live.last(), history.last(), "{result:?}");
            let inferred = usize::from(result == ApprovalState::Escalated);
            assert_eq!(
                live[inferred].withdrawn_on,
                Some(WithdrawalEvent::SessionEnded)
            );
            assert_eq!(live[1 - inferred], request);
        }
    }

    // An event about a session a trigger started: the lookup of its origin waits 40 ms
    // on the store, and the append gets the 10 ms that leaves, not 50 more.
    #[test]
    fn the_lookup_and_the_append_share_one_deadline() {
        let (dir, state, task) = with_started("forty");
        let (other, writer) = hold_store(&state, &dir, &task);
        let other = StdMutex::new(Some(other));
        let release: Box<dyn FnOnce() + Send> = Box::new(move || {
            let other = other.lock().unwrap().take().unwrap();
            other.execute_batch("ROLLBACK").unwrap();
        });
        let clock = Stepping::new(Some(Duration::from_millis(40)), Some(release));
        state.set_event_clock(clock.clone());
        let seq = record(&state, task);
        writer.join().unwrap().unwrap();
        assert_eq!(clock.moved(), Duration::from_millis(40));
        assert_eq!(granted(&state), vec![Duration::from_millis(10)]);
        assert_eq!(cause_at(&state, seq.unwrap()), Some(7));
        assert_eq!(state.event_log().lost().0, 0);
    }

    // The lookup waits out the whole deadline: the append is not tried, and the
    // event counts as lost once.
    #[test]
    fn a_lookup_that_uses_the_whole_deadline_skips_the_append() {
        let (dir, state, task) = with_started("whole");
        let head = state.vapor_store().unwrap().event_head().unwrap();
        let (other, writer) = hold_store(&state, &dir, &task);
        let clock = Stepping::new(None, None);
        state.set_event_clock(clock.clone());
        let seq = record(&state, task);
        assert_eq!(clock.moved(), APPEND_BUSY);
        other.execute_batch("ROLLBACK").unwrap();
        writer.join().unwrap().unwrap();
        assert_eq!(seq, None);
        assert_eq!(granted(&state), vec![Duration::ZERO]);
        assert_eq!(state.event_log().lost().0, 1);
        assert_eq!(state.vapor_store().unwrap().event_head().unwrap(), head);
    }

    // With the store free, the lookup takes none of the deadline and the append gets
    // all of it, for an event about a started session and for any other.
    #[test]
    fn a_free_store_gives_the_append_the_whole_deadline() {
        let (_dir, state, task) = with_started("free");
        state.set_event_clock(Stepping::new(Some(Duration::ZERO), None));
        let seq = record(&state, task);
        record_harness_removed(&state, &AccountId("claude:work".into()));
        assert_eq!(granted(&state), vec![APPEND_BUSY, APPEND_BUSY]);
        assert_eq!(cause_at(&state, seq.unwrap()), Some(7));
        assert_eq!(state.event_log().lost().0, 0);
    }

    // The same through `emit_event`, the path a wrapper's v1 emit and the relay
    // take: the lookup of a started session's origin waits 40 ms on the store, and
    // the append gets the 10 ms that leaves.
    #[test]
    fn an_emitted_event_shares_one_deadline_between_lookup_and_append() {
        let (dir, state, task) = with_started("emitted");
        let (other, writer) = hold_store(&state, &dir, &task);
        let other = StdMutex::new(Some(other));
        let release: Box<dyn FnOnce() + Send> = Box::new(move || {
            let other = other.lock().unwrap().take().unwrap();
            other.execute_batch("ROLLBACK").unwrap();
        });
        let clock = Stepping::new(Some(Duration::from_millis(40)), Some(release));
        state.set_event_clock(clock.clone());
        state.emit_event(PoolEvent::TaskRemoved {
            task_id: task.id.clone(),
        });
        writer.join().unwrap().unwrap();
        assert_eq!(clock.moved(), Duration::from_millis(40));
        assert_eq!(granted(&state), vec![Duration::from_millis(10)]);
        let head = state.vapor_store().unwrap().event_head().unwrap();
        assert_eq!(cause_at(&state, head), Some(7));
    }

    // A session update waits more than 50 ms behind another publish for its place
    // in the publish order. That wait is not the log's: the append still gets the
    // whole deadline, and the event is recorded.
    #[test]
    fn a_wait_for_the_publish_order_does_not_spend_the_deadline() {
        let (_dir, state, task) = with_started("ordered");
        let head = state.vapor_store().unwrap().event_head().unwrap();
        let clock = Stepping::new(None, None);
        state.set_event_clock(clock.clone());
        let order = state.event_log().order.lock().unwrap();
        let emitter = {
            let state = state.clone();
            std::thread::spawn(move || state.emit_event(PoolEvent::TaskUpdated(task)))
        };
        held_at(&state, "order");
        clock.advance(Duration::from_millis(60));
        drop(order);
        emitter.join().unwrap();
        assert_eq!(granted(&state), vec![APPEND_BUSY]);
        assert_eq!(state.event_log().lost().0, 0);
        assert!(state.vapor_store().unwrap().event_head().unwrap() > head);
    }

    // A wrapper report waits more than 50 ms for the session table, which a save of
    // it holds while `vapor.db` is busy. That wait is not the log's: the append still
    // gets the whole deadline, and the event is recorded.
    #[test]
    fn a_wait_for_the_session_table_does_not_spend_the_deadline() {
        let (_dir, state, _) = with_started("table");
        let head = state.vapor_store().unwrap().event_head().unwrap();
        let clock = Stepping::new(None, None);
        state.set_event_clock(clock.clone());
        let table = state.hold_tasks();
        let emitter = {
            let state = state.clone();
            std::thread::spawn(move || {
                let started = PoolEvent::SessionStarted {
                    session_id: vapor_proto::SessionId("table".into()),
                    account_id: AccountId("claude:a".into()),
                    provider: vapor_proto::ProviderKind::Claude,
                    cwd: "/w".into(),
                    started_at_secs: 1,
                };
                state.emit_report(started, "report/table/r1").unwrap()
            })
        };
        held_at(&state, "tasks");
        clock.advance(Duration::from_millis(60));
        drop(table);
        let (seq, _) = emitter.join().unwrap();
        assert_eq!(granted(&state), vec![APPEND_BUSY]);
        assert!(seq.is_some_and(|seq| seq > head));
    }
}
