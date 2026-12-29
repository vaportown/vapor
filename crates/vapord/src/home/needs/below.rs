// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.first] What one session asks, for the rows that its wrapper keeps below the client.
//!
//! This is the session's part of the queue, without what its client shows itself. An answer from
//! there takes the path of one from Vapor's own screen. Only the process that runs the session
//! may use these routes, because a program inside it could answer its own question.

use super::menus::wrapper;
use super::{
    Need, NeedKind, No, Refusal, Reply, changed, failed, find, in_order, kind, need, reply, touch,
    wire,
};
use crate::events_v2::HostRule;
use crate::home::{actions, carry_out, missions};
use crate::http::Peer;
use crate::state::DaemonState;
use crate::tokens::Writer;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::{Instant, sleep_until, timeout_at};
use vapor_proto::below::{Act, Asks, HOLD_SECS, Read};
use vapor_proto::home::{HomeReply, HomeRequest};
use vapor_proto::session_approval::valid_instance;
use vapor_proto::settings::Setting;
use vapor_store::locks::{Mutex, MutexGuard};
use vapor_store::notifications::NotificationRow;

/// A wrapper asks again as soon as it has its answer. Its rows still count until then.
const GAP: Duration = Duration::from_secs(3);
/// The person comes to a session to answer this. Later, what they type is for the agent.
const FRESH: Duration = Duration::from_secs(10);
/// While changes keep arriving, a held request looks no more often than this.
const PACE: Duration = Duration::from_millis(50);

/// What the wrappers show, and the questions that the person came from. A daemon that restarts
/// has neither.
#[derive(Default)]
pub(super) struct Below(Mutex<Sessions>);

/// Both maps are by session record.
#[derive(Default)]
struct Sessions {
    /// Numbers the requests.
    last: u64,
    rows: HashMap<String, Rows>,
    opened: HashMap<String, (String, Instant)>,
}

/// What a wrapper shows, according to its newest request.
struct Rows {
    request: u64,
    needs: Vec<String>,
    ended: Option<Instant>,
}

impl Rows {
    fn count(&self) -> bool {
        self.ended.is_none_or(|at| at.elapsed() < GAP)
    }
}

impl Below {
    fn lock(&self) -> MutexGuard<'_, Sessions> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether this question stands below the client of its session.
    pub(super) fn shows(&self, session: &str, need: &str) -> bool {
        let sessions = self.lock();
        let rows = sessions.rows.get(session).filter(|rows| rows.count());
        rows.is_some_and(|rows| rows.needs.iter().any(|id| id == need))
    }

    fn hold<'a>(&'a self, session: &'a str, needs: Vec<String>) -> Held<'a> {
        let mut sessions = self.lock();
        sessions.rows.retain(|_, rows| rows.count());
        sessions.last += 1;
        let request = sessions.last;
        let rows = Rows {
            request,
            needs,
            ended: None,
        };
        sessions.rows.insert(session.to_owned(), rows);
        Held {
            below: self,
            session,
            request,
        }
    }

    fn came(&self, session: &str, need: String) {
        let mut sessions = self.lock();
        sessions.opened.retain(|_, (_, at)| at.elapsed() < FRESH);
        let now = Instant::now();
        sessions.opened.insert(session.to_owned(), (need, now));
    }
}

/// An open request.
struct Held<'a> {
    below: &'a Below,
    session: &'a str,
    request: u64,
}

impl Held<'_> {
    /// Which of these the person came from. Only one request hears it, and only once.
    fn opened(&self, needs: &[Need]) -> Option<String> {
        let mut sessions = self.below.lock();
        if sessions.rows.get(self.session)?.request != self.request {
            return None;
        }
        let (id, at) = sessions.opened.get(self.session)?;
        if at.elapsed() >= FRESH || !needs.iter().any(|need| need.id == *id) {
            return None;
        }
        sessions.opened.remove(self.session).map(|(id, _)| id)
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        if let Some(rows) = self.below.lock().rows.get_mut(self.session)
            && rows.request == self.request
        {
            rows.ended = Some(Instant::now());
        }
    }
}

