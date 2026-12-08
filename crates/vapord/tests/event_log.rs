//! The event log over the daemon's own routes: every broadcast is recorded while v1
//! readers keep their bytes, the page guard holds on every `/v2` route, readers
//! resume by cursor across a restart, and start-up reconciliation corrects a lost
//! pool write.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use vapor_core::RoutingPolicy;
use vapor_events::{Event, Meta, Page, StreamFrame, Trust};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, EmitEventRequest, PoolEvent, ProviderKind,
};
use vapord::http::serve_tcp;
use vapord::state::DaemonState;

const V1: &str = include_str!("../../vapor-proto/fixtures/v1.json");
static DIRS: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "vapord-events-{label}-{}-{}",
        std::process::id(),
        DIRS.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fixture_events() -> BTreeMap<String, PoolEvent> {
    let fixtures: serde_json::Value = serde_json::from_str(V1).unwrap();
    serde_json::from_value(fixtures["pool_events"].clone()).unwrap()
}

fn account(id: &str, readiness: AccountReadiness) -> AccountRecord {
    AccountRecord {
        facets: Default::default(),
        id: AccountId(id.into()),
        label: format!("{id}@example.com"),
        provider: ProviderKind::Claude,
        host_id: None,
        pinned_host: None,
        config_dir: None,
        readiness,
        usage: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
    }
}

async fn serve(state: DaemonState) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = serve_tcp(listener, state).await;
    });
    (addr, handle)
}

/// Sends raw request head lines and an optional body; returns status and body.
async fn raw(addr: SocketAddr, head: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let text = String::from_utf8(response).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, body.to_owned())
}

async fn get(addr: SocketAddr, path: &str) -> (u16, String) {
    raw(addr, &format!("GET {path} HTTP/1.1\r\nHost: {addr}"), "").await
}

async fn page(addr: SocketAddr, query: &str) -> Page {
    let (status, body) = get(addr, &format!("/v2/events?{query}")).await;
    assert_eq!(status, 200, "{body}");
    let page: Page = serde_json::from_str(&body).unwrap();
    page
}

async fn all_events(addr: SocketAddr, after: u64) -> Vec<Event> {
    let mut cursor = after;
    let mut out = Vec::new();
    loop {
        let page = page(addr, &format!("after={cursor}&limit=7")).await;
        page.check(cursor, 7).unwrap();
        let done = page.next == cursor;
        out.extend(page.events);
        cursor = page.next;
        if done {
            return out;
        }
    }
}

async fn emit_v1(addr: SocketAddr, event: &PoolEvent) {
    let body = serde_json::to_string(&EmitEventRequest {
        event: event.clone(),
    })
    .unwrap();
    let (status, reply) = raw(
        addr,
        &format!("POST /v1/events/emit HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json"),
        &body,
    )
    .await;
    assert_eq!(status, 204, "{reply}");
}

async fn ws_connect(addr: SocketAddr, path: &str) -> TcpStream {
    let mut ws = TcpStream::connect(addr).await.unwrap();
    let upgrade = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    ws.write_all(upgrade.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        ws.read_exact(&mut byte).await.unwrap();
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    ws
}

async fn ws_text(stream: &mut TcpStream) -> String {
    let read = async {
        let mut hdr = [0u8; 2];
        stream.read_exact(&mut hdr).await.unwrap();
        assert_eq!(hdr[0] & 0x0f, 0x1, "expected a text frame");
        let len = match hdr[1] & 0x7f {
            126 => {
                let mut ext = [0u8; 2];
                stream.read_exact(&mut ext).await.unwrap();
                usize::from(u16::from_be_bytes(ext))
            }
            127 => {
                let mut ext = [0u8; 8];
                stream.read_exact(&mut ext).await.unwrap();
                u64::from_be_bytes(ext) as usize
            }
            n => usize::from(n),
        };
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).await.unwrap();
        String::from_utf8(payload).unwrap()
    };
    tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .expect("a frame within five seconds")
}

