// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! How many agents, commands, and tasks run beside each session's turn. Its wrapper says so
//! whenever the number changes, and again to a daemon that has just started.

use crate::state::DaemonState;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use std::collections::HashMap;
use std::sync::Mutex;
use vapor_proto::home::Beside;

/// By the name that the wrapper has for its session. Nothing is here for a zero.
#[derive(Debug, Default)]
pub(in crate::home) struct Counts(Mutex<HashMap<String, u32>>);

/// `PUT /v1/sessions/{id}/beside`, behind the guard of the session's inbox. It wakes no screen:
/// each one looks at its rows twice a second.
pub(crate) async fn beside(
    State(state): State<DaemonState>,
    Path(wrapper): Path<String>,
    Json(says): Json<Beside>,
) -> StatusCode {
    let mut counts = state.home_signal().counts.lock();
    if says.count > 0 {
        counts.insert(wrapper, says.count);
    } else {
        counts.remove(&wrapper);
    }
    StatusCode::NO_CONTENT
}

impl Counts {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, u32>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(in crate::home) fn read(state: &DaemonState, session: &str) -> u32 {
        let wrapper = state.with_tasks(|tasks| tasks.by_id(session)?.session_id.clone());
        let wrapper = wrapper.flatten().map(|wrapper| wrapper.0);
        let counts = state.home_signal().counts.lock();
        let count = wrapper.and_then(|wrapper| counts.get(&wrapper).copied());
        count.unwrap_or_default()
    }
}
