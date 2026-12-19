// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Attention: one program at a time holds the person's attention at this host.
//!
//! A program asks with a purpose and an urgency and waits in one line. The head of
//! the line is granted when no one holds the attention and presence allows, and the
//! answer says how the holder may show itself: `front`, `no_focus`, or `behind`. A
//! hold ends on release, when its time runs out, or when its process or session
//! exits; a waiting request ends when its program stops asking about it.
//!
//! [`Line`] holds the rules with time passed in. The routes and a small driver that
//! wakes on presence changes and on the clock sit around it. Like `/v2/presence`, the
//! routes are mounted only on the Unix socket and the loopback listener.

use std::collections::VecDeque;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Path, State as AxumState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde_json::json;
use tokio::sync::watch;
use vapor_events::Timestamp;
use vapor_events::attention::{
    ABANDONED_AFTER_MS, Answer, Ask, DEFAULT_HOLD_SECS, Ending, Line as LineView, Listed,
    MAX_HOLD_SECS, MAX_WAIT_SECS, Presentation, Purpose, Standing, TYPING_LIMIT_MS,
};
use vapor_events::presence::State as Presence;

use crate::state::DaemonState;
use crate::tokens::Writer;

/// How many ended requests the line remembers, so a late question about one is
/// answered with how it ended.
const REMEMBER_ENDED: usize = 64;
/// How often the driver looks at the line while someone waits or holds.
const STEP_EVERY: Duration = Duration::from_millis(250);
/// The most requests one line keeps waiting.
const MAX_WAITING: usize = 64;

/// What ends a hold besides release and time: the process or session behind it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Holder {
    pub pid: Option<u32>,
    pub session: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Request {
    id: String,
    purpose: Purpose,
    urgent: bool,
    now: bool,
    hold_ms: u64,
    holder: Holder,
    arrived: u64,
    seq: u64,
    /// The waiting request ends as abandoned after this.
    asked_until: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Held {
    request: Request,
    presentation: Presentation,
    granted: u64,
    expires: u64,
}

/// The line of attention requests at one host, with time passed in.
#[derive(Debug, Default)]
pub(crate) struct Line {
    waiting: Vec<Request>,
    held: Option<Held>,
    ended: VecDeque<(Request, Ending)>,
    next_seq: u64,
    /// When the head of the line began waiting for a typing pause.
    typing_since: Option<(String, u64)>,
}

/// A request the line refused.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    Bad(String),
    Unknown,
    Full,
    /// A session asked about, or released, another session's request.
    NotYours,
}

impl Holder {
    /// A session may touch only its own requests; the person may touch any.
    fn may_touch(&self, request: &Request) -> bool {
        self.session.is_none() || self.session == request.holder.session
    }
}

impl Line {
    /// Adds a request, or asks about one already made: a waiting request keeps its
    /// place and a held one is extended. Returns the request's id.
    // spec[impl person.attention.request]
    // spec[impl person.attention.renew]
    pub(crate) fn ask(
        &mut self,
        ask: &Ask,
        holder: Holder,
        fresh_id: impl FnOnce() -> String,
        now: u64,
    ) -> Result<String, Refusal> {
        let hold = ask.hold_secs.unwrap_or(DEFAULT_HOLD_SECS);
        if !(1..=MAX_HOLD_SECS).contains(&hold) {
            return Err(Refusal::Bad(format!(
                "hold_secs is a whole number of seconds from 1 to {MAX_HOLD_SECS}"
            )));
        }
        let wait = ask.wait_secs.unwrap_or(0);
        if wait > MAX_WAIT_SECS {
            return Err(Refusal::Bad(format!(
                "wait_secs is a whole number of seconds from 0 to {MAX_WAIT_SECS}"
            )));
        }
        let asked_until = now + wait * 1000 + ABANDONED_AFTER_MS;
        if let Some(id) = &ask.id {
            if !self.request(id).is_none_or(|r| holder.may_touch(r)) {
                return Err(Refusal::NotYours);
            }
            if let Some(request) = self.waiting.iter_mut().find(|r| &r.id == id) {
                request.asked_until = request.asked_until.max(asked_until);
                return Ok(id.clone());
            }
            if let Some(held) = self.held.as_mut().filter(|h| &h.request.id == id) {
                let hold_ms = ask.hold_secs.map_or(held.request.hold_ms, |s| s * 1000);
                held.expires = held.expires.max(now + hold_ms);
                return Ok(id.clone());
            }
            if self.ended.iter().any(|(r, _)| &r.id == id) {
                return Ok(id.clone());
            }
            return Err(Refusal::Unknown);
        }
        let Some(purpose) = ask.purpose else {
            return Err(Refusal::Bad(
                "name a purpose: window, question, or approval".into(),
            ));
        };
        if self.waiting.len() >= MAX_WAITING {
            return Err(Refusal::Full);
        }
        let id = fresh_id();
        self.next_seq += 1;
        self.waiting.push(Request {
            id: id.clone(),
            purpose,
            urgent: ask.urgent,
            now: ask.now,
            hold_ms: hold * 1000,
            holder,
            arrived: now,
            seq: self.next_seq,
            asked_until,
        });
        Ok(id)
    }

