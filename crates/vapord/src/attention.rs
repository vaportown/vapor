// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The daemon keeps no line for the person's attention. `vapor attention` stays for one
//! release, so every request holds its turn at once, and is told not to take keyboard
//! focus because nothing here knows what the person is doing.

use axum::body::Bytes;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use vapor_events::attention::{Answer, Ask, Ending, Line, Presentation, Purpose, Standing};
use vapor_events::presence::State as Presence;

use crate::state::DaemonState;

#[derive(Debug, Default)]
pub(crate) struct AttentionNotes {}

/// Kept for the tests of Needs you, until their owner drops them.
#[cfg(test)]
pub(crate) struct Holder {
    pub pid: Option<u32>,
    pub session: Option<String>,
}

#[cfg(test)]
pub(crate) struct NoLine;

#[cfg(test)]
impl NoLine {
    pub(crate) fn ask(
        &mut self,
        _: &Ask,
        _: Holder,
        id: impl FnOnce() -> String,
        _: u64,
    ) -> Result<String, ()> {
        Ok(id())
    }

    pub(crate) fn step(&mut self, _: u64, _: Presence, _: &dyn Fn(&Holder) -> bool) -> bool {
        false
    }

    pub(crate) fn busy_for(&self, _: Option<&str>) -> bool {
        false
    }
}

#[cfg(test)]
impl AttentionNotes {
    pub(crate) fn lock(&self) -> NoLine {
        NoLine
    }
}

#[cfg(not(test))]
impl AttentionNotes {
    pub(crate) fn lock(&self) -> &Self {
        self
    }

    pub(crate) fn busy_for(&self, _: Option<&str>) -> bool {
        false
    }
}

pub(crate) fn start(_state: &DaemonState) {}

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/attention", get(list).post(take))
        .route("/attention/{id}/release", post(release))
}

fn answer(id: String, purpose: Purpose, state: Standing) -> Json<Answer> {
    Json(Answer {
        id,
        purpose,
        state,
        presentation: (state == Standing::Held).then_some(Presentation::NoFocus),
        ahead: 0,
        presence: Presence::Unknown,
        expires_at: None,
        ended: (state == Standing::Ended).then_some(Ending::Released),
    })
}

async fn take(bytes: Bytes) -> Response {
    let Ok(ask) = serde_json::from_slice::<Ask>(&bytes) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "bad attention request" })),
        )
            .into_response();
    };
    let id = ask.id.unwrap_or_else(|| {
        vapor_store::notifications::fresh_id()
            .map(|id| id.replacen("ntf_", "att_", 1))
            .unwrap_or_else(|_| "att_0".into())
    });
    let purpose = ask.purpose.unwrap_or(Purpose::Question);
    answer(id, purpose, Standing::Held).into_response()
}

async fn release(Path(id): Path<String>) -> Json<Answer> {
    answer(id, Purpose::Window, Standing::Ended)
}

async fn list() -> Json<Line> {
    Json(Line {
        presence: Presence::Unknown,
        holder: None,
        waiting: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // An agent waits on this answer before it interrupts, so it must never be told to
    // wait for a line that nothing steps, or to take focus.
    #[tokio::test]
    async fn a_request_holds_its_turn_at_once_without_focus() {
        let response = take(Bytes::from_static(br#"{"purpose":"window"}"#)).await;
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let held: Answer = serde_json::from_slice(&body).unwrap();
        assert_eq!(held.state, Standing::Held);
        assert_eq!(held.presentation, Some(Presentation::NoFocus));
        assert!(held.id.starts_with("att_"));
    }
}
