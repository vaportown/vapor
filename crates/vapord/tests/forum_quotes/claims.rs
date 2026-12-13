// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{KEYS, fixture};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use vapord::http;

async fn request(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    authority: &str,
    key: &str,
    path: &str,
    command: &Value,
) -> (u16, Option<Value>) {
    let data = command.to_string();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
        data.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let code = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    if code != 200 {
        return (code, None);
    }
    let mut size = None;
    let mut no_store = false;
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.trim_end().split_once(':').unwrap();
        if name.eq_ignore_ascii_case("content-length") {
            size = Some(value.trim().parse::<usize>().unwrap());
        }
        if name.eq_ignore_ascii_case("cache-control") {
            no_store = value.trim() == "no-store";
        }
    }
    assert!(no_store);
    let mut body = vec![0; size.unwrap()];
    reader.read_exact(&mut body).await.unwrap();
    (code, Some(serde_json::from_slice(&body).unwrap()))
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
        "/v1/forum/claims",
        &command,
    )
    .await;
    assert!(matches!(denied, 401 | 403));
    assert_eq!(store.event_head().unwrap(), before);
    let (accepted, receipt) = request(
        UnixStream::connect(&socket).await.unwrap(),
        "localhost",
        KEYS[0],
        "/v1/forum/claims",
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
        "/v1/forum/claims",
        &command,
    )
    .await;
    assert_eq!(replay.0, 200);
    assert_eq!(replay.1.as_ref(), Some(&receipt));
    assert_eq!(store.event_head().unwrap(), head);
    assert_eq!(store.forum_snapshot("books").unwrap().tasks.len(), 1);
    let lookup = json!({"project":"books","work_item_id":command["work_item_id"]});
    let path = "/v1/forum/claims/read";
    let local = async |key: &str, body: &Value| {
        request(
            UnixStream::connect(&socket).await.unwrap(),
            "localhost",
            key,
            path,
            body,
        )
        .await
    };
    assert!(matches!(local(KEYS[1], &lookup).await.0, 401 | 403));
    let other = json!({"project":"music","work_item_id":command["work_item_id"]});
    assert_eq!(local(KEYS[0], &other).await.0, 409);
    let (code, result) = local(KEYS[0], &lookup).await;
    assert_eq!(code, 200);
    let view = result.unwrap();
    for field in [
        "work_item_id",
        "holder",
        "fence",
        "status",
        "expires_at_secs",
    ] {
        assert_eq!(view[field], receipt[field]);
    }
    assert!(view.get("title").is_none() && view.get("advisory_paths").is_none());
    assert_eq!(store.event_head().unwrap(), head);
    unix_server.abort();
    tcp_server.abort();
    let _ = tokio::join!(unix_server, tcp_server);
}
