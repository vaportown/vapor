// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The daemon doesn't watch whether the person is free, and keeps no line for their
//! attention. In a session that outlived an update, the commands of the older version can
//! still ask for both, so these routes stay for one release and answer at once.

use axum::body::Bytes;
use axum::extract::Path;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use vapor_events::Timestamp;

use crate::state::DaemonState;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/presence", get(presence))
        .route("/attention", get(line).post(take))
        .route("/attention/{id}/release", post(release))
}

/// A waiting command believes "unknown" only once that is five seconds old. Otherwise it
/// asks again until its own limit, so the answer is as old as it can be.
async fn presence() -> Json<Value> {
    Json(json!({
        "state": "unknown",
        "since": Timestamp::from_millis(0),
        "sampled_at": crate::events_v2::now(),
        "unread": ["session"],
    }))
}

/// Every request holds its turn at once, and is told not to take keyboard focus.
async fn take(body: Bytes) -> Json<Value> {
    let ask: Value = serde_json::from_slice(&body).unwrap_or_default();
    Json(json!({
        "id": ask["id"].as_str().unwrap_or("att_0"),
        "purpose": ask["purpose"].as_str().unwrap_or("question"),
        "state": "held",
        "presentation": "no_focus",
        "ahead": 0,
        "presence": "unknown",
    }))
}

async fn release(Path(id): Path<String>) -> Json<Value> {
    Json(json!({
        "id": id,
        "purpose": "question",
        "state": "ended",
        "ahead": 0,
        "presence": "unknown",
        "ended": "released",
    }))
}

async fn line() -> Json<Value> {
    Json(json!({ "presence": "unknown", "waiting": [] }))
}

#[cfg(test)]
mod tests {
    use super::*;

    // An agent runs these commands before it interrupts the person, so no answer may keep
    // it waiting.
    #[tokio::test]
    async fn an_older_command_never_waits() {
        let Json(reading) = presence().await;
        assert_eq!(reading["state"], "unknown");
        assert_eq!(reading["since"], json!(Timestamp::from_millis(0)));

        let Json(turn) = take(Bytes::from_static(br#"{"purpose":"window"}"#)).await;
        assert_eq!(
            (&turn["state"], &turn["purpose"]),
            (&json!("held"), &json!("window"))
        );
        assert_eq!(turn["presentation"], "no_focus");
    }
}