// Every v1 broadcast in the fixture reaches the v1 socket with the bytes it had
// before the log existed, and each one is also in the log, marked legacy because it
// came through the released emit route. Changes it causes carry its position.
// spec[verify event.compat.released-readers]
// spec[verify event.log.single]
#[tokio::test]
async fn every_broadcast_is_recorded_and_v1_readers_keep_their_bytes() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let (addr, server) = serve(state).await;
    let mut v1 = ws_connect(addr, "/v1/events").await;
    let first: PoolEvent = serde_json::from_str(&ws_text(&mut v1).await).unwrap();
    assert!(matches!(first, PoolEvent::Snapshot(_)));

    let events = fixture_events();
    let mut expected_types = Vec::new();
    for (name, event) in &events {
        if name == "snapshot" {
            continue;
        }
        emit_v1(addr, event).await;
        expected_types.push(vapor_events::map::from_pool_event(event)[0].event_type);
        if event.is_host_local() {
            continue;
        }
        let bytes = serde_json::to_string(event).unwrap();
        loop {
            let frame = ws_text(&mut v1).await;
            let kind: serde_json::Value = serde_json::from_str(&frame).unwrap();
            if kind["type"] == name.as_str() {
                assert_eq!(frame, bytes, "v1 bytes of {name}");
                break;
            }
        }
    }

    let logged = all_events(addr, 0).await;
    for event_type in &expected_types {
        let event = logged
            .iter()
            .find(|e| e.event_type.as_str() == *event_type && e.cause.is_none())
            .unwrap_or_else(|| panic!("{event_type} is in the log"));
        assert_eq!(event.trust, Trust::Legacy, "{event_type}");
        assert_eq!(event.source, "daemon");
    }
    for caused in logged.iter().filter(|e| e.cause.is_some()) {
        assert_eq!(
            caused.trust,
            Trust::Legacy,
            "a caused event keeps its cause's mark"
        );
        assert!(caused.cause.unwrap() < caused.seq);
    }
    let prompt = "@vapor fix ci lint failure in http router";
    let (_, body) = get(addr, "/v2/events?after=0&limit=500").await;
    assert!(V1.contains(prompt));
    assert!(!body.contains(prompt), "the log never holds the prompt");
    server.abort();
}

// spec[verify naming.compat.features]
#[tokio::test]
async fn the_page_guard_holds_on_every_v2_route() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    state.set_local_token("local-secret".into());
    let (addr, server) = serve(state).await;

    let (status, body) = get(addr, "/v2/meta").await;
    assert_eq!(status, 200, "{body}");
    let meta: Meta = serde_json::from_str(&body).unwrap();
    assert!(meta.has_feature("events"));
    assert!(meta.event_types.iter().any(|t| t.name == "session.ended"));

    for path in [
        "/v2/meta",
        "/v2/events",
        "/v2/events/stream",
        "/v2/triggers",
    ] {
        for extra in [
            "\r\nOrigin: https://evil.example",
            "\r\nOrigin: null",
            "\r\nSec-Fetch-Site: cross-site",
        ] {
            let (status, _) = raw(
                addr,
                &format!("GET {path} HTTP/1.1\r\nHost: {addr}{extra}"),
                "",
            )
            .await;
            assert_eq!(status, 403, "{path} with {extra:?}");
        }
        // A page whose name resolves to 127.0.0.1 sends its own name as Host.
        let (status, _) = raw(
            addr,
            &format!("GET {path} HTTP/1.1\r\nHost: evil.example:{}", addr.port()),
            "",
        )
        .await;
        assert_eq!(status, 403, "{path} with a rebinding Host");
    }
    let post = |extra: &'static str| {
        format!("POST /v2/events HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json{extra}")
    };
    assert_eq!(
        raw(addr, &post(""), "{}").await.0,
        401,
        "a write needs the token"
    );
    assert_eq!(
        raw(addr, &post("\r\nAuthorization: Bearer nope"), "{}")
            .await
            .0,
        401
    );
    assert_eq!(
        raw(addr, &post("\r\nAuthorization: Bearer local-secret"), "{}")
            .await
            .0,
        405,
        "with the token the request reaches the route, which takes no writes yet"
    );
    assert_eq!(
        raw(
            addr,
            &format!("POST /v2/events HTTP/1.1\r\nHost: {addr}\r\nContent-Type: text/plain\r\nAuthorization: Bearer local-secret"),
            "{}"
        )
        .await
        .0,
        403
    );
    // v1 routes keep today's behaviour for released clients.
    assert_eq!(
        raw(
            addr,
            &format!("GET /v1/health HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://evil.example"),
            ""
        )
        .await
        .0,
        200
    );
    assert_eq!(
        get(addr, "/v2/events?cursor=1").await.0,
        400,
        "unknown parameters are refused"
    );
    server.abort();
}

