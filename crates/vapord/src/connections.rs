// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Stored connections are gone. What stays is the check that a request did not come
//! from inside a session, which private reads, answers in Needs you, and session starts
//! rely on. `checked_name_text` passes its text through until its callers let go of it.

use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::events_v2::Guard;
use crate::http::Peer;
use crate::state::DaemonState;
use crate::tokens::Writer;

impl DaemonState {
    pub(crate) async fn checked_name_text(&self, text: String) -> std::io::Result<String> {
        Ok(text)
    }
}

/// A refused request: its status and message.
pub(crate) struct Refused(StatusCode, String);

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<Refused> for (StatusCode, String) {
    fn from(refused: Refused) -> Self {
        (refused.0, refused.1)
    }
}

fn refuse(status: StatusCode, message: impl Into<String>) -> Refused {
    Refused(status, message.into())
}

/// The process ids of the session wrappers running on this host, as the daemon tracks
/// them.
fn wrapper_pids(state: &DaemonState) -> Vec<u32> {
    state
        .watched_tasks()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|t| t.pid)
        .collect()
}

/// Whether the wrapper of any session sent a request.
pub(crate) fn from_a_wrapper(state: &DaemonState, peer: Option<Peer>) -> bool {
    peer.is_none_or(|peer| wrapper_pids(state).into_iter().any(|pid| peer.is(pid)))
}

/// Refuses a request whose sending process descends from a running session's
/// wrapper. This attributes a request to a session; it does not prove the person sent
/// it.
pub(crate) fn not_from_a_session(state: &DaemonState, peer: Option<Peer>) -> Result<(), Refused> {
    // A request handed to the router in-process has no connection to look at.
    let Some(peer) = peer else { return Ok(()) };
    let wrappers = wrapper_pids(state);
    if wrappers.is_empty() {
        return Ok(());
    }
    let pid = match peer {
        Peer::Process(pid) => Some(pid),
        Peer::Tcp { server, client } => vapor_os::peer::loopback_client_pid(server, client),
        Peer::Unknown => None,
    };
    match pid.and_then(|pid| vapor_os::peer::descends_from(pid, &wrappers)) {
        Some(false) => Ok(()),
        Some(true) => Err(refuse(
            StatusCode::FORBIDDEN,
            "only the person at this computer can do this, not from inside a session",
        )),
        None => Err(refuse(
            StatusCode::FORBIDDEN,
            "sessions are running and the daemon could not tell which process sent this request",
        )),
    }
}

/// The process of a session's wrapper, while it runs. `session` is the ID of its record or of
/// its wrapper.
pub(crate) fn wrapper(state: &DaemonState, session: &str) -> Option<u32> {
    let task = state
        .get_task(session)
        .or_else(|| state.get_task(&state.task_id_for_session(session)?))?;
    task.pid
        .filter(|pid| vapor_os::process::is_alive(*pid) == Some(true))
}

/// Refuses a request that no program of this session sent: neither its wrapper nor anything
/// that runs under it.
pub(crate) fn from_session(
    state: &DaemonState,
    peer: Option<Peer>,
    session: &str,
) -> Result<(), Refused> {
    // A request handed to the router in-process has no connection to look at.
    let Some(peer) = peer else { return Ok(()) };
    let own = wrapper(state, session).is_some_and(|wrapper| match peer {
        Peer::Process(pid) => vapor_os::peer::descends_from(pid, &[wrapper]) == Some(true),
        Peer::Tcp { server, client } => vapor_os::peer::held_under(wrapper, client, server),
        Peer::Unknown => false,
    });
    if own {
        return Ok(());
    }
    Err(refuse(
        StatusCode::FORBIDDEN,
        "only a program that runs in this session can do this",
    ))
}

/// Refuses a request about what belongs to `session`, such as its inbox, unless that session
/// or the person sends it. A wrapper sends no token here, so its process counts.
pub(crate) fn from_itself_or_the_person(
    state: &DaemonState,
    guard: &Guard,
    headers: &HeaderMap,
    peer: Option<Peer>,
    session: &str,
) -> Result<(), Refused> {
    let writer = guard.authenticated_writer(headers).ok();
    let own = match &writer {
        Some(Writer::Wrapper { session: by } | Writer::Session { session: by }) => by == session,
        _ => peer.is_none_or(|peer| wrapper(state, session).is_some_and(|pid| peer.is(pid))),
    };
    if own {
        return Ok(());
    }
    if writer == Some(Writer::Person) {
        return not_from_a_session(state, peer.map(|peer| peer.named_by(headers)));
    }
    Err(refuse(
        StatusCode::FORBIDDEN,
        "only the session itself and the person at this computer can do this",
    ))
}

#[cfg(test)]
mod tests;
