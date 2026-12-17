// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The event log over the daemon's own routes: every broadcast is recorded while v1
//! readers receive what they did before, the page guard holds on every `/v2` route,
//! readers resume by cursor across a restart and learn of retention through a gap,
//! start-up reconciliation corrects a lost pool write and nothing else, a locked
//! database never holds up a broadcast, and shutdown never waits on a reader.
//!
//! These run inside the `daemon_api` test binary: cargo runs test binaries one after
//! another, so a binary of their own would add its start-up to the suite's wall time.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use vapor_core::RoutingPolicy;
use vapor_events::{Event, Meta, Page, Retention, StreamFrame, Trust};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, AdoptSessionRequest,
    EmitEventRequest, ModelTier, PoolEvent, ProviderKind, SessionActivity, SessionId, TaskRecord,
};
use vapord::http::{serve_tcp, serve_tcp_with_shutdown};
use vapord::state::DaemonState;

const V1: &str = include_str!("../../../vapor-proto/fixtures/v1.json");
fn temp_dir(label: &str) -> crate::support::TempDir {
    crate::support::TempDir::new(&format!("vapord-events-{label}"))
}

fn fixture_events() -> BTreeMap<String, PoolEvent> {
    let fixtures: serde_json::Value = serde_json::from_str(V1).unwrap();
    serde_json::from_value(fixtures["pool_events"].clone()).unwrap()
}

