// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The wrapper's report route over the daemon's own HTTP: a report sent with the
//! local token is answered with the session's wrapper and session tokens; a session
//! ending reported with the wrapper token is trusted, where the same ending through
//! the v1 emit route is marked legacy; a repeated report is applied once, also after
//! a restart; each token is refused where it may not write; and a report drives the
//! same broadcast as the v1 route.
//!
//! These run inside the `daemon_api` test binary.

use std::net::SocketAddr;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use vapor_core::RoutingPolicy;
use vapor_events::{Event, Meta, Page};
use vapor_proto::{
    AccountId, AdoptSessionRequest, EmitEventRequest, PoolEvent, ProviderKind, SessionId,
};
use vapord::http::serve_tcp;
use vapord::state::DaemonState;

const TOKEN: &str = "local-secret";
fn temp_dir(label: &str) -> crate::support::TempDir {
    crate::support::TempDir::new(&format!("vapord-reports-{label}"))
}

async fn serve_owned(state: DaemonState, token: &str) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    state.set_local_token(token.into());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = serve_tcp(listener, state).await;
    });
    (addr, handle)
}

async fn serve(state: DaemonState, token: &str) -> SocketAddr {
    serve_owned(state, token).await.0
}

async fn raw(addr: SocketAddr, head: &str, body: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let text = String::from_utf8_lossy(&response).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn post(addr: SocketAddr, token: &str, path: &str, body: &str) -> (u16, Value) {
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}"
    );
    raw(addr, &head, body).await
}

fn event_type(event: &PoolEvent) -> &'static str {
    match event {
        PoolEvent::SessionStarted { .. } => "session.started",
        PoolEvent::SessionEnded { .. } => "session.ended",
        PoolEvent::SessionTitle { .. } => "session.titled",
        PoolEvent::NativeSessionCopied(_) => "session.native.copied",
        PoolEvent::SwitchAttemptRejected(_) => "session.switch.attempt.rejected",
        PoolEvent::SwitchMissed(miss) if miss.why.failed() => "session.switch.failed",
        PoolEvent::SwitchMissed(_) => "session.switch.cancelled",
        PoolEvent::ScreenRedrawn(_) => "session.screen.redrawn",
        _ => "session.updated",
    }
}

async fn report(addr: SocketAddr, token: &str, id: &str, event: &PoolEvent) -> (u16, Value) {
    let body = json!({"id": id, "type": event_type(event), "event": event});
    post(addr, token, "/v2/events/reports", &body.to_string()).await
}

async fn emit_v1(addr: SocketAddr, event: &PoolEvent) {
    let body = serde_json::to_string(&EmitEventRequest {
        event: event.clone(),
    })
    .unwrap();
    let head =
        format!("POST /v1/events/emit HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json");
    assert_eq!(raw(addr, &head, &body).await.0, 204);
}

async fn get(addr: SocketAddr, path: &str) -> Value {
    let (status, body) = raw(addr, &format!("GET {path} HTTP/1.1\r\nHost: {addr}"), "").await;
    assert_eq!(status, 200, "GET {path}: {body}");
    body
}

async fn events_of(addr: SocketAddr, event_type: &str) -> Vec<Event> {
    let body = get(
        addr,
        &format!("/v2/events?after=0&limit=500&type={event_type}"),
    )
    .await;
    serde_json::from_value::<Page>(body).unwrap().events
}

fn started(session: &str) -> PoolEvent {
    PoolEvent::SessionStarted {
        session_id: SessionId(session.into()),
        account_id: AccountId("claude:work".into()),
        provider: ProviderKind::Claude,
        cwd: "/w".into(),
        started_at_secs: 1_765_000_000,
    }
}

fn ended(session: &str) -> PoolEvent {
    PoolEvent::SessionEnded {
        session_id: SessionId(session.into()),
        account_id: AccountId("claude:work".into()),
        provider: ProviderKind::Claude,
        cwd: "/w".into(),
        exit_code: 1,
        transcript_path: Some("/w/transcript.jsonl".into()),
        duration_secs: 30,
    }
}

