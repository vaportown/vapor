// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

const ROUTE: &str = "/v2/files/preview/visit";

async fn visit(f: &Fixture, peer: Peer, token: &str) -> Response {
    let request = Request::builder()
        .uri(ROUTE)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .extension(ConnectInfo(peer))
        .body(Body::empty())
        .unwrap();
    f.app.clone().oneshot(request).await.unwrap()
}

// spec[verify files.preview.directory]
#[tokio::test]
async fn a_directory_visit_checks_the_person_without_opening_the_file_store() {
    let f = Fixture::unopened();
    let peer = Peer::Process(std::process::id());
    let response = visit(&f, peer, "test-person").await;
    if !vapor_os::import_file::directory::SUPPORTED {
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        return;
    }
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    let bytes = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"host":f.state.host_id().0,"feature":"files-directory-person-v1"})
    );
    for denied in [
        Peer::Unknown,
        Peer::Process(0),
        Peer::Tcp {
            server: "127.0.0.1:7845".parse().unwrap(),
            client: "192.0.2.1:2123".parse().unwrap(),
        },
    ] {
        assert_eq!(
            visit(&f, denied, "test-person").await.status(),
            StatusCode::FORBIDDEN
        );
    }
    assert!(!visit(&f, peer, "bad").await.status().is_success());
    let (status, _, _) = fetch(
        &f.app,
        Method::GET,
        ROUTE,
        Some("test-person"),
        &[],
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        !f.state
            .database_path()
            .unwrap()
            .with_file_name("files")
            .exists()
    );
}

// spec[verify files.preview.directory]
#[tokio::test]
async fn stripping_session_variables_cannot_turn_a_wrapper_into_a_local_visitor() {
    let f = Fixture::unopened();
    f.adopt("wrapper").await;
    let (_, token) = f
        .state
        .tokens()
        .issue("wrapper", "reader")
        .unwrap()
        .unwrap();
    // The transport sees just a person bearer and process, with no acting headers.
    for credential in ["test-person", &token] {
        assert_eq!(
            visit(&f, Peer::Process(std::process::id()), credential)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }
}
