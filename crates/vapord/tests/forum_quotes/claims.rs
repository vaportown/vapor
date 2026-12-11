// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{KEYS, fixture};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use vapord::http;

async fn request(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    authority: &str,
    key: &str,
    command: &Value,
) -> (u16, Option<Value>) {
    let data = command.to_string();
    let headers = format!(
        "POST /v1/forum/claims HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        data.len()
    );
    stream.write_all(headers.as_bytes()).await.unwrap();
    stream.write_all(data.as_bytes()).await.unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await.unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let code = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    if code == 200 {
        assert!(
            head.to_ascii_lowercase()
                .contains("cache-control: no-store")
        );
    }
    (code, serde_json::from_str(body).ok())
}

#[cfg(unix)]
#[tokio::test]
async fn one_committed_claim_across_the_persons_unix_and_loopback_connections() {
    use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
    let dir = tempfile::tempdir().unwrap();
    let state = fixture(dir.path());
    let store = state.vapor_store().unwrap();
    let command = json!({
        "project":"books", "work_item_id":format!("claim.{}.read", store.device_id()),
        "request_id":"shelve", "expected_fence":0,
        "operation":{"kind":"claim","title":"Shelve the books","lease_secs":300}
    });
    let before = store.event_head().unwrap();
    let socket = dir.path().join("forum.sock");
    let unix = UnixListener::bind(&socket).unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let tcp_server = tokio::spawn(http::serve_tcp(tcp, state.clone()));
    let unix_server = tokio::spawn(http::serve_unix(unix, state));
    let (denied, _) = request(
        TcpStream::connect(addr).await.unwrap(),
        &addr.to_string(),
        KEYS[1],
        &command,
    )
    .await;
    assert!(matches!(denied, 401 | 403));
    assert_eq!(store.event_head().unwrap(), before);
    let (accepted, receipt) = request(
        UnixStream::connect(&socket).await.unwrap(),
        "localhost",
        KEYS[0],
        &command,
    )
    .await;
    assert_eq!(accepted, 200);
    let receipt = receipt.unwrap();
    assert_eq!(receipt["holder"], "person");
    assert_eq!(receipt["fence"], 1);
    let head = store.event_head().unwrap();
    assert_eq!(receipt["event_seq"].as_u64(), Some(head));
    let replay = request(
        TcpStream::connect(addr).await.unwrap(),
        &addr.to_string(),
        KEYS[0],
        &command,
    )
    .await;
    assert_eq!(replay, (200, Some(receipt)));
    assert_eq!(store.event_head().unwrap(), head);
    assert_eq!(store.forum_snapshot("books").unwrap().tasks.len(), 1);
    unix_server.abort();
    tcp_server.abort();
    let _ = tokio::join!(unix_server, tcp_server);
}