/// Registers a session a person started by hand, as the wrapper does first.
async fn adopt(state: &DaemonState, session: &str) {
    state
        .adopt_session(AdoptSessionRequest {
            native_session_id: None,
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: SessionId(session.into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            rex_session: None,
            rex_block: None,
        })
        .await
        .unwrap();
}

// A session's end is recorded once however often the wrapper repeats its report. The
// same ending through the v1 emit route, as a forger or a released wrapper sends it, is
// recorded `legacy`.
#[tokio::test]
async fn a_reported_session_ending_is_recorded_once_and_the_v1_copy_is_marked() {
    let state = crate::refusing_state();
    let addr = serve(state.clone(), TOKEN).await;
    let meta: Meta = serde_json::from_value(get(addr, "/v2/meta").await).unwrap();
    assert!(meta.has_feature("reports"));
    adopt(&state, "s1").await;

    let (status, first) = report(addr, TOKEN, "r1", &started("s1")).await;
    assert_eq!(status, 200, "{first}");
    let wrapper = first["wrapper_token"].as_str().unwrap().to_owned();
    let session = first["session_token"].as_str().unwrap().to_owned();
    assert_ne!(wrapper, session);
    assert_ne!(wrapper, TOKEN);
    let (status, answer) = report(addr, &wrapper, "r2", &ended("s1")).await;
    assert_eq!(status, 200, "{answer}");
    assert!(
        answer.get("wrapper_token").is_none(),
        "only the person's report is answered with tokens"
    );
    // The wrapper did not hear the answer and sends it again: the same answer, and
    // nothing recorded or broadcast twice.
    assert_eq!(
        report(addr, &wrapper, "r2", &ended("s1")).await,
        (200, answer)
    );
    // A repeat of the first report answers with the same pair.
    assert_eq!(
        report(addr, TOKEN, "r1", &started("s1")).await,
        (200, first)
    );

    let ends = events_of(addr, "session.ended").await;
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].trust.as_str(), "internal");
    assert_eq!(ends[0].id, "report/s1/r2");
    assert_eq!(events_of(addr, "session.started").await.len(), 1);

    // The same ending again through v1, as after a fallback.
    emit_v1(addr, &ended("s1")).await;
    let ends = events_of(addr, "session.ended").await;
    assert_eq!(ends.len(), 2);
    assert_eq!(ends[1].trust.as_str(), "legacy");
}

// Each token writes only what it may: a wrapper token reports its own session only;
// a session token reports nothing; a token the daemon did not issue is refused; and
// the route refuses bad reports with the limit named, and pages, as every /v2 route
// does. Nothing refused is recorded.
#[tokio::test]
async fn each_token_is_refused_where_it_may_not_write() {
    let state = crate::refusing_state();
    let addr = serve(state.clone(), TOKEN).await;
    adopt(&state, "s1").await;
    let (_, pair) = report(addr, TOKEN, "r1", &started("s1")).await;
    let wrapper = pair["wrapper_token"].as_str().unwrap().to_owned();
    let session = pair["session_token"].as_str().unwrap().to_owned();
    let head = get(addr, "/v2/meta").await["log"]["head"].clone();

    let (status, body) = report(addr, &wrapper, "r2", &ended("s2")).await;
    assert_eq!(
        (status, body["error"].as_str().unwrap()),
        (403, "a wrapper token reports only its own session")
    );
    let (status, body) = report(addr, &session, "r2", &ended("s1")).await;
    assert_eq!(status, 403, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("session token cannot send")
    );
    let (status, _) = report(
        addr,
        "vapor-wrapper-0000000000000000.00",
        "r2",
        &ended("s1"),
    )
    .await;
    assert_eq!(status, 401);
    let event = serde_json::to_value(ended("s1")).unwrap();
    let long = "r".repeat(65);
    for (body, expect) in [
        (
            json!({"id": "r3", "type": "session.started", "event": event}),
            "type is session.ended",
        ),
        (
            json!({"id": "r3", "type": "session.ended", "event": event, "trust": "internal"}),
            "does not take",
        ),
        (
            json!({"id": long, "type": "session.ended", "event": event}),
            "1 to 64",
        ),
        (
            json!({"id": "r 3", "type": "session.ended", "event": event}),
            "1 to 64",
        ),
        (
            json!({"id": "r3", "type": "session.removed", "event": {"type": "task_removed", "task_id": "x"}}),
            "a report is one of",
        ),
        (
            json!({"id": "r3", "type": "session.ended", "event": {"type": "session_ended"}}),
            "event:",
        ),
    ] {
        let (status, answer) = post(addr, &wrapper, "/v2/events/reports", &body.to_string()).await;
        assert_eq!(status, 400, "{body}: {answer}");
        assert!(
            answer["error"].as_str().unwrap().contains(expect),
            "{answer}"
        );
    }
    let huge =
        json!({"id": "r3", "type": "session.ended", "event": event, "pad": "x".repeat(70_000)});
    assert_eq!(
        post(addr, &wrapper, "/v2/events/reports", &huge.to_string())
            .await
            .0,
        413
    );
    let page = format!(
        "POST /v2/events/reports HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAuthorization: Bearer {wrapper}\r\nOrigin: https://evil.example"
    );
    let body = json!({"id": "r3", "type": "session.ended", "event": event}).to_string();
    assert_eq!(raw(addr, &page, &body).await.0, 403);
    assert_eq!(
        get(addr, "/v2/meta").await["log"]["head"],
        head,
        "nothing refused was recorded"
    );
}

