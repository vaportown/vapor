// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The daemon no longer watches the person. `vapor presence` stays for one release, so
//! the route answers that the host cannot tell, and the command line then says to ask
//! in the usual way.

use axum::routing::get;
use axum::{Json, Router};
use vapor_events::presence::{Reading, Signal, State};

use crate::state::DaemonState;

/// `GET /v2/presence`. `until` and `wait` are accepted and answered at once.
pub(crate) fn routes() -> Router<DaemonState> {
    Router::new().route("/presence", get(read))
}

async fn read() -> Json<Reading> {
    let now = crate::events_v2::now();
    Json(Reading {
        state: State::Unknown,
        since: now,
        sampled_at: now,
        unread: vec![Signal::Session],
    })
}
