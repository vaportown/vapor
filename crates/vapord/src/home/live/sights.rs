// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a session's client says on its terminal and writes into no record: how much runs beside
//! the turn, and in Codex the command that runs right now. Its wrapper says so whenever that
//! changes, and again to a daemon that has just started.

use crate::state::DaemonState;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use std::collections::HashMap;
use vapor_proto::home::Sight;
use vapor_providers::recent::Doing;
use vapor_store::locks::Mutex;

/// By the name that the wrapper has for its session. Nothing is here for an empty sight.
#[derive(Debug, Default)]
pub(in crate::home) struct Sights(Mutex<HashMap<String, Seen>>);

type Seen = (u32, Option<Doing>);

/// `PUT /v1/sessions/{id}/sight`, behind the guard of the session's inbox. It wakes no screen:
/// each one looks at its rows twice a second.
pub(crate) async fn sight(
    State(state): State<DaemonState>,
    Path(wrapper): Path<String>,
    Json(sight): Json<Sight>,
) -> StatusCode {
    // A wrapper waits a second before it says so. That is long enough to show it at once, and
    // the times are whole seconds.
    let since = (crate::events_v2::now().millis() / 1000).saturating_sub(2);
    let runs = sight.runs.map(|runs| Doing::new(&runs, since));
    let mut sights = state.home_signal().sights.lock();
    if sight.beside > 0 || runs.is_some() {
        sights.insert(wrapper, (sight.beside, runs));
    } else {
        sights.remove(&wrapper);
    }
    StatusCode::NO_CONTENT
}

impl Sights {
    fn lock(&self) -> vapor_store::locks::MutexGuard<'_, HashMap<String, Seen>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(in crate::home) fn read(state: &DaemonState, session: &str) -> Seen {
        let wrapper = state.with_tasks(|tasks| tasks.by_id(session)?.session_id.clone());
        let Some(wrapper) = wrapper.flatten() else {
            return Seen::default();
        };
        let sights = state.home_signal().sights.lock();
        sights.get(&wrapper.0).cloned().unwrap_or_default()
    }

    pub(in crate::home) fn busy(&self, wrapper: &str) -> bool {
        self.lock().contains_key(wrapper)
    }
}
