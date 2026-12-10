// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::http::{Connection, Transport};
use serde_json::{Value, json};
use std::sync::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Reply {
    request: String,
    response: Vec<u8>,
}
impl Reply {
    fn json(path: &str, value: Value) -> Self {
        let body = value.to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes();
        Self {
            request: path.into(),
            response,
        }
    }
    fn meta(log: &str) -> Self {
        Self::json(
            "/v2/meta",
            json!({"version":"0.7.11", "host":"example", "log":{"id":log,"head":8,"lost":0},
            "features":[{"name":"events"}], "daemonProtocol":{"min":1,"max":1}}),
        )
    }
    fn page(after: u64, value: Value) -> Self {
        Self::json(&format!("/v2/events?after={after}&limit=32&wait=0"), value)
    }
}

#[derive(Default)]
struct FakeDaemon {
    connections: Mutex<VecDeque<Vec<Reply>>>,
    requests: Arc<Mutex<Vec<String>>>,
}
impl FakeDaemon {
    fn new(scripts: Vec<Vec<Reply>>) -> Arc<Self> {
        Arc::new(Self {
            connections: Mutex::new(scripts.into()),
            ..Self::default()
        })
    }
}
impl Transport for FakeDaemon {
    fn open(&self) -> crate::http::Opening<'_> {
        Box::pin(async {
            let replies = self
                .connections
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected reconnection");
            let requests = self.requests.clone();
            let (client, server) = tokio::io::duplex(8192);
            tokio::spawn(async move {
                let mut stream = BufReader::new(server);
                for reply in replies {
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    assert_eq!(line, format!("GET {} HTTP/1.1\r\n", reply.request));
                    requests.lock().unwrap().push(reply.request);
                    loop {
                        line.clear();
                        stream.read_line(&mut line).await.unwrap();
                        assert!(!line.is_empty());
                        assert!(!line.to_ascii_lowercase().starts_with("authorization:"));
                        if line == "\r\n" {
                            break;
                        }
                    }
                    stream.get_mut().write_all(&reply.response).await.unwrap();
                }
            });
            Ok(Connection::new(Box::new(client), "localhost".into()))
        })
    }
}

fn event(seq: u64) -> Value {
    let mut v: Value = serde_json::from_str(include_str!(
        "../../vapor-events/tests/fixtures/registry-1.json"
    ))
    .unwrap();
    let mut e = v["event_example"].take();
    e["seq"] = json!(seq);
    e["type"] = json!("future.new");
    e
}
fn cursor(seq: u64) -> Cursor {
    Cursor {
        host: "example".into(),
        log: "a".into(),
        seq,
    }
}
fn page(log: &str, next: u64, events: Vec<Value>, gap: Value) -> Value {
    json!({"host":"example","log":log,"head":next,"events":events,"gap":gap,"next":next})
}

#[test]
fn endpoint_is_an_absolute_local_socket_or_a_numeric_loopback() {
    for raw in ["http://127.0.0.1:7845", "http://[::1]:7845"] {
        assert!(raw.parse::<Endpoint>().is_ok());
    }
    for raw in [
        "https://127.0.0.1:7845",
        "http://0.0.0.0:80",
        "http://192.0.2.2:80",
        "http://localhost:80",
        "http://user@127.0.0.1:80",
        "http://127.0.0.1:80/relay",
        "http://127.0.0.1:0",
        "unix://relative",
    ] {
        assert!(matches!(raw.parse::<Endpoint>(), Err(Error::Endpoint)));
    }
    assert!("unix:///tmp/example.sock".parse::<Endpoint>().is_ok());
}