    /// Ends a request, waiting or held. Returns whether it was open.
    /// A request waiting, held, or recently ended.
    fn request(&self, id: &str) -> Option<&Request> {
        self.waiting
            .iter()
            .find(|r| r.id == id)
            .or(self
                .held
                .as_ref()
                .map(|h| &h.request)
                .filter(|r| r.id == id))
            .or(self.ended.iter().map(|(r, _)| r).find(|r| r.id == id))
    }

    /// Whether a question from `asker` (its session, or `None` for the person's own
    /// programs) would interrupt someone else's turn. A session's own turn never
    /// quiets its questions. Without a session, only a `question` turn can be the
    /// asker's own: a window or an approval held by another program quiets it.
    // spec[impl person.ask.quiet-when-held]
    pub(crate) fn busy_for(&self, asker: Option<&str>) -> bool {
        self.held.as_ref().is_some_and(|h| {
            let own = h.request.holder.session.as_deref() == asker
                && (asker.is_some() || h.request.purpose == Purpose::Question);
            !own
        })
    }

    pub(crate) fn release_by(&mut self, id: &str, caller: &Holder) -> Result<bool, Refusal> {
        if !self.request(id).is_none_or(|r| caller.may_touch(r)) {
            return Err(Refusal::NotYours);
        }
        self.release(id)
    }

    pub(crate) fn release(&mut self, id: &str) -> Result<bool, Refusal> {
        if self.held.as_ref().is_some_and(|h| h.request.id == id) {
            let held = self.held.take().expect("checked");
            self.end(held.request, Ending::Released);
            return Ok(true);
        }
        if let Some(at) = self.waiting.iter().position(|r| r.id == id) {
            let request = self.waiting.remove(at);
            self.end(request, Ending::Released);
            return Ok(true);
        }
        if self.ended.iter().any(|(r, _)| r.id == id) {
            return Ok(false);
        }
        Err(Refusal::Unknown)
    }

    fn end(&mut self, request: Request, how: Ending) {
        if self
            .typing_since
            .as_ref()
            .is_some_and(|(id, _)| *id == request.id)
        {
            self.typing_since = None;
        }
        self.ended.push_back((request, how));
        while self.ended.len() > REMEMBER_ENDED {
            self.ended.pop_front();
        }
    }

    /// Urgent requests first, then by arrival.
    // spec[impl person.attention.order]
    fn head(&self) -> Option<usize> {
        self.waiting
            .iter()
            .enumerate()
            .min_by_key(|(_, r)| (!r.urgent, r.seq))
            .map(|(at, _)| at)
    }

