// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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
            native_session_id: None,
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
// spec[ref notification.count.same-everywhere+3]
#[tokio::test]
async fn an_agent_asks_the_person_answers_once_and_a_session_token_cannot_answer() {
    let state = crate::refusing_state();
    let addr = serve(state.clone()).await;
    let meta: Meta = serde_json::from_value(get(addr, "/v2/meta").await).unwrap();
    assert!(meta.has_feature("notifications"));
    assert!(meta.has_feature("local-notification-answer-v1"));
    let session = session_token(&state, addr, "s1").await;

    let ask = json!({
        "request_id": "a1", "title": "Which database?",
        "request": {
            "answer": {"kind": "choice", "options": ["Postgres", "SQLite"]},
            "actions": [{"id": "choose", "label": "Choose"}, {"id": "dismiss", "label": "Dismiss", "surfaces": ["ios"]}],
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
    assert_eq!(
        get(addr, "/v2/notifications?count_only=1").await["needs_you"],
        1
    );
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
    let route = format!("/v2/notifications/{id}/answer");
    let bound = json!({"request_id":"bound", "action":"choose", "value":"SQLite",
                       "host_id":state.host_id().0, "seen_updated":seen});
    let mut foreign = bound.clone();
    foreign["host_id"] = json!("different-host");
    let (status, denied) = post_as(addr, TOKEN, &route, foreign).await;
    assert_eq!(status, 403);
    assert!(denied.get("notification").is_none());
    let mut other_surface = bound.clone();
    other_surface["request_id"] = json!("different-surface");
    other_surface["action"] = json!("dismiss");
    other_surface.as_object_mut().unwrap().remove("value");
    assert_eq!(post_as(addr, TOKEN, &route, other_surface).await.0, 400);
    let mut unversioned = bound.clone();
    unversioned.as_object_mut().unwrap().remove("seen_updated");
    assert_eq!(post_as(addr, TOKEN, &route, unversioned).await.0, 400);

    let asker = {
        let id = id.clone();
        tokio::spawn(
            async move { get(addr, &format!("/v2/notifications/{id}/answer?wait=10")).await },
        )
    };
    let mut first = answer.clone();
    first["request_id"] = json!("p1");
    first["seen_updated"] = seen;
    first["host_id"] = json!(state.host_id().0);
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
    assert_eq!(
        get(addr, "/v2/notifications?count_only=1").await["needs_you"],
        0
    );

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

// A request id belongs to its writer, and the key alone decides which question is
// still open: two sessions asking with the same key each get their own record and
// their own answer; another session's repeat of a request id opens and learns
// nothing; and asking again after an answer opens a new question.
#[tokio::test]
async fn each_session_gets_its_own_question_and_its_own_answer() {
    let state = crate::refusing_state();
    let addr = serve(state.clone()).await;
    let a = session_token(&state, addr, "sa").await;
    let b = session_token(&state, addr, "sb").await;
    let ask = |id: &str, title: &str| json!({"request_id": id, "key": "deploy", "title": title});
    let (_, first) = post_as(addr, &a, "/v2/notifications", ask("ra1", "Deploy?")).await;
    let (status, refused) = post_as(addr, &b, "/v2/notifications", ask("ra1", "Merge?")).await;
    assert_eq!(status, 400, "another writer's request id: {refused}");
    assert!(refused.get("notification").is_none());
    let (_, second) = post_as(addr, &b, "/v2/notifications", ask("rb1", "Merge?")).await;
    let (id_a, id_b) = (
        first["notification"]["id"].as_str().unwrap().to_owned(),
        second["notification"]["id"].as_str().unwrap().to_owned(),
    );
    assert_ne!(id_a, id_b);
    assert_eq!(second["notification"]["title"], "Merge?");
    let answer =
        |text: &str, rid: &str| json!({"request_id": rid, "action": "reply", "text": text});
    let path = |id: &str| format!("/v2/notifications/{id}/answer");
    assert_eq!(
        post_as(addr, TOKEN, &path(&id_a), answer("no", "p1"))
            .await
            .0,
        200
    );
    let waited = get(addr, &format!("/v2/notifications/{id_b}/answer?wait=0")).await;
    assert_eq!(
        waited["state"], "open",
        "B's question is not answered by A's answer"
    );

    // A asks again with the same key after the answer: a new, open question.
    let (_, again) = post_as(addr, &a, "/v2/notifications", ask("ra2", "Deploy now?")).await;
    assert_eq!(again["opened"], true);
    assert_ne!(again["notification"]["id"], json!(id_a));
    assert_eq!(again["notification"]["state"], "open");

    // B cannot withdraw A's question; a session token's `session` field is ignored.
    let a_open = again["notification"]["id"].as_str().unwrap();
    let (status, _) = post_as(
        addr,
        &b,
        &format!("/v2/notifications/{a_open}/resolve"),
        json!({"request_id": "w1", "reason": "withdrawn"}),
    )
    .await;
    assert_eq!(status, 403);
    let (_, posed) = post_as(
        addr,
        &b,
        "/v2/notifications",
        json!({"request_id": "rb2", "title": "As someone else?", "session": "sa"}),
    )
    .await;
    assert_eq!(
        posed["notification"]["refs"]["session"],
        second["notification"]["refs"]["session"]
    );
}

// Under a wrapper that gives its session no token, a write with the local token that
// names the session is recorded as the session's, declared, never as the person's.
#[tokio::test]
async fn a_write_naming_a_session_is_recorded_as_that_sessions() {
    let state = crate::refusing_state();
    let addr = serve(state.clone()).await;
    session_token(&state, addr, "s1").await;
    let (status, opened) = post_as(
        addr,
        TOKEN,
        "/v2/notifications",
        json!({"request_id": "o1", "title": "Ready?", "session": "s1"}),
    )
    .await;
    assert_eq!(status, 200, "{opened}");
    let events = get(
        addr,
        "/v2/events?after=0&limit=500&type=notification.opened",
    )
    .await;
    let event = &events["events"][0];
    assert_eq!(event["trust"], "declared");
    assert!(
        event["source"].as_str().unwrap().starts_with("session/"),
        "{event}"
    );
}

// A built-in trigger keeps its name and definition: no route edits, renames, or
// removes one, and no trigger takes a `core.` name.
#[tokio::test]
async fn built_in_triggers_cannot_be_edited_renamed_or_removed() {
    let state = crate::refusing_state();
    let addr = serve(state.clone()).await;
    state.start_notifications().abort();
    let definition = |name: &str| json!({"name": name, "on": [{"event": "session.ended"}], "do": [{"emit": "x"}]});
    let command = |rid: &str, command: &str, target: Option<&str>, definition: Option<Value>| {
        let mut body = json!({"request_id": rid, "command": command});
        if let Some(target) = target {
            body["trigger"] = json!(target);
        }
        if let Some(definition) = definition {
            body["definition"] = definition;
        }
        body
    };
    let send = |body: Value| post_as(addr, TOKEN, "/v2/triggers/commands", body);
    assert_eq!(
        send(command("c1", "create", None, Some(definition("core.mine"))))
            .await
            .0,
        403
    );
    assert_eq!(
        send(command("c2", "create", None, Some(definition("mine"))))
            .await
            .0,
        200
    );
    for (rid, cmd, target, def) in [
        ("c3", "update", "mine", Some(definition("core.mine"))),
        (
            "c4",
            "update",
            "core.needs-you-here",
            Some(definition("core.needs-you-here")),
        ),
        (
            "c5",
            "update",
            "core.needs-you-here",
            Some(definition("renamed")),
        ),
        ("c6", "remove", "core.problem", None),
    ] {
        let (status, body) = send(command(rid, cmd, Some(target), def)).await;
        assert_eq!(status, 403, "{cmd} {target}: {body}");
    }
    assert_eq!(
        send(command("c7", "disable", Some("core.problem"), None))
            .await
            .0,
        200
    );
}

// A refusal can finish the HTTP request without reaching the mock. In
// that case Rex still owns the sender and waiting only for it hangs.
async fn question_during_archive(
    archive: impl Future<Output = (u16, Value)>,
    question: impl Future<Output = (u16, Value)>,
    begun: tokio::sync::oneshot::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(5), async move {
        tokio::pin!(archive);
        tokio::select! {
            started = begun => started.expect("Rex dropped the archive checkpoint"),
            response = &mut archive => panic!("Archive finished before the Rex checkpoint: {response:?}"),
        }
        let (status, response) = question.await;
        release.send(()).unwrap();
        assert_eq!(status, 409, "{response}");
        let (closed, receipt) = archive.await;
        assert_eq!(closed, 200, "{receipt}");
        receipt
    })
    .await
    .expect("question and archive did not complete")
}

#[tokio::test]
async fn archive_and_actionable_question_admission_have_one_order() {
    let rex = std::sync::Arc::new(crate::MockRexClient::new());
    let state = DaemonState::new(Default::default(), None, None).with_rex_client(rex.clone());
    let session = SessionId("archive-admission".into());
    // The test process is the local person. A distinct process owns the Rex block.
    let mut wrapper = tokio::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let task = state
        .adopt_session(AdoptSessionRequest {
            pid: wrapper.id().unwrap(),
            host_id: Some(state.host_id().clone()),
            session_id: session.clone(),
            account_id: AccountId("claude:fixture".into()),
            provider: ProviderKind::Claude,
            cwd: "/work".into(),
            rex_session: Some("rex".into()),
            rex_block: Some("block".into()),
            native_session_id: None,
        })
        .await
        .unwrap();
    state.emit_event(PoolEvent::SessionStatus {
        session_id: session,
        activity: vapor_proto::SessionActivity::Idle,
        attention: None,
        detail: None,
    });
    let task = state.get_task(&task.id).unwrap();
    let addr = serve(state.clone()).await;
    let path = format!("/v1/tasks/{}/archive", task.id);
    let selection = json!({"action": "archive", "host_id": task.host_id, "session_id": task.session_id, "pid":task.pid,
        "created_at_secs": task.created_at_secs, "updated_at_secs":task.updated_at_secs,
        "rex_session":task.rex_session, "rex_window":task.rex_window, "rex_block":task.rex_block});
    let ask = |key: &str, kind: &str| {
        post_as(
            addr,
            TOKEN,
            "/v2/notifications",
            json!({"request_id":key, "session":task.id, "title":"fixture", "kind":kind}),
        )
    };
    let (status, question) = ask("before", "needs_you").await;
    assert_eq!(status, 200, "{question}");
    assert_eq!(post_as(addr, TOKEN, &path, selection.clone()).await.0, 409);
    let record = question["notification"]["id"].as_str().unwrap();
    let (status, resolved) = post_as(
        addr,
        TOKEN,
        &format!("/v2/notifications/{record}/answer"),
        json!({"request_id":"answer-fixture", "action":"reply", "text":"done"}),
    )
    .await;
    assert_eq!(status, 200, "{resolved}");
    assert_eq!(ask("report", "report").await.0, 200);

    let (started, begun) = tokio::sync::oneshot::channel();
    let (release, finish) = std::sync::mpsc::channel();
    {
        let mut mock = rex.inner.lock().unwrap();
        mock.block_pid = task.pid;
        mock.live_blocks = Some(vec!["block".into()]);
        mock.close_receipt = Some((started, finish));
    }
    let receipt = question_during_archive(
        post_as(addr, TOKEN, &path, selection.clone()),
        ask("during", "needs_you"),
        begun,
        release,
    )
    .await;
    assert_eq!(receipt["outcome"], "closed");

    // An ended record can still receive a session comment or question while its
    // client is awaiting confirmation that the original pane is gone.
    let (started, begun) = tokio::sync::oneshot::channel();
    let (release, finish) = std::sync::mpsc::channel();
    rex.inner.lock().unwrap().inspect_receipt = Some((started, finish));
    let mut historical = selection;
    historical["updated_at_secs"] = state.get_task(&task.id).unwrap().updated_at_secs.into();
    question_during_archive(
        post_as(addr, TOKEN, &path, historical),
        ask("during-history", "needs_you"),
        begun,
        release,
    )
    .await;
    drop(wrapper.stdin.take());
    let status = tokio::time::timeout(std::time::Duration::from_secs(5), wrapper.wait())
        .await
        .expect("the synthetic wrapper did not exit after EOF")
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn mac_mailbox_pages_find_older_questions_among_unrelated_open_records() {
    let addr = serve(crate::refusing_state()).await;
    async fn create(addr: SocketAddr, index: usize, kind: &str, surfaces: Vec<&str>) -> String {
        let mut ask =
            json!({"request_id":format!("mixed-{index}"),"kind":kind,"title":"Synthetic item"});
        if kind == "needs_you" {
            ask["request"] = json!({"answer":{"kind":"text"},"actions":[{"id":"reply","label":"Reply","surfaces":surfaces}],"answer_path":"mailbox"});
        }
        let (status, body) = post_as(addr, TOKEN, "/v2/notifications", ask).await;
        assert_eq!(status, 200);
        body["notification"]["id"].as_str().unwrap().to_owned()
    }
    let original = create(addr, 0, "needs_you", vec!["mac"]).await;
    for i in 1..37 {
        create(addr, i, "report", vec![]).await;
    }
    let phone_only = create(addr, 37, "needs_you", vec!["ios"]).await;
    let second = create(addr, 38, "needs_you", vec![]).await;
    let stem = "/v2/notifications?mailbox_for=mac&limit=1";
    let first = get(addr, stem).await;
    let visible = first["notifications"][0]["id"].as_str().unwrap();
    assert_ne!(visible, phone_only);
    assert!(visible == original || visible == second);
    assert_eq!(first["next_before"], visible);
    let page = get(addr, &format!("{stem}&before={visible}")).await;
    let older = page["notifications"][0]["id"].as_str().unwrap();
    assert_ne!(older, visible);
    assert!(older == original || older == second);
    assert!(page["next_before"].is_null());
}
