// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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

/// Sends a request with `token` from the process `peer`, as the server records it.
async fn send(
    state: &DaemonState,
    (method, path): (&str, &str),
    token: Option<&str>,
    peer: Peer,
    body: &Value,
) -> (StatusCode, Value) {
    let mut request = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo(peer));
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = match body {
        Value::Null => request.body(Body::empty()),
        body => request
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
    };
    let router = crate::http::router(state.clone());
    let response = router.oneshot(request.unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await;
    let said = serde_json::from_slice(&bytes.unwrap());
    (status, said.unwrap_or(Value::Null))
}

/// Sends a request with the local token.
async fn post(state: &DaemonState, path: &str, peer: Peer, body: Value) -> (StatusCode, Value) {
    send(state, ("POST", path), Some("t"), peer, &body).await
}

/// A session's wrapper with an agent in it. Both end when the wrapper's input closes.
#[cfg(unix)]
fn wrapper_and_agent() -> (std::process::Child, u32) {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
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
    (wrapper, agent.trim().parse().unwrap())
}

#[cfg(unix)]
fn end(mut wrapper: std::process::Child) {
    drop(wrapper.stdin.take());
    wrapper.wait().unwrap();
}

/// A registration of `session` that names the process `pid`.
#[cfg(unix)]
fn registration(session: &str, pid: u32, host: Option<&HostId>) -> Value {
    json!({"session_id": session, "pid": pid, "host_id": host, "account_id": "claude:work",
        "provider": "claude", "cwd": "/work"})
}