    /// Ends what has ended and grants the head of the line when presence allows.
    /// Returns whether anything changed.
    // spec[impl person.attention.one-holder]
    // spec[impl person.attention.ends]
    // spec[impl person.attention.abandoned]
    pub(crate) fn step(
        &mut self,
        now: u64,
        presence: Presence,
        alive: &dyn Fn(&Holder) -> bool,
    ) -> bool {
        let mut changed = false;
        if let Some(held) = self.held.take() {
            if held.expires <= now {
                self.end(held.request, Ending::Expired);
                changed = true;
            } else if !alive(&held.request.holder) {
                self.end(held.request, Ending::HolderExited);
                changed = true;
            } else {
                self.held = Some(held);
            }
        }
        let mut kept = Vec::with_capacity(self.waiting.len());
        for request in std::mem::take(&mut self.waiting) {
            if request.asked_until < now {
                self.end(request, Ending::Abandoned);
                changed = true;
            } else if !alive(&request.holder) {
                self.end(request, Ending::HolderExited);
                changed = true;
            } else {
                kept.push(request);
            }
        }
        self.waiting = kept;
        if self.held.is_some() {
            return changed;
        }
        let Some(at) = self.head() else {
            self.typing_since = None;
            return changed;
        };
        let head = &self.waiting[at];
        if presence != Presence::Typing || head.urgent || head.now {
            self.typing_since = None;
        } else if self
            .typing_since
            .as_ref()
            .is_none_or(|(id, _)| *id != head.id)
        {
            self.typing_since = Some((head.id.clone(), now));
        }
        let typed_for = self
            .typing_since
            .as_ref()
            .map_or(0, |(_, since)| now.saturating_sub(*since));
        let Some(presentation) = decide(presence, head.urgent || head.now, typed_for) else {
            return changed;
        };
        let request = self.waiting.remove(at);
        self.typing_since = None;
        self.held = Some(Held {
            expires: now + request.hold_ms,
            request,
            presentation,
            granted: now,
        });
        true
    }

    /// How one request stands.
    pub(crate) fn answer(&self, id: &str, presence: Presence) -> Option<Answer> {
        let base = |r: &Request, state| Answer {
            id: r.id.clone(),
            purpose: r.purpose,
            state,
            presentation: None,
            ahead: 0,
            presence,
            expires_at: None,
            ended: None,
        };
        if let Some(held) = self.held.as_ref().filter(|h| h.request.id == id) {
            return Some(Answer {
                presentation: Some(held.presentation),
                expires_at: Some(Timestamp::from_millis(held.expires)),
                ..base(&held.request, Standing::Held)
            });
        }
        if let Some(request) = self.waiting.iter().find(|r| r.id == id) {
            let key = (!request.urgent, request.seq);
            let ahead = self
                .waiting
                .iter()
                .filter(|r| (!r.urgent, r.seq) < key)
                .count()
                + usize::from(self.held.is_some());
            return Some(Answer {
                ahead: u32::try_from(ahead).unwrap_or(u32::MAX),
                ..base(request, Standing::Waiting)
            });
        }
        self.ended
            .iter()
            .rev()
            .find(|(r, _)| r.id == id)
            .map(|(r, how)| Answer {
                ended: Some(*how),
                ..base(r, Standing::Ended)
            })
    }

    /// The holder and the line, in the order they would be granted.
    pub(crate) fn view(&self, presence: Presence) -> LineView {
        let listed = |r: &Request| Listed {
            id: r.id.clone(),
            purpose: r.purpose,
            urgent: r.urgent,
            session: r.holder.session.clone(),
            since: Timestamp::from_millis(r.arrived),
            presentation: None,
            expires_at: None,
        };
        let mut waiting: Vec<&Request> = self.waiting.iter().collect();
        waiting.sort_by_key(|r| (!r.urgent, r.seq));
        LineView {
            presence,
            holder: self.held.as_ref().map(|h| Listed {
                since: Timestamp::from_millis(h.granted),
                presentation: Some(h.presentation),
                expires_at: Some(Timestamp::from_millis(h.expires)),
                ..listed(&h.request)
            }),
            waiting: waiting.into_iter().map(listed).collect(),
        }
    }

