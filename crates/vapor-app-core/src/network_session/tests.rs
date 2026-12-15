// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use axum::{
    Json, Router,
    extract::{Path, WebSocketUpgrade, ws::Message},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect},
    routing::{get, post},
};

fn app() -> Router {
    Router::new()
        .route(
            "/api/relay/v1/events",
            get(|headers: HeaderMap, ws: WebSocketUpgrade| async move {
                if headers.get("authorization").and_then(|v| v.to_str().ok())
                    != Some("Bearer device-test")
                {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                ws.on_upgrade(|mut socket| async move {
                    let _ = socket
                        .send(Message::Text(
                            r#"{"type":"task_removed","task_id":"demo","host_id":"mac-b"}"#.into(),
                        ))
                        .await;
                    while socket.recv().await.is_some() {}
                })
                .into_response()
            }),
        )
        .route(
            "/api/device/current",
            get(|| async { Json(json!({"user":{"id":"test"},"device":{"id":"device-test"}})) }),
        )
        .route(
            "/api/relay/v1/{resource}",
            get(
                |headers: HeaderMap, Path(resource): Path<String>| async move {
                    if headers.get("authorization").and_then(|v| v.to_str().ok())
                        != Some("Bearer device-test")
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error":"unauthorized"})),
                        );
                    }
                    (StatusCode::OK, Json(json!({"resource":resource})))
                },
            ),
        )
        .route("/v1/health", get(|| async { "healthy" }))
        .route(
            "/v1/redirect",
            get(|| async { Redirect::temporary("https://other.invalid/should-never-be-followed") }),
        )
        .route(
            "/v1/media",
            post(|headers: HeaderMap, data: axum::body::Bytes| async move {
                assert_eq!(headers.get("content-type").unwrap(), "image/png");
                data
            }),
        )
        .route("/v1/echo", post(|data: String| async { data }))
}
async fn listener() -> (String, OwnedTask<()>) {
    serve(app()).await
}

async fn serve(router: Router) -> (String, OwnedTask<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    (
        origin,
        OwnedTask(tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        })),
    )
}
async fn one(
    endpoint: &str,
    method: &str,
    path: &str,
    body: &[u8],
    cap: u32,
) -> Result<SurfaceHttpReply, SurfaceError> {
    surface_request(
        endpoint.into(),
        false,
        None,
        method.into(),
        path.into(),
        body.to_vec(),
        cap,
    )
    .await
}