/// `POST /v2/question/below`: a wrapper says what it has, and hears when there is something
/// else. A wrapper takes 404 for an earlier daemon, so nothing here answers with it.
pub(crate) async fn read(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    body: Bytes,
) -> Result<Json<Asks>, StatusCode> {
    let session = caller(&state, &writer, &rule, peer, &body).await?;
    let Read { have, shows, .. } =
        serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let until = Instant::now() + Duration::from_secs(HOLD_SECS);
    let mut changes = state.home_signal().subscribe();
    let mut closing = state.event_log().closing();
    let held = state.notifications().menus.below.hold(&session, shows);
    loop {
        // Before it reads, so that a change during the read brings it back here.
        changes.borrow_and_update();
        let looked = Instant::now();
        let over = looked >= until;
        let (reader, id) = (state.clone(), session.clone());
        let needs = crate::blocking::run(move || list(&reader, &id)).await;
        if let Some(needs) = needs.ok().flatten() {
            let version = version(&needs);
            let opened = held.opened(&needs);
            if over || opened.is_some() || have != Some(version) {
                return Ok(Json(Asks {
                    version,
                    needs,
                    opened,
                }));
            }
        } else {
            // [queue.changed] No question is gone because the store can't be read.
            state.notifications().retry_read();
            if over || have.is_none() {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
        }
        let next = async {
            let _ = changes.changed().await;
            sleep_until(looked + PACE).await;
        };
        tokio::select! {
            biased;
            _ = closing.wait_for(|closing| *closing) => {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            _ = timeout_at(until, next) => {}
        }
    }
}

/// `POST /v2/question/below/act`: what the person did with a question below the client.
pub(crate) async fn act(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    body: Bytes,
) -> Result<Json<HomeReply>, StatusCode> {
    let session = caller(&state, &writer, &rule, peer, &body).await?;
    let Act { request, .. } = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let (HomeRequest::Answer { need, .. } | HomeRequest::Later { need }) = &request else {
        return Err(StatusCode::FORBIDDEN);
    };
    let (reader, need) = (state.clone(), need.clone());
    let own = crate::blocking::run(move || own(&reader, &session, &need)).await;
    match own.ok().flatten() {
        Some(true) => Ok(Json(carry_out(&state, request).await)),
        Some(false) => Err(StatusCode::FORBIDDEN),
        None => Ok(Json(crate::home::reply(&state, Err(failed())))),
    }
}

/// Opens the session that asks this, and tells its wrapper that the person came to answer.
pub(crate) async fn open(state: &DaemonState, need: String, from: Option<String>) -> Reply {
    let session = if need.starts_with("native-") {
        let native = &state.notifications().menus.native;
        native.asker(&need).ok_or_else(changed)?
    } else {
        let refs = find(state, need.clone()).await?.content.refs;
        let none = || No::new(Refusal::Failed, "No session asked this.");
        refs.session.ok_or_else(none)?
    };
    let chat = missions::chat(state, session.clone()).await?;
    let opened = actions::open(state, chat, from).await?;
    if opened == HomeReply::Done {
        tell_wrapper(state, &session, need);
    }
    Ok(opened)
}

fn tell_wrapper(state: &DaemonState, session: &str, need: String) {
    state.notifications().menus.below.came(session, need);
    state.approval_controls().wake_question(session);
    touch(state);
}

/// The rest of a request can differ in another format.
#[derive(Deserialize)]
struct Head {
    format: u32,
    session_id: String,
    instance: String,
}

/// The session that the caller runs. Everybody else is refused.
async fn caller(
    state: &DaemonState,
    writer: &Writer,
    rule: &HostRule,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    body: &[u8],
) -> Result<String, StatusCode> {
    let head: Head = serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let here = matches!(rule, HostRule::Loopback(_) | HostRule::Socket);
    let own = matches!(writer, Writer::Wrapper { session } if *session == head.session_id);
    if !here || !own || !valid_instance(&head.instance) {
        return Err(StatusCode::FORBIDDEN);
    }
    let (reader, peer) = (state.clone(), peer.map(|p| p.0.0));
    let (session, _) = crate::blocking::run(move || wrapper(&reader, &head.session_id, peer))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::FORBIDDEN)?;
    if head.format != wire::FORMAT {
        return Err(StatusCode::UPGRADE_REQUIRED);
    }
    Ok(session)
}

/// In the order of the queue. `None` when the store can't be read.
fn list(state: &DaemonState, session: &str) -> Option<Vec<Need>> {
    if !crate::settings::is_on(state, Setting::SessionQuestions) {
        return Some(Vec::new());
    }
    let db = state.vapor_store().ok()?;
    let mut rows = db.session_needs(session).ok()?;
    rows.retain(|row| belongs(row, session));
    in_order(&mut rows);
    let mut needs = rows
        .iter()
        .filter_map(|row| need(state, Some(&db), row, None))
        .collect();
    let native = &state.notifications().menus.native;
    native.append(state, Some(session), &mut needs);
    Some(needs)
}

/// Whether this record is a question that stands below the client of `session`. One that Vapor
/// found on the client's own screen has no reply.
fn belongs(row: &NotificationRow, session: &str) -> bool {
    let content = &row.content;
    content.refs.session.as_deref() == Some(session)
        && content.counts()
        && matches!(
            kind(content.need),
            NeedKind::Question | NeedKind::Permission
        )
        && reply(content) != wire::Reply::Pane
}

/// Whether `session` may act on this. One that is gone passes, because the answer says so.
/// `None` when the store can't be read.
fn own(state: &DaemonState, session: &str, need: &str) -> Option<bool> {
    if need.starts_with("native-") {
        return Some(state.notifications().menus.native.below(need, session));
    }
    let row = state.vapor_store().ok()?.notification(need).ok()?;
    Some(row.is_none_or(|row| belongs(&row, session)))
}

/// Has no part that a restart changes.
fn version(needs: &[Need]) -> u64 {
    let hash = Sha256::digest(serde_json::to_vec(needs).unwrap_or_default());
    hash.first_chunk()
        .map_or(0, |start| u64::from_be_bytes(*start))
}

#[cfg(test)]
#[path = "below_tests.rs"]
mod tests;
