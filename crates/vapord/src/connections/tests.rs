// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::tokens::Writer;
use axum::body::Body;
use axum::extract::ConnectInfo;
use serde_json::Value;
use tower::ServiceExt as _;
use vapor_core::RoutingPolicy;

/// A daemon in memory with one running session, which runs in process `wrapper`.
async fn daemon_with_a_session(wrapper: u32) -> DaemonState {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    state.set_local_token("t".into());
    state
        .adopt_session(vapor_proto::AdoptSessionRequest {
            native_session_id: None,
            pid: wrapper,
            host_id: Some(state.host_id().clone()),
            session_id: vapor_proto::SessionId("wrapper-1".into()),
            account_id: vapor_proto::AccountId("claude:work".into()),
            provider: vapor_proto::ProviderKind::Claude,
            cwd: "/work".into(),
            rex_session: None,
            rex_block: None,
        })
        .await
        .unwrap();
    state
}

/// Sends a request with the local token, from the process `peer`, as the server
/// records it.
async fn post(state: &DaemonState, path: &str, peer: Peer, body: Value) -> (StatusCode, Value) {
    let request = axum::http::Request::post(path)
        .header("content-type", "application/json")
        .header("authorization", "Bearer t")
        .extension(ConnectInfo(peer))
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = crate::http::router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_request_from_inside_a_running_session_is_refused() {
    let state = daemon_with_a_session(std::process::id()).await;
    assert_eq!(wrapper_pids(&state), [std::process::id()]);
    let from = |peer: Peer| not_from_a_session(&state, Some(peer)).err().map(|r| r.0);
    let inside = Peer::Process(std::process::id());
    assert_eq!(from(inside), Some(StatusCode::FORBIDDEN));
    assert_eq!(from(Peer::Unknown), Some(StatusCode::FORBIDDEN));
    assert_eq!(
        from(Peer::Process(1)),
        None,
        "launchd or init is no session's"
    );
    assert!(not_from_a_session(&state, None).is_ok());
    // Possession of the person's token cannot authorize a wrapped process, or an
    // unidentified peer while a wrapper is running.
    for peer in [inside, Peer::Unknown] {
        let tasks = json!({"host_id":state.host_id().0,"tasks":[{"task_id":"focus","session_id":"wrapper-1"}]});
        let (status, _) = post(&state, "/v1/history/session-summaries", peer, tasks).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let start = json!({"prompt":"hello","route":{"choice":"auto","ultra":false}});
    let (status, _) = post(&state, "/v2/dispatch", inside, start).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

// The program that asks is this test, and its session's wrapper is the process above it.
#[cfg(unix)]
#[tokio::test]
async fn only_a_program_of_the_session_acts_in_its_name() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = listener.local_addr().unwrap();
    let socket = std::net::TcpStream::connect(server).unwrap();
    let client = socket.local_addr().unwrap();
    let held = Peer::Tcp { server, client };
    let me = Peer::Process(std::process::id());
    let state = daemon_with_a_session(std::os::unix::process::parent_id()).await;
    let record = state.task_id_for_session("wrapper-1").unwrap();
    for session in ["wrapper-1", &record] {
        let from = |peer| from_session(&state, peer, session).is_ok();
        assert!(
            from(Some(me)) && from(Some(held)) && from(None),
            "{session}"
        );
        assert!(!from(Some(Peer::Process(1))) && !from(Some(Peer::Unknown)));
    }
    assert!(from_session(&state, Some(me), "wrapper-2").is_err());

    // A session next to this one, whose wrapper is another program.
    let mut other = std::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let state = daemon_with_a_session(other.id()).await;
    assert_eq!(wrapper(&state, "wrapper-1"), Some(other.id()));
    assert!(from_session(&state, Some(me), "wrapper-1").is_err());
    assert!(from_session(&state, Some(held), "wrapper-1").is_err());
    // Its wrapper ended, so nothing runs in it any more.
    other.kill().unwrap();
    other.wait().unwrap();
    assert_eq!(wrapper(&state, "wrapper-1"), None);
}

// A request names its process to spare the daemon a search. An agent can write any name.
#[cfg(unix)]
#[tokio::test]
async fn a_named_process_counts_only_when_it_holds_the_connection() {
    use axum::http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
    use std::process::{Command, Stdio};
    use vapor_os::peer::loopback_client_pid;
    use vapor_proto::home::PROCESS;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = listener.local_addr().unwrap();
    let connect = || {
        let socket = std::net::TcpStream::connect(server).unwrap();
        let client = socket.local_addr().unwrap();
        (socket, client)
    };
    // This process stands in for the screen. The agent's connection is held by the agent alone.
    let (_held, client) = connect();
    let screens = Peer::Tcp { server, client };
    let (socket, client) = connect();
    let agents = Peer::Tcp { server, client };
    let mut agent = Command::new("cat")
        .stdin(std::os::fd::OwnedFd::from(socket))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    // A program that another test starts has a copy of this process's sockets for a moment.
    let settled = |_| loopback_client_pid(server, client) == Some(agent.id());
    assert!((0..10_000).any(settled));

    let state = daemon_with_a_session(agent.id()).await;
    let guard =
        crate::events_v2::Guard::new(state.clone(), crate::events_v2::HostRule::Socket, None);
    let headers = |named: Option<&str>| {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer t"));
        if let Some(named) = named {
            headers.insert(PROCESS, HeaderValue::from_str(named).unwrap());
        }
        headers
    };
    let refused = |peer: Peer, named: Option<&str>| {
        crate::http::local_person_refusal(&state, &guard, &headers(named), Some(peer)).is_some()
    };
    let screen = std::process::id().to_string();
    let worker = agent.id().to_string();

    // The screen is known by its name, without a search.
    let known = screens.named_by(&headers(Some(&screen)));
    assert_eq!(known, Peer::Process(std::process::id()));
    assert!(!refused(screens, Some(&screen)));
    // The agent's own name leads to the check that it can't pass.
    let known = agents.named_by(&headers(Some(&worker)));
    assert_eq!(known, Peer::Process(agent.id()));
    assert!(refused(agents, Some(&worker)));
    // Any other name changes nothing, and the search finds who it is.
    let wrong = ["", "x", "-1", "0", "1", "4294967295", "4294967296"].map(Some);
    for named in wrong.into_iter().chain([None, Some(&*worker)]) {
        assert_eq!(screens.named_by(&headers(named)), screens, "{named:?}");
        assert!(!refused(screens, named), "{named:?}");
    }
    for named in wrong.into_iter().chain([None, Some(&*screen)]) {
        assert_eq!(agents.named_by(&headers(named)), agents, "{named:?}");
        assert!(refused(agents, named), "{named:?}");
    }
    // Nor does it change what the daemon already knows, or can't know.
    for peer in [Peer::Process(agent.id()), Peer::Unknown] {
        assert_eq!(peer.named_by(&headers(Some(&screen))), peer);
        assert!(refused(peer, Some(&screen)));
    }
    agent.kill().unwrap();
    agent.wait().unwrap();
}

// An agent that reads the local token must not be able to answer what it asked.
#[tokio::test]
async fn a_session_cannot_answer_its_own_question() {
    let state = daemon_with_a_session(std::process::id()).await;
    let inside = Peer::Process(std::process::id());
    let ask = json!({"request_id":"q1","title":"May I?","session":"wrapper-1"});
    let (status, opened) = post(&state, "/v2/notifications", inside, ask).await;
    assert!(status.is_success(), "{status} {opened}");
    let id = opened["notification"]["id"].as_str().unwrap().to_owned();
    let path = format!("/v2/notifications/{id}/answer");
    let answer = json!({"request_id":"a1","action":"reply","text":"yes"});

    let (status, _) = post(&state, &path, inside, answer.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // With the session's own token.
    let response = crate::notifications_v2::change(
        axum::extract::State(state.clone()),
        axum::Extension(Writer::Session {
            session: "wrapper-1".into(),
        }),
        axum::Extension(crate::events_v2::HostRule::Socket),
        None,
        axum::extract::Path((id.clone(), "answer".into())),
        axum::body::Bytes::from(answer.to_string()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let db = state.vapor_store().unwrap();
    let asked = db.notification(&id).unwrap().unwrap();
    assert!(
        asked.life.resolution.is_none(),
        "still waits for the person"
    );

    // The same answer from outside every session is taken.
    let (status, body) = post(&state, &path, Peer::Process(1), answer).await;
    assert!(status.is_success(), "{status} {body}");
}

// A wrapper sends no token for its inbox, so its process counts there.
#[cfg(unix)]
#[tokio::test]
async fn an_inbox_answers_its_session_and_the_person_and_the_archive_only_the_person() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    let state = daemon_with_a_session(std::process::id()).await;
    // A second session: its wrapper, and an agent that the wrapper runs.
    let mut wrapper = Command::new("sh")
        .args(["-c", "sh -c 'echo $$; cat'; :"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut agent = String::new();
    BufReader::new(wrapper.stdout.as_mut().unwrap())
        .read_line(&mut agent)
        .unwrap();
    let agent = Peer::Process(agent.trim().parse().unwrap());
    let mut second = state.list_tasks().remove(0);
    second.id = "second".into();
    second.session_id = Some(vapor_proto::SessionId("wrapper-2".into()));
    second.pid = Some(wrapper.id());
    state.hold_tasks().upsert(second);
    let (_, token) = state.tokens().issue("wrapper-2", "r").unwrap().unwrap();

    let send = async |method: &str, path: &str, token: Option<&str>, peer: Peer, body: Value| {
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .extension(ConnectInfo(peer));
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let router = crate::http::router(state.clone());
        router.oneshot(request).await.unwrap().status().as_u16()
    };
    let first = Peer::Process(std::process::id());
    let terminal = Peer::Process(1);
    for (session, token, peer, answers) in [
        ("wrapper-1", None, first, true),
        ("wrapper-2", None, Peer::Process(wrapper.id()), true),
        ("wrapper-2", Some(&*token), agent, true),
        ("wrapper-2", Some("t"), terminal, true),
        ("wrapper-2", None, first, false),
        ("wrapper-2", None, terminal, false),
        ("wrapper-2", None, Peer::Unknown, false),
        ("wrapper-2", Some("t"), first, false),
        ("wrapper-1", Some(&*token), agent, false),
    ] {
        let inbox = format!("/v1/sessions/{session}/inbox");
        for (method, path, done) in [
            ("GET", inbox.clone(), 200),
            ("POST", format!("{inbox}/none"), 404),
            ("DELETE", inbox, 204),
        ] {
            let status = send(method, &path, token, peer, json!({"outcome": "sent"})).await;
            let expected = if answers { done } else { 403 };
            assert_eq!(status, expected, "{method} {session} {token:?} {peer:?}");
        }
    }

    let close =
        json!({"action": "stop", "created_at_secs": 1, "updated_at_secs": 1, "rex_session": ""});
    for (token, peer, expected) in [
        (Some("t"), terminal, 404),
        (Some("t"), first, 403),
        (Some(&*token), agent, 403),
        (None, terminal, 401),
    ] {
        let path = "/v1/tasks/none/archive";
        let status = send("POST", path, token, peer, close.clone()).await;
        assert_eq!(status, expected, "{token:?} {peer:?}");
    }
    drop(wrapper.stdin.take());
    wrapper.wait().unwrap();
}