#[tokio::test]
async fn a_request_from_inside_a_running_session_is_refused() {
    let state = daemon_with_a_session(std::process::id()).await;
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
        let session = json!({"session_id": "claude:000000000000000000000001"});
        let (status, _) = post(&state, "/v1/history/forget", peer, session).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let start = json!({"prompt":"hello","route":{"choice":"auto","ultra":false}});
    let (status, _) = post(&state, "/v2/dispatch", inside, start).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

// [screen.person-only]
// It starts a program with any words, in any folder.
#[tokio::test]
async fn only_the_person_opens_what_they_type_in_rex() {
    use vapor_proto::home::ACT;
    let state = daemon_with_a_session(std::process::id()).await;
    let (outside, inside) = (Peer::Process(1), Peer::Process(std::process::id()));
    let run = json!({"do": "run", "client": "claude", "args": ["-c"], "folder": "/no/such"});
    let (wrapper, agent) = state
        .tokens()
        .issue("wrapper-1", "report")
        .unwrap()
        .unwrap();
    for (token, peer) in [(&*wrapper, outside), (&agent, outside), ("t", inside)] {
        let (status, _) = send(&state, ("POST", ACT), Some(token), peer, &run).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    // For the person, only the folder is wrong.
    let (status, said) = post(&state, ACT, outside, run).await;
    assert_eq!(
        (status, &said["say"]),
        (StatusCode::OK, &json!("There is no folder /no/such."))
    );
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

    // A session next to this one, whose wrapper is another program that runs a program of its own.
    let mut other = std::process::Command::new("sh")
        .args(["-c", "exec 3<&0; cat <&3 & echo $!; wait"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // That program runs until this is dropped.
    let _input = other.stdin.take();
    let mut line = String::new();
    let mut output = std::io::BufReader::new(other.stdout.take().unwrap());
    std::io::BufRead::read_line(&mut output, &mut line).unwrap();
    let inside = Peer::Process(line.trim().parse().unwrap());
    let state = daemon_with_a_session(other.id()).await;
    assert_eq!(wrapper(&state, "wrapper-1"), Some(other.id()));
    assert!(from_session(&state, Some(inside), "wrapper-1").is_ok());
    assert!(from_session(&state, Some(me), "wrapper-1").is_err());
    assert!(from_session(&state, Some(held), "wrapper-1").is_err());
    // Its wrapper ended. What it leaves running can't act for the session any more.
    other.kill().unwrap();
    other.wait().unwrap();
    assert_eq!(wrapper(&state, "wrapper-1"), None);
    assert!(from_session(&state, Some(inside), "wrapper-1").is_err());
}

// A request names its process to spare the daemon a search. An agent can write any name.
#[cfg(unix)]
#[tokio::test]
async fn a_named_process_counts_only_when_it_holds_the_connection() {
    use axum::http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    use vapor_os::peer::loopback_client_pid;
    use vapor_proto::home::PROCESS;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = listener.local_addr().unwrap();
    let connect = || {
        let socket = std::net::TcpStream::connect(server).unwrap();
        let client = socket.local_addr().unwrap();
        let (stream, from) = listener.accept().unwrap();
        assert_eq!(from, client);
        (socket, stream, client)
    };
    // This process stands in for the screen. The agent's connection is held by the agent alone.
    let (_held, _screen, client) = connect();
    let screens = Peer::Tcp { server, client };
    let (socket, mut request, client) = connect();
    let agents = Peer::Tcp { server, client };
    let mut agent = Command::new("cat")
        .arg("-u")
        .stdin(Stdio::piped())
        .stdout(std::os::fd::OwnedFd::from(socket))
        .spawn()
        .unwrap();
    // Seeing a socket during spawn cannot prove the child kept it. Wait for a byte
    // from that process, and keep its input pipe open through the ownership checks.
    request
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    agent.stdin.as_mut().unwrap().write_all(b"x").unwrap();
    let mut sent = [0];
    request.read_exact(&mut sent).unwrap();
    assert_eq!(&sent, b"x");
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
    end(agent);
    assert_eq!(agents.named_by(&headers(Some(&worker))), agents);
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

/// A question can hold a password, and so can its answer.
#[cfg(unix)]
#[tokio::test]
async fn a_question_is_read_only_by_the_session_that_asked_and_by_the_person() {
    let [(first, asks), (second, looks)] = [wrapper_and_agent(), wrapper_and_agent()];
    let [agent, other, terminal] = [asks, looks, 1].map(Peer::Process);
    let state = daemon_with_a_session(first.id()).await;
    let registers = registration("wrapper-2", second.id(), None);
    let by = Peer::Process(second.id());
    let (status, _) = post(&state, "/v1/sessions/adopt", by, registers).await;
    assert_eq!(status, StatusCode::OK);
    let token = |session| state.tokens().issue(session, "r").unwrap().unwrap().1;
    let [its, others] = ["wrapper-1", "wrapper-2"].map(token);

    // A daemon that starts again knows none of these tokens. Of a session that 0.7.85 started,
    // it has only the record.
    let next = state.restarted();
    next.reload_tasks();
    let earlier = DaemonState::new(RoutingPolicy::default(), None, None);
    for record in state.list_tasks() {
        earlier.hold_tasks().upsert(record);
    }
    for state in [&next, &earlier] {
        state.set_local_token("t".into());
        state.recall_wrappers().unwrap();
    }

    let mut wrong = vec![];
    for (n, asked, state) in [
        (0, &state, &state),
        (1, &state, &next),
        (2, &earlier, &earlier),
    ] {
        let ask = async |peer: Peer, session: Option<&str>| {
            let request = format!("q{n}-{}", session.unwrap_or("own"));
            let question =
                json!({"request_id": request, "title": "Which one?", "session": session});
            let (_, opened) = post(asked, "/v2/notifications", peer, question).await;
            let id = opened["notification"]["id"].as_str();
            id.unwrap_or_else(|| panic!("{opened}")).to_owned()
        };
        let get = async |path: &str, token: Option<&str>, peer: Peer| {
            let (status, said) = send(state, ("GET", path), token, peer, &Value::Null).await;
            (status.as_u16(), said)
        };
        let id = ask(agent, Some("wrapper-1")).await;
        let own = ask(terminal, None).await;

        // The session waits for the answer, also when a new daemon took over in between.
        let record = format!("/v2/notifications/{id}");
        let answer = format!("{record}/answer");
        let waits = format!("{answer}?wait=20");
        let gives = json!({"request_id": id, "action": "reply", "text": "hunter2"});
        let (waited, given) = tokio::join!(
            get(&waits, None, agent),
            post(state, &answer, terminal, gives)
        );
        assert_eq!((waited.0, given.0), (200, StatusCode::OK));
        assert_eq!(waited.1["resolution"]["text"], "hunter2");

        let all = "/v2/notifications?all=true".to_owned();
        let of_one = format!("{all}&session=wrapper-1");
        for (who, token, peer, may) in [
            ("the session", None, agent, true),
            ("the session, its token", Some(&*its), agent, true),
            ("the session, the person's token", Some("t"), agent, true),
            ("the person", Some("t"), terminal, true),
            ("a program", None, terminal, false),
            ("another session", None, other, false),
            ("another session, its token", Some(&*others), other, false),
            (
                "another session, this one's token",
                Some(&*its),
                other,
                false,
            ),
            (
                "another session, the person's token",
                Some("t"),
                other,
                false,
            ),
            ("an unknown program", None, Peer::Unknown, false),
            (
                "an unknown program, the person's token",
                Some("t"),
                Peer::Unknown,
                false,
            ),
        ] {
            let sees_all = who == "the person";
            for (path, may) in [
                (&record, may),
                (&answer, may),
                (&of_one, may),
                (&all, sees_all),
            ] {
                let (status, said) = get(path, token, peer).await;
                let said = said.to_string();
                let holds = |text: &str| said.contains(text);
                let right = if may {
                    status == 200 && holds("hunter2") && holds(&own) == (path == &all)
                } else {
                    // It says what to do, and nothing of the question.
                    let texts = ["Which one?", "hunter2", &id];
                    status == 403 && holds("`vapor notification`") && !texts.into_iter().any(holds)
                };
                if !right {
                    wrong.push(format!(
                        "{n}, {who}: {status} {}",
                        path.replace(&id, "<id>")
                    ));
                }
            }
        }
        for (token, peer) in [(Some("t"), terminal), (None, agent), (None, other)] {
            let (status, _) = get("/v2/notifications/ntf_none", token, peer).await;
            assert_eq!(status, 404);
        }
        // How many wait is only a number.
        let (status, count) = get("/v2/notifications?count_only=1", None, other).await;
        assert_eq!((status, count["needs_you"].is_u64()), (200, true));
    }
    end(first);
    end(second);
    assert_eq!(wrong, [""; 0]);
}

/// `vapor ask` can wait longer than the terminal that it began in. Then the daemon can't tell who
/// reads, and the request that asked shows it, also to the next daemon.
#[tokio::test]
async fn a_command_reads_the_answer_to_what_it_asked_after_its_terminal_closed() {
    let state = daemon_with_a_session(std::process::id()).await;
    let next = state.restarted();
    next.set_local_token("t".into());
    next.recall_wrappers().unwrap();
    let [terminal, inside] = [1, std::process::id()].map(Peer::Process);
    let [script, agent] = ["a", "b"].map(|digit| digit.repeat(32));
    let mut asked = vec![];
    for (peer, request, session) in [
        (terminal, &*script, None),
        (inside, &*agent, Some("wrapper-1")),
        (terminal, "short", None),
    ] {
        let question = json!({"request_id": request, "title": "Which one?", "session": session});
        let (_, opened) = post(&state, "/v2/notifications", peer, question).await;
        let id = opened["notification"]["id"].as_str().unwrap().to_owned();
        asked.push((id, request));
    }
    let get = async |state: &DaemonState, path: &str, shown: Option<&str>| {
        let (status, said) = send(state, ("GET", path), shown, Peer::Unknown, &Value::Null).await;
        (status.as_u16(), said.to_string())
    };
    let answers = "c".repeat(31);
    for (n, (id, request)) in asked.iter().enumerate() {
        let record = format!("/v2/notifications/{id}");
        let answer = format!("{record}/answer");
        let waits = format!("{answer}?wait=20");
        let its_own = request.len() == 32;
        if its_own {
            let gives = json!({"request_id": format!("{answers}{n}"), "action": "reply",
                "text": "hunter2"});
            let (waited, given) = tokio::join!(
                get(&state, &waits, Some(*request)),
                post(&state, &answer, terminal, gives)
            );
            assert_eq!((waited.0, given.0), (200, StatusCode::OK), "{n}");
            assert!(waited.1.contains("hunter2"), "{n}");
        }
        let others = asked
            .iter()
            .map(|(_, other)| *other)
            .filter(|other| other != request);
        let answered = format!("{answers}{n}");
        let wrong = others
            .chain([&*answered, "t", ""])
            .map(|shown| (Some(shown), false));
        for (shown, may) in wrong.chain([(None, false), (Some(*request), its_own)]) {
            for (state, path) in [(&state, &record), (&next, &record), (&next, &answer)] {
                let (status, said) = get(state, path, shown).await;
                assert_eq!(status, if may { 200 } else { 403 }, "{n} {shown:?}");
                assert_eq!(said.contains("Which one?") || said.contains("hunter2"), may);
            }
        }
        let (status, _) = get(&state, "/v2/notifications?all=1", Some(*request)).await;
        assert_eq!(status, 403, "{n}");
    }
    // The ID also counts for a sender that the daemon can place, such as a command that
    // outlived its client and belongs to no session.
    let record = format!("/v2/notifications/{}", asked[0].0);
    for (shown, status) in [(Some(&*script), 200), (None, 403)] {
        let (got, _) = send(&state, ("GET", &record), shown, inside, &Value::Null).await;
        assert_eq!(got.as_u16(), status, "{shown:?}");
    }
    // What such a command prints may go nowhere, so its session gets the answer too.
    let db = state.vapor_store().unwrap();
    let to_come = db.pending_ask_answers(i64::MAX as u64).unwrap();
    let to_come: Vec<_> = to_come.into_iter().map(|row| row.id).collect();
    assert_eq!(to_come, [&*asked[1].0]);
}

/// The person's own script gets no reason that holds only for a session.
#[tokio::test]
async fn a_refusal_blames_a_session_only_when_one_sent_the_request() {
    let state = daemon_with_a_session(std::process::id()).await;
    let ask = json!({"request_id": "q", "title": "Which one?"});
    let (_, opened) = post(&state, "/v2/notifications", Peer::Process(1), ask.clone()).await;
    let id = opened["notification"]["id"].as_str().unwrap();
    let acknowledge = format!("/v2/notifications/{id}/acknowledge");
    let unclear = "could not tell whether a session sent this request; send it from an open";
    let inside = Peer::Process(std::process::id());
    for (path, body, peer, why) in [
        ("/v2/notifications", &ask, inside, "only in its own name"),
        ("/v2/notifications", &ask, Peer::Unknown, unclear),
        (
            &*acknowledge,
            &json!({"request_id": "a"}),
            inside,
            "only the person does this",
        ),
        (
            &*acknowledge,
            &json!({"request_id": "a"}),
            Peer::Unknown,
            unclear,
        ),
    ] {
        let (status, said) = post(&state, path, peer, body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let said = said["error"].as_str().unwrap();
        assert!(said.contains(why), "{path}: {said}");
    }
}

// A wrapper sends no token for its inbox, so its process counts there.
#[cfg(unix)]
#[tokio::test]
async fn an_inbox_answers_its_session_and_the_person_and_the_archive_only_the_person() {
    let state = daemon_with_a_session(std::process::id()).await;
    let (wrapper, agent) = wrapper_and_agent();
    let second = Peer::Process(wrapper.id());
    let here = state.host_id().clone();
    let registers = registration("wrapper-2", wrapper.id(), Some(&here));
    let (status, _) = post(&state, "/v1/sessions/adopt", second, registers).await;
    assert_eq!(status, StatusCode::OK);
    let (_, token) = state.tokens().issue("wrapper-2", "r").unwrap().unwrap();

    let agent = Peer::Process(agent);
    let first = Peer::Process(std::process::id());
    let terminal = Peer::Process(1);
    for (session, token, peer, answers) in [
        ("wrapper-1", None, first, true),
        ("wrapper-2", None, second, true),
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
            ("PUT", format!("/v1/sessions/{session}/sight"), 204),
        ] {
            let body = json!({"outcome": "sent", "count": 1});
            let (status, _) = send(&state, (method, &path), token, peer, &body).await;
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
        let to = ("POST", "/v1/tasks/none/archive");
        let (status, _) = send(&state, to, token, peer, &close).await;
        assert_eq!(status, expected, "{token:?} {peer:?}");
    }
    end(wrapper);
}

#[cfg(unix)]
#[tokio::test]
async fn a_wrapper_is_known_until_its_process_ends() {
    use vapor_proto::{AccountId, HandoffReceipt, PoolEvent, ProviderKind, SwapEpoch};

    let (wrapper, agent) = wrapper_and_agent();
    let (own, me) = (wrapper.id(), std::process::id());
    let state = daemon_with_a_session(own).await;
    let session = SessionId("wrapper-1".into());
    let record = state.list_tasks().remove(0);
    let known = |state: &DaemonState| {
        let inside = Some(Peer::Process(agent));
        super::wrapper(state, "wrapper-1") == Some(own)
            && not_from_a_session(state, inside).is_err()
    };
    assert!(known(&state));

    // Only the wrapper itself registers its session, whatever a registration says.
    let here = state.host_id().clone();
    let far = HostId("elsewhere".into());
    let paths = [
        "/v1/sessions/adopt".to_owned(),
        format!("/v1/tasks/{}/attach", record.id),
    ];
    for path in &paths {
        for (by, pid, host) in [
            (agent, own, Some(&here)),
            (agent, own, None),
            (agent, agent, Some(&here)),
            (agent, agent, None),
            (me, me, None),
            (me, own, Some(&far)),
        ] {
            let body = registration("wrapper-1", pid, host);
            let (status, said) = post(&state, path, Peer::Process(by), body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path} {by} {said}");
            assert!(known(&state));
        }
    }
    let again = registration("wrapper-1", own, None);
    let (status, said) = post(&state, &paths[0], Peer::Process(own), again).await;
    assert_eq!((status, &said["pid"]), (StatusCode::OK, &json!(own)));

    // Neither a switch, nor the end of its session, nor a dismissal ends the process.
    state.emit_event(PoolEvent::HandoffCommitted(HandoffReceipt {
        session_id: session.clone(),
        swap_epoch: SwapEpoch(1),
        from_account: AccountId("claude:work".into()),
        to_account: AccountId("claude:home".into()),
        to_provider: ProviderKind::Claude,
        committed_at_secs: 2,
        reason: None,
    }));
    assert_eq!(state.get_task(&record.id).unwrap().pid, Some(own));
    state.emit_event(PoolEvent::SessionEnded {
        session_id: session,
        account_id: AccountId("claude:home".into()),
        provider: ProviderKind::Claude,
        cwd: "/work".into(),
        exit_code: 0,
        transcript_path: None,
        duration_secs: 1,
    });
    assert!(known(&state));
    state.dismiss_task(&record.id).await.unwrap();
    assert!(state.list_tasks().is_empty() && known(&state));

    // A daemon that starts again reads it back, or finds it in a record of an earlier release.
    let next = state.restarted();
    next.recall_wrappers().unwrap();
    assert!(known(&next));
    let earlier = DaemonState::new(RoutingPolicy::default(), None, None);
    earlier.hold_tasks().upsert(record);
    earlier.recall_wrappers().unwrap();
    assert!(known(&earlier));

    end(wrapper);
    let late = state.restarted();
    late.recall_wrappers().unwrap();
    for state in [&state, &next, &earlier, &late] {
        assert_eq!(super::wrapper(state, "wrapper-1"), None);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_session_that_ended_is_not_taken_over_from_inside_another() {
    let mut ended = std::process::Command::new("true").spawn().unwrap();
    ended.wait().unwrap();
    let state = daemon_with_a_session(ended.id()).await;
    let (wrapper, agent) = wrapper_and_agent();
    for (session, by, expected) in [
        ("wrapper-2", wrapper.id(), StatusCode::OK),
        ("wrapper-1", agent, StatusCode::FORBIDDEN),
        // An agent can start a session of its own, and the person can go on with any.
        ("wrapper-3", agent, StatusCode::OK),
        ("wrapper-1", std::process::id(), StatusCode::OK),
    ] {
        let body = registration(session, by, None);
        let (status, said) = post(&state, "/v1/sessions/adopt", Peer::Process(by), body).await;
        assert_eq!(status, expected, "{session} {said}");
    }
    end(wrapper);
}

#[cfg(unix)]
#[tokio::test]
async fn a_session_s_tokens_go_only_to_its_own_wrapper() {
    let (wrapper, agent) = wrapper_and_agent();
    let state = daemon_with_a_session(wrapper.id()).await;
    let gets_tokens = async |state: &DaemonState, by: u32, id: &str| {
        let event = json!({"type": "session_started", "session_id": "wrapper-1",
            "account_id": "claude:work", "provider": "claude", "cwd": "/work", "started_at_secs": 1});
        let report = json!({"id": id, "type": "session.started", "event": event});
        let (_, said) = post(state, "/v2/events/reports", Peer::Process(by), report).await;
        said["session_token"].is_string() && said["wrapper_token"].is_string()
    };
    let outside = std::process::id();
    let next = state.restarted();
    next.set_local_token("t".into());
    next.recall_wrappers().unwrap();
    for state in [&state, &next] {
        assert!(!gets_tokens(state, agent, "r1").await);
        assert!(!gets_tokens(state, outside, "r2").await);
        assert!(gets_tokens(state, wrapper.id(), "r3").await);
        assert!(!gets_tokens(state, agent, "r3").await);
    }
    end(wrapper);
}

#[cfg(unix)]
#[tokio::test]
async fn a_session_s_token_counts_only_from_its_own_programs() {
    let (wrapper, agent) = wrapper_and_agent();
    let state = daemon_with_a_session(wrapper.id()).await;
    let (_, token) = state.tokens().issue("wrapper-1", "r").unwrap().unwrap();
    for (to, body) in [
        (
            ("POST", "/v2/notifications"),
            json!({"request_id": "q1", "title": "May I?"}),
        ),
        (("POST", "/v1/mission"), json!({"do": "list", "all": false})),
        (("GET", "/v1/history/auto-summaries/check"), Value::Null),
    ] {
        for (peer, counts) in [
            (Peer::Process(agent), true),
            (Peer::Process(std::process::id()), false),
            (Peer::Process(1), false),
            (Peer::Unknown, false),
        ] {
            let (status, said) = send(&state, to, Some(&token), peer, &body).await;
            let expected = if counts { 200 } else { 403 };
            assert_eq!(status, expected, "{to:?} {peer:?} {said}");
        }
    }
    end(wrapper);
}

/// A client runs in a terminal of its own, and what it starts can outlive it.
#[cfg(unix)]
#[tokio::test]
async fn a_program_that_a_client_left_behind_still_belongs_to_the_session() {
    use std::io::BufRead as _;

    let own = std::process::id();
    let state = daemon_with_a_session(own).await;
    let daemon = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = daemon.local_addr().unwrap().port();
    let pty = portable_pty::native_pty_system();
    let pty = pty.openpty(portable_pty::PtySize::default()).unwrap();
    let leaves = format!("(exec 3<>/dev/tcp/127.0.0.1/{port}; exec sleep 60) >/dev/null 2>&1 &");
    let script = format!("left=$( {leaves} echo $!); echo $left; exec cat");
    let mut client = portable_pty::CommandBuilder::new("bash");
    client.args(["-c", &script]);
    let mut client = pty.slave.spawn_command(client).unwrap();
    let mut said = std::io::BufReader::new(pty.master.try_clone_reader().unwrap());
    let mut left = String::new();
    said.read_line(&mut left).unwrap();
    let left: u32 = left.trim().parse().unwrap();
    assert_ne!(vapor_os::peer::parent_pid(left), client.process_id());
    let connection = async {
        loop {
            // Any program can knock at a fresh port, and be gone before anyone looks.
            let (connection, client) = match daemon.accept().await {
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionAborted => continue,
                knock => knock.unwrap(),
            };
            let server = connection.local_addr().unwrap();
            if vapor_os::peer::owns_loopback_connection(left, client, server) {
                break (connection, Peer::Tcp { server, client });
            }
        }
    };
    let limit = std::time::Duration::from_secs(20);
    let connection = tokio::time::timeout(limit, connection).await;
    let (_connection, connected) = connection.expect("the program holds a connection");
    for peer in [Peer::Process(left), connected] {
        assert!(not_from_a_session(&state, Some(peer)).is_err());
        assert!(from_session(&state, Some(peer), "wrapper-1").is_ok());
        assert!(from_session(&state, Some(peer), "wrapper-2").is_err());
    }
    client.kill().unwrap();
    client.wait().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn recall_wrappers_never_adopts_a_recycled_pid_after_birth_mismatch() {
    let recycled_pid = std::process::id();
    let state = daemon_with_a_session(recycled_pid).await;
    // Simulate a wrapper whose process died and whose PID was recycled by an
    // unrelated process within the 120-second age slack: `_vapor_wrappers`
    // holds the original birth, which differs from the live process's birth.
    state
        .vapor_store()
        .unwrap()
        .remember_wrapper("wrapper-1", recycled_pid, "stale-birth-before-recycle")
        .unwrap();

    // Even if `recall_wrappers` runs alone, it must not re-adopt the recycled
    // PID from `watched_tasks` after `_vapor_wrappers` proved it dead.
    let next = state.restarted();
    next.reload_tasks();
    next.recall_wrappers().unwrap();
    assert_eq!(super::wrapper(&next, "wrapper-1"), None);
    assert!(not_from_a_session(&next, Some(Peer::Process(recycled_pid))).is_ok());

    // Restore the stale birth row and run the full startup sequence:
    // `reap_reused_pids` must settle the task by birth mismatch even within
    // `PID_REUSE_SLACK_SECS`, so subsequent restarts stay clean as well.
    next.vapor_store()
        .unwrap()
        .remember_wrapper("wrapper-1", recycled_pid, "stale-birth-before-recycle")
        .unwrap();
    let after_restart = next.restarted();
    after_restart.reload_tasks();
    assert_eq!(after_restart.reap_reused_pids().await.unwrap(), 1);
    after_restart.recall_wrappers().unwrap();
    assert_eq!(super::wrapper(&after_restart, "wrapper-1"), None);

    let third = after_restart.restarted();
    third.reload_tasks();
    third.recall_wrappers().unwrap();
    assert_eq!(super::wrapper(&third, "wrapper-1"), None);
}