/// The broadcasts a subscriber has received so far, as v1 sends them.
fn drain(rx: &mut tokio::sync::broadcast::Receiver<PoolEvent>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(event) = rx.try_recv() {
        out.push(serde_json::to_value(event).unwrap());
    }
    out
}

/// A broadcast with what differs between two sessions taken out: the session ids,
/// the record's id, and its times.
fn shape(mut value: Value, session: &str) -> String {
    if let Some(map) = value.as_object_mut() {
        for key in [
            "id",
            "created_at_secs",
            "updated_at_secs",
            "last_activity_secs",
            "pid",
        ] {
            map.remove(key);
        }
        // The second in which the state began, which the two events may not share. A record whose
        // state began in the second of its last update has none.
        if let Some(facets) = map.get_mut("facets").and_then(Value::as_object_mut) {
            facets.remove("vapor.state_since_secs");
            if facets.is_empty() {
                map.remove("facets");
            }
        }
    }
    value.to_string().replace(session, "S")
}

// A report and a v1 emit of the same lifecycle facts change the session table the
// same way and send v1 subscribers the same broadcasts.
#[tokio::test]
async fn a_report_drives_the_same_broadcast_as_the_v1_route() {
    let state = crate::refusing_state();
    let addr = serve(state.clone(), TOKEN).await;
    adopt(&state, "s1").await;
    adopt(&state, "s2").await;
    let mut rx = state.subscribe();
    let (_, pair) = report(addr, TOKEN, "r1", &started("s1")).await;
    let wrapper = pair["wrapper_token"].as_str().unwrap().to_owned();
    report(addr, &wrapper, "r2", &ended("s1")).await;
    let reported = drain(&mut rx);
    emit_v1(addr, &started("s2")).await;
    emit_v1(addr, &ended("s2")).await;
    let emitted = drain(&mut rx);
    assert!(reported.len() >= 3, "{reported:?}");
    assert_eq!(
        reported[0],
        serde_json::to_value(started("s1")).unwrap(),
        "the event as sent"
    );
    let normal = |list: &[Value], session: &str| -> Vec<String> {
        list.iter().map(|v| shape(v.clone(), session)).collect()
    };
    assert_eq!(normal(&reported, "s1"), normal(&emitted, "s2"));
    assert!(
        state.list_tasks().is_empty(),
        "a session started by hand leaves no row once it ends"
    );
}

