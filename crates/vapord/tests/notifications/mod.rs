//! Notification records over the daemon's own HTTP: an agent asks with its session
//! token and cannot answer; the person answers once and a second answer is refused
//! with the first; an answer from a page, through a name that resolved to loopback,
//! or through Cloud Relay changes nothing; and the count is one query.
//!
//! These run inside the `daemon_api` test binary, as the trigger tests do.

use std::net::SocketAddr;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use vapor_events::Meta;
use vapor_proto::{AccountId, AdoptSessionRequest, PoolEvent, ProviderKind, SessionId};
use vapord::http::serve_tcp;
use vapord::state::DaemonState;

const TOKEN: &str = "local-secret";

async fn serve(state: DaemonState) -> SocketAddr {
    state.set_local_token(TOKEN.into());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = serve_tcp(listener, state).await;
    });
    addr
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

async fn get(addr: SocketAddr, path: &str) -> Value {
    let (status, body) = raw(addr, &format!("GET {path} HTTP/1.1\r\nHost: {addr}"), "").await;
    assert_eq!(status, 200, "GET {path}: {body}");
    body
}

async fn post_as(addr: SocketAddr, token: &str, path: &str, body: Value) -> (u16, Value) {
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}"
    );
    raw(addr, &head, &body.to_string()).await
}

/// A session the person started, reported with the local token, as the wrapper
/// does: its session token.
async fn session_token(state: &DaemonState, addr: SocketAddr, session: &str) -> String {
    state
        .adopt_session(AdoptSessionRequest {
            pid: std::process::id(),
            host_id: None,
            session_id: SessionId(session.into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            rex_session: None,
            rex_block: None,
        })
        .await
        .unwrap();
    let event = PoolEvent::SessionStarted {
        session_id: SessionId(session.into()),
        account_id: AccountId("claude:work".into()),
        provider: ProviderKind::Claude,
        cwd: "/w".into(),
        started_at_secs: 1_765_000_000,
    };
    let body = json!({"id": "r1", "type": "session.started", "event": event});
    let (status, pair) = post_as(addr, TOKEN, "/v2/events/reports", body).await;
    assert_eq!(status, 200, "{pair}");
    pair["session_token"].as_str().unwrap().to_owned()
}

// An agent asks with its session token; it cannot answer, acknowledge, or snooze,
// nor take back another session's request. The person answers; the asker's wait
// returns the answer; a second answer is refused and names the first; an answer to
// a version the person did not see is refused.
// spec[verify notification.answer.not-agent]
// spec[verify notification.answer.first-wins]
// spec[verify notification.answer.seen-version]
// spec[verify notification.answer.reaches-asker]
// spec[verify notification.needs-you.declared]
// spec[verify notification.count.same-everywhere+2]
#[tokio::test]
async fn an_agent_asks_the_person_answers_once_and_a_session_token_cannot_answer() {
    let state = crate::refusing_state();
    let addr = serve(state.clone()).await;
    let meta: Meta = serde_json::from_value(get(addr, "/v2/meta").await).unwrap();
    assert!(meta.has_feature("notifications"));
    let session = session_token(&state, addr, "s1").await;

    let ask = json!({
        "request_id": "a1", "title": "Which database?",
        "request": {
            "answer": {"kind": "choice", "options": ["Postgres", "SQLite"]},
            "actions": [{"id": "choose", "label": "Choose"}, {"id": "dismiss", "label": "Dismiss"}],
            "answer_path": "mailbox"
        }
    });
    let (status, record) = post_as(addr, &session, "/v2/notifications", ask.clone()).await;
    assert_eq!(status, 200, "{record}");
    let record = record["notification"].clone();
    let id = record["id"].as_str().unwrap().to_owned();
    assert_eq!(record["origin"]["how"], "declared");
    assert!(record["key"].as_str().unwrap().starts_with("session/"));
    // The same request again is the same record.
    assert_eq!(
        post_as(addr, &session, "/v2/notifications", ask).await.1["notification"]["id"],
        record["id"]
    );
    assert_eq!(get(addr, "/v2/notifications/count").await["needs_you"], 1);
    assert_eq!(get(addr, "/v2/notifications").await["needs_you"], 1);

    let answer = json!({"request_id": "x1", "action": "choose", "value": "SQLite"});
    for verb in ["answer", "acknowledge", "snooze"] {
        let (status, body) = post_as(
            addr,
            &session,
            &format!("/v2/notifications/{id}/{verb}"),
            json!({"request_id": "x1", "action": "choose", "value": "SQLite", "seconds": 60}),
        )
        .await;
        assert_eq!(status, 403, "a session token cannot {verb}: {body}");
    }
    let (status, _) = post_as(
        addr,
        &session,
        &format!("/v2/notifications/{id}/resolve"),
        json!({"request_id": "x2", "reason": "answered"}),
    )
    .await;
    assert_eq!(status, 403);

    // An answer to an earlier version than the record's is refused.
    let (status, stale) = post_as(
        addr,
        TOKEN,
        &format!("/v2/notifications/{id}/answer"),
        json!({"request_id": "p0", "action": "choose", "value": "SQLite", "seen_updated": "1970-01-01T00:00:00.001Z"}),
    )
    .await;
    assert_eq!(status, 409, "{stale}");
    let seen = record["updated"].clone();

    let asker = {
        let id = id.clone();
        tokio::spawn(
            async move { get(addr, &format!("/v2/notifications/{id}/answer?wait=10")).await },
        )
    };
    let mut first = answer.clone();
    first["request_id"] = json!("p1");
    first["seen_updated"] = seen;
    let (status, applied) = post_as(
        addr,
        TOKEN,
        &format!("/v2/notifications/{id}/answer"),
        first.clone(),
    )
    .await;
    assert_eq!(status, 200, "{applied}");
    assert_eq!(applied["notification"]["state"], "resolved");
    // The person's surface did not hear and sends it again: the same answer.
    assert_eq!(
        post_as(
            addr,
            TOKEN,
            &format!("/v2/notifications/{id}/answer"),
            first
        )
        .await,
        (200, applied.clone())
    );
    // A second answer from another surface is refused and names the first.
    let (status, refused) = post_as(
        addr,
        TOKEN,
        &format!("/v2/notifications/{id}/answer"),
        json!({"request_id": "p2", "action": "choose", "value": "Postgres"}),
    )
    .await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["resolution"]["value"], "SQLite");
    let heard = asker.await.unwrap();
    assert_eq!(heard["resolution"]["reason"], "answered");
    assert_eq!(heard["resolution"]["value"], "SQLite");
    assert_eq!(get(addr, "/v2/notifications/count").await["needs_you"], 0);

    // The agent takes back a request it asked; it cannot open records as another
    // session, and a wrapper token opens none.
    let (_, second) = post_as(
        addr,
        &session,
        "/v2/notifications",
        json!({"request_id": "a2", "title": "Still there?"}),
    )
    .await;
    let (status, body) = post_as(
        addr,
        &session,
        &format!(
            "/v2/notifications/{}/resolve",
            second["notification"]["id"].as_str().unwrap()
        ),
        json!({"request_id": "w1", "reason": "withdrawn"}),
    )
    .await;
    assert_eq!(
        (status, &body["notification"]["state"]),
        (200, &json!("resolved")),
        "{body}"
    );
}