fn find_db(dir: &std::path::Path) -> PathBuf {
    for entry in walk(dir) {
        if entry.file_name().is_some_and(|name| name == "vapor.db") {
            return entry;
        }
    }
    panic!("no vapor.db under {dir:?}");
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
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

// Every v1 broadcast in the fixture reaches the v1 socket as the fixture writes it
// (the fixture tests in vapor-proto pin the bytes), and each one is also in the log,
// marked legacy because it came through the released emit route. Changes it causes
// carry its position and keep the mark. The two host-local reports are recorded and
// never broadcast.
// spec[verify event.compat.released-readers]
// spec[verify event.log.single]
// spec[verify event.trust.legacy]
#[tokio::test]
async fn every_broadcast_is_recorded_and_v1_readers_receive_the_fixture_events() {
    let state = crate::refusing_state();
    let (addr, server) = serve(state).await;
    let mut v1 = ws_connect(addr, "/v1/events").await;
    let first: PoolEvent = serde_json::from_str(&ws_text(&mut v1).await).unwrap();
    assert!(matches!(first, PoolEvent::Snapshot(_)));

    let fixtures: serde_json::Value = serde_json::from_str(V1).unwrap();
    let events = fixture_events();
    let mut expected_types = Vec::new();
    for (name, event) in &events {
        if name == "snapshot" {
            continue;
        }
        emit_v1(addr, event).await;
        expected_types.push(vapor_events::map::from_pool_event(event, None)[0].event_type);
        if event.is_host_local() {
            continue;
        }
        loop {
            let frame: serde_json::Value = serde_json::from_str(&ws_text(&mut v1).await).unwrap();
            assert!(
                !events
                    .iter()
                    .any(|(local, e)| e.is_host_local() && frame["type"] == local.as_str()),
                "a host-local report reached the v1 socket: {frame}"
            );
            if frame["type"] == name.as_str() {
                assert_eq!(frame, fixtures["pool_events"][name], "v1 event {name}");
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

// The feature list is the one capability probe: `events` and `triggers` are on it,
// with the log's identity and its latest position, and no open name space is
// offered yet.
// spec[verify naming.compat.features]
#[tokio::test]
async fn the_meta_route_lists_the_events_feature_and_the_log() {
    let dir = temp_dir("meta");
    let state =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
            .unwrap()
            .with_rex_client(std::sync::Arc::new(crate::RefusingRex));
    state
        .upsert_account(account("claude:a", AccountReadiness::Ready))
        .await
        .unwrap();
    let (addr, server) = serve(state).await;
    let (status, body) = get(addr, "/v2/meta").await;
    assert_eq!(status, 200, "{body}");
    let meta: Meta = serde_json::from_str(&body).unwrap();
    assert!(meta.has_feature("local-dispatch-provider-receipts-v1"));
    let reminders = std::env::var("VAPOR_MISSION_CHECKPOINT_REMINDERS").as_deref() == Ok("1");
    assert!(meta.has_feature(vapor_proto::dispatch::WRITING_FEATURE));
    assert_eq!(meta.features.len(), 37 + usize::from(reminders));
    assert!(meta.has_feature(vapor_providers::rex_recovery::FEATURE));
    assert_eq!(
        meta.has_feature(vapor_proto::session_approval::CHECKPOINT_FEATURE),
        reminders
    );
    assert!(meta.has_feature(vapor_proto::selection_effects::FUEL_FEATURE));
    assert!(meta.has_feature(vapor_proto::session_approval::FEATURE));
    assert!(meta.has_feature(vapor_proto::session_approval::ENROLL_FEATURE));
    assert!(meta.has_feature(vapor_proto::session_input::FEATURE));
    assert!(meta.features.iter().any(|feature| {
        feature.name == vapor_proto::session_approval::FEATURE
            && feature
                .levels
                .iter()
                .any(|level| level == "launch-choice-v1")
    }));
    assert!(meta.has_feature(vapor_proto::forum_claim::FEATURE));
    assert!(meta.has_feature(vapor_proto::dispatch::DISPATCH_RECEIPTS_FEATURE));
    assert!(meta.has_feature(vapor_proto::selection_effects::FEATURE));
    assert!(meta.has_feature(vapor_notify::LOCAL_ANSWER_FEATURE));
    assert!(meta.has_feature(vapor_proto::session_views::READ_FEATURE));
    assert!(meta.has_feature(vapor_proto::session_views::SUBSCRIPTIONS_FEATURE));
    assert!(meta.has_feature(vapor_proto::fuel_views::READ_FEATURE));
    assert!(meta.has_feature("local-field-fuel-marks-v1"));
    assert!(meta.has_feature(vapor_proto::chapters::COMPLETION_FEATURE));
    assert!(meta.has_feature("local-forum-quotes-v1"));
    assert!(meta.has_feature("local-forum-quotes-origin-session-v1"));
    assert!(meta.has_feature(vapor_proto::chapters::FEATURE));
    assert!(meta.has_feature(vapor_proto::chapters::SUMMARIES_FEATURE));
    assert!(meta.has_feature(vapor_proto::chapters::BOUND_SUMMARIES_FEATURE));
    assert!(meta.has_feature(vapor_proto::chapters::REPLY_EXCERPT_FEATURE));
    assert!(meta.has_feature(vapor_proto::chapters::ORIGINAL_FEATURE));
    assert!(meta.has_feature("history-auto-summaries-v1"));
    assert!(meta.has_feature(vapor_proto::panel::FEATURE));
    assert!(meta.has_feature("notes-v1"));
    assert!(meta.has_feature("notes-library-v1"));
    assert!(meta.has_feature("links-v1"));
    assert!(meta.has_feature(vapor_proto::dispatch::MODEL_SELECTION_FEATURE));
    assert!(meta.has_feature(vapor_proto::search::HISTORY_HYBRID_FEATURE));
    assert!(meta.has_feature("confirmed-session-archive"));
    assert!(meta.has_feature("events") && meta.has_feature("triggers"));
    assert!(meta.has_feature("reports") && meta.has_feature("notifications"));
    assert!(!meta.has_feature("rename"));
    assert!(meta.has_feature("account-discovery"));
    assert!(meta.has_feature("update"));
    // The update handshake: the release, its protocol range, nothing pending, and no
    // session running.
    assert_eq!(meta.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(meta.daemon_protocol, Some(vapor_events::DAEMON_PROTOCOL));
    assert_eq!(meta.live_sessions, Some(0));
    assert_eq!(meta.running_jobs, Some(0));
    assert_eq!(meta.log.id.len(), 32);
    assert_eq!(meta.log.head, 1);
    assert_eq!((meta.log.lost, meta.log.last_lost), (0, None));
    assert!(
        meta.event_types
            .iter()
            .any(|t| t.name == "session.switch.committed")
    );
    let raw: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(raw.get("open_prefixes").is_none());
    assert_eq!(raw["updatePending"], serde_json::Value::Null);
    assert_eq!(
        raw["daemonProtocol"],
        serde_json::json!({"min": 1, "max": 1})
    );
    assert_eq!(page(addr, "after=0").await.log, meta.log.id);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn the_page_guard_holds_on_every_v2_route() {
    let state = crate::refusing_state();
    state.set_local_token("local-secret".into());
    let (addr, server) = serve(state).await;

    // A caller cannot bypass the host's startup choice by skipping discovery.
    let reminder = format!(
        "POST /v2/session-approval/mission-checkpoint HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAuthorization: Bearer local-secret"
    );
    let opted_in = std::env::var("VAPOR_MISSION_CHECKPOINT_REMINDERS").as_deref() == Ok("1");
    assert_eq!(
        raw(addr, &reminder, "{}").await.0,
        if opted_in { 400 } else { 404 }
    );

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
// spec[verify event.log.order]
// spec[verify event.cursor.resume]
#[tokio::test]
async fn a_reader_resumes_by_cursor_across_a_daemon_restart() {
    let dir = temp_dir("restart");
    let pool = dir.join("pool.json");
    let first = DaemonState::load_or_new(RoutingPolicy::default(), Some(pool.clone()), None)
        .unwrap()
        .with_rex_client(std::sync::Arc::new(crate::RefusingRex));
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

    let second = DaemonState::load_or_new(RoutingPolicy::default(), Some(pool), None)
        .unwrap()
        .with_rex_client(std::sync::Arc::new(crate::RefusingRex));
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
    let _ = server.await;
}

// The daemon recorded a harness change, then stopped before the pool file was
// written. At the next start the pool file disagrees with the log, and the daemon
// records exactly one correcting event.
// spec[verify event.log.reconcile]
#[tokio::test]
async fn start_up_records_one_correction_for_a_lost_pool_write() {
    let dir = temp_dir("reconcile");
    let pool = dir.join("pool.json");
    let state = DaemonState::load_or_new(RoutingPolicy::default(), Some(pool.clone()), None)
        .unwrap()
        .with_rex_client(std::sync::Arc::new(crate::RefusingRex));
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

    let restarted = DaemonState::load_or_new(RoutingPolicy::default(), Some(pool), None)
        .unwrap()
        .with_rex_client(std::sync::Arc::new(crate::RefusingRex));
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
    let _ = server.await;
}

// The stream replays after the reader's position and then sends new events as they
// are recorded; removing a harness records `harness.removed`.
#[tokio::test]
async fn the_stream_replays_then_follows_and_page_reads_can_wait() {
    let state = crate::refusing_state();
    state
        .upsert_account(account("claude:a", AccountReadiness::Ready))
        .await
        .unwrap();
    let (addr, server) = serve(state.clone()).await;
    let mut ws = ws_connect(addr, "/v2/events/stream?after=0").await;
    let frame: StreamFrame = serde_json::from_str(&ws_text(&mut ws).await).unwrap();
    let StreamFrame::Hello { head, .. } = frame else {
        panic!("expected the hello frame first");
    };
    assert_eq!(head, 1);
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

fn lease_request(state: &DaemonState, session: &str) -> AcquireLeaseRequest {
    AcquireLeaseRequest {
        session_id: SessionId(session.into()),
        host_id: state.host_id().clone(),
        provider: ProviderKind::Claude,
        tier: ModelTier::Frontier,
        exclude_accounts: vec![],
        allow_model_fallback: true,
        allow_cross_provider: false,
        has_queued_images: false,
        ttl_secs: 3600,
    }
}

// Two states the log once mistook for lost writes: session counts that a lease
// changes with no `AccountUpdated`, and an unchanged harness whose last row retention
// removed. Clean restarts record no correction for either.
// spec[verify event.log.reconcile]
#[tokio::test]
async fn clean_restarts_record_no_corrections_after_leases_or_retention() {
    let dir = temp_dir("clean");
    let pool = dir.join("pool.json");
    let state = DaemonState::load_or_new(RoutingPolicy::default(), Some(pool.clone()), None)
        .unwrap()
        .with_rex_client(std::sync::Arc::new(crate::RefusingRex));
    for n in 0..3 {
        state
            .upsert_account(account(&format!("claude:h{n}"), AccountReadiness::Ready))
            .await
            .unwrap();
    }
    let lease = state
        .acquire_lease(lease_request(&state, "s1"))
        .await
        .unwrap();
    assert!(lease.is_some());
    state.persist().await.unwrap();
    state.persist_tasks().await.unwrap();
    drop(state);
    for _ in 0..2 {
        let restarted =
            DaemonState::load_or_new(RoutingPolicy::default(), Some(pool.clone()), None)
                .unwrap()
                .with_rex_client(std::sync::Arc::new(crate::RefusingRex));
        assert_eq!(restarted.reconcile_event_log().await.unwrap(), 0);
    }
    let restarted = DaemonState::load_or_new(RoutingPolicy::default(), Some(pool.clone()), None)
        .unwrap()
        .with_rex_client(std::sync::Arc::new(crate::RefusingRex));
    let everything = Retention {
        max_age_ms: 0,
        max_rows: 0,
    };
    let removed = restarted
        .vapor_store()
        .unwrap()
        .prune_events(everything, u64::MAX / 2)
        .unwrap();
    assert!(removed > 0);
    drop(restarted);
    let restarted = DaemonState::load_or_new(RoutingPolicy::default(), Some(pool), None)
        .unwrap()
        .with_rex_client(std::sync::Arc::new(crate::RefusingRex));
    assert_eq!(restarted.reconcile_event_log().await.unwrap(), 0);
}

/// A clock that moves only when a wait pauses on it, by the pause's step.
#[derive(Default)]
struct Stepping {
    moved: std::sync::Mutex<Duration>,
}

static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

impl Stepping {
    fn moved(&self) -> Duration {
        *self.moved.lock().unwrap()
    }
}

impl vapor_store::WaitClock for Stepping {
    fn now(&self) -> Instant {
        *START.get_or_init(Instant::now) + self.moved()
    }

    fn pause(&self, step: Duration) {
        *self.moved.lock().unwrap() += step;
        std::thread::yield_now();
    }
}

// Another process holds `vapor.db`'s write lock, and the daemon's own store write
// waits on it holding the store's lock. Each broadcast still goes out while that write
// is waiting: the emit gives up on the log at its own 50 ms deadline, on a clock that
// moves only while the emit waits, instead of waiting for the store. Nothing here
// reads the wall clock: the store answers a lookup that has no time to wait only while
// its lock is free, so every emit starts with the lock held; and the other process
// keeps its lock until every emit has returned, so an emit that waited for the store
// would return only after the store's write gave up, and `is_finished` shows it.
// `/v2/meta` counts the events the log could not record. The store's write waits on
// SQLite's own busy timeout, five seconds of wall time, as it does in the daemon; the
// other process rolls back well before that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locked_database_never_holds_up_a_broadcast_and_the_loss_is_counted() {
    let dir = temp_dir("locked");
    let state =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
            .unwrap()
            .with_rex_client(std::sync::Arc::new(crate::RefusingRex));
    let clock = std::sync::Arc::new(Stepping::default());
    state.set_event_clock(clock.clone());
    let head = state.vapor_store().unwrap().event_head().unwrap();
    let mut rx = state.subscribe();
    let other = vapor_store::sqlite_ffi::open_raw_for_tests(find_db(&dir)).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let db = state.vapor_store().unwrap();
    let writer = {
        let db = db.clone();
        let fixtures: serde_json::Value = serde_json::from_str(V1).unwrap();
        let task: TaskRecord = serde_json::from_value(fixtures["task_record"].clone()).unwrap();
        std::thread::spawn(move || db.upsert_task(&task))
    };
    let spent = vapor_store::Deadline::system(Duration::ZERO);
    while db.get_task_until("probe", &spent).is_ok() {
        std::thread::yield_now();
    }

    for n in 0..3 {
        let before = clock.moved();
        state.emit_event(PoolEvent::LeaseReleased {
            token: vapor_proto::LeaseToken(n),
            session_id: SessionId(format!("locked-{n}")),
        });
        assert_eq!(
            clock.moved() - before,
            Duration::from_millis(50),
            "emit {n} gave up on the log at its deadline"
        );
        assert!(
            !writer.is_finished(),
            "emit {n} returned only after the store's write gave up waiting"
        );
        assert!(matches!(rx.try_recv(), Ok(PoolEvent::LeaseReleased { .. })));
    }
    other.execute_batch("ROLLBACK").unwrap();
    drop(other);
    writer.join().unwrap().unwrap();

    assert_eq!(db.event_head().unwrap(), head);
    let (addr, server) = serve(state).await;
    let (_, body) = get(addr, "/v2/meta").await;
    let meta: Meta = serde_json::from_str(&body).unwrap();
    assert_eq!(meta.log.lost, 3);
    assert!(meta.log.last_lost.is_some());
    server.abort();
    let _ = server.await;
}

// A page wait and a stream are open when the daemon shuts down. The page wait answers,
// the stream is sent a Close frame, and the server finishes well before a service
// manager would kill it.
#[tokio::test]
async fn shutdown_does_not_wait_on_an_open_page_wait_or_stream() {
    let state = crate::refusing_state();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve_tcp_with_shutdown(
        listener,
        state.clone(),
        async move {
            let _ = stopped.await;
        },
    ));
    let mut waiter = TcpStream::connect(addr).await.unwrap();
    waiter
        .write_all(
            format!("GET /v2/events?after=0&wait=25 HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut ws = ws_connect(addr, "/v2/events/stream?after=0").await;
    let hello: StreamFrame = serde_json::from_str(&ws_text(&mut ws).await).unwrap();
    assert!(matches!(hello, StreamFrame::Hello { .. }));
    // Both readers are following the log before the stop.
    tokio::time::timeout(Duration::from_secs(5), async {
        while state.event_followers() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the page wait and the stream follow the log");

    let started = Instant::now();
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the server finishes")
        .unwrap()
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    let mut reply = Vec::new();
    waiter.read_to_end(&mut reply).await.unwrap();
    assert!(String::from_utf8_lossy(&reply).starts_with("HTTP/1.1 200"));
    // An upgraded socket does not hold up graceful shutdown, so only this frame shows
    // the stream itself was ended.
    let mut hdr = [0u8; 2];
    tokio::time::timeout(Duration::from_secs(5), ws.read_exact(&mut hdr))
        .await
        .expect("a frame after the stop")
        .unwrap();
    assert_eq!(hdr[0] & 0x0f, 0x8, "expected a Close frame");
}

// A reader behind retention meets one gap, on a page and on the stream, then reads on.
// spec[verify event.cursor.resume]
#[tokio::test]
async fn a_reader_behind_retention_gets_a_gap_on_pages_and_the_stream() {
    let state = crate::refusing_state();
    for n in 0..4 {
        state.emit_event(PoolEvent::TaskRemoved {
            task_id: format!("t{n}"),
        });
    }
    let keep_two = Retention {
        max_age_ms: u64::MAX,
        max_rows: 2,
    };
    assert_eq!(
        state
            .vapor_store()
            .unwrap()
            .prune_events(keep_two, 0)
            .unwrap(),
        2
    );
    let (addr, server) = serve(state).await;
    let behind = page(addr, "after=1").await;
    assert_eq!(behind.gap, Some(vapor_events::Gap { from: 2, to: 2 }));
    assert_eq!(
        behind.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![3, 4]
    );
    behind.check(1, 100).unwrap();

    let mut ws = ws_connect(addr, "/v2/events/stream?after=0").await;
    let mut got = Vec::new();
    for _ in 0..4 {
        got.push(serde_json::from_str::<StreamFrame>(&ws_text(&mut ws).await).unwrap());
    }
    assert!(matches!(got[0], StreamFrame::Hello { head: 4, .. }));
    assert_eq!(got[1], StreamFrame::Gap { from: 1, to: 2 });
    let seqs: Vec<u64> = got[2..]
        .iter()
        .map(|frame| match frame {
            StreamFrame::Event { event } => event.seq,
            other => panic!("expected an event, got {other:?}"),
        })
        .collect();
    assert_eq!(seqs, vec![3, 4]);
    server.abort();
}

// One session has one subject. The wrapper's reports name its own session id; the
// log files them under the session record, as the record's own updates are, and
// keeps the wrapper's id in `data.wrapper_session`.
// spec[verify event.envelope.subject]
#[tokio::test]
async fn wrapper_reports_and_record_updates_share_the_session_subject() {
    let state = crate::refusing_state();
    state
        .upsert_account(account("claude:work", AccountReadiness::Ready))
        .await
        .unwrap();
    let record = state
        .adopt_session(AdoptSessionRequest {
            native_session_id: None,
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: SessionId("wrap-1".into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: "/work/project".into(),
            rex_session: None,
            rex_block: None,
        })
        .await
        .unwrap();
    assert_ne!(record.id, "wrap-1");
    state.emit_event(PoolEvent::SessionStatus {
        session_id: SessionId("wrap-1".into()),
        activity: SessionActivity::Working,
        attention: None,
        detail: None,
    });
    state.emit_event(PoolEvent::SessionTitle {
        session_id: SessionId("wrap-1".into()),
        title: "a title".into(),
    });
    state.emit_event(PoolEvent::SessionStatus {
        session_id: SessionId("nobody".into()),
        activity: SessionActivity::Idle,
        attention: None,
        detail: None,
    });
    let (addr, server) = serve(state).await;
    let events = all_events(addr, 0).await;
    let subject = format!("session/{}", record.id);
    for event_type in [
        "session.updated",
        "session.activity.changed",
        "session.titled",
    ] {
        let event = events
            .iter()
            .find(|e| e.event_type.as_str() == event_type)
            .unwrap_or_else(|| panic!("{event_type} is in the log"));
        assert_eq!(event.subject.to_string(), subject, "{event_type}");
        assert_eq!(event.refs.session.as_deref(), Some(record.id.as_str()));
    }
    let titled = events
        .iter()
        .find(|e| e.event_type.as_str() == "session.titled")
        .unwrap();
    assert_eq!(titled.data["wrapper_session"], "wrap-1");
    // Background work (naming the session) can record after the reports.
    let unknown = events
        .iter()
        .find(|e| e.data["wrapper_session"] == "nobody")
        .expect("the report with no record is in the log");
    assert_eq!(unknown.subject.to_string(), "wrapper-session/nobody");
    assert_eq!(unknown.refs.session, None);
    server.abort();
}
