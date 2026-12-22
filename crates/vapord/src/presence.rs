// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The daemon no longer watches the person. `vapor presence` stays for one release, so
//! the route answers that the host cannot tell, and the command line then says to ask
//! in the usual way.

use axum::extract::State as AxumState;
use axum::routing::get;
use axum::{Json, Router};
use tokio::sync::watch;
use vapor_events::Timestamp;
use vapor_events::presence::{Reading, Signal, State};

use crate::state::DaemonState;

#[derive(Debug)]
pub(crate) struct PresenceNotes {
    current: watch::Sender<Reading>,
}

impl Default for PresenceNotes {
    fn default() -> Self {
        let now = crate::triggers_v2::now();
        Self {
            current: watch::Sender::new(unknown(now, now)),
        }
    }
}

impl PresenceNotes {
    pub(crate) fn follow(&self) -> watch::Receiver<Reading> {
        self.current.subscribe()
    }

    #[cfg(test)]
    pub(crate) fn publish(&self, reading: Reading) {
        self.current.send_replace(reading);
    }
}

fn unknown(since: Timestamp, sampled_at: Timestamp) -> Reading {
    Reading {
        state: State::Unknown,
        since,
        sampled_at,
        unread: vec![Signal::Session],
    }
}

pub(crate) fn start(_state: &DaemonState) {}

/// `GET /v2/presence`. `until` and `wait` are accepted and answered at once.
pub(crate) fn routes() -> Router<DaemonState> {
    Router::new().route("/presence", get(read))
}

async fn read(AxumState(state): AxumState<DaemonState>) -> Json<Reading> {
    let since = state.presence().follow().borrow().since;
    Json(unknown(since, crate::triggers_v2::now()))
}