#[tokio::test]
async fn paired_loop_delivers_origin_resource_sequence_and_cancels_pending_read() {
    let (origin, _server) = listener().await;
    let session = SurfaceSession::open(
        format!("{origin}/api/relay"),
        true,
        Some("device-test".into()),
    )
    .unwrap();
    let mut event = false;
    let mut resources = std::collections::BTreeSet::new();
    let mut sequence = 0;
    tokio::time::timeout(Duration::from_secs(3), async {
        while !event || resources.len() < 5 {
            let raw = session.next_message().await.unwrap();
            let frame: Value = serde_json::from_str(&raw).unwrap();
            let seq = frame["sequence"].as_u64().unwrap();
            assert_eq!(seq, sequence + 1);
            sequence = seq;
            match frame["kind"].as_str() {
                Some("event") => {
                    assert_eq!(frame["body"]["host_id"], "mac-b");
                    event = true;
                }
                Some("http") => {
                    assert_eq!(frame["status"], 200);
                    assert_eq!(frame["resource"], frame["body"]["resource"]);
                    assert!(frame["started_sequence"].as_u64().unwrap() < seq);
                    resources.insert(frame["resource"].as_str().unwrap().to_string());
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    let denied = paired_request(
        &origin,
        "device-test",
        "GET",
        "/api/other",
        Vec::new(),
        "application/json",
        100,
    )
    .await;
    assert!(denied.is_err());
    let identity = paired_request(
        &origin,
        "device-test",
        "GET",
        "/api/device/current",
        Vec::new(),
        "application/json",
        512,
    )
    .await
    .unwrap();
    assert_eq!(identity.status, 200);
    session.stop();
    assert!(session.next_message().await.is_none());
    assert!(
        session
            .request("GET".into(), "/v1/tasks".into(), vec![], 100)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn request_keeps_authority_bounds_and_real_http_status() {
    let (origin, _server) = listener().await;
    assert_eq!(
        one(&origin, "GET", "/v1/redirect", &[], 512)
            .await
            .unwrap()
            .status,
        307
    );
    assert!(one(&origin, "GET", "/v1/health", &[], 3).await.is_err());
    assert_eq!(
        one(&origin, "POST", "/v1/echo", b"hello", 5)
            .await
            .unwrap()
            .body,
        b"hello"
    );
    assert!(
        one(&origin, "GET", "https://other.invalid/v1/health", &[], 200)
            .await
            .is_err()
    );
    assert!(one(&origin, "GET", "/v1/../other", &[], 200).await.is_err());
    assert!(Endpoint::new("http://example.invalid", true, Some("private".into())).is_err());
    assert!(Endpoint::new("https://name@other.invalid", true, Some("private".into())).is_err());
    let denied = surface_request(
        origin,
        true,
        Some("wrong".into()),
        "GET".into(),
        "/v1/tasks".into(),
        vec![],
        512,
    )
    .await
    .unwrap();
    assert_eq!(denied.status, 401);
}

#[cfg(unix)]
#[tokio::test]
async fn unix_daemon_uses_real_http_and_keeps_fallback_reads_when_upgrade_rejected() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let path = dir.path().join("v.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let _server = OwnedTask(tokio::spawn(async move {
        axum::serve(listener, app()).await.unwrap();
    }));
    let url = format!("unix://{}", path.display());
    assert_eq!(
        one(&url, "GET", "/v1/health", &[], 64).await.unwrap().body,
        b"healthy"
    );
    let session = SurfaceSession::open(url, false, None).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut failed_upgrade = false;
        let mut read = false;
        while !failed_upgrade || !read {
            let frame: Value =
                serde_json::from_str(&session.next_message().await.unwrap()).unwrap();
            if frame["kind"] == "reconnecting" {
                assert_eq!(frame["status"], 404);
                assert!(frame["delay_ms"].as_u64().unwrap() >= 800);
                failed_upgrade = true;
            }
            if frame["kind"] == "http" && frame["resource"] == "tasks" {
                assert_eq!(frame["status"], 404);
                read = true;
            }
        }
    })
    .await
    .unwrap();
    session.stop();
}

#[test]
fn connect_permission_denied_is_distinct_from_invalid_input() {
    use std::io::ErrorKind;

    let denied_tcp = super::transport_failure(super::transport::tcp_connect_error(
        ErrorKind::PermissionDenied,
    ));
    assert!(super::is_connection_denied(&denied_tcp), "{denied_tcp:?}");
    let invalid_tcp =
        super::transport_failure(super::transport::tcp_connect_error(ErrorKind::InvalidInput));
    assert!(
        !super::is_connection_denied(&invalid_tcp),
        "{invalid_tcp:?}"
    );
    assert!(matches!(
        super::transport_failure(super::transport::tcp_connect_error(
            ErrorKind::ConnectionRefused
        )),
        crate::bindings::SurfaceError::Unavailable { .. }
    ));

    let denied_unix = super::transport_failure(super::transport::unix_connect_error(
        ErrorKind::PermissionDenied,
    ));
    assert!(super::is_connection_denied(&denied_unix), "{denied_unix:?}");
    let invalid_unix = super::transport_failure(super::transport::unix_connect_error(
        ErrorKind::InvalidInput,
    ));
    assert!(
        !super::is_connection_denied(&invalid_unix),
        "{invalid_unix:?}"
    );
    assert!(matches!(
        super::transport_failure(super::transport::unix_connect_error(
            ErrorKind::ConnectionRefused
        )),
        crate::bindings::SurfaceError::Unavailable { .. }
    ));
}

#[test]
fn project_scores_match_native_unicode_and_partial_contract() {
    let scores = crate::bindings::project_fuzzy_scores_json(
        "é".into(),
        json!(["e\u{301}", "été", "🧑‍💻é", "no"]).to_string(),
    )
    .unwrap();
    assert_eq!(scores, "[1000,850,699,null]");
    let scores = crate::bindings::project_fuzzy_scores_json(
        "vf".into(),
        json!(["Vapor Forum", "Forum"]).to_string(),
    )
    .unwrap();
    assert_eq!(scores, "[100,null]");
}

#[tokio::test]
async fn revocation_ends_delivery_and_session_requests_remain_denied() {
    let (origin, _server) = listener().await;
    let session = SurfaceSession::open(origin, true, Some("revoked".into())).unwrap();
    let status = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let frame: Value =
                serde_json::from_str(&session.next_message().await.unwrap()).unwrap();
            if frame["kind"] == "http" {
                break frame["status"].as_u64().unwrap();
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(status, 401);
    session.refresh();
    assert!(session.next_message().await.is_none());
    let reply = session
        .request("GET".into(), "/v1/tasks".into(), vec![], 64)
        .await
        .unwrap();
    assert_eq!(reply.status, 401);
}

// spec[verify ui.action.check-before-repeat]
#[tokio::test]
async fn losing_relay_access_after_dispatch_does_not_refuse_an_accepted_launch() {
    for (status, path) in [
        (StatusCode::UNAUTHORIZED, "/v1/dispatch"),
        (StatusCode::PAYMENT_REQUIRED, "/v1/dispatch?host_id=mac"),
        (StatusCode::FORBIDDEN, "/v1/dispatch"),
    ] {
        let accepted = Arc::new(tokio::sync::Notify::new());
        let started = accepted.clone();
        let router = Router::new()
            .route(
                "/api/relay/v1/tasks",
                get(move || async move {
                    started.notified().await;
                    status
                }),
            )
            .route(
                "/api/relay/v1/dispatch",
                post(move |body: axum::body::Bytes| async move {
                    match body.as_ref() {
                        b"refuse" => return status,
                        b"launch" => {}
                        _ => return StatusCode::INTERNAL_SERVER_ERROR,
                    }
                    // The host has read the launch. Lose access before the reply.
                    accepted.notify_one();
                    std::future::pending().await
                }),
            );
        let (origin, _server) = serve(router).await;
        let session = SurfaceSession::open(origin, true, Some("fixture".into())).unwrap();
        let dispatch = |body: &[u8]| session.request("POST".into(), path.into(), body.to_vec(), 64);
        // A refusal from the launch endpoint belongs to that request.
        assert_eq!(dispatch(b"refuse").await.unwrap().status, status.as_u16());
        let drain = async {
            while let Some(frame) = session.next_message().await {
                let event: Value = serde_json::from_str(&frame).unwrap();
                if event["kind"] == "http" && event["resource"] == "tasks" {
                    return event["status"].as_u64();
                }
            }
            None
        };
        let (outcome, notice) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(dispatch(b"launch"), drain)
        })
        .await
        .expect("relay did not interrupt the launch");
        assert_eq!(notice, Some(u64::from(status.as_u16())));
        assert!(session.next_message().await.is_none());
        assert_eq!(dispatch(b"later").await.unwrap().status, status.as_u16());
        assert!(matches!(
            outcome,
            Err(SurfaceError::Invalid { message }) if message == "HTTP response interrupted"
        ));
    }
}

#[tokio::test]
async fn request_options_preserve_binary_content_type_and_reject_invalid_values() {
    let (origin, _server) = listener().await;
    let call = |content_type: &str, timeout_ms| {
        surface_request_with_options(
            origin.clone(),
            false,
            None,
            "POST".into(),
            "/v1/media".into(),
            vec![255, 0, 254],
            SurfaceRequestOptions {
                response_limit: 3,
                timeout_ms,
                content_type: Some(content_type.into()),
            },
        )
    };
    assert_eq!(
        call("image/png", 180_000).await.unwrap().body,
        [255, 0, 254]
    );
    assert!(matches!(
        call("image/png", 180_001).await,
        Err(SurfaceError::Invalid { .. })
    ));
    assert!(matches!(
        call("image/png\r\nOther: injected", 3000).await,
        Err(SurfaceError::Invalid { .. })
    ));
    assert!(
        one(&origin, "GET", "/v1/safe%2f..%2f..%2faccount", &[], 100)
            .await
            .is_err()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn unavailable_is_distinct_from_invalid_transport() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let missing = format!("unix://{}/missing", dir.path().display());
    assert!(matches!(
        one(&missing, "GET", "/v1/health", &[], 100).await,
        Err(SurfaceError::Unavailable { .. })
    ));
    let (origin, _server) = listener().await;
    let tls_to_plaintext = origin.replacen("http:", "https:", 1);
    assert!(matches!(
        one(&tls_to_plaintext, "GET", "/v1/health", &[], 100).await,
        Err(SurfaceError::Invalid { .. })
    ));
}

#[test]
fn explicit_invalid_ports_never_choose_a_default_credentialed_origin() {
    for address in [
        "https://example.test:65536",
        "https://example.test:abc",
        "https://example.test:",
        "http://[::1]:65536",
        "https://[::1]:",
    ] {
        assert!(
            Endpoint::new(address, true, Some("test".into())).is_err(),
            "{address}"
        );
    }
    for address in [
        "https://example.test",
        "https://example.test:443",
        "https://[::1]",
        "http://[::1]:7824",
    ] {
        assert!(
            Endpoint::new(address, true, Some("test".into())).is_ok(),
            "{address}"
        );
    }
}