#[tokio::test(start_paused = true)]
async fn resumes_after_the_last_delivered_event_and_reports_a_gap_before_events() {
    let fake = FakeDaemon::new(vec![
        vec![
            Reply::meta("a"),
            Reply::page(
                1,
                page("a", 5, vec![event(4), event(5)], json!({"from":2,"to":3})),
            ),
        ],
        vec![
            Reply::meta("a"),
            Reply::page(5, page("a", 6, vec![event(6)], Value::Null)),
        ],
    ]);
    let mut f = Client::handshake(fake.clone())
        .await
        .unwrap()
        .follow(Some(cursor(1)));
    assert_eq!(
        f.next(0).await.unwrap(),
        Some(Delivery::Gap(Gap { from: 2, to: 3 }))
    );
    assert_eq!(f.cursor(), &cursor(3));
    for seq in [4, 5, 6] {
        let Some(Delivery::Event(e)) = f.next(0).await.unwrap() else {
            panic!("expected event")
        };
        assert_eq!(e.seq, seq);
        assert_eq!(e.r#type.as_str(), "future.new");
        assert_eq!(f.cursor(), &cursor(seq));
    }
    assert_eq!(fake.requests.lock().unwrap().len(), 4);
    assert_eq!(
        serde_json::from_str::<Cursor>(&serde_json::to_string(f.cursor()).unwrap()).unwrap(),
        cursor(6)
    );
}

#[tokio::test(start_paused = true)]
async fn reset_in_the_page_or_handshake_stops_and_leaves_the_persisted_position() {
    for script in [
        vec![
            Reply::meta("a"),
            Reply::page(4, page("new", 0, vec![], Value::Null)),
        ],
        vec![Reply::meta("new")],
    ] {
        let mut f = Client::handshake(FakeDaemon::new(vec![script]))
            .await
            .unwrap()
            .follow(Some(cursor(4)));
        assert_eq!(
            f.next(0).await.unwrap(),
            Some(Delivery::LogReset {
                host: "example".into(),
                log: "new".into()
            })
        );
        assert_eq!(f.cursor(), &cursor(4));
        assert!(f.next(0).await.unwrap().is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn a_malformed_page_does_not_partially_advance_and_the_next_connection_rechecks_protocol() {
    let mut future = Reply::meta("a");
    future.response = Reply::json(
        "/v2/meta",
        json!({"host":"example","log":{"id":"a","head":5,"lost":0},
        "features":[{"name":"events"}],"daemonProtocol":{"min":2,"max":3}}),
    )
    .response;
    let mut f = Client::handshake(FakeDaemon::new(vec![
        vec![
            Reply::meta("a"),
            Reply::page(1, page("a", 4, vec![event(2), event(4)], Value::Null)),
        ],
        vec![future],
    ]))
    .await
    .unwrap()
    .follow(Some(cursor(1)));
    assert!(matches!(f.next(0).await, Err(Error::Protocol(_))));
    assert_eq!(f.cursor(), &cursor(1));
    assert!(matches!(
        f.next(0).await,
        Err(Error::Incompatible { min: 2, max: 3 })
    ));
}

#[tokio::test(start_paused = true)]
async fn handles_chunked_empty_pages_and_refuses_oversized_framing() {
    let page = page("a", 0, vec![], Value::Null).to_string();
    let first = Reply {
        request: "/v2/events?after=0&limit=32&wait=0".into(),
        response: format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            page.len(),
            page
        )
        .into_bytes(),
    };
    let second = Reply {
        request: first.request.clone(),
        response: b"HTTP/1.1 200 OK\r\nContent-Length: 20000000\r\n\r\n".to_vec(),
    };
    let mut f = Client::handshake(FakeDaemon::new(vec![vec![Reply::meta("a"), first, second]]))
        .await
        .unwrap()
        .follow(None);
    assert!(matches!(f.next(26).await, Err(Error::Protocol(_))));
    assert_eq!(f.next(0).await.unwrap(), Some(Delivery::Idle));
    assert!(matches!(f.next(0).await, Err(Error::Protocol(_))));
    assert_eq!(f.cursor(), &cursor(0));
}

#[tokio::test(start_paused = true)]
async fn repeated_disconnects_back_off_to_ten_seconds_and_resume_at_the_saved_position() {
    // The first connection closes after its handshake. The following seven
    // drop before replying; only the ninth can serve the resumed page.
    let mut scripts = vec![vec![Reply::meta("a")]];
    scripts.extend((0..7).map(|_| Vec::new()));
    scripts.push(vec![
        Reply::meta("a"),
        Reply::page(7, page("a", 7, vec![], Value::Null)),
    ]);
    let mut f = Client::handshake(FakeDaemon::new(scripts))
        .await
        .unwrap()
        .follow(Some(cursor(7)));
    let start = tokio::time::Instant::now();
    assert_eq!(f.next(0).await.unwrap(), Some(Delivery::Idle));
    assert_eq!(start.elapsed(), Duration::from_millis(35_750));
    assert_eq!(f.cursor(), &cursor(7));
}

#[tokio::test(start_paused = true)]
async fn refuses_duplicate_framing_and_cursor_jumps_without_advancing() {
    let mut bad = Reply::page(0, page("a", 0, vec![], Value::Null));
    bad.response = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}".to_vec();
    for reply in [bad, Reply::page(0, page("a", 1, vec![], Value::Null))] {
        let mut follower = Client::handshake(FakeDaemon::new(vec![vec![Reply::meta("a"), reply]]))
            .await
            .unwrap()
            .follow(None);
        assert!(matches!(follower.next(0).await, Err(Error::Protocol(_))));
        assert_eq!(follower.cursor(), &cursor(0));
    }
}