// A reader that holds only its position reads part of the log, the daemon stops and
// starts again on the same files, and the reader resumes: it receives every later
// event once, in order.
// spec[verify event.log.single]
#[tokio::test]
async fn a_reader_resumes_by_cursor_across_a_daemon_restart() {
    let dir = temp_dir("restart");
    let pool = dir.join("pool.json");
    let first =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(pool.clone()), None).unwrap();
    for n in 0..5 {
        first
            .upsert_account(account(&format!("claude:h{n}"), AccountReadiness::Ready))
            .await
            .unwrap();
    }
    let (addr, server) = serve(first.clone()).await;
    let part = page(addr, "after=0&limit=3").await;
    assert_eq!(part.events.len(), 3);
    let cursor = part.next;
    let mut seen: Vec<u64> = part.events.iter().map(|e| e.seq).collect();
    first.persist_tasks().await.unwrap();
    server.abort();
    let _ = server.await;
    drop(first);

    let second = DaemonState::load_or_new(RoutingPolicy::default(), Some(pool), None).unwrap();
    second.reconcile_event_log().await.unwrap();
    second
        .upsert_account(account("claude:h9", AccountReadiness::Ready))
        .await
        .unwrap();
    let (addr, server) = serve(second).await;
    let rest = all_events(addr, cursor).await;
    seen.extend(rest.iter().map(|e| e.seq));
    let expected: Vec<u64> = (1..=*seen.last().unwrap()).collect();
    assert_eq!(seen, expected, "every position once, in order");
    assert!(
        rest.iter()
            .any(|e| e.subject.to_string() == "harness/claude:h9"),
        "events after the restart follow on"
    );
    server.abort();
    let _ = std::fs::remove_dir_all(dir);
}

// The daemon recorded a harness change, then stopped before the pool file was
// written. At the next start the pool file disagrees with the log, and the daemon
// records exactly one correcting event.
// spec[verify event.log.keyed]
#[tokio::test]
async fn start_up_records_one_correction_for_a_lost_pool_write() {
    let dir = temp_dir("reconcile");
    let pool = dir.join("pool.json");
    let state =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(pool.clone()), None).unwrap();
    let ready = state
        .upsert_account(account("claude:work", AccountReadiness::Ready))
        .await
        .unwrap();
    assert_eq!(
        state.reconcile_event_log().await.unwrap(),
        0,
        "log and pool agree"
    );
    // The change reaches the log, and the process stops before `persist` runs.
    let mut held = ready.clone();
    held.readiness = AccountReadiness::Held {
        reason: "held by operator".into(),
    };
    state.emit_event(PoolEvent::AccountUpdated(held));
    drop(state);

    let restarted = DaemonState::load_or_new(RoutingPolicy::default(), Some(pool), None).unwrap();
    assert_eq!(restarted.reconcile_event_log().await.unwrap(), 1);
    assert_eq!(
        restarted.reconcile_event_log().await.unwrap(),
        0,
        "once only"
    );
    let (addr, server) = serve(restarted).await;
    let page = page(addr, "after=0&type=harness.updated").await;
    let last = page.events.last().unwrap();
    assert_eq!(last.data["reconciled"], true);
    assert_eq!(last.data["readiness"], "ready", "the loaded state wins");
    assert_eq!(last.trust, Trust::Internal);
    server.abort();
    let _ = std::fs::remove_dir_all(dir);
}

// The stream replays after the reader's position and then sends new events as they
// are recorded; removing a harness records `harness.removed`.
#[tokio::test]
async fn the_stream_replays_then_follows_and_page_reads_can_wait() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    state
        .upsert_account(account("claude:a", AccountReadiness::Ready))
        .await
        .unwrap();
    let (addr, server) = serve(state.clone()).await;
    let mut ws = ws_connect(addr, "/v2/events/stream?after=0").await;
    let frame: StreamFrame = serde_json::from_str(&ws_text(&mut ws).await).unwrap();
    let StreamFrame::Event { event } = frame else {
        panic!("expected an event frame");
    };
    assert_eq!(event.seq, 1);
    assert_eq!(event.event_type.as_str(), "harness.updated");

    let head = page(addr, "after=0").await.head;
    let waiting = tokio::spawn(async move { page(addr, &format!("after={head}&wait=5")).await });
    state
        .remove_account(&AccountId("claude:a".into()), true)
        .await
        .unwrap();
    let frame: StreamFrame = serde_json::from_str(&ws_text(&mut ws).await).unwrap();
    let StreamFrame::Event { event } = frame else {
        panic!("expected an event frame");
    };
    assert_eq!(event.event_type.as_str(), "harness.removed");
    assert_eq!(event.subject.to_string(), "harness/claude:a");
    let woke = waiting.await.unwrap();
    assert_eq!(woke.events.first().map(|e| e.seq), Some(event.seq));
    server.abort();
}
