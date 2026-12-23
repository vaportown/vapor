// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::tokens::Writer;
use axum::body::Body;
use axum::extract::ConnectInfo;
use serde_json::Value;
use tower::ServiceExt as _;
use vapor_core::RoutingPolicy;

/// A daemon in memory with one running session, for which this test process stands in
/// as the wrapper.
async fn daemon_with_a_session() -> DaemonState {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    state.set_local_token("t".into());
    state
        .adopt_session(vapor_proto::AdoptSessionRequest {
            native_session_id: None,
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: vapor_proto::SessionId("wrapper-1".into()),
            account_id: vapor_proto::AccountId("claude:work".into()),
            provider: vapor_proto::ProviderKind::Claude,
            cwd: "/work".into(),
            rex_session: None,
            rex_block: None,
        })
        .await
        .unwrap();
    state
}

/// Sends a request with the local token, from the process `peer`, as the server
/// records it.
async fn post(state: &DaemonState, path: &str, peer: Peer, body: Value) -> (StatusCode, Value) {
    let request = axum::http::Request::post(path)
        .header("content-type", "application/json")
        .header("authorization", "Bearer t")
        .extension(ConnectInfo(peer))
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = crate::http::router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_request_from_inside_a_running_session_is_refused() {
    let state = daemon_with_a_session().await;
    assert_eq!(wrapper_pids(&state), [std::process::id()]);
    let from = |peer: Peer| not_from_a_session(&state, Some(peer)).err().map(|r| r.0);
    let inside = Peer::Process(std::process::id());
    assert_eq!(from(inside), Some(StatusCode::FORBIDDEN));
    assert_eq!(from(Peer::Unknown), Some(StatusCode::FORBIDDEN));
    assert_eq!(
        from(Peer::Process(1)),
        None,
        "launchd or init is no session's"
    );
    assert!(not_from_a_session(&state, None).is_ok());
    // Possession of the person's token cannot authorize a wrapped process, or an
    // unidentified peer while a wrapper is running.
    for peer in [inside, Peer::Unknown] {
        let tasks = json!({"host_id":state.host_id().0,"tasks":[{"task_id":"focus","session_id":"wrapper-1"}]});
        let (status, _) = post(&state, "/v1/history/session-summaries", peer, tasks).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let start = json!({"prompt":"hello","route":{"choice":"auto","ultra":false}});
    let (status, _) = post(&state, "/v2/dispatch", inside, start).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

// An agent that reads the local token must not be able to answer what it asked.
#[tokio::test]
async fn a_session_cannot_answer_its_own_question() {
    let state = daemon_with_a_session().await;
    let inside = Peer::Process(std::process::id());
    let ask = json!({"request_id":"q1","title":"May I?","session":"wrapper-1"});
    let (status, opened) = post(&state, "/v2/notifications", inside, ask).await;
    assert!(status.is_success(), "{status} {opened}");
    let id = opened["notification"]["id"].as_str().unwrap().to_owned();
    let path = format!("/v2/notifications/{id}/answer");
    let answer = json!({"request_id":"a1","action":"reply","text":"yes"});

    let (status, _) = post(&state, &path, inside, answer.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // With the session's own token.
    let response = crate::notifications_v2::change(
        axum::extract::State(state.clone()),
        axum::Extension(Writer::Session {
            session: "wrapper-1".into(),
        }),
        axum::Extension(crate::events_v2::HostRule::Socket),
        None,
        axum::extract::Path((id.clone(), "answer".into())),
        axum::body::Bytes::from(answer.to_string()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let db = state.vapor_store().unwrap();
    let asked = db.notification(&id).unwrap().unwrap();
    assert!(
        asked.life.resolution.is_none(),
        "still waits for the person"
    );

    // The same answer from outside every session is taken.
    let (status, body) = post(&state, &path, Peer::Process(1), answer).await;
    assert!(status.is_success(), "{status} {body}");
}
