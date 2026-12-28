// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Network presence is separate from the person and the empty attention queue.
//! Vapor Browser uses its own window rules only when POST /v2/attention returns 404.
//! It keeps sign-in windows behind other apps during calls and waits while the person
//! types or the screen is locked. With only a GET handler, Axum would return 405.

mod network;
pub(crate) use network::{Network, watch};

use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use vapor_events::Timestamp;
use vapor_proto::network::{CODEX_ROUTE, ROUTE, Reading};

use crate::http::PrivateJson;
use crate::state::DaemonState;

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route(ROUTE.strip_prefix("/v2").unwrap(), get(read_network))
        .route(
            CODEX_ROUTE.strip_prefix("/v2").unwrap(),
            post(check_codex).layer(DefaultBodyLimit::max(64)),
        )
        .route("/presence", get(presence))
        .route(
            "/attention",
            get(line).post(|| async { StatusCode::NOT_FOUND }),
        )
}

async fn read_network(State(state): State<DaemonState>) -> Json<Reading> {
    Json(state.network().reading())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckCodex {}

async fn check_codex(
    State(state): State<DaemonState>,
    _: PrivateJson<CheckCodex>,
) -> Json<vapor_proto::network::State> {
    Json(state.network().codex().await)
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

    // [shepherd.disk]
    #[tokio::test]
    async fn network_presence_is_local_and_only_a_guarded_write_can_check_codex() {
        use crate::events_v2::{HostRule, routes};
        use vapor_proto::network::State;

        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("test".into());
        state.network().set_route(State::Offline);
        let app = crate::http::router(state.clone());
        let request = Request::get(ROUTE).body(Body::empty()).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        let reading: Reading = serde_json::from_slice(&body).unwrap();
        assert_eq!(reading.state, State::Offline);

        let check = || Request::post(CODEX_ROUTE).header("content-type", "application/json");
        let request = check().body(Body::from("{}")).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let request = check()
            .header("authorization", "Bearer test")
            .body(Body::from(r#"{"host":"example.invalid"}"#))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let request = check()
            .header("authorization", "Bearer test")
            .body(Body::from("{}"))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<State>(&body).unwrap(),
            State::Offline
        );

        let outside = routes(state.clone(), HostRule::Remote, None).with_state(state);
        let request = Request::get("/presence/network")
            .body(Body::empty())
            .unwrap();
        let response = outside.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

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