// A copy of a native session the wrapper had the client make is recorded under the
// session record with ids and the outcome only, and reaches v1 subscribers as sent.
#[tokio::test]
async fn a_reported_native_session_copy_is_recorded_and_broadcast() {
    let state = crate::refusing_state();
    let addr = serve(state.clone(), TOKEN).await;
    adopt(&state, "s1").await;
    let mut rx = state.subscribe();
    let copied = PoolEvent::NativeSessionCopied(vapor_proto::NativeSessionCopy {
        session_id: SessionId("s1".into()),
        account_id: AccountId("claude:work".into()),
        provider: ProviderKind::Claude,
        from_id: "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab".into(),
        to_id: None,
        copied_at_secs: 1_765_000_100,
        outcome: vapor_proto::NativeSessionCopyOutcome::Continued,
    });
    let (status, body) = report(addr, TOKEN, "c1", &copied).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(drain(&mut rx), [serde_json::to_value(&copied).unwrap()]);
    let logged = events_of(addr, "session.native.copied").await;
    assert_eq!(logged.len(), 1, "{logged:?}");
    let record = state.list_tasks()[0].id.clone();
    assert_eq!(logged[0].subject.to_string(), format!("session/{record}"));
    assert_eq!(
        logged[0].data,
        json!({
            "provider": "claude",
            "harness": "claude:work",
            "from_id": "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
            "to_id": null,
            "outcome": "continued",
            "wrapper_session": "s1",
        })
    );
    // An id no client makes is refused.
    let mut odd = copied.clone();
    if let PoolEvent::NativeSessionCopied(copy) = &mut odd {
        copy.from_id = "a b".into();
    }
    assert_eq!(report(addr, TOKEN, "c2", &odd).await.0, 400);
}

// A move that did not happen is recorded under the session record with its reason, and
// the type says whether it failed or was called off.
#[tokio::test]
async fn a_reported_missed_switch_is_recorded_with_its_reason() {
    use vapor_proto::SwitchMissedWhy;
    let state = crate::refusing_state();
    let addr = serve(state.clone(), TOKEN).await;
    adopt(&state, "s1").await;
    let record = state.list_tasks()[0].id.clone();
    for (id, why, name, kind) in [
        ("m1", SwitchMissedWhy::NoRoom, "no_room", "failed"),
        ("m2", SwitchMissedWhy::Person, "person", "cancelled"),
    ] {
        let missed = PoolEvent::SwitchMissed(vapor_proto::SwitchMissed {
            session_id: SessionId("s1".into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            to_account: None,
            why,
            at_secs: 1_765_000_100,
        });
        let (status, body) = report(addr, TOKEN, id, &missed).await;
        assert_eq!(status, 200, "{body}");
        let logged = events_of(addr, &format!("session.switch.{kind}")).await;
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert_eq!(logged[0].subject.to_string(), format!("session/{record}"));
        assert_eq!(
            logged[0].data,
            json!({
                "provider": "claude",
                "harness": "claude:work",
                "to_harness": null,
                "why": name,
                "wrapper_session": "s1",
            })
        );
    }
}

// Each candidate login tried during a switch that did not take over is recorded under
// the session record, indexed by the rejected harness, deduplicated by report id, and
// broadcast to v1 subscribers as sent.
#[tokio::test]
async fn a_reported_rejected_switch_attempt_is_recorded_and_broadcast() {
    use vapor_proto::{
        SwapEpoch, SwitchAttemptBlocker, SwitchAttemptReason, SwitchAttemptRejected,
        SwitchAttemptStage, SwitchScreenState, SwitchStartQuestion,
    };

    let state = crate::refusing_state();
    let addr = serve(state.clone(), TOKEN).await;
    adopt(&state, "s1").await;
    let record = state.list_tasks()[0].id.clone();
    let mut rx = state.subscribe();

    let rejected = PoolEvent::SwitchAttemptRejected(SwitchAttemptRejected {
        session_id: SessionId("s1".into()),
        swap_epoch: SwapEpoch(0),
        attempt: 1,
        from_account: AccountId("claude:work".into()),
        from_provider: ProviderKind::Claude,
        account_id: AccountId("claude:backup".into()),
        provider: ProviderKind::Claude,
        stage: SwitchAttemptStage::Admission,
        reason: SwitchAttemptReason::Asks,
        question: Some(SwitchStartQuestion::Folder),
        elapsed_ms: 4_250,
        at_secs: 1_765_000_120,
        same_conversation: Some(true),
        opening_history: Some(true),
        screen: Some(SwitchScreenState::FolderTrustDialog),
        blocker: Some(SwitchAttemptBlocker::FolderQuestion),
        has_text: Some(true),
        frame_complete: Some(true),
        drawn_since_resize: Some(true),
        exit_code: None,
    });

    let (status, first) = report(addr, TOKEN, "a1", &rejected).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(drain(&mut rx), [serde_json::to_value(&rejected).unwrap()]);

    // Repeating the same report id returns the same answer without recording or
    // broadcasting a second event.
    assert_eq!(report(addr, TOKEN, "a1", &rejected).await, (200, first));
    assert!(drain(&mut rx).is_empty());

    let logged = events_of(addr, "session.switch.attempt.rejected").await;
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0].trust.as_str(), "internal");
    assert_eq!(logged[0].id, "report/s1/a1");
    assert_eq!(logged[0].subject.to_string(), format!("session/{record}"));
    assert_eq!(logged[0].refs.session.as_deref(), Some(record.as_str()));
    assert_eq!(logged[0].refs.harness.as_deref(), Some("claude:backup"));
    assert_eq!(
        logged[0].data,
        json!({
            "swap_epoch": 0,
            "attempt": 1,
            "from_harness": "claude:work",
            "from_provider": "claude",
            "harness": "claude:backup",
            "provider": "claude",
            "stage": "admission",
            "reason": "asks",
            "question": "folder",
            "elapsed_ms": 4_250,
            "same_conversation": true,
            "opening_history": true,
            "screen": "folder_trust_dialog",
            "blocker": "folder_question",
            "has_text": true,
            "frame_complete": true,
            "drawn_since_resize": true,
            "exit_code": null,
            "wrapper_session": "s1",
        })
    );

    let family = events_of(addr, "session.switch.").await;
    assert_eq!(family.len(), 1, "{family:?}");
    assert_eq!(
        family[0].event_type.as_str(),
        "session.switch.attempt.rejected"
    );
}

