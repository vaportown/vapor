// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#[cfg(unix)]
mod claims;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use vapord::{http, state::DaemonState};

const KEYS: [&str; 2] = ["local-fixture", "unknown-fixture"];

fn fixture(dir: &std::path::Path) -> DaemonState {
    let state = DaemonState::new(Default::default(), Some(dir.join("pool.json")), None);
    state.set_local_token(KEYS[0].into());
    state
}

async fn check(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    authority: &str,
    host: &str,
    key: &str,
) {
    let data = json!({"host_id":host, "project":"books"}).to_string();
    let request = format!(
        "POST /v1/field/forum-quotes/search HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nAuthorization: Bearer {key}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
        data.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
    if key == KEYS[0] {
        assert!(headers.starts_with("HTTP/1.1 200"));
        assert!(headers.to_lowercase().contains("cache-control: no-store"));
        assert_eq!(
            serde_json::from_str::<Value>(body).unwrap(),
            json!({"items":[], "next_before":null})
        );
    } else {
        assert!(headers.starts_with("HTTP/1.1 401") || headers.starts_with("HTTP/1.1 403"));
        assert!(!body.contains("items"));
    }
}

#[tokio::test]
async fn quote_search_authenticates_over_loopback() {
    use tokio::net::{TcpListener, TcpStream};
    let dir = tempfile::tempdir().unwrap();
    let state = fixture(dir.path());
    let host = state.host_id().0.clone();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let server = tokio::spawn(http::serve_tcp(tcp, state));
    for key in KEYS {
        check(
            TcpStream::connect(addr).await.unwrap(),
            &addr.to_string(),
            &host,
            key,
        )
        .await;
    }
    server.abort();
    let _ = server.await;
}

#[cfg(unix)]
#[tokio::test]
async fn quote_search_authenticates_over_the_unix_socket() {
    use tokio::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir().unwrap();
    let state = fixture(dir.path());
    let host = state.host_id().0.clone();
    let socket = dir.path().join("quote.sock");
    let unix = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(http::serve_unix(unix, state));
    for key in KEYS {
        check(
            UnixStream::connect(&socket).await.unwrap(),
            "localhost",
            &host,
            key,
        )
        .await;
    }
    server.abort();
    let _ = server.await;
}