    fn busy(&self) -> bool {
        self.held.is_some() || !self.waiting.is_empty()
    }
}

/// How the head of the line may show itself, or `None` while it must wait.
// spec[impl person.attention.away]
// spec[impl person.attention.call]
// spec[impl person.attention.watching]
// spec[impl person.attention.typing]
// spec[impl person.attention.override]
// spec[impl person.attention.unknown]
pub(crate) fn decide(
    presence: Presence,
    overrides: bool,
    typed_for_ms: u64,
) -> Option<Presentation> {
    if overrides {
        return Some(Presentation::Front);
    }
    match presence {
        Presence::Away => None,
        Presence::OnCall | Presence::Sharing => Some(Presentation::Behind),
        Presence::Watching => Some(Presentation::NoFocus),
        Presence::Typing if typed_for_ms >= TYPING_LIMIT_MS => Some(Presentation::NoFocus),
        Presence::Typing => None,
        Presence::Unknown | Presence::Idle | Presence::Available => Some(Presentation::Front),
    }
}

/// The line and a counter that wakes requests waiting for their turn.
#[derive(Debug)]
pub(crate) struct AttentionNotes {
    line: StdMutex<Line>,
    changed: watch::Sender<u64>,
    started: std::sync::atomic::AtomicBool,
}

