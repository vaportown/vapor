// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Stored connections are gone. What stays is the check that a request did not come
//! from inside a session, which private reads, answers in Needs you, and session starts
//! rely on. The other names do nothing until the shared-file owner removes the calls
//! to them.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::http::Peer;
use crate::state::DaemonState;

pub const CONNECTIONS_FEATURE: &str = "connections";

pub(crate) struct ConnectionNotes;

impl ConnectionNotes {
    pub(crate) fn from_env() -> Self {
        Self
    }
}

impl DaemonState {
    pub fn connections_on(&self) -> bool {
        false
    }

    pub fn set_connections(&self, _on: bool) {}

    pub fn connection_store_opened(&self) -> u64 {
        0
    }

    pub(crate) fn with_forum_quote_check<T>(
        &self,
        work: impl FnOnce(&vapor_store::forum_quotes::TextCheck<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        work(&|_| Ok(true))
    }

    pub(crate) async fn checked_name_text(&self, text: String) -> std::io::Result<String> {
        Ok(text)
    }

    pub(crate) async fn checked_name_data(&self, data: Value) -> std::io::Result<Value> {
        Ok(data)
    }

    pub(crate) async fn checked_document_data(
        &self,
        data: Value,
        _limit: usize,
    ) -> std::io::Result<Value> {
        Ok(data)
    }
}

pub(crate) fn start(_state: &DaemonState) {}

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
}

/// A refused request: its status and message.
pub(crate) struct Refused(StatusCode, String);

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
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

#[cfg(test)]
mod tests;