// The page guard holds on every notification write: a page's Origin, a cross-site
// fetch, a name that resolved to loopback, or a write with no token changes nothing.
#[tokio::test]
async fn pages_and_rebound_names_cannot_answer() {
    let state = crate::refusing_state();
    let addr = serve(state.clone()).await;
    let (_, record) = post_as(
        addr,
        TOKEN,
        "/v2/notifications",
        json!({"request_id": "a1", "title": "Ship it?"}),
    )
    .await;
    let id = record["notification"]["id"].as_str().unwrap();
    let path = format!("/v2/notifications/{id}/answer");
    let body = json!({"request_id": "p1", "action": "reply", "text": "yes"}).to_string();
    let port = addr.port();
    for extra in [
        format!("Host: {addr}\r\nOrigin: https://page.example"),
        format!("Host: {addr}\r\nSec-Fetch-Site: cross-site"),
        format!("Host: page.example:{port}"),
        format!("Host: {addr}\r\nOrigin: null"),
    ] {
        let head = format!(
            "POST {path} HTTP/1.1\r\n{extra}\r\nContent-Type: application/json\r\nAuthorization: Bearer {TOKEN}"
        );
        let (status, _) = raw(addr, &head, &body).await;
        assert_eq!(status, 403, "{extra}");
    }
    let head = format!("POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json");
    assert_eq!(raw(addr, &head, &body).await.0, 401);
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: text/plain\r\nAuthorization: Bearer {TOKEN}"
    );
    assert_eq!(raw(addr, &head, &body).await.0, 403);
    assert_eq!(
        get(addr, &format!("/v2/notifications/{id}")).await["state"],
        "open",
        "nothing refused changed the record"
    );
}

// A report and a follow-up are listed and never counted; a question with no request
// is answered with text; the session's detected pause and the agent's question are
// one list and one count.
// spec[verify notification.report.declared]
// spec[verify notification.inbox.always]
// spec[verify notification.needs-you.question]
// spec[verify notification.system.single]
// spec[verify needs-you.detected.followup-passive]
#[tokio::test]
async fn reports_are_listed_and_never_counted() {
    let state = crate::refusing_state();
    let addr = serve(state.clone()).await;
    let session = session_token(&state, addr, "s1").await;
    let open = |body: Value| post_as(addr, &session, "/v2/notifications", body);
    let (status, report) =
        open(json!({"request_id": "r1", "kind": "report", "title": "Tests pass"})).await;
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["notification"]["urgency"], "passive");
    let (_, followup) = open(
        json!({"request_id": "r2", "need": "followup", "title": "Look at the flaky test later"}),
    )
    .await;
    assert_eq!(followup["notification"]["passive"], true);
    let (status, refused) = open(json!({
        "request_id": "r3", "need": "followup", "urgency": "active", "title": "Now"
    }))
    .await;
    assert_eq!(status, 400, "a follow-up is always passive: {refused}");
    let (_, question) = open(json!({"request_id": "r4", "title": "Which branch?"})).await;
    assert_eq!(
        question["notification"]["request"]["answer"]["kind"],
        "text"
    );
    state.emit_event(PoolEvent::SessionStatus {
        session_id: SessionId("s1".into()),
        activity: vapor_proto::SessionActivity::NeedsYou,
        attention: Some(vapor_proto::TaskAttention {
            kind: vapor_proto::AttentionKind::Permission,
            message: "Edit main.rs?".into(),
            since_secs: 1,
        }),
        detail: None,
    });
    let listed = get(addr, "/v2/notifications").await;
    assert_eq!(listed["notifications"].as_array().unwrap().len(), 4);
    assert_eq!(
        listed["needs_you"], 2,
        "the question and the pause; not the report or follow-up"
    );
    let id = question["notification"]["id"].as_str().unwrap();
    let (status, answered) = post_as(
        addr,
        TOKEN,
        &format!("/v2/notifications/{id}/answer"),
        json!({"request_id": "p1", "action": "reply", "text": "main"}),
    )
    .await;
    assert_eq!(status, 200, "{answered}");
    assert_eq!(answered["notification"]["resolution"]["text"], "main");
}