impl Default for AttentionNotes {
    fn default() -> Self {
        Self {
            line: StdMutex::default(),
            changed: watch::Sender::new(0),
            started: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl AttentionNotes {
    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, Line> {
        self.line.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn presence(state: &DaemonState) -> Presence {
    state.presence().follow().borrow().state
}

/// Whether the process or session behind a request still runs.
fn alive(state: &DaemonState, holder: &Holder) -> bool {
    if let Some(pid) = holder.pid
        && vapor_os::process::is_alive(pid) == Some(false)
    {
        return false;
    }
    if let Some(session) = &holder.session {
        let task = state.get_task(session).or_else(|| {
            state
                .task_id_for_session(session)
                .and_then(|id| state.get_task(&id))
        });
        // A session the daemon cannot find is unknown, not exited: the pid and the
        // hold's expiry still end it.
        return task.is_none_or(|t| {
            !matches!(
                t.state,
                vapor_proto::TaskState::Exited | vapor_proto::TaskState::Failed
            )
        });
    }
    true
}

/// Steps the line once with the live presence and clock.
fn step(state: &DaemonState) {
    let notes = state.attention();
    let presence = presence(state);
    let check = |holder: &Holder| alive(state, holder);
    let changed = notes.lock().step(now_ms(), presence, &check);
    if changed {
        notes.bump();
    }
}

/// Starts the driver once per daemon: it steps the line when presence changes, when
/// a request arrives, and on a short clock while anyone waits or holds.
pub(crate) fn start(state: &DaemonState) {
    let notes = state.attention();
    if notes
        .started
        .swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    let state = state.clone();
    crate::spawn_background(async move {
        let mut presence = state.presence().follow();
        let mut changed = state.attention().changed.subscribe();
        let mut closing = state.event_log().closing();
        loop {
            let busy = state.attention().lock().busy();
            let every = if busy {
                STEP_EVERY
            } else {
                Duration::from_secs(3600)
            };
            tokio::select! {
                _ = presence.changed() => {}
                _ = changed.changed() => {}
                _ = tokio::time::sleep(every) => {}
                _ = closing.wait_for(|c| *c) => return,
            }
            step(&state);
        }
    });
}

/// `POST /v2/attention`, `GET /v2/attention`, and `POST /v2/attention/{id}/release`,
/// for local listeners only.
// spec[impl person.attention.stays-on-host]
pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/attention", get(list).post(take))
        .route("/attention/{id}/release", post(release))
}

fn refused(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn refusal(refusal: Refusal) -> Response {
    match refusal {
        Refusal::Bad(message) => refused(StatusCode::BAD_REQUEST, message),
        Refusal::Unknown => refused(StatusCode::NOT_FOUND, "no such attention request"),
        Refusal::Full => refused(
            StatusCode::TOO_MANY_REQUESTS,
            "too many programs are waiting for the person's attention",
        ),
        Refusal::NotYours => refused(
            StatusCode::FORBIDDEN,
            "this attention request belongs to another session",
        ),
    }
}

fn attention_id() -> String {
    vapor_store::notifications::fresh_id()
        .map(|id| id.replacen("ntf_", "att_", 1))
        .unwrap_or_else(|_| format!("att_{:016x}", now_ms()))
}

/// Who asks. None for a wrapper token, which reports its session's lifecycle and never asks.
fn holder_of(
    state: &DaemonState,
    writer: Option<&Writer>,
    pid: Option<u32>,
    named: Option<&str>,
) -> Option<Holder> {
    let session = match writer {
        Some(Writer::Session { session }) => Some(session.clone()),
        Some(Writer::Wrapper { .. }) => return None,
        _ => named.map(str::to_owned),
    };
    let session = session.map(|named| {
        if state.get_task(&named).is_some() {
            named
        } else {
            state.task_id_for_session(&named).unwrap_or(named)
        }
    });
    Some(Holder { pid, session })
}

async fn take(
    AxumState(state): AxumState<DaemonState>,
    writer: Option<Extension<Writer>>,
    bytes: Bytes,
) -> Response {
    let ask: Ask = match serde_json::from_slice(&bytes) {
        Ok(ask) => ask,
        Err(err) => {
            return refused(
                StatusCode::BAD_REQUEST,
                format!("bad attention request: {err}"),
            );
        }
    };
    let holder = match holder_of(
        &state,
        writer.as_ref().map(|e| &e.0),
        ask.pid,
        ask.session.as_deref(),
    ) {
        Some(holder) => holder,
        None => {
            return refused(
                StatusCode::FORBIDDEN,
                "a wrapper token reports its session's lifecycle; it does not ask for attention",
            );
        }
    };
    let notes = state.attention();
    let mut changed = notes.changed.subscribe();
    let id = match notes.lock().ask(&ask, holder, attention_id, now_ms()) {
        Ok(id) => id,
        Err(err) => return refusal(err),
    };
    notes.bump();
    step(&state);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(ask.wait_secs.unwrap_or(0));
    let mut closing = state.event_log().closing();
    loop {
        changed.borrow_and_update();
        let Some(answer) = notes.lock().answer(&id, presence(&state)) else {
            return refusal(Refusal::Unknown);
        };
        if answer.state != Standing::Waiting || tokio::time::Instant::now() >= deadline {
            return Json(answer).into_response();
        }
        tokio::select! {
            _ = changed.changed() => {}
            _ = tokio::time::sleep_until(deadline) => {}
            _ = closing.wait_for(|c| *c) => return Json(answer).into_response(),
        }
    }
}

async fn release(
    AxumState(state): AxumState<DaemonState>,
    writer: Option<Extension<Writer>>,
    Path(id): Path<String>,
) -> Response {
    let Some(caller) = holder_of(&state, writer.as_ref().map(|e| &e.0), None, None) else {
        return refused(
            StatusCode::FORBIDDEN,
            "a wrapper token reports its session's lifecycle; it does not release attention",
        );
    };
    let notes = state.attention();
    let released = notes.lock().release_by(&id, &caller);
    match released {
        Ok(changed) => {
            if changed {
                notes.bump();
                step(&state);
            }
            match notes.lock().answer(&id, presence(&state)) {
                Some(answer) => Json(answer).into_response(),
                None => refusal(Refusal::Unknown),
            }
        }
        Err(err) => refusal(err),
    }
}

async fn list(AxumState(state): AxumState<DaemonState>) -> Response {
    step(&state);
    Json(state.attention().lock().view(presence(&state))).into_response()
}

#[cfg(test)]
mod tests;