// The daemon restarts in the middle of a session. The wrapper's token is gone with
// it, so the daemon refuses it; the wrapper presents the new local token with the
// report it had not heard back about, and the daemon, which recorded it before the
// restart, answers with a new pair and records nothing twice.
#[tokio::test]
async fn after_a_restart_the_local_token_is_presented_again_and_nothing_repeats() {
    let dir = temp_dir("restart");
    let first =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
            .unwrap()
            .with_rex_client(std::sync::Arc::new(crate::RefusingRex));
    let (addr, first_server) = serve_owned(first.clone(), TOKEN).await;
    adopt(&first, "s1").await;
    let (_, pair) = report(addr, TOKEN, "r1", &started("s1")).await;
    let wrapper = pair["wrapper_token"].as_str().unwrap().to_owned();
    assert_eq!(report(addr, &wrapper, "r2", &ended("s1")).await.0, 200);
    first_server.abort();
    let _ = first_server.await;
    drop(first);

    let second =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
            .unwrap()
            .with_rex_client(std::sync::Arc::new(crate::RefusingRex));
    second.recall_wrappers().unwrap();
    let mut rx = second.subscribe();
    let (addr, second_server) = serve_owned(second, "local-after-restart").await;
    assert_eq!(report(addr, &wrapper, "r2", &ended("s1")).await.0, 401);
    let (status, again) = report(addr, "local-after-restart", "r2", &ended("s1")).await;
    assert_eq!(status, 200, "{again}");
    assert_ne!(again["wrapper_token"].as_str().unwrap(), wrapper);
    assert_eq!(events_of(addr, "session.ended").await.len(), 1);
    assert!(
        rx.try_recv().is_err(),
        "the repeat went out to v1 subscribers again"
    );
    second_server.abort();
    let _ = second_server.await;
}
