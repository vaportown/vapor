// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Older commands still read presence and the empty attention queue after an update.
//! Vapor Browser uses its own window rules only when POST /v2/attention returns 404.
//! It keeps sign-in windows behind other apps during calls and waits while the person
//! types or the screen is locked. With only a GET handler, Axum would return 405.

use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use vapor_events::Timestamp;

use crate::state::DaemonState;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new().route("/presence", get(presence)).route(
        "/attention",
        get(line).post(|| async { StatusCode::NOT_FOUND }),
    )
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

async fn line() -> Json<Value> {
    Json(json!({ "presence": "unknown", "waiting": [] }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    // An agent runs these commands before it interrupts the person, so no answer may keep
    // it waiting.
    #[tokio::test]
    async fn an_older_command_never_waits() {
        let Json(reading) = presence().await;
        assert_eq!(reading["state"], "unknown");
        assert_eq!(reading["since"], json!(Timestamp::from_millis(0)));

        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("test".into());
        let app = crate::http::router(state);
        for (path, purpose) in [
            ("/v2/attention", "window"),
            ("/v2/attention", "question"),
            ("/v2/attention/att_0/release", "question"),
        ] {
            let request = Request::post(path)
                .header("authorization", "Bearer test")
                .header("content-type", "application/json")
                .body(Body::from(json!({"purpose": purpose}).to_string()))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path} {purpose}");
        }

        let request = Request::get("/v2/attention").body(Body::empty()).unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"presence": "unknown", "waiting": []})
        );
    }
}
