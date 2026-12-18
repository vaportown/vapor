// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

#[test]
fn browser_rpc_rejects_remote_access_and_endpoint_overrides() {
    assert!(local_display(|_| None));
    assert!(local_display(
        |key| (key == "VAPOR_BROWSER_URL").then(|| DEFAULT_BROWSER_URL.into())
    ));
    for (key, value) in [
        ("SSH_CONNECTION", "127.0.0.1"),
        ("SSH_TTY", ""),
        ("SSH_CLIENT", "local"),
        ("VAPOR_BROWSER_URL", "http://127.0.0.1:9000"),
        ("VAPOR_BROWSER_URL", "https://example.invalid"),
        ("VAPOR_BROWSER_URL", "http://127.0.0.1:7846/redirect"),
    ] {
        assert!(!local_display(|k| (k == key).then(|| value.into())));
    }
}

// A private ephemeral port, never the person's Browser. Exercise the real
// HTTP framing, including the transport cap before JSON parsing.
#[tokio::test]
async fn browser_rpc_discloses_no_credentials_and_bounds_the_complete_reply() {
    for (status, size, accepted) in [
        ("200 OK", 24, true),
        ("302 Found", 0, false),
        ("403 Forbidden", 24, false),
        ("200 OK", 768 * 1024, true),
        ("200 OK", 768 * 1024 + 1, false),
        ("200 OK", 1024 * 1024, false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let endpoint = DaemonEndpoint::parse(&format!("http://{address}")).unwrap();
        let serve = async {
            let (mut stream, _) = timeout(Duration::from_secs(3), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(LIST) {
                assert!(request.len() < 2048);
                assert_ne!(stream.read_buf(&mut request).await.unwrap(), 0);
            }
            let wire = String::from_utf8(request).unwrap();
            let (headers, data) = wire.split_once("\r\n\r\n").unwrap();
            assert_eq!(data.as_bytes(), LIST);
            let mut lines = headers.lines();
            assert_eq!(lines.next(), Some("POST /rpc HTTP/1.1"));
            let fields = lines
                .map(|s| s.split_once(':').unwrap().0.to_ascii_lowercase())
                .collect::<Vec<_>>();
            assert_eq!(
                fields,
                [
                    "host",
                    "accept",
                    "connection",
                    "content-type",
                    "content-length"
                ]
            );
            let header =
                format!("HTTP/1.1 {status}\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(&vec![b'x'; size]).await.unwrap();
        };
        let (result, served) = tokio::join!(
            rpc(&endpoint, LIST, || true),
            timeout(Duration::from_secs(6), serve)
        );
        assert_eq!(result.as_deref().map(<[u8]>::len), accepted.then_some(size));
        served.unwrap();
    }
}

#[tokio::test]
async fn browser_rpc_does_not_start_an_expired_action() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let endpoint = DaemonEndpoint::parse(&format!("http://{address}")).unwrap();
    let response = rpc(
        &endpoint,
        br#"{"sessionTabAction":{"action":"focus"}}"#,
        || false,
    )
    .await;
    assert!(response.is_none());
    // Tokio's into_std preserves nonblocking mode. No connection should
    // have reached this listening socket, even one that already closed.
    let socket = listener.into_std().unwrap();
    socket.set_nonblocking(true).unwrap();
    assert_eq!(
        socket.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
